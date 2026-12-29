//! Port of apps/daemon/src/workflows/agent/validation-catalog.test.ts
use super::*;
use orq_api_5::api_pkg::{HtmlRenderReference, WorkflowAgentCatalogEntry};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview, HtmlPreviewRequest,
    HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{FakeChatHost, FakeChatHostOptions};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async};
use rt::events::Subscription;
use rt::stream::Readable;
use rt::{Deferred, Error, Result, time};
use serde_json::json;

fn host() -> Rc<FakeChatHost> {
    FakeChatHost::new(FakeChatHostOptions::new(FakeClock::starting_at("2026-09-28T12:00:00.000Z")))
}
fn catalog(api: impl Fn() -> Option<Rc<dyn DaemonApi>> + 'static) -> Rc<dyn ValidationCatalog> {
    create_validation_catalog(ValidationCatalogOptions { api: Rc::new(api), logger: None })
}

/// nothing is known before the client is attached; ready() then reads the host's catalogue
#[rt::test]
async fn nothing_is_known_before_the_client_is_attached() {
    let api = Rc::new(RefCell::new(None::<Rc<dyn DaemonApi>>));
    let attached = api.clone();
    let catalog = catalog(move || attached.borrow().clone());
    catalog.ready().await;
    assert_eq!(catalog.current(), None);
    *api.borrow_mut() = Some(host());
    catalog.ready().await;
    let read = catalog.current().unwrap();
    let codex = WorkflowAgentCatalogEntry { id: "codex".into(), enabled: Some(true), models: Some(vec!["gpt-5".into()]) };
    assert_eq!(read.agents.iter().find(|agent| agent.id == "codex"), Some(&codex));
}

/// An API whose every request is counted, answering from `host`, or with `{}` of the status `at_once` names, within the call.
struct CountingApi {
    requests: Cell<usize>,
    at_once: Cell<Option<i64>>,
    /// Holds every read at its first request, the registry's, until the test resolves its entry.
    held: Option<RefCell<Vec<Deferred<()>>>>,
    host: Rc<FakeChatHost>,
}

#[async_trait(?Send)]
impl DaemonApi for CountingApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        self.requests.set(self.requests.get() + 1);
        if let Some(status) = self.at_once.get() {
            return Ok(DaemonResponse { status, body: json!({}) });
        }
        if let Some(held) = self.held.as_ref().filter(|_| path == "/api/registry") {
            let answered = Deferred::new();
            held.borrow_mut().push(answered.clone());
            answered.promise().await;
        }
        self.host.request(method, path, opts).await
    }
    async fn upload_attachment(&self, _session_id: &str, _meta: UploadAttachmentMeta, _bytes: Readable) -> Result<UploadAttachmentResponse> {
        Err(Error::new("no uploads in tests"))
    }
    fn subscribe(&self, _listener: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    async fn preview_html_render(&self, _request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    fn fs_root(&self) -> String {
        "/w".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

/// A catalogue over a counting API, at the time 1,000,000.
fn counting(at_once: Option<i64>) -> (Rc<CountingApi>, Rc<dyn ValidationCatalog>) {
    time::mock_now(1_000_000);
    let api = Rc::new(CountingApi { requests: Cell::new(0), at_once: Cell::new(at_once), held: None, host: host() });
    let read = api.clone();
    (api, catalog(move || Some(read.clone())))
}

/// a failed read is not retried on every request, only once the refresh window has passed
#[rt::test(paused)]
async fn a_failed_read_backs_off() {
    let (api, catalog) = counting(Some(500));
    catalog.ready().await;
    let after_first = api.requests.get();
    assert!(after_first > 0);
    for _ in 0..5 {
        assert_eq!(catalog.current(), None);
        catalog.ready().await;
    }
    assert_eq!(api.requests.get(), after_first, "no read inside the backoff");
    time::advance(29_999).await;
    catalog.ready().await;
    assert_eq!(api.requests.get(), after_first);
    time::advance(1).await;
    catalog.ready().await;
    assert_eq!(api.requests.get(), after_first * 2, "one more read once the window has passed");
}

/// expire() reads again at once — even inside a failure's backoff — and keeps the last reading until then
#[rt::test(paused)]
async fn expire_reads_again_at_once() {
    let (api, catalog) = counting(None);
    catalog.ready().await;
    let first = catalog.current();
    assert!(first.is_some());
    let reads = api.requests.get();
    // Fresh: no read.
    catalog.ready().await;
    assert_eq!(api.requests.get(), reads);
    // A failing read after expire keeps the last reading, then backs off.
    api.at_once.set(Some(500));
    catalog.expire();
    assert_eq!(catalog.current(), first, "the last reading answers while the new one is read");
    catalog.ready().await;
    assert_eq!(catalog.current(), first);
    let failed = api.requests.get();
    catalog.ready().await;
    assert_eq!(api.requests.get(), failed, "backing off");
    // A change: read again at once.
    api.at_once.set(None);
    catalog.expire();
    catalog.ready().await;
    assert!(api.requests.get() > failed);
    assert_eq!(catalog.current(), first);
}

/// ready() waits for the newer read when expire() overtakes the one it started, and only one read follows
#[rt::test]
async fn ready_waits_for_the_read_that_overtook_its_own() {
    let api = Rc::new(CountingApi { requests: Cell::new(0), at_once: Cell::new(None), held: Some(RefCell::default()), host: host() });
    let read = api.clone();
    let catalog = catalog(move || Some(read.clone()));
    let ready = || {
        let catalog = catalog.clone();
        rt::spawn(async move { catalog.ready().await })
    };
    let reads = || api.held.as_ref().unwrap().borrow().clone();
    let save = ready();
    flush_async().await;
    catalog.expire();
    let newer = ready();
    flush_async().await;
    reads()[0].resolve(());
    flush_async().await;
    assert!(!save.is_settled(), "the overtaken read's answer was dropped");
    assert_eq!(catalog.current(), None);
    assert_eq!(reads().len(), 2, "current() joins the newer read");
    reads()[1].resolve(());
    save.await;
    newer.await;
    assert!(catalog.current().is_some());
}

/// current() answers what was known before the refresh it starts, even over an API that answers within the call
#[rt::test]
async fn current_answers_what_was_known_before_its_refresh() {
    let (_, catalog) = counting(Some(200));
    assert_eq!(catalog.current(), None);
    assert!(catalog.current().is_some());
}
