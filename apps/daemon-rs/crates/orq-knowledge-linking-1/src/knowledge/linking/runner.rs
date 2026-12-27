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
use super::mykg_files::{MykgFailedStep, is_mykg_session_name, mykg_session_paths, read_mykg_progress};
use crate::knowledge::ports::KnowledgeRuntime;
use async_trait::async_trait;
use orq_api_5::api_pkg::KnowledgeRunMode;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::events::{Emitter, Subscription};
use rt::process::{ChildProcess, Signal, SpawnOptions, Stdio};
use rt::{Deferred, Env, Error, Promise, Result, fs, json, num, path, process, re, str16};
use std::cell::{Cell, RefCell};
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
/// UTF-16 units, as TS cuts it.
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
    let mut args = vec!["extract-graph", input_dir];
    let session = session.filter(|session| !session.is_empty());
    // The name comes from state.json: never let a hand-edited one become a flag or a path.
    if let Some(session) = session.filter(|session| !is_mykg_session_name(session)) {
        return Err(Error::new(format!("Not a myKG session name: {}", json::quote(session))));
    }
    if matches!(mode, KnowledgeRunMode::Update | KnowledgeRunMode::GrowSchema) {
        let Some(session) = session else { return Err(Error::new(format!("A {mode} run needs the recorded myKG session."))) };
        args.extend(["--session", session, "--update"]);
        if mode == KnowledgeRunMode::GrowSchema {
            args.push("--append-with-grow-schema");
        }
    } else if let Some(session) = session {
        args.extend(["--session", session]);
    }
    Ok(args.into_iter().map(str::to_owned).collect())
}

