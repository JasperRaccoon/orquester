//! Port of apps/daemon/src/claude-oauth-link.ts
use crate::agent_accounts::ImportAccountIdentity;
use crate::claude_oauth::{
    ClaudeAuthorizationCode, ClaudeOAuthPkce, claude_authorize_url, claude_credentials_from_tokens, create_claude_o_auth_pkce,
    exchange_claude_authorization_code, fetch_claude_profile, parse_claude_authorization_code,
};
use orq_api_5::api_pkg::{AccountLinkState, AgentAccount, ClaudeOAuthLink, ClaudeOAuthLinkStatus};
use rt::events::Emitter;
use rt::time::{Timer, set_timeout};
use rt::{LocalBoxFuture, Result, date, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// How long a started sign-in waits for its pasted code.
const LINK_TTL_MS: i64 = 15 * 60_000;

rt::string_enum! {
    /// Why a sign-in could not start ([`ClaudeLinkErrorCode::Conflict`] only) or a code was not taken.
    pub enum ClaudeLinkErrorCode { Idle = "idle", Conflict = "conflict", Invalid = "invalid", Upstream = "upstream" }
}

/// TS `{ ok: false, code, error }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeLinkRefusal {
    pub code: ClaudeLinkErrorCode,
    pub error: String,
}

pub type ClaudeLinkStartResult = std::result::Result<ClaudeOAuthLink, ClaudeLinkRefusal>;
pub type ClaudeLinkSubmitResult = std::result::Result<AgentAccount, ClaudeLinkRefusal>;

/// What [`ClaudeOAuthLinkService::new`] takes.
#[derive(Clone)]
pub struct ClaudeOAuthLinkOptions {
    /// Import a Claude-CLI-shaped `.credentials.json` blob as a managed account.
    pub import_account: Rc<dyn Fn(String, ImportAccountIdentity) -> LocalBoxFuture<'static, Result<AgentAccount>>>,
}

fn refusal<T>(code: ClaudeLinkErrorCode, error: impl Into<String>) -> std::result::Result<T, ClaudeLinkRefusal> {
    Err(ClaudeLinkRefusal { code, error: error.into() })
}

const EXPIRED: &str = "sign-in expired before a code was entered";
struct PendingLink {
    link: ClaudeOAuthLink,
    pkce: ClaudeOAuthPkce,
    timer: RefCell<Option<Timer>>,
    exchanging: Cell<bool>,
}

/// The Claude account's sign-in link (Settings → Accounts). Start hands out the Claude.ai authorize URL; the user signs in there
/// and pastes the `code#state` the callback page shows back into Orquester, and the daemon exchanges it (with the PKCE verifier
/// that never leaves the daemon) for a managed account. The pending sign-in is in-memory by design and lapses after
/// `LINK_TTL_MS`. A rejected code keeps it pending: reopening the same URL yields a new code.
pub struct ClaudeOAuthLinkService {
    /// `"changed"`, with the new status, on every move.
    pub events: Emitter<ClaudeOAuthLinkStatus>,
    /// For the expiry timer.
    me: Weak<Self>,
    opts: ClaudeOAuthLinkOptions,
    /// Compared by identity: an attempt that is no longer this one is stale.
    pending: RefCell<Option<Rc<PendingLink>>>,
    last_error: RefCell<Option<String>>,
}

