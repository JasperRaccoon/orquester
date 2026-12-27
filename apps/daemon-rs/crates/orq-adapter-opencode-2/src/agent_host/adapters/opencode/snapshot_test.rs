//! Port of apps/daemon/src/agent-host/adapters/opencode/snapshot.test.ts
//!
//! The OpenCode catalogue's context windows: the `limit.context` the meter divides by.
use super::*;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClientOptions;
use rt::fetch::{Response, fetch_fn};
use rt::url::Url;
use serde_json::json;

/// each connected model carries its `limit.context` as its context window, when it states one
#[test]
fn each_connected_model_carries_its_limit_context_as_its_context_window() {
    let providers = json!({
        "all": [
            {
                "id": "local",
                "name": "Local",
                "models": {
                    "small": { "id": "small", "name": "Small", "limit": { "context": 32_768, "output": 4_096 } },
                    "nolimit": { "id": "nolimit", "name": "No limit" },
                    "zero": { "id": "zero", "name": "Zero", "limit": { "context": 0 } }
                }
            }
        ],
        "connected": ["local"],
        "default": {}
    });
    let inventory = OpenCodeInventory { providers: serde_json::from_value(providers).unwrap(), ..Default::default() };
    let models = build_snapshot(BuildSnapshotInput::new("1.18.32", "2026-10-22T00:00:00.000Z", &inventory)).models;
    assert_eq!(
        models.iter().map(|model| (model.slug.as_str(), model.context_window)).collect::<Vec<_>>(),
        [("local/nolimit", None), ("local/small", Some(32_768)), ("local/zero", None)]
    );
    // The meter's denominators agree.
    assert_eq!(model_context_limits(&inventory.providers).get("local/small"), Some(&32_768));
}

/// A client whose server answers a path with what `answers` has for it, and 500 for any other.
fn client(answers: Value) -> OpenCodeClient {
    let transport = fetch_fn(move |url, _| {
        let answer = Url::parse(&url).map(|url| answers.get(url.pathname()).cloned());
        async move {
            match answer? {
                Some(answer) => Response::from_json(&answer, 200),
                None => Response::new("broken", 500),
            }
        }
    });
    OpenCodeClient::new(OpenCodeClientOptions {
        base_url: "http://opencode.test".into(),
        directory: "/repo".into(),
        fetch_impl: Some(transport),
        ..Default::default()
    })
}

/// A failed read costs only its own list, and an odd entry only itself.
#[rt::test]
async fn a_failed_read_or_an_odd_entry_costs_only_itself() {
    let client = client(json!({
        "/provider": {
            "all": [null, { "id": "bare" }, { "id": "local", "name": 5, "models": {
                "odd": 7,
                "nameless": { "id": "nameless" },
                "good": { "id": "good", "name": " Good ", "limit": { "context": "many" }, "variants": { "high": null, "low": { "reasoning": { "effort": "tiny" } } } }
            } }],
            "connected": ["local", "bare"],
            "default": { "other": null, "local": "good" }
        },
        "/agent": "none",
        "/skill": [7, ["listed", "", "/listed"], { "name": "b", "location": "/b" }, { "name": "a", "location": "/a", "description": " A " }, { "name": "lost" }]
    }));
    let inventory = load_open_code_inventory(&client).await;
    assert_eq!((inventory.agents.len(), inventory.commands.len()), (0, 0));
    let snapshot = build_snapshot(BuildSnapshotInput::new("1.18.32", "2026-10-22T00:00:00.000Z", &inventory));
    assert_eq!(
        rt::json::to_value(&snapshot.models),
        json!([{
            "slug": "local/good",
            "name": "Good",
            "isDefault": true,
            "capabilities": { "optionDescriptors": [{
                "id": "variant",
                "label": "Reasoning",
                "type": "select",
                "options": [{ "id": "high", "label": "High" }, { "id": "low", "label": "Low", "description": "Reasoning effort: tiny" }]
            }] }
        }])
    );
    assert_eq!(
        rt::json::to_value(&snapshot.skills),
        json!([
            { "name": "a", "path": "/a", "enabled": true, "description": "A", "shortDescription": "A" },
            { "name": "b", "path": "/b", "enabled": true }
        ])
    );
}

/// A thread's catalog is none only when neither list answered.
#[rt::test]
async fn a_catalog_is_none_only_when_neither_list_answered() {
    assert_eq!(load_open_code_catalog(&client(json!({}))).await, None);
    let commands_only = load_open_code_catalog(&client(json!({ "/command": "odd" }))).await;
    assert_eq!(commands_only, Some(SessionCatalog { slash_commands: synthesised_commands(), skills: vec![] }));
}
