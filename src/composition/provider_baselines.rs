//! Baselines for case-sensitive model ids used by custom OpenAI-compatible
//! routes. Custom connections are declarations, not provider presets.

use nuo_protocol::Model;
use nuo_protocol::reasoning::ReasoningSupport;

use nuo_model_routing::effort_ladders;

pub const MODELS: &[Model] = &[
    Model {
        id: "GLM-5.2",
        family: "glm",
        context_window: 200_000,
        thinking: ReasoningSupport::ReasoningContent,
        tool_call: true,
        vision: Some(false),
        effort_levels: effort_ladders::LOW_HIGH_XHIGH_MAX,
        wire_entities: None,
    },
    Model {
        id: "Deepseek-v4-flash",
        family: "deepseek",
        context_window: 200_000,
        thinking: ReasoningSupport::ReasoningContent,
        tool_call: true,
        vision: Some(false),
        effort_levels: effort_ladders::LOW_HIGH_MAX,
        wire_entities: None,
    },
];

inventory::submit!(nuo_protocol::model::BaselineModels(MODELS));

#[cfg(test)]
mod tests {
    /// Model ids are case-sensitive, and the cased row is a *different* id from
    /// the provider's own lowercase one. The provider's row arrives with its
    /// package, so the test installs the shipped set first: comparing against an
    /// unregistered lowercase id would make "they differ" true for the wrong
    /// reason.
    #[test]
    fn cased_third_party_ids_remain_exact() {
        crate::composition::provider_registry::init();
        let cased = nuo_protocol::model::resolve("GLM-5.2");
        let lowercase = nuo_protocol::model::resolve("glm-5.2");
        assert_eq!(
            cased.context_window, 200_000,
            "the cased custom-route row keeps its own window"
        );
        assert_eq!(
            lowercase.context_window, 1_000_000,
            "the packaged GLM surface declares its own row"
        );
        assert_ne!(cased.id, lowercase.id);
    }
}
