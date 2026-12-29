//! Port of apps/daemon/src/providers/bitbucket-cloud.ts
//!
//! REST is `https://api.bitbucket.org/2.0` authenticated with **Basic email:token**: Atlassian API tokens are not Bearer
//! credentials. Git over HTTPS uses the fixed username `x-bitbucket-api-token-auth` with the same token. SSH always targets
//! `ssh.bitbucket.org`: the legacy `bitbucket.org` SSH endpoint is retired on 2026-11-12, so clone URLs are rebuilt rather than
//! read from the API (which may still advertise the old host).
use super::rate_gate::{HostRateGateOptions, RequestMode, rate_gate_for};
use super::ttl_cache::TtlCache;
use super::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, CredentialSpec, FoundSshKey, GitProvider, GitRemoteError,
    GitRemoteErrorKind, KeyUpload, POLL_PAGE_SIZE, ParsedRepo, ProviderCreds, ProviderIdentity, PullRequestInfo, PullRequestState, ReleaseInfo, SshProbe,
    SshProbeResult, UrlContext, is_object, key_body, read_of_null, retry_after_ms, ssh_failure_line,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{OwnerKind, OwnerSummary, RepoSummary, RepoVisibility};
use orq_root_5::account_error::AccountError;
use rt::fetch::{Headers, RequestInit};
use rt::json::{self, Value};
use rt::uri::encode_uri_component;
use rt::url::Url;
use rt::{base64, str16};
use serde_json::json;
use std::rc::Rc;

const API: &str = "https://api.bitbucket.org/2.0";
const SSH_HOST: &str = "ssh.bitbucket.org";

/// Fixed git-over-HTTPS username that pairs with an Atlassian API token.
const CLOUD_GIT_USERNAME: &str = "x-bitbucket-api-token-auth";

const SCOPES: &str =
    "read:repository, write:repository, read:workspace, read:user, read:ssh-key, write:ssh-key (all :bitbucket, on a SCOPED API token)";

/// The non-empty string at `path`.
fn str<'v>(value: &'v Value, path: &[&str]) -> Option<&'v str> {
    json::non_empty(json::get_str(value, path))
}
/// `str(…) ?? ""`.
fn text(value: &Value, path: &[&str]) -> String {
    str(value, path).unwrap_or_default().to_owned()
}

/// Atlassian API tokens authenticate REST via Basic email:token, NOT Bearer.
fn auth_header(creds: &ProviderCreds) -> String {
    format!("Basic {}", base64::encode(format!("{}:{}", creds.email.as_deref().unwrap_or_default(), creds.token)))
}

/// Read the scopes a 403 says are missing. Scoped Atlassian API tokens answer `{"error": {"message": "Your credentials lack one or
/// more required privilege scopes.", "detail": {"granted": [...], "required": [...]}}}`; `None` when the body is not that shape.
fn missing_scopes_of(body: &str) -> Option<Vec<String>> {
    let Ok(parsed) = json::parse(body) else {
        return rt::re!(r"privilege scope", "i").test(body).then(Vec::new);
    };
    let message = json::get_str(&parsed, &["error", "message"]).unwrap_or_default();
    let required = json::get_array(&parsed, &["error", "detail", "required"]);
    let required: Vec<String> = required.into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    if required.is_empty() && !rt::re!(r"scope", "i").test(message) {
        return None;
    }
    Some(required)
}

/// Whether `url` is on Bitbucket Cloud's API: its https origin and its `/2.0` path.
fn is_api_url(url: &str) -> bool {
    let (Ok(parsed), Ok(api)) = (Url::parse(url), Url::parse(API)) else { return false };
    parsed.protocol() == api.protocol()
        && parsed.origin() == api.origin()
        && parsed.username().is_empty()
        && parsed.password().is_empty()
        && (parsed.pathname() == api.pathname() || parsed.pathname().starts_with(&format!("{}/", api.pathname())))
}

