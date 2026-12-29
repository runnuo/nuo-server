use super::command_args::{parse_auto_approve_arg, parse_confinement_arg};

#[cfg(test)]
mod thread_target_tests {
    use super::super::commands::resolve_target_from_ids;

    fn ids() -> impl Iterator<Item = String> {
        ["0195aa", "0195abcc", "0195abdd"]
            .into_iter()
            .map(str::to_string)
    }

    #[test]
    fn an_exact_id_wins_over_its_own_prefixes() {
        assert_eq!(
            resolve_target_from_ids(ids(), "0195aa").as_deref(),
            Some("0195aa"),
            "`0195aa` is a prefix of nothing here, and it is an id in its own right"
        );
        // Exact beats prefix even when the exact id is also a prefix of others.
        assert_eq!(
            resolve_target_from_ids(["0195", "0195abcc"].into_iter().map(str::to_string), "0195")
                .as_deref(),
            Some("0195")
        );
    }

    #[test]
    fn a_prefix_must_be_unambiguous() {
        assert_eq!(
            resolve_target_from_ids(ids(), "0195ab").as_deref(),
            None,
            "two threads share this prefix: picking one would resume a thread the operator              cannot see"
        );
        assert_eq!(
            resolve_target_from_ids(ids(), "0195abc").as_deref(),
            Some("0195abcc")
        );
    }

    #[test]
    fn an_unknown_target_matches_nothing() {
        assert_eq!(resolve_target_from_ids(ids(), "nope"), None);
    }
}

#[cfg(test)]
mod fork_target_tests {
    use super::super::session_ops::parse_fork_target;

    #[test]
    fn fork_target_parsing_granular() {
        assert_eq!(
            parse_fork_target("").unwrap(),
            nuo_persistence::ForkTarget::Head
        );
        assert_eq!(
            parse_fork_target("  ").unwrap(),
            nuo_persistence::ForkTarget::Head
        );
        assert_eq!(
            parse_fork_target("2").unwrap(),
            nuo_persistence::ForkTarget::Round(2)
        );
        assert_eq!(
            parse_fork_target("r3").unwrap(),
            nuo_persistence::ForkTarget::Round(3)
        );
        assert_eq!(
            parse_fork_target("R4").unwrap(),
            nuo_persistence::ForkTarget::Round(4)
        );
        assert_eq!(
            parse_fork_target("2.1").unwrap(),
            nuo_persistence::ForkTarget::Turn { round: 2, turn: 1 }
        );
        assert_eq!(
            parse_fork_target("r2.0").unwrap(),
            nuo_persistence::ForkTarget::Turn { round: 2, turn: 0 }
        );
        assert!(parse_fork_target("xyz").is_err());
    }
}

#[cfg(test)]
mod auto_approve_arg_tests {
    use super::parse_auto_approve_arg;

    #[test]
    fn empty_arg_is_toggle() {
        assert_eq!(parse_auto_approve_arg(""), Ok(None));
    }

    #[test]
    fn truthy_forms() {
        for s in [
            "on",
            "true",
            "1",
            "auto-approve",
            "unattended",
            "auto",
            "delegate",
            "yolo",
        ] {
            assert_eq!(parse_auto_approve_arg(s), Ok(Some(true)), "failed on {s:?}");
        }
    }

    #[test]
    fn falsy_forms() {
        for s in [
            "off", "false", "0", "disable", "disabled", "attended", "manual",
        ] {
            assert_eq!(
                parse_auto_approve_arg(s),
                Ok(Some(false)),
                "failed on {s:?}"
            );
        }
    }

    #[test]
    fn unknown_forms_error() {
        assert!(parse_auto_approve_arg("yes").is_err());
        assert!(parse_auto_approve_arg("no").is_err());
        assert!(parse_auto_approve_arg("random").is_err());
    }
}

#[cfg(test)]
mod confinement_arg_tests {
    use super::parse_confinement_arg;

    #[test]
    fn empty_arg_is_toggle() {
        assert_eq!(parse_confinement_arg(""), Ok(None));
        assert_eq!(parse_confinement_arg("   "), Ok(None));
    }

    #[test]
    fn enable_forms() {
        for s in [
            "on", "true", "1", "enable", "enabled", "confine", "confined", "jail",
        ] {
            assert_eq!(parse_confinement_arg(s), Ok(Some(true)), "failed on {s:?}");
        }
    }

    #[test]
    fn disable_forms() {
        for s in [
            "off",
            "false",
            "0",
            "disable",
            "disabled",
            "unconfine",
            "unconfined",
            "escape",
        ] {
            assert_eq!(parse_confinement_arg(s), Ok(Some(false)), "failed on {s:?}");
        }
    }

    #[test]
    fn unknown_forms_error() {
        assert!(parse_confinement_arg("yes").is_err());
        assert!(parse_confinement_arg("no").is_err());
        assert!(parse_confinement_arg("sandbox").is_err());
    }
}

