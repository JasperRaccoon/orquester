//! Port of apps/daemon/src/providers/bitbucket-server.ts
//!
//! Bitbucket Server / Data Center ("Bitbucket Enterprise").
//!
//! Everything is instance-relative: `creds.base_url` carries the scheme, host, optional port and any context path
//! (`https://bb.corp.com/bitbucket`). REST lives under `{base}/rest/api/1.0` (plus `{base}/rest/ssh/1.0` for keys) and is
//! authenticated with `Authorization: Bearer <http access token>`: DC 10.x disables Basic auth by default, and Bearer works for
//! personal *and* project/repo tokens.
//!
//! Two DC-specific invariants:
//! - **Never derive clone URLs.** Admins can move the SSH endpoint to a different host/port and the HTTPS URL carries the context
//!   path, so URLs always come from `links.clone[]` (see `pick_clone_urls`).
//! - **TLS may be internal-CA/self-signed.** Every fetch goes through an undici `Agent` seeded with the account's PEM bundle when
//!   `ca_cert_path` is set.
use super::rate_gate::{HostRateGateOptions, RequestMode, rate_gate_for};
use super::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, CredentialSpec, FoundSshKey, GitProvider, GitRemoteError,
    GitRemoteErrorKind, KeyUpload, POLL_PAGE_SIZE, ParsedRepo, ProviderCreds, ProviderIdentity, PullRequestInfo, PullRequestState, ReleaseInfo, SshProbe,
    SshProbeResult, UrlContext, is_object, key_body, read_of_null, retry_after_ms, ssh_failure_line,
};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{OwnerKind, OwnerSummary, RepoSummary, RepoVisibility};
use orq_root_5::account_error::AccountError;
use rt::fetch::{Headers, RequestInit, Response};
use rt::json::{self, Value};
use rt::tls::TlsOptions;
use rt::undici::{Agent, AgentOptions, ConnectorOptions};
use rt::uri::{decode_uri_component, encode_uri_component};
use rt::url::Url;
use rt::{Regex, num, str16};
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// The git trigger's DC listing reads at most this many OPEN pull requests per poll.
const DC_OPEN_PULLS_CAP: usize = 200;
/// …and looks up at most this many PRs it last saw open that the listings no longer hold.
const DC_KNOWN_OPEN_LOOKUPS: usize = 25;

const SCOPES: &str = "an HTTP access token with Repository write (and Project read) permission";

/// What `ssh` prints when it could not connect, verify the host or log in. DC's "shell request failed" is not one of them: it
/// follows a successful login.
fn ssh_failure() -> &'static Regex {
    rt::re!(
        r"denied|refused|unable|error|connect to host|could not resolve|timed out|timeout, server|verification failed|connection (?:closed|reset) by|kex_exchange_identification|ssh_dispatch_run_fatal|invalid format|too many authentication failures",
        "i"
    )
}

