//! Port of packages/config/src/secret-files.test.ts
use super::test_support::{plain, same, with, without};
use super::*;
use rt::json::{self, Value};
use rt::re;
use serde_json::json;

fn sha_a() -> String {
    "a".repeat(64)
}
fn sha_b() -> String {
    "0123456789abcdef".repeat(4)
}
fn version(overrides: Value) -> Value {
    let version = json!({
        "id": "v_AbCdEf12_-",
        "sha256": sha_a(),
        "updatedAt": "2026-10-19T10:00:00.000Z",
        "updatedBy": { "kind": "user", "projectName": "site" }
    });
    with(version, overrides)
}
fn vault(overrides: Value) -> Value {
    let second = version(json!({ "id": "v_12345678", "sha256": sha_b(), "updatedBy": { "kind": "agent", "threadId": "t-1" } }));
    let vault = json!({
        "workspace": "acme",
        "repoKey": "github.com/acme/site",
        "files": [
            { "path": ".env", "versions": [version(json!({})), second] },
            { "path": "apps/web/.env.local", "versions": [version(json!({ "id": "v_web000000" }))] }
        ],
        "excluded": [".env.test"],
        "clones": { "/srv/ws/acme/site": { "baselines": { ".env": "v_AbCdEf12_-" } } },
        "createdAt": "2026-10-19T09:00:00.000Z",
        "updatedAt": "2026-10-19T10:00:00.000Z"
    });
    with(vault, overrides)
}
/// A vault of one file, `path`, with `versions`.
fn one_file(path: &str, versions: Value) -> Value {
    vault(json!({ "files": [{ "path": path, "versions": versions }] }))
}
/// A vault of one file with one version, changed by `overrides`.
fn one_version(overrides: Value) -> Value {
    one_file(".env", json!([version(overrides)]))
}
#[track_caller]
fn read(raw: &Value) -> SecretVaultsFile {
    parse_secret_vaults_config(raw).unwrap()
}
fn workspaces(file: &SecretVaultsFile) -> Vec<&str> {
    file.vaults.iter().map(|v| v.workspace.as_str()).collect()
}

/// the vault index lives under daemon/secret-files
#[test]
fn the_vault_index_lives_under_secret_files() {
    assert_eq!(secret_files_dir("/srv/orq"), "/srv/orq/daemon/secret-files");
}

/// an empty or default file parses to no vaults; missing excluded/clones default
#[test]
fn an_empty_file_parses_to_no_vaults() {
    let empty = read(&json!({}));
    assert_eq!((empty.version, empty.vaults.len(), empty.rejected.len(), empty.extra.len()), (1, 0, 0, 0));
    let parsed = read(&json!({ "version": 1, "vaults": [without(without(vault(json!({})), "excluded"), "clones")] }));
    assert_eq!(parsed.vaults.len(), 1);
    assert!(parsed.vaults[0].excluded.is_empty());
    assert!(parsed.vaults[0].clones.is_empty());
}

/// unknown fields survive at every level, and unknown top-level keys are kept
#[test]
fn unknown_fields_survive_at_every_level() {
    let versions = [version(json!({ "note": "x", "updatedBy": { "kind": "user", "device": "laptop" } }))];
    let entry = vault(json!({
        "colour": "teal",
        "files": [{ "path": ".env", "pinned": true, "versions": versions }],
        "clones": { "/p": { "baselines": {}, "lastSeen": "yesterday" } }
    }));
    let raw = json!({ "version": 1, "vaults": [entry], "later": { "a": 1 } });
    let parsed = read(&raw);
    same(&parsed.vaults, json!([entry]));
    same(&parsed.extra, json!({ "later": { "a": 1 } }));
    same(&serialize_secret_vaults_file(&parsed), raw);
}

