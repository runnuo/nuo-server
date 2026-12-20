//! Agent-context helpers extracted from `main.rs`: resolving the active
//! model's context window and re-seeding the mid-turn prune threshold after a
//! provider/model switch. Pure reads of the live [`Agent`] + [`Config`].

use nuo_agent::Agent;
use nuo_persistence::config::Config;
use nuo_persistence::thread::ThreadSession;
use std::sync::Arc;

/// Resolve the active channel's context window (tokens) from the live provider.
/// A trusted remote catalogue wins over the static model baseline; `0` means
/// neither source knows the window and the compaction policy substitutes its
/// conservative fallback at resolve time.
pub fn active_context_window(agent: &Agent) -> usize {
    agent.provider.model_capabilities().context_window
}

/// Re-seed the agent's model-relative context controls.
///
/// Called at startup and after every provider/model switch so the mid-turn prune
/// threshold tracks the live model's window instead of a frozen budget.
pub fn reseed_context_policy(agent: &Agent) {
    let window = active_context_window(agent);
    let budget = nuo_context::budget::ContextProjectionSettings::for_window(window).budget;
    agent.set_context_prune_threshold(budget.prune_threshold_tokens);
    // The byte ceiling is the *other* half of the same request budget. Both
    // limits describe the live route, so they are seeded together: a model
    // switch that refreshed only the token threshold would leave a 55 MB body
    // gate pointing at the previous route.
    agent.set_request_body_limit(budget.max_request_body_bytes);
}

/// Capture the live provider, never the owning agent. Capturing the agent
/// creates an Agent -> gate -> settings -> Agent cycle on every session.
pub fn install_projection_gate(agent: &Agent, session: &Arc<ThreadSession>) {
    let provider = agent.provider.clone();
    let settings = Arc::new(move || {
        nuo_context::budget::ContextProjectionSettings::for_window(
            provider.model_capabilities().context_window,
        )
    });
    agent.set_context_projection_gate(Some(Arc::new(
        nuo_agent::PruningProjectionGate::new(
            crate::hosting::agent_adapters::ThreadSessionAdapter::into_port(Arc::clone(session)),
            settings,
            agent.token_weights_handle(),
            Some(agent.provider.clone()),
        )
        .with_observers(agent.compaction_observers()),
    )));
}

/// Re-seed the per-model tool-variant selection so the resolved toolset (and
/// the schemas sent to the provider) always track the live model. Called at
/// startup and after every provider/model switch. A model with no
/// `[tool_variants.<id>]` entry gets an empty map, realizing every capability
/// with its default variant.
pub fn reseed_tool_variants(agent: &Agent, config: &Config) {
    let model = agent.provider.model();
    agent.set_variant_selection(config.tool_variants.for_model(&model).clone());
}

/// Re-seed the user instruction source and the provider-type fact for the
/// active route. Called at startup and after every provider/model
/// switch; prompt composition itself never reads the connections store.
///
/// Also seeds the declared answer language. It is a session fact, not
/// a route fact, but it rides this function because this is the one place the
/// live config is folded into a live agent, and two seed paths for one prompt
/// input is how they drift.
pub fn reseed_instructions(agent: &Agent, config: &Config) {
    agent.set_user_instructions(config.instructions.scoped());
    agent.set_response_language(config.response_language.clone());
    let provider_id = agent.provider.provider_id();
    let provider_kind = nuo_persistence::connections::Connections::load()
        .get(&provider_id)
        .map(|connection| connection.provider.clone());
    agent.set_instruction_provider_kind(provider_kind);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn reseed_instructions_populates_agent_from_config() {
        let provider = Arc::new(nuo_protocol::unavailable::NoProvider);
        let agent = Agent::new(provider, Vec::new(), nuo_protocol::AgentIdentity::default());

        let mut config = Config::default();
        config
            .instructions
            .user
            .push(nuo_persistence::config::UserInstructionConfig {
                text: "Speak plain Chinese.".to_string(),
                ..Default::default()
            });

        reseed_instructions(&agent, &config);
        let mut messages = Vec::new();
        agent.prepare_request_messages_debug(&mut messages);
        assert!(
            messages[0].content.contains("Speak plain Chinese."),
            "{}",
            messages[0].content
        );
    }

    #[tokio::test]
    async fn projection_gate_releases_agent_and_session_on_teardown() {
        let tmp = tempfile::tempdir().unwrap();
        let session = Arc::new(ThreadSession::for_path(tmp.path().join("session.json")));
        let agent = Arc::new(Agent::new(
            Arc::new(nuo_protocol::unavailable::NoProvider),
            vec![],
            nuo_protocol::AgentIdentity::default(),
        ));
        install_projection_gate(&agent, &session);
        let owner = Arc::downgrade(&agent);
        let store = Arc::downgrade(&session);
        drop(session);
        drop(agent);
        assert!(owner.upgrade().is_none());
        assert!(store.upgrade().is_none());
    }
}
