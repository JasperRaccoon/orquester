//! Port of apps/daemon/src/desktops/x11/xtest.ts
//!
//! XTEST extension (2.2) subset: GetVersion and FakeInput, the automation engine's only way to press keys and buttons and
//! move the pointer.

use super::protocol::ExtensionVersion;

pub const XTEST_EXTENSION_NAME: &str = "XTEST";

/// FakeInput event types (the core event codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FakeEventType {
    KeyPress = 2,
    KeyRelease = 3,
    ButtonPress = 4,
    ButtonRelease = 5,
    MotionNotify = 6,
}
impl FakeEventType {
    /// The core event code.
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// GetVersion; `client` is the version this client speaks, major and minor (default 2.2).
pub fn encode_x_test_get_version(major_opcode: u8, client: Option<(u8, u16)>) -> Vec<u8> {
    let _ = (major_opcode, client);
    todo!()
}

/// The server's version, from a framed (at least 32-byte) reply.
pub fn decode_x_test_get_version_reply(reply: &[u8]) -> ExtensionVersion {
    let _ = reply;
    todo!()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FakeInput {
    pub r#type: FakeEventType,
    /// The keycode or button; for MotionNotify 0 (absolute) or 1 (relative).
    pub detail: u8,
    /// MotionNotify: the root window (0: the pointer's screen) and position.
    pub root: Option<u32>,
    pub x: Option<i64>,
    pub y: Option<i64>,
}
impl FakeInput {
    /// A key or button event: no root and no position.
    pub const fn new(r#type: FakeEventType, detail: u8) -> Self {
        Self { r#type, detail, root: None, x: None, y: None }
    }
    /// An absolute pointer motion on `root`.
    pub const fn motion(root: u32, x: i64, y: i64) -> Self {
        Self { r#type: FakeEventType::MotionNotify, detail: 0, root: Some(root), x: Some(x), y: Some(y) }
    }
}

/// FakeInput on the core devices, with no delay (time CurrentTime). A position outside the 16-bit range is Node's `RangeError`.
pub fn encode_x_test_fake_input(major_opcode: u8, input: &FakeInput) -> rt::Result<Vec<u8>> {
    let _ = (major_opcode, input);
    todo!()
}