/// One Bitbucket Cloud answer: its status, decoded JSON (`Null` without one) and headers.
struct CloudResponse {
    status: u16,
    data: Value,
    headers: Headers,
}

/// A Bitbucket Cloud REST call; fails on a non-2xx (and on a 304 only when the caller sent no ETag). `creds: None` reads
/// anonymously (public repos).
///
/// Every call goes through the account's rate gate: at most 4 in flight, and after a 429 one pause for all of them instead of a
/// retry per request. Bitbucket REST has a ~1,000 req/h floor, and retrying each request is what kept a startup sweep's quota
/// spent. `mode` says whether a user is waiting or the poller is.
async fn bb_request(
    creds: Option<&ProviderCreds>,
    method: &str,
    path_or_url: &str,
    body: Option<&Value>,
    etag: Option<&str>,
    mode: RequestMode,
) -> rt::Result<CloudResponse> {
    let gate = rate_gate_for("bitbucket.org", "Bitbucket", creds, HostRateGateOptions::default());
    gate.run(mode, || bb_request_once(creds, method, path_or_url, body, json::non_empty(etag))).await
}

async fn bb_request_once(
    creds: Option<&ProviderCreds>,
    method: &str,
    path_or_url: &str,
    body: Option<&Value>,
    etag: Option<&str>,
) -> rt::Result<CloudResponse> {
    let url = if path_or_url.starts_with("http") { path_or_url.to_owned() } else { format!("{API}{path_or_url}") };
    // A page's `next` link (and any absolute URL) is followed only on the API's own origin, over https, under its path: the
    // credentials ride in Authorization and must never reach another host a response names.
    if !is_api_url(&url) {
        let message = "Bitbucket answered with a link outside its API; it was not followed.";
        return Err(GitRemoteError::new(502, message, GitRemoteErrorKind::Upstream).into());
    }
    let mut headers = Vec::new();
    if let Some(creds) = creds {
        headers.push(("Authorization", auth_header(creds)));
    }
    headers.push(("Accept", "application/json".to_owned()));
    headers.push(("User-Agent", "orquester".to_owned()));
    if body.is_some() {
        headers.push(("Content-Type", "application/json".to_owned()));
    }
    if let Some(etag) = etag {
        headers.push(("If-None-Match", etag.to_owned()));
    }
    let init = RequestInit { method: Some(method.to_owned()), headers: headers.into(), body: body.map(json::stringify).into(), ..Default::default() };
    let res = rt::fetch(&url, init).await.map_err(|error| {
        GitRemoteError::new(502, format!("Bitbucket {method} {path_or_url} failed: {}", error.message()), GitRemoteErrorKind::Upstream)
    })?;
    let status = res.status();
    if status == 304 && etag.is_some() {
        return Ok(CloudResponse { status, data: Value::Null, headers: res.headers().clone() });
    }
    if !res.ok() {
        let full_text = res.text().await.unwrap_or_default();
        let text = str16::slice(&full_text, 0, 200);
        if status == 429 {
            let wait = retry_after_ms(res.header("retry-after"), None);
            let message = format!("Bitbucket {method} {path_or_url} → 429: rate limit exceeded. {text}");
            return Err(GitRemoteError::new(429, message, GitRemoteErrorKind::RateLimited).with_http_status(429).with_retry_after_ms(wait).into());
        }
        if status == 403
            && let Some(missing) = missing_scopes_of(&full_text)
        {
            let pull_requests = path_or_url.contains("/pullrequests") || missing.iter().any(|scope| scope.starts_with("read:pullrequest"));
            let message = if pull_requests {
                "The Bitbucket token lacks the read:pullrequest scope — create a scoped Atlassian API token that includes read:pullrequest:bitbucket to watch pull requests.".to_owned()
            } else {
                let named = if missing.is_empty() { String::new() } else { format!(" ({})", missing.join(", ")) };
                format!("The Bitbucket token lacks a required scope{named}. Scopes: {SCOPES}.")
            };
            return Err(GitRemoteError::new(400, message, GitRemoteErrorKind::MissingScope).with_http_status(403).into());
        }
        let unauthorized = status == 401 || status == 403;
        let hint = if unauthorized {
            format!(" (use a SCOPED Atlassian API token — plain tokens fail; scopes: {SCOPES}; REST username is your Atlassian account EMAIL)")
        } else {
            String::new()
        };
        let kind = match status {
            401 | 403 => GitRemoteErrorKind::Auth,
            404 => GitRemoteErrorKind::NotFound,
            _ => GitRemoteErrorKind::Upstream,
        };
        let message = format!("Bitbucket {method} {path_or_url} → {status}{hint}. {text}");
        return Err(GitRemoteError::new(if unauthorized { 400 } else { 502 }, message, kind).with_http_status(i64::from(status)).into());
    }
    let data = if status == 204 { Value::Null } else { res.json().await? };
    Ok(CloudResponse { status, data, headers: res.headers().clone() })
}