impl ClaudeOAuthLinkService {
    /// Nothing pending.
    pub fn new(opts: ClaudeOAuthLinkOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self { events: Emitter::new(), me: me.clone(), opts, pending: RefCell::default(), last_error: RefCell::default() })
    }

    /// The pending sign-in, if any, and the last failure.
    pub fn status(&self) -> ClaudeOAuthLinkStatus {
        let pending = self.pending.borrow();
        ClaudeOAuthLinkStatus {
            state: if pending.is_some() { AccountLinkState::Linking } else { AccountLinkState::Idle },
            link: pending.as_ref().map(|pending| pending.link.clone()),
            last_error: self.last_error.borrow().clone(),
        }
    }

    /// Start a sign-in; a conflict while one is pending.
    pub fn start(&self) -> ClaudeLinkStartResult {
        if self.pending.borrow().is_some() {
            return refusal(ClaudeLinkErrorCode::Conflict, "a Claude sign-in is already in progress");
        }
        let pkce = create_claude_o_auth_pkce();
        let link = ClaudeOAuthLink { url: claude_authorize_url(&pkce), expires_at: date::iso(date::now() + LINK_TTL_MS) };
        let pending = Rc::new(PendingLink { link: link.clone(), pkce, timer: RefCell::default(), exchanging: Cell::new(false) });
        let (me, attempt) = (self.me.clone(), Rc::downgrade(&pending));
        let timer = set_timeout(LINK_TTL_MS, move || {
            if let (Some(me), Some(attempt)) = (me.upgrade(), attempt.upgrade()) {
                me.end(&attempt, EXPIRED);
            }
        });
        *pending.timer.borrow_mut() = Some(timer.unref());
        *self.pending.borrow_mut() = Some(pending);
        // A fresh attempt supersedes the previous verdict.
        *self.last_error.borrow_mut() = None;
        self.changed();
        Ok(link)
    }

    /// Exchange the pasted code for a managed account. `Err` only where `exchange_claude_authorization_code` fails.
    pub async fn submit(&self, input: &str) -> Result<ClaudeLinkSubmitResult> {
        let attempt = self.pending.borrow().clone();
        let Some(attempt) = attempt else {
            return Ok(refusal(ClaudeLinkErrorCode::Idle, "No Claude sign-in is in progress — start one first."));
        };
        if attempt.exchanging.get() {
            return Ok(refusal(ClaudeLinkErrorCode::Conflict, "That sign-in is already being completed."));
        }
        let Some(parsed) = parse_claude_authorization_code(input) else {
            return Ok(refusal(ClaudeLinkErrorCode::Invalid, "That doesn't look like a sign-in code. Copy the whole code from the Claude page."));
        };
        if parsed.state != attempt.pkce.state {
            return Ok(refusal(ClaudeLinkErrorCode::Invalid, "That code belongs to a different sign-in. Open the link shown here and copy its code."));
        }
        attempt.exchanging.set(true);
        let result = self.exchange(&attempt, &parsed).await;
        attempt.exchanging.set(false);
        // The expiry passed during a failed exchange.
        if date::now() as f64 >= date::parse(&attempt.link.expires_at) {
            self.end(&attempt, EXPIRED);
        }
        result
    }

    async fn exchange(&self, attempt: &Rc<PendingLink>, parsed: &ClaudeAuthorizationCode) -> Result<ClaudeLinkSubmitResult> {
        let tokens = match exchange_claude_authorization_code(&parsed.code, &attempt.pkce).await? {
            Ok(tokens) => tokens,
            Err(res) => return Ok(refusal(if res.invalid_code { ClaudeLinkErrorCode::Invalid } else { ClaudeLinkErrorCode::Upstream }, res.error)),
        };
        let profile = fetch_claude_profile(&tokens.access_token).await;
        let credential = claude_credentials_from_tokens(&tokens, &profile, date::now());
        // Cancelled meanwhile: the user abandoned it, so nothing is imported.
        if !self.is_pending(attempt) {
            return Ok(refusal(ClaudeLinkErrorCode::Idle, "The sign-in was cancelled."));
        }
        self.clear(attempt);
        match (self.opts.import_account)(json::stringify(&credential), ImportAccountIdentity { email: tokens.email }).await {
            Ok(account) => {
                *self.last_error.borrow_mut() = None;
                self.changed();
                Ok(Ok(account))
            }
            Err(error) => {
                rt::console::error(&format!("claude oauth link: importing the linked account failed {error:?}"));
                *self.last_error.borrow_mut() = Some(error.message().to_owned());
                self.changed();
                Ok(refusal(ClaudeLinkErrorCode::Upstream, error.message()))
            }
        }
    }

    /// Abandon a pending sign-in. Idempotent: nothing pending is a no-op.
    pub fn cancel(&self) -> ClaudeOAuthLinkStatus {
        let pending = self.pending.borrow().clone();
        if let Some(pending) = pending {
            self.clear(&pending);
            self.changed();
        }
        self.status()
    }

    fn end(&self, attempt: &Rc<PendingLink>, reason: &str) {
        // A code being exchanged right now gets to finish.
        if !self.is_pending(attempt) || attempt.exchanging.get() {
            return;
        }
        self.clear(attempt);
        *self.last_error.borrow_mut() = Some(reason.to_owned());
        self.changed();
    }

    fn clear(&self, attempt: &Rc<PendingLink>) {
        if let Some(timer) = attempt.timer.borrow_mut().take() {
            timer.clear();
        }
        if self.is_pending(attempt) {
            *self.pending.borrow_mut() = None;
        }
    }

    fn is_pending(&self, attempt: &Rc<PendingLink>) -> bool {
        self.pending.borrow().as_ref().is_some_and(|pending| Rc::ptr_eq(pending, attempt))
    }

    fn changed(&self) {
        self.events.emit(&self.status());
    }
}

#[cfg(test)]
#[path = "claude_oauth_link_test.rs"]
mod claude_oauth_link_test;
