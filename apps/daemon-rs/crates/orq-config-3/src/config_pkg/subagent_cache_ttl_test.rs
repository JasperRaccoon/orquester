//! Port of packages/config/src/subagent-cache-ttl.test.ts
use super::test_support::{same, with};
use super::*;
use rt::json::Value;
use serde_json::json;

fn mode(value: Value) -> rt::Result<SubagentCacheTtlMode> {
    Ok(parse_app_config(&json!({ "agents": { "claudeSubagentCacheTtl": value } }))?.agents.claude_subagent_cache_ttl)
}

/// the subagent cache lifetime defaults to auto
#[test]
fn the_subagent_cache_lifetime_defaults_to_auto() {
    assert_eq!(create_default_app_config().agents.claude_subagent_cache_ttl, SubagentCacheTtlMode::Auto);
    let config = parse_app_config(&json!({ "agents": { "claudeTimeoutMinutes": 10 } })).unwrap();
    assert_eq!(config.agents.claude_subagent_cache_ttl, SubagentCacheTtlMode::Auto);
}

/// each subagent cache lifetime mode is preserved and anything else is rejected
#[test]
fn each_mode_is_preserved_and_anything_else_is_rejected() {
    for name in ["auto", "1h", "5m"] {
        assert_eq!(mode(json!(name)).unwrap().as_str(), name);
    }
    assert!(mode(json!("2h")).is_err());
    assert!(mode(json!(true)).is_err());
}

/// the auto decision is kept in the daemon dir
#[test]
fn the_auto_decision_is_kept_in_the_daemon_dir() {
    assert_eq!(subagent_cache_ttl_state_file("/base"), "/base/daemon/subagent-cache-ttl.json");
}

/// a stored auto decision round-trips
#[test]
fn a_stored_auto_decision_round_trips() {
    let state = json!({
        "version": 1,
        "ttl": "1h",
        "checkedAt": 1_000,
        "nextCheckAt": 2_000,
        "outcome": "hold",
        "requests": 900,
        "changePct": -3.2
    });
    same(&parse_subagent_cache_ttl_state(&state), state.clone());
    let unjudged = with(state, json!({ "outcome": "insufficient", "changePct": null }));
    same(&parse_subagent_cache_ttl_state(&unjudged), unjudged.clone());
}

/// a stored auto decision that cannot be trusted reads as none
#[test]
fn a_stored_auto_decision_that_cannot_be_trusted_reads_as_none() {
    let state = json!({ "version": 1, "ttl": "1h", "checkedAt": 1, "nextCheckAt": 2, "outcome": "1h", "requests": 1, "changePct": 0 });
    assert!(parse_subagent_cache_ttl_state(&state).is_some());
    for bad in [
        Value::Null,
        json!("1h"),
        with(state.clone(), json!({ "version": 2 })),
        with(state.clone(), json!({ "ttl": "30m" })),
        with(state.clone(), json!({ "checkedAt": "soon" })),
    ] {
        assert_eq!(parse_subagent_cache_ttl_state(&bad), None, "{bad}");
    }
}
