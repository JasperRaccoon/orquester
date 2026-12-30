//! Port of apps/daemon/src/mcp/testing.ts
use super::fixtures::json::{accounts, place, providers, registry, thread};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{EventMessage, HtmlRenderReference, Workflow, WorkflowProject, WorkflowReference};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadSnapshotPayload, thread_head_of, thread_head_query_of};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonApiOptional, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview,
    HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_1::workflows::reference_index::{ReferenceIndexSource, WorkflowReferenceIndex};
use rt::events::Subscription;
use rt::fs::{MkdirOptions, sync};
use rt::path::{basename, dirname};
use rt::stream::{Bytes, Readable};
use rt::testing::{TempDir, temp_dir};
use rt::{LocalBoxFuture, Result, date, json, num, uri};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One request made; `query` and `body` only when given.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub method: DaemonMethod,
    pub path: String,
    pub query: Option<IndexMap<String, String>>,
    pub body: Option<Value>,
}

/// One upload, its stream read whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Upload {
    pub session_id: String,
    pub meta: UploadAttachmentMeta,
    pub bytes: Bytes,
}

/// What a function responder is told.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResponderCall {
    pub query: Option<IndexMap<String, String>>,
    pub body: Option<Value>,
    pub path: String,
}

/// A route's answer: canned, or computed.
#[derive(Clone)]
pub enum Responder {
    Response(DaemonResponse),
    Function(Rc<dyn Fn(&ResponderCall) -> Result<DaemonResponse>>),
}

#[derive(Clone)]
struct Route {
    method: DaemonMethod,
    path: String,
    responder: Responder,
}

type UploadHandler = Rc<dyn Fn(&str, &UploadAttachmentMeta, &Bytes) -> UploadAttachmentResponse>;
type PublishHandler = Rc<dyn Fn(&HtmlRenderPublishRequest) -> DaemonOutcome<HtmlRenderReference>>;
type PreviewHandler = Rc<dyn Fn(&HtmlPreviewRequest) -> DaemonOutcome<HtmlPreview>>;

/// Replacements of the three methods tests assign over (`api.request = …`). One that wants the real behaviour calls the inherent
/// `default_*` method of the same name.
#[derive(Clone, Default)]
pub struct FakeDaemonApiOverrides {
    pub request: Option<Rc<dyn Fn(DaemonMethod, String, DaemonRequestOptions) -> LocalBoxFuture<'static, Result<DaemonResponse>>>>,
    pub upload_attachment: Option<Rc<dyn Fn(String, UploadAttachmentMeta, Readable) -> LocalBoxFuture<'static, Result<UploadAttachmentResponse>>>>,
    pub subscribe: Option<Rc<dyn Fn(DaemonEventListener) -> Subscription>>,
}

