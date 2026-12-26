//! Port of apps/daemon/src/boxes/broker/credentials.ts
//!
//! Reading a managed account's credential file for the token broker (spec 2026-10-19 boxes §7): which file each CLI keeps, how to
//! pull ONLY the access token (and the non-secret facts a box CLI needs next to it) out of it, and the fs implementation of
//! [`CredentialFiles`].
//!
//! A grant is always built field by field from the parsed file, never by spreading or copying a parsed object, so a refresh token or
//! an id token can never ride along.
use async_trait::async_trait;
use orq_api_5::api_pkg::BoxLendAgent;
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxAgentId, BoxConnection};
use rt::Result;
use rt::events::Subscription;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

pub use orq_root_4::agent_account_refresh::{CLAUDE_REFRESH_LOCK_STALE_MS, claude_refresh_lock_paths};

/// [`CREDENTIAL_FILENAME`]'s type: TS `Record<BoxAgentId, string>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CredentialFilename {
    pub claude: &'static str,
    pub codex: &'static str,
    pub grok: &'static str,
}
impl CredentialFilename {
    /// `CREDENTIAL_FILENAME[agent]`.
    pub const fn get(&self, agent: BoxAgentId) -> &'static str {
        match agent {
            BoxAgentId::Claude => self.claude,
            BoxAgentId::Codex => self.codex,
            BoxAgentId::Grok => self.grok,
        }
    }
}

/// The file each CLI keeps its login in, inside the account home (`agent_accounts.rs`).
pub const CREDENTIAL_FILENAME: CredentialFilename = CredentialFilename { claude: ".credentials.json", codex: "auth.json", grok: "auth.json" };

/// The agent's credential file in an account home.
pub fn credential_path(home: &str, agent: BoxAgentId) -> String {
    rt::path::join(&[home, CREDENTIAL_FILENAME.get(agent)])
}

/// The grant a credential file's text holds, or `None` when the file has no usable access token.
///
/// - Claude: `claudeAiOauth.accessToken` and `expiresAt`; `extra` carries `subscriptionType`, `rateLimitTier` and `scopes`
///   (space-separated). They are not secrets: with them the box can write a `.credentials.json` holding no refresh token that still
///   selects the subscription's default model (the spike found a bare `CLAUDE_CODE_OAUTH_TOKEN` falls back to Sonnet).
/// - Codex: `tokens.access_token`, its JWT `exp`; `extra.chatgptAccountId` from `tokens.account_id` (else the token's
///   `chatgpt_account_id` claim). `app-server`'s `chatgptAuthTokens` login needs nothing else: no id token.
/// - Grok: the preferred `issuer::client` entry's `key` and `expires_at`. `auth_provider_command` needs only
///   `{access_token, expires_in}`; no issuer or client keys.
pub fn grant_from_credentials(agent: BoxAgentId, text: &str) -> Option<AgentTokenGrant> {
    todo!()
}

/// [`BOX_FILE_MARKER`]'s type; flatten it into the object that carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFileMarker {
    pub lent_by: &'static str,
}

/// Marks a file on a box as written by Orquester: a login file or a lent account index. Both CLIs ignore an extra top-level key
/// (`claude auth status` 2.1.307 and `codex login status` 0.163.0, with fake tokens). What lacks it may be someone's real login:
/// [`is_own_box_login`].
pub const BOX_FILE_MARKER: BoxFileMarker = BoxFileMarker { lent_by: "orquester" };

/// Without an expiry from the broker, the file says one hour; the CLI does not refresh either way.
const UNKNOWN_EXPIRY_MS: i64 = 60 * 60_000;

/// [`ClaudeBoxCredentials::claude_ai_oauth`]. It has no field for a refresh token.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeBoxOauth {
    pub access_token: String,
    pub expires_at: i64,
    pub scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_tier: Option<String>,
}

/// What [`claude_box_credentials`] answers: the file's JSON.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeBoxCredentials {
    pub claude_ai_oauth: ClaudeBoxOauth,
    /// [`BOX_FILE_MARKER`].
    #[serde(flatten)]
    pub marker: BoxFileMarker,
}

/// The box's `.credentials.json` for a grant (spikes doc (a)): the access token, its expiry and the non-secret `scopes`
/// (space-separated in `extra`), `subscriptionType` and `rateLimitTier` that give the CLI its subscription defaults. NEVER a
/// `refreshToken`: without one the CLI cannot refresh, so it can never race the host's refresher.
pub fn claude_box_credentials(grant: &AgentTokenGrant, now: i64) -> ClaudeBoxCredentials {
    todo!()
}

/// What [`box_login_file`] answers.
#[derive(Clone, PartialEq, Eq)]
pub struct BoxLoginFile {
    /// Inside the account home.
    pub filename: &'static str,
    pub content: String,
}

/// A lent login: the file name inside the account home, and what it holds (no refresh token, no real id token).
pub fn box_login_file(agent: BoxLendAgent, grant: &AgentTokenGrant, now: i64) -> BoxLoginFile {
    todo!()
}

/// Whether a login file found on a box is one Orquester wrote, so it may be replaced or removed. It must say so: an
/// access-token-only file can be a real login too, and may hold more than the token. Never ours: the account's refresh token or an
/// API key in it (someone signed in over ours), or the very bytes of the host's login, which on a machine paired on this host is
/// that same file.
pub fn is_own_box_login(text: &str, host_login: Option<&str>) -> bool {
    todo!()
}

/// The largest file on a box taken for one of ours (a login and an index are small).
const MAX_OWN_FILE_BYTES: i64 = 1024 * 1024;

/// What [`read_own_box_file`] found: TS `string | null | typeof NOT_OURS`.
#[derive(Clone, PartialEq, Eq)]
pub enum OwnBoxFile {
    /// Nothing is there.
    Absent,
    /// TS `NOT_OURS`: it cannot be one of ours (a symlink, a folder, too large, unreadable).
    NotOurs,
    Text(String),
}

/// A box file's text, unless it is absent or cannot be ours. Fails only when the link is gone.
pub async fn read_own_box_file(connection: &dyn BoxConnection, path: &str) -> Result<OwnBoxFile> {
    todo!()
}

/// Owned account-home file operations used by the broker and host credential watch.
#[async_trait(?Send)]
pub trait CredentialFiles {
    /// `assert_owned_account_home`: the home is the account's own, not a symlink, marker matches. Fails otherwise, with an
    /// `AgentAccountError`.
    async fn assert_owned_home(&self, agent: BoxAgentId, account_id: &str, home: &str) -> Result<()>;
    /// The file's text, or `None` when it does not exist.
    async fn read(&self, path: &str) -> Result<Option<String>>;
    /// Whole milliseconds (rounded down) since the newest of `paths` was modified; `None` when none exists.
    async fn age_of_newest(&self, paths: &[String]) -> Option<i64>;
    /// Calls `on_change` whenever `path` is created, rewritten or replaced by a rename (the CLIs and the daemon refresher do both),
    /// until the subscription's `off()`; dropping it does not unsubscribe.
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription;
}

/// The [`CredentialFiles`] of the accounts under `accounts_dir`.
pub fn node_credential_files(accounts_dir: &str) -> Rc<dyn CredentialFiles> {
    todo!()
}
