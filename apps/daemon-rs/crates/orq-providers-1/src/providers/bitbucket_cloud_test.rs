//! Port of apps/daemon/src/providers/bitbucket-cloud.test.ts
use super::BITBUCKET_CLOUD_PROVIDER;
use crate::providers::types::{
    AccountUrlContext, CloneUrls, CredentialSpec, GitProvider, GitRemoteError, GitRemoteErrorKind, ParsedRepo, ProviderCreds, ProviderIdentity, UrlContext,
};
use orq_root_5::account_error::AccountError;
use rt::fetch::{Headers, Response, fetch_fn, override_fetch};
use rt::json::Value;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn repo(owner: &str, repo: &str) -> ParsedRepo {
    ParsedRepo { owner: owner.into(), repo: repo.into() }
}
fn parse(input: &str) -> Option<ParsedRepo> {
    BITBUCKET_CLOUD_PROVIDER.parse_repo_url(input, &UrlContext::default())
}
fn with_token(token: &str) -> ProviderCreds {
    ProviderCreds { token: token.into(), ..Default::default() }
}
/// Each request's URL and Authorization header.
type Seen = Rc<RefCell<Vec<(String, Option<String>)>>>;
/// Answers every fetch with `respond(url)` as JSON until the guard goes.
fn stub(respond: impl Fn(&str) -> Value + 'static) -> (rt::fetch::FetchOverrideGuard, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let guard = override_fetch(fetch_fn(move |url, init| {
        let auth = Headers::new(init.headers).unwrap().get("authorization").map(str::to_owned);
        let answer = Response::from_json(&respond(&url), ());
        log.borrow_mut().push((url, auth));
        async move { answer }
    }));
    (guard, seen)
}

/// parseRepoUrl accepts bitbucket.org https/ssh (old + new host)/shorthand
#[test]
fn parse_repo_url_accepts_https_ssh_and_shorthand() {
    for input in ["https://bitbucket.org/ws/r", "git@bitbucket.org:ws/r.git", "git@ssh.bitbucket.org:ws/r.git", "ws/r"] {
        assert_eq!(parse(input), Some(repo("ws", "r")), "{input}");
    }
    assert_eq!(parse("https://github.com/o/r"), None);
}

/// parseRepoUrl accepts the https form with the embedded username the Clone dialog copies
#[test]
fn parse_repo_url_accepts_the_clone_dialogs_username() {
    // Bitbucket Cloud's "Clone" button yields https://<nickname>@bitbucket.org/ws/r.git
    assert_eq!(parse("https://jdoe@bitbucket.org/ws/r.git"), Some(repo("ws", "r")));
    assert_eq!(parse("https://x-bitbucket-api-token-auth@bitbucket.org/ws/r"), Some(repo("ws", "r")));
    // The userinfo segment must not let another host through.
    assert_eq!(parse("https://bitbucket.org@evil.com/ws/r"), None);
}

/// cloneUrls always emits the NEW ssh host
#[rt::test]
async fn clone_urls_emits_the_new_ssh_host() {
    assert_eq!(
        BITBUCKET_CLOUD_PROVIDER.clone_urls(&with_token("t"), &repo("ws", "r")).await.unwrap(),
        CloneUrls { ssh: Some("git@ssh.bitbucket.org:ws/r.git".into()), https: Some("https://bitbucket.org/ws/r.git".into()) }
    );
}

/// toCloudRepoSummary rewrites the API's (possibly stale) ssh host and maps fields
#[rt::test]
async fn repo_summary_rewrites_the_ssh_host() {
    let row = json!({
        "full_name": "ws/r",
        "slug": "r",
        "is_private": true,
        "mainbranch": { "name": "main" },
        "description": null,
        "links": {
            "clone": [
                { "name": "https", "href": "https://user@bitbucket.org/ws/r.git" },
                { "name": "ssh", "href": "git@bitbucket.org:ws/r.git" }
            ]
        }
    });
    let (_guard, _) =
        stub(move |url| if url.contains("/user/workspaces") { json!({ "values": [{ "workspace": { "slug": "ws" } }] }) } else { json!({ "values": [row] }) });
    let repos = BITBUCKET_CLOUD_PROVIDER.list_repos(&with_token("listing-fixture")).await.unwrap();
    let s = &repos[0];
    assert_eq!(s.ssh_url, "git@ssh.bitbucket.org:ws/r.git");
    assert_eq!(s.https_url.as_deref(), Some("https://bitbucket.org/ws/r.git")); // credentials stripped from href
    assert_eq!(s.full_name, "ws/r");
    assert_eq!(s.owner, "ws");
    assert!(s.private);
    assert_eq!(s.default_branch, "main");
}