fn without_trailing_slashes(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// Deep link to the instance's per-user SSH keys page (manual-upload fallback).
fn manual_keys_url(base_url: &str) -> String {
    format!("{}/plugins/servlet/ssh/account/keys", without_trailing_slashes(base_url))
}

/// Normalized instance base URL (no trailing slash); 400 when unset.
fn base(base_url: Option<&str>) -> rt::Result<&str> {
    match json::non_empty(base_url) {
        Some(base_url) => Ok(without_trailing_slashes(base_url)),
        None => Err(AccountError::new(400, "The Bitbucket Server base URL is required.").into()),
    }
}

thread_local! {
    /// Per-account CA bundle → undici dispatcher, by `ca_cert_path`: the PEM is immutable for an account's lifetime (a reconnect
    /// mints a new account id, so a new path), and a fresh Agent per call would re-read the file and do a full TLS handshake on
    /// every REST call/pagination page instead of pooling connections. Entries are released via [`invalidate_dispatcher`] when the
    /// account (and its `.ca.pem`) is removed.
    static DISPATCHER_CACHE: RefCell<HashMap<String, Agent>> = RefCell::default();
}

/// `None` means "system CAs".
async fn dispatcher_for(ca_cert_path: Option<&str>) -> rt::Result<Option<Agent>> {
    let Some(ca_cert_path) = json::non_empty(ca_cert_path) else { return Ok(None) };
    let cached = DISPATCHER_CACHE.with_borrow(|cache| cache.get(ca_cert_path).cloned());
    if cached.is_some() {
        return Ok(cached);
    }
    let Ok(ca) = rt::fs::read_file_to_string(ca_cert_path).await else {
        return Err(AccountError::new(
            500,
            "This account's CA certificate file is missing or unreadable — reconnect the account and paste the PEM bundle again.",
        )
        .into());
    };
    let connect = ConnectorOptions { tls: TlsOptions { ca: vec![ca], ..Default::default() }, ..Default::default() };
    let agent = Agent::new(AgentOptions { connect: connect.into(), ..Default::default() });
    DISPATCHER_CACHE.with_borrow_mut(|cache| cache.insert(ca_cert_path.to_owned(), agent.clone()));
    Ok(Some(agent))
}

/// Drop (and close) the pooled dispatcher for a removed account's CA bundle.
pub fn invalidate_dispatcher(ca_cert_path: &str) {
    let agent = DISPATCHER_CACHE.with_borrow_mut(|cache| cache.remove(ca_cert_path));
    if let Some(agent) = agent {
        agent.close().detach();
    }
}

/// OpenSSL/Node verification codes that mean "we don't trust this certificate".
const TLS_ERROR_CODES: [&str; 9] = [
    "CERT_HAS_EXPIRED",
    "CERT_NOT_YET_VALID",
    "CERT_UNTRUSTED",
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "ERR_TLS_CERT_ALTNAME_INVALID",
    "SELF_SIGNED_CERT_IN_CHAIN",
    "UNABLE_TO_GET_ISSUER_CERT",
    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
];

/// First `code` found on the error or anywhere down its `cause` chain.
fn error_code(error: &rt::Error) -> Option<&str> {
    std::iter::successors(Some(error), |error| error.cause()).take(5).find_map(|error| error.code())
}

/// Turn a rejected `fetch` into something a user can act on. Every transport failure is `TypeError: fetch failed` with the real
/// reason on its `cause`, so a self-signed/internal-CA instance (the most common v1 DC setup) would otherwise read as a bare "fetch
/// failed" with no pointer to the per-account CA field that fixes it.
fn describe_fetch_failure(error: &rt::Error) -> String {
    match json::non_empty(error_code(error)) {
        Some(code) if TLS_ERROR_CODES.contains(&code) => format!(
            "TLS verification failed ({code}) — if the instance uses a self-signed or internal-CA certificate, add its CA certificate (PEM) to this account."
        ),
        Some(code) => format!("{code} — could not reach the instance (check the base URL, DNS, VPN and firewall)."),
        None => error.message().to_owned(),
    }
}

/// `fetch` with the transport failure mapped to an actionable [`AccountError`].
async fn dc_fetch(url: &str, init: RequestInit) -> rt::Result<Response> {
    rt::fetch(url, init)
        .await
        .map_err(|error| AccountError::new(502, format!("Bitbucket Server request failed: {}", describe_fetch_failure(&error))).into())
}

/// Authenticated DC REST call returning the decoded body (`Null` without one) and response headers; every non-2xx fails with a
/// [`GitRemoteError`].
///
/// Every call goes through the instance-and-account rate gate: DC rate limiting is an admin-configured token bucket, and a poll
/// pages through up to ~30 requests, so after a 429 the rest wait out one shared pause instead of each retrying into it.
async fn dc_request(creds: &ProviderCreds, method: &str, path: &str, body: Option<&Value>, mode: RequestMode) -> rt::Result<(Value, Headers)> {
    let url = Url::parse(base(creds.base_url.as_deref())?)?;
    let gate = rate_gate_for(url.host(), &format!("Bitbucket Server ({})", url.host()), Some(creds), HostRateGateOptions::default());
    gate.run(mode, || dc_request_once(creds, method, path, body)).await
}

async fn dc_request_once(creds: &ProviderCreds, method: &str, path: &str, body: Option<&Value>) -> rt::Result<(Value, Headers)> {
    let dispatcher = dispatcher_for(creds.ca_cert_path.as_deref()).await?;
    // Bearer works for personal AND project/repo tokens, and survives DC 10.x instances that disable Basic auth.
    let mut headers = vec![
        ("Authorization", format!("Bearer {}", creds.token)),
        ("Accept", "application/json".to_owned()),
        ("User-Agent", "orquester".to_owned()),
    ];
    if body.is_some() {
        headers.push(("Content-Type", "application/json".to_owned()));
    }
    let init = RequestInit {
        method: Some(method.to_owned()),
        headers: headers.into(),
        body: body.map(json::stringify).into(),
        dispatcher: dispatcher.map(Into::into),
        ..Default::default()
    };
    let response = dc_fetch(&format!("{}{path}", base(creds.base_url.as_deref())?), init).await?;
    let status = response.status();
    if !response.ok() {
        let text = response.text().await.unwrap_or_default();
        let text = str16::slice(&text, 0, 300);
        if status == 403 && rt::re!(r"Basic Authentication has been disabled", "i").test(&text) {
            let message = "The instance rejected Basic auth — this is unexpected since Orquester uses Bearer; check for a proxy rewriting the Authorization header.";
            return Err(GitRemoteError::new(502, message, GitRemoteErrorKind::Auth).with_http_status(403).into());
        }
        if status == 429 {
            let message = format!("Bitbucket Server {method} {path} → 429: rate limited. {text}");
            let wait = retry_after_ms(response.header("retry-after"), None);
            return Err(GitRemoteError::new(429, message, GitRemoteErrorKind::RateLimited).with_http_status(429).with_retry_after_ms(wait).into());
        }
        let unauthorized = status == 401 || status == 403;
        let hint = if unauthorized { format!(" (check the token: {SCOPES})") } else { String::new() };
        let kind = match status {
            401 | 403 => GitRemoteErrorKind::Auth,
            404 => GitRemoteErrorKind::NotFound,
            _ => GitRemoteErrorKind::Upstream,
        };
        let message = format!("Bitbucket Server {method} {path} → {status}{hint}. {text}");
        return Err(GitRemoteError::new(if unauthorized { 400 } else { 502 }, message, kind).with_http_status(i64::from(status)).into());
    }
    let data = if status == 204 { Value::Null } else { response.json().await? };
    Ok((data, response.headers().clone()))
}

/// Authenticated DC REST call for a waiting user; fails with a [`GitRemoteError`] on a non-2xx.
async fn dc(creds: &ProviderCreds, method: &str, path: &str, body: Option<&Value>) -> rt::Result<Value> {
    Ok(dc_request(creds, method, path, body, RequestMode::Interactive).await?.0)
}

/// DC pagination: {values, isLastPage, nextPageStart}.
async fn dc_all(creds: &ProviderCreds, path: &str) -> rt::Result<Vec<Value>> {
    let sep = if path.contains('?') { '&' } else { '?' };
    let mut out = Vec::new();
    let mut start = "0".to_owned();
    loop {
        let mut page = dc(creds, "GET", &format!("{path}{sep}limit=100&start={start}"), None).await?;
        match page.get_mut("values").map(Value::take) {
            None | Some(Value::Null) => {}
            Some(Value::Array(values)) => out.extend(values),
            // Spread like any iterable, one character at a time: rows with nothing in them.
            Some(Value::String(text)) => out.extend(text.chars().map(|c| Value::from(c.to_string()))),
            Some(_) => return Err(rt::Error::type_error("Spread syntax requires ...iterable[Symbol.iterator] to be a function")),
        }
        let next = page.get("nextPageStart").filter(|next| !next.is_null());
        match next {
            Some(next) if json::get_bool(&page, &["isLastPage"]) == Some(false) => start = json::string(next),
            _ => return Ok(out),
        }
    }
}

/// Unauthenticated instance probe answering the server version; also used at connect time for context-path validation (a wrong
/// context path 404s here before the token is ever sent).
pub async fn probe_server(base_url: &str, ca_cert_path: Option<&str>) -> rt::Result<String> {
    let init = RequestInit {
        headers: [("Accept", "application/json"), ("User-Agent", "orquester")].into(),
        dispatcher: dispatcher_for(ca_cert_path).await?.map(Into::into),
        ..Default::default()
    };
    let url = format!("{}/rest/api/1.0/application-properties", without_trailing_slashes(base_url));
    // 400 (not 502): every failure here (untrusted certificate, wrong host) is fixed by the user editing the connect form (CA
    // field / base URL).
    let response =
        rt::fetch(url, init).await.map_err(|error| AccountError::new(400, format!("Could not reach the instance: {}", describe_fetch_failure(&error))))?;
    if !response.ok() {
        return Err(AccountError::new(
            400,
            format!(
                "Not a reachable Bitbucket Server/Data Center at this base URL (application-properties → {}). Check the URL — including any context path like /bitbucket.",
                response.status()
            ),
        )
        .into());
    }
    let props = response.json().await.unwrap_or_else(|_| json!({}));
    if props.is_null() {
        return Err(read_of_null("version"));
    }
    Ok(defined_text(props.get("version")).unwrap_or_default())
}

/// ed25519 host/user keys need Server ≥ 6.6; older instances get RSA-4096.
pub fn server_version_supports_ed25519(version: &str) -> bool {
    let Some(found) = rt::re!(r"^(\d+)\.(\d+)").exec(version) else { return true };
    let (major, minor) = (num::number(found.str(1)), num::number(found.str(2)));
    major > 6.0 || (major == 6.0 && minor >= 6.0)
}

/// `String(value)`, `None` for null and undefined (`value ?? …`).
fn defined_text(value: Option<&Value>) -> Option<String> {
    value.filter(|value| !value.is_null()).map(json::string)
}

/// Read the HTTPS + SSH clone URLs out of a DC repo's `links.clone[]`. DC labels the HTTPS entry `name: "http"` even when the href
/// is https; it omits the `ssh` entry when the admin disabled SSH (→ HTTPS-only) and the `http` entry when the admin disabled
/// HTTP(S) SCM hosting instance-wide (→ SSH-only). Either transport may therefore be absent. Credentials the API embeds in the href
/// (`https://jdoe@host/...`) are stripped: git gets them from the credential store instead. As in TS, a `clone` that is no list, or
/// a `null` in it before the entry looked for, fails.
fn read_clone_urls(repo: &Value) -> rt::Result<CloneUrls> {
    let clone = match json::get(repo, &["links", "clone"]) {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(clone)) => clone,
        Some(_) => return Err(rt::Error::type_error("clone.find is not a function")),
    };
    let href = |names: &[&str]| -> rt::Result<Option<String>> {
        for entry in clone {
            if entry.is_null() {
                return Err(read_of_null("name"));
            }
            if json::get_str(entry, &["name"]).is_some_and(|name| names.contains(&name)) {
                return Ok(json::get_str(entry, &["href"]).map(str::to_owned));
            }
        }
        Ok(None)
    };
    let https = href(&["http", "https"])?.filter(|https| !https.is_empty());
    let ssh = href(&["ssh"])?;
    Ok(CloneUrls { ssh, https: https.map(|https| rt::re!(r"^(https?://)[^@/]*@").replace(&https, "$1")) })
}

