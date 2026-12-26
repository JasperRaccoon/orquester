//! Port of packages/config/src/auth-second-factor.ts
//!
//! `<appdir>/daemon/auth-second-factor.json`: the remote login's second factor (authenticator codes + recovery codes).
//!
//! `totp` present: the factor is on. Absent file: off (deleting it is the documented server-side reset). Unlike
//! `auth-sessions.json`, a file that is not a readable version-1 file is NOT moved aside: the parse is an error and the daemon
//! treats the factor as on and unusable (fail closed). Unknown keys are kept and written back unchanged; a recovery-code record
//! that does not read is kept verbatim and never accepted. Any change to an existing field's TYPE or MEANING must bump the file
//! `version`.
use rt::json::{self, Value};
use rt::re;
use serde::{Deserialize, Serialize};
use zod::z;

type Map = json::Map<String, Value>;

zod::schema! {
    pub static AUTH_TOTP_RECORD_SCHEMA = z::object([
        ("secret", z::string().regex(re!(r"^[A-Z2-7]{16,}$"))),
        ("enabledAt", z::string()),
        ("lastUsedStep", z::number().int().min(-1)),
    ])
    .passthrough();

    pub static AUTH_RECOVERY_CODE_RECORD_SCHEMA = z::object([("digest", z::string().regex(re!(r"^[0-9a-f]{64}$")))]).passthrough();

    pub static AUTH_FAILED_CHALLENGE_RECORD_SCHEMA = z::object([("at", z::string()), ("ip", z::string().max(200))]).passthrough();
}

/// The authenticator.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthTotpRecord {
    /// RFC 4648 base32, no padding: the one value in the file that authenticates.
    pub secret: String,
    pub enabled_at: String,
    /// Latest accepted 30-second step (`floor(unixSeconds / 30)`), -1 before any: no step at or before it is accepted again.
    #[serde(with = "rt::serde_ext::int")]
    pub last_used_step: i64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One unused recovery code.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthRecoveryCodeRecord {
    /// Lowercase hex SHA-256 of the normalised code.
    pub digest: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The latest correct-password-wrong-code attempt, until dismissed.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthFailedChallengeRecord {
    pub at: String,
    pub ip: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `auth-second-factor.json`. Not serialised as is: `serialize_auth_second_factor_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthSecondFactorFile {
    /// Always 1.
    pub version: i64,
    pub totp: Option<AuthTotpRecord>,
    pub recovery_codes: Vec<AuthRecoveryCodeRecord>,
    /// Recovery-code records this build cannot read, kept verbatim and never accepted.
    pub unreadable_recovery_codes: Vec<Value>,
    pub last_failed_challenge: Option<AuthFailedChallengeRecord>,
    /// Every top-level key this build does not know, exactly as found; `None` when there is none.
    pub extra: Option<Map>,
}

/// The factor off.
pub fn create_default_auth_second_factor_file() -> AuthSecondFactorFile {
    AuthSecondFactorFile { version: 1, totp: None, recovery_codes: vec![], unreadable_recovery_codes: vec![], last_failed_challenge: None, extra: None }
}

/// Read `auth-second-factor.json`. An error on anything that is not a version-1 file: the caller must then treat the factor as
/// on and unusable. A `lastFailedChallenge` that does not read is dropped (a notice, not a credential).
pub fn parse_auth_second_factor_file(raw: &Value) -> rt::Result<AuthSecondFactorFile> {
    todo!()
}

/// The file as written: unknown keys first, then the known ones; unreadable codes after the readable ones.
pub fn serialize_auth_second_factor_file(file: &AuthSecondFactorFile) -> String {
    todo!()
}
