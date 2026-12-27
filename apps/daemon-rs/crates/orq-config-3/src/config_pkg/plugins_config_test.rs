//! Port of packages/config/src/plugins-config.test.ts
use super::test_support::{plain, same, with};
use super::*;
use rt::json::{self, Value};
use serde_json::json;

/// The state of plugin `id` in a file whose `plugins` is `plugins`.
fn state(plugins: Value, id: &str) -> rt::Result<PluginState> {
    plugin_state_of(&parse_plugins_config(&json!({ "plugins": plugins }))?, id)
}
fn ts_rust(record: Value) -> rt::Result<PluginState> {
    state(json!({ "ts-rust": record }), "ts-rust")
}

/// plugin files live in the daemon dir
#[test]
fn plugin_files_live_in_the_daemon_dir() {
    assert_eq!(plugins_config_path("/base"), "/base/daemon/plugins.json");
    assert_eq!(ts_rust_plugin_dir("/base"), "/base/daemon/plugins/ts-rust");
    assert_eq!(ts_rust_preload_path("/base"), "/base/daemon/plugins/ts-rust/preload.cjs");
    assert_eq!(tsrs_engine_dir("/base"), "/base/daemon/plugins/ts-rust/tsrs");
}

/// a ts-rust record with an engine and tsrs's versions round-trips; a record without them still reads
#[test]
fn a_ts_rust_record_round_trips() {
    let record = json!({
        "enabled": true,
        "engine": "tsrs",
        "current": { "version": "0.7.0", "integrity": "sha512-a", "installedAt": "2026-10-14T10:00:00.000Z" },
        "previous": { "version": "0.6.0", "integrity": "sha512-b", "installedAt": "2026-10-13T10:00:00.000Z" },
        "skippedVersion": "0.6.1",
        "lastCheckAt": "2026-10-14T11:00:00.000Z",
        "lastError": { "at": "2026-10-14T11:00:00.000Z", "step": "download", "message": "timed out" },
        "tsrs": {
            "current": { "version": "0.16.0-ts7.1.0-dev.20260929", "integrity": "sha512-c", "installedAt": "2026-10-17T10:00:00.000Z" },
            "previous": { "version": "0.15.0", "integrity": "sha512-d", "installedAt": "2026-10-16T10:00:00.000Z" },
            "skippedVersion": "0.15.1",
            "lastCheckAt": "2026-10-17T11:00:00.000Z",
            "lastError": { "at": "2026-10-17T11:00:00.000Z", "step": "registry", "message": "ENOTFOUND" },
            "newer": true
        }
    });
    let state = ts_rust(record.clone()).unwrap();
    same(&state, record);
    assert_eq!(stored_ts_checker_engine(&state), Some(StoredTsCheckerEngine::Tsrs));
    assert_eq!(stored_ts_checker_engine(&ts_rust(json!({ "engine": "tsc-rs" })).unwrap()), Some(StoredTsCheckerEngine::TscRs));
    assert_eq!(stored_ts_checker_engine(&ts_rust(json!({ "enabled": true })).unwrap()), None);
}

/// an engine this build does not know reads as none and is kept; a malformed tsrs record is rejected
#[test]
fn an_unknown_engine_reads_as_none_and_is_kept() {
    for engine in [json!("tsgo"), json!(7), Value::Null, json!({ "id": "tsrs" })] {
        let state = ts_rust(json!({ "engine": engine })).unwrap();
        assert_eq!(stored_ts_checker_engine(&state), None, "{engine}");
        assert_eq!(state.engine, Some(engine));
    }
    assert!(ts_rust(json!({ "tsrs": "x" })).is_err());
    assert!(ts_rust(json!({ "tsrs": { "current": { "version": "" } } })).is_err());
}

/// an empty plugins.json reads as no plugin state
#[test]
fn an_empty_plugins_json_reads_as_no_plugin_state() {
    same(&create_default_plugins_config(), json!({ "version": 1, "plugins": {} }));
    same(&parse_plugins_config(&json!({})).unwrap(), json!({ "version": 1, "plugins": {} }));
    same(&plugin_state_of(&create_default_plugins_config(), "ts-rust").unwrap(), json!({}));
}

