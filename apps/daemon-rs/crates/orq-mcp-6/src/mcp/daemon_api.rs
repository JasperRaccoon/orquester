//! Port of apps/daemon/src/mcp/daemon-api.ts
//!
//! The one seam between the MCP tools and the daemon: its production implementation [`InjectDaemonApi`] and the per-call binding
//! [`with_principal`]. The `DaemonApi` trait and the types its signatures name live in the contracts crate.
use async_trait::async_trait;
use fastify::Fastify;
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_5::agent_chat::service::{AgentChatService, UploadAttachmentQuery};
use orq_api_5::api_pkg::{BoxSummary, DesktopActionRequest, DeviceActionInput, DevicePlatform, SecretRunSummary, WakeMachineResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CallerPrincipal, HtmlRenderReference};
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_github_1::boxes::broker::broker::TokenBrokerSession;
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxTools;
use orq_contracts_1::mcp::daemon_api_contract::{
    BoxExecRequest, BoxExecResult, BoxForwardResult, BoxJobOutput, BoxTransferResult, DeviceOpenPlan, DeviceToolActionResult, DeviceToolCloseInput,
    DeviceToolCloseResult, DeviceToolForwardInput, DeviceToolForwardResult, DeviceToolInstallInput, DeviceToolInstallResult, DeviceToolList,
    DeviceToolOpenInput, DeviceToolOpenResult, GptImageToolInput, GptImageToolResult, ListFilesResult, ReadFileWindowOptions, ReadFileWindowResult,
};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_html_preview_1::gpt_image::tool_port::GptImageToolPort;
use orq_root_3::broadcaster::Broadcaster;
use rt::Result;
use rt::events::Subscription;
use rt::stream::Readable;
use std::rc::Rc;

pub use orq_contracts_1::mcp::daemon_api_contract::{
    BoxChatFile, BoxTransferRequest, ChatImageRoots, DaemonApi, DaemonApiOptional, DaemonBoxCallOptions, DaemonCall, DaemonChatBox, DaemonChatBoxTarget,
    DaemonDesktopCallOptions, DaemonEventListener, DaemonMachineCallOptions, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions,
    DaemonResponse, DaemonSecretRunOptions, DesktopActionPort, DeviceCallOptions, GptImageCallOptions, HtmlPreview, HtmlPreviewRequest,
    HtmlRenderPublishRequest, MachineWakeToolPort, SecretRunApproval, SecretRunStartInput, SecretRunStartRequest, SecretRunsToolPort,
    UploadAttachmentMeta, UploadAttachmentResponse,
};

