//! Port of apps/daemon/src/secrets/runs.ts
//!
//! Secrets management, runs: a command started for an agent with secrets in its environment, on the Orquester host or on one of the owner's paired
//! machines, followed in the background.
//!
//! - **What the command gets.** Each secret as an environment variable of its own name, beside the run's plain variables
//!   (`secret_run_env_name_problem` keeps out the ones that change which code runs; a run without a card may set only the names its allowed command
//!   lists). Never an argument, a file or a generated script: on a machine the values travel inside the exec request over the box link
//!   (`BoxConnection::exec` `env`), as box_exec's environment does. A host run starts bash without profile or rc files.
//! - **What comes back.** The last `SECRET_RUN_OUTPUT_TAIL_BYTES` of stdout and stderr, kept raw in memory and masked on every read: each value (and its
//!   trimmed form), whole or inside a longer base64 text, and its base64url, hex, URL and JSON spellings, reads `«secret:NAME»`; overlapping matches
//!   merge. A cut tail drops its first bytes (a value cut there would leave a suffix), and a running run holds back an end that could be the start of a
//!   value. Values are never logged, persisted or broadcast; a run's record lives in memory only.
//! - **Who sees a run.** Its own chat (and the owner).
//! - **How it ends.** Exit, `cancel` (SIGTERM, SIGKILL after a grace period), its time limit (the same), or `lost` when it cannot be followed. On the
//!   host a run is its own process group, and the whole group is stopped when the run ends, however it ends: nothing it started keeps the secrets. On a
//!   machine it is detached there: it survives a dropped link and is followed again from the last byte seen; a stop sent while the link is down is sent
//!   again when it is back, and every connect stops runs of an earlier daemon life (`srun_*` processes nobody follows).
use super::service::{ResolvedRunSecrets, SecretsError, SecretsLogger, SecretsService};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{SecretRunShape, SecretRunSummary};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_config_3::config_pkg::StoredSecret;
use orq_contracts_1::mcp::daemon_api_contract::SecretRunApproval;
use rt::abort::AbortSignal;
use rt::env::Env;
use rt::events::Subscription;
use rt::json::Value;
use rt::process::Signal;
use rt::stream::Bytes;
use rt::time::Timer;
use rt::{LocalBoxFuture, Result};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// How long a stopped run's processes get between SIGTERM and SIGKILL.
const KILL_GRACE_MS: i64 = 10_000;
/// How often a stopped host group is looked at until it is empty.
const GROUP_CHECK_MS: i64 = 250;
/// How long Orquester's stop waits for host runs to end on SIGTERM before SIGKILL.
const SHUTDOWN_GRACE_MS: i64 = 1_500;
/// Finished runs kept for reading, per daemon, oldest dropped first.
const FINISHED_RUNS_KEPT: usize = 200;
/// How long a finished run stays readable.
const FINISHED_RUN_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// A machine run whose link does not come back within this is `lost` (and stopped when it does come back).
const RECONNECT_GRACE_MS: i64 = 10 * 60 * 1000;
/// Where a run's output streams may keep emitting after the exit: wait this long for them to end.
const OUTPUT_DRAIN_MS: i64 = 2_000;
/// A machine that never reports a spawn is taken as started after this (the run then shows what happened).
const SPAWN_REPORT_MS: i64 = 15_000;
/// Every run id: `srun_` + 16 base64url characters. Machine processes with it are this feature's.
const RUN_ID_PREFIX: &str = "srun_";

/// [`SecretRunSummary::machine_name`] of a run on the host.
pub const HOST_TARGET_NAME: &str = "Orquester host";

/// What [`SecretRunsClock::set_timer`] answers, for `clear_timer`.
pub type SecretRunsTimer = Rc<dyn Any>;

/// The engine's time source: injected so tests drive deadlines without sleeping.
pub trait SecretRunsClock {
    fn now(&self) -> i64;
    fn set_timer(&self, run: Box<dyn FnOnce()>, ms: i64) -> SecretRunsTimer;
    /// A timer that ran, or was cleared before, is ignored.
    fn clear_timer(&self, timer: &SecretRunsTimer);
}

/// `Date.now` and an unref'd `setTimeout`.
struct SystemClock;
impl SecretRunsClock for SystemClock {
    fn now(&self) -> i64 {
        rt::time::now_ms()
    }
    fn set_timer(&self, run: Box<dyn FnOnce()>, ms: i64) -> SecretRunsTimer {
        Rc::new(rt::time::set_timeout(ms, run).unref())
    }
    fn clear_timer(&self, timer: &SecretRunsTimer) {
        if let Some(timer) = timer.downcast_ref::<Timer>() {
            timer.clear();
        }
    }
}

/// A machine a run may use now.
#[derive(Clone)]
pub struct SecretRunMachine {
    pub name: String,
    pub connection: Rc<dyn BoxConnection>,
}

