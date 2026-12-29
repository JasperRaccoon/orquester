//! Port of packages/api/src/auth.ts
//!
//! Remote transport auth: revocable login sessions and API tokens.
//!
//! A password login (`auth_routes::LOGIN`) mints a random session token; the daemon keeps only its SHA-256 digest
//! (`auth-sessions.json`, the config package). Every remote bearer check (the HTTP `Authorization: Bearer`, `?token=` on
//! `/ws`, the other WebSocket routes and the file download, and `/mcp`) accepts a live session or API token and nothing
//! else. The unix socket needs none.
//!
//! Second factor (authenticator codes + one-time recovery codes):
//!
//! - With the factor on, a correct password at `LOGIN` answers an [`AuthSecondFactorChallenge`] instead of a token;
//!   `SECOND_FACTOR_LOGIN` trades the challenge plus a `code` for the token.
//! - Wherever a `code` is accepted it is EITHER a 6-digit authenticator code OR an unused recovery code (`xxxxx-xxxxx`;
//!   case, spaces and dashes are ignored). A recovery code is used up.
//! - Management routes are bearer-gated. On the remote transport they need the owner's proof
//!   ([`AuthSecondFactorProof`]); over the unix socket none. A wrong proof answers 403 `INVALID_PROOF` (never 401: the
//!   caller's session is still good) with `field` naming it.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `Device`: a password login with a sliding idle expiry. `Api`: a named token that lasts until revoked. (The stored
/// record's kind: the same union in TS.)
pub use orq_config_3::config_pkg::auth_sessions::AuthSessionKind;

/// Every token the daemon mints starts with this.
pub const AUTH_TOKEN_PREFIX: &str = "orq_";

/// Whether `value` has the shape of a token the daemon mints (`orq_` + 32 random bytes as unpadded base64url). Shape only:
/// whether it is live is the daemon's call. (TS takes `unknown`: no non-string is one.)
pub fn is_auth_token_shape(value: &str) -> bool {
    rt::re!(r"^orq_[A-Za-z0-9_-]{43}$").test(value)
}

/// A device login or API token as the management routes list it. Never carries the token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSessionSummary {
    pub id: String,
    /// The device (from its user agent) or the name given to an API token.
    pub label: String,
    pub kind: AuthSessionKind,
    pub created_at: String,
    pub last_used_at: String,
    /// Device sessions: when they lapse unless used again. `null` for API tokens.
    pub expires_at: Option<String>,
    /// The session this request authenticated with ("this device").
    pub current: bool,
}

/// POST `auth_routes::LOGIN`: public, throttled per IP.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthLoginRequest {
    /// Required when `requiresUsername`; compared trimmed and lowercased.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub password: String,
    /// Optional device label; the daemon falls back to the request's user agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// The token is shown once: the daemon keeps only its digest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthIssuedTokenResponse {
    pub token: String,
    pub session: AuthSessionSummary,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSessionsResponse {
    pub sessions: Vec<AuthSessionSummary>,
}

/// POST `auth_routes::TOKENS`. On the remote transport the caller re-proves the owner: `password` always, and `code` too while the
/// second factor is on (a wrong one → 403 `INVALID_PROOF`). Over the unix socket neither is needed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateApiTokenRequest {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Required while the second factor is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeAuthSessionsResponse {
    #[serde(with = "rt::serde_ext::int")]
    pub revoked: i64,
}

/// POST `auth_routes::VERIFY_PASSWORD`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyPasswordRequest {
    pub password: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyPasswordResponse {
    pub ok: bool,
}

// Second factor: authenticator (TOTP) codes + one-time recovery codes

/// `login`'s answer while the second factor is on and the password was right.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorChallenge {
    pub second_factor_required: bool,
    /// Opaque, single use; pass it to `secondFactorLogin`.
    pub challenge: String,
    /// ISO time after which the challenge is refused (`CHALLENGE_EXPIRED`).
    pub expires_at: String,
}

/// POST `auth_routes::LOGIN` answers one of these.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AuthLoginResponse {
    IssuedToken(AuthIssuedTokenResponse),
    Challenge(AuthSecondFactorChallenge),
}

/// Whether `value` is an [`AuthSecondFactorChallenge`]: the factor is required, with a string `challenge` and `expiresAt`.
pub fn is_second_factor_challenge(value: &Value) -> bool {
    value.get("secondFactorRequired") == Some(&Value::Bool(true))
        && value.get("challenge").is_some_and(Value::is_string)
        && value.get("expiresAt").is_some_and(Value::is_string)
}

/// POST `auth_routes::SECOND_FACTOR_LOGIN`: public, throttled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorLoginRequest {
    pub challenge: String,
    /// An authenticator code or a recovery code.
    pub code: String,
    /// Optional device label; the daemon falls back to the request's user agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// What a remote caller sends to re-prove it is the owner. Ignored over the unix socket.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorProof {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Required while the second factor is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// A correct password followed by a wrong code: the password has leaked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorFailedChallenge {
    /// ISO time of the latest such attempt.
    pub at: String,
    /// Client IP it came from.
    pub ip: String,
}

/// GET `auth_routes::SECOND_FACTOR`. Never carries the secret or the recovery codes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorStatusResponse {
    pub enabled: bool,
    /// ISO time it was turned on; `null` while off.
    pub enabled_at: Option<String>,
    /// Unused recovery codes; 0 while off.
    #[serde(with = "rt::serde_ext::int")]
    pub recovery_codes_remaining: i64,
    /// The second-factor file exists but cannot be read or parsed: the factor counts as ON and no password login can finish until
    /// it is fixed or reset (`deploy.sh reset-2fa`). `enabled` is true.
    pub unavailable: bool,
    /// Latest correct-password-wrong-code attempt, until dismissed; `null` when none.
    pub last_failed_challenge: Option<AuthSecondFactorFailedChallenge>,
}

