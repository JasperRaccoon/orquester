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
use orq_api_5::api_pkg::{AUTH_SESSION_LABEL_MAX, AUTH_TOKEN_PREFIX, AuthIssuedTokenResponse, AuthSessionSummary, is_auth_token_shape};
use orq_config_3::config_pkg::auth_sessions::{
    AuthSessionKind, AuthSessionRecord, AuthSessionsFile, create_default_auth_sessions_file, parse_auth_sessions_file, serialize_auth_sessions_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::Logger;
use rt::events::Subscription;
use rt::intl::locale_compare;
use rt::{ErrorClass, Promise, Result, base64, crypto, date, fs, json, re, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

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

/// The revoked sessions are refused for this run, but the file still holds them: a restart would honour them again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AuthRevocationNotSavedError;
impl ErrorClass for AuthRevocationNotSavedError {
    fn name(&self) -> Cow<'static, str> {
        "AuthRevocationNotSavedError".into()
    }
    fn message(&self) -> String {
        "Access was revoked, but auth-sessions.json could not be written, so a restart of Orquester would restore it. Fix the disk, then revoke again.".into()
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

/// SHA-256 of a token, hex: the only form of it the store keeps.
fn digest_of(token: &str) -> String {
    crypto::sha256_hex(token)
}

/// Digest of the bcrypt hash the device sessions were issued under (never the hash itself).
fn fingerprint_of(password_hash: Option<&str>) -> String {
    crypto::sha256_hex(format!("orquester-auth-password\0{}", password_hash.unwrap_or_default()))
}

/// A label as stored: single line, trimmed, capped. `None` is TS's any non-string.
pub fn clean_label(value: Option<&str>, fallback: &str) -> String {
    let text = str16::one_line(value.unwrap_or_default());
    str16::slice(if text.is_empty() { fallback } else { &text }, 0, AUTH_SESSION_LABEL_MAX as i64).into_owned()
}

/// A short device label from a user agent ("Chrome on macOS"), or a generic one.
pub fn device_label_from_user_agent(user_agent: Option<&str>) -> String {
    let ua = user_agent.unwrap_or_default();
    let app = if re!(r"\bElectron\/").test(ua) {
        Some("Orquester desktop")
    } else if re!(r"\bEdg\/").test(ua) {
        Some("Edge")
    } else if re!(r"\bFirefox\/").test(ua) {
        Some("Firefox")
    } else if re!(r"\b(Chrome|CriOS)\/").test(ua) {
        Some("Chrome")
    } else if re!(r"\bSafari\/").test(ua) {
        Some("Safari")
    } else {
        None
    };
    let os = if re!(r"\biPhone\b").test(ua) {
        Some("iPhone")
    } else if re!(r"\biPad\b").test(ua) {
        Some("iPad")
    } else if re!(r"\bAndroid\b").test(ua) {
        Some("Android")
    } else if re!(r"\bMac OS X\b|\bMacintosh\b").test(ua) {
        Some("macOS")
    } else if re!(r"\bWindows\b").test(ua) {
        Some("Windows")
    } else if re!(r"\bLinux\b").test(ua) {
        Some("Linux")
    } else {
        None
    };
    match (app, os) {
        (Some(app), Some(os)) => format!("{app} on {os}"),
        (Some(one), None) | (None, Some(one)) => one.to_owned(),
        (None, None) => clean_label(Some(ua), "Unknown device"),
    }
}

/// What [`AuthSessionStore::on_revoked`] calls with the revoked ids. An error is logged (`warn`) and stops no other listener.
pub type RevokeListener = Rc<dyn Fn(&[String]) -> Result<()>>;

/// The sessions and API tokens of `auth-sessions.json`.
pub struct AuthSessionStore {
    opts: AuthSessionStoreOptions,
    state: RefCell<AuthSessionsFile>,
    read_only: Cell<bool>,
    /// The last queued write: whether it succeeded.
    writes: RefCell<Promise<bool>>,
    /// The revoked ids the file may still hold: the next revoke writes again, even when it matches nothing.
    unsaved_revocations: RefCell<HashSet<String>>,
    /// Session id → the `last_used_at` (ms) last written to disk.
    persisted_use: RefCell<IndexMap<String, i64>>,
    /// In subscription order, by a counter.
    revoke_listeners: RefCell<IndexMap<u64, RevokeListener>>,
    next_listener: Cell<u64>,
}

impl AuthSessionStore {
    pub fn new(opts: AuthSessionStoreOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            state: RefCell::new(create_default_auth_sessions_file()),
            read_only: Cell::new(false),
            writes: RefCell::new(Promise::resolved(true)),
            unsaved_revocations: RefCell::default(),
            persisted_use: RefCell::default(),
            revoke_listeners: RefCell::default(),
            next_listener: Cell::new(0),
        })
    }

    // --- Load / persist ---

    /// Read the file. Missing: no sessions. Never fails. Drops lapsed device sessions.
    pub async fn load(self: &Rc<Self>) {
        self.state.replace(create_default_auth_sessions_file());
        self.read_only.set(false);
        self.unsaved_revocations.borrow_mut().clear();
        self.persisted_use.borrow_mut().clear();
        let Some(file) = &self.opts.file else { return };
        let text = match fs::read_file_to_string(file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                self.read_only.set(true);
                let code = error.code().unwrap_or("unknown error");
                self.log_error(&format!("auth-sessions.json could not be read ({code}); no remote session is honoured and sign-in is refused until it is fixed and the daemon restarts."));
                return;
            }
        };
        match json::parse(&text).and_then(|value| parse_auth_sessions_file(&value)) {
            Ok(state) => drop(self.state.replace(state)),
            Err(error) => return self.quarantine(file, error.message()).await,
        }
        let unreadable = self.state.borrow().unreadable_sessions.len();
        if unreadable > 0 {
            self.log_warn(&format!("auth-sessions.json: {unreadable} record(s) this build cannot read are never honoured; they stay in the file."));
        }
        for session in &self.state.borrow().sessions {
            self.persisted_use.borrow_mut().insert(session.id.clone(), date::parse_ms(&session.last_used_at).unwrap_or(0));
        }
        if self.prune_lapsed() {
            self.persist().detach();
        }
    }

    async fn quarantine(&self, file: &str, detail: &str) {
        let aside = format!("{file}.corrupt-{}", date::iso(self.now()).replace([':', '.'], "-"));
        match fs::rename(file, &aside).await {
            Ok(()) => self.log_warn(&format!("auth-sessions.json is corrupt ({detail}); moved it to {aside}. Every remote client signs in again.")),
            Err(error) => {
                let code = error.code().unwrap_or("unknown error");
                self.read_only.set(true);
                self.log_error(&format!("auth-sessions.json is corrupt ({detail}) and could not be moved aside ({code}); sign-in is refused until it is fixed and the daemon restarts."));
            }
        }
        self.state.replace(create_default_auth_sessions_file());
    }

    fn log_warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    fn log_error(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.error(line);
        }
    }

    /// Wait for every queued write.
    pub async fn flush(&self) {
        let last = self.writes.borrow().clone();
        last.await;
    }

    /// Write the state. False when the write failed (logged).
    fn persist(self: &Rc<Self>) -> Promise<bool> {
        let (this, before) = (self.clone(), self.writes.borrow().clone());
        let write = rt::spawn(async move {
            before.await;
            let Some(file) = this.opts.file.as_ref().filter(|_| !this.read_only.get()) else { return true };
            let text = format!("{}\n", serialize_auth_sessions_file(&this.state.borrow()));
            // Always 0600: digests are not bearers, but the file says who signed in from where and when.
            match write_file_atomic(file, &text, 0o600, false, WriteFileAtomicOptions::default()).await {
                Ok(()) => this.unsaved_revocations.borrow_mut().clear(),
                Err(error) => {
                    this.log_error(&format!("Failed to persist auth-sessions.json {}", error.name()));
                    return false;
                }
            }
            true
        });
        *self.writes.borrow_mut() = write.clone();
        write
    }

    fn now(&self) -> i64 {
        self.opts.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    /// Drop device sessions past their expiry. True when any was dropped.
    fn prune_lapsed(&self) -> bool {
        let now = self.now();
        !self.remove_sessions(|session| lapsed(session, now)).is_empty()
    }

    /// Drop the sessions `doomed` names; their ids.
    fn remove_sessions(&self, doomed: impl Fn(&AuthSessionRecord) -> bool) -> Vec<String> {
        let mut removed = vec![];
        self.state.borrow_mut().sessions.retain(|session| {
            let gone = doomed(session);
            if gone {
                removed.push(session.id.clone());
            }
            !gone
        });
        for id in &removed {
            self.persisted_use.borrow_mut().shift_remove(id);
        }
        removed
    }

    // --- Password binding ---

    /// Bind the device sessions to `password_hash`: the first call records it; a later different hash revokes every device session (API tokens
    /// stay). Returns how many were revoked.
    pub async fn sync_password(self: &Rc<Self>, password_hash: Option<&str>) -> i64 {
        if self.read_only.get() {
            return 0;
        }
        let fingerprint = fingerprint_of(password_hash);
        if self.state.borrow().password_fingerprint.as_ref() == Some(&fingerprint) {
            return 0;
        }
        let first = self.state.borrow_mut().password_fingerprint.replace(fingerprint).is_none();
        let revoked = if first { vec![] } else { self.remove_where(|session| session.kind == AuthSessionKind::Device) };
        self.persist().await;
        self.announce(&revoked);
        revoked.len() as i64
    }

    // --- Mint / verify ---

    /// Mint a token. The token is returned once; only its digest is kept. `checked_hash`: the password hash a login verified against. When the
    /// device sessions are already bound to another one (the password changed while bcrypt ran), nothing is minted ([`StalePasswordError`]); when
    /// the change is still on its way, the session is minted and that change's sync revokes it. [`AuthSessionsUnavailableError`] while read-only.
    pub async fn create(self: &Rc<Self>, kind: AuthSessionKind, label: &str, checked_hash: Option<&str>) -> Result<AuthIssuedTokenResponse> {
        if self.read_only.get() {
            return Err(AuthSessionsUnavailableError.into());
        }
        let bound_to = self.state.borrow().password_fingerprint.clone();
        if let (Some(checked), Some(bound)) = (checked_hash, bound_to)
            && bound != fingerprint_of(Some(checked))
        {
            return Err(StalePasswordError.into());
        }
        let token = format!("{AUTH_TOKEN_PREFIX}{}", base64::encode_url(crypto::random_bytes(32)));
        let now = self.now();
        let stamp = date::iso(now);
        let record = AuthSessionRecord {
            id: crypto::random_uuid(),
            label: clean_label(Some(label), if kind == AuthSessionKind::Api { "API token" } else { "Unknown device" }),
            kind,
            token_digest: digest_of(&token),
            created_at: stamp.clone(),
            last_used_at: stamp,
            expires_at: (kind == AuthSessionKind::Device).then(|| date::iso(now + DEVICE_SESSION_IDLE_MS)),
            extra: json::Map::new(),
        };
        self.prune_lapsed();
        self.state.borrow_mut().sessions.push(record.clone());
        self.persisted_use.borrow_mut().insert(record.id.clone(), now);
        self.persist().await;
        Ok(AuthIssuedTokenResponse { token, session: summary(&record, Some(&record.id)) })
    }

    /// The live session `token` belongs to, or `None`. The digest is compared against EVERY record in constant time (no early exit), so the
    /// answer's timing does not depend on which record matched. Stamps the use and slides a device session's expiry.
    pub fn verify(self: &Rc<Self>, token: Option<&str>) -> Option<VerifiedAuthSession> {
        self.verify_with(token, true)
    }

    /// TS's `verify(token, touch)`: with `touch` false the use is not stamped.
    pub fn verify_with(self: &Rc<Self>, token: Option<&str>, touch: bool) -> Option<VerifiedAuthSession> {
        let token = token.filter(|token| !self.read_only.get() && is_auth_token_shape(token))?;
        let digest = digest_of(token);
        let now = self.now();
        let mut found = None;
        for (index, session) in self.state.borrow().sessions.iter().enumerate() {
            if crypto::timing_safe_equal(session.token_digest.as_bytes(), digest.as_bytes()).unwrap_or(false) {
                found = Some((index, lapsed(session, now), VerifiedAuthSession { id: session.id.clone(), kind: session.kind }));
            }
        }
        let (index, has_lapsed, verified) = found?;
        if has_lapsed {
            if self.prune_lapsed() {
                self.persist().detach();
            }
            return None;
        }
        if touch {
            self.touch(index, now);
        }
        Some(verified)
    }

    fn touch(self: &Rc<Self>, index: usize, now: i64) {
        let id = {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.sessions.get_mut(index) else { return };
            session.last_used_at = date::iso(now);
            if session.kind == AuthSessionKind::Device {
                session.expires_at = Some(date::iso(now + DEVICE_SESSION_IDLE_MS));
            }
            session.id.clone()
        };
        let persisted = self.persisted_use.borrow().get(&id).copied().unwrap_or(0);
        if now - persisted >= LAST_USED_PERSIST_MS {
            self.persisted_use.borrow_mut().insert(id, now);
            self.persist().detach();
        }
    }

    // --- List / revoke ---

    /// Live sessions, the current one first, then most recently used.
    pub fn list(&self, current_id: Option<&str>) -> Vec<AuthSessionSummary> {
        let now = self.now();
        let mut list: Vec<_> =
            self.state.borrow().sessions.iter().filter(|session| !lapsed(session, now)).map(|session| summary(session, current_id)).collect();
        rt::sort::sort_by(&mut list, |a, b| b.current.cmp(&a.current).then_with(|| locale_compare(&b.last_used_at, &a.last_used_at)));
        list
    }

    /// Revoke one session or API token, or save its revocation when an earlier write of it failed. False when there is none with that id.
    /// Fails as [`Self::revoke_where`].
    pub async fn revoke(self: &Rc<Self>, id: &str) -> Result<bool> {
        let unsaved = self.unsaved_revocations.borrow().contains(id);
        Ok(self.revoke_where(|session| session.id == id).await? > 0 || unsaved)
    }

    /// Revoke every session and API token except `keep_id` (none kept when `None`). Returns how many. Fails as [`Self::revoke_where`].
    pub async fn revoke_all_except(self: &Rc<Self>, keep_id: Option<&str>) -> Result<i64> {
        self.revoke_where(|session| Some(session.id.as_str()) != keep_id).await
    }

    /// Revoke every DEVICE session except `keep_id` (none kept when `None`); API tokens stay. Returns how many. Fails as [`Self::revoke_where`].
    pub async fn revoke_devices_except(self: &Rc<Self>, keep_id: Option<&str>) -> Result<i64> {
        self.revoke_where(|session| session.kind == AuthSessionKind::Device && Some(session.id.as_str()) != keep_id).await
    }

    /// Revoke, write, announce. How many. [`AuthRevocationNotSavedError`] when the write failed: the sessions are refused and announced all the same.
    async fn revoke_where(self: &Rc<Self>, doomed: impl Fn(&AuthSessionRecord) -> bool) -> Result<i64> {
        let revoked = self.remove_where(doomed);
        if revoked.is_empty() && self.unsaved_revocations.borrow().is_empty() {
            return Ok(0);
        }
        let saved = self.persist().await;
        self.announce(&revoked);
        if !saved {
            self.unsaved_revocations.borrow_mut().extend(revoked);
            return Err(AuthRevocationNotSavedError.into());
        }
        Ok(revoked.len() as i64)
    }

    /// Called with the revoked ids after each revocation (to close their open streams), until `off()`.
    pub fn on_revoked(self: &Rc<Self>, listener: RevokeListener) -> Subscription {
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        self.revoke_listeners.borrow_mut().insert(id, listener);
        let store = Rc::downgrade(self);
        Subscription::new(move || {
            if let Some(store) = store.upgrade() {
                let _gone = store.revoke_listeners.borrow_mut().shift_remove(&id);
            }
        })
    }

    /// Ids of the removed records; none while read-only.
    fn remove_where(&self, doomed: impl Fn(&AuthSessionRecord) -> bool) -> Vec<String> {
        if self.read_only.get() { vec![] } else { self.remove_sessions(doomed) }
    }

    fn announce(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        // Live, as a JS `Set` iterates: a listener added meanwhile is called too, one removed is not.
        let mut from = 0;
        loop {
            let next = self.revoke_listeners.borrow().iter().find(|(id, _)| **id >= from).map(|(id, listener)| (*id, listener.clone()));
            let Some((id, listener)) = next else { return };
            from = id + 1;
            if let Err(error) = listener(ids) {
                self.log_warn(&format!("auth-sessions: revoke listener failed {}", error.message()));
            }
        }
    }
}

fn lapsed(session: &AuthSessionRecord, now: i64) -> bool {
    if session.kind != AuthSessionKind::Device {
        return false;
    }
    // A device record without a readable expiry is treated as lapsed (fail closed).
    session.expires_at.as_deref().and_then(date::parse_ms).is_none_or(|expires_at| expires_at <= now)
}

fn summary(session: &AuthSessionRecord, current_id: Option<&str>) -> AuthSessionSummary {
    AuthSessionSummary {
        id: session.id.clone(),
        label: session.label.clone(),
        kind: session.kind,
        created_at: session.created_at.clone(),
        last_used_at: session.last_used_at.clone(),
        expires_at: session.expires_at.clone().filter(|_| session.kind == AuthSessionKind::Device),
        current: Some(session.id.as_str()) == current_id,
    }
}

#[cfg(test)]
#[path = "sessions_test.rs"]
mod sessions_test;
