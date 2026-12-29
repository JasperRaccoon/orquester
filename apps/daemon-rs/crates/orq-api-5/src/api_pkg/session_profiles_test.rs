//! Port of packages/api/src/session-profiles.test.ts
use super::*;
use serde_json::json;

/// encodes ids into their paths
#[test]
fn encodes_ids_into_their_paths() {
    assert_eq!(session_profile_routes::item("p 1", "a/b"), "/api/session-profiles/p%201/items/a%2Fb");
}

/// validates scopes: non-empty, known agents, one agent for plugins and hooks, no OpenCode hooks
#[test]
fn validates_scopes() {
    use SessionProfileItemKind::{Hook, Mcp, Plugin, Skill};
    let valid = |kind, scope: Value| assert_eq!(session_profile_scope_problem(kind, &scope), None, "{scope}");
    let refused = |kind, scope: Value, why: &str| {
        let problem = session_profile_scope_problem(kind, &scope).unwrap();
        assert!(problem.contains(why), "{scope}: {problem}");
    };
    valid(Skill, json!("all"));
    valid(Mcp, json!(["claude", "grok"]));
    refused(Skill, json!([]), "non-empty");
    refused(Skill, json!(["cursor"]), "unknown agent");
    refused(Skill, json!(["claude", "claude"]), "twice");
    refused(Plugin, json!("all"), "exactly one agent");
    refused(Hook, json!(["claude", "codex"]), "exactly one agent");
    valid(Plugin, json!(["opencode"]));
    refused(Hook, json!(["opencode"]), "no hooks");
}
