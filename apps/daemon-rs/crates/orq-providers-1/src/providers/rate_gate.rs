//! Port of apps/daemon/src/providers/rate-gate.ts
//!
//! A rate gate in front of one forge host's REST API, per account: at most a few requests in flight, and one shared pause once
//! the host answers 429.
//!
//! Without it every request spends its own 429: a startup sweep over many repos, or a Bitbucket DC poll that pages through ~30
//! requests, keeps the quota exhausted by asking again. While the gate is paused nothing reaches the host:
//! - a background read (the git-trigger poller's listings) fails at once with a `rate_limited` `GitRemoteError` carrying
//!   `retry_after_ms`, which the poller already waits out;
//! - a request a user is waiting on fails at once too, saying how long to wait, rather than adding to the flood.
//!
//! The pause comes from the 429's Retry-After (or the provider's rate-limit reset), else 60 s, and never runs past
//! `MAX_RETRY_AFTER_MS` (1 h).
//!
//! Adapted from T3 Code (MIT): packages/source-control-bitbucket/src/server/BitbucketApi.ts
use super::types::{GitRemoteError, GitRemoteErrorKind, MAX_RETRY_AFTER_MS, ProviderCreds};
use rt::Deferred;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

rt::string_enum! {
    /// Who is waiting on a request: the poller in the background, or a user.
    pub enum RequestMode { Background = "background", Interactive = "interactive" }
}

/// Requests in flight per host and account (Bitbucket).
const RATE_GATE_SLOTS: usize = 4;

/// How long a 429 without a usable Retry-After pauses the host.
pub const DEFAULT_RATE_PAUSE_MS: f64 = 60_000.0;

/// [`HostRateGate::new`]'s options.
#[derive(Clone, Default)]
pub struct HostRateGateOptions {
    /// Concurrent requests (default 4, at least 1); `usize::MAX` (TS's `Infinity`) leaves concurrency alone and keeps only the pause.
    pub slots: Option<usize>,
    /// Default: [`DEFAULT_RATE_PAUSE_MS`].
    pub default_pause_ms: Option<f64>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// One host's gate for one account. Shared as `Rc<HostRateGate>`; its state (active count, pause end, waiters) is interior.
pub struct HostRateGate {
    /// Names the host in messages ("Bitbucket", "GitHub", a DC instance's host).
    pub label: String,
    slots: usize,
    default_pause_ms: f64,
    now: Rc<dyn Fn() -> i64>,
    waiters: RefCell<VecDeque<Deferred<()>>>,
    active: Cell<usize>,
    paused_until: Cell<f64>,
}

/// A place among the gate's requests, given back when dropped: also by a caller that stops waiting, queued or not.
struct Slot<'g> {
    gate: &'g HostRateGate,
    waiter: Option<Deferred<()>>,
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        match &self.waiter {
            Some(waiter) if !waiter.is_settled() => self.gate.waiters.borrow_mut().retain(|queued| !queued.promise().ptr_eq(&waiter.promise())),
            _ => self.gate.release(),
        }
    }
}

