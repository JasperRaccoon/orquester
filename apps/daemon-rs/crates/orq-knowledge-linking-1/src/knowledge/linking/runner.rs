//! Port of apps/daemon/src/knowledge/linking/runner.ts
//!
//! Knowledge Graph linking: one myKG child (spec "Linking runs"; myKG 0.4.10 `cli.py` `extract_graph`).
//!
//! Invocations (cwd = the plugin's myKG dir, where `mykg_config.yaml` is found):
//! - first run / rebuild: `mykg extract-graph <input>`: a full extract with schema induction into a NEW session; myKG prints `Session: <name>` (before any log
//!   line) and the run records it;
//! - resuming an interrupted full run or rebuild: `mykg extract-graph <input> --session <name>` (myKG skips the steps whose outputs exist; answered tasks are
//!   cached);
//! - normal run: `--session <name> --update` (`--append --sync`: new and edited entries extracted, deleted ones removed);
//! - schema growth: `--session <name> --update --append-with-grow-schema` (locked Pass 1 over the changed entries may add concepts/properties, then back-fills).
//!
//! The child's environment is minimal: `HOME` (and the XDG dirs) inside the plugin dir, tiktoken's cache in the runtime (the installer prefetched its
//! encodings), `PATH` = the venv's bin then the system dirs, UTF-8 locale, unbuffered Python, `PYTHONPATH` = Orquester's patch of myKG ([`MYKG_SITE_DIR`]). No
//! provider key, no account variable, nothing else of the daemon's env: myKG never calls an LLM itself (its agent provider only writes inbox files).
//!
//! Success is exit 0 AND `output/nodes.jsonl` present (a non-blocking `validate_graph` failure exits 0 without one). A failure's message is the failed steps
//! from `pipeline_state.json`, then the stderr tail. Cancel = SIGTERM, then SIGKILL after a grace on the injected clock.
use crate::knowledge::ports::KnowledgeRuntime;
use async_trait::async_trait;
use orq_api_5::api_pkg::KnowledgeRunMode;
use orq_workflows_1::workflows::contracts::Clock;
use rt::events::Subscription;
use rt::process::{ChildProcess, Signal, SpawnOptions};
use rt::{Env, Promise, Result};
use std::rc::Rc;
use std::sync::LazyLock;

/// `(file, args, options)`: `rt::process::spawn`; tests start a fake myKG.
pub type SpawnMykg = Rc<dyn Fn(&str, &[String], SpawnOptions) -> Result<ChildProcess>>;

/// Orquester's runtime patch of myKG, on the child's `PYTHONPATH` so Python loads it as `sitecustomize` (`mykg-site/sitecustomize.py`: name normalization's
/// batches asked at once). It ends with "/", as in TS.
pub static MYKG_SITE_DIR: LazyLock<String> = LazyLock::new(|| {
    let dir = rt::assets::path("knowledge/linking/mykg-site");
    format!("{}/", dir.trim_end_matches('/'))
});

/// System dirs after the venv's bin (no user tool dirs).
const SYSTEM_PATH: [&str; 6] = ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"];
const STDERR_TAIL_BYTES: usize = 16 * 1024;
const ERROR_MAX_CHARS: usize = 2_000;
const DEFAULT_KILL_GRACE_MS: i64 = 10_000;