/// A machine a run may use now, or why not (TS's `{ ok: false, status, code, message }`; `MACHINE_NOT_FOUND` or `MACHINE_UNAVAILABLE`).
pub type SecretRunMachineLookup = std::result::Result<SecretRunMachine, SecretsError>;

/// The owner's machines, as the engine uses them.
pub trait SecretRunMachinesPort {
    /// The machine as `thread_id`'s agent may use it for commands (visible, Commands on, paired and connected).
    fn for_run(&self, machine_id: &str, thread_id: Option<&str>) -> SecretRunMachineLookup;
    /// A machine's name for display (any machine the owner has), or `None`.
    fn name(&self, machine_id: &str) -> Option<String>;
}

/// The box links, for stopping machine processes no run follows any more.
pub trait SecretRunLinks {
    /// The connected links now.
    fn connected(&self) -> Vec<Rc<dyn BoxConnection>>;
    /// Called with each link when it connects. `off()` unsubscribes.
    fn on_connect(&self, listener: Rc<dyn Fn(Rc<dyn BoxConnection>)>) -> Subscription;
}

/// `Pick<SecretsService, …>`: what the engine asks of the store. [`SecretsService`] implements it.
#[async_trait(?Send)]
pub trait SecretRunSecrets {
    /// [`SecretsService::resolve_for_run`].
    async fn resolve_for_run(&self, names: &[String], project_path: Option<&str>) -> Result<ResolvedRunSecrets>;
    /// [`SecretsService::allows`].
    fn allows(&self, secrets: &[StoredSecret], run: &SecretRunShape) -> bool;
    /// [`SecretsService::remember_command`].
    async fn remember_command(&self, secret_ids: &[String], run: &SecretRunShape) -> bool;
    /// [`SecretsService::mark_used`].
    async fn mark_used(&self, secret_ids: &[String], run: &SecretRunShape);
    /// [`SecretsService::resolve_project_path`].
    async fn resolve_project_path(&self, value: &Value) -> Result<String>;
}
#[async_trait(?Send)]
impl SecretRunSecrets for SecretsService {
    async fn resolve_for_run(&self, names: &[String], project_path: Option<&str>) -> Result<ResolvedRunSecrets> {
        SecretsService::resolve_for_run(self, names, project_path).await
    }
    fn allows(&self, secrets: &[StoredSecret], run: &SecretRunShape) -> bool {
        SecretsService::allows(self, secrets, run)
    }
    async fn remember_command(&self, secret_ids: &[String], run: &SecretRunShape) -> bool {
        SecretsService::remember_command(self, secret_ids, run).await
    }
    async fn mark_used(&self, secret_ids: &[String], run: &SecretRunShape) {
        SecretsService::mark_used(self, secret_ids, run).await
    }
    async fn resolve_project_path(&self, value: &Value) -> Result<String> {
        SecretsService::resolve_project_path(self, value).await
    }
}

/// The host shell a run's command goes to.
#[derive(Clone)]
pub struct SecretRunHostShell {
    pub command: String,
    /// The shell's arguments for one command line.
    pub args: Rc<dyn Fn(&str) -> Vec<String>>,
}

/// What [`SecretRuns::new`] takes. `None` takes the default.
#[derive(Clone)]
pub struct SecretRunsDeps {
    pub secrets: Rc<dyn SecretRunSecrets>,
    pub machines: Rc<dyn Fn() -> Option<Rc<dyn SecretRunMachinesPort>>>,
    /// Absent: machine processes nobody follows are never swept.
    pub links: Option<Rc<dyn SecretRunLinks>>,
    /// The environment a host run starts from (default: the daemon's, minus Orquester's own variables).
    pub host_env: Option<Rc<dyn Fn() -> Env>>,
    /// The host shell (default `bash --noprofile --norc` when it exists, else `sh`).
    pub host_shell: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<SecretRunHostShell>>>>,
    /// Default: the system's, with unref'd timers.
    pub clock: Option<Rc<dyn SecretRunsClock>>,
    /// Default `srun_` + 16 base64url characters.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn SecretsLogger>>,
}
impl SecretRunsDeps {
    /// Every default.
    pub fn new(secrets: Rc<dyn SecretRunSecrets>, machines: Rc<dyn Fn() -> Option<Rc<dyn SecretRunMachinesPort>>>) -> Self {
        Self { secrets, machines, links: None, host_env: None, host_shell: None, clock: None, new_id: None, logger: None }
    }
}

/// A start, as an agent's tool asks it.
#[derive(Clone, Debug, Default)]
pub struct StartSecretRun {
    /// The chat asking; `None` for another caller.
    pub thread_id: Option<String>,
    /// The caller's project (stored spelling); `None`: no project (global secrets, machines only).
    pub project_path: Option<String>,
    /// `StartSecretRunRequest` as sent; [`check_start`] validates it.
    pub body: Value,
    /// The owner approved exactly this call on its card.
    pub approved: Option<SecretRunApproval>,
}

// Masking

/// One spelling of a value.
struct Needle {
    bytes: Vec<u8>,
    name: String,
}