/// In-memory [`DaemonApi`] for tool tests. The rules a test can rely on:
///
/// - Routes. [`on`](Self::on) registers a route; a request takes the NEWEST registered route whose method matches and whose path
///   matches, exactly or as a prefix when the registered path ends in `*` (`"/api/sessions/*"`). Exact and prefix routes are not
///   ranked: registration order alone decides, so a later `on` overrides an earlier one for the paths it covers. `opts.query` never
///   takes part in matching (a `?` written into `path` itself is part of the path and matches literally); a function responder
///   ([`on_fn`](Self::on_fn)) receives `{query, body, path}` and can branch on it.
/// - Answers. A responder is a canned `DaemonResponse` or a function returning one; a function that fails makes `request` fail (a
///   transport failure). An unmatched request answers `404 {code: "NOT_FOUND"}`; it never fails. Every request, matched or not, is
///   appended to `calls`.
/// - Thread heads. A `GET /api/sessions/:id/head` no route matches is answered as the daemon answers it against a host without the
///   head route: from that session's `/thread` route (its snapshot through `thread_head_of`, any other answer passed through), see
///   [`head_from_thread_read`]. Only the head call is recorded in `calls`.
/// - Uploads. `upload_attachment` reads the whole stream into `uploads`, then answers with the [`on_upload`](Self::on_upload)
///   handler, else a 200 AttachmentRef (`image` for an image/* type); a source stream that errors makes it fail. `InjectDaemonApi`
///   answers that case 503 HOST_UNAVAILABLE instead.
/// - Bus. [`emit`](Self::emit) delivers synchronously, as `Broadcaster::publish` does over the sinks `InjectDaemonApi::subscribe`
///   adds: it walks the LIVE subscriber set in subscription order (a listener removed mid-delivery is skipped, one added is reached),
///   each `subscribe` call is its own subscription even for the same function, and a listener that fails is swallowed and stays
///   subscribed.
///
/// TS subclasses that add one of the optional operations (and `Object.assign(api, {…})`) set `optional`; `api.request = …` is
/// [`overrides`](Self::overrides). No field is borrowed while a handler, responder or listener runs.
pub struct FakeDaemonApi {
    /// Every request, in order; clear it with `api.calls.take()`.
    pub calls: RefCell<Vec<Call>>,
    pub uploads: RefCell<Vec<Upload>>,
    pub fs_root: RefCell<String>,
    pub workspaces_dir: RefCell<String>,
    /// `html_render` publishes, as the toolkit asked for them; answered by [`on_publish_html`](Self::on_publish_html).
    pub publishes: RefCell<Vec<HtmlRenderPublishRequest>>,
    /// `html_preview` requests; answered by [`on_preview_html`](Self::on_preview_html).
    pub previews: RefCell<Vec<HtmlPreviewRequest>>,
    /// The optional operations it has: none by default.
    pub optional: RefCell<DaemonApiOptional>,
    pub overrides: RefCell<FakeDaemonApiOverrides>,
    /// Newest first.
    routes: RefCell<Vec<Route>>,
    /// One entry per `subscribe` call, by its own number, in subscription order.
    listeners: Rc<RefCell<IndexMap<u64, DaemonEventListener>>>,
    next_listener: Cell<u64>,
    upload_handler: RefCell<Option<UploadHandler>>,
    publish_handler: RefCell<PublishHandler>,
    preview_handler: RefCell<PreviewHandler>,
}

