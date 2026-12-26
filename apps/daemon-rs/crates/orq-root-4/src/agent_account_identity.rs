//! Port of apps/daemon/src/agent-account-identity.ts
//!
//! What a CLI's credential file says about its login. Every `parsed` is the file as read; `Value::Null` stands for TS's
//! `undefined` (an unreadable file).
use orq_config_3::config_pkg::AgentAccountAgent;
use serde_json::{Map, Value};

/// The agent a credential file belongs to.
pub type DetectedAgent = AgentAccountAgent;

/// Which CLI wrote this credential file.
pub fn detect_agent_from_blob(parsed: &Value) -> Option<DetectedAgent> {
    todo!()
}

/// The grok CLI's `auth.json` is keyed by `"<oidc issuer>::<client id>"` with the token record as the value (`key` = access
/// token). Prefers the auth.x.ai (SuperGrok) entry when several accumulate: same rule as the usage source.
pub fn grok_auth_entry(parsed: &Value) -> Option<&Map<String, Value>> {
    todo!()
}

/// What [`parse_grok_identity`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokIdentity {
    pub email: Option<String>,
    pub user_id: Option<String>,
}

/// The identity fields of the preferred `auth.json` entry.
pub fn parse_grok_identity(parsed: &Value) -> GrokIdentity {
    todo!()
}

/// Whether a Claude credential blob carries a usable OAuth token: a refresh token alone can recover, an access token alone
/// works until it expires. A stale or logged-out keychain entry keeps the record but with both tokens empty.
pub fn claude_blob_has_tokens(parsed: &Value) -> bool {
    todo!()
}

/// What [`claude_login_status`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeLoginStatus {
    /// ISO.
    pub login_expires_at: Option<String>,
    pub needs_reauth: bool,
}

/// Only safe login metadata leaves the daemon. Access-token expiry is a login deadline only when there is no refresh token
/// to renew it.
pub fn claude_login_status(parsed: &Value) -> ClaudeLoginStatus {
    todo!()
}

/// `claudeAiOauth.subscriptionType`.
pub fn claude_plan_from_blob(parsed: &Value) -> Option<String> {
    todo!()
}

/// The claims of a JWT, unverified; `None` when it does not decode to an object.
pub fn decode_jwt_payload(jwt: &str) -> Option<Map<String, Value>> {
    todo!()
}

/// What [`parse_codex_identity`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexIdentity {
    pub email: Option<String>,
    pub account_id: Option<String>,
}

/// The email of the id token and the ChatGPT account id (the file's own, else the id token's claim).
pub fn parse_codex_identity(parsed: &Value) -> CodexIdentity {
    todo!()
}

/// The ChatGPT plan a Codex `auth.json` names (`plus`, `pro`, `team`, `free`, …): the access token's
/// `https://api.openai.com/auth` → `chatgpt_plan_type` claim, else the id token's. `None` when neither says. A display and
/// eligibility hint only: the token can predate a plan change.
pub fn parse_codex_plan(parsed: &Value) -> Option<String> {
    todo!()
}
