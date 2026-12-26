//! Port of apps/daemon/src/knowledge/linking/workers.ts
//!
//! Knowledge Graph linking: the worker chats that answer myKG's inbox (spec "Indexing on the subscription").
//!
//! Every LLM call myKG needs is answered inside an ordinary Orquester agent chat running the real Claude Code CLI on one of the user's accounts: never a proxy,
//! a gateway or a raw completion. The pool runs up to `concurrency` of them for one linking run:
//!
//! - it starts a chat only when the inbox has a task no running chat will pick up (`InboxBroker::demand`), so an empty inbox costs nothing;
//! - each chat loops through the two worker tools inside ONE turn and ends it when the broker says `done` (its budget, or the run ended); the pool then closes it
//!   and starts a fresh one while tasks remain: the cost per task stays flat;
//! - a chat that hits a usage limit (or a refused sign-in) cools its account down through the workflow Agent block's failover (`workflows/agent/failover.rs`) and
//!   the next start picks another account; when no account is left the pool pauses until the earliest reset (`resumes_at`) and says so;
//! - a chat that ends or fails has its lease released, so another chat answers its task;
//! - repeated failures to start or run a chat (no task answered, or a task given up on: the chat ended its turn holding it, or kept giving answers that do not
//!   parse) stop the pool with an error, so a task no chat can answer never starts chat after chat.
//!
//! The chats themselves are behind [`WorkerSessionPort`] (`daemon_workers.rs`: the daemon's own session create, the same way the Agent block creates its chats);
//! tests use a fake. TS's type parameter (the port's own candidate type) is [`WorkerCandidate::agent`] here.
use super::inbox::{InboxBroker, KnowledgeLinkingLogger};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgePauseReason, KnowledgeTokenCount};
use orq_config_3::config_pkg::{AccountCooldownReason, KnowledgeWorkerRecord, KnowledgeWorkerRecordState};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use orq_workflows_agent_1::workflows::agent::failover::{AgentCandidate, FailoverMemory, empty_memory};
use rt::abort::{AbortController, AbortSignal};
use rt::events::Subscription;
use rt::{Deferred, ErrorClass, Promise, Result, date};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The account (and model) one worker chat runs on. Opaque to the pool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerCandidate {
    pub account_id: String,
    pub account_label: Option<String>,
    pub model: String,
    /// What the daemon's port chose it from (TS `DaemonWorkerCandidate.agent`); `None` from another port.
    pub agent: Option<AgentCandidate>,
}

rt::string_enum! {
    /// Why no account can run a worker chat now.
    pub enum WorkerPauseReason { UsageLimit = "usage-limit", NoAccount = "no-account" }
}
impl From<WorkerPauseReason> for KnowledgePauseReason {
    fn from(reason: WorkerPauseReason) -> Self {
        match reason {
            WorkerPauseReason::UsageLimit => KnowledgePauseReason::UsageLimit,
            WorkerPauseReason::NoAccount => KnowledgePauseReason::NoAccount,
        }
    }
}

/// No account for the next chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerPause {
    pub reason: WorkerPauseReason,
    /// The earliest reset, when known.
    pub resumes_at: Option<String>,
    pub message: String,
}

/// What [`WorkerSessionPort::pick`] answers.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerPick {
    Chosen(WorkerCandidate),
    None(WorkerPause),
}

/// The account ran out (`UsageLimit`), or its sign-in was refused (`Auth`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerLimit {
    pub reason: AccountCooldownReason,
    pub resets_at: Option<String>,
    pub message: String,
}

/// How a chat's work ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerOutcome {
    /// The chat's turn ended normally (the broker told it `done`).
    Done,
    /// Fail over to another account.
    Limit(WorkerLimit),
    Failed { message: String },
    Closed,
    Cancelled,
}

/// Returned by `start` when no account can help (e.g. the indexer profile cannot be prepared).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerStartError {
    pub message: String,
    /// Every start would fail the same way: the pool stops with this error.
    pub fatal: bool,
}
impl WorkerStartError {
    /// `new WorkerStartError(message, fatal)`.
    pub fn new(message: impl Into<String>, fatal: bool) -> Self {
        Self { message: message.into(), fatal }
    }
}
impl ErrorClass for WorkerStartError {
    fn name(&self) -> Cow<'static, str> {
        "WorkerStartError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("fatal".to_owned(), self.fatal.into())])
    }
}

