//! Port of apps/daemon/src/desktops/action-request.ts
//!
//! `POST desktop_routes::actions` bodies: a [`DesktopActionRequest`] checked field by field; each action takes only its own fields
//! (as `control_desktop` does), every number in its range. What needs the display (bounds, a screenshot's size) is checked when the
//! action runs.
use orq_api_5::api_pkg::{DesktopActionKind, DesktopActionRequest};
use serde_json::Value;

pub const DESKTOP_INVALID_ARGUMENT_CODE: &str = "INVALID_ARGUMENT";

const MAX_LABEL_CHARS: i64 = 80;
const MAX_KEYS_CHARS: i64 = 200;
/// No display is larger (the record schema's bound); coordinates beyond it are nonsense.
const MAX_COORDINATE: i64 = 16_384;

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

/// A body (`null`: none) as a valid request, or a 400 `INVALID_ARGUMENT` [`DesktopError`](super::errors::DesktopError) naming the
/// first problem.
pub fn parse_desktop_action_request(body: &Value) -> rt::Result<DesktopActionRequest> {
    todo!()
}
