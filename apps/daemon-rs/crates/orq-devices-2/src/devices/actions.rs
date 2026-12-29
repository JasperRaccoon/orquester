//! Port of apps/daemon/src/devices/actions.ts: `device_action`,
//! `device_install` and `open_device`'s `app` on a leased device.
//!
//! Every action kind maps onto agent-device (the table in the README), or onto the host's own `adb` / `simctl` (`DeviceHost::run`)
//! where agent-device lacks it or ends the session (`close_app`, `open_url`, `logs`, Android emulator rotation). A host that drives
//! devices itself answers first (`DeviceHost::perform_action`; `None` falls through), for `launch` and `restart_app` too.
//!
//! - Input actions run with `--settle`, so the result carries the snapshot diff.
//! - Coordinates: the agent and the action log speak device points (dp on Android); agent-device speaks pixels on Android (× the
//!   lease's `screen.scale`) and points on iOS.
//! - The action log's point for a ref tap is where agent-device says it tapped, else the ref's frame centre from the lease's last
//!   snapshot (kept per lease, cleared when refs expire).
//! - agent-device needs a session: iOS opens the foreground app (or Springboard) before its first action; a lost session
//!   (`SESSION_NOT_FOUND`) is reopened (Android: a bare `open`) and the action retried once. Another Orquester session still holding
//!   the device is stale (the service leases a device to one chat): it is closed and the call retried.
//! - `screenshot` returns the PNG, or a JPEG scaled to fit `DEVICE_SCREENSHOT_MAX_BASE64_CHARS`.
//! - Builds are streamed to the host (`upload_file`; an `.app` directory as `<name>.app.tar`, which a host extracts and answers the
//!   `.app` path of), then installed by `DeviceHost::install_app` or agent-device `install`.
use super::agent_device::{AgentDeviceClient, AgentDeviceError, AgentDeviceRunOptions, AgentDeviceTarget, agent_device_data, agent_device_session};
use super::image_pool::device_images;
use super::screenshot_image::DEVICE_SCREENSHOT_MAX_BASE64_CHARS;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DeviceActionInput, DeviceActionKind, DeviceDirection, DeviceOrientation, DevicePermissionGrant, DevicePlatform, DevicePoint, DevicePressKey};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceError, invalid, is_device_error, refusal, unavailable};
use orq_devices_1::devices::host::{DeviceActionImage, DeviceActionOutcome, DeviceHostTool, DeviceImageMimeType, DeviceInstalledApp, DeviceRect, DeviceRunOptions};
use orq_root_1::shell_quote::sh_quote;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fs::{self, ReadStreamOptions, RmOptions};
use rt::json::{self, Map, Value};
use rt::path::{basename, dirname, extname, join};
use rt::process::{SIGTERM, SpawnOptions, Stdio, spawn};
use rt::stream::{PassThrough, Readable};
use rt::url::Url;
use rt::{Error, num, str16};
use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::rc::Rc;

/// The host and its `ready` lease: what agent-device runs take too.
pub type DeviceActionContext = AgentDeviceTarget;

/// What the action log shows for it (the service adds actor, kind and `ok`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceActionLogFields {
    pub summary: String,
    pub point: Option<DevicePoint>,
    pub from: Option<DevicePoint>,
    pub to: Option<DevicePoint>,
    pub target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceActionResult {
    pub log: DeviceActionLogFields,
    /// Compact text for the agent: the snapshot tree, the settle diff, the log lines.
    pub text: Option<String>,
    /// A screenshot (`screenshot`, or an action that returns one).
    pub image: Option<DeviceActionImage>,
    /// Extra JSON fields for the agent's result.
    pub details: Option<Map<String, Value>>,
}

/// The installed app (its bundle id / package, when it could be read) and a line about it: as a host's own install answers.
pub type DeviceInstallResult = DeviceInstalledApp;

/// What [`DeviceActionExecutor::restart_app`] restarted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRestartedApp {
    /// Its bundle id / package.
    pub app_id: String,
}

/// TS's optional methods have a default that means "absent"; `restartApp`'s presence is [`Self::can_restart_app`]: an executor
/// overrides both.
#[async_trait(?Send)]
pub trait DeviceActionExecutor {
    /// Run one action. Rejects with a `DeviceError` written for the agent.
    async fn execute(&self, ctx: &DeviceActionContext, input: &DeviceActionInput, signal: &AbortSignal) -> rt::Result<DeviceActionResult>;
    /// Stream a build from THIS machine to the device's host (`DeviceHost::upload_file`; an `.app` directory archived on the way)
    /// and install it. `local_path` is a real path the service already checked lies inside the calling chat's project.
    async fn install(&self, ctx: &DeviceActionContext, local_path: &str, signal: &AbortSignal) -> rt::Result<DeviceInstallResult>;
    /// Launch an app (the `open_device` `app` argument).
    async fn launch(&self, ctx: &DeviceActionContext, app: &str, signal: &AbortSignal) -> rt::Result<()>;
    /// Whether the executor restarts apps (`actions.restartApp` is there).
    fn can_restart_app(&self) -> bool {
        false
    }
    /// The panel's Restart app: stop the app in front and launch it again (agent-device `open --relaunch`: iOS `simctl launch
    /// --terminate-running-process`, Android force-stop + start). Refuses `INVALID_ARGUMENT` when the home screen is in front. Only
    /// called when [`Self::can_restart_app`].
    async fn restart_app(&self, _ctx: &DeviceActionContext, _signal: &AbortSignal) -> rt::Result<DeviceRestartedApp> {
        Err(rt::Error::type_error("actions.restartApp is not a function"))
    }
    /// The lease ended: end its agent-device session (Android restores its keyboard) and forget its state. Never rejects.
    async fn end(&self, _ctx: &DeviceActionContext) {}
}

/// What [`create_device_action_executor`] needs.
#[derive(Clone)]
pub struct DeviceActionExecutorDeps {
    pub agent_device: Rc<dyn AgentDeviceClient>,
    pub logger: Rc<dyn Logger>,
}

// ---------------------------------------------------------------------------
// The mapping (pure)
// ---------------------------------------------------------------------------

/// What several steps of the executor's own do.
#[derive(Clone, Copy)]
enum Special {
    Snapshot,
    Screenshot,
    Logs,
    RotateEmulator,
}

/// How one action runs.
enum ActionPlan {
    AgentDevice(AgentDeviceCall),
    /// The host's own tool, one call.
    Host { tool: DeviceHostTool, args: Vec<String> },
    /// Several steps of its own ([`Executor::special`]).
    Special(Special),
}

/// One agent-device call.
#[derive(Default)]
struct AgentDeviceCall {
    command: &'static str,
    args: Vec<String>,
    options: CallOptions,
}

#[derive(Clone, Default)]
struct CallOptions {
    timeout_ms: Option<i64>,
    stdin: Option<String>,
}
impl CallOptions {
    fn timeout(ms: i64) -> Self {
        Self { timeout_ms: Some(ms), stdin: None }
    }
}

struct PlanContext<'a> {
    platform: DevicePlatform,
    device_id: &'a str,
    /// agent-device coordinate units per device point (Android: pixels per dp; iOS: 1).
    units_per_point: f64,
    /// The screen in device points in its current orientation, when known (directional swipes).
    screen: Option<ScreenSize>,
}

