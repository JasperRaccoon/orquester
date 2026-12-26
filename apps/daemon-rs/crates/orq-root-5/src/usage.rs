//! Port of apps/daemon/src/usage.ts
use orq_api_5::api_pkg::{AgentUsage, UsageResponse};
use orq_config_3::config_pkg::UsagePrefs;
use rt::events::Emitter;
use rt::time::Timer;
use rt::{Deferred, LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Reads one agent's usage; `None` when it is not logged in.
pub type UsageReader = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<AgentUsage>>>>;

/// What [`UsageService::new`] takes. A reader that fails counts as `None`, failing preferences as the defaults.
#[derive(Clone)]
pub struct UsageServiceDeps {
    /// The Claude agent (possibly stale), or `None` when not logged in.
    pub fetch_claude: UsageReader,
    /// The Codex agent, or `None` when not logged in or in API-key mode.
    pub read_codex: UsageReader,
    /// The Grok agent, or `None` when no xai/grok credential exists.
    pub read_grok: Option<UsageReader>,
    pub get_prefs: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<UsagePrefs>>>,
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
            first_reading: Deferred::new(),
        })
    }

    /// Resolves once the first reading after [`Self::start`] is held (or `timeout_ms` passed): what reads usage synchronously at boot, a
    /// workflow's account selection, waits for it rather than reading an empty snapshot as "usage unknown" for every account.
    pub async fn when_first_reading(&self, timeout_ms: i64) {
        todo!()
    }

    /// Reads every enabled agent, one after another, and emits `changed` when the reading differs.
    pub async fn recompute(&self) {
        todo!()
    }

    /// The last reading; a new one with `force`.
    pub async fn snapshot(&self, force: bool) -> UsageResponse {
        todo!()
    }

    /// Reads now, then every five minutes after a reading ended.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }

    /// Ends the polling.
    pub fn stop(&self) {
        todo!()
    }
}
