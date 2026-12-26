//! Port of packages/config/src/auth-sessions.ts
//!
//! `<appdir>/daemon/auth-sessions.json`: the remote transport's revocable login sessions and API tokens.
//!
//! A record holds the SHA-256 digest of its bearer token, never the token. Unknown keys are kept and written back unchanged; a
//! record that does not read is kept verbatim (`unreadable_sessions`) and never accepted as a bearer. Anything that is not a
//! version-1 file is an error, so the daemon moves it aside and starts with no sessions (fail closed). Any change to an existing
//! field's TYPE or MEANING must bump the file `version`.
use rt::json::{self, Value};
use rt::{Error, re, string_enum};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use zod::{Schema, ZodError, z};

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
    let Some(record) = raw.as_object() else {
        return Err(Error::new("Not an auth-sessions file (not an object)"));
    };
    if let Some(version) = other_version(record, 1) {
        return Err(Error::new(format!("Not a version-1 auth-sessions file (version {version})")));
    }
    if record.get("sessions").is_some_and(|sessions| !sessions.is_array()) {
        return Err(Error::new("Not an auth-sessions file (sessions is not a list)"));
    }
    let mut ids = HashSet::new();
    let mut digests = HashSet::new();
    let (sessions, unreadable_sessions) = read_records(record.get("sessions"), &AUTH_SESSION_RECORD_SCHEMA, |session: &AuthSessionRecord| {
        let fresh = !ids.contains(&session.id) && !digests.contains(&session.token_digest);
        if fresh {
            ids.insert(session.id.clone());
            digests.insert(session.token_digest.clone());
        }
        fresh
    });
    let extra = without_keys(record, &["version", "passwordFingerprint", "sessions"]);
    Ok(AuthSessionsFile {
        version: 1,
        password_fingerprint: json::get_str(raw, &["passwordFingerprint"]).map(str::to_owned),
        sessions,
        unreadable_sessions,
        extra: (!extra.is_empty()).then_some(extra),
    })
}

/// The file as written: unknown keys first, then the known ones; unreadable records after the readable ones.
pub fn serialize_auth_sessions_file(file: &AuthSessionsFile) -> String {
    let mut out = file.extra.clone().unwrap_or_default();
    out.insert("version".into(), 1.into());
    if let Some(fingerprint) = &file.password_fingerprint {
        out.insert("passwordFingerprint".into(), fingerprint.as_str().into());
    }
    out.insert("sessions".into(), with_unread(&file.sessions, &file.unreadable_sessions));
    json::stringify_pretty(&out, 2)
}

// What the tolerant stores of this directory share.

/// A list read record by record: those that read and that `fresh` accepts (it is asked once per readable record, in order), and the
/// others exactly as found. No list, no records.
pub(super) fn read_records<T: DeserializeOwned>(items: Option<&Value>, schema: &Schema, mut fresh: impl FnMut(&T) -> bool) -> (Vec<T>, Vec<Value>) {
    let mut read = vec![];
    let mut unread = vec![];
    for item in items.and_then(Value::as_array).into_iter().flatten() {
        match schema.safe_parse_as::<T>(item) {
            Ok(record) if fresh(&record) => read.push(record),
            _ => unread.push(item.clone()),
        }
    }
    (read, unread)
}
/// `[...read, ...unread]`.
pub(super) fn with_unread<T: Serialize>(read: &[T], unread: &[Value]) -> Value {
    read.iter().map(json::to_value).chain(unread.iter().cloned()).collect()
}
/// Every entry of `record` but those under `keys`, in order.
pub(super) fn without_keys(record: &Map, keys: &[&str]) -> Map {
    record.iter().filter(|(key, _)| !keys.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}
/// The file's `version` as JSON when it has one that is not `version`; `None`: it has none, or that one.
pub(super) fn other_version(record: &Map, version: i64) -> Option<String> {
    record.get("version").filter(|found| json::num(found) != Some(version as f64)).map(json::stringify)
}
/// `<where>: <message>` of the first issue; an issue with no path is about "the file".
pub(super) fn first_problem(error: &ZodError) -> String {
    let issue = error.first();
    let place = issue.map(|issue| issue.path_join(".")).filter(|path| !path.is_empty()).unwrap_or_else(|| "the file".into());
    format!("{place}: {}", issue.map_or("invalid", |issue| &issue.message))
}

#[cfg(test)]
#[path = "auth_sessions_test.rs"]
mod auth_sessions_test;
