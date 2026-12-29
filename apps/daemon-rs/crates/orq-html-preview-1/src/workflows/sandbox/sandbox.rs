//! Port of apps/daemon/src/workflows/sandbox/sandbox.ts
//!
//! Automated workflows: the sandbox runner the code and shell blocks run through.
//!
//! `spawn()` lays the attempt out on disk and starts `runner.mjs` DETACHED (a session and process group of its own, stdio on /dev/null), so the attempt
//! survives a daemon restart and its exit is recorded on disk whether or not the daemon is up:
//!
//! ```text
//! <attemptDir>/spec.json     what to run and its limits (kind, shell, cwd, deadline, caps)
//! <attemptDir>/block.mjs     code: the user's module            (0600)
//! <attemptDir>/input.json    code: {input, nodes, trigger, run, project, secrets} (0600; the code
//!                            host deletes it the moment it has read it, the runner at the end)
//! <attemptDir>/script.sh     shell: the script, run as `bash -c` / `sh -c` (0600)
//! <attemptDir>/handle.json   {pid, starttime, attemptDir} of the runner
//! <attemptDir>/runner.json   the runner's "my SIGTERM handler is installed" marker
//! <attemptDir>/child.json    {pid, starttime} of the work (written by the runner)
//! <attemptDir>/stdout.log, stderr.log   capped copies of the work's output
//! <attemptDir>/result.json   code: the outcome (code-host.mjs)
//! <attemptDir>/exit.json     the runner's record of the end, written last
//! ```
//!
//! `wait()` works the same for a child of this daemon and for a runner adopted after a restart: it watches for exit.json, and treats a runner that is gone
//! without one as interrupted. The runner enforces the deadline itself; `wait()` only backs it up, well past the runner's own grace.
use super::env::{SandboxEnvInput, build_sandbox_env, default_sandbox_tmp_dir};
use super::proc::{is_same_process_alive, read_starttime, signal_group_if_ours};
use async_trait::async_trait;
use orq_api_5::api_pkg::WORKFLOW_LIMITS;
use orq_config_3::config_pkg::ShellKind;
use orq_workflows_1::workflows::contracts::{
    Clock, ClockTimer, SandboxExit, SandboxHandle, SandboxKind, SandboxResult, SandboxRunner, SandboxSpawnRequest, SandboxWaitOptions, WorkflowLogger,
};
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::path::join;
use rt::process::{self, SIGKILL, SIGTERM, SpawnOptions, Stdio};
use rt::promise::{Deferred, Promise};
use rt::{Error, Result, json, num};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

/// `SandboxExit` plus what the runner recorded beside it (additive; the engine may ignore it): the contract's struct has those fields.
pub use orq_workflows_1::workflows::contracts::SandboxExit as SandboxExitDetail;
/// The contract's `SandboxRunner`, whose exits already carry what the runner records beside them.
pub use orq_workflows_1::workflows::contracts::SandboxRunner as DetailedSandboxRunner;

static SANDBOX_RUNNER_PATH: LazyLock<String> = LazyLock::new(|| rt::assets::path("workflows/sandbox/runner.mjs"));

/// SIGTERM → SIGKILL grace, the runner's and `kill()`'s.
const SANDBOX_KILL_GRACE_MS: i64 = 5_000;
/// How far past the deadline + grace `wait()` steps in for a runner that did not.
const SANDBOX_DEADLINE_BACKSTOP_MS: i64 = 10_000;
const DEFAULT_POLL_MS: i64 = 250;
/// How long kill() waits for a runner that is still booting to install its SIGTERM handler.
const RUNNER_READY_TIMEOUT_MS: i64 = 5_000;

