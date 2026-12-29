//! Port of apps/daemon/src/auth/second-factor.ts
//!
//! The remote login's second factor, `auth-second-factor.json`: one authenticator (TOTP) secret and ten one-time recovery codes.
//!
//! - Loaded once at boot. No file: the factor is off (deleting it is the server-side reset, `deploy.sh reset-2fa`). A file that cannot be read or
//!   parsed: the factor counts as ON and UNUSABLE ([`SecondFactorUnavailableError`] from every check and change): the file is never moved aside or
//!   written over, so a damaged file can never turn the factor off (fail closed).
//! - A `code` is an authenticator code when it normalises to exactly six digits, else a recovery code. An accepted code is marked spent in memory at
//!   once, before anything awaits (a TOTP code's step and earlier ones are refused from then on, a recovery code is refused), and its use is then
//!   written: `last_used_step` moves up, the recovery code is removed. So the same code can never succeed twice, however the checks interleave, and a
//!   code whose use could not be written stays refused for this run while the check fails (fail closed).
//! - Recovery codes are kept as SHA-256 digests only (high-entropy codes behind a throttle need no slow hash); the secret is the one value in the
//!   file that authenticates, hence 0600.
//! - Writes are atomic, durable, 0600 and serialized. Every change is computed in turn, written, and only then takes effect in memory: a failed write
//!   rejects the change and leaves the factor as the file has it. Whatever the file holds that this build does not know is written back verbatim.
use super::totp::match_totp;
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AuthSecondFactorFailedChallenge, AuthSecondFactorStatusResponse};
use orq_config_3::config_pkg::auth_second_factor::{
    AuthFailedChallengeRecord, AuthRecoveryCodeRecord, AuthSecondFactorFile, AuthTotpRecord, create_default_auth_second_factor_file,
    parse_auth_second_factor_file, serialize_auth_second_factor_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::Logger;
use rt::{ErrorClass, Promise, Result, crypto, date, fs, json, re, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const RECOVERY_CODE_COUNT: usize = 10;
const RECOVERY_CODE_LENGTH: usize = 10;
/// 32 symbols without i, l, o, u: about 50 bits per code.
const RECOVERY_CODE_ALPHABET: &str = "0123456789abcdefghjkmnpqrstvwxyz";

/// The factor's file exists but cannot be used: no password login can finish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecondFactorUnavailableError;
impl ErrorClass for SecondFactorUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "SecondFactorUnavailableError".into()
    }
    fn message(&self) -> String {
        "Two-step sign-in is unavailable: auth-second-factor.json cannot be read. Fix it or run `deploy.sh reset-2fa`, then restart Orquester.".into()
    }
}