/// Authenticated Bitbucket Cloud REST call for a waiting user; fails with a [`GitRemoteError`] on a non-2xx.
async fn bb(creds: &ProviderCreds, method: &str, path_or_url: &str, body: Option<&Value>) -> rt::Result<Value> {
    Ok(bb_request(Some(creds), method, path_or_url, body, None, RequestMode::Interactive).await?.data)
}

/// Follows Bitbucket's `{values, next}` pagination.
async fn bb_all(creds: &ProviderCreds, first_path: &str) -> rt::Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut url = Some(first_path.to_owned());
    while let Some(next) = url {
        let mut page = bb(creds, "GET", &next, None).await?;
        url = str(&page, &["next"]).map(str::to_owned);
        if let Some(Value::Array(values)) = page.get_mut("values").map(Value::take) {
            out.extend(values.into_iter().filter(is_object));
        }
    }
    Ok(out)
}

/// Map one Bitbucket Cloud repo JSON object to the wire [`RepoSummary`]. As in TS, a `null` among the clone links before the https
/// one fails.
fn to_cloud_repo_summary(repo: &Value) -> rt::Result<RepoSummary> {
    let full_name = text(repo, &["full_name"]);
    let mut names = full_name.split('/');
    let (owner, name_from_full_name) = (names.next().unwrap_or_default(), names.next().unwrap_or_default());
    let mut https_raw = None;
    for clone in json::get_array(repo, &["links", "clone"]).into_iter().flatten() {
        if clone.is_null() {
            return Err(read_of_null("name"));
        }
        if json::get_str(clone, &["name"]) == Some("https") {
            https_raw = str(clone, &["href"]);
            break;
        }
    }
    Ok(RepoSummary {
        owner: owner.to_owned(),
        name: str(repo, &["slug"]).unwrap_or(name_from_full_name).to_owned(),
        private: json::get_bool(repo, &["is_private"]) == Some(true),
        // The API may still emit the legacy bitbucket.org ssh host during the 2026 migration window: always build the new-host
        // form ourselves.
        ssh_url: format!("git@{SSH_HOST}:{full_name}.git"),
        // The advertised https href embeds the viewer's username: strip it so the URL works for any credential-store entry.
        https_url: Some(match https_raw {
            Some(raw) => rt::re!(r"^https://[^@/]*@").replace(raw, "https://"),
            None => format!("https://bitbucket.org/{full_name}.git"),
        }),
        default_branch: text(repo, &["mainbranch", "name"]),
        description: str(repo, &["description"]).map(str::to_owned),
        full_name,
    })
}

