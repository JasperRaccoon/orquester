//! Port of apps/daemon/src/workflows/catalog-events.test.ts
//!
//! The rail's problem chip follows the agent catalogue: a registry or provider change on the bus re-reads the catalogue at once and re-publishes a
//! row whose errors changed, through the REAL wiring and routes, with the [`FakeChatHost`] as the daemon's own client.
use crate::support::*;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{EventMessage, HtmlRenderReference};
use orq_mcp_6::mcp::daemon_api::{
    DaemonApi, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRequestOptions, DaemonResponse, HtmlPreview, HtmlPreviewRequest,
    HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{DEFAULT_FAKE_AGENTS, FakeModel};
use rt::Result;
use rt::events::Subscription;
use rt::stream::Readable;

/// The fake host with a bus of its own for registry events (the fake host only speaks for sessions).
struct WithRegistryBus {
    host: Rc<FakeChatHost>,
    listeners: Rc<RefCell<IndexMap<usize, DaemonEventListener>>>,
    seq: Cell<usize>,
}
impl WithRegistryBus {
    fn providers_changed(&self) {
        self.seq.set(self.seq.get() + 1);
        let event: EventMessage = rt::json::from_value(json!({
            "id": format!("r{}", self.seq.get()), "channel": "registry", "type": "agent.providers.changed", "createdAt": "2026-09-29T12:00:00.000Z", "payload": {},
        }))
        .unwrap();
        let listeners: Vec<_> = self.listeners.borrow().values().cloned().collect();
        for listener in listeners {
            listener(&event).unwrap();
        }
    }
}
#[async_trait(?Send)]
impl DaemonApi for WithRegistryBus {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        self.host.request(method, path, opts).await
    }
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        self.host.upload_attachment(session_id, meta, bytes).await
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        let off = self.host.subscribe(listener.clone());
        self.seq.set(self.seq.get() + 1);
        let (id, listeners) = (self.seq.get(), self.listeners.clone());
        listeners.borrow_mut().insert(id, listener);
        Subscription::new(move || {
            off.off();
            let _gone = listeners.borrow_mut().shift_remove(&id);
        })
    }
    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        self.host.publish_html_render(request).await
    }
    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        self.host.preview_html_render(request).await
    }
    fn fs_root(&self) -> String {
        DaemonApi::fs_root(&*self.host)
    }
    fn workspaces_dir(&self) -> String {
        DaemonApi::workspaces_dir(&*self.host)
    }
}

/// The row an event carries.
fn row_of(event: &EventMessage) -> Option<&Value> {
    (event.channel == "workflows" && event.r#type == "workflow.upserted").then(|| event.payload.get("workflow")).flatten()
}

/// "a provider change re-judges the rows: the problem goes out, and comes back, without an edit"
#[rt::test]
async fn a_provider_change_re_judges_the_rows() {
    let dir = temp_appdir(&["acme/app"]).await.unwrap();
    let host = FakeChatHost::new(FakeChatHostOptions::new(FakeClock::starting_at("2026-09-29T12:00:00.000Z")));
    let api = Rc::new(WithRegistryBus { host: host.clone(), listeners: Rc::default(), seq: Cell::new(0) });
    let client = api.clone();
    let h = boot(&dir.root, BootOptions { engine_api: Some(Box::new(move |_| client)), ..Default::default() }).await.unwrap();
    let created = create(&h, json!({
        "name": "Nightly",
        "project": { "kind": "existing", "projectPath": join(&[&dir.workspaces_dir, "acme", "app"]) },
        "nodes": [
            { "type": "trigger.manual", "name": "Start", "config": {} },
            { "type": "agent", "name": "NightlyTask", "config": { "prompt": { "kind": "text", "text": "Tidy" }, "chain": [{ "agent": "claude", "model": "opus[1m]" }] } },
        ],
        "edges": [{ "source": "Start", "target": "NightlyTask" }],
    }))
    .await;
    let id = string(&created["workflow"]["id"]);

    let listed = get(&h, "/api/workflows").await.body;
    let row = listed["workflows"].as_array().unwrap().iter().find(|row| row["id"] == id.as_str()).unwrap();
    assert_eq!(row["errorCount"], 1);
    assert_eq!(row["errors"][0]["code"], "unknown_model");

    let row_with = |errors: i64| {
        let id = id.clone();
        move |event: &EventMessage| row_of(event).is_some_and(|row| row["id"] == id.as_str() && row["errorCount"] == errors)
    };
    // The provider is probed again and now lists the slug: the row goes out without its problem.
    let mut agents = DEFAULT_FAKE_AGENTS.clone();
    agents.iter_mut().find(|agent| agent.id == "claude").unwrap().models.push(FakeModel::new("opus[1m]", "Opus (1M)"));
    host.agents.replace(agents);
    let since = h.events.borrow().len();
    api.providers_changed();
    let fixed = h.wait_event_since(row_with(0), 20_000, since).await.unwrap();
    assert_eq!(row_of(&fixed).unwrap().get("errors"), None);

    // And back.
    host.agents.replace(DEFAULT_FAKE_AGENTS.clone());
    let since = h.events.borrow().len();
    api.providers_changed();
    let broken = h.wait_event_since(row_with(1), 20_000, since).await.unwrap();
    assert_eq!(row_of(&broken).unwrap()["errors"][0]["field"], "config.chain.0.model");
    h.close().await.unwrap();
    dir.cleanup().await.unwrap();
}