/// Options of [`create_sandbox_runner`].
#[derive(Clone, Default)]
pub struct SandboxRunnerOptions {
    /// `<appdir>/tmp`: the attempt's TMPDIR. Defaults to the daemon's TMPDIR, else the OS's.
    pub appdir_tmp: Option<String>,
    /// The real one by default.
    pub clock: Option<Rc<dyn Clock>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

struct RealClock;
impl Clock for RealClock {
    fn now(&self) -> Date {
        Date::now()
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        rt::time::set_timeout(ms, f).into()
    }
}

pub fn clamp_memory_mb(value: Option<i64>) -> i64 {
    let limits = WORKFLOW_LIMITS.code_memory_mb;
    value.map_or(limits.default, |value| value.max(limits.min).min(limits.max))
}

async fn write_json_atomic(path: &str, value: &(impl Serialize + ?Sized)) -> Result<()> {
    let tmp = format!("{path}.{}.tmp", process::pid());
    fs::write_file_with(&tmp, json::stringify(value), WriteFileOptions::new().mode(0o600)).await?;
    fs::rename(&tmp, path).await
}

/// `None` for a file that is missing, unreadable or not JSON.
async fn read_json(path: &str) -> Option<Value> {
    json::parse(&fs::read_file_to_string(path).await.ok()?).ok()
}

async fn file_size(path: &str) -> i64 {
    fs::stat(path).await.map_or(0, |stats| stats.size)
}

/// The result shape the executors read out of `result.json`; `None` for anything else.
pub fn parse_result(value: Option<&Value>) -> Option<SandboxResult> {
    let record = json::record(value)?;
    if record.get("stop") == Some(&Value::Bool(true)) {
        return Some(SandboxResult::Stop { reason: text(record, "reason") });
    }
    match record.get("ok") {
        Some(Value::Bool(true)) => Some(SandboxResult::Ok { value: record.get("value").cloned().unwrap_or(Value::Null) }),
        Some(Value::Bool(false)) => {
            let error = json::record(record.get("error"));
            Some(SandboxResult::Error {
                message: error.and_then(|error| text(error, "message")).unwrap_or_else(|| "The code block failed.".to_owned()),
                stack: error.and_then(|error| text(error, "stack")),
            })
        }
        _ => None,
    }
}

fn text(record: &Map<String, Value>, key: &str) -> Option<String> {
    record.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn int(record: &Map<String, Value>, key: &str) -> Option<i64> {
    record.get(key).and_then(json::int)
}

/// exit.json + result.json of a finished attempt, or `None` when exit.json is not there (yet).
async fn read_sandbox_exit(attempt_dir: &str) -> Option<SandboxExitDetail> {
    let exit = read_json(&join(&[attempt_dir, "exit.json"])).await;
    let record = json::record(exit.as_ref())?;
    let is_true = |key: &str| record.get(key) == Some(&Value::Bool(true));
    let result = read_json(&join(&[attempt_dir, "result.json"])).await;
    Some(SandboxExitDetail {
        code: int(record, "code"),
        signal: text(record, "signal"),
        timed_out: is_true("timedOut"),
        result: parse_result(result.as_ref()),
        stdout_bytes: int(record, "stdoutBytes").unwrap_or(0),
        stderr_bytes: int(record, "stderrBytes").unwrap_or(0),
        cancelled: Some(is_true("cancelled")),
        interrupted: None,
        ended_at: text(record, "endedAt"),
        stdout_capped: is_true("stdoutCapped").then_some(true),
        stderr_capped: is_true("stderrCapped").then_some(true),
        error: text(record, "error"),
    })
}

/// A `(pid, starttime)`.
#[derive(Clone, Copy)]
struct ProcessIdentity {
    pid: i64,
    starttime: i64,
}

async fn read_child_identity(attempt_dir: &str) -> Option<ProcessIdentity> {
    let child = read_json(&join(&[attempt_dir, "child.json"])).await;
    let record = json::record(child.as_ref())?;
    Some(ProcessIdentity { pid: int(record, "pid")?, starttime: int(record, "starttime").unwrap_or(0) })
}

fn is_alive(handle: &SandboxHandle) -> bool {
    is_same_process_alive(handle.pid, handle.starttime)
}

struct Runner {
    clock: Rc<dyn Clock>,
    logger: Option<Rc<dyn WorkflowLogger>>,
    tmp_dir: String,
    /// Runners this daemon started: resolved on their `exit`, so a wait wakes at once.
    own_exits: RefCell<HashMap<i64, Promise<()>>>,
}
impl Runner {
    fn now(&self) -> f64 {
        self.clock.now().get_time()
    }

    fn sleep(&self, ms: i64) -> Promise<()> {
        let done = Deferred::new();
        let promise = done.promise();
        self.clock.set_timeout(Box::new(move || _ = done.resolve(())), ms);
        promise
    }

    fn own_exit(&self, pid: i64) -> Option<Promise<()>> {
        self.own_exits.borrow().get(&pid).cloned()
    }

    /// Waits until the runner is gone, at most `ms`; true when it is.
    async fn await_gone(&self, handle: &SandboxHandle, ms: i64) -> bool {
        let until = self.now() + ms as f64;
        while is_alive(handle) {
            let left = until - self.now();
            if left <= 0.0 {
                return false;
            }
            let own = self.own_exit(handle.pid);
            let step = self.sleep(left.min(50.0) as i64);
            match own {
                Some(own) => rt::promise::race([own, step]).await,
                None => step.await,
            }
        }
        true
    }

    /// SIGTERM then SIGKILL the work's own group, when a runner that is gone left it behind.
    async fn end_orphaned_work(&self, attempt_dir: &str) {
        let Some(child) = read_child_identity(attempt_dir).await else { return };
        if signal_group_if_ours(child.pid, child.starttime, SIGTERM) {
            self.sleep(SANDBOX_KILL_GRACE_MS).await;
            signal_group_if_ours(child.pid, child.starttime, SIGKILL);
        }
    }

    async fn kill(&self, handle: &SandboxHandle) {
        if !is_alive(handle) {
            self.end_orphaned_work(&handle.attempt_dir).await;
            return;
        }
        // A runner still booting would die of the SIGTERM without recording anything: wait for its `runner.json` (written once its handler is installed),
        // a moment at most.
        let ready = join(&[&handle.attempt_dir, "runner.json"]);
        let ready_by = self.now() + RUNNER_READY_TIMEOUT_MS as f64;
        while fs::stat(&ready).await.is_err() && is_alive(handle) && self.now() < ready_by {
            self.sleep(10).await;
        }
        // The runner leads a group of its own (itself); its SIGTERM handler ends the work's group, SIGKILLs it after the grace and records the exit.
        signal_group_if_ours(handle.pid, handle.starttime, SIGTERM);
        if self.await_gone(handle, SANDBOX_KILL_GRACE_MS + 2_000).await {
            return;
        }
        let child = read_child_identity(&handle.attempt_dir).await;
        if is_alive(handle) {
            signal_group_if_ours(handle.pid, handle.starttime, SIGKILL);
        }
        if let Some(child) = child {
            signal_group_if_ours(child.pid, child.starttime, SIGKILL);
        }
        self.await_gone(handle, 2_000).await;
    }

    async fn spawn(self: &Rc<Self>, request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        let attempt_dir = request.attempt_dir.clone();
        let at = |name: &str| join(&[&attempt_dir, name]);
        fs::mkdir(&attempt_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        // A reused directory must not hand a new wait an old ending.
        let old = ["exit.json", "result.json", "child.json", "handle.json", "runner.json"].map(at);
        rt::promise::all(old.map(|path| async move { fs::rm(&path, RmOptions::FORCE).await })).await?;
        fs::mkdir(&self.tmp_dir, MkdirOptions::RECURSIVE).await?;
        let env = build_sandbox_env(&SandboxEnvInput {
            run_id: request.run_id.clone(),
            workflow_id: request.workflow_id.clone(),
            env: request.env.clone(),
            tmp_dir: self.tmp_dir.clone(),
        })?;

        let code = request.kind == SandboxKind::Code;
        let deadline_at = self.now() + num::max(0.0, request.timeout_ms);
        let mut spec = json!({
            "version": 1,
            "kind": request.kind.as_str(),
            "shell": if request.shell == Some(ShellKind::Sh) { "sh" } else { "bash" },
            "cwd": request.cwd,
            "projectPath": request.project_path,
            "memoryMb": clamp_memory_mb(request.memory_mb),
            "deadlineAt": json::number(deadline_at),
            "killGraceMs": SANDBOX_KILL_GRACE_MS,
            "maxLogBytes": WORKFLOW_LIMITS.max_log_bytes,
            "maxOutputBytes": WORKFLOW_LIMITS.max_output_bytes,
            "runId": request.run_id,
            "workflowId": request.workflow_id,
        });
        if !code && let Some(spec) = spec.as_object_mut() {
            json::delete(spec, "memoryMb");
        }
        write_json_atomic(&at("spec.json"), &spec).await?;
        let started = async {
            let private = || WriteFileOptions::new().mode(0o600);
            if code {
                fs::write_file_with(&at("block.mjs"), &request.source, private()).await?;
                fs::write_file_with(&at("input.json"), json::stringify(&request.input.unwrap_or_default()), private()).await?;
            } else {
                fs::write_file_with(&at("script.sh"), &request.source, private()).await?;
            }
            let child = process::spawn(
                &process::node_path(),
                &[SANDBOX_RUNNER_PATH.as_str(), &attempt_dir],
                SpawnOptions { cwd: Some(request.cwd), env: Some(env), detached: true, stdio: Stdio::Ignore.into(), ..Default::default() },
            )?;
            child.spawned().await?;
            Ok::<_, Error>(child)
        };
        let child = match started.await {
            Ok(child) => child,
            Err(error) => {
                // Only a runner that started deletes it, and it holds the secrets.
                _ = fs::rm(&at("input.json"), RmOptions::FORCE).await;
                return Err(error);
            }
        };
        let Some(pid) = child.pid else {
            return Err(Error::new("The sandbox runner did not start."));
        };
        // Settled at once for a runner that already ended.
        let ended = child.exited();
        let me = self.clone();
        let exited = rt::spawn(async move {
            _ = ended.await;
            me.own_exits.borrow_mut().remove(&pid);
        });
        if !exited.is_settled() {
            self.own_exits.borrow_mut().insert(pid, exited);
        }

        let handle = SandboxHandle { pid, starttime: read_starttime(pid), attempt_dir: attempt_dir.clone() };
        write_json_atomic(&at("handle.json"), &handle).await?;
        if let Some(logger) = &self.logger {
            logger.debug("sandbox attempt started", json!({ "pid": pid, "attemptDir": attempt_dir, "kind": request.kind.as_str() }));
        }
        Ok(handle)
    }
}

/// One `wait()`: a check of the attempt's files every [`DEFAULT_POLL_MS`], and at once when something says the runner ended.
struct Waiting {
    runner: Rc<Runner>,
    handle: SandboxHandle,
    opts: SandboxWaitOptions,
    stdout_path: String,
    stderr_path: String,
    done: Cell<bool>,
    running: Cell<bool>,
    again: Cell<bool>,
    timer: RefCell<Option<ClockTimer>>,
    killing: Cell<bool>,
    timed_out_by_backstop: Cell<bool>,
    last_logs: Cell<(i64, i64)>,
    on_abort: Cell<Option<u64>>,
    exit: Deferred<SandboxExitDetail>,
}
impl Waiting {
    fn start(runner: &Rc<Runner>, handle: &SandboxHandle, opts: SandboxWaitOptions) -> Promise<SandboxExitDetail> {
        let this = Rc::new(Self {
            runner: runner.clone(),
            handle: handle.clone(),
            stdout_path: join(&[&handle.attempt_dir, "stdout.log"]),
            stderr_path: join(&[&handle.attempt_dir, "stderr.log"]),
            opts,
            done: Cell::default(),
            running: Cell::default(),
            again: Cell::default(),
            timer: RefCell::default(),
            killing: Cell::default(),
            timed_out_by_backstop: Cell::default(),
            last_logs: Cell::new((-1, -1)),
            on_abort: Cell::default(),
            exit: Deferred::new(),
        });
        let exit = this.exit.promise();
        if this.opts.signal.aborted() {
            this.start_kill();
        } else {
            let me = this.clone();
            this.on_abort.set(Some(this.opts.signal.on_abort(move |_| me.start_kill())));
        }
        if let Some(own) = runner.own_exit(handle.pid) {
            let me = this.clone();
            rt::spawn(async move {
                own.await;
                me.request();
            })
            .detach();
        }
        this.request();
        exit
    }

    fn start_kill(self: &Rc<Self>) {
        if self.killing.replace(true) {
            return;
        }
        let me = self.clone();
        // It cannot fail: every step of it takes its own errors.
        rt::spawn(async move {
            me.runner.kill(&me.handle).await;
            me.request();
        })
        .detach();
    }

    fn finish(&self, exit: SandboxExitDetail) {
        if self.done.replace(true) {
            return;
        }
        self.cancel_timer();
        if let Some(id) = self.on_abort.take() {
            self.opts.signal.off(id);
        }
        self.exit.resolve(exit);
    }

    fn cancel_timer(&self) {
        let timer = self.timer.take();
        if let Some(timer) = timer {
            timer.cancel();
        }
    }

    async fn report_logs(&self) {
        let Some(on_logs) = &self.opts.on_logs else { return };
        let [stdout, stderr] = [&self.stdout_path, &self.stderr_path].map(|path| {
            let path = path.clone();
            rt::spawn(async move { file_size(&path).await })
        });
        let logs = (stdout.await, stderr.await);
        if logs != self.last_logs.get() {
            self.last_logs.set(logs);
            on_logs(logs.0, logs.1);
        }
    }

    async fn interrupted(&self) -> SandboxExitDetail {
        // The runner is gone without a record: whatever it started may still run.
        self.runner.end_orphaned_work(&self.handle.attempt_dir).await;
        let mut exit = SandboxExitDetail {
            signal: Some("SIGKILL".to_owned()),
            timed_out: self.timed_out_by_backstop.get(),
            stdout_bytes: file_size(&self.stdout_path).await,
            stderr_bytes: file_size(&self.stderr_path).await,
            interrupted: Some(true),
            ..Default::default()
        };
        if self.opts.signal.aborted() {
            exit.cancelled = Some(true);
        }
        exit.result = parse_result(read_json(&join(&[&self.handle.attempt_dir, "result.json"])).await.as_ref());
        exit
    }

    /// The recorded exit; the backstop's SIGTERM, which a runner records as a cancel, is the timeout it stands for.
    async fn recorded(&self) -> Option<SandboxExitDetail> {
        let mut exit = read_sandbox_exit(&self.handle.attempt_dir).await?;
        if exit.cancelled == Some(true) && self.timed_out_by_backstop.get() && !self.opts.signal.aborted() {
            exit.timed_out = true;
            exit.cancelled = Some(false);
        }
        Some(exit)
    }

    async fn check(self: &Rc<Self>) {
        self.report_logs().await;
        if let Some(exit) = self.recorded().await {
            self.report_logs().await;
            self.finish(exit);
            return;
        }
        if !is_alive(&self.handle) {
            // exit.json is written just before the runner exits: read once more past that race.
            let exit = match self.recorded().await {
                Some(late) => late,
                None => self.interrupted().await,
            };
            self.finish(exit);
            return;
        }
        let backstop_at = self.opts.deadline_at.get_time() + (SANDBOX_KILL_GRACE_MS + SANDBOX_DEADLINE_BACKSTOP_MS) as f64;
        if self.runner.now() >= backstop_at && !self.killing.get() {
            self.timed_out_by_backstop.set(true);
            if let Some(logger) = &self.runner.logger {
                logger.warn("sandbox runner missed its deadline; killing it", json!({ "pid": self.handle.pid }));
            }
            self.start_kill();
        }
    }

    fn request(self: &Rc<Self>) {
        if self.done.get() {
            return;
        }
        if self.running.replace(true) {
            self.again.set(true);
            return;
        }
        self.cancel_timer();
        let me = self.clone();
        rt::spawn(async move {
            me.check().await;
            me.running.set(false);
            if me.done.get() {
                return;
            }
            if me.again.replace(false) {
                me.request();
                return;
            }
            let next = me.clone();
            let timer = me.runner.clock.set_timeout(Box::new(move || next.request()), DEFAULT_POLL_MS);
            *me.timer.borrow_mut() = Some(timer);
        })
        .detach();
    }
}

/// What [`create_sandbox_runner`] answers.
struct RunnerHandle(Rc<Runner>);
#[async_trait(?Send)]
impl SandboxRunner for RunnerHandle {
    async fn spawn(&self, request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        let runner = self.0.clone();
        rt::spawn(async move { runner.spawn(request).await }).await
    }
    async fn wait(&self, handle: &SandboxHandle, opts: SandboxWaitOptions) -> Result<SandboxExit> {
        Ok(Waiting::start(&self.0, handle, opts).await)
    }
    fn is_alive(&self, handle: &SandboxHandle) -> bool {
        is_alive(handle)
    }
    async fn read_handle(&self, attempt_dir: &str) -> Result<Option<SandboxHandle>> {
        let stored = read_json(&join(&[attempt_dir, "handle.json"])).await;
        let Some(record) = json::record(stored.as_ref()) else { return Ok(None) };
        let (Some(pid), Some(starttime)) = (int(record, "pid").filter(|pid| *pid > 0), int(record, "starttime")) else { return Ok(None) };
        Ok(Some(SandboxHandle { pid, starttime, attempt_dir: attempt_dir.to_owned() }))
    }
    async fn read_exit(&self, attempt_dir: &str) -> Result<Option<SandboxExit>> {
        Ok(read_sandbox_exit(attempt_dir).await)
    }
    async fn kill(&self, handle: &SandboxHandle) -> Result<()> {
        let (runner, handle) = (self.0.clone(), handle.clone());
        rt::spawn(async move { runner.kill(&handle).await }).await;
        Ok(())
    }
}

/// The sandbox runner. A started `spawn`, `wait` or `kill` runs to its end, awaited or not: its work goes through `rt::spawn`.
pub fn create_sandbox_runner(options: SandboxRunnerOptions) -> Rc<dyn DetailedSandboxRunner> {
    Rc::new(RunnerHandle(Rc::new(Runner {
        clock: options.clock.unwrap_or_else(|| Rc::new(RealClock)),
        logger: options.logger,
        tmp_dir: options.appdir_tmp.unwrap_or_else(default_sandbox_tmp_dir),
        own_exits: RefCell::default(),
    })))
}