/// The worker chats. `memory` is the run's failover memory, shared by its chats: never hold a borrow of it across an await.
#[async_trait(?Send)]
pub trait WorkerSessionPort {
    /// The account to start the next chat on (failover-aware). `busy`: this pool's chats running or starting, by account id, so the chats spread over the
    /// accounts.
    async fn pick(&self, memory: &RefCell<FailoverMemory>, busy: &IndexMap<String, i64>) -> Result<WorkerPick>;
    /// Creates the chat and sends its first turn; its session id. Fails with a [`WorkerStartError`].
    async fn start(&self, candidate: &WorkerCandidate, run_id: &str, memory: &RefCell<FailoverMemory>) -> Result<String>;
    /// Until the chat's work ends (or `signal` aborts: `Cancelled`).
    async fn watch(&self, session_id: &str, signal: AbortSignal) -> Result<WorkerOutcome>;
    /// Cools the candidate's account down after a limit (shared with the workflows).
    async fn cool_down(&self, candidate: &WorkerCandidate, memory: &RefCell<FailoverMemory>, outcome: &WorkerLimit) -> Result<()>;
    /// Tokens the chat's turns used (provider-reported; 0 when unknown). Read it BEFORE `stop`: closing the tab deletes the chat and its usage; and AFTER
    /// `interrupt`: a running turn reports its usage when it ends.
    async fn usage(&self, session_id: &str) -> Result<KnowledgeTokenCount>;
    /// Interrupts the chat's turn and resolves once it ended (through the chat's own events, never a fixed wait; bounded), so its usage is recorded.
    async fn interrupt(&self, session_id: &str);
    /// Ends the chat: interrupts its turn when asked, then closes (deletes) the tab.
    async fn stop(&self, session_id: &str, interrupt: bool);
    /// A chat from before a restart still has a turn running (it may ask for work again).
    async fn is_running(&self, session_id: &str) -> Result<bool>;
}

/// What a pool tells its run.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerPoolEvent {
    Worker { record: KnowledgeWorkerRecord },
    Tokens { session_id: String, tokens: KnowledgeTokenCount },
    Paused(WorkerPause),
    Resumed,
    Error { message: String },
}

/// Options of [`WorkerPool::new`].
#[derive(Clone)]
pub struct WorkerPoolOptions {
    pub port: Rc<dyn WorkerSessionPort>,
    pub broker: Rc<InboxBroker>,
    pub run_id: String,
    pub concurrency: i64,
    pub clock: Rc<dyn Clock>,
    pub on_event: Rc<dyn Fn(WorkerPoolEvent)>,
    /// Wait before trying again with no account and no known reset (5 min).
    pub retry_ms: Option<i64>,
    /// Chats in a row that ended or failed without answering a task before the pool gives up (3).
    pub max_consecutive_failures: Option<i64>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
}

const DEFAULT_RETRY_MS: i64 = 5 * 60_000;
const START_RETRY_MS: i64 = 5_000;

struct Worker {
    record: KnowledgeWorkerRecord,
    /// `None` for an adopted chat.
    candidate: Option<WorkerCandidate>,
    abort: AbortController,
}

