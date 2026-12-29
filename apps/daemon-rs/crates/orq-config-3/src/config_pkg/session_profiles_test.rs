//! Port of packages/config/src/session-profiles.test.ts
use super::test_support::{same, with};
use super::*;
use rt::json::{self, Value};
use rt::re;
use serde_json::json;

fn manifest(fields: Value) -> Value {
    let manifest = json!({
        "version": 1,
        "id": "p1",
        "name": "Developer",
        "description": "",
        "revision": 3,
        "createdAt": "2026-10-18T00:00:00.000Z",
        "updatedAt": "2026-10-18T00:00:00.000Z",
        "settings": { "claudeWorkflowTool": false, "futureSetting": { "a": 1 } },
        "futureTopLevel": ["kept"],
        "items": [
            { "id": "s1", "kind": "skill", "name": "review", "enabled": true, "agents": "all", "futureItemField": 7 },
            {
                "id": "m1",
                "kind": "mcp",
                "name": "github",
                "enabled": false,
                "agents": ["claude", "codex"],
                "mcp": { "transport": "stdio", "command": "gh-mcp", "envKeys": ["TOKEN"], "futureMcpField": true }
            },
            { "id": "x1", "kind": "workflow", "name": "from a newer build" },
            { "id": "s1", "kind": "skill", "name": "duplicate id" },
            "not even an object"
        ]
    });
    with(manifest, fields)
}
#[track_caller]
fn read(raw: Value) -> SessionProfileManifestFile {
    parse_session_profile_manifest(&raw).unwrap()
}
fn rewritten(file: &SessionProfileManifestFile) -> Value {
    json::parse(&serialize_session_profile_manifest(file)).unwrap()
}
fn oks(file: &SessionProfileManifestFile) -> Vec<bool> {
    file.items.iter().map(SessionProfileItemEntry::ok).collect()
}

// session profile manifest

/// reads good items, keeps bad ones verbatim with a reason, and round-trips unknown fields
#[test]
fn reads_good_items_and_keeps_bad_ones_verbatim_with_a_reason() {
    let file = read(manifest(json!({})));
    assert_eq!(oks(&file), [true, true, false, false, false]);
    let SessionProfileItemEntry::Unreadable { error, id, .. } = &file.items[2] else { panic!("x1 read") };
    assert!(id.as_deref() == Some("x1") && !error.is_empty());
    let SessionProfileItemEntry::Unreadable { error, .. } = &file.items[3] else { panic!("the duplicate read") };
    assert!(re!("already has the id").test(error), "{error}");

    let rewritten = rewritten(&file);
    assert_eq!(rewritten["futureTopLevel"], json!(["kept"]));
    assert_eq!(rewritten["settings"]["futureSetting"], json!({ "a": 1 }));
    assert_eq!(rewritten["items"][0]["futureItemField"], 7);
    assert_eq!(rewritten["items"][1]["mcp"]["futureMcpField"], true);
    assert_eq!(rewritten["items"].as_array().unwrap()[2..], manifest(json!({}))["items"].as_array().unwrap()[2..]);
}

/// defaults what an older or hand-written manifest leaves out
#[test]
fn defaults_what_an_older_manifest_leaves_out() {
    let file = read(json!({
        "version": 1,
        "id": "p2",
        "name": "Bare",
        "revision": 0,
        "createdAt": "t",
        "updatedAt": "t",
        "items": [{ "id": "c1", "kind": "command", "name": "git/pr" }]
    }));
    assert_eq!(file.manifest.description, "");
    same(&file.manifest.settings, json!({}));
    let item = file.items[0].record().unwrap();
    assert!(item.enabled);
    same(&item.agents, json!("all"));
}

/// keeps a setting it cannot read verbatim through a rewrite, never failing the profile
#[test]
fn keeps_a_setting_it_cannot_read_verbatim() {
    for settings in [
        json!({ "hideBuiltinSkills": { "claude": "auto", "codex": false, "future": 1 }, "claudeWorkflowTool": "ask" }),
        json!({ "hideBuiltinSkills": "all", "claudeWorkflowTool": { "mode": "on" } }),
    ] {
        let file = read(manifest(json!({ "settings": settings })));
        same(&file.manifest.settings, settings.clone());
        same(&rewritten(&file)["settings"], settings);
    }
}

