//! Port of apps/daemon/src/desktops/action-request.ts
//!
//! `POST desktop_routes::actions` bodies: a [`DesktopActionRequest`] checked field by field; each action takes only its own fields
//! (as `control_desktop` does), every number in its range. What needs the display (bounds, a screenshot's size) is checked when the
//! action runs.
use super::errors::DesktopError;
use orq_api_5::api_pkg::{
    DESKTOP_ACTION_KINDS, DESKTOP_CLIPBOARD_MAX_BYTES, DESKTOP_IDLE_MAX_MS, DESKTOP_IDLE_MIN_MS, DESKTOP_SCREENSHOT_MAX_MAX, DESKTOP_SCREENSHOT_MIN_MAX,
    DESKTOP_TYPE_MAX_CHARS, DESKTOP_WAIT_MAX_TIMEOUT_MS, DesktopActionKind, DesktopActionRequest, DesktopWaitFor, is_read_only_desktop_action,
};
use rt::re;
use serde_json::{Map, Value};
use zod::{Schema, Val, z};

const DESKTOP_INVALID_ARGUMENT_CODE: &str = "INVALID_ARGUMENT";

const MAX_LABEL_CHARS: i64 = 80;
const MAX_KEYS_CHARS: i64 = 200;
/// No display is larger (the record schema's bound); coordinates beyond it are nonsense.
const MAX_COORDINATE: i64 = 16_384;

fn single_line(value: &Val) -> bool {
    !value.str().chars().any(|c| matches!(c, '\0'..='\x1f' | '\x7f' | '\u{2028}' | '\u{2029}'))
}

fn label() -> Schema {
    z::string().trim().min(1).max(MAX_LABEL_CHARS).refine(single_line, "must be a single line")
}
fn coordinate() -> Schema {
    z::number().finite().min(0).max(MAX_COORDINATE)
}
fn pixel() -> Schema {
    z::number().int().min(0).max(MAX_COORDINATE)
}
fn integer(min: i64, max: i64) -> Schema {
    z::number().int().min(min).max(max)
}

zod::schema! {
    static REQUEST_SCHEMA = z::object([
        ("action", z::enum_(DESKTOP_ACTION_KINDS.iter().map(|kind| kind.as_str()))),
        ("actor", z::discriminated_union("kind", [
            z::object([("kind", z::literal("chat")), ("threadId", z::string().min(1).max(200)), ("label", label())]).strict(),
            z::object([("kind", z::literal("external")), ("label", label())]).strict(),
        ])),
        ("x", coordinate().optional()),
        ("y", coordinate().optional()),
        ("screenshotId", z::string().regex(re!(r"^[A-Za-z0-9_-]{1,64}$")).message("is not a screenshot id").optional()),
        ("button", z::enum_(["left", "middle", "right"]).optional()),
        ("count", integer(1, 3).optional()),
        ("modifiers", z::array(z::enum_(["ctrl", "shift", "alt", "super"])).max(4).optional()),
        ("toX", coordinate().optional()),
        ("toY", coordinate().optional()),
        ("direction", z::enum_(["up", "down", "left", "right"]).optional()),
        ("amount", integer(1, 50).optional()),
        ("keys", z::string().min(1).max(MAX_KEYS_CHARS).refine(single_line, "must be a single line").optional()),
        ("repeat", integer(1, 20).optional()),
        ("text", z::string().optional()),
        ("region", z::object([("x", pixel()), ("y", pixel()), ("width", pixel().min(1)), ("height", pixel().min(1))]).strict().optional()),
        ("windowId", z::string().regex(re!(r"^0x[0-9a-f]{1,8}$", "i")).message("is not a window id (0x… hex)").optional()),
        ("maxSize", integer(DESKTOP_SCREENSHOT_MIN_MAX, DESKTOP_SCREENSHOT_MAX_MAX).optional()),
        ("for", z::enum_(["idle", "change"]).optional()),
        ("idleMs", integer(DESKTOP_IDLE_MIN_MS, DESKTOP_IDLE_MAX_MS).optional()),
        ("since", z::number().int().min(0).optional()),
        ("timeoutMs", integer(1, DESKTOP_WAIT_MAX_TIMEOUT_MS).optional()),
        ("screenshot", z::boolean().optional()),
    ])
    .strict();
}

/// The fields one action takes (wire names); anything else given is refused.
struct ActionFields {
    required: &'static [&'static str],
    allowed: &'static [&'static str],
}