#[derive(Clone, Copy)]
struct ScreenSize {
    width: f64,
    height: f64,
}

/// Permissions `settings permission` takes.
const DEVICE_PERMISSIONS: &[&str] = &[
    "camera",
    "microphone",
    "photos",
    "contacts",
    "contacts-limited",
    "notifications",
    "calendar",
    "location",
    "location-always",
    "media-library",
    "motion",
    "reminders",
    "siri",
];

const WAIT_DEFAULT_MS: i64 = 10_000;
const OPEN_TIMEOUT_MS: i64 = 150_000;

fn units(value: f64, ctx: &PlanContext<'_>) -> String {
    num::to_string(num::round(value * ctx.units_per_point))
}

fn strings<const N: usize>(args: [&str; N]) -> Vec<String> {
    args.map(str::to_owned).into()
}

/// A swipe `direction` as two points (the finger moves that way), in points.
fn swipe_points(direction: DeviceDirection, screen: ScreenSize) -> (DevicePoint, DevicePoint) {
    let ScreenSize { width: w, height: h } = screen;
    let (middle_x, top, bottom) = (num::round(w / 2.0), num::round(h * 0.3), num::round(h * 0.7));
    let (middle_y, left, right) = (num::round(h / 2.0), num::round(w * 0.2), num::round(w * 0.8));
    let point = |x, y| DevicePoint { x, y };
    match direction {
        DeviceDirection::Up => (point(middle_x, bottom), point(middle_x, top)),
        DeviceDirection::Down => (point(middle_x, top), point(middle_x, bottom)),
        DeviceDirection::Left => (point(right, middle_y), point(left, middle_y)),
        DeviceDirection::Right => (point(left, middle_y), point(right, middle_y)),
    }
}

/// A URL `open_url` accepts: any scheme (deep links too), no whitespace or control characters.
fn check_url(url: &str) -> rt::Result<&str> {
    if rt::re!(r"[\s\u0000-\u001f\u007f]").test(url) {
        return Err(invalid("`url` must not contain spaces or control characters."));
    }
    if !Url::can_parse(url) {
        return Err(invalid("`url` must be a full URL with a scheme (https://…, myapp://…)."));
    }
    Ok(url)
}

/// A command whose text must stay out of argv (process listings) but that has no `--text-stdin`: agent-device's
/// `batch --steps-file /dev/stdin` with the one step on stdin (its answer and errors are unwrapped to the step's own by
/// [`agent_device_data`]).
fn text_step(command: &str, input: Value) -> AgentDeviceCall {
    let step = Map::from_iter([("command".to_owned(), command.into()), ("input".to_owned(), input)]);
    AgentDeviceCall { command: "batch", args: strings(["--steps-file", "/dev/stdin"]), options: CallOptions { timeout_ms: None, stdin: Some(json::stringify(&[step])) } }
}

/// A field the input's schema makes sure is there for this action.
fn given(value: Option<&String>) -> &str {
    value.map_or("", String::as_str)
}

/// Map one validated action onto agent-device or the host's tool. Fails with `INVALID_ARGUMENT` for what the platform cannot do.
fn plan_action(input: &DeviceActionInput, ctx: &PlanContext<'_>) -> rt::Result<ActionPlan> {
    let ios = ctx.platform == DevicePlatform::Ios;
    let target = || match &input.ref_ {
        Some(reference) => vec![reference.clone()],
        None => [input.x, input.y].map(|value| units(value.unwrap_or(f64::NAN), ctx)).into(),
    };
    let agent_device = |command, args| Ok(ActionPlan::AgentDevice(AgentDeviceCall { command, args, ..Default::default() }));
    let settled = |command, mut args: Vec<String>| {
        args.push("--settle".to_owned());
        agent_device(command, args)
    };
    match input.action {
        DeviceActionKind::Snapshot => Ok(ActionPlan::Special(Special::Snapshot)),
        DeviceActionKind::Screenshot => Ok(ActionPlan::Special(Special::Screenshot)),
        DeviceActionKind::Logs => Ok(ActionPlan::Special(Special::Logs)),
        DeviceActionKind::Tap => settled("click", target()),
        DeviceActionKind::LongPress => {
            let mut args = target();
            args.extend(input.duration_ms.map(|ms| ms.to_string()));
            settled("longpress", args)
        }
        // The text goes through stdin: it never shows in argv.
        DeviceActionKind::Fill => Ok(ActionPlan::AgentDevice(AgentDeviceCall {
            command: "fill",
            args: strings([given(input.ref_.as_ref()), "--text-stdin", "--settle"]),
            options: CallOptions { timeout_ms: None, stdin: Some(given(input.text.as_ref()).to_owned()) },
        })),
        // agent-device's `type` has no --text-stdin: the text goes as a one-step batch read from stdin.
        DeviceActionKind::Type => {
            let step = Map::from_iter([("text".to_owned(), given(input.text.as_ref()).into())]);
            Ok(ActionPlan::AgentDevice(text_step("type", step.into())))
        }
        DeviceActionKind::Press => match input.key {
            Some(DevicePressKey::Home) => agent_device("home", vec![]),
            Some(DevicePressKey::Back) => agent_device("back", strings(["--settle"])),
            Some(DevicePressKey::Enter) => agent_device("keyboard", strings(["enter"])),
            Some(DevicePressKey::AppSwitch) => agent_device("app-switcher", vec![]),
            Some(DevicePressKey::VolumeUp) => agent_device("hardware-button", strings(["volume-up"])),
            Some(DevicePressKey::VolumeDown) => agent_device("hardware-button", strings(["volume-down"])),
            Some(DevicePressKey::Lock) if ios => Err(invalid("iOS simulators cannot be locked from here; press home instead.")),
            Some(DevicePressKey::Lock) => agent_device("hardware-button", strings(["sleep"])),
            None => Err(Error::type_error("PRESS[key] is not iterable")),
        },
        DeviceActionKind::Swipe => {
            let (from, to) = match input.direction {
                Some(direction) => {
                    let screen = ctx.screen.ok_or_else(|| unavailable("The screen size is not known yet: take a snapshot first, or swipe with from/to."))?;
                    swipe_points(direction, screen)
                }
                None => input.from.zip(input.to).ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'x')"))?,
            };
            agent_device("swipe", [from.x, from.y, to.x, to.y].map(|value| units(value, ctx)).into())
        }
        DeviceActionKind::Scroll => settled("scroll", input.direction.iter().map(ToString::to_string).collect()),
        DeviceActionKind::OpenApp => Ok(ActionPlan::AgentDevice(AgentDeviceCall {
            command: "open",
            args: strings([given(input.app.as_ref())]),
            options: CallOptions::timeout(OPEN_TIMEOUT_MS),
        })),
        // agent-device's `close <app>` ends the whole session; stop just the app. Quoted, because `adb shell`
        // joins its arguments into one command line for the device's `sh`.
        DeviceActionKind::CloseApp => {
            let app = given(input.app.as_ref());
            Ok(if ios {
                ActionPlan::Host { tool: DeviceHostTool::Simctl, args: strings(["terminate", ctx.device_id, app]) }
            } else {
                ActionPlan::Host { tool: DeviceHostTool::Adb, args: strings(["-s", ctx.device_id, "shell", &format!("am force-stop {}", sh_quote(app))]) }
            })
        }
        // agent-device opens a URL inside the session's app; the system should pick the handler.
        DeviceActionKind::OpenUrl => {
            let url = check_url(given(input.url.as_ref()))?;
            Ok(if ios {
                ActionPlan::Host { tool: DeviceHostTool::Simctl, args: strings(["openurl", ctx.device_id, url]) }
            } else {
                let start = format!("am start -a android.intent.action.VIEW -d {}", sh_quote(url));
                ActionPlan::Host { tool: DeviceHostTool::Adb, args: strings(["-s", ctx.device_id, "shell", &start]) }
            })
        }
        DeviceActionKind::Rotate if !ios && ctx.device_id.starts_with("emulator-") => Ok(ActionPlan::Special(Special::RotateEmulator)),
        DeviceActionKind::Rotate => {
            let landscape = input.orientation == Some(DeviceOrientation::Landscape);
            agent_device("orientation", strings([if landscape { "landscape-left" } else { "portrait" }]))
        }
        DeviceActionKind::Appearance => agent_device("settings", strings(["appearance", &or_undefined(input.appearance)])),
        DeviceActionKind::Location => agent_device("settings", strings(["location", "set", &number_text(input.lat), &number_text(input.lon)])),
        DeviceActionKind::Permissions => {
            let permission = given(input.permission.as_ref()).to_lowercase();
            if !DEVICE_PERMISSIONS.contains(&permission.as_str()) {
                let message = format!("Unknown permission {}. Use one of: {}.", given(input.permission.as_ref()), DEVICE_PERMISSIONS.join(", "));
                return Err(invalid(message));
            }
            let grant = if input.grant == Some(DevicePermissionGrant::Grant) { "grant" } else { "deny" };
            agent_device("settings", strings(["permission", grant, &permission, "--app", given(input.app.as_ref())]))
        }
        DeviceActionKind::Wait => {
            let timeout = input.timeout_ms.unwrap_or(WAIT_DEFAULT_MS);
            let mut call = match &input.ref_ {
                Some(reference) => AgentDeviceCall { command: "wait", args: vec![reference.clone(), timeout.to_string()], ..Default::default() },
                // The awaited text stays out of argv as `type`'s does.
                None => {
                    let step = Map::from_iter([("text".to_owned(), given(input.text.as_ref()).into()), ("timeoutMs".to_owned(), timeout.into())]);
                    text_step("wait", step.into())
                }
            };
            call.options.timeout_ms = Some(timeout + 20_000);
            Ok(ActionPlan::AgentDevice(call))
        }
    }
}

