//! Port of apps/daemon/src/desktops/x11/damage.ts
//!
//! DAMAGE extension (1.1) subset, and the XFIXES QueryVersion it needs first: the automation engine follows every change to
//! the screen through a RawRectangles damage on the root.

use super::protocol::{ExtensionVersion, extension_request, i16_at, longs, u8_at, u16_at, u32_at};
/// A rectangle of a [`DamageNotify`]; the same shape as a desktop rectangle.
pub use orq_api_5::api_pkg::DesktopRect as DamageRect;

pub const DAMAGE_EXTENSION_NAME: &str = "DAMAGE";
pub const XFIXES_EXTENSION_NAME: &str = "XFIXES";

const XFIXES_QUERY_VERSION: u8 = 0;
const DAMAGE_QUERY_VERSION: u8 = 0;
const DAMAGE_CREATE: u8 = 1;
const DAMAGE_DESTROY: u8 = 2;
const DAMAGE_SUBTRACT: u8 = 3;

/// DamageNotify is the extension's first event (`first_event + 0`).
pub const DAMAGE_NOTIFY: u8 = 0;

pub mod damage_report_level {
    pub const RAW_RECTANGLES: u8 = 0;
    pub const DELTA_RECTANGLES: u8 = 1;
    pub const BOUNDING_BOX: u8 = 2;
    pub const NON_EMPTY: u8 = 3;
}

fn query_version(major_opcode: u8, minor: u8, (client_major, client_minor): (u32, u32)) -> Vec<u8> {
    extension_request(major_opcode, minor, &longs(&[client_major, client_minor]))
}
fn decode_version(reply: &[u8]) -> ExtensionVersion {
    ExtensionVersion { major: u32_at(reply, 8), minor: u32_at(reply, 12) }
}

/// XFIXES QueryVersion: the server only enables DAMAGE's region handling for a client that has sent it. `client` is the version
/// this client speaks, major and minor (default 5.0).
pub fn encode_x_fixes_query_version(major_opcode: u8, client: Option<(u32, u32)>) -> Vec<u8> {
    query_version(major_opcode, XFIXES_QUERY_VERSION, client.unwrap_or((5, 0)))
}

/// The server's XFIXES version, from a framed (at least 32-byte) reply.
pub fn decode_x_fixes_query_version_reply(reply: &[u8]) -> ExtensionVersion {
    decode_version(reply)
}

/// DAMAGE QueryVersion; `client` is the version this client speaks, major and minor (default 1.1).
pub fn encode_damage_query_version(major_opcode: u8, client: Option<(u32, u32)>) -> Vec<u8> {
    query_version(major_opcode, DAMAGE_QUERY_VERSION, client.unwrap_or((1, 1)))
}

/// The server's DAMAGE version, from a framed (at least 32-byte) reply.
pub fn decode_damage_query_version_reply(reply: &[u8]) -> ExtensionVersion {
    decode_version(reply)
}

/// DamageCreate: a damage object `damage` following `drawable`, reporting at a [`damage_report_level`].
pub fn encode_damage_create(major_opcode: u8, damage: u32, drawable: u32, level: u8) -> Vec<u8> {
    let mut body = longs(&[damage, drawable]);
    body.extend([level, 0, 0, 0]);
    extension_request(major_opcode, DAMAGE_CREATE, &body)
}

/// DamageDestroy.
pub fn encode_damage_destroy(major_opcode: u8, damage: u32) -> Vec<u8> {
    extension_request(major_opcode, DAMAGE_DESTROY, &longs(&[damage]))
}

/// DamageSubtract; `repair` and `parts` `NONE` (0, the TS default) clear the whole damage region.
pub fn encode_damage_subtract(major_opcode: u8, damage: u32, repair: u32, parts: u32) -> Vec<u8> {
    extension_request(major_opcode, DAMAGE_SUBTRACT, &longs(&[damage, repair, parts]))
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

fn rect(buf: &[u8], offset: usize) -> DamageRect {
    DamageRect {
        x: i16_at(buf, offset),
        y: i16_at(buf, offset + 2),
        width: u16_at(buf, offset + 4).into(),
        height: u16_at(buf, offset + 6).into(),
    }
}

/// Decode a DamageNotify (a 32-byte event whose code is the extension's `first_event`).
pub fn decode_damage_notify(event: &[u8]) -> DamageNotify {
    let level = u8_at(event, 1);
    DamageNotify {
        level: level & 0x7f,
        more: level & 0x80 != 0,
        drawable: u32_at(event, 4),
        damage: u32_at(event, 8),
        timestamp: u32_at(event, 12),
        area: rect(event, 16),
        geometry: rect(event, 24),
    }
}