/// knowledgeCollections (Knowledge Graph): absent is fine; a list, stale ids or an unreadable value round-trip verbatim
#[test]
fn knowledge_collections_round_trip_verbatim() {
    let bare = read(manifest(json!({ "settings": { "claudeWorkflowTool": true } })));
    assert!(json::to_value(&bare.manifest.settings).get("knowledgeCollections").is_none());
    for collections in [json!(["kc_aaaaaaaaaa", "kc_deleted00"]), json!([]), json!("all"), json!([1, { "id": "x" }])] {
        let settings = json!({ "claudeWorkflowTool": false, "knowledgeCollections": collections, "futureSetting": 2 });
        let file = read(manifest(json!({ "settings": settings })));
        same(&file.manifest.settings, settings.clone());
        same(&rewritten(&file)["settings"], settings);
    }
}

/// keeps a plugin source it cannot read verbatim through a rewrite; reads it only at use
#[test]
fn keeps_a_plugin_source_it_cannot_read_verbatim() {
    let future = json!({ "type": "npm", "package": "@x/y", "copiedAt": "t" });
    let good = json!({ "type": "marketplace", "marketplace": "official", "copiedAt": "t", "futureField": 1 });
    let plugin = |id: &str, name: &str, source: &Value| json!({ "id": id, "kind": "plugin", "name": name, "agents": ["claude"], "plugin": { "source": source } });
    let text = json!("a string");
    let file = read(manifest(json!({ "items": [plugin("p1", "a", &future), plugin("p2", "b", &good), plugin("p3", "c", &text)] })));
    assert_eq!(oks(&file), [true, true, true]);
    let rewritten = rewritten(&file);
    let sources: Vec<_> = rewritten["items"].as_array().unwrap().iter().map(|item| &item["plugin"]["source"]).collect();
    assert_eq!(sources, [&future, &good, &text]);
    let sources: Vec<_> = file.items.iter().map(|entry| read_session_profile_plugin_source(entry.record()?.plugin()?.source.as_ref())).collect();
    same(&sources, json!([null, good, null]));
}

/// throws on anything that is not a version-1 manifest
#[test]
fn throws_on_anything_that_is_not_a_version_1_manifest() {
    let error = parse_session_profile_manifest(&manifest(json!({ "version": 2 }))).unwrap_err();
    assert!(re!("version-1").test(error.message()), "{error}");
    assert!(parse_session_profile_manifest(&manifest(json!({ "id": "../escape" }))).is_err());
    assert!(parse_session_profile_manifest(&Value::Null).is_err());
}

// session profile secrets

/// round-trips readable entries, unreadable ones and unknown keys
#[test]
fn secrets_round_trip_readable_entries_unreadable_ones_and_unknown_keys() {
    let file = parse_session_profile_secrets(&json!({
        "version": 1,
        "future": true,
        "items": { "m1": { "env": { "TOKEN": "s3cret" } }, "m2": { "env": { "BAD": 5 } } }
    }))
    .unwrap();
    same(&file.items, json!({ "m1": { "env": { "TOKEN": "s3cret" } } }));
    assert_eq!(json::keys(&file.unreadable), ["m2"]);
    let again = json::parse(&serialize_session_profile_secrets(&file)).unwrap();
    assert_eq!(again["future"], true);
    assert_eq!(again["items"]["m2"], json!({ "env": { "BAD": 5 } }));
    let empty = json::parse(&serialize_session_profile_secrets(&empty_session_profile_secrets())).unwrap();
    same(&empty, json!({ "version": 1, "items": {} }));
}

/// never quotes a value when it throws
#[test]
fn secrets_never_quote_a_value_when_they_throw() {
    let error = parse_session_profile_secrets(&json!({ "version": 9, "items": { "m1": { "env": { "TOKEN": "s3cret" } } } })).unwrap_err();
    assert!(!error.message().contains("s3cret"));
}

// deleted profile names

