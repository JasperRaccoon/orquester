//! Port of apps/daemon/src/usage.ts
use orq_api_5::api_pkg::{AgentUsage, UsageResponse};
use orq_config_3::config_pkg::{UsagePrefs, usage_agent_enabled};
use rt::events::Emitter;
use rt::time::{Timer, set_timeout, timeout};
use rt::{Deferred, LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Reads one agent's usage; `None` when it is not logged in.
pub type UsageReader = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<AgentUsage>>>>;

/// What [`UsageService::new`] takes. A reader that fails counts as `None`.
#[derive(Clone)]
pub struct UsageServiceDeps {
    /// The Claude agent (possibly stale), or `None` when not logged in.
    pub fetch_claude: UsageReader,
    /// The Codex agent, or `None` when not logged in or in API-key mode.
    pub read_codex: UsageReader,
    /// The Grok agent, or `None` when no xai/grok credential exists.
    pub read_grok: Option<UsageReader>,
    pub get_prefs: Rc<dyn Fn() -> LocalBoxFuture<'static, UsagePrefs>>,
}

/// The events of [`UsageService::events`].
#[derive(Clone, Default)]
pub struct UsageEvents {
    /// "changed": a reading whose agents differ from the last one's.
    pub changed: Emitter<UsageResponse>,
}

/// The agents' usage, read every five minutes and on demand.
pub struct UsageService {
    pub events: UsageEvents,
    deps: UsageServiceDeps,
    cache: RefCell<UsageResponse>,
    /// The JSON of the last reading's agents.
    hash: RefCell<String>,
    timer: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
    /// The last reading started; settled once it ended.
    running: RefCell<Option<Promise<()>>>,
    /// The reading that follows the running one.
    queued: RefCell<Option<Promise<()>>>,
    first_reading: Deferred<()>,
}
impl UsageService {
    pub fn new(deps: UsageServiceDeps) -> Rc<Self> {
        Rc::new(Self {
            events: UsageEvents::default(),
            deps,
            cache: RefCell::default(),
            hash: RefCell::default(),
            timer: RefCell::default(),
            stopped: Cell::new(false),
            running: RefCell::default(),
            queued: RefCell::default(),
            first_reading: Deferred::new(),
        })
    }

    /// Resolves once the first reading after [`Self::start`] is held (or `timeout_ms` passed): what reads usage synchronously at boot, a
    /// workflow's account selection, waits for it rather than reading an empty snapshot as "usage unknown" for every account.
    pub async fn when_first_reading(&self, timeout_ms: i64) {
        timeout(timeout_ms, self.first_reading.promise()).await;
    }

    /// Reads every enabled agent. Starts now; one reading at a time: asked for while one runs, a fresh one follows it, shared by all who
    /// asked.
    pub fn recompute(self: &Rc<Self>) -> Promise<()> {
        let this = self.clone();
        let running = self.running.borrow().clone().filter(|running| !running.is_settled());
        let Some(running) = running else {
            let run = rt::spawn(async move { this.read().await });
            self.running.replace(Some(run.clone()));
            return run;
        };
        if let Some(queued) = self.queued.borrow().as_ref() {
            return queued.clone();
        }
        let next = rt::spawn(async move {
            running.await;
            this.queued.take();
            this.recompute().await;
        });
        self.queued.replace(Some(next.clone()));
        next
    }

    /// One agent after another; emits `changed` when the reading differs.
    async fn read(&self) {
        let prefs = (self.deps.get_prefs)().await;
        let mut agents: Vec<AgentUsage> = Vec::new();
        if usage_agent_enabled(&prefs, "claude") {
            agents.extend((self.deps.fetch_claude)().await.ok().flatten());
        }
        if usage_agent_enabled(&prefs, "codex") {
            agents.extend((self.deps.read_codex)().await.ok().flatten());
        }
        if let Some(read_grok) = self.deps.read_grok.as_ref().filter(|_| usage_agent_enabled(&prefs, "grok")) {
            agents.extend(read_grok().await.ok().flatten());
        }
        let hash = rt::json::stringify(&agents); // dedupe on the agents payload
        let reading = UsageResponse { agents };
        self.cache.replace(reading.clone());
        if self.hash.replace(hash.clone()) != hash {
            self.events.changed.emit(&reading);
        }
    }

    /// The last reading; a new one with `force`.
    pub async fn snapshot(self: &Rc<Self>, force: bool) -> UsageResponse {
        if force {
            self.recompute().await;
        }
        self.cache.borrow().clone()
    }

    /// Reads now, then every five minutes after a reading ended.
    pub fn start(self: &Rc<Self>) {
        self.stopped.set(false);
        rt::spawn(self.clone().tick()).detach();
    }

    async fn tick(self: Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        self.recompute().await;
        self.first_reading.resolve(());
        if self.stopped.get() {
            return;
        }
        let this = self.clone();
        self.timer.replace(Some(set_timeout(300_000, move || rt::spawn(this.tick()).detach())));
    }

    /// Ends the polling.
    pub fn stop(&self) {
        self.stopped.set(true);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }
}

#[cfg(test)]
#[path = "usage_check_test.rs"]
mod usage_check_test;
#[cfg(test)]
#[path = "usage_first_reading_test.rs"]
mod usage_first_reading_test;
