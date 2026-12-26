//! Port of apps/daemon/src/agent-profile/infra/hash.test.ts
use super::hook_item_id;
use rt::json::Value;
use serde_json::json;

fn id_of(event: &str, hook: Value) -> String {
    hook_item_id(event, hook.as_object().unwrap())
}

/// hookItemId hashes the normalized {matcher, handler} and ignores key order
#[test]
fn hook_item_id_hashes_the_normalized_matcher_and_handler_and_ignores_key_order() {
    let id = id_of("PreToolUse", json!({ "matcher": "Bash", "type": "command", "command": "echo hi", "timeoutSec": 5 }));
    // Persisted ID format from the profile design §4.3; literal SHA-256 vector.
    assert_eq!(id, "hook:PreToolUse:b976b1ed3ad45e74");
    assert_eq!(id_of("PreToolUse", json!({ "timeoutSec": 5, "command": "echo hi", "type": "command", "matcher": "Bash" })), id);
    // Event, matcher and handler each move the id.
    assert_ne!(id_of("PostToolUse", json!({ "matcher": "Bash", "type": "command", "command": "echo hi", "timeoutSec": 5 })), id);
    assert_ne!(id_of("PreToolUse", json!({ "matcher": "Edit", "type": "command", "command": "echo hi", "timeoutSec": 5 })), id);
    assert_ne!(id_of("PreToolUse", json!({ "matcher": "Bash", "type": "command", "command": "echo hi", "timeoutSec": 6 })), id);
    // No matcher, an empty one and null are the same (an unset optional field is not in the map at all).
    let bare = id_of("Stop", json!({ "command": "x" }));
    assert_eq!(id_of("Stop", json!({ "matcher": "", "command": "x" })), bare);
    assert_eq!(id_of("Stop", json!({ "matcher": null, "command": "x" })), bare);
}