// ---------------------------------------------------------------------------
// Results (pure)
// ---------------------------------------------------------------------------

/// A value in a template string: an absent one is `undefined`.
fn or_undefined(value: Option<impl Display>) -> String {
    value.map_or_else(|| "undefined".to_owned(), |value| value.to_string())
}
fn number_text(value: Option<f64>) -> String {
    or_undefined(value.map(num::to_string))
}

const TEXT_CAP: usize = 20_000;

fn clip_text(text: String) -> String {
    if str16::len(&text) > TEXT_CAP { format!("{}\n… (cut at {TEXT_CAP} characters)", str16::head(&text, TEXT_CAP)) } else { text }
}

fn quoted(value: Option<&str>) -> Option<String> {
    let value = value.filter(|value| !str16::trim(value).is_empty())?;
    Some(format!("\"{}\"", str16::head(&rt::re!(r"\s+", "g").replace(value, " "), 200)))
}

type Refs = IndexMap<String, DeviceRect>;

/// A snapshot as the agent reads it, and its refs' frames.
struct RenderedSnapshot {
    text: String,
    refs: Refs,
    count: usize,
}

/// A `snapshot -i --json` answer as compact text (`@e7 [button] "Search"`), and its refs' frames in points.
fn render_snapshot(data: &Map<String, Value>, units_per_point: f64) -> RenderedSnapshot {
    let mut refs = Refs::new();
    let mut lines = Vec::new();
    for node in data.get("nodes").and_then(Value::as_array).into_iter().flatten() {
        let field = |key: &str| json::get_str(node, &[key]);
        let Some(reference) = field("ref") else { continue };
        let kind = field("kind").or_else(|| field("type").and_then(|kind| kind.rsplit('.').next())).unwrap_or("element");
        let mut parts = vec![format!("@{reference}"), format!("[{kind}]")];
        parts.extend(quoted(field("label")).or_else(|| quoted(field("identifier"))));
        parts.extend(quoted(field("value").filter(|value| field("label") != Some(value))).map(|value| format!("= {value}")));
        if json::get_bool(node, &["enabled"]) == Some(false) {
            parts.push("[disabled]".to_owned());
        }
        if json::get_bool(node, &["selected"]) == Some(true) {
            parts.push("[selected]".to_owned());
        }
        lines.push(parts.join(" "));
        let side = |key: &str| json::get_num(node, &["rect", key]).filter(|n| n.is_finite()).map(|n| n / units_per_point);
        if let (Some(x), Some(y), Some(width), Some(height)) = (side("x"), side("y"), side("width"), side("height")) {
            refs.insert(reference.to_owned(), DeviceRect { x, y, width, height });
        }
    }
    let mut notes = Vec::new();
    if data.get("truncated") == Some(&Value::Bool(true)) {
        notes.push("The tree was cut: scroll or scope to see the rest.");
    }
    if data.get("keyboard").and_then(|keyboard| json::get_str(keyboard, &["kind"])).is_some_and(|kind| kind != "absent") {
        notes.push("The keyboard is up.");
    }
    let count = lines.len();
    let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(" ")) };
    lines.insert(0, format!("Snapshot: {count} elements{notes}"));
    RenderedSnapshot { text: clip_text(lines.join("\n")), refs, count }
}

/// An input action's `settle` as text: the diff, or why there is none.
fn render_settle(data: &Map<String, Value>) -> Option<String> {
    let settle = data.get("settle").filter(|settle| json::truthy(settle))?;
    let lines = json::get_array(settle, &["diff", "lines"]).filter(|_| json::get_bool(settle, &["settled"]) == Some(true));
    let Some(lines) = lines else { return Some("The screen did not settle, so there is no diff: take a snapshot to see it.".to_owned()) };
    if lines.is_empty() {
        return Some("No change on screen.".to_owned());
    }
    let count = |key: &str| {
        let count = json::get(settle, &["diff", "summary", key]).filter(|count| !count.is_null());
        num::to_string(count.map_or(0.0, num::number_value))
    };
    let mut out = vec![format!("Screen changed (+{} −{}); refs below are current:", count("additions"), count("removals"))];
    out.extend(lines.iter().filter_map(|line| {
        let mark = match json::get_str(line, &["kind"]) {
            Some("added") => "+",
            Some("removed") => "-",
            _ => " ",
        };
        Some(format!("{mark} {}", json::get_str(line, &["text"])?))
    }));
    Some(clip_text(out.join("\n")))
}

fn center(rect: &DeviceRect) -> DevicePoint {
    DevicePoint { x: num::round(rect.x + rect.width / 2.0), y: num::round(rect.y + rect.height / 2.0) }
}