/// credentialSpec uses the static token username; sshProbe parses the Cloud greeting
#[test]
fn credential_spec_and_ssh_probe() {
    let ctx = AccountUrlContext { login: "nick".into(), ..Default::default() };
    assert_eq!(
        BITBUCKET_CLOUD_PROVIDER.credential_spec(&ctx).unwrap(),
        CredentialSpec { host: "bitbucket.org".into(), username: "x-bitbucket-api-token-auth".into() }
    );
    let probe = BITBUCKET_CLOUD_PROVIDER.ssh_probe(&ctx).unwrap();
    assert_eq!(probe.target, "git@ssh.bitbucket.org");
    assert!((probe.parse)("authenticated via ssh key.\nYou can use git to connect to Bitbucket. logged in as nick.").ok);
}

/// SSH key uploads distinguish duplicate keys from authentication and upstream errors
#[rt::test]
async fn ssh_key_uploads_tell_errors_apart() {
    let status = Rc::new(Cell::new(409));
    let answer = status.clone();
    let _guard = override_fetch(fetch_fn(move |_, _| {
        let status = answer.get();
        async move { Response::from_json(&json!({}), status) }
    }));
    let upload = async || {
        let creds = ProviderCreds { token: "t".into(), email: Some("me@example.invalid".into()), ..Default::default() };
        let identity = ProviderIdentity { login: "me".into(), login_ref: None, name: "Me".into(), email: "me@example.invalid".into() };
        BITBUCKET_CLOUD_PROVIDER.upload_ssh_key(&creds, &identity, "ssh-ed25519 key", "test").await.unwrap_err()
    };
    let error = upload().await;
    let error = error.downcast_ref::<AccountError>().unwrap();
    assert_eq!(error.status, 409);
    assert!(error.message.contains("identical SSH key is already registered"));
    for (http_status, mapped_status, kind) in [(401, 400, GitRemoteErrorKind::Auth), (500, 502, GitRemoteErrorKind::Upstream)] {
        status.set(http_status);
        let error = upload().await;
        let error = error.downcast_ref::<GitRemoteError>().unwrap();
        assert_eq!((error.http_status, error.status, error.kind), (Some(i64::from(http_status)), mapped_status, kind));
    }
}

/// pagination follows a next link only on the API's own origin; credentials never go elsewhere (S-M4)
#[rt::test]
async fn pagination_never_leaves_the_api() {
    let (_guard, seen) = stub(|url| {
        if url.contains("/user/workspaces") {
            json!({ "values": [{ "workspace": { "slug": "ws" } }], "next": "https://evil.example/2.0/steal?page=2" })
        } else {
            json!({ "values": [] })
        }
    });
    let error = BITBUCKET_CLOUD_PROVIDER.list_repos(&with_token("secret-token-0")).await.unwrap_err();
    assert!(error.is::<GitRemoteError>());
    assert!(seen.borrow().iter().all(|(url, _)| url.starts_with("https://api.bitbucket.org/2.0/")), "{seen:?}");

    // Lookalikes are refused too: another scheme, userinfo, a sibling path.
    for next in [
        "http://api.bitbucket.org/2.0/x",
        "https://user@api.bitbucket.org/2.0/x",
        "https://api.bitbucket.org.evil.example/2.0/x",
        "https://api.bitbucket.org/internal/x",
    ] {
        let (_guard, seen) = stub(move |_| json!({ "values": [{ "workspace": { "slug": "ws" } }], "next": next }));
        let error = BITBUCKET_CLOUD_PROVIDER.list_repos(&with_token(&format!("secret-token-{next}"))).await.unwrap_err();
        assert!(error.is::<GitRemoteError>(), "{next}");
        assert_eq!(seen.borrow().len(), 1, "{next}");
    }
}

/// pagination on the API's own origin is followed
#[rt::test]
async fn pagination_on_the_api_is_followed() {
    let (_guard, seen) = stub(|url| {
        if url.contains("/user/workspaces") && !url.contains("page=2") {
            json!({ "values": [{ "workspace": { "slug": "ws" } }], "next": "https://api.bitbucket.org/2.0/user/workspaces?page=2" })
        } else {
            json!({ "values": [] })
        }
    });
    BITBUCKET_CLOUD_PROVIDER.list_repos(&with_token("pagination-fixture")).await.unwrap();
    assert!(seen.borrow().iter().any(|(url, _)| url == "https://api.bitbucket.org/2.0/user/workspaces?page=2"), "{seen:?}");
}
