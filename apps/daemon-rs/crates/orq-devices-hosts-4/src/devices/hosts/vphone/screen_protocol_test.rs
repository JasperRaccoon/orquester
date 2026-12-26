//! Port of apps/daemon/src/devices/hosts/vphone/screen-protocol.test.ts
use super::super::testing::{FIXTURE_AVCC, FIXTURE_DELTA_AU, FIXTURE_KEY_AU, encode_screen_reply};
use super::*;
use rt::base64;
use rt::json;
use serde_json::json;

fn key_header() -> json::Value {
    json!({
        "id": 1, "status": "frame", "key": true, "record": base64::encode(FIXTURE_AVCC), "session": 1, "width": 738, "height": 1600,
        "sourceWidth": 1290, "sourceHeight": 2796, "scale": 3
    })
}
/// `{ ...keyHeader, record }`.
fn key_header_with(record: &[u8]) -> json::Value {
    let mut header = key_header();
    header["record"] = base64::encode(record).into();
    header
}
fn reply(header: json::Value, payload: &[u8]) -> HostScreenReply {
    decode_screen_reply(&encode_screen_reply(&header, payload)).unwrap()
}
fn tags(frames: &[Bytes]) -> Vec<u8> {
    frames.iter().map(|frame| frame[4]).collect()
}

/// "requests carry every field vphone requires (bitrate included)"
#[test]
fn requests_carry_every_field_vphone_requires() {
    let request = HostScreenRequest { id: 7, codec: HostScreenCodec::H264, box_: [1600, 1600], fps: 30, bitrate: 6_000_000, key: true };
    let expected = json!({ "id": 7, "codec": "h264", "box": [1600, 1600], "fps": 30, "bitrate": 6_000_000, "key": true });
    assert_eq!(json::parse(&encode_screen_request(&request)).unwrap(), expected);
}

/// "an answer is a little-endian header length, the JSON header, then the access unit"
#[test]
fn an_answer_is_a_little_endian_header_length_the_json_header_then_the_access_unit() {
    let answer = reply(key_header(), FIXTURE_KEY_AU);
    assert_eq!(answer.header.status, Some(HostScreenStatus::Frame));
    assert!(answer.header.key);
    assert_eq!(answer.header.record.as_deref(), Some(FIXTURE_AVCC));
    assert_eq!(answer.header.source_width, Some(1290.0));
    assert_eq!(answer.payload, FIXTURE_KEY_AU);

    let error = reply(json!({ "id": 2, "error": { "code": "codec_unavailable", "message": "no encoder" } }), &[]);
    assert_eq!(error.header.error, Some(HostScreenError { code: "codec_unavailable".into(), message: "no encoder".into() }));
    assert!(error.payload.is_empty());

    assert!(decode_screen_reply(&Bytes::from_static(&[1, 2])).is_err());
    assert!(decode_screen_reply(&Bytes::from_static(&[0xff, 0xff, 0, 0, 1])).is_err());
    assert!(decode_screen_reply(&encode_screen_reply(&json!({ "id": 3 }), &[])).is_err());
}

/// "frames become the serve-sim envelopes the panel's demuxer reads, byte for byte"
#[test]
fn frames_become_the_serve_sim_envelopes_the_panels_demuxer_reads_byte_for_byte() {
    let convert = HostScreenToAvcc::new();
    let mut unchanged = key_header();
    unchanged["id"] = 2.into();
    unchanged["status"] = "unchanged".into();
    for key in ["key", "record"] {
        unchanged.as_object_mut().unwrap().shift_remove(key);
    }
    let out = [
        convert.convert(&reply(key_header(), FIXTURE_KEY_AU)),
        convert.convert(&reply(unchanged, &[])),
        convert.convert(&reply(json!({ "id": 3, "status": "frame", "key": false }), FIXTURE_DELTA_AU)),
    ];
    // u32 BE length counting the tag, the tag, the payload.
    let envelope = |tag: u8, payload: &[u8]| [&[0, 0, 0, payload.len() as u8 + 1, tag], payload].concat();
    let expected = [envelope(1, FIXTURE_AVCC), envelope(2, FIXTURE_KEY_AU), envelope(3, FIXTURE_DELTA_AU)].concat();
    assert_eq!(out.concat().concat(), expected);
}

/// "the description repeats only when it changes; deltas before a key frame are dropped"
#[test]
fn the_description_repeats_only_when_it_changes_deltas_before_a_key_frame_are_dropped() {
    let convert = HostScreenToAvcc::new();
    let none = Vec::<Bytes>::new();
    let delta = reply(json!({ "id": 1, "status": "frame", "key": false }), FIXTURE_DELTA_AU);
    assert_eq!(convert.convert(&delta), none);
    let key = reply(key_header(), FIXTURE_KEY_AU);
    assert_eq!(tags(&convert.convert(&key)), [1, 2]);
    assert_eq!(tags(&convert.convert(&key)), [2], "same record: no second description");
    let mut changed = FIXTURE_AVCC.to_vec();
    changed[3] = 0x28;
    let reconfigured = convert.convert(&reply(key_header_with(&changed), FIXTURE_KEY_AU));
    assert_eq!(tags(&reconfigured), [1, 2]);
    assert_eq!(reconfigured[0][5..], changed);
    convert.reset_key();
    assert_eq!(convert.convert(&delta), none);
    // A key frame without a usable record, or a payload that is not length-prefixed, is skipped.
    assert_eq!(convert.convert(&reply(key_header(), &[0, 0, 0, 9, 1])), none);
    assert_eq!(convert.convert(&reply(key_header_with(&[0, 1, 2, 3, 4, 5, 6]), FIXTURE_KEY_AU)), none);
    assert_eq!(convert.convert(&reply(json!({ "id": 9, "status": "frame", "key": true }), FIXTURE_KEY_AU)), none);
    assert_eq!(convert.convert(&reply(key_header(), &[0, 0, 0, 1, 0x00, 0x00, 0x01, 0x65])), none);
}
