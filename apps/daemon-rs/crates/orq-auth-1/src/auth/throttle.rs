//! Port of apps/daemon/src/auth/throttle.ts
//!
//! The remote transport's per-IP throttle on failed authentication: bearer checks (the HTTP hook) and password guesses (login, password verify).
use fastify::Request;
use indexmap::IndexMap;
use rt::str16;
use std::cell::RefCell;
use std::rc::Rc;

/// What [`LoginThrottle::new`] takes.
#[derive(Clone, Default)]
pub struct LoginThrottleOptions {
    /// Failures that lock a key (default 5).
    pub max_fails: Option<i64>,
    /// The clock (default: `rt::time::now_ms`).
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// What is known of one key.
#[derive(Clone, Copy, Debug, Default)]
struct ThrottleEntry {
    fails: i64,
    locked_until: i64,
    strikes: u32,
    burst_start_at: i64,
}

const MAX_FAILS: i64 = 5;
const BASE_LOCKOUT_MS: i64 = 15 * 60 * 1000;
const MAX_LOCKOUT_MS: i64 = 24 * 60 * 60 * 1000;
/// One login attempt fans out into several authenticated requests (workspaces, sessions, registry, events, …), so a single wrong password yields a
/// burst of near-simultaneous 401s. Failures within this window collapse into ONE counted attempt, so a lone typo can't trip the lockout instantly.
const BURST_WINDOW_MS: i64 = 2000;
/// Bound of the per-IP map: only sweep once it grows past this, then drop entries that are neither locked nor part of a recent burst.
const PRUNE_THRESHOLD: usize = 1024;
const STALE_AFTER_MS: i64 = 10 * 60 * 1000;

/// Per-IP failed-login throttle with escalating lockout. Single-user, so real failures are rare: 5 fails within the window → locked out, with the
/// lockout doubling on each subsequent breach (15 min, 30, 60 … capped). Keyed on the proxy-supplied client IP (X-Forwarded-For); this is
/// defense-in-depth on top of fail2ban (OS-layer ban on the daemon's 401 log lines).
pub struct LoginThrottle {
    max_fails: i64,
    now: Rc<dyn Fn() -> i64>,
    state: RefCell<IndexMap<String, ThrottleEntry>>,
}

impl LoginThrottle {
    pub fn new(opts: LoginThrottleOptions) -> Self {
        Self {
            max_fails: opts.max_fails.unwrap_or(MAX_FAILS),
            now: opts.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            state: RefCell::default(),
        }
    }

    /// Ms remaining on an active lockout for this IP, or 0 if not locked.
    pub fn retry_after_ms(&self, ip: &str) -> i64 {
        let locked_until = self.state.borrow().get(ip).map_or(0, |entry| entry.locked_until);
        (locked_until - (self.now)()).max(0)
    }

    /// Record a failed attempt; locks the IP once the limit is reached. `per_attempt` (TS's default: false) counts every call (a password guess at
    /// the login or verify route): the burst collapse is for one stale bearer's fan-out of 401s, and would otherwise let a guesser try freely
    /// inside each window.
    pub fn record_failure(&self, ip: &str, per_attempt: bool) {
        let mut entry = self.state.borrow().get(ip).copied().unwrap_or_default();
        let now = (self.now)();
        self.prune(now);
        // The window is anchored to the FIRST failure of the current burst and is NEVER refreshed: otherwise a sustained stream of guesses (even
        // 1/sec) would keep it alive forever and pin `fails` at 1, so the IP would never lock. Anchoring lets a real fan-out collapse to one strike
        // while a continuous attack advances about one strike per BURST_WINDOW_MS.
        if !per_attempt && entry.fails > 0 && now - entry.burst_start_at < BURST_WINDOW_MS {
            self.state.borrow_mut().insert(ip.to_owned(), entry);
            return;
        }
        entry.burst_start_at = now;
        entry.fails += 1;
        if entry.fails >= self.max_fails {
            // Past 2^30 the cap has long won.
            let lockout = (BASE_LOCKOUT_MS << entry.strikes.min(30)).min(MAX_LOCKOUT_MS);
            entry.locked_until = now + lockout;
            entry.strikes += 1;
            entry.fails = 0;
        }
        self.state.borrow_mut().insert(ip.to_owned(), entry);
    }

    /// Opportunistic eviction, so a distinct-IP spray can't grow `state` without bound: entries that are neither locked nor mid-burst carry no useful
    /// state. Cheap by default; sweeps the whole map only once it gets large.
    fn prune(&self, now: i64) {
        let mut state = self.state.borrow_mut();
        if state.len() <= PRUNE_THRESHOLD {
            return;
        }
        state.retain(|_, entry| entry.locked_until > now || now - entry.burst_start_at <= STALE_AFTER_MS);
    }

    /// Clear an IP's failure count after a successful auth.
    pub fn record_success(&self, ip: &str) {
        self.state.borrow_mut().shift_remove(ip);
    }

    /// Clear only a key's failure count: its lockout (if any) and its strikes stay, so the next lockout is still longer than the last one.
    pub fn clear_fails(&self, ip: &str) {
        if let Some(entry) = self.state.borrow_mut().get_mut(ip) {
            entry.fails = 0;
        }
    }
}

/// Client IP used to key the login throttle.
///
/// TRUSTED-HOP ASSUMPTION: exactly ONE trusted proxy (Caddy) fronts the daemon on loopback. Caddy's default `reverse_proxy` APPENDS the real client
/// IP to whatever the client sent, so `X-Forwarded-For` is `<client-supplied…>, <real-client-ip>`: the entry we trust is the RIGHTMOST one (the hop
/// Caddy added), never the leftmost (which is fully attacker-controlled and would let an attacker rotate it per request to evade the per-IP
/// throttle).
///
/// With `trust_proxy: "127.0.0.1"` set on the remote Fastify instance, proxy-addr already computes exactly this (`request.ip()` = closest untrusted
/// address = the rightmost XFF hop), so it is authoritative; the manual rightmost parse is a fallback that still refuses the client-controlled
/// leftmost value. If the deployment ever inserts more than one proxy hop, both `trust_proxy` and this helper must be updated together.
pub fn client_ip(request: &Request) -> String {
    if let Some(ip) = request.ip().filter(|ip| !ip.is_empty()) {
        return ip;
    }
    let headers = request.headers();
    let raw = headers.value("x-forwarded-for").and_then(|xff| xff.values().last()).unwrap_or_default();
    raw.rsplit(',').next().map_or("", str16::trim).to_owned()
}

#[cfg(test)]
#[path = "throttle_test.rs"]
mod throttle_test;
