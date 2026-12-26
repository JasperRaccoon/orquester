//! Port of apps/daemon/src/claude-oauth.ts
//!
//! The Claude.ai login of `claude auth login` in its manual-redirect form (constants and request shapes read from the Claude Code
//! 2.1.285 bundle): an OAuth authorization-code grant with PKCE whose redirect is Anthropic's own callback page, which shows the
//! user a `code#state` string to paste back. There is no device-code flow for Claude.ai accounts.
use rt::Result;
use serde_json::Value;

const AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
const MANUAL_REDIRECT_URL: &str = "https://platform.claude.com/oauth/code/callback";
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// The CLI's Claude.ai login scopes; `user:inference` marks a subscription login the CLI will persist.
const SCOPES: &[&str] =
    &["org:create_api_key", "user:profile", "user:inference", "user:sessions:claude_code", "user:mcp_servers", "user:file_upload", "user:plugins"];
/// Organization type → the CLI's `subscriptionType`.
const SUBSCRIPTION_TYPES: &[(&str, &str)] = &[("claude_max", "max"), ("claude_pro", "pro"), ("claude_enterprise", "enterprise"), ("claude_team", "team")];
const REQUEST_TIMEOUT_MS: i64 = 30_000;

/// The secrets of one sign-in; the verifier never leaves the daemon.
#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeOAuthPkce {
    pub verifier: String,
    pub state: String,
}

/// The token endpoint's answer to an authorization code.
#[derive(Clone, Default, PartialEq)]
pub struct ClaudeOAuthTokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds from now.
    pub expires_in: Option<f64>,
    /// Seconds from now.
    pub refresh_token_expires_in: Option<f64>,
    pub scope: Option<String>,
    pub email: Option<String>,
}

/// The plan fields the CLI stores next to its tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeProfile {
    pub subscription_type: Option<String>,
    pub rate_limit_tier: Option<String>,
}

/// A pasted `code#state`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeAuthorizationCode {
    pub code: String,
    pub state: String,
}

/// Why a code was not exchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeCodeExchangeError {
    pub error: String,
    /// The endpoint refused the code itself.
    pub invalid_code: bool,
}

/// A fresh random verifier and state.
pub fn create_claude_o_auth_pkce() -> ClaudeOAuthPkce {
    todo!()
}

/// The Claude.ai page to sign in on.
pub fn claude_authorize_url(pkce: &ClaudeOAuthPkce) -> String {
    todo!()
}

/// Split what the user pasted into the authorization code and its state: the callback page's `code#state`, or the callback URL
/// itself.
pub fn parse_claude_authorization_code(input: &str) -> Option<ClaudeAuthorizationCode> {
    todo!()
}

/// Exchange an authorization code for tokens. The outer `Err` is an answer TS throws on (a body that is `null`).
pub async fn exchange_claude_authorization_code(
    code: &str,
    pkce: &ClaudeOAuthPkce,
) -> Result<std::result::Result<ClaudeOAuthTokens, ClaudeCodeExchangeError>> {
    todo!()
}

/// The login's plan. A failed lookup only leaves it unknown; the login itself stands.
pub async fn fetch_claude_profile(access_token: &str) -> ClaudeProfile {
    todo!()
}

/// The Claude CLI's native `.credentials.json`, as its own login saves it. TS's default `now` is the clock.
pub fn claude_credentials_from_tokens(tokens: &ClaudeOAuthTokens, profile: &ClaudeProfile, now: i64) -> Value {
    todo!()
}
