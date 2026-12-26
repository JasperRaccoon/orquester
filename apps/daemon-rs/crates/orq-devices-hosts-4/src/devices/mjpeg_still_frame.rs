//! Port of apps/daemon/src/devices/mjpeg-still-frame.ts
//!
//! Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): apps/server/src/device/mjpegStillFrame.ts
//!
//! Browsers paint a `multipart/x-mixed-replace` part only once the next part begins, and the hub writes a part only when the screen
//! changes: left alone, an `<img>` viewer never shows a still screen and always hides the last frame of a change.
//! [`repeat_still_frame`] re-sends the last complete part once after a short quiet period so it paints (devices spec §8).
use rt::stream::Transform;

/// How long the stream must be quiet before the last part is sent again.
const STILL_FRAME_DELAY_MS: i64 = 100;
const HEADER_END: &[u8] = b"\r\n\r\n";
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Device frames are far smaller; a larger claim is unknown framing, not something to retain.
const MAX_PART_BYTES: usize = 16 * 1024 * 1024;

/// A pass-through that re-sends the latest complete part once when the stream goes quiet. Unknown framing passes through untouched.
pub fn repeat_still_frame() -> Transform {
    todo!()
}
