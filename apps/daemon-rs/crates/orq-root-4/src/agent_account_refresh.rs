//! Port of apps/daemon/src/agent-account-refresh.ts
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{AgentAccountAgent, AgentAccountRecord};
use rt::fetch::{RequestInit, Response};
use rt::url::UrlSearchParams;
use rt::{Error, Result, date::Date, json, num};
use serde_json::{Map, Value, json};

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
    let due = |a: &&AgentAccountRecord| {
        if live.contains(&a.id) {
            return false;
        }
        // Unknown expiry: refresh to be safe.
        expiries.get(&a.id).copied().flatten().is_none_or(|exp| exp <= now + margin_ms)
    };
    accounts.iter().filter(due).cloned().collect()
}

/// The HELD accounts the refresher renews ahead of their holder's CLI: one whose CLI adopts a daemon refresh, with a known expiry
/// inside [`HELD_REFRESH_MARGIN_MS`] and above [`HELD_REFRESH_FLOOR_MS`]. An unknown expiry is left to the holder.
pub fn select_held_accounts_to_refresh(
    accounts: &[AgentAccountRecord],
    held: &IndexSet<String>,
    expiries: &IndexMap<String, Option<i64>>,
    now: i64,
) -> Vec<AgentAccountRecord> {
    let due = |a: &&AgentAccountRecord| {
        if !held.contains(&a.id) || !HOST_CLI_ADOPTS_DAEMON_REFRESH.get(a.agent) {
            return false;
        }
        expiries.get(&a.id).copied().flatten().is_some_and(|exp| exp.saturating_sub(now) > HELD_REFRESH_FLOOR_MS && exp <= now + HELD_REFRESH_MARGIN_MS)
    };
    accounts.iter().filter(due).cloned().collect()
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
    /// Epoch ms. An answer that is no number is NaN, which the credential holds as `null`: an unknown expiry, not a passed one.
    pub expires_at: Option<f64>,
    /// Seconds from now.
    pub expires_in: Option<f64>,
}

/// `{ ...(value ?? {}) }`.
fn spread_of(value: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(value) = value {
        json::spread(&mut out, value);
    }
    out
}

/// The tokens of a refresh answer: `Err(refusal)` when it was not `ok`, the body otherwise.
async fn refresh_body(res: Response) -> Result<TokenRefreshResult<Value>> {
    if !res.ok() {
        let invalid_grant = res.json().await.is_ok_and(|body| json::get_str(&body, &["error"]) == Some("invalid_grant"));
        return Ok(Err(TokenRefreshRefusal { invalid_grant }));
    }
    let body = res.json().await?;
    if body.is_null() {
        return Err(Error::type_error("Cannot read properties of null (reading 'access_token')"));
    }
    Ok(Ok(body))
}

/// `body[key]`, `None` when it is missing or empty.
fn token(body: &Value, key: &str) -> Option<String> {
    json::get_str(body, &[key]).filter(|t| !t.is_empty()).map(str::to_owned)
}
/// `existing` (a `.credentials.json`) with the refreshed tokens and their absolute expiry. TS's default `now` is the clock.
pub fn merge_claude_refreshed_creds(existing: &Value, refreshed: &ClaudeRefreshedTokens, now: i64) -> Value {
    let mut oauth = spread_of(existing.get("claudeAiOauth"));
    oauth.insert("accessToken".into(), json!(refreshed.access_token));
    oauth.insert("refreshToken".into(), json!(refreshed.refresh_token));
    // OAuth token endpoints return `expires_in` (seconds from now); the on-disk credential stores an absolute `expiresAt` (ms).
    // Convert so the refreshed token isn't treated as already-expired. Fall back to an absolute `expires_at`.
    if let Some(expires_in) = refreshed.expires_in {
        oauth.insert("expiresAt".into(), json::number(now as f64 + expires_in * 1000.0));
    } else if let Some(expires_at) = refreshed.expires_at {
        oauth.insert("expiresAt".into(), json::number(expires_at));
    }
    let mut merged = spread_of(Some(existing));
    merged.insert("claudeAiOauth".into(), oauth.into());
    merged.into()
}