/// Parse `https://[user@]bitbucket.org/ws/r`, `git@[ssh.]bitbucket.org:ws/r.git`, or `ws/r`. The optional `user@` userinfo segment
/// is what Bitbucket Cloud's Clone dialog actually puts on the clipboard (`https://<nickname>@…`); it is ignored: git gets
/// credentials from the credential store instead.
fn parse_cloud_repo_url(input: &str) -> Option<ParsedRepo> {
    let found = rt::re!(r"^https?://(?:[^@/]+@)?bitbucket\.org/([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+?)(?:\.git)?/?$", "i")
        .exec(input)
        .or_else(|| rt::re!(r"^git@(?:ssh\.)?bitbucket\.org:([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+?)(?:\.git)?$", "i").exec(input))
        .or_else(|| rt::re!(r"^([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)$").exec(input))?;
    let (owner, repo) = (found.str(1).to_owned(), rt::re!(r"\.git$", "i").replace(found.str(2), ""));
    (!owner.is_empty() && !repo.is_empty()).then_some(ParsedRepo { owner, repo })
}

const LIST_TTL_MS: i64 = 60_000;
thread_local! {
    /// Short-TTL caches for the expensive listings (workspaces × repos is many paginated calls against a ~1,000 req/h REST budget,
    /// and the repo picker re-lists on every modal open). Keyed per credential; in-memory only. `create_repo` invalidates so a
    /// just-created repo shows up immediately.
    static REPO_LIST_CACHE: Rc<TtlCache<Vec<RepoSummary>>> = Rc::new(TtlCache::new(LIST_TTL_MS));
    static OWNER_LIST_CACHE: Rc<TtlCache<Vec<OwnerSummary>>> = Rc::new(TtlCache::new(LIST_TTL_MS));
}

fn list_cache_key(creds: &ProviderCreds) -> String {
    format!("{}\0{}", creds.email.as_deref().unwrap_or_default(), creds.token)
}

/// `/user/workspaces` returns `workspace_access` membership envelopes (`{type: "workspace_access", workspace: {slug, name, …}}`),
/// not bare workspace objects. Unwrap, tolerating the bare shape as well.
fn workspace_of(value: &Value) -> &Value {
    value.get("workspace").filter(|nested| is_object(nested)).unwrap_or(value)
}

fn no_identity() -> rt::Error {
    AccountError::new(502, "Bitbucket did not return the account identity.").into()
}

/// The account UUID (braces included) the ssh-keys endpoints are keyed on.
fn user_ref(identity: &ProviderIdentity) -> rt::Result<String> {
    let r#ref = identity.login_ref.as_ref().unwrap_or(&identity.login);
    if r#ref.is_empty() { Err(no_identity()) } else { Ok(encode_uri_component(r#ref)) }
}

/// Map one Bitbucket Cloud pull request JSON object to [`PullRequestInfo`].
fn to_cloud_pull_request(pr: &Value) -> PullRequestInfo {
    PullRequestInfo {
        number: json::get_num(pr, &["id"]).unwrap_or(0.0) as i64,
        title: text(pr, &["title"]),
        body: text(pr, &["description"]),
        url: text(pr, &["links", "html", "href"]),
        author: str(pr, &["author", "nickname"]).or_else(|| str(pr, &["author", "display_name"])).unwrap_or_default().to_owned(),
        head: text(pr, &["source", "branch", "name"]),
        base: text(pr, &["destination", "branch", "name"]),
        // The listing's hash is abbreviated (12 hex): see PullRequestInfo::head_sha.
        head_sha: text(pr, &["source", "commit", "hash"]),
        state: match str(pr, &["state"]) {
            Some("OPEN") => PullRequestState::Open,
            Some("MERGED") => PullRequestState::Merged,
            _ => PullRequestState::Closed,
        },
        updated_at: text(pr, &["updated_on"]),
    }
}

/// Bitbucket Cloud (`bitbucket.org`).
#[derive(Clone, Copy, Debug, Default)]
pub struct BitbucketCloudProvider;

/// The provider's one instance (`bitbucketCloudProvider`).
pub static BITBUCKET_CLOUD_PROVIDER: BitbucketCloudProvider = BitbucketCloudProvider;

