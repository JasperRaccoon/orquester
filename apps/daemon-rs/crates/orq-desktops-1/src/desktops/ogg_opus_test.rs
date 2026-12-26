//! Port of apps/daemon/src/desktops/ogg-opus.test.ts
//!
//! Fixture: a 200 ms 440 Hz tone through the audio pipeline's encoder and muxer flags (spec §8.1), with `-fflags +bitexact` so the stream
//! serial and vendor tags are reproducible. Generated with ffmpeg 6.1.1 (6.1.1-3ubuntu5):
//!
//! ```text
//! ffmpeg -hide_banner -loglevel error \
//!   -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=0.2" -ac 2 \
//!   -c:a libopus -application lowdelay -frame_duration 10 -b:a 96k \
//!   -fflags +bitexact -f ogg -page_duration 10000 -flush_packets 1 \
//!   tone-440hz-200ms.opus.ogg
//! ```
//!
//! It is 23 pages, one packet each: OpusHead, OpusTags, then 21 audio packets (20 × 10 ms of tone plus one covering the encoder's 312-sample
//! pre-skip).
use super::*;
use std::rc::Rc;

const AUDIO_PACKETS: usize = 21;

fn fixture() -> Vec<u8> {
    rt::testing::fixture_bytes("desktops/__fixtures__/tone-440hz-200ms.opus.ogg")
}

fn split<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<Vec<u8>> {
    let packets = Rc::<RefCell<Vec<Vec<u8>>>>::default();
    let heard = packets.clone();
    let splitter = OggOpusSplitter::new(move |packet| heard.borrow_mut().push(packet.to_vec()));
    for chunk in chunks {
        splitter.push(&Bytes::copy_from_slice(chunk));
    }
    packets.take()
}

/// Independent reference: walk the fixture's pages and return each page's body.
fn page_bodies(data: &[u8]) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        assert_eq!(&data[offset..offset + 4], b"OggS");
        let count = usize::from(data[offset + 26]);
        let table = &data[offset + 27..offset + 27 + count];
        let size: usize = table.iter().map(|value| usize::from(*value)).sum();
        bodies.push(data[offset + 27 + count..offset + 27 + count + size].to_vec());
        offset += 27 + count + size;
    }
    bodies
}

/// Build one Ogg page (CRC left zero: the splitter does not check it).
fn ogg_page(flags: u8, lacing: &[u8], body: &[u8]) -> Vec<u8> {
    let mut header = vec![0; 27];
    header[..4].copy_from_slice(b"OggS");
    header[5] = flags;
    header[26] = lacing.len() as u8;
    [&header, lacing, body].concat()
}

/// Lacing values for one packet of `size` bytes.
fn lace(size: usize) -> Vec<u8> {
    let mut values = vec![255; size / 255];
    values.push((size % 255) as u8);
    values
}

fn filled(size: usize, seed: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 31 + seed) as u8).collect()
}

fn headers() -> Vec<u8> {
    let padded = |text: &str, size: usize| {
        let mut bytes = text.as_bytes().to_vec();
        bytes.resize(size, 0);
        bytes
    };
    [ogg_page(0x02, &lace(19), &padded("OpusHead", 19)), ogg_page(0, &lace(16), &padded("OpusTags", 16))].concat()
}

/// "fixture: header packets skipped, one 10 ms audio packet per page"
#[test]
fn fixture_header_packets_skipped_one_audio_packet_per_page() {
    let fixture = fixture();
    let packets = split([&fixture[..]]);
    let bodies = page_bodies(&fixture);
    assert_eq!(bodies.len(), AUDIO_PACKETS + 2);
    assert_eq!(&bodies[0][..8], b"OpusHead");
    assert_eq!(&bodies[1][..8], b"OpusTags");
    assert_eq!(packets.len(), AUDIO_PACKETS);
    assert_eq!(packets, bodies[2..]);
    for packet in &packets {
        assert_ne!(&packet[..4], b"Opus");
        // TOC byte (RFC 6716 §3.1): config 28–31 = CELT fullband at 2.5/5/10/20 ms, the stereo bit, and code 0 = one frame per packet. So every
        // packet is one 10 ms frame.
        assert_eq!(packet[0] >> 3, 30, "CELT fullband, 10 ms frame");
        assert_eq!(packet[0] & 0x04, 0x04, "stereo");
        assert_eq!(packet[0] & 0x03, 0, "one frame per packet");
        // 96 kbit/s × 10 ms ≈ 120 bytes; the tone packets sit around that, bounded well under 300.
        assert!(packet.len() > 40 && packet.len() < 300, "packet size {}", packet.len());
    }
}

