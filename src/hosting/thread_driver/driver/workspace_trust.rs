use super::*;

impl DriverCtx {
    /// Pre-view workspace-trust decision for the active workspace.
    /// Apply a trust decision to one domain (the manager) or to a reviewed candidate set.
    ///
    /// `TrustMode` is the one difference, and it is a parameter rather than an inference:
    /// a review answers "of these candidates, which may load?" and therefore *settles* the
    /// ones the operator did not tick; a manager row edits one domain and must leave every
    /// other row exactly as it was.
    pub(super) async fn handle_trust_workspace(
        &mut self,
        domains: Vec<nuo_protocol::TrustDomain>,
        decision: nuo_protocol::TrustDecision,
    ) {
        self.apply_trust(domains, decision, TrustMode::Review).await;
    }

    /// `AgentRequest::SetWorkspaceTrust` — one domain, one decision, nothing else.
    pub(super) async fn handle_set_workspace_trust(
        &mut self,
        domain: nuo_protocol::TrustDomain,
        decision: nuo_protocol::TrustDecision,
    ) {
        self.apply_trust(vec![domain], decision, TrustMode::Scoped)
            .await;
    }

    /// `AgentRequest::RevokeWorkspaceTrust` — drop every grant for this workspace and unload.
    pub(super) async fn handle_revoke_workspace_trust(&mut self) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let workspace_security = Arc::clone(&self.workspace_security);
        let root = self.project_root_for_side.clone();
        match root {
            Some(root) => {
                if let Err(error) = workspace_security.revoke_workspace(&root) {
                    tracing::error!(?error, "failed to revoke workspace trust");
                    let _ = self.resp_tx.send(round_response(
                        &session.id().await,
                        nuo_protocol::RoundEvent::Notice(nuo_protocol::AgentNotice::trust_failure(
                            format!("Workspace trust revoke failed: {error}"),
                        )),
                    ));
                    return;
                }
                self.reload_after_trust(Some(&root)).await;
            }
            None => {
                // Workspace-free: the only grants are user-level assets, and revoking them
                // is the `deny_user_assets` path the review uses for unselected user rows.
                crate::security::asset_decisions::deny_user_assets(self.session.persistence());
                self.reload_after_trust(None).await;
            }
        }
        let _ = agent;
    }

    /// Persist a decision, then reload everything the decision unlocks or unloads.
    async fn apply_trust(
        &mut self,
        domains: Vec<nuo_protocol::TrustDomain>,
        decision: nuo_protocol::TrustDecision,
        mode: TrustMode,
    ) {
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let workspace_security = Arc::clone(&self.workspace_security);
        let user_assets_state =
            crate::security::asset_decisions::compute_user_assets_trust(self.session.persistence());
        let user_assets_needed_review = user_assets_state.needs_review();
        // The decision is carried explicitly, never inferred from the domain list. `domains`
        // means "these" — granting the refused set would be a security inversion, so the
        // refusal has its own arm and never reaches the grant path.
        let granting = decision == nuo_protocol::TrustDecision::Grant;
        if granting {
            if domains.contains(&nuo_protocol::TrustDomain::UserAssets) {
                crate::security::asset_decisions::trust_user_assets(self.session.persistence());
            } else if user_assets_needed_review {
                crate::security::asset_decisions::deny_user_assets(self.session.persistence());
            }
        } else if domains.contains(&nuo_protocol::TrustDomain::UserAssets) {
            crate::security::asset_decisions::deny_user_assets(self.session.persistence());
        }

        if let Some(root) = self.project_root_for_side.clone() {
            let ws_domains: Vec<nuo_protocol::TrustDomain> = domains
                .iter()
                .copied()
                .filter(|d| *d != nuo_protocol::TrustDomain::UserAssets)
                .collect();

            // Candidate workspace domains D: every domain awaiting a human decision, per the
            // one predicate. Enumerating this inline is how the gate and the driver came to
            // disagree about whether `Changed` was a candidate.
            let pre_snap = workspace_security.snapshot(&root);
            let candidate_ws: Vec<nuo_protocol::TrustDomain> = pre_snap
                .domains_needing_review()
                .into_iter()
                .filter(|d| *d != nuo_protocol::TrustDomain::UserAssets)
                .collect();

            if granting {
                if !ws_domains.is_empty()
                    && let Err(error) = workspace_security.trust_domains(&root, &ws_domains)
                {
                    tracing::error!(?error, "failed to persist workspace trust");
                    let _ = resp_tx.send(round_response(
                        &session.id().await,
                        nuo_protocol::RoundEvent::Notice(nuo_protocol::AgentNotice::trust_failure(
                            format!("Workspace trust failed: {error}"),
                        )),
                    ));
                }

                // A *review* settles the rows it did not grant: the operator saw every
                // candidate and ticked the ones to allow, so the rest are a refusal. A
                // manager row makes no such claim — the other rows were never shown as
                // candidates, and refusing them here would delete decisions the operator
                // did not open.
                if mode == TrustMode::Review {
                    let unselected_ws: Vec<nuo_protocol::TrustDomain> = candidate_ws
                        .into_iter()
                        .filter(|d| !ws_domains.contains(d))
                        .collect();
                    if !unselected_ws.is_empty() {
                        let _ = workspace_security.deny_domains(&root, &unselected_ws);
                    }
                }
            } else {
                // A refusal records exactly what was named and touches nothing else:
                // `deny_domains` leaves existing grants intact, unlike the revoke path.
                let refused: Vec<nuo_protocol::TrustDomain> = ws_domains
                    .into_iter()
                    .filter(|d| candidate_ws.contains(d))
                    .collect();
                if !refused.is_empty()
                    && let Err(error) = workspace_security.deny_domains(&root, &refused)
                {
                    tracing::error!(?error, "failed to persist workspace refusal");
                    let _ = resp_tx.send(round_response(
                        &session.id().await,
                        nuo_protocol::RoundEvent::Notice(nuo_protocol::AgentNotice::trust_failure(
                            format!("Workspace trust refusal failed: {error}"),
                        )),
                    ));
                }
            }
            self.reload_after_trust(Some(&root)).await;
        } else {
            self.reload_after_trust(None).await;
        }
    }

    /// Re-derive the agent's posture and the loaded assets from the persisted trust state.
    ///
    /// One implementation for grant, deny and revoke: the three differ only in what they
    /// wrote, never in what must happen after it.
    async fn reload_after_trust(&mut self, root: Option<&std::path::Path>) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let lifecycle = Arc::clone(&self.lifecycle);
        let mcp_runtime = Arc::clone(&self.mcp_runtime);
        let skills_registry = Arc::clone(&self.skills_registry);
        let workspace_security = Arc::clone(&self.workspace_security);
        let shared_additional_roots = self.shared_additional_roots.clone();

        let effective = if let Some(root) = root {
            let mut snapshot = workspace_security.snapshot(root);
            snapshot.user_assets = crate::security::asset_decisions::compute_user_assets_trust(
                self.session.persistence(),
            );
            agent.set_workspace_security(snapshot.clone());

            // Fast path: load in-memory configs, rules, hooks, roots immediately.
            let mut effective = nuo_persistence::config::Config::load();
            if snapshot.mcp.is_trusted() {
                effective
                    .merge_project_mcp(nuo_persistence::config::Config::load_project_mcp(root));
            }
            if snapshot.hooks.is_trusted() {
                effective
                    .merge_project_hooks(nuo_persistence::config::Config::load_project_hooks(root));
            }
            shared_additional_roots.store(
                crate::workspace::roots::resolve(
                    &effective.workspace.additional_roots,
                    root,
                    snapshot.ex_workspace.is_trusted(),
                )
                .admitted,
            );

            // One loader, one gate: a trust decision reloads the same value shape
            // the thread's baseline freezes.
            match crate::workspace::context::load_workspace_context(Some(root), &snapshot) {
                Ok(context) => {
                    agent.set_project_rules(context.project_rules);
                    agent.set_project_instructions(context.project_instructions);
                }
                Err(error) => {
                    tracing::error!(
                        %error,
                        "project context could not be loaded; continuing without it"
                    );
                    agent.set_project_rules(String::new());
                    agent.set_project_instructions(Vec::new());
                    let _ = resp_tx.send(round_response(
                        &session.id().await,
                        nuo_protocol::RoundEvent::Notice(
                            nuo_protocol::AgentNotice::new(
                                nuo_protocol::NoticeKind::Configuration,
                                nuo_protocol::NoticeSeverity::Error,
                                "Project instructions could not be loaded",
                                nuo_protocol::NoticeSource::Harness,
                            )
                            .with_body(error),
                        ),
                    ));
                }
            }
            agent.set_hooks(crate::integrations::hooks::build_hook_registry(
                workspace_security.clone(),
                &effective.hooks,
                &agent,
            ));
            effective
        } else {
            // Workspace-free session: user-level assets only.
            let mut snapshot = nuo_protocol::WorkspaceSecuritySnapshot::new("workspace-free");
            snapshot.user_assets = crate::security::asset_decisions::compute_user_assets_trust(
                self.session.persistence(),
            );
            agent.set_workspace_security(snapshot);
            nuo_persistence::config::Config::load()
        };

        // Immediately broadcast the trusted snapshot so the client unblocks instantly —
        // **only when no round is live**. The snapshot is a state sample, and every frontend
        // treats it as a boundary (it collapses the activity bar, retires pending commands,
        // and sweeps provisional tool rows). Publishing `Idle` while a round is running would
        // therefore tear down a live round's UI. When a round *is* running its own events own
        // the display; the next boundary publishes the snapshot.
        if !lifecycle.is_running().await {
            send_harness_state_for_session(
                &resp_tx,
                &session.id().await,
                &agent,
                &session,
                LoopStatus::Idle,
            )
            .await;
        }

        // Asynchronously background heavy reconfigure/reload (MCP connections & skills scanner)
        tokio::spawn(async move {
            let _ = mcp_runtime.reconfigure(effective.mcp).await;
            skills_registry.reload().await;
        });
    }
}