#[async_trait(?Send)]
impl GitProvider for BitbucketCloudProvider {
    async fn get_identity(&self, creds: &ProviderCreds) -> rt::Result<ProviderIdentity> {
        let Some(email) = json::non_empty(creds.email.as_deref()) else {
            return Err(AccountError::new(400, "The Atlassian account email is required.").into());
        };
        let user = bb(creds, "GET", "/user", None).await?;
        let uuid = str(&user, &["uuid"]).ok_or_else(no_identity)?;
        let (nickname, display_name) = (str(&user, &["nickname"]), str(&user, &["display_name"]));
        Ok(ProviderIdentity {
            login: nickname.or(display_name).unwrap_or("bitbucket-user").to_owned(),
            login_ref: Some(uuid.to_owned()), // "{...}" braces included
            name: display_name.or(nickname).unwrap_or("bitbucket-user").to_owned(),
            email: email.to_owned(),
        })
    }

    async fn upload_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, public_key: &str, label: &str) -> rt::Result<KeyUpload> {
        let path = format!("/users/{}/ssh-keys", user_ref(identity)?);
        match bb(creds, "POST", &path, Some(&json!({ "key": public_key, "label": label }))).await {
            Ok(key) => Ok(KeyUpload { key_id: str(&key, &["uuid"]).map(str::to_owned), manual_url: None }),
            Err(error) if error.downcast_ref::<GitRemoteError>().is_some_and(|error| error.http_status == Some(409)) => Err(AccountError::new(
                409,
                "Bitbucket rejected the key: an identical SSH key is already registered to another Bitbucket account or workspace (keys are globally unique).",
            )
            .into()),
            Err(error) => Err(error),
        }
    }

    async fn find_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, public_key: &str) -> rt::Result<Option<FoundSshKey>> {
        let body = key_body(public_key);
        let keys = bb_all(creds, &format!("/users/{}/ssh-keys", user_ref(identity)?)).await?;
        let hit = keys.iter().find(|key| str(key, &["key"]).is_some_and(|value| str16::trim(value).starts_with(&body)));
        Ok(hit.and_then(|hit| str(hit, &["uuid"])).map(|key_id| FoundSshKey { key_id: key_id.to_owned() }))
    }

    async fn remove_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, key_id: &str) -> rt::Result<()> {
        bb(creds, "DELETE", &format!("/users/{}/ssh-keys/{}", user_ref(identity)?, encode_uri_component(key_id)), None).await?;
        Ok(())
    }

    async fn list_repos(&self, creds: &ProviderCreds) -> rt::Result<Vec<RepoSummary>> {
        let fetch = || async {
            let memberships = bb_all(creds, "/user/workspaces").await?;
            let mut out = Vec::new();
            for membership in &memberships {
                let Some(slug) = str(workspace_of(membership), &["slug"]) else { continue };
                let repos = bb_all(creds, &format!("/repositories/{}?role=member&pagelen=100", encode_uri_component(slug))).await?;
                for repo in &repos {
                    out.push(to_cloud_repo_summary(repo)?);
                }
            }
            Ok(out)
        };
        let cache = REPO_LIST_CACHE.with(Rc::clone);
        cache.get(&list_cache_key(creds), fetch).await
    }

    async fn list_owners(&self, creds: &ProviderCreds, _identity: &ProviderIdentity) -> rt::Result<Vec<OwnerSummary>> {
        let fetch = || async {
            let memberships = bb_all(creds, "/user/workspaces").await?;
            let owner = |workspace: &Value| {
                let slug = str(workspace, &["slug"])?;
                Some(OwnerSummary { id: slug.to_owned(), label: str(workspace, &["name"]).unwrap_or(slug).to_owned(), kind: OwnerKind::Workspace })
            };
            Ok(memberships.iter().map(workspace_of).filter_map(owner).collect())
        };
        let cache = OWNER_LIST_CACHE.with(Rc::clone);
        cache.get(&list_cache_key(creds), fetch).await
    }

    async fn create_repo(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, opts: &CreateRepoOpts) -> rt::Result<RepoSummary> {
        let slug = rt::re!(r"[^a-z0-9._-]+", "g").replace(&opts.name.to_lowercase(), "-");
        let body = json!({
            "scm": "git",
            "is_private": opts.visibility == RepoVisibility::Private,
            "description": opts.description.as_deref().unwrap_or_default(),
        });
        let path = format!("/repositories/{}/{}", encode_uri_component(&opts.owner), encode_uri_component(&slug));
        let repo = bb(creds, "POST", &path, Some(&body)).await?;
        REPO_LIST_CACHE.with(|cache| cache.invalidate(&list_cache_key(creds)));
        to_cloud_repo_summary(&repo)
    }

    fn parse_repo_url(&self, input: &str, _ctx: &UrlContext) -> Option<ParsedRepo> {
        parse_cloud_repo_url(str16::trim(input))
    }

    async fn clone_urls(&self, _creds: &ProviderCreds, r#ref: &ParsedRepo) -> rt::Result<CloneUrls> {
        let ParsedRepo { owner, repo } = r#ref;
        Ok(CloneUrls { ssh: Some(format!("git@{SSH_HOST}:{owner}/{repo}.git")), https: Some(format!("https://bitbucket.org/{owner}/{repo}.git")) })
    }

    fn ssh_probe(&self, _ctx: &AccountUrlContext) -> Option<SshProbe> {
        // Bitbucket's `ssh -T` never grants a shell either: parse the greeting.
        let parse = |text: &str| {
            match rt::re!(r"logged in as ([^\s.]+)", "i").exec(text) {
                Some(found) => SshProbeResult { ok: true, login: Some(found.str(1).to_owned()), message: Some(str16::slice(text, 0, 200).into_owned()) },
                None => {
                    let message = ssh_failure_line(text);
                    let message = if message.is_empty() { "No greeting from Bitbucket.".to_owned() } else { message };
                    SshProbeResult { ok: false, login: None, message: Some(message) }
                }
            }
        };
        Some(SshProbe { target: format!("git@{SSH_HOST}"), port: None, parse: Rc::new(parse) })
    }

    fn credential_spec(&self, _ctx: &AccountUrlContext) -> rt::Result<CredentialSpec> {
        Ok(CredentialSpec { host: "bitbucket.org".to_owned(), username: CLOUD_GIT_USERNAME.to_owned() })
    }

    /// `GET /repositories/:ws/:slug/pullrequests` in every live state, most recently updated first. Needs `read:pullrequest` on a
    /// scoped token: a 403 naming it is a `missing_scope` [`GitRemoteError`] the UI can warn on.
    async fn list_pull_requests(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<PullRequestInfo>> {
        let path = format!(
            "/repositories/{}/{}/pullrequests?state=OPEN&state=MERGED&state=DECLINED&sort=-updated_on&pagelen={POLL_PAGE_SIZE}",
            encode_uri_component(&repo.owner),
            encode_uri_component(&repo.repo)
        );
        let creds = creds.filter(|creds| !creds.token.is_empty());
        let res = bb_request(creds, "GET", &path, None, opts.etag.as_deref(), RequestMode::Background).await?;
        if res.status == 304 {
            return Ok(ConditionalPage::NotModified);
        }
        let values = json::get_array(&res.data, &["values"]).into_iter().flatten();
        let items = values.filter(|value| is_object(value)).map(to_cloud_pull_request).collect();
        Ok(ConditionalPage::Page { etag: json::non_empty(res.headers.get("etag")).map(str::to_owned), items, unsupported: false })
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
#[path = "bitbucket_cloud_test.rs"]
mod bitbucket_cloud_test;