/// [`read_clone_urls`] for callers that need a usable transport (the clone path). Fails only when the repo exposes neither HTTPS
/// nor SSH.
fn pick_clone_urls(repo: &Value) -> rt::Result<CloneUrls> {
    let urls = read_clone_urls(repo)?;
    if urls.https.is_none() && json::non_empty(urls.ssh.as_deref()).is_none() {
        return Err(AccountError::new(502, "The repository exposes no clone URL (neither HTTP(S) nor SSH).").into());
    }
    Ok(urls)
}

/// Escape a literal string for embedding in a RegExp source.
fn escape_re(value: &str) -> String {
    rt::re!(r"[.*+?^${}()|[\]\\]", "g").replace(value, r"\$&")
}

/// RegExp source matching this account's base URL, with an optional `user@` userinfo segment allowed right after the scheme (DC's
/// Clone dialog emits `https://<username>@host/context/scm/...`). The host itself stays literal, so userinfo can never stand in for
/// a different instance.
fn base_url_pattern(base_url: &str) -> String {
    let trimmed = without_trailing_slashes(base_url);
    match rt::re!(r"^(https?://)([\s\S]*)$", "i").exec(trimmed) {
        Some(found) => format!("{}(?:[^@/]+@)?{}", escape_re(found.str(1)), escape_re(found.str(2))),
        None => escape_re(trimmed),
    }
}

