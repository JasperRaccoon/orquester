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
use indexmap::IndexSet;
use orq_api_5::api_pkg::AuthSecondFactorStatusResponse;
use orq_config_3::config_pkg::auth_second_factor::{AuthSecondFactorFile, create_default_auth_second_factor_file};
use rt::console::Logger;
use rt::{ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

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
    me: Weak<Self>,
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
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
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
        todo!()
    }

    /// Wait for every queued write (failed ones included).
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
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
        todo!()
    }

    // --- Checks ---

    /// Check `code` (an authenticator code or a recovery code) and use it up when it is right. False when it is wrong or the factor is off. Fails
    /// with [`SecondFactorUnavailableError`], or the write error when the use could not be recorded (the code stays spent for this run either way).
    pub async fn verify(&self, code: &str) -> Result<bool> {
        todo!()
    }

    // --- Changes ---

    /// Turn the factor on with `secret` if `code` is a current code for it. The enrolling code's step counts as used. Fails with
    /// [`SecondFactorUnavailableError`] or the write error.
    pub async fn enable(&self, secret: &str, code: &str) -> Result<SecondFactorEnableResult> {
        todo!()
    }

    /// Replace every recovery code with ten new ones (shown once). `None` when the factor is off.
    pub async fn regenerate_recovery_codes(&self) -> Result<Option<Vec<String>>> {
        todo!()
    }

    /// Turn the factor off (secret and recovery codes dropped). False when it already was.
    pub async fn disable(&self) -> Result<bool> {
        todo!()
    }

    /// Remember a correct-password-wrong-code attempt for Settings (the latest one wins).
    pub async fn record_failed_challenge(&self, ip: &str) -> Result<()> {
        todo!()
    }

    /// Clear the Settings alert.
    pub async fn dismiss_alert(&self) -> Result<()> {
        todo!()
    }
}
