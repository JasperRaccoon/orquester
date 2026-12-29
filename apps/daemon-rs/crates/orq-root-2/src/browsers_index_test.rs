//! Port of apps/daemon/src/browsers-index.test.ts: `browsers.json` at a start, and what the first change after it leaves on disk. No
//! Chromium launches.
use super::{BrowserManager, BrowserManagerOptions};
use rt::fs;
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::rc::Rc;

async fn started(dir: &TempDir) -> Rc<BrowserManager> {
    let manager = BrowserManager::new(BrowserManagerOptions {
        index_file: dir.join("browsers.json"),
        profiles_dir: dir.join("profiles"),
        resolve_chromium: Rc::new(|| Some("/usr/bin/chromium".into())),
        remote_chrome: None,
    });
    manager.load().await;
    manager
}

fn record(id: &str) -> Value {
    json!({
        "id": id, "projectPath": "/ws/acme/game", "url": "http://localhost:3000/", "title": id, "viewportMode": "desktop", "order": 1,
        "createdAt": "2026-01-01T00:00:00.000Z",
    })
}

async fn index_of(dir: &TempDir) -> Value {
    rt::json::parse(&fs::read_file_to_string(&dir.join("browsers.json")).await.unwrap()).unwrap()
}

/// a tab this build cannot read does not hide the others, and every rewrite puts it back
#[rt::test]
async fn an_unreadable_tab_is_kept_and_hides_no_other() {
    let dir = temp_dir("orq-browsers-");
    let mut newer = record("newer");
    newer["viewportMode"] = "tablet".into();
    newer["zoom"] = 2.into();
    let mut a = record("a");
    a["zoom"] = 3.into(); // it reads, with a field this build does not know
    dir.write("browsers.json", json!({ "version": 1, "browsers": [a, newer, record("b")], "theme": "kept" }).to_string());
    let manager = started(&dir).await;
    let ids: Vec<String> = manager.list(None).into_iter().map(|tab| tab.id).collect();
    assert_eq!(ids, ["a", "b"]);
    manager.close("b").await.unwrap();
    assert_eq!(index_of(&dir).await, json!({ "version": 1, "browsers": [a, newer], "theme": "kept" }));
}

/// a tab index that does not parse is moved aside before the first tab is written
#[rt::test]
async fn an_index_that_does_not_parse_is_moved_aside() {
    let dir = temp_dir("orq-browsers-");
    dir.write("browsers.json", "{ not json");
    let manager = started(&dir).await;
    manager.create("/ws/acme/game", None).await.unwrap();
    let mut aside = fs::readdir(dir.path()).await.unwrap();
    aside.retain(|name| name.starts_with("browsers.json.corrupt-"));
    assert_eq!(aside.len(), 1);
    assert_eq!(fs::read_file_to_string(&dir.join(&aside[0])).await.unwrap(), "{ not json");
    assert_eq!(index_of(&dir).await["browsers"].as_array().unwrap().len(), 1);
}

/// a tab index that cannot be read is left alone, and tabs still open
#[rt::test]
async fn an_index_that_cannot_be_read_is_left_alone() {
    let dir = temp_dir("orq-browsers-");
    // A directory in the file's place: every read fails, for root too.
    fs::mkdir(&dir.join("browsers.json"), Default::default()).await.unwrap();
    let manager = started(&dir).await;
    manager.create("/ws/acme/game", None).await.unwrap();
    assert_eq!(manager.list(None).len(), 1);
    assert_eq!(fs::readdir(dir.path()).await.unwrap(), ["browsers.json"]);
}