/// What one child runs.
#[derive(Clone, Debug, PartialEq)]
pub struct MykgRunSpec {
    pub runtime: KnowledgeRuntime,
    /// cwd: holds `mykg_config.yaml` and `mykg_sessions/`.
    pub mykg_dir: String,
    /// The child's `HOME`.
    pub home_dir: String,
    /// The entry mirror myKG reads (`KnowledgeEntryMirror::mykg_input_dir`).
    pub input_dir: String,
    pub mode: KnowledgeRunMode,
    /// `Update` / `GrowSchema`: the recorded session (required). `Full` / `Rebuild`: a session this run already created and is resuming, else `None` (a new
    /// one).
    pub session: Option<String>,
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MykgRunResult {
    Ok { session: String },
    Failed { session: Option<String>, error: String },
    Cancelled { session: Option<String> },
}

/// The argv after the binary. Fails on a session name that could become a flag or a path, and on an update without one.
pub fn mykg_args(input_dir: &str, mode: KnowledgeRunMode, session: Option<&str>) -> Result<Vec<String>> {
    todo!()
}

/// The child's whole environment (never a spread of the daemon's). Only the runtime's `mykg_bin` and `tiktoken_cache_dir` are read.
pub fn mykg_env(runtime: &KnowledgeRuntime, home_dir: &str) -> Env {
    todo!()
}

/// What a [`MykgRun`] takes from outside.
#[derive(Clone)]
pub struct MykgRunDeps {
    pub clock: Rc<dyn Clock>,
    /// `rt::process::spawn` by default.
    pub spawn: Option<SpawnMykg>,
    /// 10 s by default.
    pub kill_grace_ms: Option<i64>,
}
impl MykgRunDeps {
    /// `{ clock }`: the rest at its default.
    pub fn new(clock: Rc<dyn Clock>) -> Self {
        Self { clock, spawn: None, kill_grace_ms: None }
    }
}

/// One running child.
pub struct MykgRun {
    /// Settles once, when the child closed (or could not start).
    pub done: Promise<MykgRunResult>,
    spec: MykgRunSpec,
}
impl MykgRun {
    /// `new MykgRun(spec, deps)`: starts the child. Fails as [`mykg_args`] and `spawn` do; a missing binary is a `Failed` result instead.
    pub fn new(spec: MykgRunSpec, deps: MykgRunDeps) -> Result<Rc<Self>> {
        todo!()
    }
    /// `None` when the child did not start.
    pub fn pid(&self) -> Option<i64> {
        todo!()
    }
    /// Called once, when a new session's name is printed (a run with a known session never calls it).
    pub fn on_session(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        todo!()
    }
    /// SIGTERM, then SIGKILL after the grace. Idempotent.
    pub fn cancel(&self) {
        todo!()
    }
}

/// What a stale-child check reads of a pid and how it signals it (Linux `/proc`; tests stub it).
#[async_trait(?Send)]
pub trait MykgProcessProbe {
    /// The pid's command line (NULs as spaces), or `None` when there is no such process or it cannot be read.
    async fn cmdline(&self, pid: i64) -> Option<String>;
    /// The pid's start time (`/proc/<pid>/stat` field 22, clock ticks since boot), or `None`.
    async fn start_time(&self, pid: i64) -> Option<i64>;
    /// Sends `signal`; false when the process is gone or may not be signalled.
    fn signal(&self, pid: i64, signal: Signal) -> bool;
}

/// TS `procMykgProbe`: the real one. Elsewhere than Linux it reads nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcMykgProbe;
#[async_trait(?Send)]
impl MykgProcessProbe for ProcMykgProbe {
    async fn cmdline(&self, pid: i64) -> Option<String> {
        todo!()
    }
    async fn start_time(&self, pid: i64) -> Option<i64> {
        todo!()
    }
    fn signal(&self, pid: i64, signal: Signal) -> bool {
        rt::process::kill(pid, signal).is_ok()
    }
}

/// The run's recorded child (`KnowledgeCurrentRunRecord`'s `pid` / `pid_start_time`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaleMykgChild {
    pub pid: Option<i64>,
    /// Its start time when it was spawned; `None` = not recorded (the command line alone decides).
    pub start_time: Option<i64>,
    /// The entry mirror it was given (`extract-graph <inputDir>`): another appdir's myKG is never touched.
    pub input_dir: Option<String>,
}

/// Options of [`stop_stale_mykg`].
#[derive(Clone)]
pub struct StopStaleMykgOptions {
    pub clock: Rc<dyn Clock>,
    /// [`ProcMykgProbe`] by default.
    pub probe: Option<Rc<dyn MykgProcessProbe>>,
    /// How long SIGTERM gets before SIGKILL (10 s).
    pub term_grace_ms: Option<i64>,
    /// How long a SIGKILL'd child gets to be gone before it is reported alive (5 s).
    pub kill_wait_ms: Option<i64>,
    /// Liveness re-checks while waiting, on the injected clock (100 ms).
    pub poll_ms: Option<i64>,
}
impl StopStaleMykgOptions {
    /// `{ clock }`: the rest at its default.
    pub fn new(clock: Rc<dyn Clock>) -> Self {
        Self { clock, probe: None, term_grace_ms: None, kill_wait_ms: None, poll_ms: None }
    }
}

const STALE_POLL_MS: i64 = 100;
const STALE_KILL_WAIT_MS: i64 = 5_000;

rt::string_enum! {
    /// What [`stop_stale_mykg`] found.
    pub enum StaleMykgOutcome {
        /// No such child.
        None = "none",
        /// It is gone.
        Stopped = "stopped",
        /// It outlived even SIGKILL's wait (the caller must not start another myKG on its session).
        Alive = "alive",
    }
}

/// A child a previous daemon process left running (its pid and start time recorded with the run): stopped before the run is started again, so two myKG
/// processes never share a session. It is signalled only while the pid is still that child: a myKG `extract-graph` of this plugin's input whose start time
/// matches the recorded one (a reused pid is left alone); elsewhere than Linux nothing is read, so nothing is killed. SIGTERM, then a wait for the exit
/// (liveness re-checked every `poll_ms` on the injected clock), SIGKILL after `term_grace_ms`, then a bounded wait again.
pub async fn stop_stale_mykg(child: &StaleMykgChild, options: StopStaleMykgOptions) -> StaleMykgOutcome {
    todo!()
}
