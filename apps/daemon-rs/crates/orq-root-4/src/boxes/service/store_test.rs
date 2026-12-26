//! Port of apps/daemon/src/boxes/service/store.test.ts
use super::{BoxStore, BoxStoreOptions, ORPHAN_SWEEP_PAUSE_MS, SectionChange, TailscaleSecrets};
use crate::boxes::service::errors::BoxError;
use indexmap::IndexMap;
use orq_config_3::config_pkg::{StoredBox, box_secrets_path, boxes_store_path};
use rt::console::Logger;
use rt::fs::{MkdirOptions, RmOptions, sync};
use rt::json::{self, Value};
use rt::path::{dirname, join};
use rt::testing::{TempDir, on_file_sync, temp_dir};
use rt::{Result, date, re};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn temp_base() -> TempDir {
    temp_dir("orq-box-store-")
}
/// A base whose boxes.json has this text.
fn base_with(text: &str) -> TempDir {
    let base = temp_base();
    let file = boxes_store_path(&base);
    sync::mkdir(&dirname(&file), MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(&file, text).unwrap();
    base
}
fn record_json(id: &str) -> Value {
    json!({
        "id": id, "purpose": "temporary", "kind": "linux", "provider": "hetzner", "region": "fsn1", "size": "small", "name": format!("orq-{id}"),
        "createdAt": "2026-10-01T00:00:00.000Z", "state": "ready"
    })
}
fn record(id: &str) -> StoredBox {
    json::from_value(record_json(id)).unwrap()
}
fn destroy(next: &mut StoredBox) -> Result<()> {
    next.state = "destroyed".into();
    Ok(())
}
async fn loaded(base: &TempDir, now: Option<i64>) -> Rc<BoxStore> {
    let now = now.map(|now| Rc::new(move || now) as Rc<dyn Fn() -> i64>);
    let store = BoxStore::new(BoxStoreOptions { base_dir: base.path().into(), logger: Some(rt::console::silent()), now });
    store.load().await;
    store
}
fn written(base: &TempDir) -> Value {
    json::parse(&sync::read_file_to_string(&boxes_store_path(base)).unwrap()).unwrap()
}

/// unknown fields, sections and unparseable records survive a rewrite
#[rt::test]
async fn unknown_data_survives_a_rewrite() {
    let mut known = record_json("aaaaaaaaaaaa");
    known["futureField"] = json!([1, 2]);
    // A newer build's record this one cannot parse (no `name`, unknown shape).
    let unparseable = json!({ "id": "bbbbbbbbbbbb", "state": "hibernating", "weird": true });
    let file = json!({
        "version": 7,
        "futureTopLevel": { "keep": true },
        "boxes": { "aaaaaaaaaaaa": known, "bbbbbbbbbbbb": unparseable },
        "providers": { "hetzner": { "status": "connected", "futureSetting": "x" } }
    });
    let base = base_with(&file.to_string());
    let store = loaded(&base, None).await;
    assert_eq!(store.list().iter().map(|record| record.id.as_str()).collect::<Vec<_>>(), ["aaaaaaaaaaaa"]);
    let mut ids: Vec<_> = store.ids().into_iter().collect();
    ids.sort_unstable();
    assert_eq!(ids, ["aaaaaaaaaaaa", "bbbbbbbbbbbb"]);

    store.update("aaaaaaaaaaaa", destroy).await.unwrap();
    let clear_error = |settings: &mut orq_config_3::config_pkg::BoxProviderSettings| {
        settings.error = Some(None);
        Ok(SectionChange::Keep)
    };
    store.update_provider_settings("hetzner", clear_error).await.unwrap();
    store.insert(record("cccccccccccc")).await.unwrap();

    let data = written(&base);
    assert_eq!(data["version"], 7);
    assert_eq!(data["futureTopLevel"], json!({ "keep": true }));
    assert_eq!(data["boxes"]["aaaaaaaaaaaa"]["futureField"], json!([1, 2]));
    assert_eq!(data["boxes"]["aaaaaaaaaaaa"]["state"], "destroyed");
    assert_eq!(data["boxes"]["bbbbbbbbbbbb"], unparseable);
    assert_eq!(data["providers"]["hetzner"]["futureSetting"], "x");
    assert!(data["boxes"]["cccccccccccc"].is_object(), "the new record is written");
    // An unparseable record is never rewritten or removed through this build.
    let ready = |next: &mut StoredBox| {
        next.state = "ready".into();
        Ok(())
    };
    assert!(store.update("bbbbbbbbbbbb", ready).await.unwrap().is_none());
    store.remove(&["bbbbbbbbbbbb".into()]).await.unwrap();
    assert_eq!(written(&base)["boxes"]["bbbbbbbbbbbb"], unparseable, "kept");
}

/// a corrupt boxes.json is moved aside, never written over
#[rt::test]
async fn a_corrupt_file_is_moved_aside() {
    #[derive(Default)]
    struct Warnings(RefCell<Vec<String>>);
    impl Logger for Warnings {
        fn warn(&self, line: &str) {
            self.0.borrow_mut().push(line.to_owned());
        }
    }
    let base = base_with("{ not json");
    let warnings = Rc::new(Warnings::default());
    let store = BoxStore::new(BoxStoreOptions { base_dir: base.path().into(), logger: Some(warnings.clone()), now: None });
    store.load().await;
    assert_eq!(store.list().len(), 0);
    let dir = dirname(&boxes_store_path(&base));
    let mut aside = sync::readdir(&dir).unwrap();
    aside.retain(|name| name.starts_with("boxes.json.corrupt-"));
    assert_eq!(aside.len(), 1, "moved aside");
    assert_eq!(sync::read_file_to_string(&join(&[&dir, &aside[0]])).unwrap(), "{ not json");
    assert!(warnings.0.borrow().join("\n").contains("moved it to"));
    store.insert(record("dddddddddddd")).await.unwrap();
    assert!(written(&base)["boxes"]["dddddddddddd"].is_object());
}

/// a moved-aside boxes.json keeps its installation id and pauses the orphan sweep for a day
#[rt::test]
async fn a_moved_aside_file_pauses_the_orphan_sweep() {
    // Cut off mid-write: not JSON, but the id is still readable.
    let base = base_with(r#"{"version":1,"installationId":"0badc0de","boxes":{"aaaaaaaaaaaa":{"id":"aaa"#);
    let now = date::parse_ms("2026-10-20T12:00:00.000Z").unwrap();
    let until = now + ORPHAN_SWEEP_PAUSE_MS;
    let store = loaded(&base, Some(now)).await;
    assert_eq!(store.installation_id().as_deref(), Some("0badc0de"));
    assert_eq!(store.orphan_sweep_paused_until(), Some(until));
    let data = written(&base);
    assert_eq!(data["installationId"], "0badc0de");
    assert_eq!(data["orphanSweepPausedUntil"], date::iso(until));

    // It survives a restart, and ends on its own.
    assert_eq!(loaded(&base, Some(until - 1)).await.orphan_sweep_paused_until(), Some(until));
    assert_eq!(loaded(&base, Some(until)).await.orphan_sweep_paused_until(), None);
}

/// the installation id is made once, with the first box, and kept for records from before it
#[rt::test]
async fn the_installation_id_is_made_once() {
    let base = base_with(&json!({ "version": 1, "boxes": { "aaaaaaaaaaaa": record_json("aaaaaaaaaaaa") } }).to_string());
    let store = loaded(&base, None).await;
    assert_eq!(store.installation_id(), None, "an older build's store has none");
    assert_eq!(store.orphan_sweep_paused_until(), None);
    let id = store.ensure_installation_id().await.unwrap();
    assert!(re!("^[0-9a-f]{8}$").test(&id), "{id}");
    assert_eq!(store.ensure_installation_id().await.unwrap(), id);
    let reloaded = loaded(&base, None).await;
    assert_eq!(reloaded.installation_id(), Some(id));
    assert!(reloaded.get("aaaaaaaaaaaa").is_some(), "the older record is kept");
}

/// writes are fsynced: the file before the rename, its directory after
#[rt::test]
async fn writes_are_fsynced() {
    let base = temp_base();
    let store = loaded(&base, None).await;
    store.insert(record("aaaaaaaaaaaa")).await.unwrap();
    // Whether a directory is synced, and the state in boxes.json by then.
    let phases = Rc::new(RefCell::new(vec![]));
    let (log, file) = (phases.clone(), boxes_store_path(&base));
    let observer = on_file_sync(move |fd| {
        let persisted = json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap();
        let state = persisted["boxes"]["aaaaaaaaaaaa"]["state"].as_str().unwrap().to_owned();
        log.borrow_mut().push((sync::fstat(fd).unwrap().is_directory(), state));
    });
    store.update("aaaaaaaaaaaa", destroy).await.unwrap();
    drop(observer);
    let phases = phases.borrow();
    assert!(phases.contains(&(false, "ready".into())), "the new file is synced before replacing the old record: {phases:?}");
    assert!(phases.contains(&(true, "destroyed".into())), "the directory is synced after the new record lands: {phases:?}");
}

/// a boxes.json that cannot be read blocks every change
#[rt::test]
async fn an_unreadable_file_blocks_changes() {
    let base = temp_base();
    // A directory where the file should be: reading fails with EISDIR, not ENOENT.
    sync::mkdir(&boxes_store_path(&base), MkdirOptions::RECURSIVE).unwrap();
    let store = loaded(&base, None).await;
    assert!(store.blocked_reason().is_some());
    let error = store.insert(record("eeeeeeeeeeee")).await.unwrap_err();
    assert_eq!(error.downcast_ref::<BoxError>().map(|error| error.status), Some(503));
    assert!(sync::stat(&boxes_store_path(&base)).unwrap().is_directory(), "left as it was");
}

/// box-secrets.json is written 0600 and secrets read back only through the store
#[rt::test]
async fn secrets_are_written_0600() {
    let base = temp_base();
    let store = loaded(&base, None).await;
    let credentials = IndexMap::from([("apiKey".to_owned(), "secret-value-1234".to_owned())]);
    let tailscale = TailscaleSecrets { api_token: Some("tskey-api-abcdefgh".into()), ..Default::default() };
    store.set_provider_credentials("hetzner", Some(credentials.clone())).await.unwrap();
    store.set_tailscale(Some(tailscale.clone())).await.unwrap();
    store.set_windows_password("ffffffffffff", Some("P@ssw0rd-long-enough")).await.unwrap();
    assert_eq!(sync::stat(&box_secrets_path(&base)).unwrap().mode & 0o777, 0o600);

    let reloaded = loaded(&base, None).await;
    assert_eq!(reloaded.provider_credentials("hetzner"), Some(credentials));
    assert!(reloaded.tailscale() == Some(tailscale));
    assert_eq!(reloaded.windows_password("ffffffffffff").as_deref(), Some("P@ssw0rd-long-enough"));
    reloaded.set_provider_credentials("hetzner", None).await.unwrap();
    assert_eq!(reloaded.provider_credentials("hetzner"), None);
}

/// a failed write leaves memory unchanged
#[rt::test]
async fn a_failed_write_leaves_memory_unchanged() {
    let base = temp_base();
    let store = loaded(&base, None).await;
    store.insert(record("aaaaaaaaaaaa")).await.unwrap();
    // Replace the file with a directory: the atomic rename onto it fails.
    let file = boxes_store_path(&base);
    sync::rm(&file, RmOptions::default()).unwrap();
    sync::mkdir(&join(&[&file, "x"]), MkdirOptions::RECURSIVE).unwrap();
    store.update("aaaaaaaaaaaa", destroy).await.unwrap_err();
    assert_eq!(store.get("aaaaaaaaaaaa").unwrap().state, "ready");
}
