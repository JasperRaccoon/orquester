//! Port of apps/daemon/src/mcp/daemon-api.ts
//!
//! The one seam between the MCP tools and the daemon: its production implementation [`InjectDaemonApi`] and the per-call binding
//! [`with_principal`]. The `DaemonApi` trait and the types its signatures name live in the contracts crate.
use super::principal::mint_principal_token;
use async_trait::async_trait;
use fastify::{Fastify, Inject};
use orq_agent_chat_1::agent_chat::html_render_publish::{HtmlRenderPublishError, HtmlRenderPublishErrorCode, PublishHtmlRenderInput};
use orq_agent_chat_5::agent_chat::service::{AgentChatService, UploadAttachmentQuery};
use orq_api_5::api_pkg::{
    BoxSummary, DesktopActionRequest, DeviceActionInput, DevicePlatform, EventMessage, SecretRunSummary, WakeMachineResponse, desktop_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, HtmlRenderReference, PRINCIPAL_TOKEN_HEADER};
use orq_boxes_1::boxes::contracts::{BoxRegistry, ProjectLocation};
use orq_boxes_github_1::boxes::broker::broker::{GONE_STATES, TokenBrokerSession, box_uses_account};
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxTools;
use orq_config_3::config_pkg::{StoredBox, agent_chat_thread_attachments_dir, app_tmp_dir};
use orq_contracts_1::mcp::daemon_api_contract::{
    BoxExecRequest, BoxExecResult, BoxForwardResult, BoxJobOutput, BoxTransferResult, DeviceOpenPlan, DeviceToolActionResult, DeviceToolCloseInput,
    DeviceToolCloseResult, DeviceToolForwardInput, DeviceToolForwardResult, DeviceToolInstallInput, DeviceToolInstallResult, DeviceToolList,
    DeviceToolOpenInput, DeviceToolOpenResult, GptImageToolInput, GptImageToolResult, ListFilesResult, ReadFileWindowOptions, ReadFileWindowResult,
};
use orq_desktops_automation_1::desktops::errors::DesktopError;
use orq_devices_1::devices::tools_port::{DeviceToolsPort, run_device_tool};
use orq_html_preview_1::gpt_image::tool_port::{GptImageToolPort, run_gpt_image_tool};
use orq_html_preview_1::html_preview::HtmlPreviewError;
use orq_html_preview_1::html_preview::browser::HtmlPreviewErrorCode;
use orq_mcp_3::mcp::fs_tools::{FsTools, FsToolsOptions};
use orq_root_3::broadcaster::{Broadcaster, sink};
use orq_root_5::upload_stream::{UploadTooLargeError, is_upload_too_large};
use rt::events::Subscription;
use rt::stream::Readable;
use rt::url::UrlSearchParams;
use rt::{ErrorClass, Result, console};
use serde_json::{Value, json};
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

fn host_restarting() -> DaemonRefusal {
    DaemonRefusal::new("HOST_UNAVAILABLE", "The agent host is restarting.")
}

/// A visual page's refusal, as the agent reads it. The publisher's and the preview's own messages are written for the agent and pass
/// through; a failed store's cause (the host's own text) is logged, never echoed.
fn visual_refusal(error: &rt::Error) -> DaemonRefusal {
    if let Some(refused) = error.downcast_ref::<HtmlRenderPublishError>() {
        return match refused.code {
            HtmlRenderPublishErrorCode::Cancelled => DaemonRefusal::new("CANCELLED", &refused.message),
            HtmlRenderPublishErrorCode::StoreFailed => {
                console::error(&format!("[session-tools] an html_render page could not be stored {error:?}"));
                DaemonRefusal::new("UNAVAILABLE", "The page could not be saved. Try again in a few seconds.")
            }
            _ => DaemonRefusal::new("INVALID_ARGUMENT", &refused.message),
        };
    }
    if let Some(refused) = error.downcast_ref::<HtmlPreviewError>() {
        let code = match refused.code {
            HtmlPreviewErrorCode::Timeout => "TIMEOUT",
            HtmlPreviewErrorCode::Cancelled => "CANCELLED",
            _ => "UNAVAILABLE",
        };
        return DaemonRefusal::new(code, &refused.message);
    }
    console::error(&format!("[session-tools] an html page failed {error:?}"));
    DaemonRefusal::new("INTERNAL", "The page could not be rendered.")
}