/// "fixture: 1-byte and odd-sized chunking give identical output"
#[test]
fn fixture_any_chunking_gives_identical_output() {
    let fixture = fixture();
    let whole = &page_bodies(&fixture)[2..];
    for size in [1, 7, 4096] {
        assert_eq!(split(fixture.chunks(size)), whole, "chunks of {size}");
    }
    // Every split point of a page header / segment table / body boundary.
    for cut in 1..200 {
        assert_eq!(split([&fixture[..cut], &fixture[cut..]]), whole, "cut at {cut}");
    }
}

/// "garbage before, between and inside pages resyncs on the next capture pattern"
#[test]
fn garbage_resyncs_on_the_next_capture_pattern() {
    let fixture = fixture();
    let bodies = page_bodies(&fixture);
    let whole = &bodies[2..];
    // Page boundaries: garbage between pages 5 and 6 loses nothing.
    let mut offset = 0;
    let mut boundaries = Vec::new();
    for body in &bodies {
        offset += 27 + usize::from(fixture[offset + 26]) + body.len();
        boundaries.push(offset);
    }
    let garbage = b"junk Ogg OggX \x00\xff OggS\x01 not-a-page";
    let with_garbage = [garbage, &fixture[..boundaries[5]], garbage, &fixture[boundaries[5]..]].concat();
    assert_eq!(split([&with_garbage[..]]), whole);
    assert_eq!(split(with_garbage.chunks(1)), whole);
}

/// "a packet laced with 255s continues across segments and across pages"
#[test]
fn a_packet_laced_with_255s_continues_across_segments_and_pages() {
    let big = filled(700, 1); // 255 + 255 + 190
    let exact = filled(510, 2); // 255 + 255 + 0: a terminating zero-length segment
    let small = filled(40, 3);
    // `big` starts on page A (two 255 segments) and finishes on continued page B, which also carries `exact` split across B and continued
    // page C.
    let page_a = ogg_page(0, &[255, 255], &big[..510]);
    let page_b = ogg_page(0x01, &[190, 255], &[&big[510..], &exact[..255]].concat());
    let page_c = ogg_page(0x01, &[255, 0, 40], &[&exact[255..], &small[..]].concat());
    let stream = [headers(), page_a, page_b, page_c].concat();

    let expected = [big, exact, small];
    assert_eq!(split([&stream[..]]), expected);
    assert_eq!(split(stream.chunks(1)), expected);
    assert_eq!(split(stream.chunks(13)), expected);
}

/// "a lost page drops only the packet it truncated"
#[test]
fn a_lost_page_drops_only_the_packet_it_truncated() {
    let first = filled(300, 4);
    let second = filled(50, 5);
    // Page A starts `first` but its continuation page is lost: page B is not flagged continued, so the partial packet is discarded and B's
    // packet is intact.
    let page_a = ogg_page(0, &[255], &first[..255]);
    let page_b = ogg_page(0, &[50], &second);
    assert_eq!(split([&[headers(), page_a, page_b].concat()[..]]), [second.clone()]);

    // A continued page with nothing in flight: its leading segments are skipped.
    let orphan = ogg_page(0x01, &[255, 45, 50], &[first, second.clone()].concat());
    assert_eq!(split([&[headers(), orphan].concat()[..]]), [second]);
}

/// "a new stream (BOS) restarts header skipping"
#[test]
fn a_new_stream_restarts_header_skipping() {
    let fixture = fixture();
    assert_eq!(split([&fixture[..], &fixture[..]]).len(), AUDIO_PACKETS * 2);
}