/// round-trips readable entries, unreadable ones and unknown keys; refuses another version
#[test]
fn deleted_names_round_trip_and_refuse_another_version() {
    let file = parse_session_profile_deleted(&json!({
        "version": 1,
        "future": true,
        "profiles": { "p1": { "name": "Developer", "deletedAt": "2026-10-18T00:00:00.000Z", "extra": 1 }, "p2": { "name": "" } }
    }))
    .unwrap();
    assert_eq!(file.profiles["p1"].name, "Developer");
    assert_eq!(json::keys(&file.unreadable), ["p2"]);
    let again = json::parse(&serialize_session_profile_deleted(&file)).unwrap();
    assert_eq!(again["future"], true);
    assert_eq!(again["profiles"]["p1"]["extra"], 1);
    assert_eq!(again["profiles"]["p2"], json!({ "name": "" }));
    let empty = json::parse(&serialize_session_profile_deleted(&empty_session_profile_deleted())).unwrap();
    same(&empty, json!({ "version": 1, "profiles": {} }));
    assert!(parse_session_profile_deleted(&json!({ "version": 2, "profiles": {} })).is_err());
    assert_eq!(session_profile_deleted_file("/app"), "/app/daemon/session-profiles/deleted.json");
}

// session profile paths

/// lays the profiles, prepared and staging dirs under <appdir>/daemon/session-profiles
#[test]
fn lays_the_profile_dirs_under_session_profiles() {
    assert_eq!(session_profiles_dir("/app"), "/app/daemon/session-profiles");
    assert_eq!(session_profile_dir("/app", "p1").unwrap(), "/app/daemon/session-profiles/profiles/p1");
    assert_eq!(
        session_profile_prepared_key_dir("/app", "p1", "grok", SESSION_PROFILE_SHARED_ACCOUNT_KEY).unwrap(),
        "/app/daemon/session-profiles/prepared/p1/grok/shared"
    );
    assert_eq!(
        session_profile_prepared_dir("/app", "p1", "codex", "acc-1", "v-0123456789ab-k1-deadbeef").unwrap(),
        "/app/daemon/session-profiles/prepared/p1/codex/acc-1/v-0123456789ab-k1-deadbeef"
    );
    assert!(session_profile_prepared_dir("/app", "p1", "codex", "acc-1", "..").is_err());
    assert_eq!(session_profile_staging_dir("/app"), "/app/daemon/session-profiles/staging");
}

/// keys the system identity as `system` and refuses unsafe segments
#[test]
fn keys_the_system_identity_as_system_and_refuses_unsafe_segments() {
    assert_eq!(session_profile_account_key(None).unwrap(), "system");
    assert_eq!(session_profile_account_key(Some("")).unwrap(), "system");
    assert_eq!(session_profile_account_key(Some("system")).unwrap(), "system");
    assert_eq!(session_profile_account_key(Some("2b0c-uuid")).unwrap(), "2b0c-uuid");
    for bad in ["", ".", "..", "../x", "a/b", ".hidden", "a..b"] {
        assert!(assert_session_profile_segment(bad).is_err(), "{bad}");
    }
    assert!(session_profile_dir("/app", "../../etc").is_err());
}

// profileId on persisted chat records

/// keeps a profileId on the tab's chat block and drops one that does not read
#[test]
fn keeps_a_profile_id_on_the_tabs_chat_block() {
    let read = |fields: Value| -> SessionChatRecord {
        SESSION_CHAT_RECORD_SCHEMA.parse_as(&with(json!({ "threadId": "t", "accountId": "", "home": "system" }), fields)).unwrap()
    };
    assert_eq!(read(json!({ "profileId": "p1" })).profile_id.as_deref(), Some("p1"));
    assert_eq!(read(json!({ "profileId": 5 })).profile_id, None);
    assert_eq!(read(json!({})).profile_id, None);
}

/// keeps a profileId and a boxId on the thread head (the schema strips unknown keys)
#[test]
fn keeps_a_profile_id_on_the_thread_head() {
    let read = |fields: Value| -> AgentThreadHead {
        let head = json!({
            "id": "t",
            "projectPath": "/p",
            "cwd": "/p",
            "title": "x",
            "adapter": "claude",
            "refId": "claude",
            "accountId": "",
            "home": "system",
            "modelSelection": { "model": "m" },
            "runtimeMode": "auto",
            "session": { "status": "idle" },
            "createdAt": "t",
            "updatedAt": "t"
        });
        AGENT_THREAD_HEAD_SCHEMA.parse_as(&with(head, fields)).unwrap()
    };
    assert_eq!(read(json!({ "profileId": "p1" })).profile_id.as_deref(), Some("p1"));
    assert_eq!(read(json!({ "profileId": "" })).profile_id, None);
    assert_eq!(read(json!({})).profile_id, None);
    assert_eq!(read(json!({ "boxId": "box-1" })).box_id.as_deref(), Some("box-1"));
}