#[cfg(test)]
mod role_command_tests {
    use crate::composition::startup::BuiltinCmd;
    use nuo_protocol::AgentSelection;

    #[test]
    fn agent_command_and_role_alias_share_dispatch() {
        assert_eq!(BuiltinCmd::from_slash("/agent"), Some(BuiltinCmd::Agent));
        assert_eq!(BuiltinCmd::from_slash("/role"), Some(BuiltinCmd::Agent));
    }

    #[test]
    fn telemetry_commands_resolve_to_builtin_cmds() {
        assert_eq!(BuiltinCmd::from_slash("/stats"), Some(BuiltinCmd::Stats));
        assert_eq!(BuiltinCmd::from_slash("/trace"), Some(BuiltinCmd::Trace));
    }

    #[test]
    fn builtin_roles_only_include_developer() {
        assert_eq!(AgentSelection::ALL.len(), 1);
        assert_eq!(AgentSelection::ALL[0], AgentSelection::Developer);
        assert_eq!(AgentSelection::ALL[0].as_str(), "developer");
    }
}

#[cfg(test)]
mod unknown_command_tests {
    use nuo_protocol::CommandResult;

    /// A typo must come back as a **typed, machine-readable** result that names
    /// the intended command: the client deliberately routes every `/`-prefixed
    /// draft to the dispatcher instead of downgrading it to a prompt, so this is
    /// what a typo produces, and the client uses the payload to hand the draft
    /// back to the composer.
    #[test]
    fn typo_names_the_command_that_was_meant() {
        let result = CommandResult::UnknownCommand {
            name: "/modles".to_string(),
            suggestion: crate::composition::startup::suggest_command("/modles").map(str::to_string),
        };
        assert!(
            matches!(
                &result,
                CommandResult::UnknownCommand { suggestion: Some(s), .. } if s == "/models"
            ),
            "{result:?}"
        );
        let text = result.to_text();
        assert!(text.starts_with("Unknown command: /modles."), "{text}");
        assert!(text.contains("Did you mean /models?"), "{text}");
    }

    /// Prose that merely starts with a slash gets the escape hatch, never a
    /// bogus suggestion.
    #[test]
    fn unrelated_slash_text_gets_the_escape_hatch() {
        let result = CommandResult::UnknownCommand {
            name: "/etc/hosts".to_string(),
            suggestion: crate::composition::startup::suggest_command("/etc/hosts")
                .map(str::to_string),
        };
        assert!(
            matches!(
                &result,
                CommandResult::UnknownCommand {
                    suggestion: None,
                    ..
                }
            ),
            "{result:?}"
        );
        let text = result.to_text();
        assert!(!text.contains("Did you mean"), "{text}");
        assert!(
            text.contains("prefix the input with a space"),
            "the sent-as-text escape must be discoverable: {text}"
        );
    }
}

mod retired_aside_redirect_tests {
    use std::sync::Arc;

    use nuo_persistence::thread::ThreadSession;
    use nuo_protocol::{AgentResponse, CommandResult, RoundEvent};
    use nuo_protocol::{Message, Role};

    use tokio::sync::mpsc;

    use super::super::session_ops::fork_retired_aside;

    /// `[INV-DEPR-01]`: a submitted `/btw <prompt>` forks a branch at head.
    /// The branch shares facts and the current view switches to it.
    #[tokio::test]
    async fn btw_forks_a_branch_at_head() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ThreadSession::for_path(dir.path().join("session.json")));
        store
            .replace_messages(vec![
                Message::new(Role::User, "hello"),
                Message::new(Role::Assistant, "hi"),
            ])
            .await
            .unwrap();
        let before = store.model_window().await;

        let (tx, mut rx) = mpsc::unbounded_channel();
        fork_retired_aside(&store, &tx, "/btw", "why is the sky blue").await;

        let mut texts: Vec<String> = Vec::new();
        while let Ok(resp) = rx.try_recv() {
            if let AgentResponse::Round {
                scope:
                    nuo_protocol::RoundScope::Session {
                        event:
                            RoundEvent::CommandResult {
                                result: CommandResult::Text(text),
                                ..
                            },
                    },
                ..
            } = resp
            {
                texts.push(text);
            }
        }

        assert_eq!(store.branches().await.unwrap().len(), 2);
        assert_eq!(store.model_window().await, before);
        assert!(
            texts.iter().any(|t| t.contains("retired")),
            "guidance must explain the retirement: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("Forked branch")),
            "the command must announce the branch: {texts:?}"
        );
    }

    /// `/fork` writes a branch cursor only. The fact graph is unchanged and the
    /// active view moves to the new branch.
    #[tokio::test]
    async fn fork_command_writes_a_branch_cursor_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ThreadSession::for_path(dir.path().join("session.json")));
        store
            .replace_messages(vec![
                Message::new(Role::User, "r1 user"),
                Message::new(Role::Assistant, "r1 answer"),
                Message::new(Role::User, "r2 user"),
                Message::new(Role::Assistant, "r2 answer"),
            ])
            .await
            .unwrap();
        store.set_round_counter(2).await.unwrap();
        let facts_before = store.thread_aggregate().await.unwrap().graph.len();

        let (tx, mut rx) = mpsc::unbounded_channel();
        super::super::session_ops::fork_current_session(&store, &tx, "/fork", "2.0").await;
        while rx.try_recv().is_ok() {}

        let aggregate = store.thread_aggregate().await.unwrap();
        assert_eq!(aggregate.graph.len(), facts_before, "fork copied facts");
        assert_eq!(aggregate.state.branches.len(), 2);
        assert_ne!(
            aggregate.state.active_branch,
            nuo_protocol::BranchId::main(),
            "the fork must switch the view to the new cursor"
        );
    }

    /// A bare `/btw` still forks, but carries no opening message.
    #[tokio::test]
    async fn bare_btw_forks_without_prompt_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ThreadSession::for_path(dir.path().join("session.json")));
        store
            .replace_messages(vec![Message::new(Role::User, "hello")])
            .await
            .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        fork_retired_aside(&store, &tx, "/btw", "   ").await;
        while rx.try_recv().is_ok() {}

        assert_eq!(store.branches().await.unwrap().len(), 2);
    }
}

