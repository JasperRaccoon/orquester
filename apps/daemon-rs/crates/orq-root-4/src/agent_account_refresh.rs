//! Port of apps/daemon/src/agent-account-refresh.ts
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{AgentAccountAgent, AgentAccountRecord};
use rt::Result;
use serde_json::Value;

pub const REFRESH_INTERVAL_MS: i64 = 60 * 60_000;
pub const REFRESH_MARGIN_MS: i64 = 15 * 60_000;

/// The type of [`HOST_CLI_ADOPTS_DAEMON_REFRESH`]: `HOST_CLI_ADOPTS_DAEMON_REFRESH.get(agent)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCliAdoptsDaemonRefresh {
    pub claude: bool,
    pub codex: bool,
    pub grok: bool,
}
impl HostCliAdoptsDaemonRefresh {
    /// `record[agent]`.
    pub const fn get(&self, agent: AgentAccountAgent) -> bool {
        match agent {
            AgentAccountAgent::Claude => self.claude,
            AgentAccountAgent::Codex => self.codex,
            AgentAccountAgent::Grok => self.grok,
        }
    }
}

/// Per CLI: whether a RUNNING host CLI adopts a credential file the daemon refreshed before it spends its own copy of the
/// refresh token. Only then may the daemon refresh an account a host-local session holds.
///
/// - Claude (2.1.285, docs/superpowers/specs/2026-10-19-ephemeral-ai-vms-spikes.md): re-reads the file, the second time under
///   its refresh lock ([`claude_refresh_lock_paths`]).
/// - Codex (0.163 `codex-rs/login/src/auth/manager.rs`): `refresh_token()` (its proactive refresh) and `UnauthorizedRecovery`
///   (after a 401) both reload `auth.json` first and use a changed file instead of refreshing; the reload keeps the account id,
///   as [`merge_codex_refreshed_tokens`] does.
/// - Grok (1.0.67, its own log lines): refreshes under `auth.json.lock`, "disk has valid AT, adopting instead of consuming RT";
///   after a 401 "disk has a different token, accepting".
pub const HOST_CLI_ADOPTS_DAEMON_REFRESH: HostCliAdoptsDaemonRefresh = HostCliAdoptsDaemonRefresh { claude: true, codex: true, grok: true };

/// A held account whose token still works is refreshed by the daemon only while it has more than this left. Each CLI refreshes
/// on its own only inside the last 5 minutes (Claude 2.1.285 `now + 300000 >= expiresAt`, Codex
/// `CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES`, Grok `GROK_AUTH_EARLY_INVALIDATION_SECS` = 300), so above 10 it cannot be
/// posting the same refresh token at the same moment.
pub const HELD_REFRESH_FLOOR_MS: i64 = 10 * 60_000;

/// The refresher renews a held account once its token has this little left (and more than the floor). The window between the two
/// is longer than one [`REFRESH_INTERVAL_MS`] tick, so a tick always lands in it and a held account's token never runs down to
/// where only its CLI may renew it.
const HELD_REFRESH_MARGIN_MS: i64 = REFRESH_INTERVAL_MS + HELD_REFRESH_FLOOR_MS + REFRESH_MARGIN_MS;

/// The locks a Claude CLI holds while it spends its refresh token (Claude Code 2.1.285, proper-lockfile directories refreshed
/// every 5 s, stale after 60 s): `<CLAUDE_CONFIG_DIR>/.oauth_refresh.lock` and the legacy `<CLAUDE_CONFIG_DIR>.lock`. The
/// account home is the CLI's `CLAUDE_CONFIG_DIR`.
pub fn claude_refresh_lock_paths(home: &str) -> Vec<String> {
    vec![rt::path::join(&[home, ".oauth_refresh.lock"]), format!("{home}.lock")]
}

/// proper-lockfile's default stale age, which Claude Code uses for its refresh lock.
pub const CLAUDE_REFRESH_LOCK_STALE_MS: i64 = 60_000;

