//! Port of packages/api/src/desktops.ts
//!
//! Desktop tabs: a virtual X display (Xvnc + Openbox + PulseAudio + D-Bus) that one or more GUI apps run in, streamed to the tab over
//! RFB (or voxl H.264) and an Opus audio socket, and driven by agents through the daemon's X11 automation. See
//! docs/superpowers/specs/2026-09-30-desktop-tab-design.md and docs/superpowers/specs/2026-11-10-desktop-agents-touch-voxl-design.md.

use indexmap::IndexMap;
use rt::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::Deref;
use std::sync::LazyLock;

rt::string_enum! {
    pub enum DesktopStatus { Starting = "starting", Running = "running", Stopped = "stopped", Error = "error" }
}
rt::string_enum! {
    pub enum DesktopAppStatus { Starting = "starting", Running = "running", Exited = "exited" }
}
rt::string_enum! {
    pub enum DesktopAudioAvailability { Available = "available", Unavailable = "unavailable" }
}
rt::string_enum! {
    pub enum DesktopWindowAction { Activate = "activate", Maximize = "maximize", Close = "close" }
}

/// A display size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopSize {
    #[serde(with = "rt::serde_ext::int")]
    pub width: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub height: i64,
}

/// One GUI app launched in a desktop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopAppSummary {
    pub id: String,
    pub desktop_id: String,
    pub command: String,
    pub cwd: String,
    pub env: IndexMap<String, String>,
    pub status: DesktopAppStatus,
    /// `None` while running, or when the exit status could not be recovered.
    pub exit_code: Option<i64>,
    pub started_at: String,
    pub exited_at: Option<String>,
}

/// One X window of a desktop.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopWindow {
    /// X window id as a `0x…` hex string.
    pub id: String,
    pub title: String,
    /// The app that owns the window, or null ("Other").
    pub app_id: Option<String>,
    pub wm_class: Option<String>,
    pub maximized: bool,
    /// The window's frame on the root window (display pixels); absent while unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<DesktopRect>,
}

/// A rectangle in display pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopRect {
    #[serde(with = "rt::serde_ext::int")]
    pub x: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub y: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub width: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub height: i64,
}

/// A point in display pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopPoint {
    #[serde(with = "rt::serde_ext::int")]
    pub x: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub y: i64,
}

/// A desktop as clients see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSummary {
    pub id: String,
    pub project_path: String,
    pub title: String,
    pub order: i64,
    pub created_at: String,
    pub display: Option<i64>,
    pub size: DesktopSize,
    pub render_threads: i64,
    pub status: DesktopStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// boxes: what a `starting` desktop is doing right now when that takes a while (installing the desktop packages in its VM: the
    /// latest line of the install). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    /// boxes: set when the desktop runs in a Linux VM (Ephemeral AI VMs) instead of on the daemon's host. `connected: false` while the
    /// VM's link is down: the desktop keeps running there and the view comes back once the link does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#box: Option<DesktopBoxInfo>,
    pub audio: DesktopAudioAvailability,
    pub apps: Vec<DesktopAppSummary>,
    pub windows: Vec<DesktopWindow>,
    pub active_window_id: Option<String>,
    /// Who controls the desktop's input right now (runtime only; `Some(None)`: nobody claimed it). Absent from daemons that predate
    /// automation: read it as null.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub control: Option<Option<DesktopControl>>,
    /// The video backend this desktop streams with (persisted). Absent from older daemons: read it as `rfb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<DesktopVideoBackend>,
    /// The voxl stream's state when `video` is `voxl`; absent for `rfb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voxl: Option<DesktopVoxlStream>,
}

// Automation, control and the action log (spec 2026-11-10 §2–§3)

/// Who issued an automation action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DesktopActor {
    Chat { thread_id: String, label: String },
    External { label: String },
}

impl DesktopActor {
    /// The actor's display label.
    pub fn label(&self) -> &str {
        match self {
            Self::Chat { label, .. } | Self::External { label } => label,
        }
    }
}

rt::string_enum! {
    pub enum DesktopController { Agent = "agent", User = "user" }
}

/// Who has the desktop's input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopControl {
    pub controller: DesktopController,
    /// The agent holding control, or (for `user`) the agent the user took it from, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<DesktopActor>,
    /// ISO time control last changed hands.
    pub since: String,
}

/// PUT `desktop_routes::control`: `user` takes over, `agent` gives back, null clears.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopControlRequest {
    pub controller: Option<DesktopController>,
}