/// `[INV-CMD-05]`/`[INV-CMD-06]`: a reading is not a record.
///
/// The classification lives in the one vocabulary table, and the recorder funnel
/// decides residency from it — so these tests check the *mechanism*, not a
/// handler's discipline: the same helper call that records an act must record
/// nothing for a reading, and must still emit the reply in both cases.
mod command_effect_tests {
    use std::sync::Arc;

    use nuo_agent::orchestration::round_response;
    use nuo_persistence::thread::ThreadSession;
    use nuo_protocol::{AgentNotice, CommandEffect};
    use nuo_protocol::{AgentResponse, CommandResult, RoundEvent};

    use tokio::sync::mpsc;

    use crate::composition::startup::{BuiltinCmd, effect_for};
    use crate::handlers::handlers_slash::record::{
        record_ack, record_command, record_error, record_invocation, record_surface_only,
    };

    fn store(dir: &tempfile::TempDir) -> Arc<ThreadSession> {
        Arc::new(ThreadSession::for_path(dir.path().join("session.json")))
    }

    /// Every `CommandResult` a fake reading emits, so the test cannot pass by
    /// emitting a shape the funnel happens to ignore.
    fn drain(rx: &mut mpsc::UnboundedReceiver<AgentResponse>) -> Vec<RoundEvent> {
        let mut out = Vec::new();
        while let Ok(resp) = rx.try_recv() {
            // A round envelope carries other events too; only command results
            // matter here, and only `CommandResult` frames are collected.
            if let AgentResponse::Round { scope, .. } = resp
                && matches!(scope.event(), RoundEvent::CommandResult { .. })
            {
                out.push(scope.into_event());
            }
        }
        out
    }

    /// `[INV-CMD-05]`: every built-in declares a class, and the resolver agrees
    /// with the declaration. The macro makes omission a compile error, so this
    /// pins the *resolution* — the part a wildcard arm could silently break.
    #[test]
    fn every_builtin_declares_an_effect() {
        for (name, _summary) in BuiltinCmd::ALL {
            let cmd = BuiltinCmd::from_slash(name).unwrap_or_else(|| {
                panic!("{name} is in BuiltinCmd::ALL but does not resolve through from_slash")
            });
            let declared = cmd.effect();
            assert_eq!(
                effect_for(&[name]),
                declared,
                "{name}: effect_for must resolve the declared bare effect"
            );
            assert_eq!(
                cmd.effect_for(None),
                declared,
                "{name}: an argument-less invocation takes the bare effect"
            );
            // Every declared verb must resolve to its own declaration.
            for (verb, _summary, verb_effect) in cmd.spec().subcommands {
                assert_eq!(
                    effect_for(&[name, verb]),
                    *verb_effect,
                    "{name} {verb}: the declared verb effect must win"
                );
            }
        }
    }

