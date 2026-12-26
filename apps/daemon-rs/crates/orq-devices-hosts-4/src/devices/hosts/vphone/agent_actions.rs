//! Port of apps/daemon/src/devices/hosts/vphone/agent-actions.ts: `device_action` on a vphone research VM (`DeviceHost::perform_action`),
//! mapped onto vphoned RPCs (`Skills/vphone-guest-control/references/rpc-methods.md` in vphone-cli; coordinates are screen points):
//!
//! | action | vphoned |
//! |---|---|
//! | snapshot | `ui.tree` → `@eN [role] "label"` lines, refs kept per lease |
//! | tap / long_press | ref: `ui.tap_element {identifier}` when the id is unique, else `input.tap` at the frame's center; x/y: `input.tap` / `input.long_press` |
//! | fill / type | tap the ref, then `input.type`; `input.type` |
//! | press | `input.button` (home, power, volume-up/-down), `input.key return` |
//! | swipe / scroll | `input.swipe {x1,y1,x2,y2}` |
//! | open_app / close_app / open_url | `apps.launch` / `apps.terminate` / `apps.open_url` |
//! | screenshot / logs / wait / location | `screen.screenshot` / `logs.syslog` / `ui.wait` / `location.set` |
//!
//! `rotate`, `appearance` and `permissions` have no safe vphoned equivalent and are refused with a clear error. No **force** method is ever
//! called (the client refuses them too).
use super::guest_client::VphoneCallOptions;
use super::snapshot::{VphoneSnapshot, VphoneUiElement, frame_center, parse_ui_tree, render_snapshot};
use async_trait::async_trait;
use orq_api_5::api_pkg::{DEVICE_LOGS_MAX_SECONDS, DEVICE_WAIT_MAX_MS, DeviceActionKind, DeviceDirection, DevicePoint, DevicePressKey, DeviceScreen};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::{DeviceActionImage, DeviceActionOutcome, DeviceActionRequest, DeviceImageMimeType};
use rt::abort::AbortSignal;
use rt::json::{self, Map, Value, number};
use rt::{Error, num, str16};
use std::rc::Rc;

/// A screen's size in points (portrait).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VphoneScreenSize {
    pub width: f64,
    pub height: f64,
}
impl From<&DeviceScreen> for VphoneScreenSize {
    fn from(screen: &DeviceScreen) -> Self {
        Self { width: screen.width, height: screen.height }
    }
}

/// What an action needs from the VM and its lease.
#[async_trait(?Send)]
pub trait VphoneActionTarget {
    async fn call(&self, method: &str, params: Map<String, Value>, options: VphoneCallOptions) -> rt::Result<Map<String, Value>>;
    /// The screen in points (portrait), when known.
    fn screen(&self) -> Option<VphoneScreenSize>;
    /// The lease's last snapshot.
    fn snapshot(&self) -> Option<Rc<VphoneSnapshot>>;
    fn set_snapshot(&self, snapshot: Rc<VphoneSnapshot>);
}

const SNAPSHOT_MAX_ELEMENTS: i64 = 400;
const LOG_MAX_LINES: i64 = 300;
/// UTF-16 units.
const LOG_TEXT_MAX: usize = 40_000;
/// A screen size to aim directional swipes at when the VM did not report one.
const FALLBACK_SCREEN: VphoneScreenSize = VphoneScreenSize { width: 402.0, height: 874.0 };

/// How a key is pressed.
struct Press {
    method: &'static str,
    name: &'static str,
    twice: bool,
}
const fn press_of(key: DevicePressKey) -> Option<Press> {
    let (method, name, twice) = match key {
        DevicePressKey::Home => ("input.button", "home", false),
        DevicePressKey::Lock => ("input.button", "power", false),
        DevicePressKey::VolumeUp => ("input.button", "volume-up", false),
        DevicePressKey::VolumeDown => ("input.button", "volume-down", false),
        DevicePressKey::Enter => ("input.key", "return", false),
        // iPhones without a Home button open the switcher with a double Home press too.
        DevicePressKey::AppSwitch => ("input.button", "home", true),
        DevicePressKey::Back => return None,
    };
    Some(Press { method, name, twice })
}