/// an older build's per-workspace list is read as it is, and never defaulted in
#[test]
fn an_older_builds_per_workspace_list_is_read_as_it_is() {
    for record in [json!({ "enabledWorkspaces": ["jaspersito"] }), json!({ "enabled": true })] {
        same(&ts_rust(record.clone()).unwrap(), record);
    }
}

/// unknown fields and unknown plugin ids written by other versions are kept
#[test]
fn unknown_fields_and_unknown_plugin_ids_are_kept() {
    let current = json!({ "version": "1.0.0", "integrity": "x", "installedAt": "t", "arch": "x64" });
    let parsed = parse_plugins_config(&json!({
        "version": 1,
        "future": { "a": 1 },
        "plugins": {
            "ts-rust": { "enabledWorkspaces": [], "channel": "next", "current": current },
            "other-plugin": { "enabledWorkspaces": ["w"], "extra": true },
            "knowledge-graph": { "enabled": true, "settings": { "concurrency": 2, "future": [1, 2] }, "other": "kept" }
        }
    }))
    .unwrap();
    let round_tripped = plain(&parsed);
    assert_eq!(round_tripped["future"], json!({ "a": 1 }));
    assert_eq!(round_tripped["plugins"]["ts-rust"]["channel"], "next");
    assert_eq!(round_tripped["plugins"]["ts-rust"]["current"]["arch"], "x64");
    assert_eq!(round_tripped["plugins"]["other-plugin"], json!({ "enabledWorkspaces": ["w"], "extra": true }));
    let knowledge = plugin_state_of(&parsed, "knowledge-graph").unwrap();
    assert_eq!(knowledge.settings, Some(json!({ "concurrency": 2, "future": [1, 2] })));
    assert_eq!(knowledge.extra["other"], "kept");
}

/// an unknown plugin id with any shape does not make the file unreadable, and round-trips verbatim
#[test]
fn an_unknown_plugin_id_with_any_shape_round_trips_verbatim() {
    let plugins = json!({ "future-plugin": { "enabledWorkspaces": "all", "nested": [1, { "deep": true }] }, "flag-plugin": true });
    let parsed = parse_plugins_config(&json!({ "version": 1, "plugins": plugins })).unwrap();
    assert_eq!(plain(&parsed)["plugins"], plugins);
    same(&plugin_state_of(&parsed, "ts-rust").unwrap(), json!({}));
}

/// a malformed plugins.json is rejected rather than read as empty
#[test]
fn a_malformed_plugins_json_is_rejected() {
    assert!(parse_plugins_config(&json!({ "version": 2 })).is_err());
    assert!(parse_plugins_config(&json!({ "version": 1, "plugins": ["ts-rust"] })).is_err());
}

/// a known plugin's malformed record is rejected where it is read
#[test]
fn a_known_plugins_malformed_record_is_rejected_where_it_is_read() {
    for record in [json!({ "enabledWorkspaces": "jaspersito" }), json!({ "enabled": "yes" }), json!({ "current": { "version": "" } }), json!("on")] {
        let config = parse_plugins_config(&json!({ "plugins": { "ts-rust": record } })).unwrap();
        assert!(plugin_state_of(&config, "ts-rust").is_err(), "{record}");
    }
}

/// The settings read from a record whose `settings` is `settings`, as the object TS gives.
fn knowledge(settings: Option<Value>) -> Value {
    let record = settings.map_or(json!({}), |settings| json!({ "settings": settings }));
    let read = stored_knowledge_settings(&state(json!({ "knowledge-graph": record }), "knowledge-graph").unwrap());
    let mut out = json::Map::new();
    if let Some(account_id) = read.account_id {
        out.insert("accountId".into(), account_id.into());
    }
    if let Some(policy) = &read.account_policy {
        out.insert("accountPolicy".into(), json::to_value(policy));
    }
    if let Some(model) = read.model {
        out.insert("model".into(), model.into());
    }
    if let Some(concurrency) = read.concurrency {
        out.insert("concurrency".into(), concurrency.into());
    }
    if let Some(relink) = read.relink {
        out.insert("relink".into(), relink.into());
    }
    out.into()
}

