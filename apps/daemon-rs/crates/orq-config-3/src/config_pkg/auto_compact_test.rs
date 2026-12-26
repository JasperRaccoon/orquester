//! Port of packages/config/src/auto-compact.test.ts
use super::test_support::{same, with, without};
use super::*;
use serde_json::json;

/// an unreadable autocompact limit is dropped alone, never the rest of the file
#[test]
fn an_unreadable_autocompact_limit_is_dropped_alone() {
    let agents = parse_app_config(&json!({
        "agents": {
            "claudeTimeoutMinutes": 12,
            "autoCompactLimits": {
                "claude": { "claude-opus-5-6": 800_000, "low": 99_999, "half": 200_000.5, "text": "300000" },
                "codex": { "none": 5 },
                "grok": "nope"
            }
        }
    }))
    .unwrap()
    .agents;
    assert_eq!(agents.claude_timeout_minutes, 12);
    same(&agents.auto_compact_limits, json!({ "claude": { "claude-opus-5-6": 800_000 } }));
    assert!(parse_app_config(&json!({ "agents": { "autoCompactLimits": [1] } })).unwrap().agents.auto_compact_limits.is_empty());
    // Never an inherited key.
    assert!(auto_compact_limits_for(&agents, "toString").is_empty());
}

/// a write takes a limit away, and a client that knows no limits keeps them
#[test]
fn a_write_takes_a_limit_away_and_an_older_client_keeps_them() {
    let limits = json!({ "claude": { "a": 200_000, "b": 300_000 } });
    let agents = with(AGENT_PREFS_SCHEMA.parse(&json!({})).unwrap(), json!({ "autoCompactLimits": limits }));
    let stored = json!({ "version": 1, "agents": agents });
    let fewer = with(agents.clone(), json!({ "autoCompactLimits": { "claude": { "b": 300_000 } } }));
    let cleared = apply_app_config_update(&stored, &json!({ "agents": fewer })).unwrap();
    same(&cleared.config.agents.auto_compact_limits, json!({ "claude": { "b": 300_000 } }));
    let older = without(agents, "autoCompactLimits");
    same(&apply_app_config_update(&stored, &json!({ "agents": older })).unwrap().config.agents.auto_compact_limits, limits);
}