/// The worker chats of one run; see the module header.
pub struct WorkerPool {
    options: WorkerPoolOptions,
    workers: RefCell<IndexMap<String, Rc<Worker>>>,
    memory: RefCell<FailoverMemory>,
    starting: Cell<usize>,
    /// Chats picked and not yet started, by account id (they count as busy for the next pick).
    starting_on: RefCell<IndexMap<String, i64>>,
    pick_turn: RefCell<Promise<()>>,
    concurrency: Cell<i64>,
    stopped: Cell<bool>,
    failed: Cell<bool>,
    failures: Cell<i64>,
    /// The end of the pause.
    paused: RefCell<Option<ClockTimer>>,
    retry: RefCell<Option<ClockTimer>>,
    idle_waiters: RefCell<Vec<(u64, Rc<dyn Fn()>)>>,
    next_waiter: Cell<u64>,
    broker_listeners: RefCell<Vec<Subscription>>,
}
impl WorkerPool {
    /// Follows the broker's events from now on; `reconcile` starts the first chats.
    pub fn new(options: WorkerPoolOptions) -> Rc<Self> {
        let pool = Rc::new(Self {
            concurrency: Cell::new(options.concurrency),
            options,
            workers: RefCell::default(),
            memory: RefCell::new(empty_memory()),
            starting: Cell::new(0),
            starting_on: RefCell::default(),
            pick_turn: RefCell::new(Promise::resolved(())),
            stopped: Cell::new(false),
            failed: Cell::new(false),
            failures: Cell::new(0),
            paused: RefCell::default(),
            retry: RefCell::default(),
            idle_waiters: RefCell::default(),
            next_waiter: Cell::new(0),
            broker_listeners: RefCell::default(),
        });
        let events = &pool.options.broker.events;
        let on_change = {
            let pool = Rc::downgrade(&pool);
            events.change.on(move |()| {
                if let Some(pool) = pool.upgrade() {
                    pool.reconcile();
                }
            })
        };
        // Any accepted answer proves the setup works: the streak of chats that ended without one restarts.
        let on_answered = {
            let pool = Rc::downgrade(&pool);
            events.answered.on(move |_| {
                if let Some(pool) = pool.upgrade() {
                    pool.failures.set(0);
                }
            })
        };
        pool.broker_listeners.replace(vec![on_change, on_answered]);
        pool
    }

    /// Picks one chat's account at a time, each reserving it before the next pick looks, so a burst of starts spreads over the accounts instead of every
    /// pick seeing the same load.
    fn pick_in_turn(self: &Rc<Self>) -> Promise<Result<WorkerPick>> {
        let before = self.pick_turn.borrow().clone();
        let this = self.clone();
        let pick = rt::spawn(async move {
            before.await;
            // `.then`: never on the caller's stack, so `reconcile` ends before the first chat starts.
            rt::promise::after_microtasks(1).await;
            let busy = this.busy_accounts();
            let picked = this.options.port.pick(&this.memory, &busy).await?;
            if let WorkerPick::Chosen(candidate) = &picked {
                this.reserve(&candidate.account_id, 1);
            }
            Ok(picked)
        });
        let turn = {
            let pick = pick.clone();
            rt::spawn(async move { drop(pick.await) })
        };
        self.pick_turn.replace(turn);
        pick
    }

    fn reserve(&self, account_id: &str, delta: i64) {
        let mut starting_on = self.starting_on.borrow_mut();
        let count = starting_on.get(account_id).copied().unwrap_or(0) + delta;
        if count > 0 {
            starting_on.insert(account_id.to_owned(), count);
        } else {
            starting_on.shift_remove(account_id);
        }
    }

    /// This pool's chats running or starting, by account id.
    fn busy_accounts(&self) -> IndexMap<String, i64> {
        let mut busy = self.starting_on.borrow().clone();
        for worker in self.workers.borrow().values() {
            *busy.entry(worker.record.account_id.clone()).or_insert(0) += 1;
        }
        busy
    }

    /// Worker chats running or starting.
    pub fn size(&self) -> usize {
        self.workers.borrow().len() + self.starting.get()
    }
    pub fn is_paused(&self) -> bool {
        self.paused.borrow().is_some()
    }
    pub fn set_concurrency(self: &Rc<Self>, concurrency: i64) {
        self.concurrency.set(concurrency);
        self.reconcile();
    }

    /// Chats a previous daemon process started for this run: watched again when still working, else closed.
    pub async fn adopt(self: &Rc<Self>, records: &[KnowledgeWorkerRecord]) {
        for record in records {
            let session_id = &record.session_id;
            if record.run_id != self.options.run_id
                || record.state != KnowledgeWorkerRecordState::Running
                || self.workers.borrow().contains_key(session_id)
            {
                continue;
            }
            let running = self.options.port.is_running(session_id).await.unwrap_or(false);
            if !running || self.stopped.get() {
                // Its tokens were never counted (the previous daemon left it running): read them before the tab goes.
                let tokens = self.end_chat(session_id, false).await;
                self.emit_tokens(session_id, tokens);
                self.emit_worker(KnowledgeWorkerRecord {
                    state: KnowledgeWorkerRecordState::Done,
                    finished_at: Some(self.now()),
                    ..record.clone()
                });
                continue;
            }
            self.options.broker.register(session_id);
            let worker = Rc::new(Worker { record: record.clone(), candidate: None, abort: AbortController::new() });
            self.workers.borrow_mut().insert(session_id.clone(), worker.clone());
            rt::spawn(self.clone().watch_worker(worker)).detach();
        }
        self.reconcile();
    }

