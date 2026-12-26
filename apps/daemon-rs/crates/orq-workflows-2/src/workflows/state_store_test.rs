use super::super::test_support::{Lines, names_in};
use super::*;
use orq_config_3::config_pkg::AccountCooldown;
use rt::fs::sync;
use rt::testing::temp_dir;
use serde_json::json;

fn cooldown() -> AccountCooldown {
    json::from_value(cooldown_json()).unwrap()
}
fn cooldown_json() -> json::Value {
    json!({ "until": "2026-09-28T13:00:00.000Z", "reason": "usage_limit", "setAt": "2026-09-28T12:00:00.000Z" })
}
fn store(path: &str, lines: &Rc<Lines>) -> Rc<WorkflowStateStore> {
    WorkflowStateStore::new(WorkflowStateStoreOptions { path: path.into(), logger: Some(lines.clone()) })
}
fn cool(store: &WorkflowStateStore, key: &str) -> Promise<Result<()>> {
    store.update(|draft| {
        draft.cooldowns.insert(key.into(), cooldown());
        Ok(())
    })
}
fn cooldowns(store: &WorkflowStateStore) -> json::Value {
    json::to_value(&store.get().cooldowns)
}

/// a missing file loads empty, silently; updates persist atomically at 0600
#[rt::test]
async fn missing_file_loads_empty_and_updates_persist() {
    let dir = temp_dir("orquester-wf-state-");
    let (path, lines) = (dir.join("daemon/workflow-state.json"), Lines::new());
    let first = store(&path, &lines);
    first.load().await;
    assert_eq!(json::to_value(&first.get()), json!({ "version": 1, "schedules": {}, "git": {}, "cooldowns": {}, "etags": {} }));
    assert!(lines.all().is_empty());

    cool(&first, "claude:a").await.unwrap();
    assert_eq!(sync::stat(&path).unwrap().mode & 0o777, 0o600);
    let reloaded = store(&path, &lines);
    reloaded.load().await;
    assert_eq!(cooldowns(&reloaded), json!({ "claude:a": cooldown_json() }));
    assert!(!names_in(&dir.join("daemon")).iter().any(|name| name.ends_with(".tmp")), "no temp file left behind");
}

/// a corrupt file starts empty, is moved aside and logged — never thrown
#[rt::test]
async fn corrupt_file_is_moved_aside() {
    let dir = temp_dir("orquester-wf-state-");
    let (path, lines) = (dir.write("workflow-state.json", "{ nope"), Lines::new());
    let store = store(&path, &lines);
    store.load().await;
    assert_eq!(cooldowns(&store), json!({}));
    assert!(!lines.all().is_empty());
    let aside = names_in(&dir).into_iter().find(|name| name.starts_with("workflow-state.json.corrupt-")).unwrap();
    assert_eq!(sync::read_file_to_string(&dir.join(&aside)).unwrap(), "{ nope");
}

/// bad entries are dropped by the tolerant parse, good ones kept
#[rt::test]
async fn bad_entries_are_dropped() {
    let dir = temp_dir("orquester-wf-state-");
    let content = json!({ "version": 1, "cooldowns": { "claude:a": cooldown_json(), "claude:b": { "until": "soon" } }, "schedules": [] });
    let store = store(&dir.write("workflow-state.json", content.to_string()), &Lines::new());
    store.load().await;
    assert_eq!(cooldowns(&store), json!({ "claude:a": cooldown_json() }));
    assert!(store.get().schedules.is_empty());
}

/// an unreadable path starts empty and logs
#[rt::test]
async fn unreadable_path_starts_empty() {
    let (dir, lines) = (temp_dir("orquester-wf-state-"), Lines::new());
    // A directory: EISDIR.
    let store = store(&dir, &lines);
    store.load().await;
    assert_eq!(cooldowns(&store), json!({}));
    assert!(!lines.all().is_empty());
}

/// concurrent updates are immediately visible and all become durable
#[rt::test]
async fn concurrent_updates_all_become_durable() {
    let dir = temp_dir("orquester-wf-state-");
    let path = dir.join("state.json");
    let open = || WorkflowStateStore::new(WorkflowStateStoreOptions { path: path.clone(), logger: None });
    let keys = ["claude:1", "claude:2", "claude:3", "claude:4"];
    let store = open();
    let writes = keys.map(|key| cool(&store, key));
    assert_eq!(store.get().cooldowns.keys().collect::<Vec<_>>(), keys);
    rt::promise::all(writes).await.unwrap();
    let reloaded = open();
    reloaded.load().await;
    assert_eq!(reloaded.get().cooldowns.keys().collect::<Vec<_>>(), keys);
}

/// a throwing mutator changes nothing; a failed write retains changes for the next write
#[rt::test]
async fn failed_updates() {
    let dir = temp_dir("orquester-wf-state-");
    let parent = dir.write("blocked", "obstruction");
    let path = format!("{parent}/state.json");
    let store = store(&path, &Lines::new());
    let thrown = store.update(|draft| {
        draft.cooldowns.insert("claude:x".into(), cooldown());
        Err(rt::Error::new("boom"))
    });
    assert_eq!(thrown.await.unwrap_err().message(), "boom");
    assert_eq!(cooldowns(&store), json!({}));
    let failed = cool(&store, "claude:a").await.unwrap_err();
    assert!(matches!(failed.code(), Some("EEXIST" | "ENOTDIR")), "{failed:?}");
    assert_eq!(cooldowns(&store), json!({ "claude:a": cooldown_json() }));
    store.flush().await;
    sync::unlink(&parent).unwrap();
    cool(&store, "claude:b").await.unwrap();
    let written = json::parse(&sync::read_file_to_string(&path).unwrap()).unwrap();
    assert_eq!(written["cooldowns"], json!({ "claude:a": cooldown_json(), "claude:b": cooldown_json() }));
}
