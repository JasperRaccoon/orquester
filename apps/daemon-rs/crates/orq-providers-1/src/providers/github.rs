//! Port of apps/daemon/src/providers/github.ts
//!
//! Token-only GitHub REST helpers + the [`GitProvider`] implementation. No accounts-service dependency: that one reads the token
//! and delegates here. Every call is Bearer auth, `Accept: application/vnd.github+json`, and an account error (400 for 401/403 so
//! the route maps a bad/expired token to a client error, else 502) on any non-2xx. The token appears only in the `Authorization`
//! header: never in a URL, argv, or log line.
use super::rate_gate::{HostRateGate, HostRateGateOptions, RequestMode, rate_gate_for};
use super::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, CredentialSpec, FoundSshKey, GitProvider, GitRemoteError,
    GitRemoteErrorKind, KeyUpload, POLL_PAGE_SIZE, ParsedRepo, ProviderCreds, ProviderIdentity, PullRequestInfo, PullRequestState, ReleaseInfo, SshProbe,
    SshProbeResult, UrlContext, is_object, key_body, read_of_null, retry_after_ms,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{OwnerKind, OwnerSummary, RepoSummary, RepoVisibility};
use orq_root_5::account_error::AccountError;
use rt::fetch::{RequestInit, Response};
use rt::json::{self, Value};
use rt::uri::encode_uri_component;
use rt::{num, str16};
use serde_json::json;
use std::rc::Rc;

const GITHUB_API: &str = "https://api.github.com";

const SCOPES: &str = "write:public_key, user:email, read:user, repo, read:org";

/// One GitHub REST request, never failing on the HTTP status. `token: None` reads anonymously (public repos; 60 requests/hour per
/// IP). `if_none_match` is for the polling listings.
async fn github_fetch(token: Option<&str>, method: &str, path: &str, body: Option<&Value>, if_none_match: Option<&str>) -> rt::Result<Response> {
    let mut headers = Vec::new();
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        headers.push(("Authorization", format!("Bearer {token}")));
    }
    headers.push(("Accept", "application/vnd.github+json".to_owned()));
    headers.push(("X-GitHub-Api-Version", "2022-11-28".to_owned()));
    headers.push(("User-Agent", "orquester".to_owned()));
    if body.is_some() {
        headers.push(("Content-Type", "application/json".to_owned()));
    }
    if let Some(etag) = if_none_match {
        headers.push(("If-None-Match", etag.to_owned()));
    }
    let init = RequestInit { method: Some(method.to_owned()), headers: headers.into(), body: body.map(json::stringify).into(), ..Default::default() };
    rt::fetch(format!("{GITHUB_API}{path}"), init).await.map_err(|error| {
        GitRemoteError::new(502, format!("GitHub {method} {path} failed: {}", error.message()), GitRemoteErrorKind::Upstream).into()
    })
}

/// The error for a non-2xx GitHub answer: a rate limit (a 429, or a 403 that says the quota is spent or asks to retry later) is a
/// 429 `rate_limited` carrying when to retry; any other 401/403 a 400 (a bad/expired token or missing scope: the route maps it to a
/// client error); the rest a 502.
async fn github_error(response: &Response, method: &str, path: &str) -> GitRemoteError {
    let detail = response.text().await.unwrap_or_default();
    let detail = str16::slice(&detail, 0, 200);
    let status = response.status();
    let retry_after = retry_after_ms(response.header("retry-after"), None);
    let remaining = response.header("x-ratelimit-remaining");
    if status == 429 || (status == 403 && (remaining == Some("0") || retry_after.is_some())) {
        let reset = response.header("x-ratelimit-reset").map_or(0.0, num::number);
        let until_reset = || (reset.is_finite() && reset > 0.0).then(|| (reset * 1000.0 - rt::time::now_ms() as f64).max(0.0));
        let wait = retry_after.or_else(until_reset);
        let retry_in = wait.map(|wait| format!(" (retry in {} s)", num::to_string((wait / 1000.0).ceil()))).unwrap_or_default();
        return GitRemoteError::new(
            429,
            format!("GitHub {method} {path} → {status}: rate limit exceeded{retry_in}. {detail}"),
            GitRemoteErrorKind::RateLimited,
        )
        .with_http_status(i64::from(status))
        .with_retry_after_ms(wait);
    }
    let unauthorized = status == 401 || status == 403;
    let hint = if unauthorized { format!(" (check the token's scopes: {SCOPES})") } else { String::new() };
    let kind = match status {
        401 | 403 => GitRemoteErrorKind::Auth,
        404 => GitRemoteErrorKind::NotFound,
        _ => GitRemoteErrorKind::Upstream,
    };
    GitRemoteError::new(if unauthorized { 400 } else { 502 }, format!("GitHub {method} {path} → {status}{hint}. {detail}"), kind)
        .with_http_status(i64::from(status))
}