impl FakeDaemonApi {
    /// No routes, both roots at `/w`.
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            calls: RefCell::default(),
            uploads: RefCell::default(),
            fs_root: RefCell::new("/w".into()),
            workspaces_dir: RefCell::new("/w".into()),
            publishes: RefCell::default(),
            previews: RefCell::default(),
            optional: RefCell::default(),
            overrides: RefCell::default(),
            routes: RefCell::default(),
            listeners: Rc::default(),
            next_listener: Cell::default(),
            upload_handler: RefCell::default(),
            publish_handler: RefCell::new(Rc::new(|_| Err(DaemonRefusal::new("UNAVAILABLE", "no fake publish")))),
            preview_handler: RefCell::new(Rc::new(|_| Err(DaemonRefusal::new("UNAVAILABLE", "no fake preview")))),
        })
    }

    /// `api.fsRoot = api.workspacesDir = root`.
    pub fn set_roots(&self, root: &str) {
        self.fs_root.replace(root.to_owned());
        self.workspaces_dir.replace(root.to_owned());
    }

    fn route(self: &Rc<Self>, method: DaemonMethod, path: &str, responder: Responder) -> Rc<Self> {
        self.routes.borrow_mut().insert(0, Route { method, path: path.to_owned(), responder });
        self.clone()
    }

    /// `on(method, path, response)`: a canned answer. Chains.
    pub fn on(self: &Rc<Self>, method: DaemonMethod, path: &str, response: DaemonResponse) -> Rc<Self> {
        self.route(method, path, Responder::Response(response))
    }

    /// `on(method, path, (call) => response)`: a computed answer, or the failure of the request. Chains.
    pub fn on_fn(self: &Rc<Self>, method: DaemonMethod, path: &str, responder: impl Fn(&ResponderCall) -> Result<DaemonResponse> + 'static) -> Rc<Self> {
        self.route(method, path, Responder::Function(Rc::new(responder)))
    }

    /// Answer uploads with `handler(session_id, meta, bytes)`. Chains.
    pub fn on_upload(self: &Rc<Self>, handler: impl Fn(&str, &UploadAttachmentMeta, &Bytes) -> UploadAttachmentResponse + 'static) -> Rc<Self> {
        self.upload_handler.replace(Some(Rc::new(handler)));
        self.clone()
    }

    /// Answer `publish_html_render` with `handler`. Chains.
    pub fn on_publish_html(self: &Rc<Self>, handler: impl Fn(&HtmlRenderPublishRequest) -> DaemonOutcome<HtmlRenderReference> + 'static) -> Rc<Self> {
        self.publish_handler.replace(Rc::new(handler));
        self.clone()
    }

    /// Answer `preview_html_render` with `handler`. Chains.
    pub fn on_preview_html(self: &Rc<Self>, handler: impl Fn(&HtmlPreviewRequest) -> DaemonOutcome<HtmlPreview> + 'static) -> Rc<Self> {
        self.preview_handler.replace(Rc::new(handler));
        self.clone()
    }

    /// Deliver a bus event to every listener, now.
    pub fn emit(&self, event: &EventMessage) {
        // Numbers rise in subscription order, so the live set is walked by them.
        let mut last = None;
        loop {
            let next = self.listeners.borrow().iter().find(|(id, _)| last.is_none_or(|last| **id > last)).map(|(id, listener)| (*id, listener.clone()));
            let Some((id, listener)) = next else { return };
            last = Some(id);
            let _ = listener(event); // swallowed, and the listener stays: InjectDaemonApi's sink never throws
        }
    }

    /// How many subscriptions are open.
    pub fn listener_count(&self) -> usize {
        self.listeners.borrow().len()
    }

    /// `request`, whatever [`overrides`](Self::overrides) says.
    pub async fn default_request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        let DaemonRequestOptions { query, body, .. } = opts;
        self.calls.borrow_mut().push(Call { method, path: path.into(), query: query.clone(), body: body.clone() });
        let route = self.find(method, path);
        if route.is_none()
            && method == DaemonMethod::Get
            && let Some(head) = rt::re!(r"^\/api\/sessions\/([^/]+)\/head$").exec(path)
        {
            let thread_path = format!("/api/sessions/{}/thread", head.str(1));
            if let Some(thread) = self.find(DaemonMethod::Get, &thread_path) {
                let read = answer(&thread, ResponderCall { path: thread_path, ..Default::default() })?;
                return Ok(head_from_thread_read(read, query.as_ref()));
            }
        }
        match route {
            Some(route) => answer(&route, ResponderCall { query, body, path: path.into() }),
            None => Ok(DaemonResponse { status: 404, body: json!({ "code": "NOT_FOUND", "message": format!("no fake route for {method} {path}") }) }),
        }
    }

    /// The newest route that takes the request.
    fn find(&self, method: DaemonMethod, path: &str) -> Option<Responder> {
        let routes = self.routes.borrow();
        let route = routes.iter().find(|r| {
            r.method == method
                && match r.path.strip_suffix('*') {
                    Some(prefix) => path.starts_with(prefix),
                    None => r.path == path,
                }
        });
        route.map(|r| r.responder.clone())
    }

    /// `upload_attachment`, whatever [`overrides`](Self::overrides) says.
    pub async fn default_upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        let mut read = Vec::new();
        let mut chunks = bytes.iter();
        while let Some(chunk) = chunks.next().await {
            read.extend_from_slice(&chunk?);
        }
        let bytes = Bytes::from(read);
        let nth = {
            let mut uploads = self.uploads.borrow_mut();
            uploads.push(Upload { session_id: session_id.into(), meta: meta.clone(), bytes: bytes.clone() });
            uploads.len()
        };
        let handler = self.upload_handler.borrow().clone();
        if let Some(handler) = handler {
            return Ok(handler(session_id, &meta, &bytes));
        }
        let image = meta.r#type.as_deref().is_some_and(|mime| mime.starts_with("image/"));
        let mut value = json!({ "type": if image { "image" } else { "file" }, "id": format!("{session_id}-att-{nth}"), "name": meta.name });
        if let Some(mime) = meta.r#type {
            value["mimeType"] = mime.into();
        }
        value["sizeBytes"] = bytes.len().into();
        Ok(UploadAttachmentResponse { status: 200, value })
    }

    /// `subscribe`, whatever [`overrides`](Self::overrides) says.
    pub fn default_subscribe(&self, listener: DaemonEventListener) -> Subscription {
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        self.listeners.borrow_mut().insert(id, listener);
        let listeners = Rc::downgrade(&self.listeners);
        Subscription::new(move || {
            if let Some(listeners) = listeners.upgrade() {
                let removed = listeners.borrow_mut().shift_remove(&id);
                drop(removed); // out of the borrow: what it owns may unsubscribe too
            }
        })
    }
}

/// What a responder answers a call.
fn answer(responder: &Responder, call: ResponderCall) -> Result<DaemonResponse> {
    match responder {
        Responder::Response(response) => Ok(response.clone()),
        Responder::Function(respond) => respond(&call),
    }
}