    /// The classification itself, pinned. Changing a command's class is a design
    /// decision, so it must be a visible diff here rather than a
    /// quiet edit in the table.
    #[test]
    fn effect_table_is_pinned() {
        // Acts: durable state the thread must remember, as a row in *this* thread.
        for name in [
            "/models",
            "/connections",
            "/tools",
            "/mcp",
            "/compact",
            "/auto-approve",
            "/confinement",
            "/undo",
            "/init",
            "/retry",
        ] {
            assert_eq!(
                effect_for(&[name]),
                CommandEffect::Mutation,
                "{name} must be an act"
            );
        }
        // Topology changes: durable topology acts, never a row in the
        // thread they create or leave.
        // `/fork` is the surviving `SessionControl` producer: it takes the
        // *current* thread as its subject and mints topology from it.
        let fork = effect_for(&["/fork"]);
        assert_eq!(
            fork,
            CommandEffect::SessionControl,
            "/fork forks this thread"
        );
        assert!(fork.is_durable(), "/fork changes durable topology state");
        assert!(
            !fork.occupies_a_row(),
            "/fork must never settle a row in the thread it leaves"
        );
        // `/threads` splits: bare is a listing, an id resumes (a topology change).
        assert_eq!(effect_for(&["/threads"]), CommandEffect::Reading);
        assert_eq!(
            effect_for(&["/threads", "0195"]),
            CommandEffect::SessionControl,
            "/threads <id> resumes a thread"
        );
        // Readings: the state of the world at the moment of asking.
        for name in [
            "/permissions",
            "/search",
            "/tree",
            "/diff",
            "/stats",
            "/trace",
            "/jobs",
            "/export",
        ] {
            assert_eq!(
                effect_for(&[name]),
                CommandEffect::Reading,
                "{name} must be a reading"
            );
        }
        // The two fields exist because these differ.
        assert_eq!(
            effect_for(&["/role"]),
            CommandEffect::Reading,
            "bare /role lists the vocabulary"
        );
        assert_eq!(
            effect_for(&["/role", "ops"]),
            CommandEffect::Mutation,
            "a role id switches identity — and ids are dynamic, so no verb table enumerates them"
        );
        assert_eq!(
            effect_for(&["/threads"]),
            CommandEffect::Reading,
            "bare /threads opens the picker"
        );
        assert_eq!(
            effect_for(&["/threads", "0195"]),
            CommandEffect::SessionControl,
            "opening a thread switches topology, not content"
        );
        // A verb mutates inside a reading command, and reads inside an act.
        assert_eq!(
            effect_for(&["/jobs", "kill"]),
            CommandEffect::Mutation,
            "/jobs kill is an act inside a reading command"
        );
        assert_eq!(
            effect_for(&["/jobs", "logs"]),
            CommandEffect::Reading,
            "/jobs logs is a read"
        );
        assert_eq!(
            effect_for(&["/permissions", "clear"]),
            CommandEffect::Mutation,
            "/permissions clear is an act inside a reading command"
        );
        // An undeclared argument takes the handler's `_` arm semantics: `/jobs`
        // lists jobs whatever the argument, so it is a reading.
        assert_eq!(
            effect_for(&["/jobs", "whatever"]),
            CommandEffect::Reading,
            "an undeclared /jobs argument lists jobs"
        );
    }

    /// `[INV-CMD-06]`: a reading leaves the ledger empty and still replies.
    ///
    /// `/help`, `/usage`, `/stats`, `/trace`, `/jobs`, `/jobs logs`, `/diff`,
    /// `/search`, `/diff`,
    /// `/permissions`, `/role`, `/tree`, `/threads`, and `/export` all reach the
    /// funnel through one of the helpers exercised here; the point is that the
    /// *helper* refuses, so no handler can opt in.
    #[tokio::test]
    async fn readings_leave_the_ledger_empty() {
        let cases: &[(&str, &str)] = &[
            ("stats", ""),
            ("trace", ""),
            ("jobs", ""),
            ("jobs", "logs job_1"),
            ("diff", ""),
            ("search", "parser bug"),
            ("permissions", ""),
            ("role", ""),
            ("tree", ""),
            ("threads", ""),
            ("export", ""),
        ];
        for (name, args) in cases {
            let dir = tempfile::tempdir().unwrap();
            let session = store(&dir);
            let (tx, mut rx) = mpsc::unbounded_channel();

            record_command(
                &session,
                &tx,
                name,
                args,
                CommandResult::Text("a snapshot".to_string()),
            )
            .await;

            assert!(
                session.commands().await.is_empty(),
                "/{name} {args} is a reading and must not reach the ledger"
            );
            let events = drain(&mut rx);
            assert_eq!(
                events.len(),
                1,
                "/{name} {args} must still reply on the wire — ephemeral is not silent"
            );
            match &events[0] {
                RoundEvent::CommandResult { effect, .. } => assert_eq!(
                    *effect,
                    CommandEffect::Reading,
                    "/{name} {args}: the reply must declare the reading class"
                ),
                other => panic!("expected a CommandResult, got {other:?}"),
            }
        }
    }