fn point_of(data: &Map<String, Value>, x_key: &str, y_key: &str, units_per_point: f64) -> Option<DevicePoint> {
    let at = |key: &str| Some(num::round(data.get(key)?.as_f64()? / units_per_point));
    Some(DevicePoint { x: at(x_key)?, y: at(y_key)? })
}

/// Where a tap landed (points): agent-device's answer, else the ref's frame centre from the last snapshot.
fn resolve_point(input: &DeviceActionInput, data: &Map<String, Value>, refs: &Refs, units_per_point: f64) -> Option<DevicePoint> {
    if let Some(reported) = point_of(data, "x", "y", units_per_point) {
        return Some(reported);
    }
    match &input.ref_ {
        Some(reference) => refs.get(reference.strip_prefix('@').unwrap_or(reference)).map(center),
        None => Some(DevicePoint { x: input.x?, y: input.y? }),
    }
}

/// The element's label, as agent-device reports it.
fn ref_label(data: &Map<String, Value>) -> Option<String> {
    data.get("refLabel").and_then(Value::as_str).filter(|label| !label.is_empty()).map(|label| str16::head(label, 60).to_owned())
}

/// The action log's line for an action that succeeded.
fn default_summary(input: &DeviceActionInput, data: &Map<String, Value>) -> String {
    let place = || match &input.ref_ {
        Some(reference) => format!("{reference}{}", ref_label(data).map_or_else(String::new, |label| format!(" “{label}”"))),
        None => format!("({}, {})", number_text(input.x), number_text(input.y)),
    };
    let chars = || {
        let count = given(input.text.as_ref()).chars().count();
        format!("{count} character{}", if count == 1 { "" } else { "s" })
    };
    let app = || or_undefined(input.app.as_ref());
    match input.action {
        DeviceActionKind::Snapshot => "Read the screen".to_owned(),
        DeviceActionKind::Tap => format!("Tapped {}", place()),
        DeviceActionKind::LongPress => format!("Long-pressed {}", place()),
        DeviceActionKind::Fill => format!("Filled {} with {}", place(), chars()),
        DeviceActionKind::Type => format!("Typed {}", chars()),
        DeviceActionKind::Press => format!("Pressed {}", or_undefined(input.key).replace('_', " ")),
        DeviceActionKind::Swipe => input.direction.map_or_else(|| "Swiped".to_owned(), |direction| format!("Swiped {direction}")),
        DeviceActionKind::Scroll => format!("Scrolled {}", or_undefined(input.direction)),
        DeviceActionKind::OpenApp => format!("Opened {}", app()),
        DeviceActionKind::CloseApp => format!("Closed {}", app()),
        DeviceActionKind::OpenUrl => {
            let given = given(input.url.as_ref());
            let host = Url::parse(given).map_or_else(|_| given.to_owned(), |url| if url.host().is_empty() { url.protocol() } else { url.host() }.to_owned());
            format!("Opened {}", str16::head(&host, 80))
        }
        DeviceActionKind::Screenshot => "Took a screenshot".to_owned(),
        DeviceActionKind::Logs => format!("Read {} s of logs", input.seconds.unwrap_or(10)),
        DeviceActionKind::Rotate => format!("Rotated to {}", or_undefined(input.orientation)),
        DeviceActionKind::Appearance => format!("Switched to {} appearance", or_undefined(input.appearance)),
        DeviceActionKind::Location => {
            let fixed = |value: Option<f64>| or_undefined(value.map(|value| num::to_fixed(value, 4)));
            format!("Set the location to {}, {}", fixed(input.lat), fixed(input.lon))
        }
        DeviceActionKind::Permissions => {
            let verb = if input.grant == Some(DevicePermissionGrant::Grant) { "Granted" } else { "Revoked" };
            format!("{verb} {} for {}", or_undefined(input.permission.as_ref()), app())
        }
        DeviceActionKind::Wait => match &input.ref_ {
            Some(reference) => format!("Waited for {reference}"),
            None => format!("Waited for “{}”", str16::head(given(input.text.as_ref()), 60)),
        },
    }
}

/// An outcome (agent-device's, or a host's own) as the service's result.
fn to_action_result(input: &DeviceActionInput, outcome: DeviceActionOutcome) -> DeviceActionResult {
    let DeviceActionOutcome { text, summary, image, point, from, to, target, details, .. } = outcome;
    DeviceActionResult {
        log: DeviceActionLogFields {
            summary: summary.unwrap_or_else(|| default_summary(input, &Map::new())),
            point,
            from,
            to,
            target: target.filter(|target| !target.is_empty()),
        },
        text,
        image,
        details,
    }
}

// Android emulators rotate for real (what the encoder captures) only by tilting the accelerometer
// (T3 Code, MIT: DeviceActions.ts). A landscape-native tablet sits a quarter turn further on.
const GRAVITY_PORTRAIT: &str = "0:9.81:0";
const GRAVITY_LANDSCAPE_LEFT: &str = "9.81:0:0";
const GRAVITY_LANDSCAPE_RIGHT: &str = "-9.81:0:0";

fn emulator_gravity(landscape: bool, landscape_native: bool) -> &'static str {
    match (landscape_native, landscape) {
        (false, false) | (true, true) => GRAVITY_PORTRAIT,
        (false, true) => GRAVITY_LANDSCAPE_LEFT,
        (true, false) => GRAVITY_LANDSCAPE_RIGHT,
    }
}

fn is_landscape_native(wm_size: &str) -> bool {
    let last = rt::re!(r"size: (\d+)x(\d+)", "g").match_all(wm_size).last();
    last.is_some_and(|size| num::number(size.str(1)) > num::number(size.str(2)))
}

/// The iOS home screen's bundle id.
const SPRINGBOARD: &str = "com.apple.springboard";

/// The launcher package `cmd package resolve-activity --brief … HOME` names (its last `pkg/activity` line), or `None`.
fn home_package_of(stdout: &str) -> Option<String> {
    let line = stdout.split('\n').map(str16::trim).rfind(|entry| rt::re!(r"^[A-Za-z0-9_.]+\/[A-Za-z0-9_.$]+$").test(entry))?;
    line.split('/').next().map(str::to_owned)
}

// ---------------------------------------------------------------------------
// The executor
// ---------------------------------------------------------------------------

#[derive(Default)]
struct LeaseState {
    /// The last snapshot's refs (points); cleared when refs expire.
    refs: RefCell<Refs>,
    /// iOS: an app session is open.
    session_open: Cell<bool>,
    /// Android pixels per dp from a snapshot, when the lease has no screen.
    density: Cell<Option<f64>>,
    /// agent-device ran for it: its session is closed at the end.
    agent_device: Cell<bool>,
}
impl LeaseState {
    fn expire_refs(&self) {
        self.refs.replace(Refs::new());
    }
    /// A session was opened on an app: earlier refs are gone.
    fn opened(&self) {
        self.session_open.set(true);
        self.expire_refs();
    }
}

const LOG_LINES: usize = 300;
const LOG_CHARS: usize = 32_000;
const INSTALL_TIMEOUT_MS: i64 = 300_000;
const END_TIMEOUT_MS: i64 = 15_000;
const HOST_TIMEOUT_MS: i64 = 30_000;
const ANDROID_BUILD_EXTENSIONS: &[&str] = &[".apk"];
const IOS_BUILD_EXTENSIONS: &[&str] = &[".app", ".ipa", ".zip"];

fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').filter(|line| !str16::trim(line).is_empty() && !line.starts_with("--------- beginning of")).collect();
    let tail = lines[lines.len().saturating_sub(LOG_LINES)..].join("\n");
    let tail = &tail[str16::byte_index(&tail, str16::len(&tail).saturating_sub(LOG_CHARS))..];
    // A character the cut splits goes whole.
    let split = if str16::len(tail) > LOG_CHARS { tail.chars().next().map_or(0, char::len_utf8) } else { 0 };
    tail[split..].to_owned()
}

/// The stale Orquester session a `DEVICE_IN_USE` names, when it is not the lease's own.
fn stale_holder(error: &Error, lease: &StoredDeviceLease) -> Option<String> {
    let error = error.downcast_ref::<AgentDeviceError>().filter(|error| error.cli_code.as_deref() == Some("DEVICE_IN_USE"))?;
    let device_id = lease.device_id.as_deref()?;
    let holder = error.details.as_ref()?.get("session")?.as_str()?;
    // An Orquester session name (`agent_device_session`).
    let stale = rt::re!(r"^orq-[0-9a-f]{16}$").test(holder) && holder != agent_device_session(&lease.thread_id, &lease.host_id, device_id);
    stale.then(|| holder.to_owned())
}

/// The app a session was opened on, and the one in front now.
struct LeftApp {
    expected: String,
    foreground: String,
}

/// agent-device's Android guard after input: the session's app (from its last `open <app>`) is not in front any more: the
/// launcher, Settings or System UI is. The input WAS sent (agent-device checks after it runs), so this is not a failure: the agent
/// drives the whole device. A permission dialog over the app is a real stop and stays an error.
fn left_session_app(error: &Error) -> Option<LeftApp> {
    let error = error.downcast_ref::<AgentDeviceError>().filter(|error| error.cli_code.as_deref() == Some("COMMAND_FAILED"))?;
    let details = error.details.as_ref().filter(|details| details.get("permissionDialog") != Some(&Value::Bool(true)))?;
    let package = |key: &str| Some(details.get(key)?.as_str()?.to_owned());
    Some(LeftApp { expected: package("expectedPackage")?, foreground: package("foregroundPackage")? })
}

const REFS_EXPIRED: &str = "Refs from earlier snapshots expired: take a snapshot.";

/// The refusal, saying too that earlier refs expired; any other error as it is.
fn with_refs_expired(error: Error) -> Error {
    let said = |refusal: &DeviceError| {
        let message = refusal.message.strip_suffix('.').unwrap_or(&refusal.message);
        DeviceError::new(refusal.code, format!("{message}. {REFS_EXPIRED}"))
    };
    if let Some(refusal) = error.downcast_ref::<AgentDeviceError>() {
        return AgentDeviceError { error: said(refusal), ..refusal.clone() }.into();
    }
    error.downcast_ref::<DeviceError>().map(said).map_or(error, Error::from)
}

