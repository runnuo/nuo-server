//! Concrete `nuo-server` adapters implementing `nuo-agent` ports over
//! `nuo-persistence` (SQLite + TOML stores) and `nuo_model_routing::routing`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use nuo_agent::session::{ConversationStore, SubagentSessionFactory, TurnStore, UsageStore};
use nuo_agent::{SessionPort, SpendPolicy};
use nuo_context::store::ContextStore;
use nuo_persistence::thread::ThreadSession;
use nuo_protocol::{
    CommitTurn, ContextProjectionResult, Message, RequestProjection, RequestUsageRecord,
    RetryPoint, RoundInterrupt, Thread, ThreadContextBaseline, TodoList, TokenUsage, TrustDomain,
    pricing::NanoUsd,
};
use nuo_tool_execution::preferences::ToolPreferences;
use nuo_workspace::WorkspaceTrustPort;

/// Wraps a `nuo-persistence` [`ThreadSession`] as a [`SessionPort`] for
/// `nuo-agent` orchestration and subagent execution.
#[derive(Clone)]
pub struct ThreadSessionAdapter(pub Arc<ThreadSession>);

impl ThreadSessionAdapter {
    pub fn into_port(session: Arc<ThreadSession>) -> Arc<dyn SessionPort> {
        Arc::new(Self(session))
    }
}

#[async_trait]
impl ConversationStore for ThreadSessionAdapter {
    async fn id(&self) -> String {
        self.0.id().await
    }

    fn role(&self) -> Option<String> {
        self.0.role()
    }

    fn agent_name(&self) -> Option<String> {
        self.0.agent_name()
    }

    fn room_config(&self) -> Option<nuo_protocol::RoomConfig> {
        self.0.room_config()
    }

    fn workspace(&self) -> Option<PathBuf> {
        self.0.workspace().map(|w| w.root)
    }

    async fn model_window(&self) -> Vec<Message> {
        self.0.model_window().await
    }

    async fn full_transcript(&self) -> Vec<Message> {
        self.0.full_transcript().await
    }
}

#[async_trait]
impl ContextStore for ThreadSessionAdapter {
    async fn persist_media_artifacts(
        &self,
        plan: Vec<nuo_protocol::pressure::MediaOffload>,
    ) -> Vec<nuo_protocol::pressure::MediaOffload> {
        super::media::persist_media_artifacts(plan).await
    }
    async fn thread(&self) -> Thread {
        self.0.thread().await
    }

    async fn todos(&self) -> TodoList {
        self.0.todos().await
    }

    async fn set_todos(&self, todos: TodoList) -> Result<(), String> {
        self.0.set_todos(todos).await
    }

    async fn commit_thread(&self, thread: &Thread) -> Result<(), String> {
        self.0.commit_thread(thread).await.map(|_| ())
    }

    async fn commit_context_projection(
        &self,
        result: ContextProjectionResult,
    ) -> Result<(), String> {
        self.0.commit_context_projection(result).await
    }

    async fn ensure_context_baseline(
        &self,
        baseline: ThreadContextBaseline,
    ) -> Result<bool, String> {
        self.0.ensure_context_baseline(baseline).await
    }

    async fn complete_context_baseline(
        &self,
        baseline: ThreadContextBaseline,
    ) -> Result<bool, String> {
        self.0.complete_context_baseline(baseline).await
    }
}

#[async_trait]
impl ToolPreferences for ThreadSessionAdapter {
    async fn disabled_tools(&self) -> HashSet<String> {
        self.0.disabled_tools().await
    }

    async fn set_disabled_tools(&self, tools: HashSet<String>) -> Result<(), String> {
        self.0.set_disabled_tools(tools).await
    }
}

#[async_trait]
impl TurnStore for ThreadSessionAdapter {
    async fn round_counter(&self) -> u64 {
        self.0.round_counter().await
    }

    async fn set_round_counter(&self, round: u64) -> Result<(), String> {
        self.0.set_round_counter(round).await
    }

    async fn retry_pending(&self) -> Option<RetryPoint> {
        self.0.retry_pending().await
    }

    async fn clear_retry_pending(&self) -> Result<(), String> {
        self.0.clear_retry_pending().await
    }

    async fn record_round_interrupt(&self, record: RoundInterrupt) -> Result<(), String> {
        self.0.record_round_interrupt(record).await
    }

    async fn commit_turn(&self, turn: CommitTurn<'_>) -> Result<u64, String> {
        self.0.commit_turn(turn).await
    }
}

#[async_trait]
impl UsageStore for ThreadSessionAdapter {
    async fn request_usage_records(&self) -> Vec<RequestUsageRecord> {
        self.0.request_usage_records().await
    }

    async fn set_request_usage_records(
        &self,
        records: Vec<RequestUsageRecord>,
    ) -> Result<(), String> {
        self.0.set_request_usage_records(records).await
    }

