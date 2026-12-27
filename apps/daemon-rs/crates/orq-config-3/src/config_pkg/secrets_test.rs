//! Port of packages/config/src/secrets.test.ts
use crate::config_pkg::{SecretsFile, parse_secrets_file, secrets_store_path, serialize_secrets_file};
use rt::json::{self, Value};
use serde_json::json;

fn with(mut value: Value, overrides: Value) -> Value {
    json::spread(value.as_object_mut().unwrap(), &overrides);
    value
}
fn allowed(overrides: Value) -> Value {
    with(json!({ "id": "cmd_aaaaaaaaaa", "command": "./sign.sh", "machineId": null, "createdAt": "2026-12-19T10:00:00.000Z" }), overrides)
}
fn secret(overrides: Value) -> Value {
    let secret = json!({
        "id": "sec_aaaaaaaaaa",
        "name": "KS_PASS",
        "projectPath": "/ws/acme/app",
        "repoKey": "github.com/acme/app",
        "value": "hunter22",
        "createdAt": "2026-12-19T10:00:00.000Z",
        "updatedAt": "2026-12-19T10:00:00.000Z",
        "allowed": [allowed(json!({}))]
    });
    with(secret, overrides)
}
fn ids(file: &SecretsFile) -> Vec<&str> {
    file.secrets.iter().map(|s| s.id.as_str()).collect()
}

/// secretsStorePath lives beside the other daemon-owned stores
#[test]
fn secrets_store_path_lives_beside_the_other_stores() {
    assert_eq!(secrets_store_path("/srv/orq"), "/srv/orq/daemon/secrets.json");
}

/// unreadable records, repeated ids and a second name in one scope are kept aside verbatim
#[test]
fn unreadable_and_repeated_records_are_kept_aside() {
    let raw = json!({
        "version": 1,
        "future": { "keep": true },
        "secrets": [
            secret(json!({ "newerField": 1 })),
            secret(json!({ "id": "sec_bbbbbbbbbb" })), // same name, same repo
            secret(json!({ "id": "sec_aaaaaaaaaa", "name": "OTHER" })), // repeated id
            secret(json!({ "id": "sec_cccccccccc", "name": "lower" })),
            secret(json!({ "id": "sec_dddddddddd", "projectPath": null, "repoKey": null })), // global KS_PASS: another scope
            secret(json!({ "id": "sec_eeeeeeeeee", "name": "TWO", "allowed": [allowed(json!({})), allowed(json!({ "id": "bad" })), allowed(json!({}))] }))
        ]
    });
    let file = parse_secrets_file(&raw).unwrap();
    assert_eq!(ids(&file), ["sec_aaaaaaaaaa", "sec_dddddddddd", "sec_eeeeeeeeee"]);
    assert_eq!(file.rejected.len(), 3);
    let two = &file.secrets[2];
    assert_eq!(two.allowed.len(), 1);
    assert_eq!(two.allowed_rejected.as_ref().map(Vec::len), Some(2));
    let written = Value::Object(serialize_secrets_file(&file));
    assert_eq!(written["future"], json!({ "keep": true }));
    let secrets = written["secrets"].as_array().unwrap();
    assert_eq!(secrets.len(), 6);
    assert_eq!(secrets[0]["newerField"], 1);
    let two = secrets.iter().find(|s| s["id"] == "sec_eeeeeeeeee").unwrap();
    assert_eq!(two["allowed"].as_array().unwrap().len(), 3);
    assert_eq!(ids(&parse_secrets_file(&written).unwrap()), ids(&file));
}

/// a file of another version or shape is refused whole, so it is moved aside rather than overwritten
#[test]
fn another_version_or_shape_is_refused_whole() {
    for raw in [json!({ "version": 2, "secrets": [] }), json!({ "version": 1, "secrets": {} }), json!([])] {
        assert!(parse_secrets_file(&raw).is_err(), "{raw}");
    }
    assert_eq!(parse_secrets_file(&json!({})).unwrap().secrets, []);
}