/// The owner and repo `pattern` (case-insensitive) captures from `input`.
fn match_repo(pattern: &str, input: &str) -> Option<ParsedRepo> {
    let pattern = Regex::new(pattern, "i").ok()?;
    pattern.exec(input).map(|found| ParsedRepo { owner: found.str(1).to_owned(), repo: found.str(2).to_owned() })
}

/// Parse the DC repo forms, anchored to *this* account's instance so a URL from another host (or another provider) is rejected
/// rather than mis-cloned: `{base}/scm/KEY/slug.git`, `{base}/projects/KEY/repos/slug/browse`,
/// `{base}/users/name/repos/slug/browse` (→ personal project `~name`), `ssh://git@{sshHost}/KEY/slug.git`, and the `KEY/slug` /
/// `~user/slug` shorthand.
///
/// The HTTPS forms tolerate the `<username>@` userinfo segment DC's Clone dialog embeds; it is ignored (git gets credentials from
/// the credential store), and it cannot smuggle in a foreign host because the instance host still has to match.
fn parse_server_repo_url(input: &str, ctx: &UrlContext) -> Option<ParsedRepo> {
    const PART: &str = "[A-Za-z0-9._-]+";
    let trimmed = str16::trim(input);
    if let Some(short) = rt::re!(r"^(~?[A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)$").exec(trimmed) {
        return Some(ParsedRepo { owner: short.str(1).to_owned(), repo: short.str(2).to_owned() });
    }
    let base = base_url_pattern(json::non_empty(ctx.base_url.as_deref())?);
    let scm = format!(r"^{base}/scm/(~?{PART})/({PART}?)(?:\.git)?/?$");
    let project = format!("^{base}/projects/({PART})/repos/({PART})/browse");
    let personal = format!("^{base}/users/({PART})/repos/({PART})/browse");
    if let Some(found) = match_repo(&scm, trimmed).or_else(|| match_repo(&project, trimmed)) {
        return Some(found);
    }
    if let Some(ParsedRepo { owner, repo }) = match_repo(&personal, trimmed) {
        return Some(ParsedRepo { owner: format!("~{owner}"), repo });
    }
    // ssh:// URLs are anchored to the account's SSH host when one was resolved, and otherwise to the instance host from `base_url`:
    // a brand-new DC account has no repo to read `ssh_host` off yet, but our own repo picker still hands out ssh:// URLs to clone.
    // Any port on those hosts is accepted (DC's SSH endpoint defaults to 7999 but admins move it).
    ssh_candidate_hosts(ctx).iter().find_map(|host| {
        let ssh = format!(r"^ssh://(?:[^@/]+@)?{}(?::\d+)?/(~?{PART})/({PART}?)(?:\.git)?$", escape_re(host));
        match_repo(&ssh, trimmed)
    })
}

