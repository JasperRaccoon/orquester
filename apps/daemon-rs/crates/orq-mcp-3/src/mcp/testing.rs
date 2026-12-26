//! Port of apps/daemon/src/mcp/testing.ts
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{EventMessage, HtmlRenderReference, Workflow};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonApiOptional, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview,
    HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::events::Subscription;
use rt::stream::{Bytes, Readable};
use rt::{LocalBoxFuture, Result};
use serde::Serialize;
use serde_json::Value;
use std::cell::RefCell;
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
        todo!()
    }

    /// How many subscriptions are open.
    pub fn listener_count(&self) -> usize {
        self.listeners.borrow().len()
    }

    /// `request`, whatever [`overrides`](Self::overrides) says.
    pub async fn default_request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        todo!()
    }

    /// `upload_attachment`, whatever [`overrides`](Self::overrides) says.
    pub async fn default_upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        todo!()
    }

    /// `subscribe`, whatever [`overrides`](Self::overrides) says.
    pub fn default_subscribe(&self, listener: DaemonEventListener) -> Subscription {
        todo!()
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
    todo!()
}

/// A `GET …/head` answer from a `GET …/thread` one, as the daemon's proxy derives it from a host that predates the head route: a
/// snapshot through `thread_head_of` (with the head's query), anything else (an error, an events answer) as it came.
pub fn head_from_thread_read(read: DaemonResponse, query: Option<&IndexMap<String, String>>) -> DaemonResponse {
    todo!()
}

/// [`serve_workflow_references`]' optional arguments.
#[derive(Clone, Default)]
pub struct ServeWorkflowReferencesOptions {
    /// The records the store cannot read. Default: none.
    pub unreadable: Option<Rc<dyn Fn() -> Vec<Value>>>,
    /// An existing project's workspace, as the daemon's wired `project_path_filter` names it (`None`: unknown). Default: the name of
    /// the project's parent directory.
    pub workspace_of_path: Option<Rc<dyn Fn(&str) -> Option<String>>>,
}

/// The workflow reference index's routes (`workflow_references` / `prompt_references`), answered as the daemon answers them: by a REAL
/// `WorkflowReferenceIndex` rebuilt from `workflows()` (and `unreadable()`) on every request. Returns `api`, to chain.
pub fn serve_workflow_references(
    api: &Rc<FakeDaemonApi>,
    workflows: impl Fn() -> Vec<Rc<Workflow>> + 'static,
    options: ServeWorkflowReferencesOptions,
) -> Rc<FakeDaemonApi> {
    todo!()
}
