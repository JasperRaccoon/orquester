//! Port of apps/daemon/src/boxes/remote/gh-api.ts
//!
//! The GitHub CLI in a box, brokered by the host: what `git_auth.rs` is for git, for `gh`.
//!
//! A box never receives a git hosting token (owner decision, see `git_auth.rs`), so `gh` in a box cannot hold a login. Instead
//! `orq-agent` writes a `gh` config with no token in it whose `http_unix_socket` sends every request of `gh`, as plain HTTP, to a
//! socket it listens on (`BoxAgentConfig.gh`, sent in the welcome: [`box_gh_login`]), and each connection to that socket arrives here
//! as a `gh-api` channel. The host forwards the request to GitHub over TLS with the workspace account's token in place of whatever
//! `Authorization` the box sent, and streams the answer back. The box can use the account through GitHub's API while it is connected,
//! as it can push with the account's key through the SSH agent, and has nothing to keep once it is gone.
//!
//! What a box can reach through this:
//! - GitHub's API hosts (`TOKEN_HOSTS`), with the token;
//! - the storage hosts the API redirects downloads to (release assets, run logs and artifacts: `DOWNLOAD_HOST_SUFFIXES`), WITHOUT the
//!   token;
//! - nothing else. The upstream host is always one of those names on port 443 and the request target is passed on as a path, so the
//!   channel is no way into the host's own network.
//!
//! Scope, as for the SSH agent: a project box uses ONLY its own workspace's account, and only a GitHub account with a token; a
//! temporary box gets nothing. The account is read again for every request, so a token removed or replaced in Settings applies at
//! once. Nothing here logs a request, its headers or the token.
use crate::boxes::remote::git_auth::{WorkspaceAccount, account_for_box};
use orq_api_5::api_pkg::{BoxChannelKind, BoxGhConfig};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRequestContext};
use orq_config_3::config_pkg::{Account, GitProviderId};
use rt::http::{self, HttpHeaders, IncomingMessage, RequestOptions, ServerResponse, Socket, WeakSocket};
use rt::json::{Map, Value};
use rt::stream::Duplex;
use rt::url::Url;
use rt::{Error, Result, https};
use serde_json::json;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// The account fields `gh` needs (host-only: it holds the token).
#[derive(Clone, PartialEq, Eq)]
pub struct BoxGhAccount {
    pub provider: GitProviderId,
    pub login: String,
    pub token: Option<String>,
}
impl fmt::Debug for BoxGhAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxGhAccount").field("provider", &self.provider).field("login", &self.login).finish_non_exhaustive()
    }
}
impl From<Account> for BoxGhAccount {
    fn from(account: Account) -> Self {
        Self { provider: account.provider, login: account.login, token: account.token }
    }
}

/// `logger.warn(message, meta)`.
pub type BoxGhApiWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// What [`register_box_gh_api`] uses.
#[derive(Clone)]
pub struct BoxGhApiDeps {
    pub workspace_account: WorkspaceAccount<BoxGhAccount>,
    /// Where requests for a GitHub host go (default `https://<host>`); tests point it at a local server.
    pub origin: Option<Rc<dyn Fn(&str) -> String>>,
    pub logger: Option<BoxGhApiWarn>,
}

/// The host `gh` in a box is logged in to.
const GITHUB_HOST: &str = "github.com";
/// GitHub's API hosts: requests to them carry the account's token.
const TOKEN_HOSTS: [&str; 2] = ["api.github.com", "uploads.github.com"];
/// Storage hosts GitHub's API redirects `gh` to with a signed URL; requests to them carry no token.
const DOWNLOAD_HOST_SUFFIXES: [&str; 2] = [".githubusercontent.com", ".blob.core.windows.net"];

/// Headers that belong to one connection, plus the ones this proxy sets itself.
const NOT_FORWARDED: [&str; 12] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "expect",
    "host",
    "authorization",
];

/// `(login, token)` of the GitHub account whose token the host may use for this box; `None` when it has none.
async fn gh_account_for_box(context: &BoxRequestContext, workspace_account: &WorkspaceAccount<BoxGhAccount>) -> Result<Option<(String, String)>> {
    let account = account_for_box(context, workspace_account).await?.filter(|account| account.provider == GitProviderId::Github);
    Ok(account.and_then(|BoxGhAccount { login, token, .. }| Some((login, token.filter(|token| !token.is_empty())?))))
}

/// The `gh` login a box's welcome announces (`BoxAgentConfig.gh`); `None` leaves `gh` in the box alone.
pub async fn box_gh_login(context: &BoxRequestContext, workspace_account: &WorkspaceAccount<BoxGhAccount>) -> Result<Option<BoxGhConfig>> {
    let account = gh_account_for_box(context, workspace_account).await?;
    Ok(account.map(|(user, _)| BoxGhConfig { host: GITHUB_HOST.into(), user }))
}

/// Whether requests to `host` (a `Host` header, lower-case) are forwarded (`None`: no), and with the token.
fn route_for(host: &str) -> Option<bool> {
    if TOKEN_HOSTS.contains(&host) {
        return Some(true);
    }
    let download = rt::re!("^[a-z0-9.-]+$").test(host) && DOWNLOAD_HOST_SUFFIXES.iter().any(|suffix| host.ends_with(suffix));
    download.then_some(false)
}