/// The account's GitHub rate gate, pause only: GitHub's quota is generous and no request retries itself, so concurrency is left
/// alone, but once GitHub says the quota is spent no further request is sent until its reset.
fn github_gate(token: Option<&str>) -> Rc<HostRateGate> {
    let creds = token.map(|token| ProviderCreds { token: token.to_owned(), ..Default::default() });
    rate_gate_for("github.com", "GitHub", creds.as_ref(), HostRateGateOptions { slots: Some(usize::MAX), ..Default::default() })
}

/// Authenticated GitHub REST call; fails with a [`GitRemoteError`] on a non-2xx.
async fn github(token: &str, method: &str, path: &str, body: Option<&Value>) -> rt::Result<Response> {
    let request = || async {
        let response = github_fetch(Some(token), method, path, body, None).await?;
        if !response.ok() {
            return Err(github_error(&response, method, path).await.into());
        }
        Ok(response)
    };
    github_gate(Some(token)).run(RequestMode::Interactive, request).await
}

/// A conditional GET for the polling listings: `If-None-Match` with the last ETag, a 304 → `NotModified` (free on GitHub's rate
/// limit), else the decoded array (anything else reads as empty) and the new ETag.
async fn github_conditional_list<T>(token: Option<&str>, path: &str, etag: Option<&str>, map: fn(&Value) -> T) -> rt::Result<ConditionalPage<T>> {
    let request = || async {
        let answer = github_fetch(token, "GET", path, None, json::non_empty(etag)).await?;
        if answer.status() != 304 && !answer.ok() {
            return Err(github_error(&answer, "GET", path).await.into());
        }
        Ok(answer)
    };
    let response = github_gate(token).run(RequestMode::Background, request).await?;
    if response.status() == 304 {
        return Ok(ConditionalPage::NotModified);
    }
    let page = response.json().await.unwrap_or_default();
    let items = page.as_array().into_iter().flatten().filter(|value| is_object(value)).map(map).collect();
    Ok(ConditionalPage::Page { etag: json::non_empty(response.header("etag")).map(str::to_owned), items, unsupported: false })
}

fn text(value: &Value, path: &[&str]) -> String {
    json::get_str(value, path).unwrap_or_default().to_owned()
}

/// `String(id)` of an id that is a number or a string.
fn id_text(id: Option<&Value>) -> Option<String> {
    id.filter(|id| id.is_number() || id.is_string()).map(json::string)
}

/// Map one GitHub pull JSON object (`GET /repos/:o/:r/pulls`) to [`PullRequestInfo`].
fn to_github_pull_request(pull: &Value) -> PullRequestInfo {
    let merged = !text(pull, &["merged_at"]).is_empty();
    PullRequestInfo {
        number: json::get_num(pull, &["number"]).unwrap_or(0.0) as i64,
        title: text(pull, &["title"]),
        body: text(pull, &["body"]),
        url: text(pull, &["html_url"]),
        author: text(pull, &["user", "login"]),
        head: text(pull, &["head", "ref"]),
        base: text(pull, &["base", "ref"]),
        head_sha: text(pull, &["head", "sha"]),
        state: match json::get_str(pull, &["state"]) {
            _ if merged => PullRequestState::Merged,
            Some("open") => PullRequestState::Open,
            _ => PullRequestState::Closed,
        },
        updated_at: text(pull, &["updated_at"]),
    }
}