/// Run one validated action.
pub async fn perform_vphone_action(target: &dyn VphoneActionTarget, action: &DeviceActionRequest, signal: &AbortSignal) -> rt::Result<DeviceActionOutcome> {
    let vm = &Vm { target, signal };
    let text = action.text.as_deref().unwrap_or_default();
    Ok(match action.action {
        DeviceActionKind::Snapshot => {
            let result = vm.call("ui.tree", params([("max_elements", SNAPSHOT_MAX_ELEMENTS.into())]), 20_000).await?;
            let snapshot = render_snapshot(&parse_ui_tree(&result), result.get("truncated") == Some(&Value::Bool(true)));
            let count = snapshot.refs.len();
            let outcome = DeviceActionOutcome {
                text: Some(snapshot.text.clone()),
                refs: Some(snapshot.refs.clone()),
                summary: Some(format!("Snapshot: {count} element{}", if count == 1 { "" } else { "s" })),
                ..Default::default()
            };
            target.set_snapshot(Rc::new(snapshot));
            outcome
        }
        DeviceActionKind::Tap => tap(vm, action).await?,
        DeviceActionKind::Fill => {
            let outcome = tap(vm, action).await?;
            vm.call("input.type", params([("text", text.into())]), typing_timeout(text)).await?;
            let summary = format!("Filled {} with {} characters", outcome.target.as_deref().unwrap_or("the field"), str16::len(text));
            DeviceActionOutcome { summary: Some(summary), ..outcome }
        }
        DeviceActionKind::LongPress => {
            let (point, label) = match &action.ref_ {
                Some(ref_) => {
                    let (point, label) = resolve_ref(target, ref_)?;
                    (point, Some(label))
                }
                None => (point_of(action), None),
            };
            let seconds = (action.duration_ms.unwrap_or(1000) as f64 / 1000.0).clamp(0.1, 10.0);
            vm.call("input.long_press", params([("x", number(point.x)), ("y", number(point.y)), ("seconds", number(seconds))]), 30_000).await?;
            let summary = format!("Long-pressed {}", label.clone().unwrap_or_else(|| shown(point)));
            DeviceActionOutcome { point: Some(point), target: label, summary: Some(summary), ..Default::default() }
        }
        DeviceActionKind::Type => {
            vm.call("input.type", params([("text", text.into())]), typing_timeout(text)).await?;
            done(format!("Typed {} characters", str16::len(text)))
        }
        DeviceActionKind::Press => {
            let Some((key, press)) = action.key.and_then(|key| Some((key, press_of(key)?))) else {
                return Err(invalid("iPhones have no Back button: tap the app's own back control, or swipe right from the left edge."));
            };
            vm.call(press.method, params([("name", press.name.into())]), None).await?;
            if press.twice {
                vm.call(press.method, params([("name", press.name.into())]), None).await?;
            }
            done(format!("Pressed {}", key.as_str().replacen('_', " ", 1)))
        }
        DeviceActionKind::Swipe | DeviceActionKind::Scroll => {
            let scroll = action.action == DeviceActionKind::Scroll;
            let (from, to) = match (action.from, action.to) {
                (Some(from), Some(to)) if !scroll => (from, to),
                _ => {
                    let direction = action.direction.ok_or_else(|| Error::type_error("A swipe needs a direction, or from and to."))?;
                    directional(target, direction, scroll)
                }
            };
            let points = [("x1", number(from.x)), ("y1", number(from.y)), ("x2", number(to.x)), ("y2", number(to.y)), ("seconds", number(0.3))];
            vm.call("input.swipe", params(points), 30_000).await?;
            let direction = action.direction.map(|direction| direction.as_str());
            let summary = match (scroll, direction) {
                (true, direction) => format!("Scrolled {}", direction.unwrap_or("undefined")),
                (false, Some(direction)) => format!("Swiped {direction}"),
                (false, None) => "Swiped".to_owned(),
            };
            DeviceActionOutcome { from: Some(from), to: Some(to), summary: Some(summary), ..Default::default() }
        }
        DeviceActionKind::OpenApp => {
            let result = vm.call("apps.launch", optional("bundle_id", action.app.as_deref()), 60_000).await?;
            let app = action.app.as_deref().unwrap_or("undefined");
            let verified = result.get("frontmost_verified") != Some(&Value::Bool(false));
            let text = (!verified).then(|| format!("{app} started, but iOS did not confirm it is in front. Take a screenshot to check."));
            DeviceActionOutcome { text, ..done(format!("Opened {app}")) }
        }
        DeviceActionKind::CloseApp => {
            vm.call("apps.terminate", optional("bundle_id", action.app.as_deref()), None).await?;
            done(format!("Closed {}", action.app.as_deref().unwrap_or("undefined")))
        }
        DeviceActionKind::OpenUrl => {
            vm.call("apps.open_url", optional("url", action.url.as_deref()), 60_000).await?;
            done(format!("Opened {}", action.url.as_deref().unwrap_or("undefined")))
        }
        DeviceActionKind::Screenshot => {
            let result = vm.call("screen.screenshot", Map::new(), 60_000).await?;
            let data = result.get("data").and_then(Value::as_str).map(rt::base64::decode);
            let Some(data) = data.filter(|data| data.len() >= 3 && data.starts_with(&[0xff, 0xd8])) else {
                return Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, "The research iPhone sent no usable screenshot. Try again.").into());
            };
            let size = |key: &str| result.get(key).and_then(json::num).unwrap_or(0.0);
            let image = DeviceActionImage { mime_type: DeviceImageMimeType::Jpeg, data: data.into(), width: size("width") as i64, height: size("height") as i64 };
            DeviceActionOutcome { image: Some(image), ..done("Took a screenshot".to_owned()) }
        }
        DeviceActionKind::Logs => {
            let seconds = action.seconds.unwrap_or(5).clamp(1, DEVICE_LOGS_MAX_SECONDS);
            let result = vm.call("logs.syslog", params([("seconds", seconds.into()), ("max_lines", LOG_MAX_LINES.into())]), (seconds + 30) * 1000).await?;
            let text = log_text(&result);
            let text = if text.is_empty() { "(no log lines)".to_owned() } else { text };
            DeviceActionOutcome { text: Some(text), ..done(format!("Read {seconds} s of logs")) }
        }
        DeviceActionKind::Wait => {
            let timeout_ms = action.timeout_ms.unwrap_or(10_000).clamp(100, DEVICE_WAIT_MAX_MS);
            let mut wait = match &action.ref_ {
                Some(ref_) => selector_of(&element_of(target, ref_)?)?,
                None => optional("text", action.text.as_deref()),
            };
            wait.insert("timeout".to_owned(), number(timeout_ms as f64 / 1000.0));
            vm.call("ui.wait", wait, timeout_ms + 15_000).await?;
            let shown = action.ref_.clone().or_else(|| action.text.as_deref().map(json::quote));
            done(format!("Waited for {}", shown.as_deref().unwrap_or("undefined")))
        }
        DeviceActionKind::Location => {
            let mut position = Map::new();
            for (key, value) in [("latitude", action.lat), ("longitude", action.lon)] {
                if let Some(value) = value {
                    position.insert(key.to_owned(), number(value));
                }
            }
            vm.call("location.set", position, None).await?;
            let text = |value: Option<f64>| value.map_or_else(|| "undefined".to_owned(), num::to_string);
            done(format!("Set the location to {}, {}", text(action.lat), text(action.lon)))
        }
        kind @ (DeviceActionKind::Rotate | DeviceActionKind::Appearance | DeviceActionKind::Permissions) => {
            return Err(invalid(format!("{kind} is not available on research iPhones (vphone). Change it in the iPhone's Settings app instead.")));
        }
    })
}

