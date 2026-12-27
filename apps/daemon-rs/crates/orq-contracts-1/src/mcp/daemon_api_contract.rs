//! Port of the types of apps/daemon/src/mcp/daemon-api.ts
//!
//! `DaemonApi` and every type its signatures name, below all the crates that use the seam. In TS these are `import type`s that
//! point upstream; here the module that owns a type in TS re-exports it from this one and must not declare it again:
//!
//! | TS module | re-exports |
//! |---|---|
//! | `mcp/daemon-api.ts` | everything of this module that names it below, `DaemonApi` first; it keeps `InjectDaemonApi`, `LivePath`, `withPrincipal` |
//! | `mcp/fs-tools.ts` | [`ListFilesEntryKind`], [`ListFilesEntry`], [`ListFilesResult`], [`ReadFileWindowResult`], [`ReadFileWindowOptions`] |
//! | `html-preview/browser.ts`, `index.ts` | [`HtmlConsoleMessage`], [`HtmlScreenshot`] (and their enums); [`HtmlPreview`] |
//! | `boxes/temporary/contract.ts` | [`BoxShell`], [`BoxExecRequest`], [`BoxOutputTail`], [`BoxExecResult`], [`BoxJobOutput`], [`BoxTransferResult`], [`BoxForwardResult`] |
//! | `devices/host.ts` | [`DeviceRentalQuote`], [`DeviceRentalCaps`], [`DeviceImageMimeType`] |
//! | `devices/tools-port.ts` | [`DeviceCallOptions`], [`DeviceOpenPlan`] and every `DeviceTool*` here; it keeps the `DeviceToolsPort` trait and `runDeviceTool` |
//! | `gpt-image/tool-port.ts` | [`GptImageCallOptions`] and every `GptImageTool*` here; it keeps the `GptImageToolPort` trait and `runGptImageTool` |
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxSummary, CallerPrincipal, ChatImageMimeType, DesktopActionRequest, DesktopActionResponse, DeviceActionEntry, DeviceActionInput, DeviceHostSummary,
    DeviceLeaseSummary, DevicePlatform, DevicePortForward, DeviceProfile, EventMessage, HtmlRenderAppearance, HtmlRenderReference, SecretRunSummary,
    WakeMachineResponse,
};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::stream::{Bytes, Readable};
use rt::{LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::rc::Rc;

// Requests and outcomes

rt::string_enum! {
    pub enum DaemonMethod { Get = "GET", Post = "POST", Put = "PUT", Patch = "PATCH", Delete = "DELETE" }
}

/// A route's answer. `body` is the parsed JSON, the text when it is not JSON, null when empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub status: i64,
    pub body: Value,
}

/// One request's options.
#[derive(Clone, Debug, Default)]
pub struct DaemonRequestOptions {
    /// Appended to the path's own query.
    pub query: Option<IndexMap<String, String>>,
    /// `None` sends no body; `Some(Value::Null)` sends `null`.
    pub body: Option<Value>,
    /// Who the request acts for: the in-process client mints a single-use nonce for it, sends it in the principal header, and
    /// releases it once the request settled; the route reads the request's principal. Absent: the request is the user's.
    pub principal: Option<CallerPrincipal>,
}

/// The `{ok: false}` case of a [`DaemonOutcome`]: its message is written for the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonRefusal {
    pub code: String,
    pub message: String,
}

impl DaemonRefusal {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

/// An answer (`{ok: true, value}`) or a refusal whose message is written for the agent; never a throw. Around it, the
/// [`rt::Result`] of a call is what TS's promise may still reject with: an unexpected failure, never written for the agent.
pub type DaemonOutcome<T> = std::result::Result<T, DaemonRefusal>;

/// What a call through an optional operation returns. Lazy, unlike a JS promise: await it, or give it to `rt::spawn`.
pub type DaemonCall<T> = LocalBoxFuture<'static, Result<DaemonOutcome<T>>>;

/// What `uploadAttachment` is told about the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadAttachmentMeta {
    pub name: String,
    pub r#type: Option<String>,
}

/// `uploadAttachment`'s answer: the status and body the upload route would send.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UploadAttachmentResponse {
    pub status: i64,
    pub value: Value,
}

/// A bus listener. The seam swallows what it returns as an error (or TS throws), and it stays subscribed.
pub type DaemonEventListener = Rc<dyn Fn(&EventMessage) -> Result<()>>;