/// Map one GitHub release JSON object (`GET /repos/:o/:r/releases`) to [`ReleaseInfo`].
fn to_github_release(release: &Value) -> ReleaseInfo {
    let tag = text(release, &["tag_name"]);
    ReleaseInfo {
        id: id_text(release.get("id")).unwrap_or_default(),
        name: json::non_empty(json::get_str(release, &["name"])).unwrap_or(&tag).to_owned(),
        tag,
        body: text(release, &["body"]),
        url: text(release, &["html_url"]),
        prerelease: json::get_bool(release, &["prerelease"]) == Some(true),
        draft: json::get_bool(release, &["draft"]) == Some(true),
        published_at: json::get_str(release, &["published_at"]).map(str::to_owned),
    }
}

fn repo_path(repo: &ParsedRepo) -> String {
    format!("/repos/{}/{}", encode_uri_component(&repo.owner), encode_uri_component(&repo.repo))
}

/// [`github`] + JSON decode (204s and unreadable bodies come back as `Null`, read like `{}`).
async fn github_json(token: &str, method: &str, path: &str, body: Option<&Value>) -> rt::Result<Value> {
    let response = github(token, method, path, body).await?;
    if response.status() == 204 {
        return Ok(Value::Null);
    }
    Ok(response.json().await.unwrap_or_default())
}

/// Map one GitHub repo JSON object to the wire [`RepoSummary`].
fn to_repo_summary(repo: &Value) -> RepoSummary {
    RepoSummary {
        full_name: text(repo, &["full_name"]),
        owner: text(repo, &["owner", "login"]),
        name: text(repo, &["name"]),
        private: json::get_bool(repo, &["private"]) == Some(true),
        ssh_url: text(repo, &["ssh_url"]),
        https_url: json::get_str(repo, &["clone_url"]).map(str::to_owned),
        default_branch: text(repo, &["default_branch"]),
        description: json::get_str(repo, &["description"]).map(str::to_owned),
    }
}

