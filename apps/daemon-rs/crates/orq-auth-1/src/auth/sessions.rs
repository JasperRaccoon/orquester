//! Port of apps/daemon/src/auth/sessions.ts
//!
//! The remote transport's revocable credentials, `auth-sessions.json`.
//!
//! - A password login mints a DEVICE session; Settings → Server mints named API tokens. A token is `orq_` + 32 random bytes; only its SHA-256
//!   digest is stored, so the file (or a backup of it) never authenticates anyone.
//! - Device sessions lapse after [`DEVICE_SESSION_IDLE_MS`] without use (the expiry slides on every use); API tokens last until revoked.
//! - A use stamps `last_used_at` in memory at once and on disk at most every [`LAST_USED_PERSIST_MS`] per session, so a busy client does not rewrite
//!   the file per request.
//! - The device sessions belong to one password: [`AuthSessionStore::sync_password`] revokes them all when the stored hash changes, whichever way it
//!   changed (the config route, a hand edit, the deploy script's rotation).
//!
//! The durability model of `agent_tools/service.rs`: atomic 0600 writes, serialized; a file this build cannot parse is moved aside and no session is
//! honoured (fail closed); a file that cannot be read makes the store read-only for this run, so nothing is written over it and no login succeeds.
//! Whatever the file holds that this build does not know is written back verbatim.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AuthIssuedTokenResponse, AuthSessionSummary};
use orq_config_3::config_pkg::auth_sessions::{AuthSessionKind, AuthSessionsFile, create_default_auth_sessions_file};
use rt::console::Logger;
use rt::events::Subscription;
use rt::{ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// A device session lapses after this long without a request.
const DEVICE_SESSION_IDLE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// `last_used_at` reaches the disk at most this often per session.
const LAST_USED_PERSIST_MS: i64 = 5 * 60 * 1000;

/// The store refuses to mint while it is read-only (its file could not be read).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AuthSessionsUnavailableError;
impl ErrorClass for AuthSessionsUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "AuthSessionsUnavailableError".into()
    }
    fn message(&self) -> String {
        "Sign-in is unavailable until auth-sessions.json is readable and Orquester restarts.".into()
    }
}

/// A login checked against a password hash the device sessions are no longer bound to: the password changed while the check ran, so it must not mint
/// a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StalePasswordError;
impl ErrorClass for StalePasswordError {
    fn name(&self) -> Cow<'static, str> {
        "StalePasswordError".into()
    }
    fn message(&self) -> String {
        "The password changed while signing in. Sign in again.".into()
    }
}

/// What [`AuthSessionStore::new`] takes.
#[derive(Clone, Default)]
pub struct AuthSessionStoreOptions {
    /// Absent: memory only (route tests).
    pub file: Option<String>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` and `error` are used; `None`: nothing is logged.
    pub logger: Option<Rc<dyn Logger>>,
}

/// A verified bearer: the session it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedAuthSession {
    pub id: String,
    pub kind: AuthSessionKind,
}

/// A label as stored: single line, trimmed, capped. `None` is TS's any non-string.
pub fn clean_label(value: Option<&str>, fallback: &str) -> String {
    todo!()
}

/// A short device label from a user agent ("Chrome on macOS"), or a generic one.
pub fn device_label_from_user_agent(user_agent: Option<&str>) -> String {
    todo!()
}

/// What [`AuthSessionStore::on_revoked`] calls with the revoked ids. An error is logged (`warn`) and stops no other listener.
pub type RevokeListener = Rc<dyn Fn(&[String]) -> Result<()>>;

/// The sessions and API tokens of `auth-sessions.json`.
pub struct AuthSessionStore {
    me: Weak<Self>,
    opts: AuthSessionStoreOptions,
    /// Replaced whole by each change, never mutated in place.
    state: RefCell<Rc<AuthSessionsFile>>,
    read_only: Cell<bool>,
    writes: RefCell<Promise<()>>,
    /// Session id → the `last_used_at` (ms) last written to disk.
    persisted_use: RefCell<IndexMap<String, i64>>,
    /// In subscription order, by a counter.
    revoke_listeners: RefCell<IndexMap<u64, RevokeListener>>,
}

impl AuthSessionStore {
    pub fn new(opts: AuthSessionStoreOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            state: RefCell::new(Rc::new(create_default_auth_sessions_file())),
            read_only: Cell::new(false),
            writes: RefCell::new(Promise::resolved(())),
            persisted_use: RefCell::default(),
            revoke_listeners: RefCell::default(),
        })
    }

    // --- Load / persist ---

    /// Read the file. Missing: no sessions. Never fails. Drops lapsed device sessions.
    pub async fn load(&self) {
        todo!()
    }

    /// Wait for every queued write.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    // --- Password binding ---

    /// Bind the device sessions to `password_hash`: the first call records it; a later different hash revokes every device session (API tokens
    /// stay). Returns how many were revoked.
    pub async fn sync_password(&self, password_hash: Option<&str>) -> i64 {
        todo!()
    }

    // --- Mint / verify ---

    /// Mint a token. The token is returned once; only its digest is kept. `checked_hash`: the password hash a login verified against. When the
    /// device sessions are already bound to another one (the password changed while bcrypt ran), nothing is minted ([`StalePasswordError`]); when
    /// the change is still on its way, the session is minted and that change's sync revokes it. [`AuthSessionsUnavailableError`] while read-only.
    pub async fn create(&self, kind: AuthSessionKind, label: &str, checked_hash: Option<&str>) -> Result<AuthIssuedTokenResponse> {
        todo!()
    }

    /// The live session `token` belongs to, or `None`. The digest is compared against EVERY record in constant time (no early exit), so the
    /// answer's timing does not depend on which record matched. Stamps the use and slides a device session's expiry.
    pub fn verify(&self, token: Option<&str>) -> Option<VerifiedAuthSession> {
        self.verify_with(token, true)
    }

    /// TS's `verify(token, touch)`: with `touch` false the use is not stamped.
    pub fn verify_with(&self, token: Option<&str>, touch: bool) -> Option<VerifiedAuthSession> {
        todo!()
    }

    // --- List / revoke ---

    /// Live sessions, the current one first, then most recently used.
    pub fn list(&self, current_id: Option<&str>) -> Vec<AuthSessionSummary> {
        todo!()
    }

    /// Revoke one session or API token. False when there is none with that id.
    pub async fn revoke(&self, id: &str) -> bool {
        todo!()
    }

    /// Revoke every session and API token except `keep_id` (none kept when `None`). Returns how many.
    pub async fn revoke_all_except(&self, keep_id: Option<&str>) -> i64 {
        todo!()
    }

    /// Revoke every DEVICE session except `keep_id` (none kept when `None`); API tokens stay. Returns how many.
    pub async fn revoke_devices_except(&self, keep_id: Option<&str>) -> i64 {
        todo!()
    }

    /// Called with the revoked ids after each revocation (to close their open streams), until `off()`.
    pub fn on_revoked(&self, listener: RevokeListener) -> Subscription {
        todo!()
    }
}