fn app_id_of(data: &Map<String, Value>) -> Option<String> {
    let text = |key: &&str| data.get(*key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
    ["appId", "bundleId", "appBundleId", "package", "packageName"].iter().find_map(text)
}

fn platform_of(lease: &StoredDeviceLease) -> DevicePlatform {
    if lease.platform == "ios" { DevicePlatform::Ios } else { DevicePlatform::Android }
}

fn units_per_point(lease: &StoredDeviceLease, state: &LeaseState) -> f64 {
    if platform_of(lease) == DevicePlatform::Ios {
        return 1.0;
    }
    lease.screen.as_ref().and_then(Option::as_ref).map(|screen| screen.scale).or(state.density.get()).unwrap_or(1.0)
}

type Data = Map<String, Value>;

struct Executor {
    deps: DeviceActionExecutorDeps,
    states: RefCell<IndexMap<String, Rc<LeaseState>>>,
}
impl Executor {
    fn state_of(&self, lease: &StoredDeviceLease) -> Rc<LeaseState> {
        self.states.borrow_mut().entry(lease.id.clone()).or_default().clone()
    }

    async fn once(&self, ctx: &DeviceActionContext, command: &str, args: &[String], signal: &AbortSignal, options: &CallOptions) -> rt::Result<Data> {
        self.state_of(&ctx.lease).agent_device.set(true);
        let CallOptions { timeout_ms, stdin } = options.clone();
        let result = self.deps.agent_device.run(ctx, command, args, AgentDeviceRunOptions { signal: signal.clone(), timeout_ms, stdin, session: None }).await?;
        agent_device_data(&result, command)
    }

    /// One call; when another Orquester session still holds the device (an earlier lease whose session was never closed: a crash, a
    /// restart), it is stale (the service leases a device to one chat only), so it is closed and the call retried once. Anyone
    /// else's session is left alone.
    async fn raw(&self, ctx: &DeviceActionContext, command: &str, args: &[String], signal: &AbortSignal, options: &CallOptions) -> rt::Result<Data> {
        let error = match self.once(ctx, command, args, signal, options).await {
            Ok(data) => return Ok(data),
            Err(error) => error,
        };
        let Some(holder) = stale_holder(&error, &ctx.lease) else { return Err(error) };
        let device = ctx.lease.device_id.as_deref().unwrap_or("null");
        self.deps.logger.info(&format!("[devices] closing a stale agent-device session on {}/{device}", ctx.lease.host_id));
        let close = AgentDeviceRunOptions { signal: signal.clone(), timeout_ms: Some(END_TIMEOUT_MS), session: Some(holder), stdin: None };
        let _ = self.deps.agent_device.run(ctx, "close", &[], close).await;
        self.once(ctx, command, args, signal, options).await
    }

    /// Open an app session on what the device shows (iOS: its foreground app, else Springboard).
    async fn open_session(&self, ctx: &DeviceActionContext, signal: &AbortSignal) -> rt::Result<()> {
        let state = self.state_of(&ctx.lease);
        let options = CallOptions::timeout(OPEN_TIMEOUT_MS);
        if platform_of(&ctx.lease) == DevicePlatform::Ios {
            if let Err(error) = self.raw(ctx, "open", &strings(["--foreground"]), signal, &options).await {
                if signal.aborted() {
                    return Err(error);
                }
                self.raw(ctx, "open", &strings([SPRINGBOARD]), signal, &options).await?;
            }
        } else {
            // A bare `open` starts a session on whatever is in front (opening the launcher's package fails).
            self.raw(ctx, "open", &[], signal, &options).await?;
        }
        state.opened();
        Ok(())
    }

    /// Run with an app session: iOS opens one first; a lost one is reopened and the call retried once.
    async fn call(&self, ctx: &DeviceActionContext, command: &str, args: &[String], signal: &AbortSignal, options: &CallOptions) -> rt::Result<Data> {
        let state = self.state_of(&ctx.lease);
        if platform_of(&ctx.lease) == DevicePlatform::Ios && !state.session_open.get() && command != "open" {
            self.open_session(ctx, signal).await?;
        }
        let error = match self.raw(ctx, command, args, signal, options).await {
            Ok(data) => return Ok(data),
            Err(error) => error,
        };
        let lost = error.downcast_ref::<AgentDeviceError>().is_some_and(|error| error.cli_code.as_deref() == Some("SESSION_NOT_FOUND"));
        if !lost || command == "open" {
            return Err(error);
        }
        state.session_open.set(false);
        self.open_session(ctx, signal).await?;
        self.raw(ctx, command, args, signal, options).await
    }

    async fn host_run(&self, ctx: &DeviceActionContext, tool: DeviceHostTool, args: &[String], signal: &AbortSignal, what: &str) -> rt::Result<String> {
        let options = DeviceRunOptions { signal: Some(signal.clone()), timeout_ms: Some(HOST_TIMEOUT_MS) };
        let result = ctx.host.run(tool, args, options).await.map_err(|error| {
            if is_device_error(&error) { error } else { unavailable(format!("{what} failed: the device host did not run {tool}.")) }
        })?;
        // `adb shell` exits 0 on a failed `am start`: its error lines tell. simctl's exit code does, and its log text may hold such lines.
        if result.exit_code != 0 || (tool == DeviceHostTool::Adb && rt::re!(r"^(Error|Exception)\b", "m").test(&result.stdout)) {
            let output = format!("{}\n{}", result.stderr, result.stdout);
            let line = str16::trim(&output).split('\n').find(|entry| rt::re!("error|exception|invalid|unknown", "i").test(entry));
            let line = line.map_or_else(|| format!("exit code {}", result.exit_code), str::to_owned);
            return Err(unavailable(format!("{what} failed: {}", str16::head(str16::trim(&line), 300))));
        }
        Ok(result.stdout)
    }

    /// The snapshot, and the screen in points when it told its viewport.
    async fn snapshot(&self, ctx: &DeviceActionContext, signal: &AbortSignal) -> rt::Result<(RenderedSnapshot, Option<ScreenSize>)> {
        let state = self.state_of(&ctx.lease);
        let data = self.call(ctx, "snapshot", &strings(["-i"]), signal, &CallOptions::timeout(45_000)).await?;
        let number = |key: &str, field: &str| data.get(key).and_then(|value| json::get_num(value, &[field]));
        if let Some(density) = number("androidSnapshot", "pixelDensity").filter(|density| *density > 0.0) {
            state.density.set(Some(density));
        }
        let upp = units_per_point(&ctx.lease, &state);
        let viewport = number("viewport", "width").zip(number("viewport", "height"));
        let viewport = viewport.map(|(width, height)| ScreenSize { width: width / upp, height: height / upp });
        let rendered = render_snapshot(&data, upp);
        state.refs.replace(rendered.refs.clone());
        Ok((rendered, viewport))
    }

    /// The screen in points as it is now. The lease's size is the boot's: a rotation or a fold, the agent's or the user's, changes it, so it
    /// stands in only when the device does not tell. `sizing` turns true when it takes a snapshot, whose refs the agent never sees.
    async fn current_screen(&self, ctx: &DeviceActionContext, device_id: &str, signal: &AbortSignal, sizing: &Cell<bool>) -> rt::Result<Option<ScreenSize>> {
        let lease = &ctx.lease;
        let state = self.state_of(lease);
        let unseen_snapshot = async || {
            // A snapshot that fails may have re-issued the refs too.
            sizing.set(true);
            let taken = self.snapshot(ctx, signal).await;
            state.expire_refs();
            taken
        };
        let booted = lease.screen.as_ref().and_then(Option::as_ref).map(|screen| ScreenSize { width: screen.width, height: screen.height });
        let read = async {
            if platform_of(lease) == DevicePlatform::Ios {
                return Ok(unseen_snapshot().await?.1);
            }
            if booted.is_none() && state.density.get().is_none() {
                unseen_snapshot().await?;
            }
            let args = strings(["-s", device_id, "shell", "dumpsys", "window", "displays"]);
            let displays = self.host_run(ctx, DeviceHostTool::Adb, &args, signal, "Reading the screen size").await?;
            let upp = units_per_point(lease, &state);
            let size = rt::re!(r"\bcur=(\d+)x(\d+)").exec(&displays);
            Ok(size.map(|size| ScreenSize { width: num::number(size.str(1)) / upp, height: num::number(size.str(2)) / upp }))
        };
        match read.await {
            Ok(screen) => Ok(screen.or(booted)),
            Err(error) if signal.aborted() || booted.is_none() => Err(error),
            Err(_) => Ok(booted),
        }
    }

    async fn screenshot(&self, ctx: &DeviceActionContext, signal: &AbortSignal) -> rt::Result<DeviceActionOutcome> {
        let dir = fs::mkdtemp(&join(&[&rt::os::tmpdir(), "orq-device-shot-"])).await?;
        let shot = async {
            let path = join(&[&dir, "screen.png"]);
            let data = self.call(ctx, "screenshot", std::slice::from_ref(&path), signal, &CallOptions::timeout(45_000)).await?;
            let saved = data.get("path").and_then(Value::as_str).filter(|saved| saved.starts_with(&dir)).unwrap_or(&path);
            let png = fs::read_file(saved).await?;
            device_images().fit(png.into(), DEVICE_SCREENSHOT_MAX_BASE64_CHARS).await
        }
        .await;
        let _ = fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await;
        let image = shot.map_err(|error| if is_device_error(&error) { error } else { unavailable("The screenshot could not be read. Try again.") })?;
        let note = if image.mime_type == DeviceImageMimeType::Jpeg { " (JPEG, scaled to fit)" } else { "" };
        let text = format!("Screenshot {}×{}{note}.", image.width, image.height);
        Ok(DeviceActionOutcome { text: Some(text), image: Some(image), ..Default::default() })
    }

    async fn special(&self, ctx: &DeviceActionContext, input: &DeviceActionInput, device_id: &str, kind: Special, signal: &AbortSignal) -> rt::Result<DeviceActionOutcome> {
        match kind {
            Special::Snapshot => {
                let (rendered, _) = self.snapshot(ctx, signal).await?;
                let summary = format!("Read the screen ({} elements)", rendered.count);
                Ok(DeviceActionOutcome { text: Some(rendered.text), summary: Some(summary), refs: Some(rendered.refs), ..Default::default() })
            }
            Special::Screenshot => self.screenshot(ctx, signal).await,
            Special::Logs => {
                let seconds = input.seconds.unwrap_or(10).clamp(1, 60);
                let what = "Reading logs";
                let text = if platform_of(&ctx.lease) == DevicePlatform::Ios {
                    let args = strings(["spawn", device_id, "log", "show", "--last", &format!("{seconds}s"), "--style", "compact"]);
                    self.host_run(ctx, DeviceHostTool::Simctl, &args, signal, what).await?
                } else {
                    let now = self.host_run(ctx, DeviceHostTool::Adb, &strings(["-s", device_id, "shell", "date", "+%s"]), signal, what).await?;
                    let now = num::number(str16::trim(&now));
                    if !now.is_finite() {
                        return Err(unavailable("Reading logs failed: the device clock could not be read."));
                    }
                    let since = format!("{}.000", num::to_string(now - seconds as f64));
                    self.host_run(ctx, DeviceHostTool::Adb, &strings(["-s", device_id, "logcat", "-d", "-v", "time", "-t", &since]), signal, what).await?
                };
                let tail = last_lines(&text);
                let text = if tail.is_empty() { format!("No log lines in the last {seconds} s.") } else { tail };
                Ok(DeviceActionOutcome { text: Some(text), ..Default::default() })
            }
            Special::RotateEmulator => {
                let adb = async |args: &[&str]| {
                    let args: Vec<String> = ["-s", device_id].iter().chain(args).map(|arg| (*arg).to_owned()).collect();
                    self.host_run(ctx, DeviceHostTool::Adb, &args, signal, "Rotating").await
                };
                let wm = adb(&["shell", "wm", "size"]).await?;
                let gravity = emulator_gravity(input.orientation == Some(DeviceOrientation::Landscape), is_landscape_native(&wm));
                adb(&["shell", "settings", "put", "system", "accelerometer_rotation", "1"]).await?;
                adb(&["shell", "cmd", "window", "user-rotation", "free"]).await?;
                adb(&["emu", "sensor", "set", "acceleration", gravity]).await?;
                self.state_of(&ctx.lease).expire_refs();
                let text = format!("Rotated to {}. Refs from earlier snapshots are stale: snapshot again.", or_undefined(input.orientation));
                Ok(DeviceActionOutcome { text: Some(text), ..Default::default() })
            }
        }
    }

    async fn run_action(&self, ctx: &DeviceActionContext, input: &DeviceActionInput, signal: &AbortSignal, sizing: &Cell<bool>) -> rt::Result<DeviceActionOutcome> {
        let lease = &ctx.lease;
        let Some(device_id) = lease.device_id.as_deref() else {
            return Err(unavailable("The device is still starting. Call list_devices to see when it is ready."));
        };
        let state = self.state_of(lease);
        let directed = input.action == DeviceActionKind::Swipe && input.direction.is_some();
        let screen = if directed { self.current_screen(ctx, device_id, signal, sizing).await? } else { None };
        let upp = units_per_point(lease, &state);
        let plan = plan_action(input, &PlanContext { platform: platform_of(lease), device_id, units_per_point: upp, screen })?;
        let AgentDeviceCall { command, args, options } = match plan {
            ActionPlan::Special(kind) => return self.special(ctx, input, device_id, kind, signal).await,
            ActionPlan::Host { tool, args } => {
                self.host_run(ctx, tool, &args, signal, &default_summary(input, &Map::new())).await?;
                if input.action == DeviceActionKind::CloseApp {
                    state.expire_refs();
                }
                return Ok(DeviceActionOutcome::default());
            }
            ActionPlan::AgentDevice(call) => call,
        };
        let data = match self.call(ctx, command, &args, signal, &options).await {
            Ok(data) => data,
            Err(error) => {
                let Some(left) = left_session_app(&error) else { return Err(error) };
                let taps = matches!(input.action, DeviceActionKind::Tap | DeviceActionKind::LongPress);
                let point = if taps { resolve_point(input, &Map::new(), &state.refs.borrow(), upp) } else { None };
                // The session still names the app it opened, so every later input would trip the same guard:
                // end it, and the next action reopens one on whatever is in front.
                let _ = self.raw(ctx, "close", &[], signal, &CallOptions::timeout(END_TIMEOUT_MS)).await;
                state.session_open.set(false);
                state.expire_refs();
                let text = format!("Done. {} is in front now (not {}). Refs expired: take a snapshot.", left.foreground, left.expected);
                return Ok(DeviceActionOutcome { summary: Some(default_summary(input, &Map::new())), point, text: Some(text), ..Default::default() });
            }
        };
        let mut outcome = DeviceActionOutcome { summary: Some(default_summary(input, &data)), ..Default::default() };
        match input.action {
            DeviceActionKind::Tap | DeviceActionKind::LongPress | DeviceActionKind::Fill => {
                outcome.point = resolve_point(input, &data, &state.refs.borrow(), upp);
                outcome.target = input.ref_.as_ref().map(|reference| ref_label(&data).map_or_else(|| reference.clone(), |label| format!("{reference} {label}")));
            }
            DeviceActionKind::Swipe => {
                outcome.from = input.from.or_else(|| point_of(&data, "x1", "y1", upp));
                outcome.to = input.to.or_else(|| point_of(&data, "x2", "y2", upp));
                if sizing.get() {
                    outcome.text = Some(REFS_EXPIRED.to_owned());
                }
            }
            DeviceActionKind::Scroll => {
                outcome.from = point_of(&data, "x1", "y1", upp);
                outcome.to = point_of(&data, "x2", "y2", upp);
            }
            DeviceActionKind::OpenApp => {
                state.session_open.set(true);
                outcome.text = Some(format!("Opened {}. {REFS_EXPIRED}", or_undefined(input.app.as_ref())));
            }
            DeviceActionKind::Wait => outcome.text = Some("Found it.".to_owned()),
            _ => {}
        }
        if let Some(settled) = render_settle(&data) {
            outcome.text = Some(settled);
            // The settle re-issued refs: earlier frames no longer match them.
            state.expire_refs();
        } else if outcome.text.is_none() {
            outcome.text = data.get("message").and_then(Value::as_str).map(|message| str16::head(message, 500).to_owned());
        }
        let mut note = |note: &str| {
            let text = format!("{}\nNote: {note}", outcome.text.as_deref().unwrap_or_default());
            outcome.text = Some(str16::trim(&text).to_owned());
        };
        if let Some(warning) = data.get("warning").and_then(Value::as_str) {
            note(str16::head(warning, 300));
        }
        let warnings = data.get("warnings").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        let warnings: Vec<&str> = warnings.map(|entry| str16::head(entry, 300)).collect();
        if !warnings.is_empty() {
            note(&warnings.join(" "));
        }
        Ok(outcome)
    }
}

/// `{ action, app }`.
fn app_action(action: DeviceActionKind, app: &str) -> DeviceActionInput {
    DeviceActionInput { app: Some(app.to_owned()), ..DeviceActionInput::new(action) }
}

/// A build as one stream: a file as-is, an `.app` directory as a tar archive (it fails with a `DeviceError` when tar does).
async fn build_stream(local_path: &str) -> rt::Result<(Readable, String)> {
    let info = fs::stat(local_path).await?;
    let name = basename(local_path);
    if !info.is_directory() {
        return Ok((fs::create_read_stream(local_path, ReadStreamOptions::default()).into(), name));
    }
    let options = SpawnOptions { stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(), ..Default::default() };
    let child = spawn("tar", &["-cf", "-", "-C", &dirname(local_path), "--", &name], options)?;
    // `--`: a bundle name with a leading dash is not an option. tar ends its output normally after skipping a file it cannot read: only its exit code completes the archive.
    let archive = PassThrough::new();
    let fail = {
        let (archive, name) = (archive.clone(), name.clone());
        Rc::new(move |reason: &str| archive.destroy_with(unavailable(format!("Packing {name} failed: {}", str16::head(reason, 300)))))
    };
    let stderr = Rc::new(RefCell::new(String::new()));
    let said = stderr.clone();
    child.stderr().on_text(move |chunk| {
        if said.borrow().len() < 1000 {
            said.borrow_mut().push_str(chunk);
        }
    });
    child.stdout().pipe_no_end(&archive);
    let failed = fail.clone();
    child.once_error(move |error| failed(error.message()));
    let packed = archive.clone();
    child.once_close(move |code, _| {
        if code == Some(0) {
            return packed.end();
        }
        let said = stderr.borrow();
        match str16::trim(&said).split('\n').next().filter(|line| !line.is_empty()) {
            Some(line) => fail(line),
            None => fail(&format!("tar exited with code {}", code.map_or_else(|| "null".to_owned(), |code| code.to_string()))),
        }
    });
    archive.once_close(move || {
        child.kill(SIGTERM);
    });
    Ok((archive.into(), format!("{name}.tar")))
}

#[async_trait(?Send)]
impl DeviceActionExecutor for Executor {
    async fn execute(&self, ctx: &DeviceActionContext, input: &DeviceActionInput, signal: &AbortSignal) -> rt::Result<DeviceActionResult> {
        let state = self.state_of(&ctx.lease);
        let outcome = match ctx.host.perform_action(&ctx.lease, input, signal).await? {
            Some(own) => own,
            None => {
                let sizing = Cell::new(false);
                let ran = self.run_action(ctx, input, signal, &sizing).await;
                ran.map_err(|error| if sizing.get() { with_refs_expired(error) } else { error })?
            }
        };
        if let Some(refs) = &outcome.refs {
            state.refs.replace(refs.clone());
        }
        Ok(to_action_result(input, outcome))
    }

    async fn install(&self, ctx: &DeviceActionContext, local_path: &str, signal: &AbortSignal) -> rt::Result<DeviceInstallResult> {
        let DeviceActionContext { lease, host } = ctx;
        let android = platform_of(lease) == DevicePlatform::Android;
        let extensions = if android { ANDROID_BUILD_EXTENSIONS } else { IOS_BUILD_EXTENSIONS };
        if !extensions.contains(&extname(local_path).to_lowercase().as_str()) {
            return Err(invalid(if android {
                "Android installs an .apk build."
            } else {
                "iOS simulators install a simulator .app (or an .ipa / zipped .app): device builds will not run."
            }));
        }
        let (stream, name) = build_stream(local_path).await?;
        // It may fail before the host reads it: the upload reports it, not an unhandled `error` event.
        stream.on_error(|_| {});
        let uploaded = match host.upload_file(stream.clone(), &name, Some(signal)).await {
            Ok(uploaded) => uploaded.path,
            Err(error) => {
                let packing = stream.errored().filter(is_device_error);
                stream.destroy();
                return Err(if let Some(packing) = packing {
                    packing
                } else if is_device_error(&error) {
                    error
                } else {
                    unavailable(format!("Sending {} to the device host failed. Try again.", basename(local_path)))
                });
            }
        };
        if host.can_install_app() {
            return host.install_app(lease, &uploaded, signal).await;
        }
        let data = self.call(ctx, "install", &[uploaded], signal, &CallOptions::timeout(INSTALL_TIMEOUT_MS)).await?;
        let app_id = app_id_of(&data);
        let summary = match &app_id {
            Some(app_id) => format!("Installed {app_id}. Open it with device_action {{action:\"open_app\",app:\"{app_id}\"}}."),
            None => format!("Installed {}.", basename(local_path)),
        };
        Ok(DeviceInstallResult { app_id, summary })
    }

    async fn launch(&self, ctx: &DeviceActionContext, app: &str, signal: &AbortSignal) -> rt::Result<()> {
        let state = self.state_of(&ctx.lease);
        if ctx.host.perform_action(&ctx.lease, &app_action(DeviceActionKind::OpenApp, app), signal).await?.is_some() {
            state.expire_refs();
            return Ok(());
        }
        self.call(ctx, "open", &strings([app]), signal, &CallOptions::timeout(OPEN_TIMEOUT_MS)).await?;
        state.opened();
        Ok(())
    }

    fn can_restart_app(&self) -> bool {
        true
    }

    async fn restart_app(&self, ctx: &DeviceActionContext, signal: &AbortSignal) -> rt::Result<DeviceRestartedApp> {
        let lease = &ctx.lease;
        let Some(device_id) = lease.device_id.as_deref() else { return Err(unavailable("The device is still starting.")) };
        let state = self.state_of(lease);
        let appstate = CallOptions::timeout(30_000);
        let open = CallOptions::timeout(OPEN_TIMEOUT_MS);
        let own = ctx.host.front_app(lease, signal).await?;
        let itself = own.is_some();
        let (app, home) = if let Some(front) = own {
            (Some(front).filter(|front| !front.is_empty()), Some(SPRINGBOARD.to_owned()))
        } else if platform_of(lease) == DevicePlatform::Ios {
            // `appstate` answers per session: binding the session to the app in front first makes it the foreground's.
            let opened = self.raw(ctx, "open", &strings(["--foreground"]), signal, &open).await?;
            state.opened();
            let app = match app_id_of(&opened) {
                Some(app) => Some(app),
                None => app_id_of(&self.raw(ctx, "appstate", &[], signal, &appstate).await?),
            };
            (app, Some(SPRINGBOARD.to_owned()))
        } else {
            let app = app_id_of(&self.call(ctx, "appstate", &[], signal, &appstate).await?);
            let resolve = ["shell", "cmd", "package", "resolve-activity", "--brief", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.HOME"];
            let args: Vec<String> = ["-s", device_id].into_iter().chain(resolve).map(str::to_owned).collect();
            let options = DeviceRunOptions { signal: Some(signal.clone()), timeout_ms: Some(HOST_TIMEOUT_MS) };
            let resolved = ctx.host.run(DeviceHostTool::Adb, &args, options).await.ok().filter(|resolved| resolved.exit_code == 0);
            (app, resolved.and_then(|resolved| home_package_of(&resolved.stdout)))
        };
        let is_home = |app: &String| match &home {
            Some(home) => app == home,
            None => rt::re!("launcher", "i").test(app),
        };
        let app = app.filter(|app| !is_home(app)).ok_or_else(|| invalid("No app is open: the home screen is in front."))?;
        if itself {
            ctx.host.perform_action(lease, &app_action(DeviceActionKind::CloseApp, &app), signal).await?;
            ctx.host.perform_action(lease, &app_action(DeviceActionKind::OpenApp, &app), signal).await?;
            state.expire_refs();
        } else {
            self.call(ctx, "open", &strings([&app, "--relaunch"]), signal, &open).await?;
            state.opened();
        }
        Ok(DeviceRestartedApp { app_id: app })
    }

    async fn end(&self, ctx: &DeviceActionContext) {
        let used = self.states.borrow_mut().shift_remove(&ctx.lease.id).is_some_and(|state| state.agent_device.get());
        if !used || ctx.lease.device_id.is_none() {
            return;
        }
        let options = AgentDeviceRunOptions { signal: AbortSignal::timeout(END_TIMEOUT_MS), timeout_ms: Some(END_TIMEOUT_MS), ..Default::default() };
        if let Err(error) = self.deps.agent_device.run(ctx, "close", &[], options).await {
            self.deps.logger.warn(&format!("[devices] ending the agent-device session of {} failed {}", ctx.lease.id, error.message()));
        }
    }
}

/// The executor over agent-device and the hosts' own tools; it keeps each lease's refs and session state.
pub fn create_device_action_executor(deps: DeviceActionExecutorDeps) -> Rc<dyn DeviceActionExecutor> {
    Rc::new(Executor { deps, states: RefCell::default() })
}
