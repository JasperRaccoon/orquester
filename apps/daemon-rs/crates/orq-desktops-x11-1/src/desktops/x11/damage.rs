//! Port of apps/daemon/src/desktops/x11/damage.ts
//!
//! DAMAGE extension (1.1) subset, and the XFIXES QueryVersion it needs first: the automation engine follows every change to
//! the screen through a RawRectangles damage on the root.

use super::protocol::ExtensionVersion;
/// A rectangle of a [`DamageNotify`]; the same shape as a desktop rectangle.
pub use orq_api_5::api_pkg::DesktopRect as DamageRect;

pub const DAMAGE_EXTENSION_NAME: &str = "DAMAGE";
pub const XFIXES_EXTENSION_NAME: &str = "XFIXES";

/// DamageNotify is the extension's first event (`first_event + 0`).
pub const DAMAGE_NOTIFY: u8 = 0;

pub mod damage_report_level {
    pub const RAW_RECTANGLES: u8 = 0;
    pub const DELTA_RECTANGLES: u8 = 1;
    pub const BOUNDING_BOX: u8 = 2;
    pub const NON_EMPTY: u8 = 3;
}

/// XFIXES QueryVersion: the server only enables DAMAGE's region handling for a client that has sent it. `client` is the version
/// this client speaks, major and minor (default 5.0).
pub fn encode_x_fixes_query_version(major_opcode: u8, client: Option<(u32, u32)>) -> Vec<u8> {
    let _ = (major_opcode, client);
    todo!()
}

/// The server's XFIXES version, from a framed (at least 32-byte) reply.
pub fn decode_x_fixes_query_version_reply(reply: &[u8]) -> ExtensionVersion {
    let _ = reply;
    todo!()
}

/// DAMAGE QueryVersion; `client` is the version this client speaks, major and minor (default 1.1).
pub fn encode_damage_query_version(major_opcode: u8, client: Option<(u32, u32)>) -> Vec<u8> {
    let _ = (major_opcode, client);
    todo!()
}

/// The server's DAMAGE version, from a framed (at least 32-byte) reply.
pub fn decode_damage_query_version_reply(reply: &[u8]) -> ExtensionVersion {
    let _ = reply;
    todo!()
}

/// DamageCreate: a damage object `damage` following `drawable`, reporting at a [`damage_report_level`].
pub fn encode_damage_create(major_opcode: u8, damage: u32, drawable: u32, level: u8) -> Vec<u8> {
    let _ = (major_opcode, damage, drawable, level);
    todo!()
}

/// DamageDestroy.
pub fn encode_damage_destroy(major_opcode: u8, damage: u32) -> Vec<u8> {
    let _ = (major_opcode, damage);
    todo!()
}

/// DamageSubtract; `repair` and `parts` `NONE` (0, the TS default) clear the whole damage region.
pub fn encode_damage_subtract(major_opcode: u8, damage: u32, repair: u32, parts: u32) -> Vec<u8> {
    let _ = (major_opcode, damage, repair, parts);
    todo!()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageNotify {
    pub level: u8,
    /// More notifications for the same change follow.
    pub more: bool,
    pub drawable: u32,
    pub damage: u32,
    pub timestamp: u32,
    /// The damaged rectangle, relative to the drawable.
    pub area: DamageRect,
    /// The drawable's geometry.
    pub geometry: DamageRect,
}

/// Decode a DamageNotify (a 32-byte event whose code is the extension's `first_event`).
pub fn decode_damage_notify(event: &[u8]) -> DamageNotify {
    let _ = event;
    todo!()
}