rt::string_enum! {
    /// One of [`DESKTOP_ACTION_KINDS`].
    pub enum DesktopActionKind {
        Screenshot = "screenshot",
        Wait = "wait",
        Move = "move",
        Click = "click",
        MouseDown = "mouse_down",
        MouseUp = "mouse_up",
        Drag = "drag",
        Scroll = "scroll",
        Key = "key",
        Type = "type",
        ClipboardGet = "clipboard_get",
        ClipboardSet = "clipboard_set",
    }
}
/// Every [`DesktopActionKind`], in the tool's order.
pub const DESKTOP_ACTION_KINDS: &[DesktopActionKind] = DesktopActionKind::ALL;

/// Actions that change nothing: allowed while the user has control, `read` tier for the tool.
pub const DESKTOP_READ_ONLY_ACTIONS: &[DesktopActionKind] =
    &[DesktopActionKind::Screenshot, DesktopActionKind::Wait, DesktopActionKind::ClipboardGet];

/// Whether an unknown value is a [`DesktopActionKind`] ([`DesktopActionKind::from_name`] gives it).
pub fn is_desktop_action_kind(value: &Value) -> bool {
    value.as_str().and_then(DesktopActionKind::from_name).is_some()
}

/// Whether `kind` is one of [`DESKTOP_READ_ONLY_ACTIONS`].
pub fn is_read_only_desktop_action(kind: DesktopActionKind) -> bool {
    DESKTOP_READ_ONLY_ACTIONS.contains(&kind)
}

rt::string_enum! {
    pub enum DesktopMouseButton { Left = "left", Middle = "middle", Right = "right" }
}
rt::string_enum! {
    pub enum DesktopModifier { Ctrl = "ctrl", Shift = "shift", Alt = "alt", Super = "super" }
}
rt::string_enum! {
    pub enum DesktopScrollDirection { Up = "up", Down = "down", Left = "left", Right = "right" }
}
rt::string_enum! {
    /// [`DesktopActionRequest`]'s `for`: what a `wait` waits for.
    pub enum DesktopWaitFor { Idle = "idle", Change = "change" }
}

/// POST `desktop_routes::actions`. Coordinates are display pixels, or, with `screenshot_id`, pixels of that screenshot (mapped through
/// its scale and origin; `DESKTOP_RESIZED` when the display size changed since it was taken).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopActionRequest {
    pub action: DesktopActionKind,
    pub actor: DesktopActor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<DesktopMouseButton>,
    /// click: 1–3.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    /// Held around a click / drag / scroll.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<Vec<DesktopModifier>>,
    /// drag: the end point (same space as `x`, `y`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_y: Option<f64>,
    /// scroll.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<DesktopScrollDirection>,
    /// scroll: wheel clicks, 1–50 (default 3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<i64>,
    /// key: a `+`-separated combo ("ctrl+shift+t", "Return").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
    /// key: 1–20.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat: Option<i64>,
    /// type (≤ [`DESKTOP_TYPE_MAX_CHARS`]) / clipboard_set (≤ [`DESKTOP_CLIPBOARD_MAX_BYTES`] UTF-8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// screenshot crop / wait region (display pixels).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<DesktopRect>,
    /// screenshot: crop to this window's bounds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// screenshot: the image's long edge bound, 320–3840 (default [`DESKTOP_SCREENSHOT_DEFAULT_MAX`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_size: Option<i64>,
    /// wait: idle (still for `idle_ms`) or change (after `since`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#for: Option<DesktopWaitFor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
    /// Input actions: wait until idle (300 ms, ≤ 3 s) and return a screenshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<bool>,
}

impl DesktopActionRequest {
    /// `{ action, actor }`: the base for `DesktopActionRequest { x: …, ..DesktopActionRequest::new(…) }`.
    pub fn new(action: DesktopActionKind, actor: DesktopActor) -> Self {
        DesktopActionRequest {
            action,
            actor,
            x: None,
            y: None,
            screenshot_id: None,
            button: None,
            count: None,
            modifiers: None,
            to_x: None,
            to_y: None,
            direction: None,
            amount: None,
            keys: None,
            repeat: None,
            text: None,
            region: None,
            window_id: None,
            max_size: None,
            r#for: None,
            idle_ms: None,
            since: None,
            timeout_ms: None,
            screenshot: None,
        }
    }
}

rt::string_enum! {
    /// [`DesktopScreenshotInfo::mime_type`].
    pub enum DesktopScreenshotMimeType { Png = "image/png", Jpeg = "image/jpeg" }
}