/// The child's whole environment (never a spread of the daemon's). Only the runtime's `mykg_bin` and `tiktoken_cache_dir` are read.
pub fn mykg_env(runtime: &KnowledgeRuntime, home_dir: &str) -> Env {
    let venv_bin = path::dirname(&runtime.mykg_bin);
    let mut search = vec![venv_bin.as_ref()];
    search.extend(SYSTEM_PATH);
    let vars: [(&str, String); 16] = [
        ("HOME", home_dir.to_owned()),
        ("PATH", search.join(":")),
        ("VIRTUAL_ENV", path::dirname(&venv_bin).to_string()),
        ("LANG", "C.UTF-8".to_owned()),
        ("LC_ALL", "C.UTF-8".to_owned()),
        ("PYTHONUNBUFFERED", "1".to_owned()),
        ("PYTHONDONTWRITEBYTECODE", "1".to_owned()),
        ("PYTHONIOENCODING", "utf-8".to_owned()),
        ("PYTHONPATH", MYKG_SITE_DIR.clone()),
        ("XDG_CACHE_HOME", path::join(&[home_dir, ".cache"])),
        ("XDG_CONFIG_HOME", path::join(&[home_dir, ".config"])),
        ("XDG_DATA_HOME", path::join(&[home_dir, ".local", "share"])),
        // The runtime's encoding cache, filled at install: tiktoken never goes to the network.
        ("TIKTOKEN_CACHE_DIR", runtime.tiktoken_cache_dir.clone()),
        ("TMPDIR", path::join(&[home_dir, "tmp"])),
        ("NO_COLOR", "1".to_owned()),
        ("TERM", "dumb".to_owned()),
    ];
    vars.into_iter().map(|(name, value)| (name.to_owned(), value)).collect()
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
    clock: Rc<dyn Clock>,
    kill_grace_ms: i64,
    child: ChildProcess,
    session: RefCell<Option<String>>,
    session_listeners: Emitter<String>,
    cancelled: Cell<bool>,
    kill_timer: RefCell<Option<ClockTimer>>,
    stderr_tail: RefCell<String>,
    /// The child's listeners, which keep this run; gone once it closed.
    listeners: RefCell<Vec<Subscription>>,
}
impl MykgRun {
    /// `new MykgRun(spec, deps)`: starts the child. Fails as [`mykg_args`] and `spawn` do; a missing binary is a `Failed` result instead.
    pub fn new(spec: MykgRunSpec, deps: MykgRunDeps) -> Result<Rc<Self>> {
        let spawn = deps.spawn.unwrap_or_else(|| Rc::new(|file, args, options| process::spawn(file, args, options)));
        let args = mykg_args(&spec.input_dir, spec.mode, spec.session.as_deref())?;
        let options = SpawnOptions {
            cwd: Some(spec.mykg_dir.clone()),
            env: Some(mykg_env(&spec.runtime, &spec.home_dir)),
            stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
            ..SpawnOptions::default()
        };
        let child = spawn(&spec.runtime.mykg_bin, &args, options)?;
        // The first result counts.
        let done = Deferred::new();
        let run = Rc::new(Self {
            done: done.promise(),
            session: RefCell::new(spec.session.clone()),
            spec,
            clock: deps.clock,
            kill_grace_ms: deps.kill_grace_ms.unwrap_or(DEFAULT_KILL_GRACE_MS),
            child,
            session_listeners: Emitter::new(),
            cancelled: Cell::new(false),
            kill_timer: RefCell::default(),
            stderr_tail: RefCell::default(),
            listeners: RefCell::default(),
        });
        let mut listeners = Vec::new();
        listeners.push(run.child.on_error({
            let (run, done) = (run.clone(), done.clone());
            move |error| {
                let session = run.session.borrow().clone();
                run.finish(
                    &done,
                    if run.cancelled.get() {
                        MykgRunResult::Cancelled { session }
                    } else {
                        MykgRunResult::Failed { session, error: format!("myKG could not be started: {}", error.message()) }
                    },
                );
            }
        }));
        listeners.push(run.child.on_close({
            let run = run.clone();
            move |code, signal| {
                let (run, done) = (run.clone(), done.clone());
                rt::spawn(async move {
                    let result = run.settle(code, signal).await;
                    run.finish(&done, result);
                    for listener in run.listeners.take() {
                        listener.off();
                    }
                })
                .detach();
            }
        }));
        if let Some(stdout) = &run.child.stdout {
            let run = run.clone();
            let line = RefCell::new(String::new());
            listeners.push(stdout.on_text(move |chunk| {
                line.borrow_mut().push_str(chunk);
                loop {
                    let text = {
                        let mut line = line.borrow_mut();
                        let Some(newline) = line.find('\n') else { break };
                        let text = line[..newline].strip_suffix('\r').unwrap_or(&line[..newline]).to_owned();
                        line.drain(..=newline);
                        text
                    };
                    run.on_stdout_line(&text);
                }
                let mut line = line.borrow_mut();
                if str16::len(&line) > 64 * 1024 {
                    *line = str16::slice_from(&line, -1024).into_owned();
                }
            }));
        }
        if let Some(stderr) = &run.child.stderr {
            let run = run.clone();
            listeners.push(stderr.on_text(move |chunk| {
                let mut tail = run.stderr_tail.borrow_mut();
                tail.push_str(chunk);
                *tail = str16::slice_from(&tail, -(STDERR_TAIL_BYTES as i64)).into_owned();
            }));
        }
        run.listeners.replace(listeners);
        Ok(run)
    }
    fn finish(&self, done: &Deferred<MykgRunResult>, result: MykgRunResult) {
        if done.is_settled() {
            return;
        }
        if let Some(timer) = self.kill_timer.borrow().as_ref() {
            timer.cancel();
        }
        done.resolve(result);
    }
    /// `None` when the child did not start.
    pub fn pid(&self) -> Option<i64> {
        self.child.pid
    }
    /// Called once, when a new session's name is printed (a run with a known session never calls it).
    pub fn on_session(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.session_listeners.on(move |session| listener(session))
    }
    /// SIGTERM, then SIGKILL after the grace. Idempotent.
    pub fn cancel(&self) {
        if self.cancelled.replace(true) {
            return;
        }
        if has_ended(&self.child) {
            return;
        }
        self.child.kill(process::SIGTERM);
        let child = self.child.clone();
        let kill = move || {
            if !has_ended(&child) {
                child.kill(process::SIGKILL);
            }
        };
        let timer = self.clock.set_timeout(Box::new(kill), self.kill_grace_ms);
        self.kill_timer.replace(Some(timer));
    }

    fn on_stdout_line(&self, text: &str) {
        if self.session.borrow().is_some() {
            return;
        }
        let Some(found) = re!(r"^Session: (.+)$").exec(str16::trim(text)) else { return };
        let name = str16::trim(found.str(1)).to_owned();
        if !is_mykg_session_name(&name) {
            return;
        }
        self.session.replace(Some(name.clone()));
        self.session_listeners.emit(&name);
    }

    async fn settle(&self, code: Option<i64>, signal: Option<Signal>) -> MykgRunResult {
        let session = self.session.borrow().clone();
        if self.cancelled.get() {
            return MykgRunResult::Cancelled { session };
        }
        let paths = session.as_deref().map(|session| mykg_session_paths(&self.spec.mykg_dir, session));
        let failed = match &paths {
            Some(paths) => read_mykg_progress(&paths.intermediate).await.failed,
            None => Vec::new(),
        };
        let head = match (code, &session, &paths) {
            (Some(0), Some(session), Some(paths)) => {
                if fs::stat(&paths.nodes).await.is_ok() {
                    return MykgRunResult::Ok { session: session.clone() };
                }
                "myKG finished without writing the graph.".to_owned()
            }
            (Some(0), ..) => "myKG finished without naming its session.".to_owned(),
            _ => match (signal, code) {
                (Some(signal), _) => format!("myKG was stopped ({}).", signal.name()),
                (None, Some(code)) => format!("myKG exited with code {code}."),
                (None, None) => "myKG exited with code null.".to_owned(),
            },
        };
        let error = clip(describe_failure(&head, &failed, &self.stderr_tail.borrow()));
        MykgRunResult::Failed { session, error }
    }
}

