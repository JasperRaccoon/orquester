//! Port of apps/daemon/src/boxes/sync/store.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

/// An appdir whose `config-changes.json` says `text`; with its path.
fn appdir_with(text: &str) -> (TempDir, String) {
    let appdir = temp_dir("orq-sync-store-");
    let path = box_config_changes_path(appdir.path());
    rt::fs::sync::mkdir(&dirname(&path), MkdirOptions::RECURSIVE).unwrap();
    rt::fs::sync::write_file(&path, text).unwrap();
    (appdir, path)
}

/// config-changes.json keeps unknown fields, unknown states and unreadable entries on rewrite
#[rt::test]
async fn unknown_fields_states_and_unreadable_entries_survive_a_rewrite() {
    let future = json!({ "id": "f1", "boxId": "b1", "createdAt": "2000-01-01T00:00:00.000Z", "state": "quarantined", "files": [], "extra": { "kept": true } });
    let decided = |state: &str| {
        json!({ "id": state, "boxId": "b1", "createdAt": "2000-01-01T00:00:00.000Z", "decidedAt": "2000-01-01T00:00:00.000Z", "state": state, "files": [] })
    };
    let changes = json!([future, decided("approved"), decided("denied"), decided("stale"), { "not": "a set" }]);
    let (appdir, path) = appdir_with(&json!({ "version": 1, "newer": "field", "changes": changes }).to_string());
    let store = BoxConfigChangeStore::new(appdir.path(), Some(Rc::new(|| Date::parse("2026-10-20T00:00:00.000Z"))));
    store.load().await.unwrap();
    let set = StoredBoxConfigChangeSet {
        id: "c1".into(),
        box_id: "b1".into(),
        thread_id: Some(None),
        created_at: "2026-10-20T00:00:00.000Z".into(),
        decided_at: Some(None),
        state: "pending".into(),
        ..Default::default()
    };
    store.add(set).await.unwrap();
    let written = rt::json::parse(&rt::fs::read_file_to_string(&path).await.unwrap()).unwrap();
    assert_eq!(written["newer"], "field");
    let changes = written["changes"].as_array().unwrap();
    let by_id = |id: &str| changes.iter().find(|set| set["id"] == id);
    assert_eq!(by_id("f1"), Some(&future));
    assert!(changes.iter().any(|entry| entry["not"] == "a set"));
    assert!(by_id("c1").is_some());
    for state in DECIDED_STATES {
        assert!(by_id(state).is_none(), "known decided records still expire");
    }
}

/// an unreadable config-changes.json is moved aside, not overwritten
#[rt::test]
async fn an_unreadable_file_is_moved_aside() {
    let (appdir, path) = appdir_with("{ not json");
    let store = BoxConfigChangeStore::new(appdir.path(), None);
    store.load().await.unwrap();
    assert!(store.list().is_empty());
    let names = rt::fs::readdir(&dirname(&path)).await.unwrap();
    let backup = names.iter().find(|name| name.starts_with("config-changes.json.unreadable-")).unwrap();
    assert_eq!(rt::fs::read_file_to_string(&format!("{}/{backup}", dirname(&path))).await.unwrap(), "{ not json");
}

/// config-changes.json is read again after a read that failed
#[rt::test]
async fn the_file_is_read_again_after_a_failed_read() {
    let set = json!({ "id": "c1", "boxId": "b1", "createdAt": "2026-10-20T00:00:00.000Z", "state": "pending", "files": [] });
    let (appdir, path) = appdir_with("");
    rt::fs::sync::rm(&path, RmOptions::FORCE).unwrap();
    rt::fs::sync::mkdir(&path, MkdirOptions::RECURSIVE).unwrap();
    let store = BoxConfigChangeStore::new(appdir.path(), None);
    assert_eq!(store.load().await.unwrap_err().code(), Some("EISDIR"));
    rt::fs::sync::rm(&path, RmOptions::RECURSIVE_FORCE).unwrap();
    rt::fs::sync::write_file(&path, json!({ "version": 1, "changes": [set] }).to_string()).unwrap();
    store.load().await.unwrap();
    assert_eq!(store.list().iter().map(|set| set.borrow().id.clone()).collect::<Vec<_>>(), ["c1"]);
}

/// baselines survive a fresh store and disappear when their box is forgotten
#[rt::test]
async fn baselines_survive_a_fresh_store_until_forgotten() {
    let appdir = temp_dir("orq-sync-store-");
    let baselines = BoxSyncBaselines::with_delay(appdir.path(), 10);
    let map = baselines.get("b1").await;
    let entry = BoxSyncBaselineEntry { h: "x".repeat(64), s: 3.0, m: 4.0, ..Default::default() };
    map.borrow_mut().insert("/h/a".into(), entry.clone());
    baselines.mark_dirty("b1");
    baselines.flush().await.unwrap();
    let again = BoxSyncBaselines::new(appdir.path()).get("b1").await;
    assert_eq!(again.borrow().get("/h/a"), Some(&entry));
    baselines.forget("b1").await.unwrap();
    assert!(BoxSyncBaselines::new(appdir.path()).get("b1").await.borrow().is_empty());
}