/// The VM an action runs on, and what cancels it.
struct Vm<'a> {
    target: &'a dyn VphoneActionTarget,
    signal: &'a AbortSignal,
}
impl Vm<'_> {
    async fn call(&self, method: &str, params: Map<String, Value>, timeout_ms: impl Into<Option<i64>>) -> rt::Result<Map<String, Value>> {
        self.target.call(method, params, VphoneCallOptions { signal: Some(self.signal.clone()), timeout_ms: timeout_ms.into() }).await
    }
}

fn params<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}
/// `{ [key]: value }`, without the key when there is no value.
fn optional(key: &str, value: Option<&str>) -> Map<String, Value> {
    value.into_iter().map(|value| (key.to_owned(), value.into())).collect()
}
fn done(summary: String) -> DeviceActionOutcome {
    DeviceActionOutcome { summary: Some(summary), ..Default::default() }
}
fn invalid(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::InvalidArgument, message).into()
}
fn shown(point: DevicePoint) -> String {
    format!("({}, {})", num::to_string(point.x), num::to_string(point.y))
}

async fn tap(vm: &Vm<'_>, action: &DeviceActionRequest) -> rt::Result<DeviceActionOutcome> {
    let at = |point: DevicePoint| params([("x", number(point.x)), ("y", number(point.y))]);
    let Some(ref_) = &action.ref_ else {
        let point = point_of(action);
        vm.call("input.tap", at(point), None).await?;
        return Ok(DeviceActionOutcome { point: Some(point), ..done(format!("Tapped {}", shown(point))) });
    };
    let element = element_of(vm.target, ref_)?;
    let (point, label) = resolve_ref(vm.target, ref_)?;
    let same = |snapshot: Rc<VphoneSnapshot>| snapshot.elements.values().filter(|entry| entry.identifier.contains(&element.identifier)).count();
    let unique = !element.identifier.is_empty() && vm.target.snapshot().map(same) == Some(1);
    if unique {
        vm.call("ui.tap_element", params([("identifier", element.identifier.as_str().into())]), 20_000).await?;
    } else {
        vm.call("input.tap", at(point), None).await?;
    }
    let summary = format!("Tapped {label}");
    Ok(DeviceActionOutcome { point: Some(point), target: Some(label), ..done(summary) })
}

