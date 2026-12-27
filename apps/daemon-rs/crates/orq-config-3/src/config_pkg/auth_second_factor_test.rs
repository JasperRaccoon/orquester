//! Port of packages/config/src/auth-second-factor.test.ts: unknown keys and fields survive, recovery codes this build cannot read are kept and
//! never accepted, and anything that is not a readable version-1 file is an error (the daemon then fails closed).
use crate::config_pkg::{auth_second_factor_path, parse_auth_second_factor_file, serialize_auth_second_factor_file};
use rt::json::{self, Value};
use serde_json::json;

const SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
fn totp() -> Value {
    json!({ "secret": SECRET, "enabledAt": "2026-11-22T10:00:00.000Z", "lastUsedStep": 59000000 })
}

/// lives beside daemon.json
#[test]
fn lives_beside_daemon_json() {
    assert_eq!(auth_second_factor_path("/appdir"), "/appdir/daemon/auth-second-factor.json");
}

/// unknown top-level keys and record fields survive a rewrite
#[test]
fn unknown_keys_and_fields_survive_a_rewrite() {
    let mut future_totp = totp();
    future_totp["algorithm"] = "SHA1-future".into();
    let raw = json!({
        "futureKey": { "nested": [1, 2] },
        "version": 1,
        "totp": future_totp,
        "recoveryCodes": [{ "digest": "a".repeat(64), "label": "kept" }, { "digest": "b".repeat(64) }],
        "lastFailedChallenge": { "at": "2026-11-22T11:00:00.000Z", "ip": "203.0.113.1", "country": "kept" }
    });
    let parsed = parse_auth_second_factor_file(&raw).unwrap();
    assert_eq!(parsed.totp.as_ref().unwrap().secret, SECRET);
    assert_eq!(parsed.recovery_codes.len(), 2);
    assert_eq!(json::parse(&serialize_auth_second_factor_file(&parsed)).unwrap(), raw);
}

/// recovery codes this build cannot read are kept verbatim and never accepted
#[test]
fn unreadable_recovery_codes_are_kept_and_never_accepted() {
    let a = "a".repeat(64);
    let raw = json!({ "version": 1, "totp": totp(), "recoveryCodes": [{ "digest": a }, { "digest": "nope" }, { "digest": a }, 7] });
    let parsed = parse_auth_second_factor_file(&raw).unwrap();
    assert_eq!(parsed.recovery_codes.iter().map(|code| &code.digest).collect::<Vec<_>>(), [&a]);
    assert_eq!(parsed.unreadable_recovery_codes, [json!({ "digest": "nope" }), json!({ "digest": a }), json!(7)]);
    let written = json::parse(&serialize_auth_second_factor_file(&parsed)).unwrap();
    assert_eq!(written["recoveryCodes"].as_array().unwrap().len(), 4);
}

/// anything but a readable version-1 file throws, so the factor never silently turns off
#[test]
fn anything_but_a_readable_version_1_file_throws() {
    for raw in [
        json!(null),
        json!([]),
        json!({}), // no version
        json!({ "version": 2, "recoveryCodes": [] }),
        json!({ "version": 1, "totp": { "secret": "not base32!" }, "recoveryCodes": [] }),
        json!({ "version": 1, "totp": totp(), "recoveryCodes": {} }),
    ] {
        assert!(parse_auth_second_factor_file(&raw).is_err(), "{raw}");
    }
    // A file without totp is off.
    assert_eq!(parse_auth_second_factor_file(&json!({ "version": 1, "recoveryCodes": [] })).unwrap().totp, None);
}