fn has_ended(child: &ChildProcess) -> bool {
    child.exit_code().is_some() || child.signal_code().is_some()
}

fn describe_failure(head: &str, failed: &[MykgFailedStep], stderr: &str) -> String {
    let mut parts = vec![head.to_owned()];
    parts.extend(failed.iter().map(|failed| format!("{}: {}", failed.step, failed.error)));
    let tail = str16::trim(stderr);
    if !tail.is_empty() {
        parts.push(tail.to_owned());
    }
    parts.join("\n")
}

/// The error's LAST characters (a traceback ends with the exception).
fn clip(text: String) -> String {
    if str16::len(&text) <= ERROR_MAX_CHARS { text } else { format!("…{}", str16::slice_from(&text, 1 - ERROR_MAX_CHARS as i64)) }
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
        if process::platform() != "linux" {
            return None;
        }
        let text = fs::read_file_to_string(&format!("/proc/{pid}/cmdline")).await.ok()?;
        let text = text.replace('\0', " ");
        Some(str16::trim(&text)).filter(|text| !text.is_empty()).map(str::to_owned)
    }
    async fn start_time(&self, pid: i64) -> Option<i64> {
        if process::platform() != "linux" {
            return None;
        }
        let text = fs::read_file_to_string(&format!("/proc/{pid}/stat")).await.ok()?;
        // `pid (comm) state ppid …`: comm may hold spaces and parens, so fields start after the last ")".
        let fields = text.get(text.rfind(')')? + 2..)?;
        num::safe_int(num::number(fields.split(' ').nth(19)?)).filter(|value| *value >= 0)
    }
    fn signal(&self, pid: i64, signal: Signal) -> bool {
        process::kill(pid, signal).is_ok()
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
    let Some(pid) = child.pid.filter(|pid| num::is_safe_integer(*pid as f64) && *pid > 1) else { return StaleMykgOutcome::None };
    let probe = options.probe.unwrap_or_else(|| Rc::new(ProcMykgProbe));
    let is_child = async || -> bool {
        let Some(cmdline) = probe.cmdline(pid).await else { return false };
        if !cmdline.contains("mykg") || !cmdline.contains("extract-graph") {
            return false;
        }
        // `extract-graph <this knowledge base's input dir>` exactly: another appdir's myKG (a dev `.stage` daemon, another checkout) on a recycled pid is
        // never signalled.
        if let Some(input_dir) = &child.input_dir
            && !format!(" {cmdline} ").contains(&format!(" extract-graph {input_dir} "))
        {
            return false;
        }
        child.start_time.is_none() || probe.start_time(pid).await == child.start_time
    };
    let poll_ms = options.poll_ms.unwrap_or(STALE_POLL_MS);
    let now = || options.clock.now().get_time() as i64;
    // True once the child is gone, false when `ms` passed with it still there.
    let gone = async |ms: i64| -> bool {
        let deadline = now() + ms;
        loop {
            if !is_child().await {
                return true;
            }
            let left = deadline - now();
            if left <= 0 {
                return false;
            }
            let waited = Deferred::new();
            let promise = waited.promise();
            let wake = move || {
                waited.resolve(());
            };
            options.clock.set_timeout(Box::new(wake), poll_ms.min(left));
            promise.await;
        }
    };
    if !is_child().await {
        return StaleMykgOutcome::None;
    }
    if !probe.signal(pid, process::SIGTERM) {
        return if is_child().await { StaleMykgOutcome::Alive } else { StaleMykgOutcome::Stopped };
    }
    if gone(options.term_grace_ms.unwrap_or(DEFAULT_KILL_GRACE_MS)).await {
        return StaleMykgOutcome::Stopped;
    }
    // Still the same child (checked just now): no other process gets the SIGKILL.
    probe.signal(pid, process::SIGKILL);
    if gone(options.kill_wait_ms.unwrap_or(STALE_KILL_WAIT_MS)).await { StaleMykgOutcome::Stopped } else { StaleMykgOutcome::Alive }
}

#[cfg(test)]
#[path = "runner_test.rs"]
mod runner_test;
