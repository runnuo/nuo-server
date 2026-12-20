//! Construct a vendor client for a resolved server channel.
pub mod catalog;
use crate::catalog::{Channel, Transport};
pub use catalog::fetch_remote_catalog;
use nuo_model_wire::adapters::{
    AnthropicMessagesProvider, GoogleInteractionsProvider, GoogleProvider,
    OpenAiChatCompletionsProvider, OpenAiResponsesProvider, ThinkingConfig,
};
use std::sync::Arc;

pub fn build_adapter(
    channel: &Channel,
    entry_id: &str,
    session_id: Option<&str>,
    plugin_pipeline: Option<nuo_model_wire::ProviderPipeline>,
    transport_profile: nuo_protocol::TransportProfile,
) -> Arc<dyn nuo_protocol::Provider> {
    let credentials = channel.credentials_source();
    let prompt_cache = nuo_model_wire::PromptCacheConfig::new(
        channel.prompt_cache.clone(),
        channel.prompt_cache_preference,
        session_id.map(str::to_string),
    );
    match &channel.transport {
        Transport::GoogleGenerateContent {
            base_url,
            dialect,
            user_agent,
            headers,
        } => {
            let capabilities = channel.capabilities();
            let effective_effort = channel.effective_effort(&capabilities);
            let mut provider =
                GoogleProvider::with_credentials(credentials, channel.model.clone(), base_url)
                    .with_user_agent(user_agent)
                    .with_headers(headers.clone())
                    .with_session_headers(channel.session_headers.clone())
                    .with_realm_headers(channel.realm_headers.clone())
                    .with_reasoning_effort(effective_effort)
                    .with_model_capabilities(capabilities)
                    .with_prompt_cache(prompt_cache)
                    .with_dialect(*dialect)
                    .with_id(entry_id.to_string())
                    .with_retry_profile(channel.retry_profile)
                    .with_transport_profile(transport_profile);
            if let Some(pipeline) = plugin_pipeline {
                provider = provider.with_pipeline(pipeline);
            }
            if let Some(sid) = session_id {
                provider = provider.with_session_id(sid);
            }
            Arc::new(provider)
        }
        Transport::GoogleInteractions {
            base_url,
            dialect: _,
            user_agent,
            headers,
        } => {
            let capabilities = channel.capabilities();
            let effective_effort = channel.effective_effort(&capabilities);
            let mut provider = GoogleInteractionsProvider::with_credentials(
                credentials,
                channel.model.clone(),
                base_url,
            )
            .with_user_agent(user_agent)
            .with_headers(headers.clone())
            .with_session_headers(channel.session_headers.clone())
            .with_realm_headers(channel.realm_headers.clone())
            .with_reasoning_effort(effective_effort)
            .with_model_capabilities(capabilities)
            .with_prompt_cache(prompt_cache)
            .with_id(entry_id.to_string())
            .with_retry_profile(channel.retry_profile)
            .with_transport_profile(transport_profile);
            if let Some(sid) = session_id {
                provider = provider.with_session_id(sid);
            }
            Arc::new(provider)
        }
        Transport::AnthropicMessages {
            base_url,
            dialect,
            user_agent,
            headers,
        } => {
            let mut provider = AnthropicMessagesProvider::with_credentials(
                credentials,
                channel.model.clone(),
                base_url,
            )
            .with_user_agent(user_agent)
            .with_headers(headers.clone())
            .with_session_headers(channel.session_headers.clone())
            .with_realm_headers(channel.realm_headers.clone())
            .with_id(entry_id.to_string())
            .with_retry_profile(channel.retry_profile)
            .with_transport_profile(transport_profile);
            if let Some(sid) = session_id {
                provider = provider.with_session_id(sid);
            }
            // The per-model synchronous output limit is the surface's declaration
            // (its package's baseline row), so the capability view already carries
            // it; a protocol crate keeps no vendor table of its own.
            let capabilities = channel.capabilities();
            if let Some(max_tokens) = capabilities.max_output_tokens {
                provider = provider.with_max_tokens(max_tokens);
            }
            let mut cfg = ThinkingConfig::for_model(&nuo_protocol::model::resolve(&channel.model));
            if channel.thinking_state(&capabilities).unwrap_or(false) {
                cfg = cfg.with_mode(nuo_protocol::ReasoningMode::Adaptive);
            }
            if let Some(effort) = channel.effective_effort(&capabilities) {
                cfg = cfg.with_effort(effort);
            }
            provider = provider
                .with_thinking(cfg)
                .with_model_capabilities(capabilities)
                .with_prompt_cache(prompt_cache)
                .with_dialect(*dialect);
            Arc::new(provider)
        }
        Transport::OpenAiChatCompletions {
            base_url,
            dialect,
            user_agent,
            headers,
        } => {
            let capabilities = channel.capabilities();
            let effective_effort = channel.effective_effort(&capabilities);
            let (catalog_source, display_name) = channel.catalog_provenance();
            let mut provider = OpenAiChatCompletionsProvider::with_credentials(
                credentials,
                channel.model.clone(),
                base_url,
            )
            .with_user_agent(user_agent)
            .with_headers(headers.clone())
            .with_session_headers(channel.session_headers.clone())
            .with_realm_headers(channel.realm_headers.clone())
            .with_reasoning_effort(effective_effort)
            .with_prompt_cache(prompt_cache)
            .with_model_capabilities(capabilities)
            .with_dialect(*dialect)
            .with_catalog_provenance(catalog_source, display_name)
            .with_id(entry_id.to_string())
            .with_retry_profile(channel.retry_profile)
            .with_transport_profile(transport_profile);
            if let Some(pipeline) = plugin_pipeline {
                provider = provider.with_pipeline(pipeline);
            }
            if let Some(sid) = session_id {
                provider = provider.with_session_id(sid);
            }
            Arc::new(provider)
        }
        Transport::OpenAiResponses {
            base_url,
            dialect,
            state,
            user_agent,
            headers,
        } => {
            let capabilities = channel.capabilities();
            let effective_effort = channel.effective_effort(&capabilities);
            let store = state.is_stored() && dialect.supports_store();
            let mut provider = OpenAiResponsesProvider::with_credentials(
                credentials,
                channel.model.clone(),
                base_url,
            )
            .with_user_agent(user_agent)
            .with_headers(headers.clone())
            .with_session_headers(channel.session_headers.clone())
            .with_realm_headers(channel.realm_headers.clone())
            .with_reasoning_effort(effective_effort)
            .with_model_capabilities(capabilities)
            .with_prompt_cache(prompt_cache)
            .with_dialect(*dialect)
            .with_store(store)
            .with_id(entry_id.to_string())
            .with_retry_profile(channel.retry_profile)
            .with_transport_profile(transport_profile);
            if let Some(sid) = session_id {
                provider = provider.with_session_id(sid);
            }
            Arc::new(provider)
        }
    }
}