    fn try_record_request_projection(&self, thread_id: String, record: RequestProjection) {
        self.0.try_record_request_projection(thread_id, record);
    }
}

#[async_trait]
impl SubagentSessionFactory for ThreadSessionAdapter {
    async fn open_subagent_session(
        &self,
        subagent_id: &str,
    ) -> Result<Arc<dyn SessionPort>, String> {
        let (child, _parent_id) = ThreadSession::for_subagent(&self.0, subagent_id.to_string())?;
        Ok(Self::into_port(Arc::new(child)))
    }
}

/// Server-side workspace trust port backed by `WorkspaceSecurityStore`.
pub struct ServerWorkspaceTrust(pub Arc<crate::security::workspace::WorkspaceSecurityStore>);

impl WorkspaceTrustPort for ServerWorkspaceTrust {
    fn trust_domain(&self, workspace_root: &Path, domain: TrustDomain) -> Result<(), String> {
        self.0.trust_domain(workspace_root, domain).map(|_| ())
    }
}

/// Server spend limits and accounting.
pub struct ServerSpendPolicy(pub nuo_persistence::db::PersistenceHandle);

impl SpendPolicy for ServerSpendPolicy {
    fn check_spend_budget(
        &self,
        connection_id: &str,
        model_id: &str,
        session_spend: NanoUsd,
        token_usage: &TokenUsage,
    ) -> Result<(), String> {
        if let Some(conn) = nuo_persistence::connections::Connections::load().get(connection_id)
            && let nuo_protocol::ConnectionBudget::Local { limit, period, .. } = &conn.budget
        {
            let current_spend = match period {
                nuo_protocol::BudgetPeriod::Session => {
                    if session_spend > NanoUsd::ZERO {
                        session_spend
                    } else if let Some(pricing) =
                        nuo_protocol::pricing::resolve_model_pricing(&conn.provider, model_id)
                    {
                        pricing
                            .calculate_cost(
                                token_usage,
                                nuo_protocol::pricing::RatingInstant::UNKNOWN,
                            )
                            .amount
                    } else {
                        NanoUsd::ZERO
                    }
                }
                nuo_protocol::BudgetPeriod::Daily | nuo_protocol::BudgetPeriod::Total => {
                    let total_nano =
                        nuo_persistence::connection_usage::ConnectionUsage::load_from(&self.0)?
                            .connection_spend(connection_id);
                    NanoUsd(total_nano)
                }
            };
            if conn.budget.is_exceeded(current_spend) {
                return Err(format!(
                    "[SPEND CIRCUIT BREAKER]: Connection `{}` reached its {} budget limit of {} (accumulated: {}). Execution halted to protect your account balance.",
                    connection_id,
                    period.label(),
                    limit.format_usd(),
                    current_spend.format_usd(),
                ));
            }
        }
        Ok(())
    }

    fn record_spend(&self, connection_id: &str, model_id: &str, cost_nano: u64) {
        if let Err(error) =
            nuo_persistence::connection_usage::ConnectionUsage::record_spend_deferred(
                &self.0,
                connection_id,
                model_id,
                cost_nano,
            )
        {
            tracing::error!(%error,"cannot record connection spend");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_defaults_to_uncapped_turns() {
        assert_eq!(
            nuo_persistence::config::AgentConfig::default().hard_stop_turns,
            0
        );
    }
    #[test]
    fn session_budget_enforces_rate_card_and_realized_spend() {
        let _sandbox = crate::test_support::sandboxed_paths();
        crate::composition::provider_registry::init();

        let conn_name = "guarded-test-conn";
        let mut conns = nuo_persistence::connections::Connections::default();
        conns
            .connections
            .push(nuo_persistence::connections::Connection {
                name: conn_name.to_string(),
                provider: "google".to_string(),
                budget: nuo_protocol::ConnectionBudget::local(
                    0.05,
                    nuo_protocol::BudgetPeriod::Session,
                ),
                ..Default::default()
            });
        conns.save().unwrap();

        let usage = TokenUsage {
            prompt_tokens: 600_000,
            total_tokens: 600_000,
            ..Default::default()
        };
        assert!(
            ServerSpendPolicy(crate::test_support::database())
                .check_spend_budget(conn_name, "gemini-2.0-flash", NanoUsd::ZERO, &usage)
                .is_err()
        );
        let err = ServerSpendPolicy(crate::test_support::database())
            .check_spend_budget(conn_name, "gemini-2.0-flash", NanoUsd(60_000_000), &usage)
            .unwrap_err();
        assert!(err.contains("$0.05"), "{err}");
        assert!(
            ServerSpendPolicy(crate::test_support::database())
                .check_spend_budget(conn_name, "gemini-2.0-flash", NanoUsd(1), &usage)
                .is_ok()
        );
    }
}