impl HostRateGate {
    pub fn new(label: &str, options: HostRateGateOptions) -> Self {
        Self {
            label: label.to_owned(),
            slots: options.slots.unwrap_or(RATE_GATE_SLOTS).max(1),
            default_pause_ms: options.default_pause_ms.unwrap_or(DEFAULT_RATE_PAUSE_MS),
            now: options.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            waiters: RefCell::default(),
            active: Cell::new(0),
            paused_until: Cell::new(0.0),
        }
    }
    /// Milliseconds left of the current pause; 0 when not paused.
    pub fn paused_for_ms(&self) -> f64 {
        (self.paused_until.get() - (self.now)() as f64).max(0.0)
    }
    /// Start (or extend, never shorten) the host-wide pause, at most `MAX_RETRY_AFTER_MS` from now; returns what is left of it.
    /// `None` (or no positive finite length): the default pause.
    pub fn pause(&self, ms: Option<f64>) -> f64 {
        let asked = ms.filter(|ms| ms.is_finite() && *ms > 0.0).unwrap_or(self.default_pause_ms);
        let length = asked.min(MAX_RETRY_AFTER_MS);
        self.paused_until.set(self.paused_until.get().max((self.now)() as f64 + length));
        self.paused_for_ms()
    }
    /// Run one request through the gate: refused while paused, then queued for a slot (and checked again, since a pause may have
    /// started meanwhile). A `rate_limited` failure pauses the host and is rethrown carrying the pause as its `retry_after_ms`.
    pub async fn run<T, F: Future<Output = rt::Result<T>>>(&self, mode: RequestMode, request: impl FnOnce() -> F) -> rt::Result<T> {
        self.refuse_while_paused(mode)?;
        let _slot = self.acquire().await;
        let result = match self.refuse_while_paused(mode) {
            Ok(()) => request().await,
            Err(refused) => Err(refused),
        };
        // The pause starts before the slot goes to the next in line.
        result.map_err(|error| match error.downcast_ref::<GitRemoteError>() {
            Some(limited) if limited.kind == GitRemoteErrorKind::RateLimited => {
                let wait = self.pause(limited.retry_after_ms);
                if limited.retry_after_ms.is_some() { error } else { limited.clone().with_retry_after_ms(wait).into() }
            }
            _ => error,
        })
    }

    fn refuse_while_paused(&self, mode: RequestMode) -> rt::Result<()> {
        let wait = self.paused_for_ms();
        if wait <= 0.0 {
            return Ok(());
        }
        let (label, seconds) = (&self.label, (wait / 1000.0).ceil());
        let message = match mode {
            RequestMode::Interactive => format!("{label} is rate limiting this account; try again in {seconds} s."),
            RequestMode::Background => format!("{label} is rate limiting this account; the next try is in {seconds} s."),
        };
        Err(GitRemoteError::new(429, message, GitRemoteErrorKind::RateLimited).with_retry_after_ms(wait).into())
    }

    async fn acquire(&self) -> Slot<'_> {
        if self.active.get() < self.slots {
            self.active.set(self.active.get() + 1);
            return Slot { gate: self, waiter: None };
        }
        // The releasing request hands its slot straight to the next waiter.
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        let turn = waiter.promise();
        let slot = Slot { gate: self, waiter: Some(waiter) };
        turn.await;
        slot
    }

    fn release(&self) {
        let next = self.waiters.borrow_mut().pop_front();
        match next {
            Some(next) => {
                next.resolve(());
            }
            None => self.active.set(self.active.get() - 1),
        }
    }
}

thread_local!(static GATES: RefCell<HashMap<String, Rc<HostRateGate>>> = RefCell::default());

/// Who a host counts requests against: a digest of the token (never the token itself, which stays out of every key and message),
/// or `anonymous` for a public read.
fn account_key_of(creds: Option<&ProviderCreds>) -> String {
    let Some(creds) = creds.filter(|creds| !creds.token.is_empty()) else { return "anonymous".to_owned() };
    let mut digest = rt::crypto::sha256_hex(format!("{}\0{}", creds.email.as_deref().unwrap_or_default(), creds.token));
    digest.truncate(16);
    digest
}

/// The one gate for `host` and the account behind `creds` (its token and email), made on first use, when `options` apply.
pub fn rate_gate_for(host: &str, label: &str, creds: Option<&ProviderCreds>, options: HostRateGateOptions) -> Rc<HostRateGate> {
    let key = format!("{}\0{}", host.to_lowercase(), account_key_of(creds));
    GATES.with_borrow_mut(|gates| gates.entry(key).or_insert_with(|| Rc::new(HostRateGate::new(label, options))).clone())
}

/// Forget every gate and its pause (tests: one test's 429 must not pause the next).
pub fn reset_rate_gates() {
    GATES.with_borrow_mut(HashMap::clear);
}

#[cfg(test)]
#[path = "rate_gate_test.rs"]
mod rate_gate_test;