/// Hostnames an ssh:// clone URL for this account may legitimately point at.
fn ssh_candidate_hosts(ctx: &UrlContext) -> IndexSet<String> {
    let ssh_host = ctx.ssh_host.as_deref().map(|host| host.split(':').next().unwrap_or_default().to_owned());
    // An unparseable base URL: the scm/browse patterns already rejected it.
    let instance = ctx.base_url.as_deref().and_then(|base_url| Url::parse(base_url).ok()).map(|url| url.hostname().to_owned());
    ssh_host.into_iter().chain(instance).filter(|host| !host.is_empty()).collect()
}

/// Map one DC repo JSON object to the wire [`RepoSummary`], or `None` when the repo exposes no clone transport at all. Deliberately
/// not a failure: one odd repo must not fail the whole listing (and with it the repo picker).
fn to_server_repo_summary(repo: &Value) -> rt::Result<Option<RepoSummary>> {
    let project_key = defined_text(json::get(repo, &["project", "key"])).unwrap_or_default();
    let slug = defined_text(repo.get("slug")).unwrap_or_default();
    let CloneUrls { ssh, https } = read_clone_urls(repo)?;
    let Some(primary) = ssh.or_else(|| https.clone()).filter(|primary| !primary.is_empty()) else { return Ok(None) };
    Ok(Some(RepoSummary {
        full_name: format!("{project_key}/{slug}"),
        owner: project_key,
        name: slug,
        private: json::get_bool(repo, &["public"]) != Some(true),
        // HTTPS-only instances (SSH disabled) still need a usable clone URL here.
        ssh_url: primary,
        https_url: https,
        // DC's repo JSON carries no default branch (it needs a second call per repo).
        default_branch: String::new(),
        description: defined_text(repo.get("description")),
    }))
}

/// Resolve the account login from DC's `X-AUSERNAME` response header (the user the request was actually authenticated as),
/// cross-checked against the username the user typed. Fails when the token belongs to someone else, or when the instance served the
/// request anonymously (public instance + bad token). Falls back to the typed username when the header is absent.
fn resolve_dc_login(header_value: Option<&str>, typed_username: &str) -> rt::Result<String> {
    let Some(header_value) = json::non_empty(header_value) else { return Ok(typed_username.to_owned()) };
    let authenticated = str16::trim(header_value);
    // DC percent-encodes non-ASCII usernames in the header; one that is not percent-encoded is used verbatim.
    let authenticated = decode_uri_component(authenticated).unwrap_or_else(|_| authenticated.to_owned());
    if authenticated.is_empty() || authenticated.to_lowercase() == "anonymous" {
        return Err(AccountError::new(
            400,
            "The instance served this request anonymously — the token was not accepted. Check that it is a valid HTTP access token for this instance.",
        )
        .into());
    }
    if authenticated.to_lowercase() != str16::trim(typed_username).to_lowercase() {
        return Err(AccountError::new(
            400,
            format!(
                "This token authenticates as \"{authenticated}\", but the username entered is \"{typed_username}\". Use that username, or a token belonging to \"{typed_username}\"."
            ),
        )
        .into());
    }
    Ok(authenticated)
}