fn forwarded_headers(headers: &HttpHeaders) -> HttpHeaders {
    headers.iter().filter(|(name, _)| !NOT_FORWARDED.contains(name)).map(|(name, value)| (name, value.clone())).collect()
}

/// An answer of the proxy itself, shaped like a GitHub API error so `gh` prints the message.
fn refuse(res: &ServerResponse, status: i64, message: &str) {
    if res.headers_sent() {
        res.destroy();
        return;
    }
    let body = rt::json::stringify(&json!({ "message": message }));
    let length = body.len().to_string();
    let head = [("content-type", "application/json; charset=utf-8"), ("content-length", &length), ("connection", "close")];
    match res.write_head(status, head) {
        Ok(_) => res.end_with(body),
        Err(error) => rt::tick::uncaught(&error),
    }
}

impl BoxGhApiDeps {
    fn warn(&self, message: &str, meta: Value) {
        if let (Some(warn), Value::Object(meta)) = (&self.logger, meta) {
            warn(message, &meta);
        }
    }
}

async fn forward(context: &BoxRequestContext, req: &IncomingMessage, res: &ServerResponse, deps: &BoxGhApiDeps) -> Result<()> {
    let host = req.header("host").unwrap_or_default().to_lowercase();
    let Some(with_token) = route_for(&host) else {
        let named = if host.is_empty() { "an unnamed host" } else { &host };
        refuse(res, 403, &format!("Orquester forwards gh only to GitHub's API, not to {named}."));
        return Ok(());
    };
    // Origin form only: an absolute target would name its own host.
    let path = req.url();
    if !path.starts_with('/') {
        refuse(res, 400, "Orquester forwards gh requests by path only.");
        return Ok(());
    }
    let Some((_, token)) = gh_account_for_box(context, &deps.workspace_account).await? else {
        refuse(res, 401, "This box has no GitHub login: its workspace needs a GitHub account with a token (Settings → Git accounts).");
        return Ok(());
    };

    let origin = Url::parse(&deps.origin.as_ref().map_or_else(|| format!("https://{host}"), |origin| origin(&host)))?;
    let mut headers = forwarded_headers(&req.headers());
    headers.set("host", host.as_str());
    if with_token {
        headers.set("authorization", format!("token {token}"));
    }
    let request = if origin.protocol() == "http:" { http::request } else { https::request };
    let upstream = request(RequestOptions {
        hostname: Some(origin.hostname().to_string()),
        port: origin.port().parse().ok(),
        method: Some(req.method()),
        path: Some(path),
        headers: headers.into(),
        ..Default::default()
    })?;
    let to_box = res.clone();
    upstream.on_response(move |answer| {
        if let Err(error) = to_box.write_head(answer.status_code().into(), forwarded_headers(&answer.headers())) {
            rt::tick::uncaught(&error);
            return;
        }
        answer.pipe(&to_box);
        let to_box = to_box.clone();
        answer.once_error(move |_| to_box.destroy());
    });
    let (to_box, deps, box_id) = (res.clone(), deps.clone(), context.box_id.clone());
    upstream.once_error(move |error: &Error| {
        deps.warn("box gh request failed upstream", json!({ "boxId": box_id, "host": host, "code": error.code().unwrap_or(error.name()) }));
        refuse(&to_box, 502, "Orquester could not reach GitHub.");
    });
    // The box went away (or gh was interrupted): stop the upstream request too. It is let go of here: its listeners hold `res`.
    let running = RefCell::new(Some(upstream.clone()));
    res.once_close(move || {
        if let Some(upstream) = running.take() {
            upstream.destroy();
        }
    });
    req.pipe(&upstream);
    Ok(())
}

/// Register the `gh-api` channel on the hub.
pub fn register_box_gh_api(hub: &dyn BoxHub, deps: BoxGhApiDeps) {
    // Entries of a gone connection are dropped with the next one.
    let contexts: Rc<RefCell<Vec<(WeakSocket, BoxRequestContext)>>> = Rc::default();
    let known = contexts.clone();
    // Never listens: each channel is handed to it as a connection, and it parses the HTTP on it.
    let server = http::create_server(move |req, res| {
        let socket = req.socket();
        let context = socket.and_then(|socket| {
            let known = known.borrow();
            known.iter().find(|(connection, _)| connection.upgrade().is_some_and(|connection| connection.is_same(&socket))).map(|(_, context)| context.clone())
        });
        let Some(context) = context else { return refuse(res, 500, "Orquester lost track of this box.") };
        let (req, res, deps) = (req.clone(), res.clone(), deps.clone());
        rt::spawn(async move {
            if let Err(error) = forward(&context, &req, &res, &deps).await {
                deps.warn("box gh request failed", json!({ "boxId": context.box_id, "error": error.name() }));
                refuse(&res, 502, "Orquester could not forward this request.");
            }
        })
        .detach();
    });
    hub.handle_channel(
        BoxChannelKind::GhApi,
        Rc::new(move |context, _spec, stream: Duplex| {
            // The box side went away; the server drops the connection.
            stream.on_error(|_| {});
            let socket = Socket::from(stream);
            let mut contexts = contexts.borrow_mut();
            contexts.retain(|(connection, _)| connection.upgrade().is_some());
            contexts.push((socket.downgrade(), context));
            drop(contexts);
            server.emit_connection(socket);
            Ok(())
        }),
    );
}

#[cfg(test)]
#[path = "gh_api_test.rs"]
mod gh_api_test;
