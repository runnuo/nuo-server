//! Per-session monitor state machines.
//!
//! A [`MonitorTracker`] taps one hosted session's [`AgentResponse`] broadcast
//! and maintains the [`ThreadActivity`] + accounting row a control panel
//! renders. The tap lives in the session's broadcast-tap task
//! in the server registry, which calls [`MonitorTracker::observe`] for every
//! response; the registry owns publishing the resulting
//! [`nuo_protocol::MonitorEvent`] diffs to the host-level topic.
//!
//! The tracker is deliberately *derived state, not protocol state*: the round
//! lifecycle itself stays binary — `Idle`/`Running` here are a
//! display badge, and the `Needs*` states are overlays on a still-running
//! round.
use nuo_protocol::{AgentResponse, MonitoredThread, RoundEvent, ThreadActivity};

/// Tracks one hosted thread. `base` is the cheap header row (from the same
/// deferred parse that feeds the threads picker), re-seeded whenever a
/// `ThreadsOverview` snapshot flows by (a rename/delete pushes one); every
/// other field is folded from the live event stream, starting at
/// [`Self::bootstrap`].
pub struct MonitorTracker {
    idle_since: Option<std::time::Instant>,
    base: MonitoredThread,
    status: ThreadActivity,
    round: u64,
    turn: Option<usize>,
    output_tokens: u64,
    /// Wall-clock instant the current round started, as the *fact* the wire
    /// carries (`[INV-FLOW-03]`): the row never stores an elapsed duration,
    /// because that would change on every read with no event behind it.
    round_started_at_ms: Option<u64>,
    current_tool: Option<String>,
    activity: Option<String>,
    context_tokens: Option<usize>,
    note: Option<String>,
}

impl MonitorTracker {
    /// Seed the tracker for a session that has just been (re-)hosted.
    ///
    /// `seed_status` is the registry's bootstrap verdict: [`ThreadActivity::Running`]
    /// when the resumed transcript's tail shows an unfinished round (the
    /// driver will re-drive it), otherwise [`ThreadActivity::Idle`].
    pub fn bootstrap(mut base: MonitoredThread, seed_status: ThreadActivity) -> Self {
        base.status = seed_status;
        Self {
            idle_since: Some(std::time::Instant::now()),
            base,
            status: seed_status,
            round: 0,
            turn: None,
            output_tokens: 0,
            round_started_at_ms: (seed_status == ThreadActivity::Running).then(now_ms),
            current_tool: None,
            activity: None,
            context_tokens: None,
            note: None,
        }
    }

    /// A sweep starts a fresh quiet period after any observed event.
    /// Only in-flight rounds (running or parked on a human decision) keep the
    /// session pinned; terminal outcomes (`Interrupted`, `Failed`) still age
    /// out into suspension once no client is attached.
    pub fn idle_for(&mut self, ttl: std::time::Duration) -> bool {
        if self.status.is_in_flight() {
            return false;
        }
        match self.idle_since {
            Some(since) => since.elapsed() >= ttl,
            None => {
                self.idle_since = Some(std::time::Instant::now());
                false
            }
        }
    }

    /// The current panel row.
    ///
    /// **Deterministic**: no clock is read here, so two calls with no
    /// intervening state change produce equal rows. That is what lets a relay
    /// publish only what actually changed ( `[INV-FLOW-03]`: a projection that
    /// stamps `now()` on every call can never be deduplicated, and turns every
    /// observed event into a "new" row).
    ///
    /// `updated_at` is stamped by [`Self::observe`] when the row's meaning
    /// changes, and `round_started_at_ms` is the instant the current round
    /// began — both are facts about an event, so they stay put between events.
    pub fn row(&self) -> MonitoredThread {
        let mut row = self.base.clone();
        row.status = self.status;
        row.round = self.round;
        row.turn = self.turn;
        row.output_tokens = self.output_tokens;
        row.round_started_at_ms = self.round_started_at_ms;
        row.current_tool = self.current_tool.clone();
        row.activity = self.activity.clone();
        row.context_tokens = self.context_tokens;
        row.note = self.note.clone();
        row
    }

