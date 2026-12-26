//! Port of apps/daemon/src/claude-oauth-link.ts
use crate::agent_accounts::ImportAccountIdentity;
use crate::claude_oauth::ClaudeOAuthPkce;
use orq_api_5::api_pkg::{AccountLinkState, AgentAccount, ClaudeOAuthLink, ClaudeOAuthLinkStatus};
use rt::events::Emitter;
use rt::time::Timer;
use rt::{LocalBoxFuture, Result};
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
        todo!()
    }

    /// Exchange the pasted code for a managed account. `Err` only where `exchange_claude_authorization_code` fails.
    pub async fn submit(&self, input: &str) -> Result<ClaudeLinkSubmitResult> {
        todo!()
    }

    /// Abandon a pending sign-in. Idempotent: nothing pending is a no-op.
    pub fn cancel(&self) -> ClaudeOAuthLinkStatus {
        todo!()
    }
}