    /// The ack path used to persist *silently*: four commands were invisible to
    /// any client that could not intercept them locally. Both halves are pinned
    /// here — a reading ack records nothing, an act ack records and emits.
    #[tokio::test]
    async fn ack_emits_and_records_only_for_an_act() {
        let dir = tempfile::tempdir().unwrap();
        let session = store(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();

        // `/stats` is a reading.
        record_ack(&session, &tx, "stats", "", "stats live in the overlay").await;
        assert!(
            session.commands().await.is_empty(),
            "a reading ack is not a record"
        );
        assert_eq!(drain(&mut rx).len(), 1, "a reading ack must still reply");

        // `/unattended on` is an act.
        record_ack(&session, &tx, "unattended", "on", "Unattended mode ON").await;
        let records = session.commands().await;
        assert_eq!(records.len(), 1, "an act ack is a record");
        assert_eq!(records[0].name, "unattended");
        assert_eq!(drain(&mut rx).len(), 1, "an act ack still replies");
    }

    /// `[INV-CMD-06]`: acts still record — the gate must not become a filter that
    /// silently drops the audit trail.
    #[tokio::test]
    async fn acts_still_record() {
        let cases: &[(&str, &str)] = &[
            ("unattended", "on"),
            ("confinement", "off"),
            ("permissions", "clear"),
            ("compact", ""),
            ("init", ""),
            ("undo", ""),
            ("retry", ""),
        ];
        for (name, args) in cases {
            let dir = tempfile::tempdir().unwrap();
            let session = store(&dir);
            let (tx, mut rx) = mpsc::unbounded_channel();

            record_command(
                &session,
                &tx,
                name,
                args,
                CommandResult::Text("done".to_string()),
            )
            .await;

            let records = session.commands().await;
            assert_eq!(
                records.len(),
                1,
                "/{name} {args} is an act and must be recorded"
            );
            let events = drain(&mut rx);
            match &events[0] {
                RoundEvent::CommandResult { effect, .. } => assert_eq!(
                    *effect,
                    CommandEffect::Mutation,
                    "/{name} {args}: the reply must declare the act class"
                ),
                other => panic!("expected a CommandResult, got {other:?}"),
            }
        }
    }

    /// `[INV-VERB-06]`: a topology change emits `SessionControl`
    /// (filing a receipt) and never writes a thread-ledger record or transcript row.
    #[tokio::test]
    async fn a_topology_change_is_durable_and_never_a_row() {
        // `/fork` is the surviving `SessionControl` producer: it takes the
        // current thread as its subject and mints topology from it.
        for (name, args) in [("fork", "")] {
            let dir = tempfile::tempdir().unwrap();
            let session = store(&dir);
            let (tx, mut rx) = mpsc::unbounded_channel();

            record_command(
                &session,
                &tx,
                name,
                args,
                CommandResult::Text("done".to_string()),
            )
            .await;

            assert!(
                session.commands().await.is_empty(),
                "/{name} is SessionControl: it files a receipt and does not write a thread-ledger row"
            );
            let effects: Vec<CommandEffect> = drain(&mut rx)
                .into_iter()
                .filter_map(|event| match event {
                    RoundEvent::CommandResult { effect, .. } => Some(effect),
                    _ => None,
                })
                .collect();
            assert_eq!(
                effects,
                vec![CommandEffect::SessionControl],
                "/{name}: the reply must declare the topology class"
            );
            assert!(
                !effects[0].occupies_a_row(),
                "/{name}: a topology change can never settle a transcript row"
            );
        }
    }

    /// `[INV-CMD-06]`: a rejected command leaves no scar — of either class.
    ///
    /// Nothing ran and nothing reached the model, and the draft is
    /// handed back to the composer, so the ledger owes nothing. This holds
    /// regardless of the declared class, which is why it is the funnel's
    /// condition rather than a handler's.
    #[tokio::test]
    async fn a_rejection_is_never_durable() {
        for (name, args) in [("models", "nope"), ("usage", "nope")] {
            let dir = tempfile::tempdir().unwrap();
            let session = store(&dir);
            let (tx, mut rx) = mpsc::unbounded_channel();

            record_command(
                &session,
                &tx,
                name,
                args,
                CommandResult::UnknownCommand {
                    name: format!("/{name}"),
                    suggestion: None,
                },
            )
            .await;

            assert!(
                session.commands().await.is_empty(),
                "a rejected /{name} must not leave a record"
            );
            assert_eq!(drain(&mut rx).len(), 1, "the rejection still replies");
        }
    }

    /// A failed act is a record; a failed reading is not. `/undo` refusing is
    /// something the user attempted and must be able to re-read; `/diff` failing
    /// is an answer that could not be produced.
    #[tokio::test]
    async fn failure_follows_the_class() {
        let dir = tempfile::tempdir().unwrap();
        let session = store(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();

        record_error(&session, &tx, "diff", "", "could not read the journal").await;
        assert!(
            session.commands().await.is_empty(),
            "a reading that could not be produced changed nothing"
        );
        drain(&mut rx);

        record_error(&session, &tx, "undo", "", "could not read the journal").await;
        let records = session.commands().await;
        assert_eq!(records.len(), 1, "an attempted act belongs in the record");
        assert_eq!(
            records[0].status,
            nuo_protocol::CommandStatus::Error,
            "the refusal is recorded as a failure"
        );
    }

    /// An invocation-only reply for a reading (`/stats` is a live case) writes
    /// nothing; for an act (`/compact`) it writes the invocation.
    #[tokio::test]
    async fn invocation_only_follows_the_class() {
        let dir = tempfile::tempdir().unwrap();
        let session = store(&dir);

        record_invocation(&session, "stats", "").await;
        assert!(
            session.commands().await.is_empty(),
            "/stats is a reading: reporting writes nothing"
        );

        record_invocation(&session, "compact", "").await;
        assert_eq!(
            session.commands().await.len(),
            1,
            "/compact is an act whose success is its own state event"
        );
    }

    /// A surface-owned command answers and records nothing: the client performs
    /// the act, this process never touched the state, and a record for it would
    /// be a lie in the audit.
    #[tokio::test]
    async fn a_surface_only_command_answers_and_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let session = store(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();

        record_surface_only(
            &session,
            &tx,
            "models",
            "",
            "The model picker is a client surface",
        )
        .await;

        assert!(session.commands().await.is_empty());
        assert_eq!(
            drain(&mut rx).len(),
            1,
            "a surface command must not be silently dropped"
        );
    }

    /// A name outside the built-in vocabulary is an act: extension code and
    /// project command prompts may have mutated anything, and over-recording is
    /// the safe direction.
    #[test]
    fn unknown_vocabulary_is_an_act() {
        assert_eq!(effect_for(&["/pursue", "ship it"]), CommandEffect::Mutation);
        assert_eq!(effect_for(&["/btw", "q"]), CommandEffect::Mutation);
    }

    /// The notice-bus defect this ADR fixes: a `CommandResult` frame must never
    /// be mistaken for an `AgentNotice` (the old ack path emitted the latter and
    /// persisted the former, so a non-TUI client saw neither).
    #[tokio::test]
    async fn a_reply_is_a_command_result_not_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let session = store(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();

        record_ack(&session, &tx, "usage", "", "usage lives in the overlay").await;

        // The only frames are the round envelope carrying a CommandResult.
        let mut saw_notice = false;
        while let Ok(resp) = rx.try_recv() {
            if let AgentResponse::Round { scope, .. } = resp
                && matches!(scope.event(), RoundEvent::Notice(_))
            {
                saw_notice = true;
            }
        }
        assert!(!saw_notice, "a command reply is not a notice");
        let _ = round_response(
            "s",
            RoundEvent::Notice(AgentNotice::new(
                nuo_protocol::NoticeKind::CommandAck,
                nuo_protocol::NoticeSeverity::Info,
                "x",
                nuo_protocol::NoticeSource::Harness,
            )),
        );
    }

    #[tokio::test]
    async fn auto_approve_and_all_aliases_route_and_toggle_agent_state() {
        use super::super::commands::apply_auto_approve;
        use crate::composition::startup::BuiltinCmd;

        let dir = tempfile::tempdir().unwrap();
        let session = store(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let agent = Arc::new(nuo_agent::Agent::new(
            Arc::new(nuo_protocol::unavailable::NoProvider),
            vec![],
            nuo_protocol::AgentIdentity::default(),
        ));
        assert!(!agent.unattended());

        let drain_all = |rx: &mut mpsc::UnboundedReceiver<AgentResponse>| -> Vec<RoundEvent> {
            let mut out = Vec::new();
            while let Ok(resp) = rx.try_recv() {
                if let AgentResponse::Round { scope, .. } = resp {
                    out.push(scope.into_event());
                }
            }
            out
        };

        for slash in [
            "/auto-approve",
            "/unattended",
            "/auto",
            "/delegate",
            "/autopilot",
            "/yolo",
        ] {
            assert_eq!(
                BuiltinCmd::from_slash(slash),
                Some(BuiltinCmd::AutoApprove),
                "{slash} must resolve to BuiltinCmd::AutoApprove"
            );
            let name = slash.trim_start_matches('/');
            apply_auto_approve(&agent, &tx, &session, name, "on", &[slash, "on"]).await;
            assert!(agent.unattended(), "{slash} on must enable auto-approve");

            let events = drain_all(&mut rx);
            assert!(
                events.iter().any(|ev| matches!(
                    ev,
                    RoundEvent::CommandResult {
                        result: CommandResult::Ack { title, .. },
                        ..
                    } if title == "Auto-approve mode ON"
                )),
                "{slash} on must emit Auto-approve mode ON ack: {events:?}"
            );
            assert!(
                events
                    .iter()
                    .any(|ev| matches!(ev, RoundEvent::UnattendedChanged(true))),
                "{slash} on must emit UnattendedChanged(true)"
            );

            apply_auto_approve(&agent, &tx, &session, name, "off", &[slash, "off"]).await;
            assert!(!agent.unattended(), "{slash} off must disable auto-approve");
            drain_all(&mut rx);
        }

        // Bare `/auto-approve` toggles cleanly.
        apply_auto_approve(
            &agent,
            &tx,
            &session,
            "auto-approve",
            "",
            &["/auto-approve"],
        )
        .await;
        assert!(agent.unattended());
        assert!(
            agent.allowed_tools().is_empty(),
            "auto-approve toggling must not seed any persistent command allowlist rules"
        );
    }
}

/// `/title`: naming a thread, and the only path that may replace a title that
/// already exists ( `[INV-TITLE-01]` makes automatic generation
/// generate-once, so "update the title" needs an explicit writer).
mod title_command_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use nuo_persistence::thread::ThreadSession;
    use nuo_protocol::{
        AgentResponse, ModelRequest, Provider, ProviderCompletion, ProviderError,
        TransportTelemetry,
    };
    use nuo_protocol::{Message, Role};
    use tokio::sync::mpsc;

    use crate::handlers::handlers_slash::commands::apply_title;

    /// Records the prompt each consult actually sent, so the test can assert on
    /// the excerpt rather than only on the result.
    struct RecordingTitler {
        reply: Result<&'static str, &'static str>,
        consults: AtomicUsize,
        prompts: Mutex<Vec<String>>,
    }

    impl RecordingTitler {
        fn replying(reply: &'static str) -> Self {
            Self {
                reply: Ok(reply),
                consults: AtomicUsize::new(0),
                prompts: Mutex::new(Vec::new()),
            }
        }

        fn failing(reason: &'static str) -> Self {
            Self {
                reply: Err(reason),
                consults: AtomicUsize::new(0),
                prompts: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl Provider for RecordingTitler {
        async fn chat(&self, request: &ModelRequest) -> Result<ProviderCompletion, ProviderError> {
            self.consults.fetch_add(1, Ordering::SeqCst);
            self.prompts.lock().unwrap().extend(
                request
                    .messages
                    .iter()
                    .map(|message| message.content.clone()),
            );
            match self.reply {
                Ok(reply) => Ok(ProviderCompletion::message(Message::new(
                    Role::Assistant,
                    reply,
                ))),
                Err(reason) => Err(ProviderError::new(
                    "mock",
                    nuo_protocol::ProviderErrorKind::Other,
                    reason,
                )),
            }
        }

        async fn stream_chat(
            &self,
            _request: &ModelRequest,
            _telemetry: TransportTelemetry,
        ) -> Result<futures::stream::BoxStream<'static, Result<String, ProviderError>>, ProviderError>
        {
            Ok(Box::pin(futures::stream::empty()))
        }
    }

    fn agent(provider: Arc<dyn Provider>) -> Arc<nuo_agent::Agent> {
        Arc::new(nuo_agent::Agent::new(
            provider,
            Vec::new(),
            nuo_protocol::AgentIdentity::default(),
        ))
    }

    async fn seed(dir: &tempfile::TempDir, messages: Vec<Message>) -> Arc<ThreadSession> {
        let session = Arc::new(ThreadSession::for_path(dir.path().join("session.json")));
        session.replace_messages(messages).await.unwrap();
        session
    }

    /// Every `ThreadsOverview` the command published, proving the client refresh
    /// rides the same path as a wire rename.
    fn overviews(rx: &mut mpsc::UnboundedReceiver<AgentResponse>) -> usize {
        let mut count = 0;
        while let Ok(resp) = rx.try_recv() {
            if matches!(resp, AgentResponse::ThreadsOverview(_)) {
                count += 1;
            }
        }
        count
    }

    #[tokio::test]
    async fn an_explicit_title_replaces_a_stored_one_without_a_model_call() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(RecordingTitler::replying("unused"));
        let session = seed(
            &dir,
            vec![Message::new(Role::User, "why does the widget flicker?")],
        )
        .await;
        session
            .set_title(Some("First prompt named this".into()))
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let title = apply_title(
            &agent(provider.clone()),
            &session,
            &tx,
            Some("Widget flicker"),
        )
        .await
        .expect("an explicit title always applies");

        assert_eq!(title, "Widget flicker");
        assert_eq!(session.title().await.0.as_deref(), Some("Widget flicker"));
        assert_eq!(
            provider.consults.load(Ordering::SeqCst),
            0,
            "naming a thread by hand must not spend a model call"
        );
        assert_eq!(
            overviews(&mut rx),
            1,
            "the client refresh must be published"
        );
    }

    #[tokio::test]
    async fn regeneration_distills_the_conversation_and_replaces_the_stored_title() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(RecordingTitler::replying("Widget flicker diagnosis"));
        let mut messages = vec![Message::new(Role::User, "why does the widget flicker?")];
        for index in 0..30 {
            messages.push(Message::new(Role::User, format!("follow-up {index}")));
            messages.push(Message::new(
                Role::Assistant,
                format!("answer {index}: the frame budget is exceeded"),
            ));
        }
        messages.push(Message::new(Role::Tool, "irrelevant tool output"));
        let session = seed(&dir, messages).await;
        // The auto-titler's title is terminal for automatic generation; this is
        // the explicit path that may replace it.
        session
            .set_title(Some("First prompt named this".into()))
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let title = apply_title(&agent(provider.clone()), &session, &tx, None)
            .await
            .expect("regeneration succeeds");

        assert_eq!(title, "Widget flicker diagnosis");
        assert_eq!(
            session.title().await.0.as_deref(),
            Some("Widget flicker diagnosis"),
            "an explicit regeneration is the one writer allowed to replace a title"
        );
        assert_eq!(provider.consults.load(Ordering::SeqCst), 1);
        let prompt = provider.prompts.lock().unwrap().join("\n");
        assert!(
            prompt.contains("why does the widget flicker?"),
            "the excerpt must carry the opening subject: {prompt:.120?}"
        );
        assert!(
            prompt.contains("answer 29"),
            "the excerpt must carry what the thread became: {prompt:.120?}"
        );
        assert!(
            !prompt.contains("irrelevant tool output"),
            "tool output is not part of the conversation a title describes"
        );
        assert_eq!(overviews(&mut rx), 1);
    }

    #[tokio::test]
    async fn regeneration_without_a_conversation_fails_without_spending_a_call() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(RecordingTitler::replying("never asked"));
        let session = seed(&dir, Vec::new()).await;
        let (tx, _rx) = mpsc::unbounded_channel();

        let error = apply_title(&agent(provider.clone()), &session, &tx, None)
            .await
            .expect_err("an empty thread has nothing to title");
        assert!(
            error.contains("/title <text>"),
            "the error must say what to do: {error}"
        );
        assert_eq!(provider.consults.load(Ordering::SeqCst), 0);
        assert!(!session.title().await.1, "no title may be invented");
    }

    #[tokio::test]
    async fn a_provider_fault_is_reported_and_leaves_the_title_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(RecordingTitler::failing("HTTP 500 error"));
        let session = seed(&dir, vec![Message::new(Role::User, "hello")]).await;
        session.set_title(Some("Existing".into())).await.unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();

        let error = apply_title(&agent(provider.clone()), &session, &tx, None)
            .await
            .expect_err("a provider fault is an error");
        assert!(
            error.contains("HTTP 500 error"),
            "the reason must reach the user: {error}"
        );
        assert_eq!(
            session.title().await.0.as_deref(),
            Some("Existing"),
            "a failed regeneration must not clear a good title"
        );
    }

    /// The blank/whitespace argument is the regenerate form, not a request to
    /// name the thread `" "`.
    #[tokio::test]
    async fn a_blank_argument_is_the_regenerate_form() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(RecordingTitler::replying("Generated"));
        let session = seed(&dir, vec![Message::new(Role::User, "hello")]).await;
        let (tx, _rx) = mpsc::unbounded_channel();

        let title = apply_title(&agent(provider.clone()), &session, &tx, Some("   "))
            .await
            .expect("regenerates");
        assert_eq!(title, "Generated");
        assert_eq!(provider.consults.load(Ordering::SeqCst), 1);
    }