/// POST `auth_routes::SECOND_FACTOR_SETUP`: needs `password` remotely; 409 `SECOND_FACTOR_ENABLED` when already on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorSetupRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// A pending enrollment for the caller, held in daemon memory until `expiresAt`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorSetupResponse {
    /// RFC 4648 base32, no padding: for typing into an authenticator by hand.
    pub secret: String,
    /// `otpauth://totp/...`: what the QR code encodes.
    pub otpauth_uri: String,
    pub expires_at: String,
}

/// POST `auth_routes::SECOND_FACTOR_ENABLE`: a code from the PENDING secret. 409 `NO_PENDING_SETUP` when the caller has none
/// (expired, or never started); 403 `INVALID_PROOF` (`field: "code"`) when the code is wrong. Turning on revokes every other device
/// session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSecondFactorEnableRequest {
    pub code: String,
}

/// The new recovery codes, shown once (the daemon keeps only digests).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthRecoveryCodesResponse {
    pub recovery_codes: Vec<String>,
}

/// TS `authErrorCodes`: the error `code`s the auth routes answer (in the JSON body's `code`).
pub mod auth_error_codes {
    pub const INVALID_CREDENTIALS: &str = "INVALID_CREDENTIALS";
    pub const TOO_MANY_ATTEMPTS: &str = "TOO_MANY_ATTEMPTS";
    /// `secondFactorLogin`: wrong code (the challenge may still be retried). 401.
    pub const INVALID_CODE: &str = "INVALID_CODE";
    /// `secondFactorLogin`: unknown, expired, used or exhausted challenge — start over with the password. 401.
    pub const CHALLENGE_EXPIRED: &str = "CHALLENGE_EXPIRED";
    /// The second-factor file is unreadable: password logins cannot finish. 503.
    pub const SECOND_FACTOR_UNAVAILABLE: &str = "SECOND_FACTOR_UNAVAILABLE";
    /// A management route's password or code is missing or wrong. 403, with `field`.
    pub const INVALID_PROOF: &str = "INVALID_PROOF";
    pub const SECOND_FACTOR_ENABLED: &str = "SECOND_FACTOR_ENABLED";
    pub const SECOND_FACTOR_DISABLED: &str = "SECOND_FACTOR_DISABLED";
    pub const NO_PENDING_SETUP: &str = "NO_PENDING_SETUP";
    /// A revocation holds until the daemon restarts: the sessions file could not be written. 500.
    pub const REVOCATION_NOT_SAVED: &str = "REVOCATION_NOT_SAVED";
}

/// Longest label a session or API token keeps.
pub const AUTH_SESSION_LABEL_MAX: usize = 120;

/// TS `authRoutes`.
pub mod auth_routes {
    /// GET → `AuthInfoResponse`. Public.
    pub const INFO: &str = "/api/auth/info";
    /// POST `AuthLoginRequest` → `AuthLoginResponse`: a token, or a second-factor challenge while the factor is on. Public,
    /// throttled per IP.
    pub const LOGIN: &str = "/api/auth/login";
    /// POST `AuthSecondFactorLoginRequest` → `AuthIssuedTokenResponse`. Public, throttled.
    pub const SECOND_FACTOR_LOGIN: &str = "/api/auth/login/second-factor";
    /// POST → 204. Revokes the session the request authenticated with.
    pub const LOGOUT: &str = "/api/auth/logout";
    /// POST `VerifyPasswordRequest` → `VerifyPasswordResponse`. Retype-the-password gates (the archived-data curtain); throttled
    /// per IP like a login.
    pub const VERIFY_PASSWORD: &str = "/api/auth/verify-password";
    /// GET → `AuthSessionsResponse`.
    pub const SESSIONS: &str = "/api/auth/sessions";
    /// POST → `RevokeAuthSessionsResponse`. Revokes every session and API token but the current one.
    pub const REVOKE_OTHERS: &str = "/api/auth/sessions/revoke-others";
    /// POST `CreateApiTokenRequest` → `AuthIssuedTokenResponse`.
    pub const TOKENS: &str = "/api/auth/tokens";
    /// GET → `AuthSecondFactorStatusResponse`.
    pub const SECOND_FACTOR: &str = "/api/auth/second-factor";
    /// POST `AuthSecondFactorSetupRequest` → `AuthSecondFactorSetupResponse`.
    pub const SECOND_FACTOR_SETUP: &str = "/api/auth/second-factor/setup";
    /// POST `AuthSecondFactorEnableRequest` → `AuthRecoveryCodesResponse`.
    pub const SECOND_FACTOR_ENABLE: &str = "/api/auth/second-factor/enable";
    /// POST `AuthSecondFactorProof` → `AuthRecoveryCodesResponse`; the old codes stop working.
    pub const SECOND_FACTOR_RECOVERY_CODES: &str = "/api/auth/second-factor/recovery-codes";
    /// POST `AuthSecondFactorProof` → 204. 409 `SECOND_FACTOR_DISABLED` when already off.
    pub const SECOND_FACTOR_DISABLE: &str = "/api/auth/second-factor/disable";
    /// POST → 204. Clears `lastFailedChallenge`.
    pub const SECOND_FACTOR_DISMISS_ALERT: &str = "/api/auth/second-factor/dismiss-alert";
}

/// DELETE → 204. Revokes one session or API token.
pub fn auth_session_path(id: &str) -> String {
    format!("{}/{}", auth_routes::SESSIONS, rt::uri::encode_uri_component(id))
}

#[cfg(test)]
#[path = "auth_test.rs"]
mod auth_test;