/// boxes: the answer while no box backend is wired (the external transport's clients, tests).
fn boxes_unwired() -> DaemonRefusal {
    DaemonRefusal::new("BOXES_DISABLED", "Temporary boxes are not available here.")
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

    /// Made at every call: `fs_root` follows `PUT /api/config/daemon`.
    fn fs_tools(&self) -> FsTools {
        FsTools::new(FsToolsOptions { fs_root: self.fs_root(), boxes: self.opts.box_registry.clone() })
    }

    /// Devices: each operation acts for the principal's chat ([`run_device_tool`]).
    fn devices(&self) -> Option<Rc<dyn DeviceToolsPort>> {
        self.opts.devices.as_ref().and_then(|read| read())
    }

    /// Secrets: only for an agent principal's own chat.
    fn secret_runs_for(&self, principal: Option<CallerPrincipal>) -> DaemonOutcome<(Rc<dyn SecretRunsToolPort>, AgentPrincipal)> {
        let Some(port) = self.opts.secret_runs.as_ref().and_then(|read| read()) else {
            return Err(DaemonRefusal::new(
                "SECRETS_UNAVAILABLE",
                "Secrets management is off or not available here. The owner turns it on in Settings → Plugins.",
            ));
        };
        let Some(CallerPrincipal::Agent(agent)) = principal else {
            return Err(DaemonRefusal::new("PERMISSION_DENIED", "Commands with secrets are run by agent chats only."));
        };
        Ok((port, agent))
    }

    /// `FsTools::list_files` under the live `fs_root`.
    pub async fn list_directory(&self, path: &str) -> Result<ListFilesResult> {
        self.fs_tools().list_files(path).await
    }

    /// `FsTools::read_file_window` under the live `fs_root`.
    pub async fn read_file_range(&self, path: &str, opts: ReadFileWindowOptions) -> Result<ReadFileWindowResult> {
        self.fs_tools().read_file_window(path, opts).await
    }

    /// The thread's attachments directory, the temp directories and the appdir; empty without a `base_dir` or for an odd thread id.
    pub fn chat_image_roots(&self, thread_id: &str) -> ChatImageRoots {
        // A caller's thread id is the daemon's own, but it becomes a path segment here: nothing that could climb out.
        let plain = !thread_id.is_empty() && thread_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        let Some(base_dir) = self.opts.base_dir.as_deref().filter(|_| plain) else { return ChatImageRoots::default() };
        // The daemon's TMPDIR, which its agent host and agents inherit, else `<appdir>/tmp`, which they get instead.
        let mut temp_dirs = vec![rt::os::tmpdir(), app_tmp_dir(base_dir)];
        temp_dirs.dedup();
        ChatImageRoots { attachments_dir: agent_chat_thread_attachments_dir(base_dir, thread_id), temp_dirs, app_dir: Some(base_dir.to_owned()) }
    }

    /// One stored attachment of the thread, as its host path. A failure is logged and answers `None`.
    pub async fn chat_attachment_path(&self, thread_id: &str, attachment_id: &str) -> Option<String> {
        let agent_chat = self.opts.agent_chat.clone()?;
        agent_chat.attachment_path(thread_id, attachment_id).await.unwrap_or_else(|error| {
            // The host's text can name a host path: logged, never returned.
            console::error(&format!("[mcp] attachment resolve failed {error:?}"));
            None
        })
    }

    /// Until the box is ready, it fails, `timeout_ms` passes or the call aborts.
    pub async fn box_wait_ready(&self, box_id: &str, timeout_ms: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxSummary>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.wait_ready(box_id, timeout_ms, opts).await.map_err(Into::into))
    }

    /// Run a command in the box: foreground (output tails) or a background job.
    pub async fn box_exec(&self, box_id: &str, request: BoxExecRequest, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxExecResult>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.exec(box_id, request, opts).await.map_err(Into::into))
    }

    /// A background job's state and output tail; `wait_ms` > 0 waits for its exit (bounded).
    pub async fn box_job_output(&self, box_id: &str, job_id: &str, wait_ms: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxJobOutput>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.job_output(box_id, job_id, wait_ms, opts).await.map_err(Into::into))
    }

    /// A file or directory from the calling chat's project into the box, streamed.
    pub async fn box_upload(&self, box_id: &str, request: BoxTransferRequest, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxTransferResult>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.upload(box_id, request, opts).await?.map_err(Into::into))
    }

    /// A file or directory from the box into the calling chat's project, streamed.
    pub async fn box_download(&self, box_id: &str, request: BoxTransferRequest, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxTransferResult>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.download(box_id, request, opts).await?.map_err(Into::into))
    }

    /// One regular file of the calling box chat's OWN project box, read whole up to `max_bytes`.
    pub async fn box_read_chat_file(&self, remote_path: &str, max_bytes: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxChatFile>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.read_chat_file(remote_path, max_bytes, opts).await?.map_err(Into::into))
    }

    /// A box port on a host loopback port, until the box is destroyed.
    pub async fn box_forward_port(&self, box_id: &str, port: i64, opts: DaemonBoxCallOptions) -> Result<DaemonOutcome<BoxForwardResult>> {
        let Some(boxes) = &self.opts.boxes else { return Ok(Err(boxes_unwired())) };
        Ok(boxes.forward_port(box_id, port, opts).await?.map_err(Into::into))
    }

    /// The boxes a chat's account reaches: its project's box, and any temporary box that chat owns; gone ones left out.
    pub fn boxes_of_chat(&self, target: &DaemonChatBoxTarget) -> Vec<DaemonChatBox> {
        let Some(registry) = self.opts.box_registry.as_ref().and_then(|read| read()) else { return Vec::new() };
        let gone = |state: &str| GONE_STATES.contains(&state);
        let mut records = Vec::new();
        if let ProjectLocation::Box { record, .. } = registry.locate(&target.project_path)
            && !gone(&record.state)
        {
            records.push(record);
        }
        if let Some(thread_id) = &target.thread_id {
            records.extend(registry.list().into_iter().filter(|stored| {
                stored.purpose == "temporary" && matches!(&stored.thread_id, Some(Some(owner)) if owner == thread_id) && !gone(&stored.state)
            }));
        }
        let chat_box = |record: Rc<StoredBox>| {
            let label = match registry.summary(&record.id) {
                Some(BoxSummary { project: Some(project), .. }) => project.name,
                Some(summary) => format!("{} · {}", summary.provider_label, summary.size_label),
                None => record.name.clone(),
            };
            let (box_id, sessions, registry) = (record.id.clone(), self.opts.box_sessions.clone(), registry.clone());
            // With no session source nothing counts as in use, so the card opens (fail closed).
            let uses_account = move |account_id: &str| {
                let sessions = sessions.as_ref().map(|read| read()).unwrap_or_default();
                box_uses_account(&record, account_id, &sessions, &*registry)
            };
            DaemonChatBox { box_id, label, uses_account: Rc::new(uses_account) }
        };
        records.into_iter().map(chat_box).collect()
    }

    /// `list_devices` for the principal's chat (`run_device_tool`, as every device operation).
    pub async fn devices_list(&self, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolList>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, _| async move { port.tool_list(&thread_id) }).await)
    }

    /// What `open_device` would rent first (its spend card), or nothing.
    pub async fn devices_plan_open(&self, platform: DevicePlatform, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceOpenPlan>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, _| async move { port.tool_plan_open(&thread_id, platform) }).await)
    }

    /// Lease and boot a device.
    pub async fn device_open(&self, input: DeviceToolOpenInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolOpenResult>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, signal| async move { port.tool_open(&thread_id, input, &signal).await }).await)
    }

    /// One `device_action` on one of the chat's devices (key or lease id; `None`: its only one).
    pub async fn device_action(
        &self,
        device: Option<&str>,
        input: DeviceActionInput,
        opts: DeviceCallOptions,
    ) -> Result<DaemonOutcome<DeviceToolActionResult>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, signal| async move { port.tool_action(&thread_id, device, input, &signal).await }).await)
    }

    /// Stream a build from the chat's project to the device's host and install it.
    pub async fn device_install(&self, input: DeviceToolInstallInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolInstallResult>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, signal| async move { port.tool_install(&thread_id, input, &signal).await }).await)
    }

    /// Release one of the chat's devices.
    pub async fn device_close(&self, input: DeviceToolCloseInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolCloseResult>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, _| async move { port.tool_close(&thread_id, input).await }).await)
    }

    /// List, add or remove a port forward from one of the chat's devices to its project.
    pub async fn device_forward(&self, input: DeviceToolForwardInput, opts: DeviceCallOptions) -> Result<DaemonOutcome<DeviceToolForwardResult>> {
        Ok(run_device_tool(self.devices(), Some(&opts), |port, thread_id, _| async move { port.tool_forward(&thread_id, input).await }).await)
    }

    /// The action route's own handler with the call's signal, its refusals as that route sends them. Through the route when no manager is
    /// wired here.
    pub async fn desktop_action(&self, desktop_id: &str, request: DesktopActionRequest, opts: DaemonDesktopCallOptions) -> Result<DaemonResponse> {
        let request = rt::json::to_value(&request);
        let Some(desktops) = self.opts.desktops.as_ref().map(|read| read()) else {
            let opts = DaemonRequestOptions { query: None, body: Some(request), principal: opts.principal };
            return self.request(DaemonMethod::Post, &desktop_routes::actions(desktop_id), opts).await;
        };
        Ok(match desktops.run_action(desktop_id, request, opts.signal).await {
            Ok(answer) => DaemonResponse { status: 200, body: rt::json::to_value(&answer) },
            Err(error) => match error.downcast_ref::<DesktopError>() {
                Some(refused) => DaemonResponse { status: refused.status.into(), body: json!({ "code": refused.code, "message": refused.message }) },
                None => DaemonResponse { status: 500, body: json!({ "code": "DESKTOP_ERROR", "message": error.message() }) },
            },
        })
    }

    /// Generate or edit one image for the principal's chat (`run_gpt_image_tool`).
    pub async fn generate_image(&self, input: GptImageToolInput, opts: GptImageCallOptions) -> Result<DaemonOutcome<GptImageToolResult>> {
        let port = self.opts.gpt_image.as_ref().and_then(|read| read());
        Ok(run_gpt_image_tool(port, input, opts).await)
    }

    /// Start a run of a command with secrets, for an agent principal's own chat.
    pub async fn secret_run_start(&self, request: SecretRunStartRequest, opts: DaemonSecretRunOptions) -> Result<DaemonOutcome<SecretRunSummary>> {
        let (port, agent) = match self.secret_runs_for(opts.principal) {
            Ok(bound) => bound,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let SecretRunStartRequest { body, approved } = request;
        port.start(SecretRunStartInput { thread_id: agent.thread_id, project_path: agent.project_path, body, approved }).await
    }

    /// One of the chat's secret runs, waiting up to `wait_ms` for its end.
    pub async fn secret_run_read(&self, run_id: &str, wait_ms: i64, opts: DaemonSecretRunOptions) -> Result<DaemonOutcome<SecretRunSummary>> {
        let (port, agent) = match self.secret_runs_for(opts.principal) {
            Ok(bound) => bound,
            Err(refusal) => return Ok(Err(refusal)),
        };
        port.read(run_id, &agent.thread_id, wait_ms, opts.signal).await
    }

    /// Cancel one of the chat's secret runs.
    pub async fn secret_run_cancel(&self, run_id: &str, opts: DaemonSecretRunOptions) -> Result<DaemonOutcome<SecretRunSummary>> {
        let (port, agent) = match self.secret_runs_for(opts.principal) {
            Ok(bound) => bound,
            Err(refusal) => return Ok(Err(refusal)),
        };
        port.cancel(run_id, &agent.thread_id).await
    }

    /// Wake an Ask-first machine after the owner approved its card, for an agent principal's own chat. A failure is logged and answers
    /// `INTERNAL`.
    pub async fn machine_wake_approved(&self, machine_id: &str, opts: DaemonMachineCallOptions) -> Result<DaemonOutcome<WakeMachineResponse>> {
        let Some(port) = self.opts.machines.as_ref().and_then(|read| read()) else {
            return Ok(Err(DaemonRefusal::new("MACHINES_UNAVAILABLE", "Waking machines is not available here.")));
        };
        let Some(CallerPrincipal::Agent(agent)) = opts.principal else {
            return Ok(Err(DaemonRefusal::new("PERMISSION_DENIED", "Waking a machine after its card is for agent chats only.")));
        };
        Ok(port.wake_approved(machine_id, &agent.thread_id).await.unwrap_or_else(|error| {
            console::error(&format!("[machines] an approved wake failed {}", error.message()));
            Err(DaemonRefusal::new("INTERNAL", "The wake failed."))
        }))
    }
}