/// `input.type` sends one key per 30 ms by default.
fn typing_timeout(text: &str) -> i64 {
    30_000 + str16::len(text) as i64 * 60
}

fn point_of(action: &DeviceActionRequest) -> DevicePoint {
    DevicePoint { x: action.x.unwrap_or(f64::NAN), y: action.y.unwrap_or(f64::NAN) }
}

fn ref_name(ref_: &str) -> String {
    if ref_.starts_with('@') { ref_.to_owned() } else { format!("@{ref_}") }
}

fn element_of(target: &dyn VphoneActionTarget, ref_: &str) -> rt::Result<VphoneUiElement> {
    let id = ref_.strip_prefix('@').unwrap_or(ref_);
    let element = target.snapshot().and_then(|snapshot| snapshot.elements.get(id).cloned());
    element.ok_or_else(|| invalid(format!("There is no {} in the last snapshot. Take a new snapshot first.", ref_name(ref_))))
}

fn resolve_ref(target: &dyn VphoneActionTarget, ref_: &str) -> rt::Result<(DevicePoint, String)> {
    let element = element_of(target, ref_)?;
    let name = ref_name(ref_);
    Ok((frame_center(&element.frame), if element.label.is_empty() { name } else { format!("{name} {}", element.label) }))
}

fn selector_of(element: &VphoneUiElement) -> rt::Result<Map<String, Value>> {
    if !element.identifier.is_empty() {
        return Ok(params([("identifier", element.identifier.as_str().into())]));
    }
    if !element.label.is_empty() {
        return Ok(params([("text", element.label.as_str().into())]));
    }
    Err(invalid("That element has no label or identifier to wait for; wait for its text instead."))
}

fn directional(target: &dyn VphoneActionTarget, direction: DeviceDirection, scroll: bool) -> (DevicePoint, DevicePoint) {
    let screen = target.screen().unwrap_or(FALLBACK_SCREEN);
    let (cx, cy) = (num::round(screen.width / 2.0), num::round(screen.height / 2.0));
    let (dx, dy) = (num::round(screen.width * 0.3), num::round(screen.height * 0.3));
    let point = |x, y| DevicePoint { x, y };
    // A scroll moves the content: scrolling down drags the finger up.
    let finger = match direction {
        DeviceDirection::Up if scroll => DeviceDirection::Down,
        DeviceDirection::Down if scroll => DeviceDirection::Up,
        DeviceDirection::Left if scroll => DeviceDirection::Right,
        DeviceDirection::Right if scroll => DeviceDirection::Left,
        direction => direction,
    };
    match finger {
        DeviceDirection::Up => (point(cx, cy + dy), point(cx, cy - dy)),
        DeviceDirection::Down => (point(cx, cy - dy), point(cx, cy + dy)),
        DeviceDirection::Left => (point(cx + dx, cy), point(cx - dx, cy)),
        DeviceDirection::Right => (point(cx - dx, cy), point(cx + dx, cy)),
    }
}

/// The log lines of a `logs.syslog` result, whatever IcliKit named them.
fn log_text(result: &Map<String, Value>) -> String {
    let first_text = |record: &Map<String, Value>, keys: &[&str]| keys.iter().find_map(|key| record.get(*key)?.as_str()).map(str::to_owned);
    let line = |line: &Value| match line {
        Value::Object(record) => match first_text(record, &["message", "text", "line", "msg"]) {
            Some(message) => match record.get("process").and_then(Value::as_str) {
                Some(process) => format!("{process}: {message}"),
                None => message,
            },
            None => json::stringify(line),
        },
        Value::Array(_) => json::stringify(line),
        line => json::string(line),
    };
    let text = match ["lines", "logs", "entries", "messages"].iter().find_map(|key| result.get(*key)?.as_array()) {
        Some(lines) => lines.iter().map(line).collect::<Vec<_>>().join("\n"),
        None => first_text(result, &["output", "text", "log"]).unwrap_or_else(|| if result.is_empty() { String::new() } else { json::stringify(result) }),
    };
    let length = str16::len(&text);
    if length > LOG_TEXT_MAX { format!("{}\n(earlier lines cut)", str16::slice_from(&text, (length - LOG_TEXT_MAX) as i64)) } else { text }
}

#[cfg(test)]
#[path = "agent_actions_test.rs"]
mod agent_actions_test;