/// What [`InjectDaemonApi`] needs of the agent-chat service (TS: a `Pick<AgentChatService, …>`), which is one: `Rc<AgentChatService>` coerces
/// to `Rc<dyn ChatUploads>`.
#[async_trait(?Send)]
pub trait ChatUploads {
    /// See [`AgentChatService::upload_attachment`].
    async fn upload_attachment(self: Rc<Self>, session_id: &str, query: UploadAttachmentQuery, body: Readable) -> Result<UploadAttachmentResponse>;
    /// See [`AgentChatService::publish_html_render`].
    async fn publish_html_render(self: Rc<Self>, input: PublishHtmlRenderInput) -> Result<HtmlRenderReference>;
    /// See [`AgentChatService::preview_html_render`].
    async fn preview_html_render(self: Rc<Self>, input: HtmlPreviewRequest) -> Result<HtmlPreview>;
    /// See [`AgentChatService::attachment_path`]. Optional in TS; without it no attachment is found.
    async fn attachment_path(self: Rc<Self>, _session_id: &str, _attachment_id: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

#[async_trait(?Send)]
impl ChatUploads for AgentChatService {
    async fn upload_attachment(self: Rc<Self>, session_id: &str, query: UploadAttachmentQuery, body: Readable) -> Result<UploadAttachmentResponse> {
        AgentChatService::upload_attachment(&self, session_id, query, body).await
    }
    async fn publish_html_render(self: Rc<Self>, input: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        AgentChatService::publish_html_render(&self, input).await
    }
    async fn preview_html_render(self: Rc<Self>, input: HtmlPreviewRequest) -> Result<HtmlPreview> {
        AgentChatService::preview_html_render(&self, input).await
    }
    async fn attachment_path(self: Rc<Self>, session_id: &str, attachment_id: &str) -> Result<Option<String>> {
        AgentChatService::attachment_path(&self, session_id, attachment_id).await
    }
}

/// A path the client reads: fixed, or read at every use (a long-lived client follows `PUT /api/config/daemon`).
#[derive(Clone)]
pub enum LivePath {
    Fixed(String),
    Live(Rc<dyn Fn() -> String>),
}

impl LivePath {
    /// Read at every use.
    pub fn live(read: impl Fn() -> String + 'static) -> Self {
        Self::Live(Rc::new(read))
    }
    /// The path now.
    pub fn get(&self) -> String {
        match self {
            Self::Fixed(path) => path.clone(),
            Self::Live(read) => read(),
        }
    }
}
impl From<&str> for LivePath {
    fn from(path: &str) -> Self {
        Self::Fixed(path.to_owned())
    }
}
impl From<String> for LivePath {
    fn from(path: String) -> Self {
        Self::Fixed(path)
    }
}

/// [`InjectDaemonApi::new`]'s argument; [`InjectDaemonApiOptions::new`] leaves everything optional out.
#[derive(Clone)]
pub struct InjectDaemonApiOptions {
    /// The app whose routes the requests run on. Strong: a client an app's own route keeps must not hold that app (a reference cycle).
    pub app: Fastify,
    /// The caller's `authorization` header.
    pub authorization: Option<String>,
    /// `None` answers `HOST_UNAVAILABLE`.
    pub agent_chat: Option<Rc<dyn ChatUploads>>,
    pub broadcaster: Rc<Broadcaster>,
    pub fs_root: LivePath,
    pub workspaces_dir: LivePath,
    /// The appdir (`show_image`'s attachments and temp directories); absent: only sandbox paths resolve.
    pub base_dir: Option<String>,
    /// boxes: the temporary-box backend (the daemon's own client of itself has it).
    pub boxes: Option<Rc<TemporaryBoxTools>>,
    /// boxes: which paths live in a box project, for the file reads (absent: all host).
    pub box_registry: Option<Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>>,
    /// boxes: every session, as the token broker reads them (`boxes_of_chat`).
    pub box_sessions: Option<Rc<dyn Fn() -> Vec<TokenBrokerSession>>>,
    /// Devices: the device service (`None` while the plugin is off; absent: not wired here).
    pub devices: Option<Rc<dyn Fn() -> Option<Rc<dyn DeviceToolsPort>>>>,
    /// GPT Image: the image service (`None` while the plugin is off; absent: not wired here).
    pub gpt_image: Option<Rc<dyn Fn() -> Option<Rc<dyn GptImageToolPort>>>>,
    /// Desktops: the desktop manager behind desktop_action (absent: the action route, not abortable).
    pub desktops: Option<Rc<dyn Fn() -> Rc<dyn DesktopActionPort>>>,
    /// Machines: the approved wake behind wake_machine's card (absent: not wired here).
    pub machines: Option<Rc<dyn Fn() -> Option<Rc<dyn MachineWakeToolPort>>>>,
    /// Secrets: the run engine behind run_with_secrets (`None` while the plugin is off; absent: not wired here).
    pub secret_runs: Option<Rc<dyn Fn() -> Option<Rc<dyn SecretRunsToolPort>>>>,
}

impl InjectDaemonApiOptions {
    /// TS's required fields; no `authorization`, no agent chat, nothing optional. Set the rest with `..`.
    pub fn new(app: &Fastify, broadcaster: Rc<Broadcaster>, fs_root: impl Into<LivePath>, workspaces_dir: impl Into<LivePath>) -> Self {
        Self {
            app: app.clone(),
            authorization: None,
            agent_chat: None,
            broadcaster,
            fs_root: fs_root.into(),
            workspaces_dir: workspaces_dir.into(),
            base_dir: None,
            boxes: None,
            box_registry: None,
            box_sessions: None,
            devices: None,
            gpt_image: None,
            desktops: None,
            machines: None,
            secret_runs: None,
        }
    }
}

/// The production [`DaemonApi`]: runs the daemon's own routes in-process with the caller's bearer. A clone is the same client.
///
/// `request`, `upload_attachment`, `subscribe`, the visual pages and the two roots are the trait's; the operations TS declares optional are
/// methods here and ALL present in [`DaemonApi::optional`] (each answers its own "not available" refusal while unwired). Their
/// [`rt::Result`] is what TS's promise may still reject with (see [`DaemonOutcome`]).
#[derive(Clone)]
pub struct InjectDaemonApi {
    opts: Rc<InjectDaemonApiOptions>,
}

impl InjectDaemonApi {
    pub fn new(opts: InjectDaemonApiOptions) -> Rc<Self> {
        Rc::new(Self { opts: Rc::new(opts) })
    }

    /// `FsTools::list_files` under the live `fs_root`.
    pub async fn list_directory(&self, path: &str) -> Result<ListFilesResult> {
        todo!()
    }

    /// `FsTools::read_file_window` under the live `fs_root`.
    pub async fn read_file_range(&self, path: &str, opts: ReadFileWindowOptions) -> Result<ReadFileWindowResult> {
        todo!()
    }

    /// The thread's attachments directory, the temp directories and the appdir; empty without a `base_dir` or for an odd thread id.
    pub fn chat_image_roots(&self, thread_id: &str) -> ChatImageRoots {
        todo!()
    }

    /// One stored attachment of the thread, as its host path. A failure is logged and answers `None`.
    pub async fn chat_attachment_path(&self, thread_id: &str, attachment_id: &str) -> Option<String> {
        todo!()
    }

    /// Until the box is ready, it fails, `timeout_ms` passes or the call aborts.
    pub async fn box_wait_ready(&self, box_id: &str, timeout_ms: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxSummary>> {
        todo!()
    }

    /// Run a command in the box: foreground (output tails) or a background job.
    pub async fn box_exec(&self, box_id: &str, request: BoxExecRequest, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxExecResult>> {
        todo!()
    }

    /// A background job's state and output tail; `wait_ms` > 0 waits for its exit (bounded).
    pub async fn box_job_output(&self, box_id: &str, job_id: &str, wait_ms: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxJobOutput>> {
        todo!()
    }

    /// A file or directory from the calling chat's project into the box, streamed.
    pub async fn box_upload(&self, box_id: &str, request: BoxTransferRequest, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxTransferResult>> {
        todo!()
    }

    /// A file or directory from the box into the calling chat's project, streamed.
    pub async fn box_download(&self, box_id: &str, request: BoxTransferRequest, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxTransferResult>> {
        todo!()
    }

    /// One regular file of the calling box chat's OWN project box, read whole up to `max_bytes`.
    pub async fn box_read_chat_file(&self, remote_path: &str, max_bytes: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxChatFile>> {
        todo!()
    }

    /// A box port on a host loopback port, until the box is destroyed.
    pub async fn box_forward_port(&self, box_id: &str, port: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxForwardResult>> {
        todo!()
    }

    /// The boxes a chat's account reaches: its project's box, and any temporary box that chat owns; gone ones left out.
    pub fn boxes_of_chat(&self, target: &DaemonChatBoxTarget) -> Vec<DaemonChatBox> {
        todo!()
    }

    /// `list_devices` for the principal's chat (`run_device_tool`, as every device operation).
    pub async fn devices_list(&self, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolList>> {
        todo!()
    }

    /// What `open_device` would rent first (its spend card), or nothing.
    pub async fn devices_plan_open(&self, platform: DevicePlatform, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceOpenPlan>> {
        todo!()
    }

    /// Lease and boot a device.
    pub async fn device_open(&self, input: DeviceToolOpenInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolOpenResult>> {
        todo!()
    }

    /// One `device_action` on one of the chat's devices (key or lease id; `None`: its only one).
    pub async fn device_action(
        &self,
        device: Option<&str>,
        input: DeviceActionInput,
        opts: DeviceCallOptions,
    ) -> Result<DaemonOutcome<DeviceToolActionResult>> {
        todo!()
    }

    /// Stream a build from the chat's project to the device's host and install it.
    pub async fn device_install(&self, input: DeviceToolInstallInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolInstallResult>> {
        todo!()
    }

    /// Release one of the chat's devices.
    pub async fn device_close(&self, input: DeviceToolCloseInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolCloseResult>> {
        todo!()
    }

    /// List, add or remove a port forward from one of the chat's devices to its project.
    pub async fn device_forward(&self, input: DeviceToolForwardInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolForwardResult>> {
        todo!()
    }

    /// The action route's own handler with the call's signal, its refusals as that route sends them. Through the route when no manager is
    /// wired here.
    pub async fn desktop_action(&self, desktop_id: &str, request: DesktopActionRequest, opts: DaemonDesktopCallOptions) -> Result<DaemonResponse> {
        todo!()
    }

    /// Generate or edit one image for the principal's chat (`run_gpt_image_tool`).
    pub async fn generate_image(&self, input: GptImageToolInput, opts: GptImageCallOptions) -> Result<DaemonOutcome<GptImageToolResult>> {
        todo!()
    }

    /// Start a run of a command with secrets, for an agent principal's own chat.
    pub async fn secret_run_start(&self, request: SecretRunStartRequest, opts: DaemonSecretRunOptions) -> Result<DaemonOutcome<SecretRunSummary>> {
        todo!()
    }

    /// One of the chat's secret runs, waiting up to `wait_ms` for its end.
    pub async fn secret_run_read(&self, run_id: &str, wait_ms: i64, opts: DaemonSecretRunOptions) -> Result<DaemonOutcome<SecretRunSummary>> {
        todo!()
    }

    /// Cancel one of the chat's secret runs.
    pub async fn secret_run_cancel(&self, run_id: &str, opts: DaemonSecretRunOptions) -> Result<DaemonOutcome<SecretRunSummary>> {
        todo!()
    }

    /// Wake an Ask-first machine after the owner approved its card, for an agent principal's own chat. A failure is logged and answers
    /// `INTERNAL`.
    pub async fn machine_wake_approved(&self, machine_id: &str, opts: DaemonMachineCallOptions) -> Result<DaemonOutcome<WakeMachineResponse>> {
        todo!()
    }
}

#[async_trait(?Send)]
impl DaemonApi for InjectDaemonApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        todo!()
    }

    /// A failed upload answers as the daemon's own upload route's catch does: 413 `UPLOAD_TOO_LARGE` past the cap (the refusal bare or a
    /// wrapper's `cause`), else 503 `HOST_UNAVAILABLE`, its cause logged here and never returned (it can name a host path). A stream left
    /// unread is destroyed.
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        todo!()
    }

    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        todo!()
    }

    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        todo!()
    }

    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        todo!()
    }

    /// Every operation, each calling the method of its name.
    fn optional(&self) -> DaemonApiOptional {
        todo!()
    }

    fn fs_root(&self) -> String {
        self.opts.fs_root.get()
    }

    fn workspaces_dir(&self) -> String {
        self.opts.workspaces_dir.get()
    }
}

/// `api` with every request acting for `principal` (the catalog executor's per-call binding): each `request` mints its own nonce. The
/// binding is FORCED: a `principal` a tool passes is replaced, so only the executor ever decides who a tool's request acts for. It has the
/// optional operations `api` has.
pub fn with_principal(api: Rc<dyn DaemonApi>, principal: CallerPrincipal) -> Rc<dyn DaemonApi> {
    todo!()
}