/// The `rel="next"` URL of a `Link` header, `None` when there is no next page. GitHub paginates `GET /user/repos` this way.
fn next_page_url(link_header: Option<&str>) -> Option<String> {
    link_header?.split(',').find_map(|part| rt::re!(r#"<([^>]+)>;\s*rel="next""#).exec(part).map(|found| found.str(1).to_owned()))
}

/// List the org logins the account belongs to (for the create-owner picker).
async fn list_orgs(token: &str) -> rt::Result<Vec<String>> {
    let orgs = github(token, "GET", "/user/orgs?per_page=100", None).await?.json().await?;
    Ok(orgs.as_array().into_iter().flatten().filter_map(|org| json::get_str(org, &["login"])).map(str::to_owned).collect())
}

/// The primary verified email, else the first one listed; "" when there is none.
async fn primary_email(token: &str) -> rt::Result<String> {
    let emails = github(token, "GET", "/user/emails", None).await?.json().await?;
    let Some(emails) = emails.as_array() else { return Ok(String::new()) };
    let mut chosen = emails.iter().find(|email| json::get_str(email, &["email"]).is_some());
    for email in emails {
        if email.is_null() {
            return Err(read_of_null("primary"));
        }
        if json::truthy_opt(email.get("primary")) && json::truthy_opt(email.get("verified")) {
            chosen = Some(email);
            break;
        }
    }
    Ok(chosen.and_then(|chosen| chosen.get("email")).filter(|email| json::truthy(email)).map(json::string).unwrap_or_default())
}

/// github.com.
#[derive(Clone, Copy, Debug, Default)]
pub struct GithubProvider;

/// The provider's one instance (`githubProvider`).
pub static GITHUB_PROVIDER: GithubProvider = GithubProvider;

#[async_trait(?Send)]
impl GitProvider for GithubProvider {
    /// login + name from `GET /user`, then the primary verified email (noreply fallback).
    async fn get_identity(&self, creds: &ProviderCreds) -> rt::Result<ProviderIdentity> {
        let user = github_json(&creds.token, "GET", "/user", None).await?;
        let login = text(&user, &["login"]);
        let name = json::non_empty(json::get_str(&user, &["name"])).unwrap_or(&login).to_owned();
        if login.is_empty() {
            return Err(AccountError::new(502, "GitHub did not return a login for this token.").into());
        }
        let mut email = primary_email(&creds.token).await.unwrap_or_default();
        if email.is_empty() {
            let github_id = user.get("id").filter(|id| id.is_number()).map_or_else(|| "0".to_owned(), json::string);
            email = format!("{github_id}+{login}@users.noreply.github.com");
        }
        Ok(ProviderIdentity { login, login_ref: None, name, email })
    }

    async fn upload_ssh_key(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, public_key: &str, label: &str) -> rt::Result<KeyUpload> {
        let upload = github_json(&creds.token, "POST", "/user/keys", Some(&json!({ "title": label, "key": public_key }))).await?;
        Ok(KeyUpload { key_id: upload.get("id").filter(|id| id.is_number()).map(json::string), manual_url: None })
    }

    async fn find_ssh_key(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, public_key: &str) -> rt::Result<Option<FoundSshKey>> {
        let body = key_body(public_key);
        let keys = github(&creds.token, "GET", "/user/keys?per_page=100", None).await?.json().await?;
        let hit = keys.as_array().and_then(|keys| keys.iter().find(|key| json::get_str(key, &["key"]).is_some_and(|key| key_body(key) == body)));
        Ok(hit.and_then(|hit| id_text(hit.get("id"))).map(|key_id| FoundSshKey { key_id }))
    }

    async fn remove_ssh_key(&self, creds: &ProviderCreds, _identity: &ProviderIdentity, key_id: &str) -> rt::Result<()> {
        github(&creds.token, "DELETE", &format!("/user/keys/{}", encode_uri_component(key_id)), None).await?;
        Ok(())
    }

    /// List every repo the account can reach (owner/collaborator/org member), following `Link` pagination to completion.
    async fn list_repos(&self, creds: &ProviderCreds) -> rt::Result<Vec<RepoSummary>> {
        let mut repos = Vec::new();
        let mut url = Some(format!("{GITHUB_API}/user/repos?affiliation=owner,collaborator,organization_member&per_page=100&sort=pushed"));
        while let Some(next) = url {
            // `next` is absolute; the path-relative remainder goes to github() so the Bearer auth/error shape is shared (the
            // next-page URLs carry api.github.com).
            let path = str16::slice_from(&next, GITHUB_API.len() as i64);
            let response = github(&creds.token, "GET", &path, None).await?;
            let page = response.json().await?;
            repos.extend(page.as_array().into_iter().flatten().filter(|repo| is_object(repo)).map(to_repo_summary));
            url = next_page_url(response.header("link"));
        }
        Ok(repos)
    }

    async fn list_owners(&self, creds: &ProviderCreds, identity: &ProviderIdentity) -> rt::Result<Vec<OwnerSummary>> {
        let orgs = list_orgs(&creds.token).await?;
        let mut owners = vec![OwnerSummary { id: identity.login.clone(), label: identity.login.clone(), kind: OwnerKind::User }];
        owners.extend(orgs.into_iter().map(|org| OwnerSummary { id: org.clone(), label: org, kind: OwnerKind::Org }));
        Ok(owners)
    }

    /// Create a repo under the user (`POST /user/repos` when `owner === login`) or an org (`POST /orgs/:owner/repos`).
    /// `auto_init: true` so the repo has a default branch + README and the immediate clone is non-empty.
    async fn create_repo(&self, creds: &ProviderCreds, identity: &ProviderIdentity, opts: &CreateRepoOpts) -> rt::Result<RepoSummary> {
        let mut body = json!({ "name": opts.name, "private": opts.visibility == RepoVisibility::Private, "auto_init": true });
        if let Some(description) = json::non_empty(opts.description.as_deref()) {
            body["description"] = description.into();
        }
        let path = if opts.owner == identity.login { "/user/repos".to_owned() } else { format!("/orgs/{}/repos", encode_uri_component(&opts.owner)) };
        let repo = github(&creds.token, "POST", &path, Some(&body)).await?.json().await?;
        if repo.is_null() {
            return Err(read_of_null("owner"));
        }
        Ok(to_repo_summary(&repo))
    }

    fn parse_repo_url(&self, input: &str, _ctx: &UrlContext) -> Option<ParsedRepo> {
        let trimmed = str16::trim(input);
        let found = rt::re!(r"^https?://github\.com/([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+?)(?:\.git)?/?$", "i")
            .exec(trimmed)
            .or_else(|| rt::re!(r"^git@github\.com:([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+?)(?:\.git)?$", "i").exec(trimmed))
            .or_else(|| rt::re!(r"^([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+?)$").exec(trimmed))?;
        let (owner, repo) = (found.str(1).to_owned(), rt::re!(r"\.git$", "i").replace(found.str(2), ""));
        (!owner.is_empty() && !repo.is_empty()).then_some(ParsedRepo { owner, repo })
    }

    async fn clone_urls(&self, _creds: &ProviderCreds, r#ref: &ParsedRepo) -> rt::Result<CloneUrls> {
        let ParsedRepo { owner, repo } = r#ref;
        Ok(CloneUrls { ssh: Some(format!("git@github.com:{owner}/{repo}.git")), https: Some(format!("https://github.com/{owner}/{repo}.git")) })
    }

    fn ssh_probe(&self, _ctx: &AccountUrlContext) -> Option<SshProbe> {
        // GitHub's `ssh -T` always exits non-zero (it doesn't grant a shell), so callers parse stdout/stderr rather than trusting
        // the exit code.
        let parse = |text: &str| {
            let message = str16::slice(text, 0, 200).into_owned();
            match rt::re!(r"Hi ([^!]+)!").exec(text) {
                Some(found) => SshProbeResult { ok: true, login: Some(found.str(1).to_owned()), message: Some(message) },
                None => {
                    let message = if message.is_empty() { "No greeting from GitHub.".to_owned() } else { message };
                    SshProbeResult { ok: false, login: None, message: Some(message) }
                }
            }
        };
        Some(SshProbe { target: "git@github.com".to_owned(), port: None, parse: Rc::new(parse) })
    }

    fn credential_spec(&self, ctx: &AccountUrlContext) -> rt::Result<CredentialSpec> {
        Ok(CredentialSpec { host: "github.com".to_owned(), username: ctx.login.clone() })
    }

    async fn list_pull_requests(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<PullRequestInfo>> {
        let path = format!("{}/pulls?state=all&sort=updated&direction=desc&per_page={POLL_PAGE_SIZE}", repo_path(repo));
        github_conditional_list(json::non_empty(creds.map(|creds| &*creds.token)), &path, opts.etag.as_deref(), to_github_pull_request).await
    }

    /// GitHub lists releases newest first (by creation); drafts only reach a token with push access.
    async fn list_releases(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<ReleaseInfo>> {
        let path = format!("{}/releases?per_page={POLL_PAGE_SIZE}", repo_path(repo));
        github_conditional_list(json::non_empty(creds.map(|creds| &*creds.token)), &path, opts.etag.as_deref(), to_github_release).await
    }
}

#[cfg(test)]
#[path = "github_test.rs"]
mod github_test;
#[cfg(test)]
#[path = "polling_test.rs"]
mod polling_test;