/// Replaces every spelling of a run's values with `«secret:NAME»`. Made by [`create_masker`].
pub struct Masker {
    /// Longest first.
    needles: Vec<Needle>,
    max_bytes: usize,
}
impl Masker {
    /// `bytes` as text, masked. `running`: more may follow, so an end that could be the start of a value is held back. `cut`: bytes before these were
    /// dropped, so a start that could be the end of a value is dropped too.
    pub fn mask(&self, bytes: &[u8], running: bool, cut: bool) -> String {
        todo!()
    }
}

/// The masker of `values` (name → value).
pub fn create_masker(values: &IndexMap<String, String>) -> Masker {
    todo!()
}

// Validation

/// A start's body once valid.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckedStart {
    /// The secrets, each once.
    pub names: Vec<String>,
    pub command: String,
    pub machine_id: Option<String>,
    pub cwd: Option<String>,
    pub env: IndexMap<String, String>,
    pub timeout_minutes: i64,
}

/// Validate a start's body (400 `INVALID_REQUEST`).
pub fn check_start(body: &Value) -> Result<CheckedStart> {
    todo!()
}

// The engine

/// One run. Shared as `Rc<Run>` with its process listeners and timers.
struct Run {
    /// `output` and `output_bytes` are filled in by each view.
    summary: RefCell<SecretRunSummary>,
    masker: RefCell<Rc<Masker>>,
    /// Raw output, oldest first.
    chunks: RefCell<Vec<Bytes>>,
    held: Cell<usize>,
    total: Cell<i64>,
    running: Cell<bool>,
    /// Registration number → waiter, in insertion order.
    waiters: RefCell<IndexMap<u64, Rc<dyn Fn()>>>,
    next_waiter: Cell<u64>,
    stop: RefCell<Rc<dyn Fn(Signal)>>,
    /// Undoes listeners and timers.
    dispose: RefCell<Rc<dyn Fn()>>,
    finished_at_ms: Cell<Option<i64>>,
}

/// The run engine. Shared as `Rc<SecretRuns>`.
pub struct SecretRuns {
    /// For listeners, timers and the work that outlives a call.
    this: Weak<Self>,
    deps: SecretRunsDeps,
    clock: Rc<dyn SecretRunsClock>,
    /// Run id → run, in start order.
    runs: RefCell<IndexMap<String, Rc<Run>>>,
    /// Per chat, starts in flight (they count against its running-runs limit).
    starting: RefCell<IndexMap<String, usize>>,
    /// Host process groups that may still hold secrets: stopped for good at Orquester's stop.
    host_groups: RefCell<IndexSet<i64>>,
    /// Per box: machine processes to stop (SIGKILL, then release) when its link is back.
    pending_kills: RefCell<IndexMap<String, IndexSet<String>>>,
    /// Machine runs being started (their process exists before the run is listed): the sweep leaves them alone.
    starting_runs: RefCell<IndexSet<String>>,
    /// Chats that closed: a start that finishes after its chat closed is stopped at once.
    closed_chats: RefCell<IndexSet<String>>,
    links_subscription: RefCell<Option<Subscription>>,
    stopped: Cell<bool>,
}

impl SecretRuns {
    /// Follows `deps.links` at once: each connected link is swept now, the others when they connect.
    pub fn new(deps: SecretRunsDeps) -> Rc<Self> {
        todo!()
    }

    /// Start a run. Refused ([`SecretsError`]): a malformed request; a secret that does not resolve for the caller's project; a run no allowed command of
    /// every secret lets go (unless `approved`); a machine the caller may not use for commands; the chat's running-runs limit. Once polled it runs to
    /// its end even if the future is dropped: a started process is always followed.
    pub async fn start(&self, input: StartSecretRun) -> Result<SecretRunSummary> {
        todo!()
    }

    /// A run as `thread_id` may read it (`None`: the owner, any run), after waiting up to `wait_ms` (at most `SECRET_RUN_MAX_WAIT_MS`) for its end. 404
    /// for another chat's run.
    pub async fn read(&self, run_id: &str, thread_id: Option<&str>, wait_ms: i64, signal: Option<AbortSignal>) -> Result<SecretRunSummary> {
        todo!()
    }

    /// Stop a running run (its own chat, or the owner). Stopping a finished one answers it as it is.
    pub fn cancel(&self, run_id: &str, thread_id: Option<&str>) -> Result<SecretRunSummary> {
        todo!()
    }

    /// A chat closed: its running runs stop.
    pub fn chat_closed(&self, thread_id: &str) {
        todo!()
    }

    /// Every running run stops (the plugin was turned off).
    pub fn stop_all(&self, problem: &str) {
        todo!()
    }

    /// Orquester stops: every running run is stopped; host process groups get SIGTERM, a short wait, then SIGKILL (nothing is left holding the secrets).
    /// Machine runs are told to stop; one that cannot be told is stopped by the next daemon's sweep when its machine connects.
    pub async fn shutdown(&self) {
        todo!()
    }
}
