//! What `imports.test.ts` (ported in orq-boxes-lends-1) does not cover: a caller that goes away during a scan, and a copy's key order.
use super::*;
use orq_api_5::api_pkg::SessionProfileItemDraft;
use orq_session_profiles_1::session_profiles::store::{CreateStoredProfileInput, SessionProfileStoreOptions};
use rt::Deferred;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::Cell;
use std::future::Future;
use std::task::Poll;

/// No test here reads a Global setup.
struct NoGlobal;
#[async_trait(?Send)]
impl SessionProfileGlobalConfig for NoGlobal {
    async fn snapshot(&self, _: SessionProfileAgentId) -> rt::Result<AgentProfileSnapshot> {
        Err(Error::new("not reached"))
    }
    async fn read_item(&self, _: SessionProfileAgentId, _: &str) -> rt::Result<ProfileItemDetail> {
        Err(Error::new("not reached"))
    }
    async fn read_instructions(&self, _: SessionProfileAgentId) -> rt::Result<ProfileInstructionsResponse> {
        Err(Error::new("not reached"))
    }
    async fn export_item(&self, _: SessionProfileAgentId, _: &str) -> rt::Result<PortableItem> {
        Err(Error::new("not reached"))
    }
    async fn plugin_source(&self, _: SessionProfileAgentId, _: &str, _: &str) -> rt::Result<PluginSourceLocation> {
        Err(Error::new("not reached"))
    }
}

/// A scan that ends when `gate` settles.
#[derive(Default)]
struct GatedScanner {
    started: Deferred<()>,
    gate: Deferred<()>,
    scans: Cell<u32>,
}
#[async_trait(?Send)]
impl SessionProfileScanner for GatedScanner {
    async fn scan_git(&self, _: &str) -> rt::Result<ProfileImportScanResponse> {
        self.scans.set(self.scans.get() + 1);
        self.started.resolve(());
        self.gate.promise().await;
        Ok(ProfileImportScanResponse { import_id: format!("scan-{}", self.scans.get()), ..Default::default() })
    }
    async fn scan_upload(&self, _: &str, _: &str) -> rt::Result<ProfileImportScanResponse> {
        self.scan_git("").await
    }
    async fn take(&self, _: &str, _: &[String]) -> rt::Result<ProfileImportTake> {
        Err(Error::new("taken"))
    }
}

struct Harness {
    _dir: TempDir,
    store: Rc<SessionProfileStore>,
    scanner: Rc<GatedScanner>,
    imports: Rc<SessionProfileImports>,
}
fn harness() -> Harness {
    let dir = temp_dir("orq-sp-imports-");
    let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: dir.join("appdir"), new_id: None, now: None });
    let scanner = Rc::new(GatedScanner::default());
    let options = SessionProfileImportsOptions::new(store.clone(), Rc::new(NoGlobal), scanner.clone(), dir.join("work"));
    Harness { imports: SessionProfileImports::new(options), _dir: dir, store, scanner }
}
impl Harness {
    async fn create(&self, name: &str) -> StoredSessionProfile {
        self.store.create(CreateStoredProfileInput { name: name.into(), ..Default::default() }).await.unwrap()
    }
}

/// Runs `call` until the scan has started, then drops it.
async fn abandon(call: impl Future, started: rt::Promise<()>) {
    let (mut call, mut started) = (Box::pin(call), Box::pin(started));
    std::future::poll_fn(|cx| {
        assert!(call.as_mut().poll(cx).is_pending());
        match started.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(()),
            Poll::Pending => Poll::Pending,
        }
    })
    .await;
}

/// The scan of a caller that went away still ends, as a JS promise does, and stays its profile's.
#[rt::test]
async fn a_scan_whose_caller_goes_away_still_ends() {
    for upload in [false, true] {
        let h = harness();
        let id = h.create("Mine").await.manifest.id;
        let started = h.scanner.started.promise();
        if upload {
            abandon(h.imports.scan_upload(&id, "a.zip", "/a.zip"), started).await;
        } else {
            abandon(h.imports.scan_git(&id, "https://example.com/a/b"), started).await;
        }
        h.scanner.gate.resolve(());
        // The abandoned scan is woken first, and the second one reads files before it ends: it ends after it.
        h.imports.scan_git(&id, "https://example.com/a/b").await.unwrap();
        let request = TakeSessionProfileImportRequest { revision: "1".into(), ..Default::default() };
        assert_eq!(h.imports.take_scan(&id, "scan-1", request).await.unwrap_err().message(), "taken");
    }
}

/// Integer-like names come first in a JS object, whatever the order the source profile lists them in.
#[rt::test]
async fn a_copied_servers_keys_are_ordered_as_in_js() {
    let h = harness();
    let source = h.create("Source").await.manifest.id;
    let headers = json!([{ "key": "X-Token", "value": "t" }, { "key": "10", "value": "ten" }, { "key": "2", "value": "two" }]);
    let mcp = json!({ "name": "remote", "transport": "http", "url": "https://mcp.example.com/mcp", "headers": headers });
    let draft: SessionProfileItemDraft = serde_json::from_value(json!({ "kind": "mcp", "mcp": mcp })).unwrap();
    let item = h.store.create_item(&source, "1", draft).await.unwrap().item_id;

    let target = h.create("Target").await.manifest.id;
    let request = json!({ "revision": "1", "fromProfileId": source, "itemIds": [item] });
    let copied = h.imports.copy_from(&target, serde_json::from_value(request).unwrap()).await.unwrap();
    assert_eq!(copied.notes, Vec::<String>::new());
    let SessionProfileItemRecordBody::Mcp { mcp } = &copied.profile.items[0].record().unwrap().body else { panic!("not an MCP server") };
    assert_eq!(mcp.header_keys.as_deref().unwrap(), ["2", "10", "X-Token"]);
}