    /// Starts chats while tasks wait for one (see the module header).
    pub fn reconcile(self: &Rc<Self>) {
        let broker = &self.options.broker;
        let waits = self.is_paused() || self.retry.borrow().is_some();
        if self.stopped.get() || self.failed.get() || waits || broker.is_finished() {
            return;
        }
        let counts = broker.counts();
        let ids: Vec<String> = self.workers.borrow().keys().cloned().collect();
        let unengaged = self.starting.get() + ids.iter().filter(|id| !broker.engaged(id)).count();
        let wanted = counts.pending - counts.waiting - unengaged as i64;
        let room = self.concurrency.get() - self.size() as i64;
        for _ in 0..wanted.min(room) {
            rt::spawn(self.clone().start_one()).detach();
        }
    }

    /// The run ended: resolves once no chat runs or starts, or after `timeout_ms` (then the rest are stopped). Either way the pool is done: no pause or retry
    /// timer, nor its broker listener, outlives it.
    pub fn settle(self: &Rc<Self>, timeout_ms: i64) -> Promise<()> {
        if self.size() == 0 {
            self.quiesce();
            return Promise::resolved(());
        }
        let settled = Deferred::new();
        let id = self.next_waiter.replace(self.next_waiter.get() + 1);
        let timer = {
            let (this, settled) = (self.clone(), settled.clone());
            let timed_out = move || {
                this.idle_waiters.borrow_mut().retain(|(waiter, _)| *waiter != id);
                let stopping = this.stop();
                rt::spawn(async move {
                    stopping.await;
                    settled.resolve(());
                })
                .detach();
            };
            self.options.clock.set_timeout(Box::new(timed_out), timeout_ms)
        };
        let done = {
            let (this, settled) = (Rc::downgrade(self), settled.clone());
            move || {
                timer.cancel();
                if let Some(this) = this.upgrade() {
                    this.quiesce();
                }
                settled.resolve(());
            }
        };
        self.idle_waiters.borrow_mut().push((id, Rc::new(done)));
        settled.promise()
    }

