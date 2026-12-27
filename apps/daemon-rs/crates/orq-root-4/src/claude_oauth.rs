//! Port of apps/daemon/src/claude-oauth.ts
//!
//! The Claude.ai login of `claude auth login` in its manual-redirect form (constants and request shapes read from the Claude Code
//! 2.1.285 bundle): an OAuth authorization-code grant with PKCE whose redirect is Anthropic's own callback page, which shows the
//! user a `code#state` string to paste back. There is no device-code flow for Claude.ai accounts.
use crate::agent_account_refresh::{CLAUDE_CLIENT_ID, CLAUDE_TOKEN_URL};
use rt::abort::AbortSignal;
use rt::fetch::RequestInit;
use rt::url::{Url, UrlSearchParams};
use rt::{Error, Result, base64, crypto, json, re, str16};
use serde_json::{Map, Value, json};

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
    let random = || base64::encode_url(crypto::random_bytes(32));
    ClaudeOAuthPkce { verifier: random(), state: random() }
}

/// The Claude.ai page to sign in on.
pub fn claude_authorize_url(pkce: &ClaudeOAuthPkce) -> String {
    let params = UrlSearchParams::from_pairs([
        ("code", "true".to_owned()),
        ("client_id", CLAUDE_CLIENT_ID.to_owned()),
        ("response_type", "code".to_owned()),
        ("redirect_uri", MANUAL_REDIRECT_URL.to_owned()),
        ("scope", SCOPES.join(" ")),
        ("code_challenge", crypto::sha256().update(&pkce.verifier).digest_base64url()),
        ("code_challenge_method", "S256".to_owned()),
        ("state", pkce.state.clone()),
    ]);
    format!("{AUTHORIZE_URL}?{params}")
}

/// Split what the user pasted into the authorization code and its state: the callback page's `code#state`, or the callback URL
/// itself.
pub fn parse_claude_authorization_code(input: &str) -> Option<ClaudeAuthorizationCode> {
    let text = str16::trim(input);
    let pair = |code: Option<&str>, state: Option<&str>| {
        let (code, state) = (code.filter(|c| !c.is_empty())?, state.filter(|s| !s.is_empty())?);
        Some(ClaudeAuthorizationCode { code: code.to_owned(), state: state.to_owned() })
    };
    if re!(r"^https?:\/\/", "i").test(text) {
        let url = Url::parse(text).ok()?;
        let params = url.search_params();
        return pair(params.get("code"), params.get("state"));
    }
    let mut parts = text.split('#');
    pair(parts.next(), parts.next())
}

/// Exchange an authorization code for tokens. The outer `Err` is an answer TS throws on (a body that is `null`).
pub async fn exchange_claude_authorization_code(
    code: &str,
    pkce: &ClaudeOAuthPkce,
) -> Result<std::result::Result<ClaudeOAuthTokens, ClaudeCodeExchangeError>> {
    let refused = |error: String, invalid_code: bool| Ok(Err(ClaudeCodeExchangeError { error, invalid_code }));
    let init = RequestInit {
        method: Some("POST".into()),
        headers: [("Content-Type", "application/json")].into(),
        body: json::stringify(&json!({
            "grant_type": "authorization_code",
            "code": code,
            "redirect_uri": MANUAL_REDIRECT_URL,
            "client_id": CLAUDE_CLIENT_ID,
            "code_verifier": pkce.verifier,
            "state": pkce.state
        }))
        .into(),
        signal: Some(AbortSignal::timeout(REQUEST_TIMEOUT_MS)),
        ..Default::default()
    };
    let res = match rt::fetch(CLAUDE_TOKEN_URL, init).await {
        Ok(res) => res,
        Err(error) => return refused(format!("Claude token exchange failed: {}", error.message()), false),
    };
    let body = res.json().await.unwrap_or_else(|_| json!({}));
    let string = |key: &str| json::get_str(&body, &[key]);
    if !res.ok() {
        if body.is_null() {
            return Err(Error::type_error("Cannot read properties of null (reading 'error_description')"));
        }
        let invalid_code = res.status() == 400 || res.status() == 401;
        let detail = string("error_description")
            .filter(|d| !d.is_empty())
            .or_else(|| string("error"))
            .map_or_else(|| format!("HTTP {}", res.status()), str::to_owned);
        let error = if invalid_code {
            format!("That code was not accepted ({detail}). Open the link again for a fresh one.")
        } else {
            format!("Claude token exchange failed: {detail}")
        };
        return refused(error, invalid_code);
    }
    if body.is_null() {
        return Err(Error::type_error("Cannot read properties of null (reading 'access_token')"));
    }
    let access_token = string("access_token").unwrap_or("").to_owned();
    let refresh_token = string("refresh_token").unwrap_or("").to_owned();
    if access_token.is_empty() || refresh_token.is_empty() {
        return refused("Claude returned no usable token pair".into(), false);
    }
    let email = json::get_str(&body, &["account", "email_address"]).filter(|e| !e.is_empty());
    Ok(Ok(ClaudeOAuthTokens {
        access_token,
        refresh_token,
        expires_in: json::get_num(&body, &["expires_in"]),
        refresh_token_expires_in: json::get_num(&body, &["refresh_token_expires_in"]),
        scope: string("scope").map(str::to_owned),
        email: email.map(str::to_owned),
    }))
}

/// The login's plan. A failed lookup only leaves it unknown; the login itself stands.
pub async fn fetch_claude_profile(access_token: &str) -> ClaudeProfile {
    let lookup = async {
        let init = RequestInit {
            headers: [("Authorization", format!("Bearer {access_token}")), ("Content-Type", "application/json".into())].into(),
            signal: Some(AbortSignal::timeout(10_000)),
            ..Default::default()
        };
        let res = rt::fetch(PROFILE_URL, init).await?;
        if !res.ok() {
            return Ok(ClaudeProfile::default());
        }
        let body = res.json().await?;
        let kind = json::get_str(&body, &["organization", "organization_type"]);
        Ok::<_, Error>(ClaudeProfile {
            subscription_type: kind.and_then(|kind| SUBSCRIPTION_TYPES.iter().find(|(from, _)| *from == kind)).map(|(_, to)| (*to).to_owned()),
            rate_limit_tier: json::get_str(&body, &["organization", "rate_limit_tier"]).map(str::to_owned),
        })
    };
    lookup.await.unwrap_or_default()
}

/// The Claude CLI's native `.credentials.json`, as its own login saves it. TS's default `now` is the clock.
pub fn claude_credentials_from_tokens(tokens: &ClaudeOAuthTokens, profile: &ClaudeProfile, now: i64) -> Value {
    let mut oauth = Map::new();
    oauth.insert("accessToken".into(), json!(tokens.access_token));
    oauth.insert("refreshToken".into(), json!(tokens.refresh_token));
    if let Some(expires_in) = tokens.expires_in {
        oauth.insert("expiresAt".into(), json::number(now as f64 + expires_in * 1000.0));
    }
    if let Some(expires_in) = tokens.refresh_token_expires_in {
        oauth.insert("refreshTokenExpiresAt".into(), json::number(now as f64 + expires_in * 1000.0));
    }
    let scope = tokens.scope.clone().unwrap_or_else(|| SCOPES.join(" "));
    oauth.insert("scopes".into(), json!(scope.split(' ').filter(|s| !s.is_empty()).collect::<Vec<_>>()));
    oauth.insert("subscriptionType".into(), json!(profile.subscription_type));
    oauth.insert("rateLimitTier".into(), json!(profile.rate_limit_tier));
    json!({ "claudeAiOauth": oauth })
}