// Visual pages

/// `html_render` (design 2026-10-14 §2.1): a page for the calling thread.
#[derive(Clone, Debug, Default)]
pub struct HtmlRenderPublishRequest {
    pub thread_id: String,
    pub html: String,
    pub title: String,
    pub height: i64,
    pub signal: Option<AbortSignal>,
}

/// `html_preview` (design 2026-10-14 §2.1).
#[derive(Clone, Debug, Default)]
pub struct HtmlPreviewRequest {
    pub thread_id: String,
    pub html: String,
    pub width: Option<i64>,
    pub appearance: Option<HtmlRenderAppearance>,
    pub signal: Option<AbortSignal>,
}

rt::string_enum! {
    pub enum HtmlConsoleLevel { Log = "log", Info = "info", Warning = "warning", Error = "error" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlConsoleMessage {
    pub level: HtmlConsoleLevel,
    pub text: String,
}

rt::string_enum! {
    pub enum HtmlScreenshotMimeType { Png = "image/png", Jpeg = "image/jpeg" }
}

/// The screenshot: base64, at most `MAX_SCREENSHOT_BASE64_CHARS`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlScreenshot {
    pub data: String,
    pub mime_type: HtmlScreenshotMimeType,
    /// Its pixel size: the captured area, or less when it had to be scaled down to fit.
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlPreview {
    /// The top `captured_height` pixels: PNG, or JPEG (possibly scaled down) when a PNG would be too large.
    pub screenshot: HtmlScreenshot,
    pub width: i64,
    pub content_height: i64,
    pub captured_height: i64,
    pub console_messages: Vec<HtmlConsoleMessage>,
    /// Local image paths that could not be read; they show as broken images.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_images: Option<Vec<String>>,
    /// Local image paths outside the thread's project; never read, they show as broken images.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images_outside_project: Option<Vec<String>>,
}

// Files

rt::string_enum! {
    /// TS `FsEntryKind`, private there; the API barrel exports another type by that name.
    pub enum ListFilesEntryKind { Dir = "dir", File = "file", Symlink = "symlink", Other = "other" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesEntry {
    pub name: String,
    pub kind: ListFilesEntryKind,
    pub size: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesResult {
    pub path: String,
    pub entries: Vec<ListFilesEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFileWindowResult {
    pub path: String,
    pub text: String,
    pub size: i64,
    pub offset: i64,
    pub truncated: bool,
    /// The bytes `text` covers, from `offset`: the next window starts at `offset + consumed`.
    pub consumed: i64,
}

/// The window of a file to read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadFileWindowOptions {
    pub offset: Option<i64>,
    pub max_bytes: Option<i64>,
}

/// Where `show_image` / `generate_image` may read a host image from besides the sandbox ([`DaemonApiOptional::chat_image_roots`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatImageRoots {
    pub attachments_dir: String,
    pub temp_dirs: Vec<String>,
    /// The appdir: every chat's attachments and the pending uploads under it are another chat's, wherever a root reaches.
    pub app_dir: Option<String>,
}

// Temporary boxes (Ephemeral AI VMs spec §13)

/// One temporary-box operation's options: who acts (`with_principal` forces the caller's, as for `request`) and the call's
/// abort. The daemon enforces ownership with that principal: an agent reaches only its own chat's boxes.
#[derive(Clone, Debug, Default)]
pub struct DaemonBoxCallOptions {
    pub principal: Option<CallerPrincipal>,
    pub signal: Option<AbortSignal>,
}

rt::string_enum! {
    pub enum BoxShell { Bash = "bash", Sh = "sh", Powershell = "powershell", Cmd = "cmd" }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxExecRequest {
    pub command: String,
    /// Default: `bash` on Linux and macOS, `powershell` on Windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<BoxShell>,
    /// A path in the box; absolute, or relative to the box user's home. Default: that home.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Foreground only: the command is stopped after this long.
    pub timeout_seconds: i64,
    /// Start it detached and return a job id at once.
    pub background: bool,
}

/// The end of one output stream, as returned to the agent: its last bytes and how many there were in all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxOutputTail {
    pub text: String,
    /// Every byte the stream produced.
    pub bytes: i64,
    /// `text` holds only the last part.
    pub truncated: bool,
}

/// TS's union on `background`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoxExecResult {
    /// `background: false`: it ran to its end.
    Foreground(BoxForegroundResult),
    /// `background: true`: it was started detached.
    Background(BoxBackgroundResult),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxForegroundResult {
    pub shell: BoxShell,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    /// Stopped by the timeout.
    pub timed_out: bool,
    /// The link to the box dropped while it ran, which stopped it.
    pub connection_lost: bool,
    pub duration_ms: i64,
    pub stdout: BoxOutputTail,
    pub stderr: BoxOutputTail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxBackgroundResult {
    pub shell: BoxShell,
    pub job_id: String,
    pub started_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxJobOutput {
    pub job_id: String,
    pub running: bool,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    /// stdout and stderr together, in arrival order.
    pub output: BoxOutputTail,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// Why the job can no longer be followed (the box dropped and the process is gone), when it cannot.
    pub lost: Option<String>,
}

/// The two ends of a copy into or out of a box: `{localPath, remotePath}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTransferRequest {
    pub local_path: String,
    pub remote_path: String,
}

rt::string_enum! {
    pub enum BoxTransferKind { File = "file", Directory = "directory" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTransferResult {
    pub kind: BoxTransferKind,
    /// Bytes moved (file bytes, or the tar stream's size for a directory).
    pub bytes: i64,
    /// The host path (canonical).
    pub local_path: String,
    /// The box path.
    pub remote_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxForwardResult {
    /// The URL that works where the calling chat runs (its shell, curl, and its Browser tab unless `browser_url` is set):
    /// `http://127.0.0.1:<hostPort>/` on the host for a host project, `http://127.0.0.1:<projectBoxPort>/` inside the
    /// project's own box for a box project.
    pub url: String,
    /// Only when the Browser tab needs another URL than `url`: a box project whose Browser tab runs on the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_url: Option<String>,
    /// The host loopback port piping to `box_port`, when one listens (host projects; box projects whose Browser tab runs on
    /// the host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_port: Option<i64>,
    /// The temporary box's port.
    pub box_port: i64,
    /// Box projects: the port on the project box's 127.0.0.1 piping to `box_port`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_box_port: Option<i64>,
}

/// [`DaemonApiOptional::box_read_chat_file`]'s `{bytes}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxChatFile {
    pub bytes: Bytes,
}

/// Which chat's boxes: `{projectPath, threadId?}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonChatBoxTarget {
    pub project_path: String,
    pub thread_id: Option<String>,
}

/// A box a chat's account reaches, and whether it has an account already (`boxUsesAccount`, what `token.get` answers by).
#[derive(Clone)]
pub struct DaemonChatBox {
    pub box_id: String,
    /// What a card calls it: the project's name, or provider and size.
    pub label: String,
    /// `usesAccount(accountId)`: `(chat_box.uses_account)(id)`.
    pub uses_account: Rc<dyn Fn(&str) -> bool>,
}

// Devices (devices spec §9)

/// One device operation's options: who acts (`with_principal` forces the caller's) and its abort.
#[derive(Clone, Debug, Default)]
pub struct DeviceCallOptions {
    pub principal: Option<CallerPrincipal>,
    pub signal: Option<AbortSignal>,
}

/// `list_devices`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceToolList {
    pub hosts: Vec<DeviceHostSummary>,
    /// The profiles of the enabled platforms.
    pub profiles: Vec<DeviceProfile>,
    pub platforms: Vec<DeviceToolPlatform>,
    /// This chat's leases (lost ones included until they expire).
    pub mine: Vec<DeviceLeaseSummary>,
    /// Other chats' devices: busy.
    pub busy: Vec<DeviceToolBusy>,
}

/// One of [`DeviceToolList::platforms`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceToolPlatform {
    pub platform: DevicePlatform,
    pub enabled: bool,
    pub ready: bool,
    pub detail: Option<String>,
}

/// One of [`DeviceToolList::busy`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceToolBusy {
    pub key: Option<String>,
    pub platform: DevicePlatform,
    pub name: String,
    pub chat: Option<String>,
}

/// What renting one more host would cost, for the spend card and Settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRentalQuote {
    pub platform: DevicePlatform,
    /// Box provider id and its label.
    pub provider: String,
    pub provider_label: String,
    /// Provider size id and its label.
    pub size: String,
    pub size_label: String,
    /// Estimated $/h; null when the provider reports none.
    pub hourly_usd: Option<f64>,
    /// Its time limit.
    pub lifetime_minutes: i64,
    /// No standing approval covers it ("Rent … without asking" off, or over its cap): a `spend` card is needed.
    pub needs_approval: bool,
    /// Phase 2: the pool's caps and spend when quoted (the device service fills it; the spend card shows it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caps: Option<DeviceRentalCaps>,
}

/// The pool's hard caps and this month's spend, next to a rental quote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRentalCaps {
    /// Rented pool hosts now, and `pool.maxHosts`.
    pub hosts: i64,
    pub max_hosts: i64,
    /// The pool's summed $/h now, and `pool.maxHourlyUsd`.
    pub hourly_usd: f64,
    pub max_hourly_usd: f64,
    /// Spend on device hosts this month (UTC) plus what running ones are committed to until their deadline, and
    /// `pool.monthlyCapUsd`.
    pub month_spent_usd: f64,
    pub monthly_cap_usd: f64,
}

/// What `open_device` would need before it runs (its spend card): a rental, or nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceOpenPlan {
    pub rental: Option<DeviceRentalQuote>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolOpenInput {
    pub platform: DevicePlatform,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// A research host, by id: they open only when named.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fresh: Option<bool>,
    /// The owner approved the rental this open may need (its spend card).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rental_approved: Option<bool>,
}
impl DeviceToolOpenInput {
    /// `{ platform }`.
    pub fn new(platform: DevicePlatform) -> Self {
        Self { platform, profile: None, host_id: None, app: None, fresh: None, rental_approved: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceToolOpenResult {
    pub lease: DeviceLeaseSummary,
    /// False when the wait ran out while the device was still starting (`lease.state === "starting"`).
    pub ready: bool,
    /// What it is doing now, when not ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    /// A note (the `app` could not be launched, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What the owner must know about the research host it runs on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

rt::string_enum! {
    pub enum DeviceImageMimeType { Png = "image/png", Jpeg = "image/jpeg" }
}

/// A screenshot, base64, already capped for an MCP image block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolImage {
    pub mime_type: DeviceImageMimeType,
    pub base64: String,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolActionResult {
    pub lease: DeviceLeaseSummary,
    pub entry: DeviceActionEntry,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<DeviceToolImage>,
    /// The kept screenshot's id (`deviceRef.screenshotId`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceToolInstallInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// An absolute host path (the tool resolved a relative one against the chat's cwd).
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolInstallResult {
    pub lease: DeviceLeaseSummary,
    pub app_id: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceToolCloseInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown: Option<bool>,
}

/// `toolClose`'s `{lease}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceToolCloseResult {
    pub lease: DeviceLeaseSummary,
}

rt::string_enum! {
    pub enum DeviceToolForwardAction { List = "list", Add = "add", Remove = "remove" }
}

/// `device_forward_port`: one of this chat's device's port forwards to its project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolForwardInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub action: DeviceToolForwardAction,
    /// The port on the device's `localhost` (add, remove).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_port: Option<i64>,
    /// The project's port (add; default: `device_port`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_port: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceToolForwardResult {
    pub lease: DeviceLeaseSummary,
    pub forwards: Vec<DevicePortForward>,
}

// Desktops (desktop agents spec 2026-11-10 §2.5)

/// `desktop_action`'s options: who acts (forced by `with_principal`, as for `request`) and the call's abort.
#[derive(Clone, Debug, Default)]
pub struct DaemonDesktopCallOptions {
    pub principal: Option<CallerPrincipal>,
    pub signal: Option<AbortSignal>,
}

/// What [`DaemonApiOptional::desktop_action`] runs an action on (the desktop manager).
#[async_trait(?Send)]
pub trait DesktopActionPort {
    /// Validates `request` and runs it; refuses with a `DesktopError`.
    async fn run_action(&self, desktop_id: &str, request: Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse>;
}

// GPT Image (GPT Image design 2026-11-10 §6)

/// One call's options: who acts (`with_principal` forces the caller's) and its abort.
#[derive(Clone, Debug, Default)]
pub struct GptImageCallOptions {
    pub principal: Option<CallerPrincipal>,
    pub signal: Option<AbortSignal>,
}

/// A resolved reference image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GptImageToolImage {
    pub bytes: Bytes,
    pub mime_type: ChatImageMimeType,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GptImageToolInput {
    pub prompt: String,
    /// 0–5 resolved reference images (already checked by the shared chat-images module).
    pub images: Vec<GptImageToolImage>,
    pub transparent: bool,
    /// A project-relative file, or a folder ending in `/`.
    pub save_as: Option<String>,
    /// The caller's project root ("" with none), from the daemon-derived caller, never an argument.
    pub project_path: String,
    /// The caller's CLI runs in a box: no project file.
    pub in_box: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GptImageToolResult {
    pub bytes: Bytes,
    pub mime_type: ChatImageMimeType,
    /// A file name for the attachment: the prompt slug and the image's extension (`dog-in-snow.png`).
    pub name: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// The image has a transparent background.
    pub transparent: bool,
    pub revised_prompt: Option<String>,
    /// The label of the account that made it (never its id).
    pub account: String,
    /// The project file it was written to (as the project spells it), and the project-relative path.
    pub path: Option<String>,
    pub relative_path: Option<String>,
    /// Why it was not written into the project although asked (no project, a box chat, a refused path).
    pub note: Option<String>,
}

// Machines (tailnet machines spec §4.8)

/// `machine_wake_approved`'s options: who acts (forced by `with_principal`, as for `request`).
#[derive(Clone, Debug, Default)]
pub struct DaemonMachineCallOptions {
    pub principal: Option<CallerPrincipal>,
}

/// What `machine_wake_approved` runs on (the machines registry, `machines/routes.ts` `wakeApprovedForAgent`).
#[async_trait(?Send)]
pub trait MachineWakeToolPort {
    async fn wake_approved(&self, machine_id: &str, thread_id: &str) -> Result<DaemonOutcome<WakeMachineResponse>>;
}

// Secrets (the Secrets management plugin)

/// The owner approved exactly this run on its card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecretRunApproval {
    pub remember: bool,
}

/// What [`SecretRunsToolPort::start`] is asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SecretRunStartInput {
    pub thread_id: String,
    pub project_path: String,
    pub body: Value,
    pub approved: Option<SecretRunApproval>,
}

/// What [`DaemonApiOptional::secret_run_start`] is asked; the chat and its project come from the principal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SecretRunStartRequest {
    pub body: Value,
    pub approved: Option<SecretRunApproval>,
}

/// The secret-run operations' options: who acts (forced by `with_principal`) and the call's signal.
#[derive(Clone, Debug, Default)]
pub struct DaemonSecretRunOptions {
    pub principal: Option<CallerPrincipal>,
    pub signal: Option<AbortSignal>,
}

/// What `run_with_secrets` and `get_secret_run` run on (`secrets/wiring.ts`). Every call is for one agent chat: `thread_id` and
/// its canonical `project_path` come from the bound principal, never from arguments.
#[async_trait(?Send)]
pub trait SecretRunsToolPort {
    async fn start(&self, input: SecretRunStartInput) -> Result<DaemonOutcome<SecretRunSummary>>;
    async fn read(&self, run_id: &str, thread_id: &str, wait_ms: i64, signal: Option<AbortSignal>) -> Result<DaemonOutcome<SecretRunSummary>>;
    async fn cancel(&self, run_id: &str, thread_id: &str) -> Result<DaemonOutcome<SecretRunSummary>>;
}

// The seam

/// The one seam between the MCP tools and the daemon (spec §4.2), used as `Rc<dyn DaemonApi>`. Production runs the daemon's own
/// routes in-process with the caller's bearer, so every gate, validation and error code is the GUI's by construction.
///
/// TS's optional methods are [`DaemonApi::optional`]'s fields: `if (!api.boxExec) …; await api.boxExec(..)` is
/// `let Some(box_exec) = api.optional().box_exec else { … }; box_exec(..).await?`.
#[async_trait(?Send)]
pub trait DaemonApi {
    /// Fails only when the request cannot be made at all; every status is an answer.
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse>;
    /// Owns `bytes`: reads it or destroys it. `InjectDaemonApi` never fails here: a failed upload is an answer (§4.5 codes), as
    /// over HTTP.
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse>;
    /// Every bus event from now on; `off()` ends it (dropping the subscription does not).
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription;
    /// Publish a visual page into `thread_id` (its project's images inlined, heights measured).
    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>>;
    /// Screenshot a page in headless Chromium, as `thread_id`'s reader would see it.
    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>>;
    /// The operations TS declares optional, as they are wired now. Default: none, as in most test doubles.
    fn optional(&self) -> DaemonApiOptional {
        DaemonApiOptional::default()
    }
    /// The sandbox root; read it at every use (it follows `PUT /api/config/daemon`).
    fn fs_root(&self) -> String;
    /// The workspaces root; read it at every use.
    fn workspaces_dir(&self) -> String;
}

/// The operations of [`DaemonApi`] a seam may lack: streamed or abortable, so not routes, or host paths no route tells. A tool
/// answers its own "not available" code (named per field) without one. A test double that TS patches with `Object.assign(api,
/// {…})` keeps one of these in a `RefCell` and returns a clone.
#[derive(Clone, Default)]
pub struct DaemonApiOptional {
    /// `(path)`: a directory listing inside the sandbox (`FsTools::list_files`, D-19); a relative path is taken from `fs_root`.
    /// Fails with `ToolError`s written for the agent. Without it: UNAVAILABLE.
    pub list_directory: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<ListFilesResult>>>>,
    /// `(path, window)`: a text file's byte window inside the sandbox (`FsTools::read_file_window`); a directory fails with
    /// `FsDirectoryError`. Without it: UNAVAILABLE.
    pub read_file_range: Option<Rc<dyn Fn(String, ReadFileWindowOptions) -> LocalBoxFuture<'static, Result<ReadFileWindowResult>>>>,

    // Images in chats (design 2026-11-10 §9.3): what `show_image` may read besides the sandbox. The thread is always the
    // CALLER's, never an argument. Without them only sandbox paths resolve.
    /// `(thread_id)`: its own attachments directory, the host's temp directories (the daemon's, and the one its agents get) and
    /// the appdir, whose agent threads' and pending uploads' directories are refused unless inside the thread's own.
    pub chat_image_roots: Option<Rc<dyn Fn(&str) -> ChatImageRoots>>,
    /// `(thread_id, attachment_id)`: one stored attachment's host path; `None` when that thread has none by that id.
    pub chat_attachment_path: Option<Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<Option<String>>>>>,

    // The temporary-box operations (the box records are routes: `temporaryBoxRoutes`). Without them: BOXES_DISABLED.
    /// `(box_id, timeout_ms, opts)`: until the box is ready (event-driven), it fails, the timeout passes or the call aborts.
    pub box_wait_ready: Option<Rc<dyn Fn(String, i64, DaemonBoxCallOptions) -> DaemonCall<BoxSummary>>>,
    /// `(box_id, request, opts)`: run a command in the box, foreground (output tails) or a background job.
    pub box_exec: Option<Rc<dyn Fn(String, BoxExecRequest, DaemonBoxCallOptions) -> DaemonCall<BoxExecResult>>>,
    /// `(box_id, job_id, wait_ms, opts)`: a job's state and output tail; `wait_ms` > 0 waits for its exit (bounded).
    pub box_job_output: Option<Rc<dyn Fn(String, String, i64, DaemonBoxCallOptions) -> DaemonCall<BoxJobOutput>>>,
    /// `(box_id, request, opts)`: a file or directory from the calling chat's project into the box, streamed.
    pub box_upload: Option<Rc<dyn Fn(String, BoxTransferRequest, DaemonBoxCallOptions) -> DaemonCall<BoxTransferResult>>>,
    /// `(box_id, request, opts)`: a file or directory from the box into the calling chat's project, streamed.
    pub box_download: Option<Rc<dyn Fn(String, BoxTransferRequest, DaemonBoxCallOptions) -> DaemonCall<BoxTransferResult>>>,
    /// `(remote_path, max_bytes, opts)`: one regular file of the calling box chat's OWN project box, as the agent there names it,
    /// read whole up to `max_bytes`. Without it: UNAVAILABLE.
    pub box_read_chat_file: Option<Rc<dyn Fn(String, i64, DaemonBoxCallOptions) -> DaemonCall<BoxChatFile>>>,
    /// `(box_id, port, opts)`: a box port on a host loopback port, until the box is destroyed.
    pub box_forward_port: Option<Rc<dyn Fn(String, i64, DaemonBoxCallOptions) -> DaemonCall<BoxForwardResult>>>,
    /// `(target)`: the boxes a chat's account reaches: its project's box, and any temporary box that chat owns (`thread_id`).
    /// None on the host.
    pub boxes_of_chat: Option<Rc<dyn Fn(&DaemonChatBoxTarget) -> Vec<DaemonChatBox>>>,

    // Devices: the calling chat's, for an agent principal only (the chat is the principal's, never an argument). Without them:
    // DEVICES_DISABLED, which they also answer themselves while the plugin is off.
    /// `list_devices`: hosts, profiles, this chat's leases, other chats' devices as busy.
    pub devices_list: Option<Rc<dyn Fn(DeviceCallOptions) -> DaemonCall<DeviceToolList>>>,
    /// What `open_device` would rent first (its spend card), or nothing.
    pub devices_plan_open: Option<Rc<dyn Fn(DevicePlatform, DeviceCallOptions) -> DaemonCall<DeviceOpenPlan>>>,
    /// Lease and boot a device (waits up to 9 min, then answers `starting`).
    pub device_open: Option<Rc<dyn Fn(DeviceToolOpenInput, DeviceCallOptions) -> DaemonCall<DeviceToolOpenResult>>>,
    /// `(device, input, opts)`: one `device_action` on one of the chat's devices (key or lease id; `None`: its only one).
    pub device_action: Option<Rc<dyn Fn(Option<String>, DeviceActionInput, DeviceCallOptions) -> DaemonCall<DeviceToolActionResult>>>,
    /// Stream a build from the chat's project to the device's host and install it.
    pub device_install: Option<Rc<dyn Fn(DeviceToolInstallInput, DeviceCallOptions) -> DaemonCall<DeviceToolInstallResult>>>,
    /// Release one of the chat's devices.
    pub device_close: Option<Rc<dyn Fn(DeviceToolCloseInput, DeviceCallOptions) -> DaemonCall<DeviceToolCloseResult>>>,
    /// List, add or remove a port forward from one of the chat's devices to its project.
    pub device_forward: Option<Rc<dyn Fn(DeviceToolForwardInput, DeviceCallOptions) -> DaemonCall<DeviceToolForwardResult>>>,

    /// `(desktop_id, request, opts)`: one desktop_action, answered as its route (`desktopRoutes.actions`) answers, but abortable:
    /// the call going away ends a wait and stops a long type or drag. Without it the tool posts to the route.
    pub desktop_action: Option<Rc<dyn Fn(String, DesktopActionRequest, DaemonDesktopCallOptions) -> LocalBoxFuture<'static, Result<DaemonResponse>>>>,

    /// Generate or edit one image with the plugin's ChatGPT account, for an agent principal's chat; writes the project copy when
    /// asked. Without it: GPT_IMAGE_DISABLED.
    pub generate_image: Option<Rc<dyn Fn(GptImageToolInput, GptImageCallOptions) -> DaemonCall<GptImageToolResult>>>,

    /// `(machine_id, opts)`: `wake_machine`'s wake of an Ask-first machine after the owner approved its card. In-process only (the
    /// machines route refuses an agent's wake of an Ask-first machine), for an agent principal's chat. Without it:
    /// MACHINES_UNAVAILABLE.
    pub machine_wake_approved: Option<Rc<dyn Fn(String, DaemonMachineCallOptions) -> DaemonCall<WakeMachineResponse>>>,

    // Runs of commands with secrets, for an agent principal's own chat only. No route reaches them; `approved` is set only by
    // run_with_secrets after the owner's card. Without them: SECRETS_UNAVAILABLE.
    /// `(request, opts)`.
    pub secret_run_start: Option<Rc<dyn Fn(SecretRunStartRequest, DaemonSecretRunOptions) -> DaemonCall<SecretRunSummary>>>,
    /// `(run_id, wait_ms, opts)`.
    pub secret_run_read: Option<Rc<dyn Fn(String, i64, DaemonSecretRunOptions) -> DaemonCall<SecretRunSummary>>>,
    /// `(run_id, opts)`.
    pub secret_run_cancel: Option<Rc<dyn Fn(String, DaemonSecretRunOptions) -> DaemonCall<SecretRunSummary>>>,
}