pub const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
// Codex signs in with a ChatGPT account; the CLI's public OAuth client refreshes against auth.openai.com. A rejected refresh
// does NOT consume the single-use refresh token, so a wrong/rotated constant fails closed (usage renders stale).
pub const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
// The grok CLI's public OIDC client (the one the device-code link signs in with). A standard-OAuth2 token endpoint: form-encoded
// refresh grant.
pub const GROK_OIDC_ISSUER: &str = "https://auth.x.ai";
pub const GROK_OIDC_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
/// `${GROK_OIDC_ISSUER}/oauth2/token`.
const GROK_TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";

/// The accounts not in `live` whose token expires within `margin_ms`, or whose expiry (epoch ms) is unknown.
pub fn select_accounts_to_refresh(
    accounts: &[AgentAccountRecord],
    live: &IndexSet<String>,
    expiries: &IndexMap<String, Option<i64>>,
    now: i64,
    margin_ms: i64,
) -> Vec<AgentAccountRecord> {
    todo!()
}

/// The HELD accounts the refresher renews ahead of their holder's CLI: one whose CLI adopts a daemon refresh, with a known expiry
/// inside [`HELD_REFRESH_MARGIN_MS`] and above [`HELD_REFRESH_FLOOR_MS`]. An unknown expiry is left to the holder.
pub fn select_held_accounts_to_refresh(
    accounts: &[AgentAccountRecord],
    held: &IndexSet<String>,
    expiries: &IndexMap<String, Option<i64>>,
    now: i64,
) -> Vec<AgentAccountRecord> {
    todo!()
}

/// Why a token endpoint gave no tokens: refused, unreachable, or an answer without a usable pair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenRefreshRefusal {
    /// It answered `invalid_grant`: the refresh token is spent or revoked.
    pub invalid_grant: bool,
}

/// TS `{ ok: true, … } | { ok: false, invalidGrant }`.
pub type TokenRefreshResult<T> = std::result::Result<T, TokenRefreshRefusal>;

/// The Claude token endpoint's answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeRefreshedTokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Epoch ms.
    pub expires_at: Option<f64>,
    /// Seconds from now.
    pub expires_in: Option<f64>,
}

/// `existing` (a `.credentials.json`) with the refreshed tokens and their absolute expiry. TS's default `now` is the clock.
pub fn merge_claude_refreshed_creds(existing: &Value, refreshed: &ClaudeRefreshedTokens, now: i64) -> Value {
    todo!()
}

/// Spends a Claude refresh token. `Err` only when a 200's body is not JSON.
pub async fn refresh_claude_token(refresh_token: &str) -> Result<TokenRefreshResult<ClaudeRefreshedTokens>> {
    todo!()
}

/// The Codex token endpoint's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexRefreshedTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: Option<String>,
}

/// `existing` (a Codex `auth.json`) with the refreshed tokens; the account id is kept.
pub fn merge_codex_refreshed_tokens(existing: &Value, refreshed: &CodexRefreshedTokens) -> Value {
    todo!()
}

/// Spends a Codex refresh token. `Err` only when a 200's body is not JSON.
pub async fn refresh_codex_token(refresh_token: &str) -> Result<TokenRefreshResult<CodexRefreshedTokens>> {
    todo!()
}

/// The Grok token endpoint's answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrokRefreshedTokens {
    pub access_token: String,
    /// `None`: the grant does not rotate.
    pub refresh_token: Option<String>,
    /// Seconds from now.
    pub expires_in: Option<f64>,
}

/// Merge a refresh result into a grok `auth.json` (the issuer::client keyed map): only the preferred (auth.x.ai) entry's token
/// fields change; identity fields (email, user_id, team, …) are preserved. `expires_at` is stored as RFC3339, the same shape the
/// CLI writes. A missing `refresh_token` in the response means the grant does not rotate; the old one is kept. TS's default `now`
/// is the clock. Fails when the expiry is no valid date.
pub fn merge_grok_refreshed_auth(existing: &Value, refreshed: &GrokRefreshedTokens, now: i64) -> Result<Value> {
    todo!()
}

/// Spends a Grok refresh token. `Err` only when a 200's body is not JSON.
pub async fn refresh_grok_token(refresh_token: &str) -> Result<TokenRefreshResult<GrokRefreshedTokens>> {
    todo!()
}
