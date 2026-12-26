//! Port of apps/daemon/src/desktops/ogg-opus.ts
//!
//! Streaming Ogg page parser for ffmpeg's `-f ogg` Opus output (spec §8.1).
//!
//! Bytes arrive from ffmpeg's stdout in arbitrary chunks. Each Ogg page is a 27-byte header ("OggS", version 0, flags, granule, serial,
//! sequence, CRC, segment count), a segment table of lacing values, then the segment bodies. A packet is a run of segments ending with a
//! lacing value < 255; a packet may continue into the next page (whose header then carries the "continued" flag). The first two packets of
//! a stream are the `OpusHead` and `OpusTags` headers and are not audio, so they are skipped.
//!
//! The CRC is not checked: the input is a local pipe from ffmpeg. The parser still resyncs on garbage by searching for the next "OggS"
//! capture pattern.
use bytes::Bytes;
use std::cell::{Cell, RefCell};
use std::ops::Range;

const CAPTURE: &[u8] = b"OggS";
const HEADER_BYTES: usize = 27;
const FLAG_CONTINUED: u8 = 0x01;
const FLAG_BOS: u8 = 0x02;
/// OpusHead + OpusTags.
const HEADER_PACKETS: usize = 2;
/// A packet larger than this is not an Opus frame; drop it rather than grow without bound.
const MAX_PACKET_BYTES: usize = 1024 * 1024;

/// Splits an Ogg stream into its Opus packets. Its methods take `&self`: a stream's data listener can own it.
pub struct OggOpusSplitter {
    on_packet: Box<dyn Fn(Bytes)>,
    buffer: RefCell<Bytes>,
    /// Segments of a packet still waiting for its terminating lacing value.
    partial: RefCell<Vec<Bytes>>,
    partial_bytes: Cell<usize>,
    /// True while `partial` holds the start of a packet that must continue on the next page.
    in_packet: Cell<bool>,
    headers_remaining: Cell<usize>,
}
impl OggOpusSplitter {
    /// `on_packet` gets every audio packet, in order, during [`Self::push`] (no borrow is held then).
    pub fn new(on_packet: impl Fn(Bytes) + 'static) -> Self {
        Self {
            on_packet: Box::new(on_packet),
            buffer: RefCell::default(),
            partial: RefCell::default(),
            partial_bytes: Cell::new(0),
            in_packet: Cell::new(false),
            headers_remaining: Cell::new(HEADER_PACKETS),
        }
    }

    /// The next bytes of the stream, split anywhere.
    pub fn push(&self, chunk: &Bytes) {
        let kept = self.buffer.take();
        let buffer = if kept.is_empty() { chunk.clone() } else { Bytes::from([kept.as_ref(), chunk.as_ref()].concat()) };
        let mut offset = 0;
        loop {
            let Some(found) = index_of(&buffer, CAPTURE, offset) else {
                // Keep a possible partial capture pattern at the tail for the next chunk.
                offset = offset.max(buffer.len().saturating_sub(CAPTURE.len() - 1));
                break;
            };
            if found != offset {
                self.drop_partial(); // skipped garbage: the packet in flight is lost
            }
            offset = found;
            if buffer.len() - offset < HEADER_BYTES {
                break;
            }
            if buffer[offset + 4] != 0 {
                // Not a version-0 page: a stray "OggS" inside garbage. Resync past it.
                self.drop_partial();
                offset += 1;
                continue;
            }
            let table_end = offset + HEADER_BYTES + usize::from(buffer[offset + 26]);
            if buffer.len() < table_end {
                break;
            }
            let body_bytes: usize = buffer[offset + HEADER_BYTES..table_end].iter().map(|value| usize::from(*value)).sum();
            if buffer.len() < table_end + body_bytes {
                break;
            }
            self.page(&buffer, buffer[offset + 5], offset + HEADER_BYTES..table_end);
            offset = table_end + body_bytes;
        }
        // Copy the unparsed tail so the (possibly large) consumed prefix can be freed.
        *self.buffer.borrow_mut() = Bytes::copy_from_slice(buffer.get(offset..).unwrap_or_default());
    }

    /// One whole page of `buffer`: its segment table is at `lacing`, its body follows.
    fn page(&self, buffer: &Bytes, flags: u8, lacing: Range<usize>) {
        if flags & FLAG_BOS != 0 {
            // A new logical stream (e.g. a restarted encoder): its headers come first.
            self.drop_partial();
            self.headers_remaining.set(HEADER_PACKETS);
        }
        // Without the continued flag, any packet in flight was truncated by a lost page; with it, but nothing in flight, the leading segments
        // belong to a packet whose start we never saw.
        let mut skip_continuation = false;
        if flags & FLAG_CONTINUED != 0 {
            if !self.in_packet.get() {
                skip_continuation = true;
            }
        } else {
            self.drop_partial();
        }
        let mut position = lacing.end;
        for value in buffer[lacing].iter().map(|value| usize::from(*value)) {
            let segment = buffer.slice(position..position + value);
            position += value;
            if skip_continuation {
                if value < 255 {
                    skip_continuation = false;
                }
                continue;
            }
            if self.partial_bytes.get() + value > MAX_PACKET_BYTES {
                self.drop_partial();
                skip_continuation = value == 255;
                continue;
            }
            self.partial.borrow_mut().push(segment);
            self.partial_bytes.set(self.partial_bytes.get() + value);
            self.in_packet.set(true);
            if value < 255 {
                self.finish_packet();
            }
        }
    }

    fn finish_packet(&self) {
        let packet = Bytes::from(self.partial.borrow().concat());
        self.drop_partial();
        if self.headers_remaining.get() > 0 {
            self.headers_remaining.set(self.headers_remaining.get() - 1);
            return;
        }
        (self.on_packet)(packet);
    }

    fn drop_partial(&self) {
        self.partial.borrow_mut().clear();
        self.partial_bytes.set(0);
        self.in_packet.set(false);
    }
}

/// `data.indexOf(needle, from)`.
fn index_of(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|at| from + at)
}

#[cfg(test)]
#[path = "ogg_opus_test.rs"]
mod ogg_opus_test;
