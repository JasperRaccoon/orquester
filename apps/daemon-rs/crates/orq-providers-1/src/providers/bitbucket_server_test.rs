//! Port of apps/daemon/src/providers/bitbucket-server.test.ts
use super::{BITBUCKET_SERVER_PROVIDER, server_version_supports_ed25519};
use crate::providers::types::{
    AccountUrlContext, CloneUrls, CredentialSpec, GitProvider, GitRemoteError, GitRemoteErrorKind, KeyUpload, ParsedRepo, ProviderCreds, ProviderIdentity,
    UrlContext,
};
use orq_root_5::account_error::AccountError;
use rt::fetch::{FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const BASE_URL: &str = "https://bb.corp.com/bitbucket";

fn ctx() -> UrlContext {
    UrlContext { base_url: Some(BASE_URL.into()), ssh_host: Some("bb.corp.com:7999".into()) }
}
fn repo(owner: &str, repo: &str) -> ParsedRepo {
    ParsedRepo { owner: owner.into(), repo: repo.into() }
}
fn parse(input: &str) -> Option<ParsedRepo> {
    BITBUCKET_SERVER_PROVIDER.parse_repo_url(input, &ctx())
}
fn creds(token: &str) -> ProviderCreds {
    ProviderCreds { token: token.into(), base_url: Some(BASE_URL.into()), ..Default::default() }
}
/// Answers every fetch with `respond()` as JSON until the guard goes.
fn stub(respond: impl Fn() -> (Value, ResponseInit) + 'static) -> FetchOverrideGuard {
    override_fetch(fetch_fn(move |_, _| {
        let (body, init) = respond();
        async move { Response::from_json(&body, init) }
    }))
}

/// parseRepoUrl accepts scm/ssh/browse/personal/shorthand forms anchored to the account
#[test]
fn parse_repo_url_accepts_every_form_of_the_account() {
    assert_eq!(parse("https://bb.corp.com/bitbucket/scm/PRJ/repo.git"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("ssh://git@bb.corp.com:7999/PRJ/repo.git"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("https://bb.corp.com/bitbucket/projects/PRJ/repos/repo/browse"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("https://bb.corp.com/bitbucket/users/jdoe/repos/site/browse"), Some(repo("~jdoe", "site")));
    assert_eq!(parse("PRJ/repo"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("~jdoe/site"), Some(repo("~jdoe", "site")));
    assert_eq!(parse("https://other-host.com/scm/PRJ/repo.git"), None);
    assert_eq!(parse("https://github.com/o/r"), None);
}

/// parseRepoUrl accepts the https form with the embedded username the Clone dialog copies
#[test]
fn parse_repo_url_accepts_the_clone_dialogs_username() {
    // DC's "Clone" button yields https://<username>@host/context/scm/KEY/slug.git
    assert_eq!(parse("https://jdoe@bb.corp.com/bitbucket/scm/PRJ/repo.git"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("https://jdoe@bb.corp.com/bitbucket/projects/PRJ/repos/repo/browse"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("https://jdoe@bb.corp.com/bitbucket/users/jdoe/repos/site/browse"), Some(repo("~jdoe", "site")));
    // Still anchored to this account's instance: userinfo can't smuggle in another host.
    assert_eq!(parse("https://bb.corp.com@evil.example.com/bitbucket/scm/PRJ/repo.git"), None);
}

/// pickCloneUrls tolerates name:'http' meaning https and missing ssh
#[rt::test]
async fn clone_urls_read_http_as_https_and_miss_ssh() {
    let clone = Rc::new(RefCell::new(json!([
        { "name": "http", "href": "https://fixture-user:fixture-secret@bb.corp.com/bitbucket/scm/PRJ/repo.git" },
        { "name": "ssh", "href": "ssh://git@bb.corp.com:7999/PRJ/repo.git" }
    ])));
    let answer = clone.clone();
    let _guard = stub(move || (json!({ "links": { "clone": *answer.borrow() } }), ().into()));
    let urls = async || BITBUCKET_SERVER_PROVIDER.clone_urls(&creds("fake"), &repo("PRJ", "repo")).await;
    assert_eq!(
        urls().await.unwrap(),
        CloneUrls { https: Some("https://bb.corp.com/bitbucket/scm/PRJ/repo.git".into()), ssh: Some("ssh://git@bb.corp.com:7999/PRJ/repo.git".into()) }
    );
    clone.replace(json!([{ "name": "http", "href": "https://h/scm/P/r.git" }]));
    assert_eq!(urls().await.unwrap(), CloneUrls { https: Some("https://h/scm/P/r.git".into()), ssh: None });
    clone.replace(json!([]));
    assert_eq!(urls().await.unwrap_err().downcast_ref::<AccountError>().unwrap().status, 502);
}

/// an SSH-only instance (HTTP(S) SCM disabled) still yields clone URLs and repo rows
#[rt::test]
async fn an_ssh_only_instance_yields_repo_rows() {
    let _guard = stub(|| {
        let body = json!({ "isLastPage": true, "values": [
            { "project": { "key": "PRJ" }, "slug": "repo", "public": false,
              "links": { "clone": [{ "name": "ssh", "href": "ssh://git@bb.corp.com:7999/PRJ/repo.git" }] } },
            { "project": { "key": "PRJ" }, "slug": "uncloneable", "links": { "clone": [] } }
        ] });
        (body, ().into())
    });
    let repos = BITBUCKET_SERVER_PROVIDER.list_repos(&creds("fake")).await.unwrap();
    let rows: Vec<_> = repos.iter().map(|repo| (&*repo.ssh_url, repo.https_url.as_deref(), &*repo.full_name)).collect();
    assert_eq!(rows, [("ssh://git@bb.corp.com:7999/PRJ/repo.git", None, "PRJ/repo")]);
}

/// Not in TS: `values` is spread as it comes, so a string is no failure (an object is), and `null` is an empty page.
#[rt::test]
async fn odd_values_read_as_in_js() {
    let values = Rc::new(RefCell::new(Value::Null));
    let answer = values.clone();
    let _guard = stub(move || (json!({ "isLastPage": true, "values": *answer.borrow() }), ().into()));
    for odd in [json!(null), json!(""), json!("no")] {
        values.replace(odd);
        assert_eq!(BITBUCKET_SERVER_PROVIDER.list_repos(&creds("fake")).await.unwrap(), []);
    }
    values.replace(json!({}));
    let error = BITBUCKET_SERVER_PROVIDER.list_repos(&creds("fake")).await.unwrap_err();
    assert_eq!(error.message(), "Spread syntax requires ...iterable[Symbol.iterator] to be a function");
}

/// ssh:// URLs parse against the baseUrl host when sshHost was never resolved
#[test]
fn ssh_urls_parse_against_the_base_url_host() {
    // A brand-new DC account has no repos yet, so no `ssh_host`, but the repo picker still hands us ssh:// URLs to clone.
    let no_ssh = UrlContext { ssh_host: None, ..ctx() };
    let parse = |input: &str| BITBUCKET_SERVER_PROVIDER.parse_repo_url(input, &no_ssh);
    assert_eq!(parse("ssh://git@bb.corp.com:7999/PRJ/repo.git"), Some(repo("PRJ", "repo")));
    assert_eq!(parse("ssh://git@bb.corp.com/~jdoe/site.git"), Some(repo("~jdoe", "site")));
    // Still anchored to this account's instance.
    assert_eq!(parse("ssh://git@evil.example.com:7999/PRJ/repo.git"), None);
}

/// resolveDcLogin trusts the instance's X-AUSERNAME over the typed username
#[rt::test]
async fn the_login_is_the_instances() {
    let header = Rc::new(RefCell::new(None::<&str>));
    let answer = header.clone();
    let _guard = stub(move || {
        let headers = answer.borrow().map(|name| ("X-AUSERNAME", name)).into_iter().collect::<Vec<_>>();
        (json!({}), ResponseInit { headers: headers.into(), ..Default::default() })
    });
    let identity = async |username: &str| {
        let creds = ProviderCreds { username: Some(username.into()), ..creds("fake") };
        BITBUCKET_SERVER_PROVIDER.get_identity(&creds).await
    };
    for (wire, typed, expected) in [(Some("jdoe"), "jdoe", "jdoe"), (Some("JDoe"), "jdoe", "JDoe"), (Some("j%20doe"), "j doe", "j doe"), (None, "jdoe", "jdoe")] {
        header.replace(wire);
        assert_eq!(identity(typed).await.unwrap().login, expected);
    }
    for wire in ["bob", "anonymous"] {
        header.replace(Some(wire));
        assert_eq!(identity("alice").await.unwrap_err().downcast_ref::<AccountError>().unwrap().status, 400);
    }
}

/// credential host includes non-standard ports
#[test]
fn credential_host_includes_the_port() {
    let spec = |url: UrlContext| BITBUCKET_SERVER_PROVIDER.credential_spec(&AccountUrlContext { url, login: "jdoe".into(), email: None }).unwrap();
    assert_eq!(spec(ctx()), CredentialSpec { host: "bb.corp.com".into(), username: "jdoe".into() });
    let with_port = UrlContext { base_url: Some("https://bb.corp.com:8443/bb".into()), ssh_host: None };
    assert_eq!(spec(with_port), CredentialSpec { host: "bb.corp.com:8443".into(), username: "jdoe".into() });
}

/// ed25519 version gate
#[test]
fn ed25519_version_gate() {
    assert!(server_version_supports_ed25519("10.4.0"));
    assert!(server_version_supports_ed25519("6.6.1"));
    assert!(!server_version_supports_ed25519("6.5.9"));
    assert!(server_version_supports_ed25519("garbage")); // unknown → assume modern
}

/// sshProbe uses the account sshHost and reports HTTPS-only when absent
#[test]
fn ssh_probe_uses_the_ssh_host() {
    let probe = |url: UrlContext| BITBUCKET_SERVER_PROVIDER.ssh_probe(&AccountUrlContext { url, login: "jdoe".into(), email: None });
    let found = probe(ctx()).unwrap();
    assert_eq!(found.target, "git@bb.corp.com");
    assert_eq!(found.port, Some(7999));
    assert!(probe(UrlContext { ssh_host: None, ..ctx() }).is_none());
}

/// sshProbe reports an ssh that could not connect as failed
#[test]
fn ssh_probe_reports_a_failed_connection() {
    let probe = BITBUCKET_SERVER_PROVIDER.ssh_probe(&AccountUrlContext { url: ctx(), login: "jdoe".into(), email: None }).unwrap();
    for text in [
        "ssh: connect to host bb.corp.com port 7999: Connection timed out",
        "ssh: Could not resolve hostname bb.corp.com: Name or service not known",
        "Host key verification failed.",
        "kex_exchange_identification: Connection closed by remote host",
        "Connection closed by 10.0.0.7 port 7999",
        "ssh_dispatch_run_fatal: Connection to 10.0.0.7 port 7999: message authentication code incorrect",
    ] {
        let probed = (probe.parse)(text);
        assert_eq!((probed.ok, probed.login, probed.message.as_deref()), (false, None, Some(text)));
    }
    let logged_in = "shell request failed on channel 0";
    let probed = (probe.parse)(logged_in);
    assert_eq!((probed.ok, probed.login.as_deref(), probed.message.as_deref()), (true, Some("jdoe"), Some(logged_in)));
}

/// SSH key uploads preserve manual fallback, duplicate and algorithm errors
#[rt::test]
async fn ssh_key_uploads_tell_errors_apart() {
    let answer = Rc::new(RefCell::new((401, "rejected")));
    let next = answer.clone();
    let _guard = stub(move || {
        let (status, message) = *next.borrow();
        (json!({ "errors": [{ "message": message }] }), status.into())
    });
    let upload = async || {
        let identity = ProviderIdentity { login: "me".into(), login_ref: None, name: "Me".into(), email: "me@example.invalid".into() };
        BITBUCKET_SERVER_PROVIDER.upload_ssh_key(&creds("t"), &identity, "ssh-ed25519 key", "test").await
    };
    for status in [401, 403] {
        answer.replace((status, "rejected"));
        let manual_url = Some(format!("{BASE_URL}/plugins/servlet/ssh/account/keys"));
        assert_eq!(upload().await.unwrap(), KeyUpload { key_id: None, manual_url });
    }
    for (status, detail, expected) in [(409, "duplicate", "already registered"), (400, "key algorithm rejected", "fall back to RSA-4096")] {
        answer.replace((status, detail));
        let error = upload().await.unwrap_err();
        let error = error.downcast_ref::<AccountError>().unwrap();
        assert_eq!(error.status, i64::from(status));
        assert!(error.message.contains(expected), "{}", error.message);
    }
    answer.replace((500, "rejected"));
    let error = upload().await.unwrap_err();
    let error = error.downcast_ref::<GitRemoteError>().unwrap();
    assert_eq!((error.status, error.http_status, error.kind), (502, Some(500), GitRemoteErrorKind::Upstream));
}
