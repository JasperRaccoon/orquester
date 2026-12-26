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
        todo!()
    }
}
