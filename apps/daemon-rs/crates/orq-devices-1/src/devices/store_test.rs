//! Port of apps/daemon/src/devices/store.test.ts
use super::*;
use orq_config_3::config_pkg::DEFAULT_DEVICES_SETTINGS;
use rt::fs;
use rt::testing::temp_dir;
use serde_json::json;

fn options(file: &str) -> DeviceStoreOptions {
    DeviceStoreOptions { file: file.to_owned(), logger: Some(rt::console::silent()) }
}
fn patch(value: Value) -> DevicesSettingsPatch {
    rt::json::from_value(value).unwrap()
}
async fn read_back(file: &str) -> Value {
    rt::json::parse(&fs::read_file_to_string(file).await.unwrap()).unwrap()
}
fn lease(id: &str) -> StoredDeviceLease {
    rt::json::from_value(json!({
        "id": id,
        "threadId": "t",
        "hostId": "local",
        "deviceId": "emulator-5554",
        "platform": "android",
        "profile": "pixel-9",
        "name": "Pixel 9",
        "osVersion": "Android 15",
        "state": "ready",
        "controller": "agent",
        "openedBy": "agent",
        "createdAt": "a",
        "lastUsedAt": "b"
    }))
    .unwrap()
}

/// "settings: a missing file reads the defaults; an update is written atomically and keeps unknown keys"
#[rt::test]
async fn settings_missing_file_reads_the_defaults_and_an_update_keeps_unknown_keys() {
    let dir = temp_dir("orq-devices-store-");
    let file = dir.join("devices.json");
    let store = DeviceSettingsStore::new(options(&file));
    assert_eq!(store.load().await, *DEFAULT_DEVICES_SETTINGS);
    dir.write("devices.json", json!({ "version": 1, "other": 1, "settings": { "android": { "enabled": true, "extra": "x" } } }).to_string());
    let again = DeviceSettingsStore::new(options(&file));
    assert!(again.load().await.android.enabled);
    let next = again.update(&patch(json!({ "ios": { "enabled": true } }))).await.unwrap();
    assert!(next.ios.enabled);
    let written = read_back(&file).await;
    assert_eq!(written["other"], json!(1));
    assert_eq!(written["settings"]["android"]["extra"], json!("x"));
    assert_eq!(written["settings"]["ios"]["enabled"], json!(true));
}

/// "settings: vphone host entries this build does not read survive an update, unless the patch names them"
#[rt::test]
async fn settings_unread_vphone_hosts_survive_an_update_unless_named() {
    let dir = temp_dir("orq-devices-store-");
    let hosts = json!({ "box1": { "enabled": true }, "odd key": { "enabled": true }, "box2": "later-shape" });
    let file = dir.write("devices.json", json!({ "version": 1, "settings": { "research": { "vphoneHosts": hosts } } }).to_string());
    let store = DeviceSettingsStore::new(options(&file));
    assert_eq!(store.load().await.research.vphone_hosts.keys().collect::<Vec<_>>(), ["box1"]);
    store.update(&patch(json!({ "ios": { "enabled": true } }))).await.unwrap();
    let written = read_back(&file).await;
    assert_eq!(written["settings"]["research"]["vphoneHosts"]["odd key"], json!({ "enabled": true }));
    assert_eq!(written["settings"]["research"]["vphoneHosts"]["box2"], json!("later-shape"));
    // A patch that sets box2 replaces the kept value.
    store.update(&patch(json!({ "research": { "vphoneHosts": { "box2": { "enabled": true } } } }))).await.unwrap();
    let written = read_back(&file).await;
    assert_eq!(written["settings"]["research"]["vphoneHosts"]["box2"]["enabled"], json!(true));
    assert_eq!(written["settings"]["research"]["vphoneHosts"]["odd key"], json!({ "enabled": true }));
}