    /// Fold one broadcast response into the tracked state.
    ///
    /// The only place `updated_at` advances: a response that leaves the row
    /// unchanged (a streamed text delta in an already-running round, say) must
    /// not restamp it, or the relay would republish an identical row for every
    /// token.
    pub fn observe(&mut self, response: &AgentResponse) {
        let before = self.row();
        self.idle_since = None;
        self.fold(response);
        if self.row() != before {
            self.base.updated_at = now_secs();
        }
    }

    /// The state fold itself. Callers go through [`Self::observe`], which owns
    /// the change detection.
    fn fold(&mut self, response: &AgentResponse) {
        // A sessions-overview snapshot (pushed after a rename or delete)
        // carries the store-authoritative picker header for every session;
        // fold ours in so a `RenameSession` repaints the row. The live event
        // stream never carries the title — the base header was seeded once at
        // bootstrap — so without this the row would show the stale overview
        // forever.
        if let AgentResponse::ThreadsOverview(items) = response {
            if let Some(item) = items.iter().find(|item| item.id == self.base.id) {
                self.base.title.clone_from(&item.title);
                self.base.overview.clone_from(&item.overview);
                self.base.message_count = item.message_count;
                self.base.created_at = item.created_at;
                // Lineage (fork surfacing): the overview is the authoritative
                // source — it reads the persisted snapshot, where `parent_id`
                // and `origin` are stamped at fork time.
                self.base.parent_id.clone_from(&item.parent_id);
                self.base.origin = item.origin;
                self.base.digest.clone_from(&item.digest);
            }
            return;
        }
        let AgentResponse::Round { scope, .. } = response else {
            return;
        };
        let turn_context = match scope {
            nuo_protocol::RoundScope::Turn { context, .. } => Some(*context),
            nuo_protocol::RoundScope::Session { .. } => None,
        };
        match scope.event() {
            RoundEvent::TurnStarted => {
                let Some(context) = turn_context else {
                    return;
                };
                if self.round_started_at_ms.is_none() {
                    // A fresh round begins with its first turn; subsequent
                    // turns of the same round arrive while a start time is
                    // already recorded and only update the position.
                    self.round_started_at_ms = Some(now_ms());
                    self.output_tokens = 0;
                    self.current_tool = None;
                }
                self.round = context.round;
                self.turn = Some(context.turn as usize);
                self.note = None;
                self.status = ThreadActivity::Running;
            }
            RoundEvent::ToolCall { name, .. } => {
                self.current_tool = Some(name.clone());
                self.status = ThreadActivity::Running;
                self.note = None;
            }
            RoundEvent::ToolResult { .. } | RoundEvent::ToolCancelled { .. } => {
                self.current_tool = None;
            }
            RoundEvent::PermissionRequest(request) => {
                self.status = ThreadActivity::NeedsApproval;
                self.note = Some(format!("permission: {}", request.tool));
            }
            RoundEvent::UserQuestionRequest(request) => {
                self.status = ThreadActivity::NeedsInput;
                self.note = Some(
                    request
                        .questions
                        .first()
                        .map(|q| truncate(&q.question, 80))
                        .unwrap_or_else(|| "question pending".to_string()),
                );
            }
            RoundEvent::StdinRequest(request) => {
                self.status = ThreadActivity::NeedsInput;
                self.note = Some(format!("stdin: {}", truncate(&request.prompt, 80)));
            }
            RoundEvent::StreamStart | RoundEvent::StreamDelta(_) | RoundEvent::StreamEnd(_) => {
                // Model output is flowing again: any human-decision overlay
                // has been resolved.
                if matches!(
                    self.status,
                    ThreadActivity::NeedsApproval | ThreadActivity::NeedsInput
                ) {
                    self.status = ThreadActivity::Running;
                    self.note = None;
                }
            }
            RoundEvent::RoundCompleted(summary) => {
                self.finish_round(ThreadActivity::Idle);
                self.round = summary.round;
                self.output_tokens = summary.output_tokens;
            }
            RoundEvent::Error(message) => {
                self.finish_round(ThreadActivity::Failed);
                self.note = Some(truncate(message, 120));
            }
            RoundEvent::UnsentInput { .. } => {
                self.finish_round(ThreadActivity::Interrupted);
            }
            RoundEvent::RoundInterrupted(record) => {
                // Every interrupted round now carries an explicit record
                // (C11) — including the previously invisible supersede and
                // phase-2/3 interrupt paths. Fold it as the row's terminal
                // state with the reason as the note.
                self.finish_round(ThreadActivity::Interrupted);
                self.note = Some(truncate(record.label(), 120));
            }
            RoundEvent::Activity(text) => {
                self.activity = Some(truncate(text, 120));
            }
            RoundEvent::ContextTokens(snapshot) => {
                self.context_tokens = Some(snapshot.tokens);
            }
            RoundEvent::HarnessState(snapshot) => {
                // `/role` can re-scope a live store without ending the driver.
                // Keep the monitor row truthful so role-scoped listings and
                // purges see the new `(role, workspace)` immediately.
                if let Some(role) = &snapshot.role {
                    self.base.role.clone_from(role);
                }
                self.base.project_root = snapshot
                    .workspace
                    .clone()
                    .unwrap_or_else(|| "workspace-free".to_string());
            }
            _ => {}
        }
    }

