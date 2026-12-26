//! Port of apps/daemon/src/agent-host/adapters/opencode/snapshot.test.ts
//!
//! The OpenCode catalogue's context windows: the `limit.context` the meter divides by.
use super::{BuildSnapshotInput, OpenCodeInventory, build_snapshot, model_context_limits};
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
