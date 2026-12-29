//! Port of packages/config/src/auth-second-factor.ts
//!
//! `<appdir>/daemon/auth-second-factor.json`: the remote login's second factor (authenticator codes + recovery codes).
//!
//! `totp` present: the factor is on. Absent file: off (deleting it is the documented server-side reset). Unlike
//! `auth-sessions.json`, a file that is not a readable version-1 file is NOT moved aside: the parse is an error and the daemon
//! treats the factor as on and unusable (fail closed). Unknown keys are kept and written back unchanged; a recovery-code record
//! that does not read is kept verbatim and never accepted. Any change to an existing field's TYPE or MEANING must bump the file
//! `version`.
use orq_config_1::config_pkg::records::{read_records, with_unread, without_keys};
use rt::json::{self, Value};
use rt::{Error, re};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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
    let Some(record) = raw.as_object() else {
        return Err(Error::new("Not a second-factor file (not an object)"));
    };
    let version = record.get("version");
    if version.and_then(json::num) != Some(1.0) {
        let version = version.map_or_else(|| "undefined".into(), json::stringify);
        return Err(Error::new(format!("Not a version-1 second-factor file (version {version})")));
    }
    let totp = match record.get("totp") {
        None => None,
        Some(totp) => {
            let parsed = AUTH_TOTP_RECORD_SCHEMA.safe_parse_as(totp);
            Some(parsed.map_err(|_| Error::new("Not a second-factor file (totp does not read)"))?)
        }
    };
    if record.get("recoveryCodes").is_some_and(|codes| !codes.is_array()) {
        return Err(Error::new("Not a second-factor file (recoveryCodes is not a list)"));
    }
    let mut digests = HashSet::new();
    let (recovery_codes, unreadable_recovery_codes) =
        read_records(record.get("recoveryCodes"), &AUTH_RECOVERY_CODE_RECORD_SCHEMA, |code: &AuthRecoveryCodeRecord| digests.insert(code.digest.clone()));
    let extra = without_keys(record, &["version", "totp", "recoveryCodes", "lastFailedChallenge"]);
    Ok(AuthSecondFactorFile {
        version: 1,
        totp,
        recovery_codes,
        unreadable_recovery_codes,
        last_failed_challenge: AUTH_FAILED_CHALLENGE_RECORD_SCHEMA.safe_parse_as(record.get("lastFailedChallenge")).ok(),
        extra: (!extra.is_empty()).then_some(extra),
    })
}

/// The file as written: unknown keys first, then the known ones; unreadable codes after the readable ones.
pub fn serialize_auth_second_factor_file(file: &AuthSecondFactorFile) -> String {
    let mut out = file.extra.clone().unwrap_or_default();
    out.insert("version".into(), 1.into());
    if let Some(totp) = &file.totp {
        out.insert("totp".into(), json::to_value(totp));
    }
    out.insert("recoveryCodes".into(), with_unread(&file.recovery_codes, &file.unreadable_recovery_codes));
    if let Some(failed) = &file.last_failed_challenge {
        out.insert("lastFailedChallenge".into(), json::to_value(failed));
    }
    json::stringify_pretty(&out, 2)
}

#[cfg(test)]
#[path = "auth_second_factor_test.rs"]
mod auth_second_factor_test;