/// knowledge-graph settings read field by field; a bad value never makes the record unreadable
#[test]
fn knowledge_graph_settings_read_field_by_field() {
    let read = |settings: Value| knowledge(Some(settings));
    let good = json!({ "accountId": "acc-1", "model": "claude-sonnet-4-5", "concurrency": 3 });
    same(&read(with(good.clone(), json!({ "future": { "x": 1 } }))), good);
    same(&read(json!({ "accountId": null, "model": null })), json!({ "accountId": null, "model": null }));
    same(&read(json!({ "accountId": 7, "model": "", "concurrency": 2.5 })), json!({}));
    same(&read(json!("on")), json!({}));
    same(&knowledge(None), json!({}));
}

/// gpt-image settings read field by field; a bad value falls back without making the record unreadable
#[test]
fn gpt_image_settings_read_field_by_field() {
    let read = |settings: Value| stored_gpt_image_settings(&state(json!({ "gpt-image": { "settings": settings } }), "gpt-image").unwrap());
    let project = json!({ "account": "acc-1", "saveTo": { "kind": "project", "folder": "assets/img" } });
    same(&read(with(project.clone(), json!({ "future": 1 }))), project);
    let chat = json!({ "account": "auto", "saveTo": { "kind": "chat" } });
    same(&read(chat.clone()), chat);
    // An unsafe folder keeps the project save, without the folder (the daemon's default then applies).
    for folder in [json!("../out"), json!("/etc"), json!("a/../b"), json!("a//b"), json!("a\\b"), json!(""), json!(7)] {
        same(&read(json!({ "saveTo": { "kind": "project", "folder": folder } })), json!({ "saveTo": { "kind": "project" } }));
    }
    same(&read(json!({ "account": "", "saveTo": { "kind": "disk" } })), json!({}));
    same(&read(json!({ "account": 3, "saveTo": "project" })), json!({}));
    same(&read(json!("on")), json!({}));
}

/// knowledge-graph settings read the account policy field by field, keeping unknown keys
#[test]
fn knowledge_graph_settings_read_the_account_policy_field_by_field() {
    let read = |settings: Value| knowledge(Some(settings));
    let defaults =
        json!({ "strategy": "least-used", "includeSystem": false, "soonestResetWindow": "weekly", "leastUsedMetric": "max", "unknownUsage": "last" });
    // A full, valid policy reads as stored.
    let full = json!({
        "accountId": "acc-2",
        "accountPolicy": {
            "strategy": "fixed",
            "accounts": ["acc-2", "system"],
            "includeSystem": true,
            "maxSessionPct": 80,
            "maxWeeklyPct": 90,
            "scoped": [{ "label": "Fable", "maxPct": 70, "onlyForModels": ["opus"] }],
            "soonestResetWindow": "session",
            "leastUsedMetric": "weekly",
            "unknownUsage": "exclude"
        }
    });
    same(&read(full.clone()), full);
    // An empty object is the policy's defaults; no accountPolicy is none (the caller maps accountId).
    same(&read(json!({ "accountPolicy": {} })), json!({ "accountPolicy": defaults }));
    same(&read(json!({ "accountId": null })), json!({ "accountId": null }));
    // Bad fields read as their defaults, bad list items are left out, unknown keys are kept.
    let odd = json!({
        "strategy": "round-robin",
        "accounts": ["acc-1", 7, "", "acc-3"],
        "includeSystem": "yes",
        "maxSessionPct": 140,
        "maxWeeklyPct": 50,
        "scoped": [{ "label": "Fable", "maxPct": 60 }, { "label": "", "maxPct": 10 }, "x"],
        "unknownUsage": "skip",
        "future": { "x": 1 }
    });
    let kept = json!({ "accounts": ["acc-1", "acc-3"], "maxWeeklyPct": 50, "scoped": [{ "label": "Fable", "maxPct": 60 }], "future": { "x": 1 } });
    same(&read(json!({ "accountPolicy": odd }))["accountPolicy"], with(defaults, kept));
    // A policy that is not an object reads as absent.
    for policy in [json!("fixed"), Value::Null, json!([1]), json!(3)] {
        same(&read(json!({ "accountPolicy": policy })), json!({}));
    }
}
