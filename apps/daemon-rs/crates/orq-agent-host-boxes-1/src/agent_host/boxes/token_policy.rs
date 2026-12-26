//! Port of apps/daemon/src/agent-host/boxes/token-policy.ts
//!
//! Agent host: when a box CLI's access token needs a fresh one (spec 2026-10-19 §7, Claude Code row; spikes doc (a)).
//!
//! A CLI in a box holds only an access token: it can never refresh, so it can never race the host's refresher. Claude reads its token from
//! a refresh-token-free `.credentials.json` in the box's config dir and re-reads that file on its next request, so before the token's
//! remaining life drops under [`BOX_TOKEN_RESTART_MARGIN_MS`] the file is rewritten with a fresh grant: before each turn is sent, when one
//! ends, and by a timer armed for that moment, so a turn running past it gets the new token too (the rewrite is atomic, so a mid-turn
//! re-read sees the old file or the new one) (`BoxLaunch::refresh_credentials`). No restart is needed.
//!
//! Its expiry is not the token's only end: renewing an account's login revokes the previous access token at once (observed 2026-10-25: a
//! refresh on this machine, then 401 "OAuth access token has been revoked." in the box five seconds later, hours before its expiry). So the
//! login file is also rewritten the moment the account's login file here changes, and when the API refuses the box's token
//! (`BoxLaunch::adopt_host_login`, `BoxLaunch::renew_rejected_login`).
//!
//! A token that was ALREADY inside the margin when the CLI got it (the broker could not do better) is not "stale" until its last
//! [`BOX_TOKEN_HARD_FLOOR_MS`]: asking again before every turn for an equally short token would gain nothing.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub const BOX_TOKEN_RESTART_MARGIN_MS: i64 = 30 * 60_000;
pub const BOX_TOKEN_HARD_FLOOR_MS: i64 = 5 * 60_000;
/// What a spawn asks the broker for: comfortably more than the restart margin.
pub const BOX_TOKEN_MIN_VALID_SECONDS: i64 = 45 * 60;
/// A refusal this soon after the box's login file was rewritten is not taken as a refusal of the file's token: a request sent before the
/// rewrite carried the previous one, and the CLI's retry reads the new file. A 401 comes back within moments of its request, so later ones
/// are the file's.
pub const BOX_TOKEN_REFUSAL_GRACE_MS: i64 = 15_000;
/// A renewal that did not land (the token still stale) is tried again this much later.
pub const BOX_TOKEN_RENEW_RETRY_MS: i64 = 60_000;
/// The renewal timer never waits longer than this before looking again (`setTimeout`'s range).
pub const BOX_TOKEN_RENEW_MAX_DELAY_MS: i64 = 6 * 60 * 60_000;

#[derive(Clone, Copy)]
struct TrackedToken {
    expires_at: i64,
    /// The token's remaining life when the CLI got it.
    initial_life_ms: i64,
}

/// Per thread, the token its box CLI was started with.
pub struct BoxTokenTracker {
    now: Rc<dyn Fn() -> i64>,
    tokens: RefCell<HashMap<String, TrackedToken>>,
}
impl Default for BoxTokenTracker {
    /// On the real clock.
    fn default() -> Self {
        Self::new(Rc::new(rt::time::now_ms))
    }
}
impl BoxTokenTracker {
    pub fn new(now: Rc<dyn Fn() -> i64>) -> Self {
        Self { now, tokens: RefCell::default() }
    }
    fn token(&self, thread_id: &str) -> Option<TrackedToken> {
        self.tokens.borrow().get(thread_id).copied()
    }
    /// The CLI of `thread_id` was started with a token expiring at `expires_at` (epoch ms; `None` = unknown).
    pub fn note(&self, thread_id: &str, expires_at: Option<i64>) {
        let Some(expires_at) = expires_at else {
            self.forget(thread_id);
            return;
        };
        let initial_life_ms = expires_at.saturating_sub((self.now)());
        self.tokens.borrow_mut().insert(thread_id.to_owned(), TrackedToken { expires_at, initial_life_ms });
    }
    pub fn forget(&self, thread_id: &str) {
        self.tokens.borrow_mut().remove(thread_id);
    }
    /// The token's remaining life, or `None` when none is tracked.
    pub fn remaining_ms(&self, thread_id: &str) -> Option<i64> {
        self.token(thread_id).map(|token| token.expires_at.saturating_sub((self.now)()))
    }
    /// True when the live CLI's token must be replaced now.
    pub fn stale(&self, thread_id: &str) -> bool {
        self.ms_until_stale(thread_id).is_some_and(|until| until < 0)
    }
    /// How long until the token turns [`Self::stale`] (negative once it has); `None` when none is tracked. What the mid-turn renewal timer of
    /// a login file is armed with.
    pub fn ms_until_stale(&self, thread_id: &str) -> Option<i64> {
        let token = self.token(thread_id)?;
        let remaining = token.expires_at.saturating_sub((self.now)());
        let margin = if token.initial_life_ms <= BOX_TOKEN_RESTART_MARGIN_MS { BOX_TOKEN_HARD_FLOOR_MS } else { BOX_TOKEN_RESTART_MARGIN_MS };
        Some(remaining.saturating_sub(margin))
    }
}

#[cfg(test)]
#[path = "token_policy_test.rs"]
mod token_policy_test;