/// "settings: a corrupt file is moved aside and the store refuses updates until restart"
#[rt::test]
async fn settings_corrupt_file_is_moved_aside_and_updates_are_refused() {
    let dir = temp_dir("orq-devices-store-");
    let file = dir.write("devices.json", "{not json");
    let store = DeviceSettingsStore::new(options(&file));
    assert_eq!(store.load().await, *DEFAULT_DEVICES_SETTINGS);
    assert!(store.read_only_reason().unwrap_or_default().contains("corrupt"));
    assert!(fs::readdir(dir.path()).await.unwrap().iter().any(|name| name.starts_with("devices.json.corrupt-")));
    let error = store.update(&patch(json!({ "android": { "enabled": true } }))).await.unwrap_err();
    assert!(error.message().contains("cannot be saved"), "{error}");
}

/// "settings: an update whose write fails is refused and taken back"
#[rt::test]
async fn settings_update_whose_write_fails_is_refused_and_taken_back() {
    let dir = temp_dir("orq-devices-store-");
    let file = dir.join("devices.json");
    let store = DeviceSettingsStore::new(options(&file));
    store.load().await;
    // A directory in the file's place: no write can replace it.
    std::fs::create_dir(&file).unwrap();
    let error = store.update(&patch(json!({ "android": { "enabled": true } }))).await.unwrap_err();
    assert!(error.message().contains("cannot be saved: devices.json could not be written"), "{error}");
    assert!(!store.settings().android.enabled);
}

/// Clears the directory standing in the file's place once a write failed on it.
struct Clearing(String);
impl Logger for Clearing {
    fn error(&self, _line: &str) {
        std::fs::remove_dir(&self.0).unwrap();
    }
}

/// "settings: an update is saved although the write of the one before it failed"
#[rt::test]
async fn settings_update_is_saved_although_the_write_of_the_one_before_it_failed() {
    let dir = temp_dir("orq-devices-store-");
    let file = dir.join("devices.json");
    let store = DeviceSettingsStore::new(DeviceStoreOptions { file: file.clone(), logger: Some(Rc::new(Clearing(file.clone()))) });
    store.load().await;
    std::fs::create_dir(&file).unwrap();
    let (android, ios) = (patch(json!({ "android": { "enabled": true } })), patch(json!({ "ios": { "enabled": true } })));
    let (first, second) = tokio::join!(store.update(&android), store.update(&ios));
    assert!(first.is_err());
    second.unwrap();
    assert!(store.settings().ios.enabled);
    assert_eq!(read_back(&file).await["settings"]["ios"]["enabled"], true);
}

/// "leases: written from the snapshot when the write runs; unreadable entries and keys survive"
#[rt::test]
async fn leases_are_written_from_the_snapshot_when_the_write_runs() {
    let dir = temp_dir("orq-devices-store-");
    let file = dir.write("device-leases.json", json!({ "version": 1, "keep": true, "leases": [lease("a"), { "id": 7 }] }).to_string());
    let store = DeviceLeaseStore::new(options(&file));
    let loaded = store.load().await;
    assert_eq!(loaded.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["a"]);
    let current = Rc::new(RefCell::new(loaded.clone()));
    // Nothing is written before the service hands its snapshot over.
    store.persist().await;
    assert_eq!(read_back(&file).await["leases"].as_array().unwrap().len(), 2);
    let live = current.clone();
    store.set_snapshot(Rc::new(move || live.borrow().clone()));
    let write = store.persist();
    current.borrow_mut().push(lease("b"));
    write.await;
    let written = read_back(&file).await;
    assert_eq!(written["keep"], json!(true));
    assert_eq!(written["leases"].as_array().unwrap().iter().map(|entry| entry["id"].clone()).collect::<Vec<_>>(), [json!("a"), json!("b"), json!(7)]);
}

/// "leases: an outer shape this build cannot read is quarantined, never overwritten"
#[rt::test]
async fn leases_unreadable_outer_shape_is_quarantined() {
    let dir = temp_dir("orq-devices-store-");
    let file = dir.write("device-leases.json", json!({ "version": 3, "leases": [] }).to_string());
    let store = DeviceLeaseStore::new(options(&file));
    assert_eq!(store.load().await, []);
    assert!(store.read_only_reason().is_some());
    store.set_snapshot(Rc::new(|| vec![lease("x")]));
    store.persist().await;
    assert!(!fs::readdir(dir.path()).await.unwrap().iter().any(|name| name == "device-leases.json"));
}