#[async_trait(?Send)]
impl DaemonApi for InjectDaemonApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        let DaemonRequestOptions { query, body, principal } = opts;
        let query = query.map(|query| UrlSearchParams::from_pairs(query).to_string()).unwrap_or_default();
        let url = if query.is_empty() { path.to_owned() } else { format!("{path}{}{query}", if path.contains('?') { '&' } else { '?' }) };
        let mut inject = Inject::new(method.as_str(), url).header("accept", "application/json");
        if let Some(authorization) = rt::json::non_empty(self.opts.authorization.as_deref()) {
            inject = inject.header("authorization", authorization);
        }
        if let Some(body) = &body {
            inject = inject.header("content-type", "application/json").payload(rt::json::stringify(body));
        }
        // A fresh single-use nonce per request; an injected request never crosses the network, and the token is released below
        // whether or not the route resolved it.
        let minted = principal.as_ref().map(mint_principal_token);
        if let Some(minted) = &minted {
            inject = inject.header(PRINCIPAL_TOKEN_HEADER, minted.token.as_str());
        }
        let answer = self.opts.app.inject(inject).await;
        if let Some(minted) = minted {
            minted.release();
        }
        let answer = answer?;
        let body = match answer.body() {
            "" => Value::Null,
            text => rt::json::parse(text).unwrap_or_else(|_| text.into()),
        };
        Ok(DaemonResponse { status: answer.status_code, body })
    }

    /// A failed upload answers as the daemon's own upload route's catch does: 413 `UPLOAD_TOO_LARGE` past the cap (the refusal bare or a
    /// wrapper's `cause`), else 503 `HOST_UNAVAILABLE`, its cause logged here and never returned (it can name a host path). A stream left
    /// unread is destroyed.
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        let Some(agent_chat) = self.opts.agent_chat.clone() else {
            bytes.destroy();
            return Ok(UploadAttachmentResponse { status: 503, value: json!({ "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting." }) });
        };
        let query = UploadAttachmentQuery { name: Some(meta.name), r#type: meta.r#type };
        let error = match agent_chat.upload_attachment(session_id, query, bytes.clone()).await {
            Ok(answer) => return Ok(answer),
            Err(error) => error,
        };
        bytes.destroy();
        if is_upload_too_large(&error) {
            let message = UploadTooLargeError::new().message();
            return Ok(UploadAttachmentResponse { status: 413, value: json!({ "code": "UPLOAD_TOO_LARGE", "message": message }) });
        }
        console::error(&format!("[mcp] attachment upload failed {error:?}"));
        Ok(UploadAttachmentResponse { status: 503, value: json!({ "code": "HOST_UNAVAILABLE", "message": "The attachment upload failed." }) })
    }

    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        // `Broadcaster::publish` drops a sink whose `send` fails: never fail here.
        let sink = sink(move |data| {
            if let Ok(event) = rt::json::parse_as::<EventMessage>(data) {
                let _ = listener(&event);
            }
            Ok(())
        });
        let broadcaster = self.opts.broadcaster.clone();
        broadcaster.add(sink.clone());
        Subscription::new(move || broadcaster.remove(&sink))
    }

    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        let Some(agent_chat) = self.opts.agent_chat.clone() else { return Ok(Err(host_restarting())) };
        let HtmlRenderPublishRequest { thread_id, html, title, height, signal } = request;
        let input = PublishHtmlRenderInput { thread_id, html, title, height: height as f64, signal, ..Default::default() };
        Ok(agent_chat.publish_html_render(input).await.map_err(|error| visual_refusal(&error)))
    }

    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        let Some(agent_chat) = self.opts.agent_chat.clone() else { return Ok(Err(host_restarting())) };
        Ok(agent_chat.preview_html_render(request).await.map_err(|error| visual_refusal(&error)))
    }

    /// Every operation, each calling the method of its name.
    fn optional(&self) -> DaemonApiOptional {
        /// One operation: a call of the method of its name, on a handle of its own.
        macro_rules! operation {
            (|$api:ident $(, $arg:ident)*| $call:expr) => {{
                let api = self.clone();
                Some(Rc::new(move |$($arg),*| {
                    let $api = api.clone();
                    Box::pin(async move { $call })
                }))
            }};
        }
        let (images, boxes) = (self.clone(), self.clone());
        DaemonApiOptional {
            list_directory: operation!(|api, path| api.list_directory(&path).await),
            read_file_range: operation!(|api, path, window| api.read_file_range(&path, window).await),
            chat_image_roots: Some(Rc::new(move |thread_id| images.chat_image_roots(thread_id))),
            chat_attachment_path: operation!(|api, thread_id, attachment_id| Ok(api.chat_attachment_path(&thread_id, &attachment_id).await)),
            box_wait_ready: operation!(|api, box_id, timeout_ms, opts| api.box_wait_ready(&box_id, timeout_ms, opts).await),
            box_exec: operation!(|api, box_id, request, opts| api.box_exec(&box_id, request, opts).await),
            box_job_output: operation!(|api, box_id, job_id, wait_ms, opts| api.box_job_output(&box_id, &job_id, wait_ms, opts).await),
            box_upload: operation!(|api, box_id, request, opts| api.box_upload(&box_id, request, opts).await),
            box_download: operation!(|api, box_id, request, opts| api.box_download(&box_id, request, opts).await),
            box_read_chat_file: operation!(|api, remote_path, max_bytes, opts| api.box_read_chat_file(&remote_path, max_bytes, opts).await),
            box_forward_port: operation!(|api, box_id, port, opts| api.box_forward_port(&box_id, port, opts).await),
            boxes_of_chat: Some(Rc::new(move |target| boxes.boxes_of_chat(target))),
            devices_list: operation!(|api, opts| api.devices_list(opts).await),
            devices_plan_open: operation!(|api, platform, opts| api.devices_plan_open(platform, opts).await),
            device_open: operation!(|api, input, opts| api.device_open(input, opts).await),
            device_action: operation!(|api, device, input, opts| api.device_action(device.as_deref(), input, opts).await),
            device_install: operation!(|api, input, opts| api.device_install(input, opts).await),
            device_close: operation!(|api, input, opts| api.device_close(input, opts).await),
            device_forward: operation!(|api, input, opts| api.device_forward(input, opts).await),
            desktop_action: operation!(|api, desktop_id, request, opts| api.desktop_action(&desktop_id, request, opts).await),
            generate_image: operation!(|api, input, opts| api.generate_image(input, opts).await),
            machine_wake_approved: operation!(|api, machine_id, opts| api.machine_wake_approved(&machine_id, opts).await),
            secret_run_start: operation!(|api, request, opts| api.secret_run_start(request, opts).await),
            secret_run_read: operation!(|api, run_id, wait_ms, opts| api.secret_run_read(&run_id, wait_ms, opts).await),
            secret_run_cancel: operation!(|api, run_id, opts| api.secret_run_cancel(&run_id, opts).await),
        }
    }

    fn fs_root(&self) -> String {
        self.opts.fs_root.get()
    }

    fn workspaces_dir(&self) -> String {
        self.opts.workspaces_dir.get()
    }
}