/// A taken screenshot, without its bytes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopScreenshotInfo {
    pub screenshot_id: String,
    pub mime_type: DesktopScreenshotMimeType,
    /// The image's size.
    pub width: i64,
    pub height: i64,
    /// Display pixels per image pixel (≥ 1).
    pub scale: f64,
    /// The image's top-left corner in display pixels (non-zero for a crop).
    pub origin: DesktopPoint,
}

/// TS `DesktopScreenshotInfo & { base64 }`: one flat JSON object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopActionScreenshot {
    #[serde(flatten)]
    pub info: DesktopScreenshotInfo,
    pub base64: String,
}

impl Deref for DesktopActionScreenshot {
    type Target = DesktopScreenshotInfo;
    fn deref(&self) -> &DesktopScreenshotInfo {
        &self.info
    }
}

/// The answer to a [`DesktopActionRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopActionResponse {
    pub desktop_id: String,
    pub action: DesktopActionKind,
    /// The log line ("Clicked at 412, 300").
    pub summary: String,
    /// The screen sequence observed after the action.
    pub seq: i64,
    pub display: DesktopSize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<DesktopPoint>,
    /// wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waited_ms: Option<i64>,
    /// clipboard_get.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// screenshot, or an input action with `screenshot: true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<DesktopActionScreenshot>,
    pub control: Option<DesktopControl>,
    pub entry: DesktopActionEntry,
}

/// One row of a desktop's action log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopActionEntry {
    pub actor: DesktopActor,
    pub kind: DesktopActionKind,
    pub summary: String,
    /// Display pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point: Option<DesktopPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<DesktopPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<DesktopMouseButton>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<DesktopScrollDirection>,
    /// type: the text, ≤ 60 chars (never clipboard contents).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// key: the combo as given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    // TS's log stamps the draft: these two follow it.
    pub id: String,
    pub at: String,
}

/// GET `desktop_routes::action_log`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopActionLogResponse {
    pub entries: Vec<DesktopActionEntry>,
}

/// `desktop.action`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopActionEventPayload {
    pub desktop_id: String,
    pub entry: DesktopActionEntry,
}

/// Kept through MCP result slimming so the chat row can link the desktop and its screenshot.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopToolReference {
    pub desktop_id: String,
    pub project_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

pub const DESKTOP_TYPE_MAX_CHARS: usize = 4000;
pub const DESKTOP_CLIPBOARD_MAX_BYTES: usize = 1024 * 1024;
pub const DESKTOP_SCREENSHOT_DEFAULT_MAX: i64 = 1920;
pub const DESKTOP_SCREENSHOT_MIN_MAX: i64 = 320;
pub const DESKTOP_SCREENSHOT_MAX_MAX: i64 = 3840;
pub const DESKTOP_WAIT_DEFAULT_TIMEOUT_MS: i64 = 10_000;
pub const DESKTOP_WAIT_MAX_TIMEOUT_MS: i64 = 60_000;
pub const DESKTOP_IDLE_DEFAULT_MS: i64 = 500;
pub const DESKTOP_IDLE_MIN_MS: i64 = 100;
pub const DESKTOP_IDLE_MAX_MS: i64 = 10_000;
pub const DESKTOP_ACTION_LOG_LIMIT: usize = 50;
pub const DESKTOP_SCREENSHOTS_KEPT: usize = 50;
/// Agent control lapses this long after the agent's last action.
pub const DESKTOP_AGENT_CONTROL_LAPSE_MS: i64 = 2 * 60_000;

pub const DESKTOP_CONTROLLED_BY_USER_CODE: &str = "DESKTOP_CONTROLLED_BY_USER";
pub const DESKTOP_RESIZED_CODE: &str = "DESKTOP_RESIZED";
pub const DESKTOP_NOT_RUNNING_CODE: &str = "DESKTOP_NOT_RUNNING";
pub const DESKTOP_UNSUPPORTED_VISUAL_CODE: &str = "DESKTOP_UNSUPPORTED_VISUAL";

// voxl video backend (spec 2026-11-10 §5)

rt::string_enum! {
    pub enum DesktopVideoBackend { Rfb = "rfb", Voxl = "voxl" }
}

/// Whether an unknown value is a [`DesktopVideoBackend`] ([`DesktopVideoBackend::from_name`] gives it).
pub fn is_desktop_video_backend(value: &Value) -> bool {
    value.as_str().and_then(DesktopVideoBackend::from_name).is_some()
}