#[async_trait(?Send)]
impl DaemonApi for FakeDaemonApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        let replaced = self.overrides.borrow().request.clone();
        match replaced {
            Some(request) => request(method, path.to_owned(), opts).await,
            None => self.default_request(method, path, opts).await,
        }
    }
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        let replaced = self.overrides.borrow().upload_attachment.clone();
        match replaced {
            Some(upload) => upload(session_id.to_owned(), meta, bytes).await,
            None => self.default_upload_attachment(session_id, meta, bytes).await,
        }
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        let replaced = self.overrides.borrow().subscribe.clone();
        match replaced {
            Some(subscribe) => subscribe(listener),
            None => self.default_subscribe(listener),
        }
    }
    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        self.publishes.borrow_mut().push(request.clone());
        let handler = self.publish_handler.borrow().clone();
        Ok(handler(&request))
    }
    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        self.previews.borrow_mut().push(request.clone());
        let handler = self.preview_handler.borrow().clone();
        Ok(handler(&request))
    }
    fn optional(&self) -> DaemonApiOptional {
        self.optional.borrow().clone()
    }
    fn fs_root(&self) -> String {
        self.fs_root.borrow().clone()
    }
    fn workspaces_dir(&self) -> String {
        self.workspaces_dir.borrow().clone()
    }
}