    /// A title occupies one row of chrome: an explicit paste is normalized to a
    /// single line of single spaces rather than stored verbatim.
    #[tokio::test]
    async fn an_explicit_title_is_normalized_to_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(RecordingTitler::replying("unused"));
        let session = seed(&dir, vec![Message::new(Role::User, "hello")]).await;
        let (tx, _rx) = mpsc::unbounded_channel();

        let title = apply_title(
            &agent(provider),
            &session,
            &tx,
            Some("  Widget\n\tflicker   diagnosis "),
        )
        .await
        .expect("applies");
        assert_eq!(title, "Widget flicker diagnosis");
        assert_eq!(
            session.title().await.0.as_deref(),
            Some("Widget flicker diagnosis")
        );
    }

    /// The vocabulary gate: `/title` is a built-in act, listed once, with both
    /// forms documented.
    #[test]
    fn title_is_one_canonical_builtin_act() {
        use crate::composition::startup::{BuiltinCmd, effect_for};

        assert_eq!(BuiltinCmd::from_slash("/title"), Some(BuiltinCmd::Title));
        assert_eq!(
            effect_for(&["/title"]),
            nuo_protocol::CommandEffect::Mutation,
            "naming a thread is a durable act"
        );
        assert_eq!(BuiltinCmd::Title.spec().usage, ["/title", "/title <text>"]);
    }
}