/// bad records are set aside one by one, verbatim, and written back after the good ones
#[test]
fn bad_records_are_set_aside_one_by_one_verbatim() {
    let retired = |retired: Value| vault(json!({ "retired": retired }));
    let one = || json!([version(json!({}))]);
    let bad = vec![
        vault(json!({ "workspace": ".hidden" })),
        vault(json!({ "workspace": "a/b" })),
        vault(json!({ "repoKey": "GitHub.com/acme/site" })),
        vault(json!({ "repoKey": "/srv/acme/site" })),
        vault(json!({ "repoKey": "github.com/../x" })),
        one_file("../.env", one()),
        one_file("/etc/passwd", one()),
        one_file(".git/config", one()),
        one_file("vendor/lib/.git/config", one()),
        one_file(".GIT/config", one()),
        vault(json!({ "excluded": ["sub/.Git/x"] })),
        retired(json!([{ "path": "a/.git/x", "versions": one() }])),
        retired(json!([{ "path": ".env", "versions": [] }])),
        retired(json!([{ "path": ".env", "versions": one() }, { "path": ".env", "versions": one() }])),
        retired(json!({})),
        vault(json!({ "clones": { "/p": { "baselines": {}, "unlistedAt": "last week" } } })),
        one_file("a\\b", one()),
        one_file(".env", json!([])),
        one_version(json!({ "id": "nope" })),
        one_version(json!({ "id": "v_1234567" })),
        one_version(json!({ "id": format!("v_{}", "a".repeat(65)) })),
        one_version(json!({ "id": "v_1234/678" })),
        one_version(json!({ "sha256": "../../etc/passwd" })),
        one_version(json!({ "sha256": sha_a().to_uppercase() })),
        one_file(".env", json!([version(json!({})), version(json!({}))])),
        vault(json!({ "files": [{ "path": ".env", "versions": one() }, { "path": ".env", "versions": one() }] })),
        one_version(json!({ "updatedBy": { "kind": "robot" } })),
        vault(json!({ "excluded": ["../x"] })),
        vault(json!({ "clones": { "/p": { "baselines": { "../.env": "v_AbCdEf12_-" } } } })),
        vault(json!({ "clones": { "/p": { "baselines": { ".env": "sha" } } } })),
        vault(json!({ "clones": { "": { "baselines": {} } } })),
        vault(json!({ "clones": [] })),
        vault(json!({ "createdAt": "yesterday" })),
        json!("not an object"),
        Value::Null,
    ];
    let good = vault(json!({ "workspace": "good" }));
    let mut vaults = bad.clone();
    vaults.push(good.clone());
    let parsed = read(&json!({ "version": 1, "vaults": vaults }));
    assert_eq!(workspaces(&parsed), ["good"]);
    assert_eq!(parsed.rejected, bad);
    let mut expected = vec![good];
    expected.extend(bad);
    same(&serialize_secret_vaults_file(&parsed)["vaults"], expected.into());
}

/// retired files and unlisted clones round-trip; records without them still parse
#[test]
fn retired_files_and_unlisted_clones_round_trip() {
    let versions = [version(json!({ "id": "v_retired00" })), version(json!({ "id": "v_retired01", "sha256": sha_b() }))];
    let entry = vault(json!({
        "retired": [{ "path": "old/.env", "versions": versions, "note": "x" }],
        "clones": { "/srv/ws/acme/site": { "baselines": { ".env": "v_AbCdEf12_-" }, "unlistedAt": "2026-10-19T11:00:00.000Z" } }
    }));
    let raw = json!({ "version": 1, "vaults": [entry] });
    let parsed = read(&raw);
    assert!(parsed.rejected.is_empty());
    assert_eq!(parsed.vaults[0].retired.as_ref().unwrap()[0].versions.len(), 2);
    assert_eq!(parsed.vaults[0].clones["/srv/ws/acme/site"].unlisted_at.as_deref(), Some("2026-10-19T11:00:00.000Z"));
    same(&serialize_secret_vaults_file(&parsed), raw);
    // An older record (no retired, no unlistedAt) parses without gaining either.
    let raw = json!({ "version": 1, "vaults": [vault(json!({}))] });
    let older = read(&raw);
    assert_eq!(older.vaults.len(), 1);
    assert!(plain(&older.vaults[0]).get("retired").is_none());
    same(&serialize_secret_vaults_file(&older), raw);
    // A retired path may also be managed again (a new history).
    let again = vault(json!({ "retired": [{ "path": ".env", "versions": [version(json!({ "id": "v_retired00" }))] }] }));
    assert!(SECRET_VAULT_RECORD_SCHEMA.safe_parse(&again).is_ok());
}

