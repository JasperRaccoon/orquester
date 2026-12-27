//! Port of apps/daemon/src/accounts-schema.test.ts
use super::test_support::plain;
use super::*;
use rt::json::Value;
use serde_json::json;

fn legacy_account() -> Value {
    json!({
        "id": "a1", "label": "work", "githubLogin": "octo", "gitName": "Octo", "gitEmail": "o@x.com",
        "publicKey": "ssh-ed25519 AAAA octo", "keyPath": "/keys/a1", "githubKeyId": 123,
        "token": "ghp_x", "createdAt": "2025-01-01T00:00:00.000Z"
    })
}
fn read(account: Value) -> AccountsConfig {
    parse_accounts_config(&json!({ "version": 1, "accounts": [account] })).unwrap()
}

/// legacy github account payload migrates (githubLogin→login, githubKeyId→remoteKeyId, provider default)
#[test]
fn legacy_github_account_payload_migrates() {
    let config = read(legacy_account());
    let account = &config.accounts[0];
    assert_eq!(account.provider, GitProviderId::Github);
    assert_eq!(account.login, "octo");
    assert_eq!(account.remote_key_id.as_deref(), Some("123"));
    assert!(plain(account).get("githubLogin").is_none());
}

/// new-shape bitbucket-server account round-trips
#[test]
fn new_shape_bitbucket_server_account_round_trips() {
    let config = read(json!({
        "id": "b1", "label": "corp", "provider": "bitbucket-server", "login": "jdoe",
        "loginRef": "jdoe", "baseUrl": "https://bb.corp.com/bitbucket",
        "caCertPath": "/keys/b1.ca.pem", "sshHost": "bb.corp.com:7999",
        "gitName": "J Doe", "gitEmail": "j@corp.com", "publicKey": "ssh-ed25519 AAAA j",
        "keyPath": "/keys/b1", "token": "t", "tokenExpiresAt": "2027-01-01T00:00:00.000Z",
        "createdAt": "2026-08-03T00:00:00.000Z"
    }));
    let account = &config.accounts[0];
    assert_eq!(account.provider, GitProviderId::BitbucketServer);
    assert_eq!(account.base_url.as_deref(), Some("https://bb.corp.com/bitbucket"));
    assert_eq!(account.ssh_host.as_deref(), Some("bb.corp.com:7999"));
}

/// serialize mirrors githubLogin/githubKeyId on github records for old-daemon compat
#[test]
fn serialize_mirrors_the_legacy_fields_on_github_records() {
    // The file must stay parseable by the PRE-provider schema, so a deploy rollback does not wipe connected accounts.
    let out = serialize_accounts_config(&read(legacy_account()));
    assert_eq!(out["accounts"][0]["githubLogin"], "octo");
    assert_eq!(out["accounts"][0]["githubKeyId"], 123);
    assert_eq!(out["accounts"][0]["login"], "octo"); // new fields still present for the new daemon
}

/// serialize does not mirror legacy fields onto bitbucket records
#[test]
fn serialize_does_not_mirror_onto_bitbucket_records() {
    let out = serialize_accounts_config(&read(json!({
        "id": "b1", "label": "bb", "provider": "bitbucket-cloud", "login": "nick", "loginRef": "{u-1}",
        "email": "n@x.com", "gitName": "N", "gitEmail": "n@x.com", "publicKey": "ssh-ed25519 AAAA n",
        "keyPath": "/keys/b1", "remoteKeyId": "{key-uuid}", "token": "t", "createdAt": "2026-08-03T00:00:00.000Z"
    })));
    assert!(out["accounts"][0].get("githubLogin").is_none());
    assert!(out["accounts"][0].get("githubKeyId").is_none());
}

/// serialize→parse round-trips to the identical config
#[test]
fn serialize_then_parse_round_trips() {
    let migrated = AccountsConfig {
        version: 1,
        accounts: vec![Account {
            id: "a1".into(),
            label: "work".into(),
            provider: GitProviderId::Github,
            login: "octo".into(),
            remote_key_id: Some("123".into()),
            git_name: "Octo".into(),
            git_email: "o@x.com".into(),
            public_key: "ssh-ed25519 AAAA octo".into(),
            key_path: "/keys/a1".into(),
            token: Some("ghp_x".into()),
            created_at: "2025-01-01T00:00:00.000Z".into(),
            ..Default::default()
        }],
    };
    assert_eq!(parse_accounts_config(&plain(&serialize_accounts_config(&migrated))).unwrap(), migrated);
}

/// serialize skips a non-numeric remoteKeyId (old schema required a number)
#[test]
fn serialize_skips_a_non_numeric_remote_key_id() {
    let mut config = read(legacy_account());
    config.accounts[0].remote_key_id = Some("{not-a-number}".into());
    let out = serialize_accounts_config(&config);
    assert!(out["accounts"][0].get("githubKeyId").is_none());
    assert_eq!(out["accounts"][0]["githubLogin"], "octo");
}