/// `ACTION_FIELDS[kind]`. `screenshot` and `maxSize` on an input action: the screen once it settled.
fn action_fields(kind: DesktopActionKind) -> ActionFields {
    let (required, allowed): (&[&str], &[&str]) = match kind {
        DesktopActionKind::Screenshot => (&[], &["region", "windowId", "maxSize"]),
        DesktopActionKind::Wait => (&[], &["for", "idleMs", "since", "region", "timeoutMs"]),
        DesktopActionKind::Move => (&["x", "y"], &["screenshotId", "screenshot", "maxSize"]),
        DesktopActionKind::Click => (&[], &["x", "y", "screenshotId", "button", "count", "modifiers", "screenshot", "maxSize"]),
        DesktopActionKind::MouseDown | DesktopActionKind::MouseUp => (&[], &["x", "y", "screenshotId", "button", "screenshot", "maxSize"]),
        DesktopActionKind::Drag => (&["x", "y", "toX", "toY"], &["screenshotId", "button", "modifiers", "screenshot", "maxSize"]),
        DesktopActionKind::Scroll => (&["direction"], &["x", "y", "screenshotId", "amount", "modifiers", "screenshot", "maxSize"]),
        DesktopActionKind::Key => (&["keys"], &["repeat", "screenshot", "maxSize"]),
        DesktopActionKind::Type => (&["text"], &["screenshot", "maxSize"]),
        DesktopActionKind::ClipboardGet => (&[], &[]),
        DesktopActionKind::ClipboardSet => (&["text"], &[]),
    };
    ActionFields { required, allowed }
}

pub(super) fn invalid(message: impl Into<String>) -> rt::Error {
    DesktopError::new(400, DESKTOP_INVALID_ARGUMENT_CODE, message).into()
}

/// The validated body as the struct. A whole number may be written as a float (`2.0`, or a `since` past `i64`): the integer fields
/// read it saturated.
fn typed(mut request: Map<String, Value>) -> rt::Result<DesktopActionRequest> {
    for key in ["count", "amount", "repeat", "maxSize", "idleMs", "since", "timeoutMs"] {
        if let Some(value) = request.get_mut(key)
            && let Some(number) = value.as_f64().filter(|_| value.as_i64().is_none())
        {
            *value = Value::from(number as i64);
        }
    }
    Ok(serde_json::from_value(Value::Object(request))?)
}

/// A body (`null`: none) as a valid request, or a 400 `INVALID_ARGUMENT` [`DesktopError`](super::errors::DesktopError) naming the
/// first problem.
pub fn parse_desktop_action_request(body: &Value) -> rt::Result<DesktopActionRequest> {
    let empty = Value::Object(Map::new());
    let parsed = REQUEST_SCHEMA.safe_parse(if body.is_null() { &empty } else { body }).map_err(|error| {
        let Some(issue) = error.issues.first() else { return invalid("") };
        let path: Vec<String> = issue.path.iter().map(ToString::to_string).collect();
        invalid(if path.is_empty() { issue.message.clone() } else { format!("{}: {}", path.join("."), issue.message) })
    })?;
    let Value::Object(fields_given) = parsed else { return Err(invalid("")) };
    let given = |key: &str| fields_given.contains_key(key);
    let request = typed(fields_given.clone())?;
    let action = request.action;
    let fields = action_fields(action);
    for key in fields.required {
        if !given(key) {
            return Err(invalid(format!("{action} needs {key}.")));
        }
    }
    for key in fields_given.keys().map(String::as_str) {
        if key != "action" && key != "actor" && !fields.required.contains(&key) && !fields.allowed.contains(&key) {
            return Err(invalid(format!("{action} takes no {key}.")));
        }
    }
    if given("x") != given("y") {
        return Err(invalid("x and y go together."));
    }
    if given("screenshotId") && !given("x") {
        return Err(invalid("screenshotId names the space of x and y: pass them too."));
    }
    if given("region") && given("windowId") {
        return Err(invalid("Pass region or windowId, not both."));
    }
    if !is_read_only_desktop_action(action) && given("maxSize") && request.screenshot != Some(true) {
        return Err(invalid("maxSize goes with screenshot: true."));
    }
    if action == DesktopActionKind::Wait {
        let kind = request.r#for.unwrap_or(DesktopWaitFor::Idle);
        if kind == DesktopWaitFor::Idle && given("since") {
            return Err(invalid("since goes with for: \"change\"."));
        }
        if kind == DesktopWaitFor::Change && given("idleMs") {
            return Err(invalid("idleMs goes with for: \"idle\"."));
        }
    }
    let text = request.text.as_deref().unwrap_or("");
    if action == DesktopActionKind::Type {
        if text.is_empty() {
            return Err(invalid("type needs some text."));
        }
        if text.chars().count() > DESKTOP_TYPE_MAX_CHARS {
            return Err(invalid(format!("text is longer than {DESKTOP_TYPE_MAX_CHARS} characters.")));
        }
        // \n types Return and \t Tab; no other control character has a key.
        if text.chars().any(|c| matches!(c, '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f')) {
            return Err(invalid("text may hold no control characters but newlines and tabs."));
        }
    }
    if action == DesktopActionKind::ClipboardSet && text.len() > DESKTOP_CLIPBOARD_MAX_BYTES {
        return Err(invalid(format!("text is larger than {DESKTOP_CLIPBOARD_MAX_BYTES} bytes.")));
    }
    Ok(request)
}
