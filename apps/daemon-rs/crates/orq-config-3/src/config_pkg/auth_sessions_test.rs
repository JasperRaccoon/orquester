//! Port of packages/config/src/auth-sessions.test.ts: unknown keys and fields survive, records this build cannot read are kept and never
//! honoured, and anything that is not a version-1 file is an error.
use crate::config_pkg::{auth_sessions_path, parse_auth_sessions_file, serialize_auth_sessions_file};
use rt::json::{self, Value};
use serde_json::json;

fn record(over: Value) -> Value {
    let mut record = json!({
        "id": "s1",
        "label": "Chrome on macOS",
        "kind": "device",
        "tokenDigest": "a".repeat(64),
        "createdAt": "2026-10-22T10:00:00.000Z",
        "lastUsedAt": "2026-10-22T10:00:00.000Z",
        "expiresAt": "2026-11-21T10:00:00.000Z"
    });
    json::spread(record.as_object_mut().unwrap(), &over);
    record
}

/// lives beside daemon.json
#[test]
fn lives_beside_daemon_json() {
    assert_eq!(auth_sessions_path("/appdir"), "/appdir/daemon/auth-sessions.json");
}

/// unknown top-level keys and record fields survive a rewrite
#[test]
fn unknown_keys_and_fields_survive_a_rewrite() {
    let mut api_record = record(json!({ "id": "api1", "kind": "api", "tokenDigest": "b".repeat(64) }));
    json::delete(api_record.as_object_mut().unwrap(), "expiresAt");
    let raw = json!({
        "version": 1,
        "passwordFingerprint": "f".repeat(64),
        "futureKey": { "nested": [1, 2] },
        "sessions": [record(json!({ "futureField": "kept" })), api_record]
    });
    let parsed = parse_auth_sessions_file(&raw).unwrap();
    assert_eq!(parsed.sessions.len(), 2);
    assert_eq!(parsed.password_fingerprint, Some("f".repeat(64)));
    // Known login data and unknown fields survive; API tokens gain no expiry.
    assert_eq!(json::parse(&serialize_auth_sessions_file(&parsed)).unwrap(), raw);
}

/// records this build cannot read are kept verbatim and never honoured
#[test]
fn unreadable_records_are_kept_and_never_honoured() {
    let unknown_kind = record(json!({ "id": "p1", "kind": "pairing", "tokenDigest": "c".repeat(64) }));
    let bad_digest = record(json!({ "id": "s2", "tokenDigest": "not-hex" }));
    let duplicate_digest = record(json!({ "id": "s3" }));
    let raw = json!({ "version": 1, "sessions": [record(json!({})), unknown_kind, bad_digest, duplicate_digest, 7] });
    let parsed = parse_auth_sessions_file(&raw).unwrap();
    assert_eq!(parsed.sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["s1"]);
    assert_eq!(parsed.unreadable_sessions, [unknown_kind, bad_digest, duplicate_digest, json!(7)]);
    let written = json::parse(&serialize_auth_sessions_file(&parsed)).unwrap();
    assert_eq!(written["sessions"].as_array().unwrap().len(), 5);
}

/// anything but a version-1 file throws
#[test]
fn anything_but_a_version_1_file_throws() {
    for raw in [json!(null), json!([]), json!({ "version": 2, "sessions": [] }), json!({ "version": 1, "sessions": {} })] {
        assert!(parse_auth_sessions_file(&raw).is_err(), "{raw}");
    }
    // An empty object is an empty file.
    assert_eq!(parse_auth_sessions_file(&json!({})).unwrap().sessions, []);
}
