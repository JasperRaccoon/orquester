//! Port of packages/config/src/usage-prefs-migrate.test.ts
use super::test_support::same;
use super::*;
use rt::json::Value;
use serde_json::json;

fn prefs(value: Value) -> UsagePrefs {
    USAGE_PREFS_SCHEMA.parse_as(&value).unwrap()
}

/// legacy claude/codex booleans migrate into agents record
#[test]
fn legacy_booleans_migrate_into_the_agents_record() {
    let p = prefs(json!({ "enabled": true, "claude": true, "codex": false }));
    assert!(p.agents["claude"]);
    assert!(!p.agents["codex"]);
}

/// new agents record passes through
#[test]
fn new_agents_record_passes_through() {
    let p = prefs(json!({ "enabled": true, "agents": { "claude": false } }));
    assert!(!usage_agent_enabled(&p, "claude"));
    assert!(usage_agent_enabled(&p, "codex")); // unknown → default enabled
}

/// disabled master switch overrides per-agent
#[test]
fn disabled_master_switch_overrides_per_agent() {
    assert!(!usage_agent_enabled(&prefs(json!({ "enabled": false, "agents": { "claude": true } })), "claude"));
}

/// usage defaults and legacy app migration preserve supported chip preferences
#[test]
fn usage_defaults_preserve_supported_chip_preferences() {
    same(&create_default_app_config().usage, json!({ "enabled": true, "agents": {}, "chip": "busiest" }));
    assert_eq!(prefs(json!({ "enabled": false })).chip, UsageChip::Busiest);
    assert!(parse_app_config(&json!({ "version": 1 })).unwrap().usage.enabled);
    assert!(USAGE_PREFS_SCHEMA.parse(&json!({ "chip": "nope" })).is_err());
    assert_eq!(prefs(json!({ "chip": "grok" })).chip, UsageChip::Grok);
}
