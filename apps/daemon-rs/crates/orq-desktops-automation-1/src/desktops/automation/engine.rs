//! Port of apps/daemon/src/desktops/automation/engine.ts
//!
//! The desktop automation engine: one X11 client per running desktop, with its own connection and the desktop's authority, that
//!
//! - captures the screen (GetImage in bands, the raw pixels with the root visual's layout: the image workers convert them to RGB),
//! - follows every change through a RawRectangles DAMAGE on the root: each DamageNotify bumps the screen sequence and stamps the
//!   16×16 blocks it covers, so waits for "idle" and "change" run on events plus one deadline timer, never by polling; a wait's
//!   region is watched at that block granularity (damage in a block the region touches counts, live and from the grid alike),
//! - injects input with XTEST only, binding a keysym the keymap lacks to a spare keycode (kept in an LRU of 8, restored when evicted
//!   or on close), and releasing whatever an input call pressed even when it fails halfway,
//! - owns and reads the CLIPBOARD selection through an unmapped InputOnly helper window.
//!
//! Input and clipboard calls run one at a time; captures and waits run alongside them. An input call's signal stops it before its
//! turn or between its steps.
use super::keys::keysym;
use super::types::{DesktopAutomation, DesktopAutomationTarget};
use orq_api_5::api_pkg::DesktopModifier;
use orq_desktops_x11_1::desktops::x11::connection::MAX_SERVER_MESSAGE_BYTES;
use std::rc::Rc;

/// A GetImage band's pixel bytes: the reply (with its 32-byte header) stays within the connection's cap.
const CAPTURE_BAND_BYTES: i64 = MAX_SERVER_MESSAGE_BYTES - 32;
/// Damage grid block edge, in display pixels.
const BLOCK: i64 = 16;
/// Input events between sync barriers.
const SYNC_EVERY: i64 = 50;
const CLICK_INTERVAL_MS: i64 = 60;
const DRAG_STEPS: i64 = 10;
const DRAG_STEP_MS: i64 = 20;
/// The spare keycodes voxl binds keysyms it lacks onto (voxl `src/input.rs` `SAFE_SCRATCH`, 0.3.4). The engine binds its own outside
/// them while it can, so the two never rebind each other's keycode while a viewer types through voxl and an agent types here.
const VOXL_SCRATCH_KEYCODES: &[u8] = &[
    92, 109, 120, 126, 138, 147, 149, 153, 154, 155, 156, 157, 159, 161, 162, 165, 168, 170, 178, 183, 184, 185, 186, 203, 204, 205, 206, 207, 208, 210, 211,
    213, 219, 220, 221, 222, 223, 224, 226, 227, 228, 229, 230, 231, 234, 235, 244, 245, 246, 247, 248, 249, 250, 251, 253, 254, 255,
];
/// Keysyms bound to spare keycodes at once.
const TEMP_BINDINGS: usize = 8;
const CLIPBOARD_TIMEOUT_MS: i64 = 2_000;
/// `close()` gives up on a server that does not answer its clean-up and drops the connection.
const CLOSE_TIMEOUT_MS: i64 = 5_000;
const TRUE_COLOR: u8 = 4;
const DIRECT_COLOR: u8 = 5;

/// `MODIFIER_KEYSYMS[modifier]`.
fn modifier_keysyms(modifier: DesktopModifier) -> &'static [u32] {
    match modifier {
        DesktopModifier::Shift => &[keysym::SHIFT_L, keysym::SHIFT_R],
        DesktopModifier::Ctrl => &[keysym::CONTROL_L, keysym::CONTROL_R],
        DesktopModifier::Alt => &[keysym::ALT_L, keysym::ALT_R, keysym::META_L, keysym::META_R],
        DesktopModifier::Super => &[keysym::SUPER_L, keysym::SUPER_R],
    }
}

/// The atoms the engine interns, in request order.
const ATOM_NAMES: [&str; 7] = ["CLIPBOARD", "UTF8_STRING", "TARGETS", "TEXT", "INCR", "_ORQUESTER_SELECTION", "_ORQUESTER_TIMESTAMP"];

/// Open an engine on a target's display. As an `OpenDesktopAutomation`: `Rc::new(|target| Box::pin(open_desktop_automation(target)))`.
/// A `DesktopAutomationError` (`DESKTOP_NOT_RUNNING`) when the connection drops meanwhile; other failures pass through.
pub async fn open_desktop_automation(target: DesktopAutomationTarget) -> rt::Result<Rc<dyn DesktopAutomation>> {
    todo!()
}
