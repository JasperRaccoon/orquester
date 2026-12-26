//! Port of packages/config/src/idle-compaction.test.ts
use super::test_support::same;
use super::*;
use rt::json::Value;
use serde_json::json;

fn prefs(value: Value) -> AgentPrefs {
    AGENT_PREFS_SCHEMA.parse_as(&value).unwrap()
}

/// idle compaction defaults to T3 Code's 'when you return', also for an app.json without it
#[test]
fn idle_compaction_defaults_to_when_you_return() {
    assert_eq!(prefs(json!({})).claude_idle_compaction, IdleCompactionMode::OnReturn);
    assert!(prefs(json!({})).claude_idle_compaction_by_account.is_empty());
    let config = parse_app_config(&json!({ "agents": { "autoResumeLimitedChats": false } })).unwrap();
    assert_eq!(config.agents.claude_idle_compaction, IdleCompactionMode::OnReturn);
}

/// a mode another version wrote reads as the default instead of failing the whole file
#[test]
fn a_mode_another_version_wrote_reads_as_the_default() {
    let agents = parse_app_config(&json!({
        "agents": {
            "claudeIdleCompaction": "whenever",
            "claudeTimeoutMinutes": 12,
            "claudeIdleCompactionByAccount": { "acc1": "off", "acc2": "sometimes", "acc3": 4, "system": "beforeCacheExpires" }
        }
    }))
    .unwrap()
    .agents;
    assert_eq!(agents.claude_idle_compaction, IdleCompactionMode::OnReturn);
    // The other settings survive.
    assert_eq!(agents.claude_timeout_minutes, 12);
    // Only the readable overrides are kept.
    same(&agents.claude_idle_compaction_by_account, json!({ "acc1": "off", "system": "beforeCacheExpires" }));
    let bad = parse_app_config(&json!({ "agents": { "claudeIdleCompactionByAccount": "nope" } })).unwrap();
    assert!(bad.agents.claude_idle_compaction_by_account.is_empty());
}

/// an account's override wins over the default; an account without one follows it
#[test]
fn an_accounts_override_wins_over_the_default() {
    let prefs = prefs(json!({
        "claudeIdleCompaction": "beforeCacheExpires",
        "claudeIdleCompactionByAccount": { "acc1": "off", "system": "onReturn" }
    }));
    assert_eq!(resolve_idle_compaction(&prefs, "acc1"), IdleCompactionMode::Off);
    assert_eq!(resolve_idle_compaction(&prefs, "system"), IdleCompactionMode::OnReturn);
    assert_eq!(resolve_idle_compaction(&prefs, "acc2"), IdleCompactionMode::BeforeCacheExpires);
    // Never an inherited key.
    assert_eq!(resolve_idle_compaction(&prefs, "toString"), IdleCompactionMode::BeforeCacheExpires);
}

/// an older client's whole `agents` write keeps the idle-compaction settings it does not know
#[test]
fn an_older_clients_whole_agents_write_keeps_the_settings_it_does_not_know() {
    let stored = json!({
        "version": 1,
        "useTitlebar": false,
        "futureTopLevel": { "kept": true },
        "agents": {
            "claudeTimeoutMinutes": 30,
            "claudeIdleCompaction": "beforeCacheExpires",
            "claudeIdleCompactionByAccount": { "acc1": "off" },
            "futureAgentField": 7
        }
    });
    // What a client from before the setting sends when the user toggles another agent setting.
    let older_client = json!({ "agents": { "claudeTimeoutMinutes": 12, "continueThreadsAfterRestart": true } });
    let AppConfigUpdate { config, stored: written } = apply_app_config_update(&stored, &older_client).unwrap();
    assert_eq!(config.agents.claude_timeout_minutes, 12);
    assert!(config.agents.continue_threads_after_restart);
    assert_eq!(config.agents.claude_idle_compaction, IdleCompactionMode::BeforeCacheExpires);
    same(&config.agents.claude_idle_compaction_by_account, json!({ "acc1": "off" }));
    // Fields this build does not know survive in the file, at both levels; untouched ones stay.
    assert_eq!(written["agents"]["futureAgentField"], 7);
    assert_eq!(written["futureTopLevel"], json!({ "kept": true }));
    assert_eq!(written["useTitlebar"], false);
    // Read back, the file still parses for this build, and for an older one, which ignores what it does not know.
    let written = Value::Object(written);
    assert_eq!(parse_app_config(&written).unwrap().agents.claude_idle_compaction, IdleCompactionMode::BeforeCacheExpires);
    let older_schema = AGENT_PREFS_SCHEMA.pick(["claudeTimeoutMinutes", "continueThreadsAfterRestart"]);
    same(&older_schema.parse(&written["agents"]).unwrap(), json!({ "claudeTimeoutMinutes": 12, "continueThreadsAfterRestart": true }));
}

/// a field the body names wins, a record field is replaced whole, and an invalid update throws
#[test]
fn a_field_the_body_names_wins_and_a_record_field_is_replaced_whole() {
    let stored = json!({ "agents": { "claudeIdleCompactionByAccount": { "acc1": "off", "acc2": "onReturn" } } });
    let update = json!({ "agents": { "claudeIdleCompaction": "off", "claudeIdleCompactionByAccount": { "acc2": "onReturn" } } });
    let config = apply_app_config_update(&stored, &update).unwrap().config;
    assert_eq!(config.agents.claude_idle_compaction, IdleCompactionMode::Off);
    // Removing an account's override works: the record is the client's whole.
    same(&config.agents.claude_idle_compaction_by_account, json!({ "acc2": "onReturn" }));
    assert!(apply_app_config_update(&stored, &json!({ "agents": { "claudeTimeoutMinutes": 99 } })).is_err());
    // No file yet: the update over the defaults.
    assert!(!apply_app_config_update(&Value::Null, &json!({ "useTitlebar": false })).unwrap().config.use_titlebar);
}
