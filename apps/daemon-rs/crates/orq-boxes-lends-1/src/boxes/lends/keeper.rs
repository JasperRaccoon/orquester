//! Port of apps/daemon/src/boxes/lends/keeper.ts
//!
//! The keeper of one lent login: on the host, it keeps the login file of an account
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
use orq_agent_host_boxes_1::agent_host::boxes::token_policy::{
    BOX_TOKEN_MIN_VALID_SECONDS, BOX_TOKEN_RENEW_MAX_DELAY_MS, BOX_TOKEN_RENEW_RETRY_MS, BOX_TOKEN_RESTART_MARGIN_MS, BoxTokenTracker,
};
use orq_api_5::api_pkg::{BoxLendAgent, BoxLentAccountStatus};
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, AgentTokenGrant, BoxAgentId, LentTokenRequest};
use orq_boxes_github_1::boxes::broker::broker::{AgentTokenError, AgentTokenErrorCode};
use orq_boxes_github_1::boxes::broker::credentials::grant_from_credentials;
use rt::abort::AbortController;
use rt::events::Subscription;
use rt::promise::tick;
use rt::time::{Timer, set_timeout};
use rt::{Error, ErrorClass, LocalBoxFuture, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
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

/// The broker and the credential files name the agents with their own enum of the same strings.
pub(super) const fn token_agent(agent: BoxLendAgent) -> BoxAgentId {
    match agent {
        BoxLendAgent::Claude => BoxAgentId::Claude,
        BoxLendAgent::Codex => BoxAgentId::Codex,
    }
}

/// A code for a log line: the error's own, never its message (which may quote a path).
fn error_code(error: &Error) -> &str {
    error.code().unwrap_or_else(|| error.name())
}

/// One lend's keeper (see the module doc). The work a method starts carries on whether or not its promise is awaited.
pub struct LendKeeper {
    this: Weak<Self>,
    deps: LendKeeperDeps,
    state: RefCell<LendKeeperState>,
    stopped: Cell<bool>,
    /// The box's file may not hold the login: new, or the box was away. Cleared by a write.
    box_stale: Cell<bool>,
    /// The token last written to the box.
    grant: RefCell<Option<AgentTokenGrant>>,
    /// The host's login file when the provider refused it (`Some(None)`: there was none): asked again only once it differs.
    refused: RefCell<Option<Option<String>>>,
    /// The host's login file at the last pass.
    seen_host_login: RefCell<Option<Option<String>>>,
    /// Failed attempts in a row.
    failures: Cell<u32>,
    work: RefCell<Promise<()>>,
    look_queued: Cell<bool>,
    attempt: RefCell<Option<AbortController>>,
    timer: RefCell<Option<Timer>>,
    unwatch: RefCell<Option<Subscription>>,
}
impl LendKeeper {
    /// Does nothing until [`Self::install`] or [`Self::start`].
    pub fn new(deps: LendKeeperDeps, status: BoxLentAccountStatus) -> Rc<Self> {
        let state = LendKeeperState { status, status_message: None, token_expires_at: None };
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            state: RefCell::new(state),
            stopped: Cell::new(false),
            box_stale: Cell::new(true),
            grant: RefCell::default(),
            refused: RefCell::default(),
            seen_host_login: RefCell::default(),
            failures: Cell::new(0),
            work: RefCell::new(Promise::resolved(())),
            look_queued: Cell::new(false),
            attempt: RefCell::default(),
            timer: RefCell::default(),
            unwatch: RefCell::default(),
        })
    }
    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().unwrap_or_else(|| unreachable!("a borrowed LendKeeper is owned by an Rc"))
    }
    pub fn current(&self) -> LendKeeperState {
        self.state.borrow().clone()
    }
    /// The first login of a new lend: fails when it could not be got or written, with a [`LendStoppedError`] when the lend ended meanwhile.
    pub fn install(&self) -> Promise<Result<()>> {
        let (this, previous) = (self.rc(), self.idle());
        let run = rt::spawn(async move {
            tick().await;
            previous.await;
            let installed = this.first_login().await;
            if this.stopped.get() { Err(LendStoppedError.into()) } else { installed }
        });
        let installed = run.clone();
        self.work.replace(rt::spawn(async move {
            _ = installed.await;
        }));
        run
    }
    async fn first_login(&self) -> Result<()> {
        if self.stopped.get() {
            return Err(LendStoppedError.into());
        }
        let grant = self.ask().await?;
        self.write(grant).await
    }
    /// From now on the host's login is watched and the token kept; a look right away covers what changed so far.
    pub fn start(&self) {
        if self.stopped.get() || self.unwatch.borrow().is_some() {
            return;
        }
        let this = self.this.clone();
        let unwatch = (self.deps.watch_host_login)(Rc::new(move || {
            if let Some(this) = this.upgrade() {
                this.look();
            }
        }));
        self.unwatch.replace(Some(unwatch));
        self.look();
    }
    /// The box's link dropped.
    pub fn disconnected(&self) {
        self.look();
    }
    /// The box's link is back: its file may be stale, so it is rewritten whatever the tokens say.
    pub fn reconnected(&self) {
        self.box_stale.set(true);
        self.look();
    }
    /// Resolves when no pass is in flight (a drain for callers and tests).
    pub fn idle(&self) -> Promise<()> {
        self.work.borrow().clone()
    }
    /// Nothing is written or asked once this resolves.
    pub fn stop(&self) -> Promise<()> {
        self.stopped.set(true);
        let attempt = self.attempt.borrow().clone();
        if let Some(attempt) = attempt {
            attempt.abort();
        }
        self.clear_timer();
        if let Some(unwatch) = self.unwatch.take() {
            unwatch.off();
        }
        self.deps.tracker.forget(&self.deps.lend_id);
        self.idle()
    }

    /// Queue one pass; a pass already queued covers this request too.
    fn look(&self) {
        if self.stopped.get() || self.look_queued.replace(true) {
            return;
        }
        let (this, previous) = (self.rc(), self.idle());
        self.work.replace(rt::spawn(async move {
            // The pass never starts inside the call that asked for it.
            tick().await;
            previous.await;
            this.look_queued.set(false);
            if this.stopped.get() {
                return;
            }
            if let Err(error) = this.pass().await {
                let (box_id, account_id) = (&this.deps.box_id, &this.deps.account_id);
                (this.deps.warn)(&format!("Box {box_id}: the lent login of account {account_id} could not be kept current ({})", error_code(&error)));
                if !this.stopped.get() {
                    this.retry_later();
                }
            }
        }));
    }

    async fn pass(&self) -> Result<()> {
        self.clear_timer();
        if !(self.deps.connected)() {
            self.box_stale.set(true);
            // No attempts while it is away; "needs-login" stays: it is what the owner has to act on.
            if self.state.borrow().status != BoxLentAccountStatus::NeedsLogin {
                self.set_status(BoxLentAccountStatus::WaitingForVm, None);
            }
            return Ok(());
        }
        let host_login = (self.deps.read_host_login)().await.unwrap_or(None);
        if self.stopped.get() {
            return Ok(());
        }

        let seen = self.seen_host_login.replace(Some(host_login.clone()));
        let host_changed = seen.is_some_and(|seen| seen != host_login);

        if self.refused.borrow().as_ref() == Some(&host_login) {
            self.rewrite_last_grant().await;
            return Ok(());
        }
        // Refused before (a restart, or the host's own refresher): no provider post to learn it again.
        if self.refused.borrow().is_none() && !host_changed && (self.deps.account_needs_login)() {
            self.refused.replace(Some(host_login));
            let message = "This account's login has expired. Sign in to it again in Settings → Agent accounts.";
            self.set_status(BoxLentAccountStatus::NeedsLogin, Some(message));
            self.rewrite_last_grant().await;
            return Ok(());
        }

        let host_grant = host_login.as_deref().and_then(|login| grant_from_credentials(token_agent(self.deps.agent), login));
        // An unreadable file is one being rewritten: its last write brings another look.
        let host_differs = host_grant.is_some_and(|host| !self.holds(&host));
        let nothing_to_do = !self.box_stale.get()
            && self.refused.borrow().is_none()
            && self.state.borrow().status != BoxLentAccountStatus::RenewalFailing
            && !host_differs
            && !self.deps.tracker.stale(&self.deps.lend_id);
        if nothing_to_do {
            let unknown_expiry = self.grant.borrow().clone().filter(|grant| grant.expires_at.is_none());
            if let Some(grant) = unknown_expiry {
                if let Err(error) = self.write(grant).await {
                    if !self.stopped.get() {
                        self.ask_failed(&error, host_login).await;
                        // The retry has to write, though the broker answers with the same token.
                        self.box_stale.set(true);
                    }
                    return Ok(());
                }
                if self.stopped.get() {
                    return Ok(());
                }
            }
            self.succeeded();
            return Ok(());
        }

        let asked = async {
            // Before the broker: a login this could never replace must not cost a refresh.
            (self.deps.check_box_login)().await?;
            if self.stopped.get() {
                return Ok(None);
            }
            self.ask().await.map(Some)
        };
        let asked = asked.await;
        if self.stopped.get() {
            return Ok(());
        }
        let grant = match asked {
            Ok(Some(grant)) => grant,
            Ok(None) => return Ok(()),
            Err(error) => {
                self.ask_failed(&error, host_login).await;
                return Ok(());
            }
        };
        self.refused.replace(None);
        if self.box_stale.get() || !self.holds(&grant) {
            if let Err(error) = self.write(grant).await {
                if !self.stopped.get() {
                    self.ask_failed(&error, host_login).await;
                }
                return Ok(());
            }
            if self.stopped.get() {
                return Ok(());
            }
        } else {
            self.note(grant);
        }
        self.succeeded();
        Ok(())
    }

    /// Whether `grant`'s token is the one last written to the box.
    fn holds(&self, grant: &AgentTokenGrant) -> bool {
        self.grant.borrow().as_ref().is_some_and(|held| held.access_token == grant.access_token)
    }

    fn succeeded(&self) {
        self.failures.set(0);
        self.set_status(BoxLentAccountStatus::Active, None);
        self.arm();
    }

    async fn ask(&self) -> Result<AgentTokenGrant> {
        let attempt = AbortController::new();
        self.attempt.replace(Some(attempt.clone()));
        let signal = attempt.signal();
        let limit = set_timeout(LEND_TOKEN_WAIT_MS, move || attempt.abort()).unref();
        let request = LentTokenRequest {
            box_id: self.deps.box_id.clone(),
            agent: token_agent(self.deps.agent),
            account_id: self.deps.account_id.clone(),
            min_valid_seconds: Some(BOX_TOKEN_MIN_VALID_SECONDS as f64),
        };
        let answer = self.deps.broker.get_lent_token(request, signal).await;
        limit.clear();
        self.attempt.replace(None);
        answer
    }

    async fn write(&self, grant: AgentTokenGrant) -> Result<()> {
        let this = self.this.clone();
        let wanted = Rc::new(move || this.upgrade().is_some_and(|this| !this.stopped.get()));
        (self.deps.write_login)(grant.clone(), wanted).await?;
        if self.stopped.get() {
            return Ok(());
        }
        self.note(grant);
        self.box_stale.set(false);
        Ok(())
    }

    fn note(&self, grant: AgentTokenGrant) {
        let expires_at = grant.expires_at;
        self.grant.replace(Some(grant));
        self.deps.tracker.note(&self.deps.lend_id, expires_at);
        self.set_state(LendKeeperState { token_expires_at: expires_at, ..self.current() });
    }

    async fn ask_failed(&self, error: &Error, host_login: Option<String>) {
        let (box_id, account_id) = (&self.deps.box_id, &self.deps.account_id);
        if error_code(error) == "LEND_APPDIR_IN_USE" {
            (self.deps.warn)(&format!("Box {box_id}: a real login is at the lent login's path of account {account_id}; it is left alone"));
            self.set_status(BoxLentAccountStatus::RenewalFailing, Some(error.message()));
            return;
        }
        let token_error = error.downcast_ref::<AgentTokenError>();
        if let Some(refusal) = token_error.filter(|refusal| refusal.code == AgentTokenErrorCode::NeedsReauth) {
            self.refused.replace(Some(host_login));
            self.set_status(BoxLentAccountStatus::NeedsLogin, Some(&refusal.message));
            self.rewrite_last_grant().await;
            return;
        }
        if !(self.deps.connected)() {
            self.box_stale.set(true);
            self.set_status(BoxLentAccountStatus::WaitingForVm, None);
            return;
        }
        (self.deps.warn)(&format!("Box {box_id}: could not renew the lent login of account {account_id} ({})", error_code(error)));
        self.rewrite_last_grant().await;
        if self.stopped.get() {
            return;
        }
        let message = token_error.map_or("Could not renew this login yet.", |refusal| refusal.message.as_str());
        self.set_status(BoxLentAccountStatus::RenewalFailing, Some(message));
        self.retry_later();
    }

    /// The box came back while no new token can be had: it gets the last one, which needs nobody's refresh token.
    async fn rewrite_last_grant(&self) {
        let grant = self.grant.borrow().clone();
        let Some(grant) = grant.filter(|_| self.box_stale.get() && (self.deps.connected)()) else { return };
        if let Err(error) = self.write(grant).await {
            let (box_id, account_id) = (&self.deps.box_id, &self.deps.account_id);
            (self.deps.warn)(&format!("Box {box_id}: could not write the lent login of account {account_id} ({})", error_code(&error)));
        }
    }

    fn arm(&self) {
        if self.stopped.get() {
            return;
        }
        // An unknown expiry: back before the hour the file claims runs out. One days away: still looks at
        // the host's login now and then.
        let delay = match self.deps.tracker.ms_until_stale(&self.deps.lend_id) {
            None => BOX_TOKEN_RESTART_MARGIN_MS,
            Some(until) => if until < 0 { BOX_TOKEN_RENEW_RETRY_MS } else { until.saturating_add(1) }.min(BOX_TOKEN_RENEW_MAX_DELAY_MS),
        };
        self.set_timer(delay);
    }

    fn retry_later(&self) {
        // Past a few doublings the maximum holds anyway.
        self.set_timer((BOX_TOKEN_RENEW_RETRY_MS << self.failures.get().min(8)).min(LEND_RETRY_MAX_MS));
        self.failures.set(self.failures.get().saturating_add(1));
    }

    fn set_timer(&self, delay: i64) {
        self.clear_timer();
        let this = self.this.clone();
        let timer = set_timeout(delay, move || {
            if let Some(this) = this.upgrade() {
                this.timer.replace(None);
                this.look();
            }
        });
        self.timer.replace(Some(timer.unref()));
    }

    fn clear_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }

    fn set_status(&self, status: BoxLentAccountStatus, status_message: Option<&str>) {
        self.set_state(LendKeeperState { status, status_message: status_message.map(str::to_owned), ..self.current() });
    }

    fn set_state(&self, next: LendKeeperState) {
        let previous = self.state.replace(next.clone());
        if previous != next {
            (self.deps.on_state_change)(&next, &previous);
        }
    }
}
