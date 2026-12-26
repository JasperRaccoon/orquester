//! Port of apps/daemon/src/agent-host/adapters/grok/probe.test.ts
//!
//! The Grok catalogue as `initialize._meta.modelState` states it: models, defaults and windows.
use super::*;

/// each model carries its `totalContextTokens` as its context window, when it states one
#[test]
fn each_model_carries_its_context_window_when_it_states_one() {
    let initialize: InitializeResponse = json::from_value(json!({
        "protocolVersion": 1,
        "_meta": {
            "modelState": {
                "currentModelId": "grok-code",
                "availableModels": [
                    { "modelId": "grok-code", "name": "Grok Code", "_meta": { "totalContextTokens": 500_000 } },
                    { "modelId": "grok-mini", "name": "Grok Mini", "_meta": { "totalContextTokens": "lots" } },
                    { "modelId": "grok-old", "name": "Grok Old", "_meta": { "totalContextTokens": 0 } },
                    { "modelId": "grok-bare", "name": "Grok Bare" }
                ]
            }
        }
    }))
    .unwrap();
    let models = models_from_initialize(&initialize);
    let rows: Vec<_> =
        models.iter().map(|model| (model.slug.as_str(), model.context_window, model.is_default == Some(true), model.auto_compact.clone())).collect();
    let auto_compact = ProviderModelAutoCompact { key: "grok-code".into(), max_tokens: Some(475_000), default_tokens: Some(425_000), origin: rt::Origin::new() };
    assert_eq!(
        rows,
        [
            ("grok-code", Some(500_000), true, Some(auto_compact)),
            ("grok-mini", None, false, None),
            ("grok-old", None, false, None),
            ("grok-bare", None, false, None),
        ]
    );
}