rt::string_enum! {
    /// [`DesktopVoxlStream::state`].
    pub enum DesktopVoxlStreamState {
        /// The desktop itself is starting, or its VM's voxl is being checked.
        Starting = "starting",
        /// Viewers may open `desktop_routes::voxl_socket` (the daemon starts voxl on the first viewer and stops it a while after the
        /// last one left, so `ready` does not mean a voxl process runs now).
        Ready = "ready",
        /// Viewers use RFB (`reason` says why).
        Unavailable = "unavailable",
    }
}

/// A `voxl` desktop's stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopVoxlStream {
    pub state: DesktopVoxlStreamState,
    /// Why it is unavailable (no binary, it would not start, it exited, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The host's (or VM's) voxl.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopVoxlStatus {
    pub available: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// boxes: where a VM desktop runs (see `DesktopSummary`'s `box`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopBoxInfo {
    pub id: String,
    pub connected: bool,
}

/// One host program the desktop stack uses.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopHostTool {
    pub name: String,
    pub path: Option<String>,
    pub required: bool,
}

/// GET `desktop_routes::HOST`: a host's desktop prerequisites.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopHostStatus {
    /// Every required tool is present and tmux (≥ 3.2) is usable.
    pub available: bool,
    pub audio_available: bool,
    pub tools: Vec<DesktopHostTool>,
    pub ffmpeg_pulse: bool,
    pub ffmpeg_opus: bool,
    pub render_node: bool,
    pub tmux_usable: bool,
    pub warnings: Vec<String>,
    /// `sudo apt-get install -y …` for whatever is missing, or null.
    pub install_hint: Option<String>,
    /// This host's missing packages can be installed by the daemon (POST `desktop_routes::HOST_INSTALL`): it may run apt-get as root.
    /// Absent when it cannot, when nothing is missing, and for a VM.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_install: Option<bool>,
    /// A VM project's desktop stack: Orquester installs what is missing itself when a desktop opens (`install_hint` then only names
    /// it). Absent when the user must install it, and on the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installs_on_open: Option<bool>,
    /// The optional voxl H.264 streamer (absent from daemons that predate it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voxl: Option<DesktopVoxlStatus>,
}

/// POST `desktop_routes::apps`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LaunchAppRequest {
    /// Single-line shell command line (≤ 4096 chars).
    pub command: String,
    /// Absolute, or relative to the project; defaults to the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
}

/// POST `desktop_routes::CREATE`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateDesktopRequest {
    pub project_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<DesktopSize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_threads: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<LaunchAppRequest>,
    /// Defaults to `voxl` when available, else `rfb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<DesktopVideoBackend>,
}

/// PATCH `desktop_routes::desktop`: switch the video backend (restarts only the stream).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateDesktopRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<DesktopVideoBackend>,
}

rt::string_enum! {
    /// [`DesktopEntrySuggestion::source`].
    pub enum DesktopEntrySource { System = "system", User = "user" }
}

/// One installed app (a `.desktop` file) to suggest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopEntrySuggestion {
    pub name: String,
    pub command: String,
    pub icon: Option<String>,
    pub source: DesktopEntrySource,
}

/// A command launched before in the project.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentLaunch {
    pub command: String,
    pub cwd: String,
    pub env: IndexMap<String, String>,
    pub last_used_at: String,
}

/// GET `desktop_routes::SUGGESTIONS`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopSuggestionsResponse {
    pub entries: Vec<DesktopEntrySuggestion>,
    /// Project-relative paths of executables.
    pub executables: Vec<String>,
    pub recent: Vec<RecentLaunch>,
}

// Routes, events, WebSocket framing

/// TS `desktopRoutes`: ids are percent-encoded.
pub mod desktop_routes {
    use super::DesktopWindowAction;
    use rt::uri::encode_uri_component as enc;