    /// A `Chat`/`ChatToSession` was admitted for a fresh round: pre-mark the
    /// session running so the panel reflects it before the first `TurnStarted`
    /// arrives. Idempotent within a round. (Currently the round boundary is
    /// learned from the event stream itself — see `observe`'s `TurnStarted`
    /// arm — so this is a public seam for the control plane, not yet called.)
    #[allow(dead_code)]
    pub fn note_new_round(&mut self) {
        if self.round_started_at_ms.is_none() {
            self.round += 1;
            self.round_started_at_ms = Some(now_ms());
            self.turn = None;
            self.output_tokens = 0;
            self.current_tool = None;
            self.note = None;
            self.status = ThreadActivity::Running;
        }
    }

    fn finish_round(&mut self, status: ThreadActivity) {
        self.round_started_at_ms = None;
        self.current_tool = None;
        self.status = status;
        if status != ThreadActivity::Failed {
            self.note = None;
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_protocol::PermissionRequest;
    use nuo_protocol::RoundSummary;

    fn round_event(event: RoundEvent) -> AgentResponse {
        AgentResponse::Round {
            thread_id: "s".into(),
            scope: nuo_protocol::RoundScope::Session { event },
        }
    }

    fn turn_event(event: RoundEvent) -> AgentResponse {
        AgentResponse::Round {
            thread_id: "s".into(),
            scope: nuo_protocol::RoundScope::Turn {
                context: nuo_protocol::TurnContext::new(1, 0, 1_700_000_000_000),
                event,
            },
        }
    }

    fn turn_started(round: u64, turn: u64) -> AgentResponse {
        AgentResponse::Round {
            thread_id: "s".into(),
            scope: nuo_protocol::RoundScope::Turn {
                context: nuo_protocol::TurnContext::new(round, turn, 1_700_000_000_000),
                event: RoundEvent::TurnStarted,
            },
        }
    }

    fn tracker() -> MonitorTracker {
        MonitorTracker::bootstrap(
            MonitoredThread {
                id: "s".into(),
                title: None,
                overview: "task".into(),
                created_at: 1,
                updated_at: 1,
                message_count: 2,
                status: ThreadActivity::Idle,
                hosting: nuo_protocol::ThreadHosting::Hosted,
                round: 0,
                turn: None,
                output_tokens: 0,
                round_started_at_ms: None,
                current_tool: None,
                activity: None,
                context_tokens: None,
                note: None,
                project_root: "/tmp/proj".into(),
                role: "developer".into(),
                parent_id: None,
                origin: nuo_protocol::ThreadOrigin::Trunk,
                digest: None,
            },
            ThreadActivity::Idle,
        )
    }

    #[test]
    fn sessions_overview_refreshes_the_base_header() {
        // A rename pushes a sessions-overview snapshot through the broadcast;
        // the tracker must re-seed its base header from it so the republished
        // row shows the new title (the overview derives from the stored
        // title, which the live event stream never carries).
        let mut t = tracker();
        t.observe(&AgentResponse::ThreadsOverview(vec![
            nuo_protocol::ThreadOverview {
                id: "s".into(),
                title: Some("renamed title".into()),
                overview: "renamed title".into(),
                created_at: 7,
                updated_at: 8,
                message_count: 9,
                active: true,
                parent_id: None,
                origin: nuo_protocol::ThreadOrigin::Trunk,
                digest: None,
            },
            // Another session's row must not leak into ours.
            nuo_protocol::ThreadOverview {
                id: "other".into(),
                title: None,
                overview: "someone else".into(),
                created_at: 1,
                updated_at: 1,
                message_count: 1,
                active: false,
                parent_id: None,
                origin: nuo_protocol::ThreadOrigin::Trunk,
                digest: None,
            },
        ]));
        let row = t.row();
        assert_eq!(row.title.as_deref(), Some("renamed title"));
        assert_eq!(row.overview, "renamed title");
        assert_eq!(row.message_count, 9);
        assert_eq!(row.created_at, 7);
    }

    #[test]
    fn sessions_overview_without_our_id_leaves_the_header_alone() {
        // After a delete (or before first persist) the snapshot may not carry
        // our session at all; the seeded header must survive untouched.
        let mut t = tracker();
        t.observe(&AgentResponse::ThreadsOverview(vec![
            nuo_protocol::ThreadOverview {
                id: "other".into(),
                title: None,
                overview: "someone else".into(),
                created_at: 1,
                updated_at: 1,
                message_count: 1,
                active: false,
                parent_id: None,
                origin: nuo_protocol::ThreadOrigin::Trunk,
                digest: None,
            },
        ]));
        let row = t.row();
        assert_eq!(row.overview, "task");
        assert_eq!(row.message_count, 2);
    }

    #[test]
    fn fresh_round_flows_running_to_idle_with_summary() {
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        let row = t.row();
        assert_eq!(row.status, ThreadActivity::Running);
        assert_eq!(row.round, 1);
        assert_eq!(row.turn, Some(0));
        assert!(
            row.round_started_at_ms.is_some(),
            "a running round carries the instant it started, the cause elapsed renders from"
        );
        t.observe(&turn_started(1, 1));
        assert_eq!(t.row().turn, Some(1), "a second turn keeps the round open");
        t.observe(&turn_event(RoundEvent::ToolCall {
            id: "c1".into(),
            name: "execute_command".into(),
            arguments: "{}".into(),
        }));
        assert_eq!(t.row().current_tool.as_deref(), Some("execute_command"));
        t.observe(&round_event(RoundEvent::RoundCompleted(RoundSummary {
            round: 1,
            output_tokens: 300,
            duration_ms: 5_000,
            paused_ms: 0,
            generation_ms: 2_000,
            ..Default::default()
        })));
        let row = t.row();
        assert_eq!(row.status, ThreadActivity::Idle);
        assert_eq!(row.round, 1);
        assert_eq!(row.output_tokens, 300);
        assert!(
            row.round_started_at_ms.is_none(),
            "a finished round is not running, so there is no start instant"
        );
        assert!(row.current_tool.is_none());
    }

    /// `[INV-FLOW-03]`: the streamed row is a pure projection, and a streamed
    /// delta inside an already-running round changes none of its fields. Ten
    /// deltas are one row, not ten — otherwise every monitor subscriber gets a
    /// "new" row per token, which is what fills client queues.
    #[test]
    fn a_running_round_republishes_nothing_for_its_deltas() {
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        let before = t.row();
        for _ in 0..10 {
            t.observe(&turn_event(RoundEvent::StreamDelta("tok".into())));
        }
        assert_eq!(
            t.row(),
            before,
            "a delta in an already-running round must leave the row byte-identical"
        );
    }

    #[test]
    fn permission_overlay_clears_on_stream_resume() {
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        t.observe(&round_event(RoundEvent::PermissionRequest(
            PermissionRequest {
                id: "r".into(),
                tool: "write_file".into(),
                label: "Write file".into(),
                description: String::new(),
                arguments: "{}".into(),
                scope: String::new(),
                elevation: false,
                one_off: false,
                origin: None,
                ..Default::default()
            },
        )));
        assert_eq!(t.row().status, ThreadActivity::NeedsApproval);
        assert!(t.row().note.unwrap().contains("write_file"));
        t.observe(&turn_event(RoundEvent::StreamDelta("…".into())));
        assert_eq!(t.row().status, ThreadActivity::Running);
        assert!(t.row().note.is_none());
    }

    #[test]
    fn error_round_reports_failed_and_keeps_note() {
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        t.observe(&round_event(RoundEvent::Error("provider blew up".into())));
        let row = t.row();
        assert_eq!(row.status, ThreadActivity::Failed);
        assert_eq!(row.note.as_deref(), Some("provider blew up"));
    }

    #[test]
    fn interrupted_round_reports_interrupted() {
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        t.observe(&round_event(RoundEvent::UnsentInput {
            prompt: "redo".into(),
            images: Vec::new(),
        }));
        assert_eq!(t.row().status, ThreadActivity::Interrupted);
    }

    #[test]
    fn round_interrupted_event_reports_interrupted_with_reason_note() {
        // C11: the explicit record covers every interrupt phase (including
        // supersede and phase-2/3, which previously left the row stuck on
        // Running) and folds the reason into the note.
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        t.observe(&round_event(RoundEvent::RoundInterrupted(
            nuo_protocol::RoundInterrupt {
                reason: nuo_protocol::RoundInterruptReason::User,
                at_ms: 1_700_000_000_000,
                round: Some(1),
                detail: None,
            },
        )));
        let row = t.row();
        assert_eq!(row.status, ThreadActivity::Interrupted);
        assert_eq!(row.note.as_deref(), Some("Esc Esc"));
    }

    #[test]
    fn repeated_turn_starts_keep_one_open_round() {
        let mut t = tracker();
        t.observe(&turn_started(1, 0));
        t.observe(&turn_started(1, 1));
        let row = t.row();
        assert_eq!(row.round, 1, "turns of one round must not double-count");
        assert_eq!(row.turn, Some(1));
        assert_eq!(row.status, ThreadActivity::Running);
    }

    #[test]
    fn activity_resets_the_idle_sweep_even_at_zero_ttl() {
        let mut monitor = tracker();
        let ttl = std::time::Duration::ZERO;
        assert!(monitor.idle_for(ttl));
        monitor.observe(&AgentResponse::ProviderKeys(vec![]));
        assert!(!monitor.idle_for(ttl));
        assert!(monitor.idle_for(ttl));
        monitor.observe(&turn_started(1, 1));
        assert!(!monitor.idle_for(ttl));
        assert!(!monitor.idle_for(ttl));
    }

    #[test]
    fn failed_and_interrupted_rounds_age_out_into_idle_suspension() {
        let ttl = std::time::Duration::ZERO;

        let mut failed = tracker();
        failed.observe(&turn_started(1, 1));
        assert!(!failed.idle_for(ttl));
        failed.observe(&round_event(RoundEvent::Error("boom".into())));
        assert_eq!(failed.row().status, ThreadActivity::Failed);
        assert!(!failed.idle_for(ttl), "first sweep starts the quiet clock");
        assert!(failed.idle_for(ttl), "failed round must not pin memory");

        let mut interrupted = tracker();
        interrupted.observe(&turn_started(1, 1));
        interrupted.observe(&round_event(RoundEvent::RoundInterrupted(
            nuo_protocol::RoundInterrupt {
                reason: nuo_protocol::RoundInterruptReason::User,
                at_ms: 1_700_000_000_000,
                round: Some(1),
                detail: None,
            },
        )));
        assert_eq!(interrupted.row().status, ThreadActivity::Interrupted);
        assert!(!interrupted.idle_for(ttl));
        assert!(
            interrupted.idle_for(ttl),
            "interrupted round must not pin memory"
        );
    }
}
