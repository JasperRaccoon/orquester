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
use crate::boxes::remote::git_auth::WorkspaceAccount;
use orq_api_5::api_pkg::BoxGhConfig;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRequestContext};
use orq_config_3::config_pkg::{Account, GitProviderId};
use rt::Result;
use rt::json::{Map, Value};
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

/// The `gh` login a box's welcome announces (`BoxAgentConfig.gh`); `None` leaves `gh` in the box alone.
pub async fn box_gh_login(context: &BoxRequestContext, workspace_account: &WorkspaceAccount<BoxGhAccount>) -> Result<Option<BoxGhConfig>> {
    todo!()
}

/// Register the `gh-api` channel on the hub.
pub fn register_box_gh_api(hub: &dyn BoxHub, deps: BoxGhApiDeps) {
    todo!()
}