    /// Ends every chat (interrupted, closed) and starts no more. It runs whether or not the promise is awaited.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        self.quiesce();
        let workers: Vec<Rc<Worker>> = self.workers.borrow().values().cloned().collect();
        let end = |worker: Rc<Worker>| {
            let this = self.clone();
            rt::spawn(async move {
                let session_id = &worker.record.session_id;
                worker.abort.abort();
                // Stopped under it: the chat did not give up on its task.
                this.options.broker.release(session_id, false);
                let tokens = this.end_chat(session_id, true).await;
                this.finish_worker(&worker, KnowledgeWorkerRecordState::Done, tokens);
            })
        };
        let ending: Vec<Promise<()>> = workers.into_iter().map(end).collect();
        rt::spawn(async move {
            for ended in ending {
                ended.await;
            }
        })
    }

    /// The daemon is stopping: stop watching and starting, but leave the chats alone: they live in the agent host, and the next start adopts them (`adopt`).
    pub fn detach(&self) {
        self.quiesce();
        let workers: Vec<Rc<Worker>> = self.workers.borrow().values().cloned().collect();
        for worker in workers {
            worker.abort.abort();
        }
        self.workers.borrow_mut().clear();
        self.check_idle();
    }

    // Internals

    /// Starts nothing any more: the broker listener and the pause and retry timers go.
    fn quiesce(&self) {
        self.stopped.set(true);
        for listener in self.broker_listeners.take() {
            listener.off();
        }
        if let Some(until) = self.paused.take() {
            until.cancel();
        }
        if let Some(retry) = self.retry.take() {
            retry.cancel();
        }
    }

    fn now(&self) -> String {
        self.options.clock.now().to_iso_string().unwrap_or_default()
    }

    /// Ends a chat and answers the tokens it used: its turn interrupted and ended first (when asked: a turn reports its usage when it ends), then its usage
    /// read (closing deletes it), then the tab closed.
    async fn end_chat(&self, session_id: &str, interrupt: bool) -> KnowledgeTokenCount {
        let port = &self.options.port;
        if interrupt {
            port.interrupt(session_id).await;
        }
        let tokens = port.usage(session_id).await.unwrap_or_default();
        port.stop(session_id, false).await;
        tokens
    }

    async fn start_one(self: Rc<Self>) {
        self.starting.set(self.starting.get() + 1);
        let started = match self.try_start().await {
            Ok(started) => started,
            Err(error) => {
                self.start_failed(&error);
                None
            }
        };
        self.starting.set(self.starting.get() - 1);
        let Some((session_id, candidate)) = started else {
            self.check_idle();
            return;
        };
        if self.stopped.get() {
            let tokens = self.end_chat(&session_id, true).await;
            self.emit_tokens(&session_id, tokens);
            return;
        }
        self.options.broker.register(&session_id);
        let record = KnowledgeWorkerRecord {
            session_id: session_id.clone(),
            account_id: candidate.account_id.clone(),
            run_id: self.options.run_id.clone(),
            state: KnowledgeWorkerRecordState::Running,
            tasks: 0,
            started_at: self.now(),
            finished_at: None,
            extra: Map::new(),
        };
        let worker = Rc::new(Worker { record, candidate: Some(candidate), abort: AbortController::new() });
        self.workers.borrow_mut().insert(session_id, worker.clone());
        self.emit_worker(worker.record.clone());
        rt::spawn(self.clone().watch_worker(worker)).detach();
    }

    /// The new chat and its account; `None` when no account can run one now (the pool pauses) or the pool stopped meanwhile.
    async fn try_start(self: &Rc<Self>) -> Result<Option<(String, WorkerCandidate)>> {
        let candidate = match self.pick_in_turn().await? {
            WorkerPick::None(pause) => {
                self.pause(pause);
                return Ok(None);
            }
            WorkerPick::Chosen(candidate) => candidate,
        };
        let started = if self.stopped.get() {
            Ok(None)
        } else {
            self.options.port.start(&candidate, &self.options.run_id, &self.memory).await.map(Some)
        };
        self.reserve(&candidate.account_id, -1);
        Ok(started?.map(|session_id| (session_id, candidate)))
    }

    fn start_failed(self: &Rc<Self>, error: &rt::Error) {
        let message = error.message();
        if let Some(logger) = &self.options.logger {
            logger.warn("knowledge workers: a worker chat could not be started", json!({ "message": message }));
        }
        if error.downcast_ref::<WorkerStartError>().is_some_and(|error| error.fatal) {
            self.fail(message.to_owned());
            return;
        }
        self.failures.set(self.failures.get() + 1);
        if self.failures.get() >= self.max_failures() {
            self.fail(format!("Worker chats could not be started: {message}"));
            return;
        }
        self.schedule_retry(START_RETRY_MS);
    }

    async fn watch_worker(self: Rc<Self>, worker: Rc<Worker>) {
        let WorkerPoolOptions { port, broker, .. } = &self.options;
        let session_id = &worker.record.session_id;
        let outcome = match port.watch(session_id, worker.abort.signal()).await {
            Ok(outcome) => outcome,
            Err(error) => WorkerOutcome::Failed { message: error.message().to_owned() },
        };
        // `stop` ends it.
        if outcome == WorkerOutcome::Cancelled || !self.workers.borrow().contains_key(session_id) {
            return;
        }
        let limited = matches!(outcome, WorkerOutcome::Limit(_));
        // A usage limit is the account's doing, not the task's.
        broker.release(session_id, !limited);
        let answered = broker.tasks_of(session_id) > 0;
        // A usage limit is the account's doing (failover handles it), not the task's.
        let gave_up = !limited && broker.gave_up(session_id);
        if let (WorkerOutcome::Limit(limit), Some(candidate)) = (&outcome, &worker.candidate) {
            let _ = port.cool_down(candidate, &self.memory, limit).await;
        }
        // Usage before `port.stop` (it deletes the chat, and its turns' usage with it), and after the turn ended (a turn still running reports its usage when
        // it ends).
        let tokens = self.end_chat(session_id, outcome != WorkerOutcome::Done).await;
        // A chat that answered something proves the setup works; one that failed without doing so, or gave up on its task, counts.
        if gave_up {
            self.failures.set(self.failures.get() + 1);
        } else if answered {
            self.failures.set(0);
        } else if matches!(outcome, WorkerOutcome::Failed { .. } | WorkerOutcome::Closed) {
            self.failures.set(self.failures.get() + 1);
        }
        let ended_well = limited || outcome == WorkerOutcome::Done;
        self.finish_worker(&worker, if ended_well { KnowledgeWorkerRecordState::Done } else { KnowledgeWorkerRecordState::Failed }, tokens);
        if self.failures.get() >= self.max_failures() {
            self.fail(match outcome {
                WorkerOutcome::Failed { message } => format!("Worker chats keep failing: {message}"),
                _ if gave_up => "Worker chats keep ending without answering their task.".to_owned(),
                _ => "Worker chats keep ending without answering a task.".to_owned(),
            });
            return;
        }
        self.reconcile();
    }

    /// `tokens`: the chat's, read BEFORE `port.stop` (which deletes the chat). A chat another path already finished is not counted twice.
    fn finish_worker(&self, worker: &Worker, state: KnowledgeWorkerRecordState, tokens: KnowledgeTokenCount) {
        let session_id = &worker.record.session_id;
        if self.workers.borrow_mut().shift_remove(session_id).is_none() {
            return;
        }
        self.emit_tokens(session_id, tokens);
        self.emit_worker(KnowledgeWorkerRecord {
            state,
            tasks: self.options.broker.tasks_of(session_id),
            finished_at: Some(self.now()),
            ..worker.record.clone()
        });
        self.check_idle();
    }

    fn emit(&self, event: WorkerPoolEvent) {
        (self.options.on_event)(event);
    }

    fn emit_tokens(&self, session_id: &str, tokens: KnowledgeTokenCount) {
        if tokens.r#in > 0 || tokens.out > 0 {
            self.emit(WorkerPoolEvent::Tokens { session_id: session_id.to_owned(), tokens });
        }
    }

    fn emit_worker(&self, record: KnowledgeWorkerRecord) {
        self.emit(WorkerPoolEvent::Worker { record });
    }

    fn pause(self: &Rc<Self>, pause: WorkerPause) {
        if self.is_paused() || self.stopped.get() {
            return;
        }
        let resumes_ms = pause.resumes_at.as_deref().filter(|at| !at.is_empty()).and_then(date::parse_ms);
        let wait = match resumes_ms {
            Some(resumes_ms) => (resumes_ms - self.options.clock.now().get_time() as i64).max(1_000),
            None => self.options.retry_ms.unwrap_or(DEFAULT_RETRY_MS),
        };
        let this = self.clone();
        let resume = move || {
            this.paused.replace(None);
            this.emit(WorkerPoolEvent::Resumed);
            this.reconcile();
        };
        let until = self.options.clock.set_timeout(Box::new(resume), wait);
        self.paused.replace(Some(until));
        self.emit(WorkerPoolEvent::Paused(pause));
    }

    fn schedule_retry(self: &Rc<Self>, ms: i64) {
        if self.retry.borrow().is_some() || self.stopped.get() {
            return;
        }
        let this = self.clone();
        let retry = move || {
            this.retry.replace(None);
            this.reconcile();
        };
        let timer = self.options.clock.set_timeout(Box::new(retry), ms);
        self.retry.replace(Some(timer));
    }

    fn fail(&self, message: String) {
        if self.failed.replace(true) {
            return;
        }
        self.emit(WorkerPoolEvent::Error { message });
    }

    fn max_failures(&self) -> i64 {
        self.options.max_consecutive_failures.unwrap_or(3)
    }

    fn check_idle(&self) {
        if self.size() != 0 {
            return;
        }
        for (_, wake) in self.idle_waiters.take() {
            wake();
        }
    }
}

#[cfg(test)]
#[path = "workers_test.rs"]
mod workers_test;