/// What [`SecondFactorStore::new`] takes.
#[derive(Clone, Default)]
pub struct SecondFactorStoreOptions {
    /// Absent: memory only (route tests).
    pub file: Option<String>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` and `error` are used; `None`: nothing is logged.
    pub logger: Option<Rc<dyn Logger>>,
}

/// Case, spaces and dashes dropped; the look-alikes `o`, `i`, `l` read as `0`, `1`, `1`.
fn normalize_code(code: &str) -> String {
    re!(r"[\s-]+", "g").replace(&code.to_lowercase(), "").replace('o', "0").replace(['i', 'l'], "1")
}

fn is_totp_code(normalized: &str) -> bool {
    re!(r"^\d{6}$").test(normalized)
}

fn digest_hex(normalized: &str) -> String {
    crypto::sha256_hex(format!("orquester-recovery-code\0{normalized}"))
}

fn new_recovery_code() -> String {
    let symbols = RECOVERY_CODE_ALPHABET.as_bytes();
    let code: String =
        (0..RECOVERY_CODE_LENGTH).map(|_| char::from(symbols[crypto::random_int(0, symbols.len() as i64) as usize])).collect();
    format!("{}-{}", &code[..5], &code[5..])
}

/// Ten new codes, as shown and as kept.
fn new_recovery_codes() -> (Vec<String>, Vec<AuthRecoveryCodeRecord>) {
    let codes: Vec<String> = (0..RECOVERY_CODE_COUNT).map(|_| new_recovery_code()).collect();
    let records = codes.iter().map(|code| AuthRecoveryCodeRecord { digest: digest_hex(&normalize_code(code)), ..Default::default() }).collect();
    (codes, records)
}

/// What [`SecondFactorStore::enable`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecondFactorEnableResult {
    /// It is on now: the ten new recovery codes (shown once).
    Codes(Vec<String>),
    /// TS `"enabled"`: it was already on.
    Enabled,
    /// TS `"invalid-code"`: the code is wrong.
    InvalidCode,
}

/// The factor of `auth-second-factor.json`.
pub struct SecondFactorStore {
    opts: SecondFactorStoreOptions,
    /// Replaced whole by each change, never mutated in place.
    state: RefCell<Rc<AuthSecondFactorFile>>,
    unavailable: Cell<bool>,
    writes: RefCell<Promise<()>>,
    /// The TOTP step spent before its use is written (see the module comment); -1 again with a new secret.
    spent_step: Cell<i64>,
    /// The recovery codes spent likewise; cleared with a new secret.
    spent_digests: RefCell<IndexSet<String>>,
}

impl SecondFactorStore {
    pub fn new(opts: SecondFactorStoreOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            state: RefCell::new(Rc::new(create_default_auth_second_factor_file())),
            unavailable: Cell::new(false),
            writes: RefCell::new(Promise::resolved(())),
            spent_step: Cell::new(-1),
            spent_digests: RefCell::default(),
        })
    }

    /// The clock the factor (and its challenges and lockouts) runs on.
    pub fn now(&self) -> i64 {
        self.opts.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    /// Read the file. Missing: off; unreadable or unparsable: on and unusable. Never fails.
    pub async fn load(&self) {
        self.state.replace(Rc::new(create_default_auth_second_factor_file()));
        self.unavailable.set(false);
        let Some(file) = &self.opts.file else { return };
        let text = match fs::read_file_to_string(file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => return self.mark_unavailable(&format!("could not be read ({})", error.code().unwrap_or("unknown error"))),
        };
        let state = match json::parse(&text).and_then(|value| parse_auth_second_factor_file(&value)) {
            Ok(state) => state,
            // A JSON error's message can quote the text, the authenticator secret included.
            Err(error) => {
                let detail = if error.name() == "SyntaxError" { "not JSON" } else { error.message() };
                return self.mark_unavailable(&format!("does not parse ({detail})"));
            }
        };
        let unreadable = state.unreadable_recovery_codes.len();
        self.state.replace(Rc::new(state));
        if unreadable > 0
            && let Some(logger) = &self.opts.logger
        {
            logger.warn(&format!("auth-second-factor.json: {unreadable} recovery code record(s) this build cannot read are never accepted; they stay in the file."));
        }
    }

    fn mark_unavailable(&self, detail: &str) {
        self.unavailable.set(true);
        self.state.replace(Rc::new(create_default_auth_second_factor_file()));
        self.log_error(&format!("auth-second-factor.json {detail}; two-step sign-in counts as on and no password login can finish until it is fixed (or reset with `deploy.sh reset-2fa`) and the daemon restarts."));
    }

    fn log_error(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.error(line);
        }
    }

    fn state(&self) -> Rc<AuthSecondFactorFile> {
        self.state.borrow().clone()
    }

    /// Queue a change: in turn, `change` computes the next state from the current one (`None`: nothing to write), the file is written, and only then
    /// does memory take it. Answers `change`'s result, or the write error with memory untouched.
    async fn update<T: Clone + 'static>(
        self: &Rc<Self>,
        change: impl FnOnce(&AuthSecondFactorFile) -> (Option<AuthSecondFactorFile>, T) + 'static,
    ) -> Result<T> {
        let (this, before) = (self.clone(), self.writes.borrow().clone());
        let queued = rt::spawn(async move {
            before.await;
            let (next, result) = change(&this.state());
            let Some(next) = next else { return Ok(result) };
            if let Some(file) = &this.opts.file {
                let text = format!("{}\n", serialize_auth_second_factor_file(&next));
                if let Err(error) = write_file_atomic(file, &text, 0o600, false, WriteFileAtomicOptions { durable: true }).await {
                    this.log_error(&format!("Failed to persist auth-second-factor.json {}", error.name()));
                    return Err(error);
                }
            }
            // A new secret (or none): the old one's spent codes mean nothing any more.
            if secret_of(&next) != secret_of(&this.state()) {
                this.spent_step.set(-1);
                this.spent_digests.borrow_mut().clear();
            }
            this.state.replace(Rc::new(next));
            Ok(result)
        });
        let settled = queued.clone();
        let write = rt::spawn(async move { drop(settled.await) });
        *self.writes.borrow_mut() = write;
        queued.await
    }

    fn assert_available(&self) -> Result<()> {
        if self.unavailable.get() { Err(SecondFactorUnavailableError.into()) } else { Ok(()) }
    }

    // --- State ---

    /// On, or unusable (which counts as on).
    pub fn is_enabled(&self) -> bool {
        self.unavailable.get() || self.state.borrow().totp.is_some()
    }

    pub fn is_unavailable(&self) -> bool {
        self.unavailable.get()
    }

    /// What Settings shows. Never the secret or a code.
    pub fn status(&self) -> AuthSecondFactorStatusResponse {
        if self.unavailable.get() {
            return AuthSecondFactorStatusResponse { enabled: true, unavailable: true, ..Default::default() };
        }
        let state = self.state();
        AuthSecondFactorStatusResponse {
            enabled: state.totp.is_some(),
            enabled_at: state.totp.as_ref().map(|totp| totp.enabled_at.clone()),
            recovery_codes_remaining: state.totp.as_ref().map_or(0, |_| state.recovery_codes.len() as i64),
            unavailable: false,
            last_failed_challenge: state
                .last_failed_challenge
                .as_ref()
                .map(|failed| AuthSecondFactorFailedChallenge { at: failed.at.clone(), ip: failed.ip.clone() }),
        }
    }

    // --- Checks ---

    /// Check `code` (an authenticator code or a recovery code) and use it up when it is right. False when it is wrong or the factor is off. Fails
    /// with [`SecondFactorUnavailableError`], or the write error when the use could not be recorded (the code stays spent for this run either way).
    pub async fn verify(self: &Rc<Self>, code: &str) -> Result<bool> {
        self.assert_available()?;
        let state = self.state();
        let Some(totp) = &state.totp else { return Ok(false) };
        let normalized = normalize_code(code);
        if is_totp_code(&normalized) {
            let Some(step) = match_totp(&totp.secret, &normalized, self.now(), totp.last_used_step.max(self.spent_step.get()))? else {
                return Ok(false);
            };
            self.spent_step.set(step);
            let secret = totp.secret.clone();
            self.update(move |state| {
                let mut next = state.clone();
                match &mut next.totp {
                    Some(totp) if totp.secret == secret && totp.last_used_step < step => totp.last_used_step = step,
                    _ => return (None, ()),
                }
                (Some(next), ())
            })
            .await?;
            return Ok(true);
        }
        let digest = digest_hex(&normalized);
        let mut matched = false;
        // Every stored digest is compared (no early exit).
        for record in &state.recovery_codes {
            matched |= crypto::timing_safe_equal(record.digest.as_bytes(), digest.as_bytes()).unwrap_or(false);
        }
        if !matched || !self.spent_digests.borrow_mut().insert(digest.clone()) {
            return Ok(false);
        }
        self.update(move |state| {
            let mut next = state.clone();
            next.recovery_codes.retain(|record| record.digest != digest);
            let used = next.recovery_codes.len() < state.recovery_codes.len();
            (used.then_some(next), ())
        })
        .await?;
        Ok(true)
    }

    // --- Changes ---

    /// Turn the factor on with `secret` if `code` is a current code for it. The enrolling code's step counts as used. Fails with
    /// [`SecondFactorUnavailableError`] or the write error.
    pub async fn enable(self: &Rc<Self>, secret: &str, code: &str) -> Result<SecondFactorEnableResult> {
        self.assert_available()?;
        if self.state().totp.is_some() {
            return Ok(SecondFactorEnableResult::Enabled);
        }
        let normalized = normalize_code(code);
        let step = if is_totp_code(&normalized) { match_totp(secret, &normalized, self.now(), -1)? } else { None };
        let Some(last_used_step) = step else { return Ok(SecondFactorEnableResult::InvalidCode) };
        let (codes, recovery_codes) = new_recovery_codes();
        let totp = AuthTotpRecord { secret: secret.to_owned(), enabled_at: date::iso(self.now()), last_used_step, ..Default::default() };
        self.update(move |state| {
            if state.totp.is_some() {
                return (None, SecondFactorEnableResult::Enabled);
            }
            let next = AuthSecondFactorFile { totp: Some(totp), recovery_codes, unreadable_recovery_codes: vec![], ..state.clone() };
            (Some(next), SecondFactorEnableResult::Codes(codes))
        })
        .await
    }

    /// Replace every recovery code with ten new ones (shown once). `None` when the factor is off.
    pub async fn regenerate_recovery_codes(self: &Rc<Self>) -> Result<Option<Vec<String>>> {
        self.assert_available()?;
        if self.state().totp.is_none() {
            return Ok(None);
        }
        let (codes, recovery_codes) = new_recovery_codes();
        self.update(move |state| {
            if state.totp.is_none() {
                return (None, None);
            }
            (Some(AuthSecondFactorFile { recovery_codes, unreadable_recovery_codes: vec![], ..state.clone() }), Some(codes))
        })
        .await
    }

    /// Turn the factor off (secret and recovery codes dropped). False when it already was.
    pub async fn disable(self: &Rc<Self>) -> Result<bool> {
        self.assert_available()?;
        if self.state().totp.is_none() {
            return Ok(false);
        }
        self.update(|state| {
            if state.totp.is_none() {
                return (None, false);
            }
            (Some(AuthSecondFactorFile { totp: None, recovery_codes: vec![], unreadable_recovery_codes: vec![], ..state.clone() }), true)
        })
        .await
    }

    /// Remember a correct-password-wrong-code attempt for Settings (the latest one wins).
    pub async fn record_failed_challenge(self: &Rc<Self>, ip: &str) -> Result<()> {
        self.assert_available()?;
        let failed = AuthFailedChallengeRecord { at: date::iso(self.now()), ip: str16::slice(ip, 0, 200).into_owned(), ..Default::default() };
        self.update(|state| (Some(AuthSecondFactorFile { last_failed_challenge: Some(failed), ..state.clone() }), ())).await
    }

    /// Clear the Settings alert.
    pub async fn dismiss_alert(self: &Rc<Self>) -> Result<()> {
        self.assert_available()?;
        if self.state().last_failed_challenge.is_none() {
            return Ok(());
        }
        self.update(|state| {
            let dismissed = state.last_failed_challenge.is_some().then(|| AuthSecondFactorFile { last_failed_challenge: None, ..state.clone() });
            (dismissed, ())
        })
        .await
    }
}

fn secret_of(file: &AuthSecondFactorFile) -> Option<&str> {
    file.totp.as_ref().map(|totp| totp.secret.as_str())
}

#[cfg(test)]
#[path = "second_factor_test.rs"]
mod second_factor_test;
