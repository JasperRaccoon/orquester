//! Port of apps/daemon/src/desktops/store.test.ts
use super::*;
use orq_config_3::config_pkg::DESKTOP_RECORD_SCHEMA;
use rt::console::silent;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn store_in(dir: &TempDir) -> (Rc<DesktopStore>, String) {
    let file = dir.join("desktops.json");
    (DesktopStore::new(DesktopStoreOptions { file: file.clone(), logger: Some(silent()) }), file)
}
fn desktop(id: &str) -> DesktopRecord {
    DESKTOP_RECORD_SCHEMA.parse_as(&json!({ "id": id, "projectPath": "/w/p", "createdAt": "2026-09-30T00:00:00.000Z" })).unwrap()
}
fn snapshot_of(store: &DesktopStore, desktops: Vec<DesktopRecord>) {
    store.set_snapshot(Rc::new(move || DesktopsSnapshot { desktops: desktops.clone(), recent: IndexMap::new() }));
}
async fn read(file: &str) -> Value {
    json::parse(&fs::read_file_to_string(file).await.unwrap()).unwrap()
}
fn ids(file: &Value) -> Vec<&str> {
    file["desktops"].as_array().unwrap().iter().map(|desktop| desktop["id"].as_str().unwrap()).collect()
}

/// a missing file is an empty index that loaded cleanly; writes are 0600
#[rt::test]
async fn a_missing_file_is_an_empty_index_and_writes_are_0600() {
    let dir = temp_dir("orq-desktop-store-");
    let (store, file) = store_in(&dir);
    let loaded = store.load().await;
    assert!(store.loaded());
    assert_eq!(store.read_only_reason(), None);
    assert_eq!(loaded.desktops, []);
    snapshot_of(&store, vec![desktop("d1")]);
    store.persist().await;
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    assert_eq!(ids(&read(&file).await), ["d1"]);
}

/// rejected records and unknown keys are written back verbatim
#[rt::test]
async fn rejected_records_and_unknown_keys_are_written_back() {
    let dir = temp_dir("orq-desktop-store-");
    let (store, file) = store_in(&dir);
    let bad = json!({ "id": 42, "projectPath": null });
    let text = json!({
        "version": 1,
        "future": { "keep": true },
        "desktops": [{ "id": "d1", "projectPath": "/w/p", "createdAt": "x", "extraField": "kept" }, bad],
        "recent": {},
    });
    dir.write("desktops.json", text.to_string());
    let loaded = store.load().await;
    assert!(store.loaded());
    assert_eq!(loaded.desktops.iter().map(|desktop| desktop.id.as_str()).collect::<Vec<_>>(), ["d1"]);
    store.set_snapshot(Rc::new(move || DesktopsSnapshot { desktops: loaded.desktops.clone(), recent: loaded.recent.clone() }));
    store.persist().await;
    let written = read(&file).await;
    assert_eq!(written["future"], json!({ "keep": true }));
    assert_eq!(written["desktops"][0]["extraField"], "kept");
    assert_eq!(written["desktops"][1], bad);
}

/// an outer-shape failure is quarantined and the store goes read-only
#[rt::test]
async fn an_outer_shape_failure_is_quarantined() {
    let dir = temp_dir("orq-desktop-store-");
    let (store, _) = store_in(&dir);
    dir.write("desktops.json", json!({ "version": 2, "desktops": [] }).to_string());
    store.load().await;
    assert!(!store.loaded());
    assert!(store.read_only_reason().unwrap().contains("corrupt"));
    let names = fs::readdir(dir.path()).await.unwrap();
    assert!(names.iter().any(|name| name.starts_with("desktops.json.corrupt-")), "{names:?}");
    assert!(!names.iter().any(|name| name == "desktops.json"));
    // Nothing is written while read-only.
    snapshot_of(&store, vec![desktop("d1")]);
    store.persist().await;
    assert!(!fs::readdir(dir.path()).await.unwrap().iter().any(|name| name == "desktops.json"));
}

/// unparseable JSON is quarantined too
#[rt::test]
async fn unparseable_json_is_quarantined() {
    let dir = temp_dir("orq-desktop-store-");
    let (store, _) = store_in(&dir);
    dir.write("desktops.json", "{ not json");
    store.load().await;
    assert!(!store.loaded());
    assert!(fs::readdir(dir.path()).await.unwrap().iter().any(|name| name.starts_with("desktops.json.corrupt-")));
}

/// an unreadable file is left alone: read-only, not loaded
#[rt::test]
async fn an_unreadable_file_is_left_alone() {
    // Root reads anything.
    if rt::process::getuid() == 0 {
        return;
    }
    let dir = temp_dir("orq-desktop-store-");
    let (store, file) = store_in(&dir);
    dir.write("desktops.json", json!({ "version": 1, "desktops": [] }).to_string());
    fs::chmod(&file, 0o000).await.unwrap();
    store.load().await;
    assert!(!store.loaded());
    assert!(store.read_only_reason().unwrap().contains("could not be read"));
    snapshot_of(&store, vec![desktop("d1")]);
    store.persist().await;
    fs::chmod(&file, 0o600).await.unwrap();
    assert_eq!(read(&file).await["desktops"], json!([]));
}

/// chained writes land in order: the last snapshot wins
#[rt::test]
async fn chained_writes_land_in_order() {
    let dir = temp_dir("orq-desktop-store-");
    let (store, file) = store_in(&dir);
    store.load().await;
    let current = Rc::new(RefCell::new(vec![desktop("a")]));
    let live = current.clone();
    store.set_snapshot(Rc::new(move || DesktopsSnapshot { desktops: live.borrow().clone(), recent: IndexMap::new() }));
    let first = store.persist();
    current.replace(vec![desktop("a"), desktop("b")]);
    let second = store.persist();
    futures::join!(first, second);
    assert_eq!(ids(&read(&file).await), ["a", "b"]);
}