/// Map one DC pull request JSON object to [`PullRequestInfo`].
fn to_server_pull_request(pr: &Value) -> rt::Result<PullRequestInfo> {
    let text = |path: &[&str]| json::get_str(pr, path).unwrap_or_default().to_owned();
    let user = |field: &str| json::non_empty(json::get_str(pr, &["author", "user", field]));
    Ok(PullRequestInfo {
        number: json::get_num(pr, &["id"]).unwrap_or(0.0) as i64,
        title: text(&["title"]),
        body: text(&["description"]),
        url: text(&["links", "self", "0", "href"]),
        author: user("name").or_else(|| user("slug")).or_else(|| user("displayName")).unwrap_or_default().to_owned(),
        head: text(&["fromRef", "displayId"]),
        base: text(&["toRef", "displayId"]),
        head_sha: text(&["fromRef", "latestCommit"]),
        state: match json::get_str(pr, &["state"]) {
            Some("OPEN") => PullRequestState::Open,
            Some("MERGED") => PullRequestState::Merged,
            _ => PullRequestState::Closed,
        },
        updated_at: match json::get_num(pr, &["updatedDate"]) {
            Some(updated) => rt::date::Date::new(updated).to_iso_string()?,
            None => String::new(),
        },
    })
}

/// Bitbucket Server / Data Center.
#[derive(Clone, Copy, Debug, Default)]
pub struct BitbucketServerProvider;

/// The provider's one instance (`bitbucketServerProvider`).
pub static BITBUCKET_SERVER_PROVIDER: BitbucketServerProvider = BitbucketServerProvider;

#[async_trait(?Send)]
impl GitProvider for BitbucketServerProvider {
    /// The identity comes from the *instance*, not from what the user typed: DC echoes the authenticated user in `X-AUSERNAME` on
    /// every REST response, and any authenticated user can read any other user's profile, so trusting the typed username would
    /// happily create an account for "alice" out of Bob's token (SSH key uploaded to Bob, HTTPS credential line rejected, and the
    /// set-token "this token authenticates as X" guard silently defeated).
    async fn get_identity(&self, creds: &ProviderCreds) -> rt::Result<ProviderIdentity> {
        let Some(username) = json::non_empty(creds.username.as_deref()) else {
            return Err(AccountError::new(400, "The Bitbucket Server username is required.").into());
        };
        let path = format!("/rest/api/1.0/users/{}", encode_uri_component(username));
        let (user, headers) = dc_request(creds, "GET", &path, None, RequestMode::Interactive).await?;
        let login = resolve_dc_login(headers.get("x-ausername"), username)?;
        Ok(ProviderIdentity {
            login_ref: Some(defined_text(user.get("slug")).unwrap_or_else(|| login.clone())),
            name: defined_text(user.get("displayName")).unwrap_or_else(|| login.clone()),
            email: defined_text(user.get("emailAddress")).unwrap_or_default(),
            login,
        })
    }

    /// DC tokens are documented as unable to "update user account details" and behavior varies by instance, so a 401/403 is not
    /// fatal: fall back to the manual paste page and let the key confirmation verify it later.
    async fn upload_ssh_key(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, public_key: &str, _label: &str) -> rt::Result<KeyUpload> {
        let error = match dc(creds, "POST", "/rest/ssh/1.0/keys", Some(&json!({ "text": public_key }))).await {
            Ok(key) => return Ok(KeyUpload { key_id: key.get("id").map(json::string), manual_url: None }),
            Err(error) => error,
        };
        if let Some(remote) = error.downcast_ref::<GitRemoteError>() {
            match remote.http_status {
                Some(401 | 403) => return Ok(KeyUpload { key_id: None, manual_url: Some(manual_keys_url(base(creds.base_url.as_deref())?)) }),
                Some(409) => return Err(AccountError::new(409, "This SSH key is already registered on the instance.").into()),
                Some(400) if rt::re!(r"algorithm|key type|key length|too short|bits", "i").test(&remote.message) => {
                    return Err(AccountError::new(
                        400,
                        "The instance rejected the key algorithm/length (admin policy). Reconnect — Orquester will fall back to RSA-4096.",
                    )
                    .into());
                }
                _ => {}
            }
        }
        Err(error)
    }