    pub const LIST: &str = "/api/desktops";
    pub const CREATE: &str = "/api/desktops";
    /// The host's prerequisites; `?projectPath=` (boxes) answers for that project's machine: its VM for a box project.
    pub const HOST: &str = "/api/desktops/host";
    /// Installs this host's missing desktop packages (apt-get as root); answers the new host status.
    pub const HOST_INSTALL: &str = "/api/desktops/host/install";
    pub const SUGGESTIONS: &str = "/api/desktops/suggestions";
    pub fn desktop(id: &str) -> String {
        format!("/api/desktops/{}", enc(id))
    }
    pub fn stop(id: &str) -> String {
        format!("{}/stop", desktop(id))
    }
    pub fn restart(id: &str) -> String {
        format!("{}/restart", desktop(id))
    }
    pub fn apps(id: &str) -> String {
        format!("{}/apps", desktop(id))
    }
    pub fn app(id: &str, app_id: &str) -> String {
        format!("{}/apps/{}", desktop(id), enc(app_id))
    }
    pub fn app_log(id: &str, app_id: &str) -> String {
        format!("{}/apps/{}/log", desktop(id), enc(app_id))
    }
    pub fn window_action(id: &str, window_id: &str, action: DesktopWindowAction) -> String {
        format!("{}/windows/{}/{action}", desktop(id), enc(window_id))
    }
    /// RFB relay WebSocket (append `?token=`).
    pub fn vnc_socket(id: &str) -> String {
        format!("/ws-desktop/{}", enc(id))
    }
    /// Opus audio WebSocket (append `?token=`).
    pub fn audio_socket(id: &str) -> String {
        format!("/ws-desktop-audio/{}", enc(id))
    }
    /// voxl relay WebSocket (append `?token=`): frames 1:1 with voxl's own `/ws`.
    pub fn voxl_socket(id: &str) -> String {
        format!("/ws-desktop-voxl/{}", enc(id))
    }
    /// POST `DesktopActionRequest` → `DesktopActionResponse`.
    pub fn actions(id: &str) -> String {
        format!("{}/actions", desktop(id))
    }
    /// GET → `DesktopActionLogResponse`.
    pub fn action_log(id: &str) -> String {
        format!("{}/actions/log", desktop(id))
    }
    /// GET → the image bytes.
    pub fn screenshot(id: &str, screenshot_id: &str) -> String {
        format!("{}/screenshots/{}", desktop(id), enc(screenshot_id))
    }
    /// PUT `DesktopControlRequest` → `DesktopSummary`.
    pub fn control(id: &str) -> String {
        format!("{}/control", desktop(id))
    }
}

/// WebSocket path prefixes the SPA fallback must not swallow.
pub const DESKTOP_WS_PREFIXES: &[&str] = &["/ws-desktop/", "/ws-desktop-audio/", "/ws-desktop-voxl/"];

/// The `/events` channel desktop lifecycle and window events go out on.
pub const DESKTOP_CHANNEL: &str = "desktop";
rt::string_enum! {
    /// An event on [`DESKTOP_CHANNEL`].
    pub enum DesktopEventType {
        Created = "desktop.created",
        Updated = "desktop.updated",
        Closed = "desktop.closed",
        Windows = "desktop.windows",
        Action = "desktop.action",
    }
}

/// `desktop.closed`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopClosedPayload {
    pub id: String,
}

/// `desktop.windows`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopWindowsPayload {
    pub desktop_id: String,
    pub windows: Vec<DesktopWindow>,
    pub active_window_id: Option<String>,
}

pub const DESKTOP_UNAVAILABLE_CODE: &str = "DESKTOP_UNAVAILABLE";

/// Longest command the daemon takes on a launch request, in UTF-16 units.
pub const DESKTOP_MAX_COMMAND_LENGTH: usize = 4096;
/// The environment variable names a launch request may set.
pub static DESKTOP_ENV_KEY_PATTERN: LazyLock<Regex> = LazyLock::new(|| rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").clone());

/// Text-frame control messages on the RFB relay (binary frames are RFB bytes).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum DesktopVncControlMessage {
    Ping { t: f64 },
    Pong { t: f64 },
}

/// First text message on the audio socket, and on any audio state change. Its JSON starts with `type: "state"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "state", rename_all = "camelCase")]
pub struct DesktopAudioStateMessage {
    pub audio: DesktopAudioAvailability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Always 48000.
    pub sample_rate: i64,
    /// Always 2.
    pub channels: i64,
    /// Always 10.
    pub frame_ms: i64,
}

impl DesktopAudioStateMessage {
    /// A state with the stream's fixed format.
    pub fn new(audio: DesktopAudioAvailability, reason: Option<String>) -> Self {
        DesktopAudioStateMessage { audio, reason, sample_rate: 48_000, channels: 2, frame_ms: 10 }
    }
}

/// `{ type: "pong" }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename = "pong")]
pub struct DesktopAudioPong {}

/// A text frame the daemon sends on the audio socket.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DesktopAudioServerJsonMessage {
    State(DesktopAudioStateMessage),
    Pong(DesktopAudioPong),
}

/// A text frame the client sends on the audio socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum DesktopAudioClientMessage {
    Ping,
}

/// Binary audio packet: `[u8 type=1][u8 flags=0][u16 reserved=0][u32 seq BE][opus packet]`. A gap in `seq` means the server dropped
/// packets for this socket (backpressure).
pub const DESKTOP_AUDIO_PACKET_OPUS: u8 = 1;
pub const DESKTOP_AUDIO_HEADER_BYTES: usize = 8;
