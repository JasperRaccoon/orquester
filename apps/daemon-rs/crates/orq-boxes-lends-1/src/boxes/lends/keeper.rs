//! Port of apps/daemon/src/boxes/lends/keeper.ts
//!
//! The keeper of one lent login (lending spec §6): on the host, it keeps the login file of an account
//! lent to a box current until the lend ends, with nothing on the box asking. It is the chat logic of
//! `BoxLaunch` without a chat, with the same token policy (`agent_host/boxes/token_policy.rs`).
//!
//! - **Short token:** a timer armed for the moment the token turns stale asks the broker again.
//! - **Host renewal:** renewing an account revokes its previous token at once, so a host login whose
//!   token differs from the box's is fetched and written right away.
//! - **Transient failure:** the box keeps its token, status `renewal-failing`, retried with backoff
//!   (1 minute doubling to 15, back to 1 on a success); a change to the host's login looks at once.
//! - **`TOKEN_NEEDS_REAUTH`, or an account the host already flags:** status `needs-login`, and nothing
//!   is asked until the host's login file holds something else: a refresh token the provider refused
//!   is never tried again, across restarts too.
//! - **A real login on the box** (`LEND_APPDIR_IN_USE`): never overwritten. Status `renewal-failing`
//!   with the reason, and no retries: only a host change or a reconnect looks again.
//! - **Unknown expiry:** the file claims an hour (`claude_box_credentials`), so it is rewritten with the
//!   same token before that runs out, with no refresh spent on it.
//! - **Box offline:** status `waiting-for-vm`, no attempts. The box's file may be stale when it
//!   returns, so it is always rewritten then, before the timer is armed again.
//!
//! All of one lend's work runs one pass at a time, and looks asked for meanwhile coalesce. [`LendKeeper::stop`]
//! aborts a wait in the broker and resolves when the pass in flight is over, and every pass re-checks
//! after each await, so nothing is written once it resolved. Timers never keep the process alive. A
//! failure is logged with ids and error codes, never a token.
use orq_agent_host_boxes_1::agent_host::boxes::token_policy::BoxTokenTracker;
use orq_api_5::api_pkg::{BoxLendAgent, BoxLentAccountStatus};
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, AgentTokenGrant};
use rt::events::Subscription;
use rt::{ErrorClass, LocalBoxFuture, Promise, Result};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// How long one request may wait on the broker (a host CLI renewing) before it counts as a failure and is retried.
const LEND_TOKEN_WAIT_MS: i64 = 2 * 60_000;
/// The longest wait between attempts after failures (they start at `BOX_TOKEN_RENEW_RETRY_MS`).
const LEND_RETRY_MAX_MS: i64 = 15 * 60_000;

/// What a lend's keeper says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LendKeeperState {
    pub status: BoxLentAccountStatus,
    pub status_message: Option<String>,
    /// Epoch ms of the token on the box; `None` when unknown.
    pub token_expires_at: Option<i64>,
}

/// The constructor argument of [`LendKeeper`].
#[derive(Clone)]
pub struct LendKeeperDeps {
    pub lend_id: String,
    pub box_id: String,
    pub agent: BoxLendAgent,
    pub account_id: String,
    /// Only `get_lent_token` is used.
    pub broker: Rc<dyn AgentTokenBroker>,
    /// The text of the account's login file on this host; `None` when there is none.
    pub read_host_login: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<String>>>>,
    /// Hear of every change to that file.
    pub watch_host_login: Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription>,
    /// The tracker shared by all keepers, keyed by lend id.
    pub tracker: Rc<BoxTokenTracker>,
    pub connected: Rc<dyn Fn() -> bool>,
    /// Whether the host already knows this account's login was refused.
    pub account_needs_login: Rc<dyn Fn() -> bool>,
    /// Fails with code `LEND_APPDIR_IN_USE` when the box's login file is someone's real login.
    pub check_box_login: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<()>>>,
    /// `(grant, wanted)`: writes the login file on the box unless `wanted()` turned false before the write started.
    pub write_login: Rc<dyn Fn(AgentTokenGrant, Rc<dyn Fn() -> bool>) -> LocalBoxFuture<'static, Result<()>>>,
    /// `(state, previous)`.
    pub on_state_change: Rc<dyn Fn(&LendKeeperState, &LendKeeperState)>,
    pub warn: Rc<dyn Fn(&str)>,
}

/// A lend ended while it was being installed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LendStoppedError;
impl ErrorClass for LendStoppedError {
    fn name(&self) -> Cow<'static, str> {
        "LendStoppedError".into()
    }
    fn message(&self) -> String {
        "The lend ended.".into()
    }
}

/// One lend's keeper (see the module doc). The work a method starts carries on whether or not its promise is awaited.
pub struct LendKeeper {
    this: Weak<Self>,
    deps: LendKeeperDeps,
    state: RefCell<LendKeeperState>,
}
impl LendKeeper {
    /// Does nothing until [`Self::install`] or [`Self::start`].
    pub fn new(deps: LendKeeperDeps, status: BoxLentAccountStatus) -> Rc<Self> {
        let state = LendKeeperState { status, status_message: None, token_expires_at: None };
        Rc::new_cyclic(|this| Self { this: this.clone(), deps, state: RefCell::new(state) })
    }
    pub fn current(&self) -> LendKeeperState {
        self.state.borrow().clone()
    }
    /// The first login of a new lend: fails when it could not be got or written, with a [`LendStoppedError`] when the lend ended meanwhile.
    pub fn install(&self) -> Promise<Result<()>> {
        todo!()
    }
    /// From now on the host's login is watched and the token kept; a look right away covers what changed so far.
    pub fn start(&self) {
        todo!()
    }
    /// The box's link dropped.
    pub fn disconnected(&self) {
        todo!()
    }
    /// The box's link is back: its file may be stale, so it is rewritten whatever the tokens say.
    pub fn reconnected(&self) {
        todo!()
    }
    /// Resolves when no pass is in flight (a drain for callers and tests).
    pub fn idle(&self) -> Promise<()> {
        todo!()
    }
    /// Nothing is written or asked once this resolves.
    pub fn stop(&self) -> Promise<()> {
        todo!()
    }
}