    async fn find_ssh_key(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, public_key: &str) -> rt::Result<Option<FoundSshKey>> {
        let body = key_body(public_key);
        let keys = dc_all(creds, "/rest/ssh/1.0/keys").await?;
        let hit = keys.iter().find(|key| json::get_str(key, &["text"]).is_some_and(|text| str16::trim(text).starts_with(&body)));
        Ok(hit.and_then(|hit| hit.get("id")).map(|id| FoundSshKey { key_id: json::string(id) }))
    }

    async fn remove_ssh_key(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, key_id: &str) -> rt::Result<()> {
        dc(creds, "DELETE", &format!("/rest/ssh/1.0/keys/{}", encode_uri_component(key_id)), None).await?;
        Ok(())
    }

    /// A repo with no usable clone transport is skipped rather than failing the whole listing (which would blank the repo picker for
    /// the account).
    async fn list_repos(&self, creds: &ProviderCreds) -> rt::Result<Vec<RepoSummary>> {
        let repos = dc_all(creds, "/rest/api/1.0/repos?permission=REPO_READ").await?;
        repos.iter().filter_map(|repo| to_server_repo_summary(repo).transpose()).collect()
    }

    /// Owners are projects, with the user's personal project (`~slug`) first.
    async fn list_owners(&self, creds: &ProviderCreds, identity: &ProviderIdentity) -> rt::Result<Vec<OwnerSummary>> {
        let projects = dc_all(creds, "/rest/api/1.0/projects").await?;
        let mut owners = vec![OwnerSummary {
            id: format!("~{}", identity.login_ref.as_ref().unwrap_or(&identity.login)),
            label: format!("{} (personal)", identity.login),
            kind: OwnerKind::User,
        }];
        owners.extend(projects.iter().map(|project| {
            let id = defined_text(project.get("key")).unwrap_or_default();
            OwnerSummary { label: defined_text(project.get("name")).unwrap_or_else(|| id.clone()), id, kind: OwnerKind::Project }
        }));
        Ok(owners)
    }

    /// DC create does **not** auto-init, so the fresh clone is empty: `git clone` of an empty repo succeeds with a warning, which is
    /// acceptable.
    async fn create_repo(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, opts: &CreateRepoOpts) -> rt::Result<RepoSummary> {
        let mut body = json!({ "name": opts.name, "scmId": "git", "forkable": true, "public": opts.visibility == RepoVisibility::Public });
        if let Some(description) = json::non_empty(opts.description.as_deref()) {
            body["description"] = description.into();
        }
        let repo = dc(creds, "POST", &format!("/rest/api/1.0/projects/{}/repos", encode_uri_component(&opts.owner)), Some(&body)).await?;
        to_server_repo_summary(&repo)?.ok_or_else(|| {
            AccountError::new(502, "The repository was created but exposes no clone URL (neither HTTP(S) nor SSH).").into()
        })
    }

    fn parse_repo_url(&self, input: &str, ctx: &UrlContext) -> Option<ParsedRepo> {
        parse_server_repo_url(input, ctx)
    }

