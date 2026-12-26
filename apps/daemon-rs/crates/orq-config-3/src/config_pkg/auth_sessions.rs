//! Port of packages/config/src/auth-sessions.ts
//!
//! `<appdir>/daemon/auth-sessions.json`: the remote transport's revocable login sessions and API tokens.
//!
//! A record holds the SHA-256 digest of its bearer token, never the token. Unknown keys are kept and written back unchanged; a
//! record that does not read is kept verbatim (`unreadable_sessions`) and never accepted as a bearer. Anything that is not a
//! version-1 file is an error, so the daemon moves it aside and starts with no sessions (fail closed). Any change to an existing
//! field's TYPE or MEANING must bump the file `version`.
use rt::json::{self, Value};
use rt::{re, string_enum};
use serde::{Deserialize, Serialize};
use zod::z;

type Map = json::Map<String, Value>;

string_enum! {
    /// `Device`: a password login (sliding idle expiry). `Api`: a named token (no expiry).
    pub enum AuthSessionKind {
        Device = "device",
        Api = "api",
    }
}

zod::schema! {
    pub static AUTH_SESSION_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1).max(200)),
        ("label", z::string().max(500)),
        ("kind", z::enum_(["device", "api"])),
        ("tokenDigest", z::string().regex(re!(r"^[0-9a-f]{64}$"))),
        ("createdAt", z::string()),
        ("lastUsedAt", z::string()),
        ("expiresAt", z::string().optional()),
    ])
    .passthrough();
}

/// One login session or API token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSessionRecord {
    pub id: String,
    pub label: String,
    pub kind: AuthSessionKind,
    /// Lowercase hex SHA-256 of the bearer token.
    pub token_digest: String,
    pub created_at: String,
    pub last_used_at: String,
    /// Device sessions only; an API token never expires until revoked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `auth-sessions.json`. Not serialised as is: `serialize_auth_sessions_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthSessionsFile {
    /// Always 1.
    pub version: i64,
    /// Digest of the password hash the device sessions belong to; `None` until first recorded. When the password changes, the
    /// daemon revokes every device session.
    pub password_fingerprint: Option<String>,
    pub sessions: Vec<AuthSessionRecord>,
    /// Records this build cannot read, kept verbatim and never honoured.
    pub unreadable_sessions: Vec<Value>,
    /// Every top-level key this build does not know, exactly as found; `None` when there is none.
    pub extra: Option<Map>,
}

/// No sessions.
pub fn create_default_auth_sessions_file() -> AuthSessionsFile {
    AuthSessionsFile { version: 1, password_fingerprint: None, sessions: vec![], unreadable_sessions: vec![], extra: None }
}

/// Read `auth-sessions.json`: tolerant of what another build of the same version wrote; an error on anything that is not a
/// version-1 file. A record whose id or token digest repeats an earlier one is kept but never honoured.
pub fn parse_auth_sessions_file(raw: &Value) -> rt::Result<AuthSessionsFile> {
    todo!()
}

/// The file as written: unknown keys first, then the known ones; unreadable records after the readable ones.
pub fn serialize_auth_sessions_file(file: &AuthSessionsFile) -> String {
    todo!()
}
