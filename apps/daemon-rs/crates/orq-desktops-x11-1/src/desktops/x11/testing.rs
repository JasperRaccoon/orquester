//! Port of apps/daemon/src/desktops/x11/testing.ts: wire bytes an X server sends, for the X11 and automation tests.
use bytes::Bytes;

/// A 32-byte-header reply: bytes 8…31 from `fields`, then `extra` (length in 4-byte units at 4).
pub fn reply_fixture(sequence: u16, byte1: u8, fields: &[u8], extra: &[u8]) -> Bytes {
    let mut buf = vec![1, byte1];
    buf.extend(sequence.to_le_bytes());
    buf.extend((extra.len() as u32 / 4).to_le_bytes());
    buf.extend(fields);
    buf.resize(32, 0);
    buf.extend(extra);
    buf.into()
}