/// [`with_principal`]'s binding.
struct Bound {
    api: Rc<dyn DaemonApi>,
    principal: CallerPrincipal,
}

#[async_trait(?Send)]
impl DaemonApi for Bound {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        self.api.request(method, path, DaemonRequestOptions { principal: Some(self.principal.clone()), ..opts }).await
    }
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        self.api.upload_attachment(session_id, meta, bytes).await
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        self.api.subscribe(listener)
    }
    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        self.api.publish_html_render(request).await
    }
    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        self.api.preview_html_render(request).await
    }

    fn optional(&self) -> DaemonApiOptional {
        let mut ops = self.api.optional();
        /// Each named operation, when there, acts for the bound principal: its last argument's `principal` is replaced.
        macro_rules! forced {
            ($($operation:ident($($arg:ident),*);)*) => {$(
                if let Some(run) = ops.$operation.take() {
                    let principal = self.principal.clone();
                    ops.$operation = Some(Rc::new(move |$($arg,)* mut opts| {
                        opts.principal = Some(principal.clone());
                        run($($arg,)* opts)
                    }));
                }
            )*};
        }
        forced! {
            box_wait_ready(box_id, timeout_ms);
            box_exec(box_id, request);
            box_job_output(box_id, job_id, wait_ms);
            box_upload(box_id, request);
            box_download(box_id, request);
            box_read_chat_file(remote_path, max_bytes);
            box_forward_port(box_id, port);
            devices_list();
            devices_plan_open(platform);
            device_open(input);
            device_action(device, input);
            device_install(input);
            device_close(input);
            device_forward(input);
            desktop_action(desktop_id, request);
            generate_image(input);
            machine_wake_approved(machine_id);
            secret_run_start(request);
            secret_run_read(run_id, wait_ms);
            secret_run_cancel(run_id);
        }
        ops
    }

    fn fs_root(&self) -> String {
        self.api.fs_root()
    }
    fn workspaces_dir(&self) -> String {
        self.api.workspaces_dir()
    }
}

/// `api` with every request acting for `principal` (the catalog executor's per-call binding): each `request` mints its own nonce. The
/// binding is FORCED: a `principal` a tool passes is replaced, so only the executor ever decides who a tool's request acts for. It has the
/// optional operations `api` has.
pub fn with_principal(api: Rc<dyn DaemonApi>, principal: CallerPrincipal) -> Rc<dyn DaemonApi> {
    Rc::new(Bound { api, principal })
}

#[cfg(test)]
#[path = "daemon_api_test.rs"]
mod daemon_api_test;
