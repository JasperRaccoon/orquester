//! Port of apps/daemon/src/github-links/credential.test.ts
//!
//! Which stored GitHub token a link preview reads with: the workspace's bound account, then the owner's own account, then any GitHub account
//! with a token; never a tokenless or non-GitHub one.
use super::*;
use serde_json::json;

fn accounts() -> Vec<Value> {
    let account = |fields: Value| {
        let mut account = json!({ "gitName": "T", "gitEmail": "t@example.invalid", "publicKey": "ssh-ed25519 AAAA t", "createdAt": "2026-10-01T00:00:00.000Z" });
        json::spread(account.as_object_mut().unwrap(), &fields);
        account
    };
    vec![
        account(json!({ "id": "bb", "label": "bb", "provider": "bitbucket-cloud", "login": "acme", "keyPath": "/k/bb", "token": "bb-token", "email": "a@b.c" })),
        account(json!({ "id": "ssh-only", "label": "s", "provider": "github", "login": "acme", "keyPath": "/k/s" })),
        account(json!({ "id": "work", "label": "w", "provider": "github", "login": "worker", "keyPath": "/k/w", "token": "work-token" })),
        account(json!({ "id": "acme", "label": "a", "provider": "github", "login": "Acme", "keyPath": "/k/a", "token": "acme-token" })),
    ]
}

/// The account id and token chosen for `owner` among `accounts`.
async fn chosen(accounts: &[Value], owner: &str, preferred: Option<&str>) -> Option<(String, String)> {
    let root = rt::testing::temp_dir("orq-github-credential-");
    let config = root.write("accounts.json", json!({ "version": 1, "accounts": accounts }).to_string());
    let options = AccountsServiceOptions { refresh_known_hosts: Some(false), ..Default::default() };
    let service = AccountsService::new(config, root.join("keys"), options);
    let asked = GithubReadCredentialOptions { owner: owner.to_owned(), preferred_account_id: preferred.map(str::to_owned) };
    service.github_read_credential(&asked).await.unwrap().map(|chosen| (chosen.account_id, chosen.token))
}

/// "prefers the workspace's bound account, then the owner's, then any with a token"
#[rt::test]
async fn prefers_the_bound_account_then_the_owners_then_any_with_a_token() {
    let all = accounts();
    let credential = |id: &str, token: &str| Some((id.to_owned(), token.to_owned()));
    assert_eq!(chosen(&all, "acme", Some("work")).await, credential("work", "work-token"));
    assert_eq!(chosen(&all, "ACME", None).await, credential("acme", "acme-token"));
    assert_eq!(chosen(&all, "someone-else", None).await, credential("work", "work-token"));
    // A bound account without a token (or not GitHub) is passed over.
    assert_eq!(chosen(&all, "x", Some("ssh-only")).await.unwrap().0, "work");
    assert_eq!(chosen(&all, "x", Some("bb")).await.unwrap().0, "work");
}

/// "answers null when no GitHub account has a token"
#[rt::test]
async fn answers_none_when_no_github_account_has_a_token() {
    assert_eq!(chosen(&accounts()[..2], "acme", None).await, None);
    assert_eq!(chosen(&[], "acme", None).await, None);
}