/// A bus event as the daemon publishes it, on the `sessions` channel.
pub fn bus_event(r#type: &str, payload: impl Serialize) -> EventMessage {
    bus_event_on("sessions", r#type, payload)
}

/// [`bus_event`] with its third argument: the channel.
pub fn bus_event_on(channel: &str, r#type: &str, payload: impl Serialize) -> EventMessage {
    EventMessage {
        id: format!("{type}-{}", num::to_string(num::random())),
        channel: channel.into(),
        r#type: r#type.into(),
        created_at: date::now_iso(),
        payload: json::to_value(&payload),
        seq: None,
    }
}

/// A `GET …/head` answer from a `GET …/thread` one, as the daemon's proxy derives it from a host that predates the head route: a
/// snapshot through `thread_head_of` (with the head's query), anything else (an error, an events answer) as it came. Panics on a
/// `snapshot` answer whose `thread` is no snapshot: a mistake of the test serving it.
pub fn head_from_thread_read(read: DaemonResponse, query: Option<&IndexMap<String, String>>) -> DaemonResponse {
    if read.status >= 400 || json::get_str(&read.body, &["kind"]) != Some("snapshot") {
        return read;
    }
    let thread = read.body.get("thread").unwrap_or(&Value::Null);
    let snapshot: ThreadSnapshotPayload = json::from_ref(thread).unwrap_or_else(|error| panic!("the thread route served no snapshot: {error}"));
    let query = thread_head_query_of(|name| query?.get(name).cloned());
    DaemonResponse { status: read.status, body: json::to_value(&thread_head_of(&snapshot, &query)) }
}

/// `realpath(mkdtemp(prefix))` with `dirs` in it, gone with the test.
pub struct Root {
    _dir: TempDir,
    pub path: String,
}
impl Root {
    pub fn new(prefix: &str, dirs: &[&str]) -> Self {
        let dir = temp_dir(prefix);
        let path = sync::realpath(dir.path()).unwrap();
        let root = Self { _dir: dir, path };
        for sub in dirs {
            root.mkdir(sub);
        }
        root
    }
    pub fn join(&self, relative: &str) -> String {
        format!("{}/{relative}", self.path)
    }
    pub fn mkdir(&self, relative: &str) {
        sync::mkdir(&self.join(relative), MkdirOptions::RECURSIVE).unwrap();
    }
    /// `writeFile(join(root, relative), data)`; its directory exists.
    pub fn write(&self, relative: &str, data: impl AsRef<[u8]>) {
        sync::write_file(&self.join(relative), data).unwrap();
    }
}

/// The entries of a list.
#[track_caller]
pub fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// One string field of each entry of a list.
pub fn pluck(entries: &Value, key: &str) -> Vec<String> {
    list(entries).iter().map(|entry| text_of(entry, key)).collect()
}

/// A string field, "" when it is no string.
pub fn text_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// [`serve_workflow_references`]' optional argument.
#[derive(Clone, Default)]
pub struct ServeWorkflowReferencesOptions {
    /// The records the store cannot read. Default: none.
    pub unreadable: Option<Rc<dyn Fn() -> Vec<Value>>>,
}

/// The workflow reference index's routes (`workflow_references` / `prompt_references`), answered as the daemon answers them: by a REAL
/// `WorkflowReferenceIndex` rebuilt from `workflows()` (and `unreadable()`) on every request. Returns `api`, to chain.
pub fn serve_workflow_references(
    api: &Rc<FakeDaemonApi>,
    workflows: impl Fn() -> Vec<Rc<Workflow>> + 'static,
    options: ServeWorkflowReferencesOptions,
) -> Rc<FakeDaemonApi> {
    const WORKFLOWS: &str = "/api/workflow-references/workflows/";
    const PROMPTS: &str = "/api/workflow-references/prompts/";
    let ServeWorkflowReferencesOptions { unreadable } = options;
    let index = Rc::new(move || {
        let built = WorkflowReferenceIndex::new();
        let unreadable = unreadable.as_ref().map(|unreadable| unreadable()).unwrap_or_default();
        built.rebuild(ReferenceIndexSource { workflows: &workflows(), unreadable: &unreadable, unavailable: None });
        built
    });
    let prompt_index = index.clone();
    // An entry with the workspace of its own project, when known.
    let with_workspace = Rc::new(move |entry: &WorkflowReference, value: Value| {
        let workspace = match &entry.project {
            WorkflowProject::Temp { workspace, .. } => Some(workspace.clone()),
            WorkflowProject::Other(_) => None,
            WorkflowProject::Existing { project_path, .. } => Some(basename(&dirname(project_path))),
        };
        let mut value = value;
        if let Some(workspace) = workspace.filter(|workspace| !workspace.is_empty()) {
            value["workspace"] = workspace.into();
        }
        value
    });
    let use_with_workspace = with_workspace.clone();
    api.on_fn(DaemonMethod::Get, &format!("{WORKFLOWS}*"), move |call| {
        let id = uri::decode_uri_component(&call.path[WORKFLOWS.len()..])?;
        let built = index();
        let found = built.callers(&id);
        let callers = found.callers.map(|callers| callers.iter().map(|caller| with_workspace(caller, json::to_value(caller))).collect::<Vec<_>>());
        let mut body = json!({ "version": found.version, "workflowId": id, "calls": built.calls(&id), "callers": callers });
        if let Some(reason) = found.unknown_reason {
            body["unknownReason"] = reason.into();
        }
        Ok(DaemonResponse { status: 200, body })
    });
    api.on_fn(DaemonMethod::Get, &format!("{PROMPTS}*"), move |call| {
        let prompt_id = uri::decode_uri_component(&call.path[PROMPTS.len()..])?;
        let found = prompt_index().prompt_uses(&prompt_id);
        let workflows: Vec<Value> = found.workflows.iter().map(|used| use_with_workspace(&used.reference, json::to_value(used))).collect();
        let mut body = json!({ "version": found.version, "promptId": prompt_id, "workflows": workflows });
        if let Some(reason) = found.unknown_reason {
            body["unknownReason"] = reason.into();
        }
        Ok(DaemonResponse { status: 200, body })
    })
}

/// What [`session_harness`] made.
pub struct SessionHarness {
    pub api: Rc<FakeDaemonApi>,
    /// The project `acme/api`.
    pub project_path: String,
    /// Gone with the test.
    pub root: Root,
}

/// The daemon of the session tools' tests: `sessions` and thread `c1` (`snap`) in the project `acme/api`, a real directory, and the
/// catalogue the tools read.
pub fn session_harness(sessions: Vec<Value>, snap: Value) -> SessionHarness {
    let root = Root::new("mcp-sessions-", &["acme/api"]);
    let project_path = root.join("acme/api");
    let ok = |body| DaemonResponse { status: 200, body };
    let api = FakeDaemonApi::new();
    api.set_roots(&root.path);
    api.on(DaemonMethod::Get, "/api/sessions", ok(sessions.into_iter().map(|session| place(&project_path, session)).collect()))
        .on(DaemonMethod::Get, "/api/sessions/c1/thread", thread(&project_path, snap))
        .on(
            DaemonMethod::Get,
            "/api/sessions/c1/lineage",
            ok(json!({ "sessionId": "c1", "lineage": null, "parent": null, "children": [], "pendingMerges": [] })),
        )
        .on(DaemonMethod::Get, "/api/registry", ok(registry()))
        .on(DaemonMethod::Get, "/api/agent/providers", ok(providers()))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(accounts()));
    SessionHarness { api, project_path, root }
}