    async fn clone_urls(&self, creds: &ProviderCreds, r#ref: &ParsedRepo) -> rt::Result<CloneUrls> {
        let path = format!("/rest/api/1.0/projects/{}/repos/{}", encode_uri_component(&r#ref.owner), encode_uri_component(&r#ref.repo));
        pick_clone_urls(&dc(creds, "GET", &path, None).await?)
    }

    /// `None` when the admin disabled SSH (no `ssh_host` was resolved) → HTTPS-only.
    fn ssh_probe(&self, ctx: &AccountUrlContext) -> Option<SshProbe> {
        let mut parts = json::non_empty(ctx.url.ssh_host.as_deref())?.split(':');
        let (host, port) = (parts.next().unwrap_or_default(), json::non_empty(parts.next()));
        let login = ctx.login.clone();
        // DC's SSH endpoint has no fixed greeting, so treat any output that is no ssh failure as success rather than matching a
        // login out of it.
        let parse = move |text: &str| {
            if !text.is_empty() && !ssh_failure().test(text) {
                return SshProbeResult { ok: true, login: Some(login.clone()), message: Some(str16::slice(text, 0, 200).into_owned()) };
            }
            let message = ssh_failure_line(text);
            let message = if message.is_empty() { "No response from the SSH endpoint.".to_owned() } else { message };
            SshProbeResult { ok: false, login: None, message: Some(message) }
        };
        Some(SshProbe {
            target: format!("git@{host}"),
            port: port.map(num::number).filter(|port| port.is_finite()).map(|port| port as i64),
            parse: Rc::new(parse),
        })
    }

    fn credential_spec(&self, ctx: &AccountUrlContext) -> rt::Result<CredentialSpec> {
        // `host` keeps a non-default port ("bb.corp.com:8443"); the context path is irrelevant to git's credential lookup.
        let url = Url::parse(base(ctx.url.base_url.as_deref())?)?;
        Ok(CredentialSpec { host: url.host().to_owned(), username: ctx.login.clone() })
    }

    /// DC can only order a listing by CREATION (`order=NEWEST`), so one `state=ALL` page dropped every long-lived PR once 50 newer
    /// ones existed. Instead: every OPEN PR (paged, up to `DC_OPEN_PULLS_CAP`), the newest page of MERGED and of DECLINED, and, for
    /// each PR the caller last saw open (`opts.known_open`) that none of those hold, the PR itself (up to `DC_KNOWN_OPEN_LOOKUPS`),
    /// so its merge or decline is never missed. Merged by id, most recently updated first. No ETag: one ETag cannot stand for
    /// several requests. Needs an account: the instance's base URL (and its token) come from it.
    async fn list_pull_requests(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<PullRequestInfo>> {
        let connected = creds.filter(|creds| !creds.token.is_empty() && json::non_empty(creds.base_url.as_deref()).is_some());
        let Some(creds) = connected else {
            let message = "Watching a Bitbucket Server repository needs a connected account with a token.";
            return Err(GitRemoteError::new(400, message, GitRemoteErrorKind::Unsupported).into());
        };
        let (owner, slug) = (encode_uri_component(&repo.owner), encode_uri_component(&repo.repo));
        let prefix = format!("/rest/api/1.0/projects/{owner}/repos/{slug}/pull-requests");
        let read = |query: String| async move { dc_request(creds, "GET", &query, None, RequestMode::Background).await.map(|(data, _)| data) };
        let mut by_id: IndexMap<i64, Value> = IndexMap::new();
        let mut add = |by_id: &mut IndexMap<i64, Value>, value: Value| {
            if let Some(id) = json::get_num(&value, &["id"]).filter(|_| is_object(&value)) {
                by_id.insert(id as i64, value);
            }
        };
        let values_of = |mut data: Value| match data.get_mut("values").map(Value::take) {
            Some(Value::Array(values)) => values,
            _ => Vec::new(),
        };

        let (mut start, mut fetched) = (0.0, 0);
        while fetched < DC_OPEN_PULLS_CAP {
            let data = read(format!("{prefix}?state=OPEN&order=NEWEST&limit={POLL_PAGE_SIZE}&start={}", num::to_string(start))).await?;
            let more = json::get_bool(&data, &["isLastPage"]) == Some(false);
            let next = json::get_num(&data, &["nextPageStart"]).filter(|next| more && *next > start);
            let values = values_of(data);
            let read = values.len();
            fetched += read;
            values.into_iter().for_each(|value| add(&mut by_id, value));
            match next {
                Some(next) if read > 0 => start = next,
                _ => break,
            }
        }
        for state in ["MERGED", "DECLINED"] {
            let data = read(format!("{prefix}?state={state}&order=NEWEST&limit={POLL_PAGE_SIZE}")).await?;
            values_of(data).into_iter().for_each(|value| add(&mut by_id, value));
        }
        let known_open = opts.known_open.iter().flatten().copied();
        let missing: Vec<i64> = known_open.filter(|id| *id > 0 && !by_id.contains_key(id)).take(DC_KNOWN_OPEN_LOOKUPS).collect();
        for id in missing {
            match read(format!("{prefix}/{id}")).await {
                Ok(data) => add(&mut by_id, data),
                // A PR that is gone (deleted, moved) is simply not reported; anything else is a failed poll.
                Err(error) if error.downcast_ref::<GitRemoteError>().is_some_and(|error| error.http_status == Some(404)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut items = by_id.values().map(to_server_pull_request).collect::<rt::Result<Vec<_>>>()?;
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(ConditionalPage::of(items))
    }

    /// Bitbucket has no releases (the editor offers "tag" there).
    async fn list_releases(
        &self,
        _creds: Option<&ProviderCreds>,
        _repo: &ParsedRepo,
        _opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<ReleaseInfo>> {
        Ok(ConditionalPage::unsupported())
    }
}

#[cfg(test)]
#[path = "bitbucket_server_test.rs"]
mod bitbucket_server_test;