/// Spends a Claude refresh token. `Err` only when a 200's body is not JSON.
pub async fn refresh_claude_token(refresh_token: &str) -> Result<TokenRefreshResult<ClaudeRefreshedTokens>> {
    let init = RequestInit {
        method: Some("POST".into()),
        headers: [("Content-Type", "application/json")].into(),
        body: json::stringify(&json!({ "grant_type": "refresh_token", "refresh_token": refresh_token, "client_id": CLAUDE_CLIENT_ID })).into(),
        ..Default::default()
    };
    let Ok(res) = rt::fetch(CLAUDE_TOKEN_URL, init).await else { return Ok(Err(TokenRefreshRefusal::default())) };
    let body = match refresh_body(res).await? {
        Ok(body) => body,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let (Some(access_token), Some(refresh_token)) = (token(&body, "access_token"), token(&body, "refresh_token")) else {
        return Ok(Err(TokenRefreshRefusal::default()));
    };
    let expires_at = body.get("expires_at").map(|at| at.as_f64().unwrap_or(f64::NAN));
    // TS multiplies it, which makes a number of whatever it is.
    let expires_in = body.get("expires_in").map(num::number_value);
    Ok(Ok(ClaudeRefreshedTokens { access_token, refresh_token, expires_at, expires_in }))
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
    let mut tokens = spread_of(existing.get("tokens"));
    tokens.insert("access_token".into(), json!(refreshed.access_token));
    tokens.insert("refresh_token".into(), json!(refreshed.refresh_token));
    if let Some(id_token) = &refreshed.id_token {
        tokens.insert("id_token".into(), json!(id_token));
    }
    let mut merged = spread_of(Some(existing));
    merged.insert("tokens".into(), tokens.into());
    merged.into()
}

/// Spends a Codex refresh token. `Err` only when a 200's body is not JSON.
pub async fn refresh_codex_token(refresh_token: &str) -> Result<TokenRefreshResult<CodexRefreshedTokens>> {
    let init = RequestInit {
        method: Some("POST".into()),
        headers: [("Content-Type", "application/json")].into(),
        body: json::stringify(&json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": CODEX_CLIENT_ID,
            "scope": "openid profile email"
        }))
        .into(),
        ..Default::default()
    };
    let Ok(res) = rt::fetch(CODEX_TOKEN_URL, init).await else { return Ok(Err(TokenRefreshRefusal::default())) };
    let body = match refresh_body(res).await? {
        Ok(body) => body,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let (Some(access_token), Some(refresh_token)) = (token(&body, "access_token"), token(&body, "refresh_token")) else {
        return Ok(Err(TokenRefreshRefusal::default()));
    };
    let id_token = json::get_str(&body, &["id_token"]).map(str::to_owned);
    Ok(Ok(CodexRefreshedTokens { access_token, refresh_token, id_token }))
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
    let Some(map) = existing.as_object() else { return Ok(existing.clone()) };
    let mut keys = map.iter().filter(|(k, v)| k.contains("::") && (v.is_object() || v.is_array())).peekable();
    let first = keys.peek().copied();
    let Some((key, value)) = keys.find(|(k, _)| k.contains("auth.x.ai")).or(first) else { return Ok(existing.clone()) };
    let mut entry = spread_of(Some(value));
    entry.insert("key".into(), json!(refreshed.access_token));
    if let Some(refresh_token) = refreshed.refresh_token.as_ref().filter(|t| !t.is_empty()) {
        entry.insert("refresh_token".into(), json!(refresh_token));
    }
    if let Some(expires_in) = refreshed.expires_in {
        entry.insert("expires_at".into(), json!(Date::new(now as f64 + expires_in * 1000.0).to_iso_string()?));
    }
    let mut merged = map.clone();
    merged.insert(key.clone(), entry.into());
    Ok(merged.into())
}

/// Spends a Grok refresh token. `Err` only when a 200's body is not JSON.
pub async fn refresh_grok_token(refresh_token: &str) -> Result<TokenRefreshResult<GrokRefreshedTokens>> {
    let form = UrlSearchParams::from_pairs([("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", GROK_OIDC_CLIENT_ID)]);
    let init = RequestInit {
        method: Some("POST".into()),
        headers: [("Content-Type", "application/x-www-form-urlencoded")].into(),
        body: form.to_string().into(),
        ..Default::default()
    };
    let Ok(res) = rt::fetch(GROK_TOKEN_URL, init).await else { return Ok(Err(TokenRefreshRefusal::default())) };
    let body = match refresh_body(res).await? {
        Ok(body) => body,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let Some(access_token) = token(&body, "access_token") else { return Ok(Err(TokenRefreshRefusal::default())) };
    Ok(Ok(GrokRefreshedTokens { access_token, refresh_token: token(&body, "refresh_token"), expires_in: json::get_num(&body, &["expires_in"]) }))
}

#[cfg(test)]
#[path = "agent_account_refresh_test.rs"]
mod agent_account_refresh_test;
