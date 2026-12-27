//! Port of apps/daemon/src/devices/mjpeg-still-frame.ts
//!
//! Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): apps/server/src/device/mjpegStillFrame.ts
//!
//! Browsers paint a `multipart/x-mixed-replace` part only once the next part begins, and the hub writes a part only when the screen
//! changes: left alone, an `<img>` viewer never shows a still screen and always hides the last frame of a change.
//! [`repeat_still_frame`] re-sends the last complete part once after a short quiet period so it paints (devices spec §8).
use bytes::Bytes;
use rt::stream::{Transform, TransformOptions};
use rt::time::{Timer, set_timeout};
use std::cell::RefCell;
use std::rc::Rc;

/// How long the stream must be quiet before the last part is sent again.
const STILL_FRAME_DELAY_MS: i64 = 100;
const HEADER_END: &[u8] = b"\r\n\r\n";
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Device frames are far smaller; a larger claim is unknown framing, not something to retain.
const MAX_PART_BYTES: usize = 16 * 1024 * 1024;

fn part_length(headers: &[u8]) -> Option<usize> {
    if !headers.starts_with(b"--") {
        return None;
    }
    // `toString("latin1")`: one character per byte.
    let headers: String = headers.iter().copied().map(char::from).collect();
    let found = rt::re!(r"^content-length:\s*(\d+)\s*$", "im").exec(&headers)?;
    let length = found.get(1)?.parse::<f64>().ok()?;
    (length <= MAX_PART_BYTES as f64).then_some(length as usize)
}

fn ends_with_crlf(part: &[Bytes]) -> bool {
    let mut last = part.iter().rev().flat_map(|piece| piece.iter().rev());
    last.next() == Some(&b'\n') && last.next() == Some(&b'\r')
}

fn index_of(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes.windows(needle.len()).position(|window| window == needle)
}

/// Follows the hub's part framing (`--frame`, `Content-Length`, CRLF CRLF, body, CRLF) and keeps the last complete part as views into the
/// forwarded chunks (frame bytes are never copied). Any other framing turns tracking off and the rest passes through untouched.
struct MjpegPartTracker {
    /// The last complete part, while the stream sits at a part boundary.
    still: Option<Vec<Bytes>>,
    pieces: Vec<Bytes>,
    size: usize,
    part_end: Option<usize>,
    tracking: bool,
}
impl MjpegPartTracker {
    fn new() -> Self {
        Self { still: None, pieces: Vec::new(), size: 0, part_end: None, tracking: true }
    }

    fn feed(&mut self, chunk: &Bytes) {
        if !self.tracking {
            return;
        }
        let mut rest = chunk.clone();
        let mut part = None;
        while !rest.is_empty() {
            let part_end = match self.part_end {
                Some(part_end) => part_end,
                None => {
                    // A header split across chunks is re-scanned per chunk; only a header-sized prefix of the new chunk joins the scan.
                    let head = if self.size == 0 {
                        rest.clone()
                    } else {
                        let mut head = self.pieces.concat();
                        head.extend_from_slice(&rest[..rest.len().min(MAX_HEADER_BYTES + HEADER_END.len())]);
                        head.into()
                    };
                    let header_end = index_of(&head, HEADER_END);
                    if header_end.is_none() && head.len() <= MAX_HEADER_BYTES {
                        self.size += rest.len();
                        self.pieces.push(rest);
                        break;
                    }
                    let framed = header_end.filter(|end| *end <= MAX_HEADER_BYTES).and_then(|end| Some((end, part_length(&head[..end])?)));
                    let Some((header_end, length)) = framed else {
                        self.tracking = false;
                        break;
                    };
                    let part_end = header_end + HEADER_END.len() + length + 2;
                    self.part_end = Some(part_end);
                    part_end
                }
            };
            let taken = rest.split_to(rest.len().min(part_end.saturating_sub(self.size)));
            self.size += taken.len();
            self.pieces.push(taken);
            if self.size < part_end {
                break;
            }
            if !ends_with_crlf(&self.pieces) {
                self.tracking = false;
                break;
            }
            part = Some(std::mem::take(&mut self.pieces));
            self.size = 0;
            self.part_end = None;
        }
        if !self.tracking {
            self.pieces.clear();
        }
        self.still = if self.tracking && self.size == 0 { part.or_else(|| self.still.take()) } else { None };
    }
}

/// A pass-through that re-sends the latest complete part once when the stream goes quiet. Unknown framing passes through untouched.
pub fn repeat_still_frame() -> Transform {
    let tracker = Rc::new(RefCell::new(MjpegPartTracker::new()));
    let timer: Rc<RefCell<Option<Timer>>> = Rc::default();
    let clear = {
        let timer = timer.clone();
        move || {
            let timer = timer.borrow_mut().take();
            if let Some(timer) = timer {
                timer.clear();
            }
        }
    };
    let (on_chunk, on_flush) = (clear.clone(), clear.clone());
    Transform::new(
        TransformOptions::new()
            .transform(move |stream, chunk, callback| {
                on_chunk();
                tracker.borrow_mut().feed(&chunk);
                stream.push(chunk);
                let still = tracker.borrow().still.clone();
                if let Some(still) = still {
                    let (stream, tracker, slot) = (stream.clone(), tracker.clone(), timer.clone());
                    let quiet = set_timeout(STILL_FRAME_DELAY_MS, move || {
                        *slot.borrow_mut() = None;
                        if stream.destroyed() || stream.writable_ended() {
                            return;
                        }
                        tracker.borrow_mut().still = None;
                        for piece in still {
                            stream.push(piece);
                        }
                    });
                    *timer.borrow_mut() = Some(quiet.unref());
                }
                callback.ok();
            })
            .flush(move |_, callback| {
                on_flush();
                callback.ok();
            })
            .destroy(move |_, error, callback| {
                clear();
                callback.call(error);
            }),
    )
}

#[cfg(test)]
#[path = "mjpeg_still_frame_test.rs"]
mod mjpeg_still_frame_test;
