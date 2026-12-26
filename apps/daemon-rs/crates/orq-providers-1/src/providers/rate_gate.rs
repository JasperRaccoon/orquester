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
use super::types::ProviderCreds;
use std::rc::Rc;

rt::string_enum! {
    /// Who is waiting on a request: the poller in the background, or a user.
    pub enum RequestMode { Background = "background", Interactive = "interactive" }
}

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
}
impl HostRateGate {
    pub fn new(label: &str, options: HostRateGateOptions) -> Self {
        todo!()
    }
    /// Milliseconds left of the current pause; 0 when not paused.
    pub fn paused_for_ms(&self) -> f64 {
        todo!()
    }
    /// Start (or extend, never shorten) the host-wide pause, at most `MAX_RETRY_AFTER_MS` from now; returns what is left of it.
    /// `None` (or no positive finite length): the default pause.
    pub fn pause(&self, ms: Option<f64>) -> f64 {
        todo!()
    }
    /// Run one request through the gate: refused while paused, then queued for a slot (and checked again, since a pause may have
    /// started meanwhile). A `rate_limited` failure pauses the host and is rethrown carrying the pause as its `retry_after_ms`.
    pub async fn run<T, F: Future<Output = rt::Result<T>>>(&self, mode: RequestMode, request: impl FnOnce() -> F) -> rt::Result<T> {
        todo!()
    }
}

/// The one gate for `host` and the account behind `creds` (its token and email), made on first use, when `options` apply.
pub fn rate_gate_for(host: &str, label: &str, creds: Option<&ProviderCreds>, options: HostRateGateOptions) -> Rc<HostRateGate> {
    todo!()
}

/// Forget every gate and its pause (tests: one test's 429 must not pause the next).
pub fn reset_rate_gates() {
    todo!()
}