/// a repeated (workspace, repoKey) keeps the first and sets the rest aside
#[test]
fn a_repeated_workspace_and_repo_key_keeps_the_first() {
    let second = vault(json!({ "excluded": [] }));
    let parsed = read(&json!({ "version": 1, "vaults": [vault(json!({})), second, vault(json!({ "workspace": "b" }))] }));
    assert!(parsed.vaults.iter().all(|v| v.excluded == [".env.test"]));
    assert_eq!(workspaces(&parsed), ["acme", "b"]);
    assert_eq!(parsed.rejected, [second]);
}

/// a repo key stored under altssh.gitlab.com reads as gitlab.com's, unless that would hide another record
#[test]
fn a_repo_key_stored_under_altssh_reads_as_gitlab_com() {
    let (old, today) = ("altssh.gitlab.com/acme/site", "gitlab.com/acme/site");
    let vaults = [vault(json!({ "repoKey": old })), vault(json!({ "repoKey": old, "workspace": "b" })), vault(json!({ "repoKey": today }))];
    let parsed = read(&json!({ "version": 1, "vaults": vaults }));
    let keys: Vec<_> = parsed.vaults.iter().map(|v| (v.workspace.as_str(), v.repo_key.as_str())).collect();
    assert_eq!(keys, [("acme", old), ("b", today), ("acme", today)]);
    assert!(parsed.rejected.is_empty());

    let stored = |fields: Value| {
        let record = json!({ "repoKey": old, "createdAt": "2026-10-19T09:00:00.000Z", "updatedAt": "2026-10-19T09:00:00.000Z" });
        with(record, fields)
    };
    let shared = Some(Some(today.to_owned()));
    let secret = stored(json!({ "id": "sec_aaaaaaaaaa", "name": "TOKEN", "projectPath": "/ws/acme/site", "value": "v" }));
    assert_eq!(parse_secrets_file(&json!({ "secrets": [secret] })).unwrap().secrets[0].repo_key, shared);
    let identity = stored(json!({ "label": "Site" }));
    assert_eq!(parse_repo_identities_config(&json!({ "identities": [identity] })).unwrap().identities[0].repo_key, today);
    let prompt = stored(json!({ "id": "p", "title": "T", "body": "b", "projectPath": "/ws/acme/site" }));
    assert_eq!(parse_saved_prompts_config(&json!({ "prompts": [prompt] })).unwrap().prompts[0].repo_key, shared);
    let cursor = json!({ "repoKey": format!("{old}|anonymous"), "eventKey": "push" });
    assert_eq!(parse_workflow_state_file(&json!({ "git": { "w:n": cursor } })).git["w:n"].repo_key, format!("{today}|anonymous"));
}

/// the outer shape throws
#[test]
fn the_outer_shape_throws() {
    for raw in [
        Value::Null,
        json!("x"),
        json!(42),
        json!([]),
        json!({ "version": 2, "vaults": [] }),
        json!({ "version": 1, "vaults": {} }),
        json!({ "vaults": "x" }),
    ] {
        let error = parse_secret_vaults_config(&raw).unwrap_err();
        assert!(re!("Not a version-1 secret vaults file").test(error.message()), "{raw}");
    }
}

/// a __proto__ key in a stored map stays an own key and pollutes nothing
#[test]
fn a_proto_key_in_a_stored_map_stays_an_own_key() {
    let vault = json::stringify(&vault(json!({ "clones": {} })))
        .replace(r#""clones":{}"#, r#""clones":{"__proto__":{"baselines":{".env":"v_AbCdEf12_-"}}}"#);
    let text = format!(r#"{{"version":1,"vaults":[{vault}],"__proto__":{{"polluted":true}}}}"#);
    let parsed = read(&json::parse(&text).unwrap());
    let clones: Vec<_> = parsed.vaults[0].clones.keys().collect();
    assert_eq!(clones, ["__proto__"]);
    assert_eq!(json::stringify(&serialize_secret_vaults_file(&parsed)), text);
}

/// blob ids are lowercase SHA-256 filenames
#[test]
fn blob_ids_are_lowercase_sha_256_filenames() {
    assert!(is_secret_blob_sha256(&sha_b()));
    assert!(!is_secret_blob_sha256(&format!("{}\n", sha_b())));
    assert!(!is_secret_blob_sha256(&format!("{}a", "../".repeat(21))));
}
