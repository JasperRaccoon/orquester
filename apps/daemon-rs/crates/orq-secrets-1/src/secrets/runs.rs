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
use super::service::{ResolvedRunSecrets, SecretsError, SecretsLogger, SecretsService, invalid, refused};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxDetachSpec, BoxNoParams, BoxOs, BoxProcReleaseParams, BoxProcSignalParams, SECRET_MIN_MASKED_LENGTH, SECRET_NAME_PATTERN,
    SECRET_RUN_DEFAULT_TIMEOUT_MINUTES, SECRET_RUN_MAX_ENV, SECRET_RUN_MAX_ENV_VALUE_BYTES, SECRET_RUN_MAX_SECRETS, SECRET_RUN_MAX_TIMEOUT_MINUTES,
    SECRET_RUN_MAX_WAIT_MS, SECRET_RUN_OUTPUT_TAIL_BYTES, SECRET_RUNS_MAX_RUNNING_PER_CHAT, SecretRunShape, SecretRunStatus, SecretRunSummary,
    SecretsErrorCode, box_methods, secret_command_problem, secret_run_env_name_problem,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxExecOptions, BoxProcess, BoxProcessExt, BoxRequestOptions};
use orq_config_3::config_pkg::StoredSecret;
use orq_contracts_1::mcp::daemon_api_contract::SecretRunApproval;
use rt::abort::AbortSignal;
use rt::env::Env;
use rt::events::Subscription;
use rt::json::{self, Value};
use rt::process::{self, SIGKILL, SIGTERM, Signal, SpawnOptions, Stdio};
use rt::promise::Deferred;
use rt::stream::Bytes;
use rt::time::Timer;
use rt::{Error, LocalBoxFuture, Result, base64, buffer, date, fs, num, path, str16, uri};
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
/// Bytes `start..end` are a spelling of `name`'s value.
struct Span<'n> {
    start: usize,
    end: usize,
    name: &'n str,
}

impl Masker {
    /// `bytes` as text, masked. `running`: more may follow, so an end that could be the start of a value is held back. `cut`: bytes before these were
    /// dropped, so a start that could be the end of a value is dropped too. A complete value at either place is masked, not cut.
    pub fn mask(&self, bytes: &[u8], running: bool, cut: bool) -> String {
        let mut found: Vec<Span> = vec![];
        for needle in &self.needles {
            let mut from = 0;
            while let Some(at) = buffer::index_of(bytes, &needle.bytes, from) {
                found.push(Span { start: at, end: at + needle.bytes.len(), name: &needle.name });
                from = at + 1;
            }
        }
        found.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        // Overlapping matches merge: two values that share bytes are masked as one span.
        let mut spans: Vec<Span> = vec![];
        for matched in found {
            match spans.last_mut() {
                Some(last) if matched.start < last.end => last.end = last.end.max(matched.end),
                _ => spans.push(matched),
            }
        }
        // A cut tail may begin inside a value: what could be the end of one is not shown.
        let from = if cut { bytes.len().min(self.max_bytes.saturating_sub(1)) } else { 0 };
        // A running run's last bytes may be the start of a value whose rest has not arrived.
        let mut hold = 0;
        if running {
            for needle in &self.needles {
                let longest = (needle.bytes.len() - 1).min(bytes.len());
                if let Some(size) = (hold + 1..=longest).rev().find(|size| bytes.ends_with(&needle.bytes[..*size])) {
                    hold = size;
                }
            }
        }
        let to = from.max(bytes.len() - hold);
        // Only `from..to` is shown; a complete value reaching over either limit is masked whole, never cut.
        let mut joined: Vec<u8> = vec![];
        let mut at = from;
        for span in spans.iter().filter(|span| span.end > from && span.start < to) {
            joined.extend_from_slice(&bytes[at..at.max(span.start)]);
            joined.extend_from_slice(format!("«secret:{}»", span.name).as_bytes());
            at = span.end;
        }
        joined.extend_from_slice(&bytes[at..at.max(to)]);
        // A cut start may also be inside a UTF-8 character.
        let start = if cut { joined.iter().take(3).take_while(|byte| **byte & 0xc0 == 0x80).count() } else { 0 };
        buffer::to_utf8(&joined[start..])
    }
}

/// The base64 characters that depend only on `bytes`, wherever they sit in a longer base64 text.
fn embedded_base64(bytes: &[u8]) -> Vec<String> {
    let mut out = vec![];
    // Characters before `first` mix in the bytes before the value; after `last`, the bytes after it.
    for (shift, first) in [(0, 0), (1, 2), (2, 3)] {
        let encoded = base64::encode([&[0, 0][..shift], bytes].concat());
        let last = (shift + bytes.len()) / 3 * 4;
        let middle = encoded.get(first..last).unwrap_or_default();
        if middle.len() >= 8 {
            out.push(middle.to_owned());
            out.push(middle.replace('+', "-").replace('/', "_"));
        }
    }
    out
}

/// Every spelling of `value` a command might print it in.
fn spellings(value: &str) -> IndexSet<String> {
    let mut out = IndexSet::new();
    let mut add = |text: &str| {
        if str16::len(text) >= SECRET_MIN_MASKED_LENGTH {
            out.insert(text.to_owned());
        }
    };
    for form in IndexSet::from([value, str16::trim(value)]) {
        if str16::len(form) < SECRET_MIN_MASKED_LENGTH {
            continue;
        }
        let bytes = form.as_bytes();
        let encoded = base64::encode(bytes);
        let hex = buffer::to_hex(bytes);
        let quoted = json::quote(form);
        add(form);
        add(&encoded);
        add(encoded.trim_end_matches('='));
        add(&base64::encode_url(bytes));
        add(&hex);
        add(&hex.to_uppercase());
        add(&uri::encode_uri_component(form));
        add(&quoted[1..quoted.len() - 1]);
        embedded_base64(bytes).iter().for_each(|middle| add(middle));
    }
    out
}

/// The masker of `values` (name → value).
pub fn create_masker(values: &IndexMap<String, String>) -> Masker {
    let mut names: Vec<&String> = values.keys().collect();
    rt::sort::sort(&mut names);
    let mut needles: Vec<Needle> = vec![];
    for name in names {
        needles.extend(spellings(&values[name]).into_iter().map(|spelling| Needle { bytes: spelling.into_bytes(), name: name.clone() }));
    }
    needles.sort_by_key(|needle| std::cmp::Reverse(needle.bytes.len()));
    let max_bytes = needles.first().map_or(0, |needle| needle.bytes.len());
    Masker { needles, max_bytes }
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
    let fields = body.as_object().ok_or_else(|| invalid("The request body must be a JSON object."))?;
    let secrets = fields.get("secrets").and_then(Value::as_array).filter(|secrets| !secrets.is_empty());
    let secrets = secrets.ok_or_else(|| invalid("Name at least one secret."))?;
    if secrets.len() > SECRET_RUN_MAX_SECRETS {
        return Err(invalid(format!("A run receives at most {SECRET_RUN_MAX_SECRETS} secrets.")));
    }
    let mut names: Vec<String> = vec![];
    for name in secrets {
        let Some(name) = name.as_str().filter(|name| SECRET_NAME_PATTERN.test(name)) else {
            return Err(invalid("Each secret is named by its name (capital letters, digits and _)."));
        };
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    let command = fields.get("command").and_then(Value::as_str).ok_or_else(|| invalid("command must be a string."))?;
    if let Some(problem) = secret_command_problem(command) {
        return Err(invalid(problem));
    }
    let machine_id = match fields.get("machineId") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() && str16::len(id) <= 200 => Some(id.clone()),
        Some(_) => return Err(invalid("machineId must be a machine id, or null for the Orquester host.")),
    };
    let cwd = match fields.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(cwd)) if cwd.is_empty() => None,
        Some(Value::String(cwd)) if str16::len(cwd) <= 4096 && !cwd.contains('\0') => Some(cwd.clone()),
        Some(_) => return Err(invalid("cwd must be a path.")),
    };
    // A `..` would let a directory that matches an allowed one name any other.
    if cwd.as_deref().is_some_and(|cwd| cwd.split(['\\', '/']).any(|part| part == "..")) {
        return Err(invalid("cwd may not contain '..'."));
    }
    let mut env = IndexMap::new();
    match fields.get("env") {
        None | Some(Value::Null) => {}
        Some(Value::Object(entries)) => {
            if entries.len() > SECRET_RUN_MAX_ENV {
                return Err(invalid(format!("A run sets at most {SECRET_RUN_MAX_ENV} plain variables.")));
            }
            for (name, value) in entries {
                if let Some(problem) = secret_run_env_name_problem(name) {
                    return Err(invalid(problem));
                }
                if names.contains(name) {
                    return Err(invalid(format!("{name} is one of the run's secrets; it cannot also be a plain variable.")));
                }
                let Some(value) = value.as_str().filter(|value| !value.contains('\0')) else {
                    return Err(invalid(format!("{name}'s value must be text.")));
                };
                if value.len() > SECRET_RUN_MAX_ENV_VALUE_BYTES {
                    return Err(invalid(format!("{name}'s value is over {} KiB.", SECRET_RUN_MAX_ENV_VALUE_BYTES / 1024)));
                }
                env.insert(name.clone(), value.to_owned());
            }
        }
        Some(_) => return Err(invalid("env must be an object of names to values.")),
    }
    let timeout_minutes = match fields.get("timeoutMinutes") {
        None | Some(Value::Null) => Some(SECRET_RUN_DEFAULT_TIMEOUT_MINUTES),
        Some(timeout) => json::num(timeout)
            .filter(|timeout| num::is_integer(*timeout) && *timeout >= 1.0 && *timeout <= SECRET_RUN_MAX_TIMEOUT_MINUTES as f64)
            .map(|timeout| timeout as i64),
    };
    let Some(timeout_minutes) = timeout_minutes else {
        return Err(invalid(format!("timeoutMinutes must be a whole number from 1 to {SECRET_RUN_MAX_TIMEOUT_MINUTES}.")));
    };
    Ok(CheckedStart { names, command: command.to_owned(), machine_id, cwd, env, timeout_minutes })
}

fn is_inside(root: &str, path: &str) -> bool {
    let rel = path::relative(root, path);
    rel.is_empty() || !(rel == ".." || rel.starts_with("../") || path::is_absolute(&rel))
}

/// The daemon's environment without Orquester's own variables (tokens, paths of its appdir).
fn default_host_env() -> Env {
    let own = rt::re!(r"^ORQUESTER_", "i");
    process::env().into_iter().filter(|(key, _)| !own.test(key)).collect()
}

async fn default_host_shell() -> SecretRunHostShell {
    for bash in ["/bin/bash", "/usr/bin/bash", "/usr/local/bin/bash", "/opt/homebrew/bin/bash"] {
        // No profile or rc file: what runs is the command, not whatever a dotfile says (agents can write those).
        if fs::stat(bash).await.is_ok_and(|stats| stats.is_file()) {
            return SecretRunHostShell { command: bash.into(), args: Rc::new(|command| ["--noprofile", "--norc", "-c", command].map(str::to_owned).into()) };
        }
    }
    SecretRunHostShell { command: "/bin/sh".into(), args: Rc::new(|command| ["-c", command].map(str::to_owned).into()) }
}

/// The program and its arguments that run `command` on a machine.
fn machine_argv(os: BoxOs, command: &str) -> (&'static str, Vec<String>) {
    if os == BoxOs::Win32 {
        let command = format!("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; {command}");
        let args = ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &command];
        return ("powershell.exe", args.map(str::to_owned).into());
    }
    // A login shell: the machine user's profile (PATH additions of installed toolchains) applies.
    ("bash", ["-lc", command].map(str::to_owned).into())
}

// The engine

/// Whether any process of group `pgid` is alive.
fn group_alive(pgid: i64) -> bool {
    match process::kill(-pgid, Signal::NONE) {
        Ok(()) => true,
        Err(error) => error.code() == Some("EPERM"),
    }
}

/// A group that is gone is ignored.
fn signal_group(pgid: i64, signal: Signal) {
    _ = process::kill(-pgid, signal);
}

/// 502 `RUN_FAILED`.
fn not_started(target: &str, reason: &str) -> Error {
    refused(502, SecretsErrorCode::RunFailed, format!("The command could not be started{target}: {}", str16::slice(reason, 0, 200)))
}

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
        let clock = deps.clock.clone().unwrap_or_else(|| Rc::new(SystemClock));
        let runs = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            clock,
            runs: RefCell::default(),
            starting: RefCell::default(),
            host_groups: RefCell::default(),
            pending_kills: RefCell::default(),
            starting_runs: RefCell::default(),
            closed_chats: RefCell::default(),
            links_subscription: RefCell::default(),
            stopped: Cell::new(false),
        });
        if let Some(links) = runs.deps.links.clone() {
            let this = runs.this.clone();
            let subscription = links.on_connect(Rc::new(move |connection| {
                if let Some(runs) = this.upgrade() {
                    rt::spawn(runs.sweep(connection)).detach();
                }
            }));
            *runs.links_subscription.borrow_mut() = Some(subscription);
            for connection in links.connected() {
                rt::spawn(runs.clone().sweep(connection)).detach();
            }
        }
        runs
    }

    /// Start a run. Refused ([`SecretsError`]): a malformed request; a secret that does not resolve for the caller's project; a run no allowed command of
    /// every secret lets go (unless `approved`); a machine the caller may not use for commands; the chat's running-runs limit. Once polled it runs to
    /// its end even if the future is dropped: a started process is always followed.
    pub async fn start(&self, input: StartSecretRun) -> Result<SecretRunSummary> {
        let this = self.shared();
        rt::spawn(async move { this.run_start(input).await }).await
    }

    fn shared(&self) -> Rc<Self> {
        self.this.upgrade().expect("a borrowed engine is alive")
    }

    async fn run_start(self: Rc<Self>, input: StartSecretRun) -> Result<SecretRunSummary> {
        if self.stopped.get() {
            return Err(refused(503, SecretsErrorCode::SecretsUnavailable, "Orquester is stopping; start the run again once it is back."));
        }
        let checked = check_start(&input.body)?;
        let shape = SecretRunShape {
            command: checked.command.clone(),
            machine_id: checked.machine_id.clone(),
            cwd: checked.cwd.clone(),
            env_names: checked.env.keys().cloned().collect(),
            project_path: input.project_path.clone(),
        };
        let resolved = self.deps.secrets.resolve_for_run(&checked.names, input.project_path.as_deref()).await?;
        if input.approved.is_none() && !self.deps.secrets.allows(&resolved.secrets, &shape) {
            return Err(refused(
                403,
                SecretsErrorCode::CommandNotAllowed,
                "No allowed command of every secret it names lets this run go as asked (command, machine, directory and plain variables). Only the owner's approval card can run it (run_with_secrets asks for it).",
            ));
        }
        let chat = input.thread_id.as_deref();
        if let Some(chat) = chat {
            let running = self.runs.borrow().values().filter(|run| run.running.get() && run.summary.borrow().thread_id.as_deref() == Some(chat)).count();
            let mut starting = self.starting.borrow_mut();
            let in_flight = starting.get(chat).copied().unwrap_or(0);
            if running + in_flight >= SECRET_RUNS_MAX_RUNNING_PER_CHAT {
                let message = format!("This chat already has {SECRET_RUNS_MAX_RUNNING_PER_CHAT} runs going; wait for one to end or cancel one.");
                return Err(refused(409, SecretsErrorCode::RunLimit, message));
            }
            starting.insert(chat.to_owned(), in_flight + 1);
        }
        let started = self.start_process(&input, &checked, &resolved.values).await;
        if let Some(chat) = chat {
            let mut starting = self.starting.borrow_mut();
            match starting.get(chat).copied().unwrap_or(1) - 1 {
                0 => _ = starting.shift_remove(chat),
                left => _ = starting.insert(chat.to_owned(), left),
            }
        }
        let run = started?;
        self.prune();
        // Orquester began stopping, or the chat closed, while it started: it stops at once.
        if self.stopped.get() || chat.is_some_and(|chat| self.closed_chats.borrow().contains(chat)) {
            let problem = if self.stopped.get() { "Orquester stopped while it started." } else { "Its chat closed while it started." };
            self.end(&run, SecretRunStatus::Cancelled, Some(problem), None);
            return Ok(self.view(&run));
        }
        // The time limit.
        let (this, limited) = (self.clone(), run.clone());
        let deadline = self.clock.set_timer(Box::new(move || this.end(&limited, SecretRunStatus::TimedOut, None, None)), checked.timeout_minutes * 60_000);
        let dispose = run.dispose.borrow().clone();
        let (clock, timer) = (self.clock.clone(), deadline.clone());
        *run.dispose.borrow_mut() = Rc::new(move || {
            clock.clear_timer(&timer);
            dispose();
        });
        // It may have ended already (a command that exits at once).
        if !run.running.get() {
            self.clock.clear_timer(&deadline);
        }
        let secret_ids: Vec<String> = resolved.secrets.iter().map(|secret| secret.id.clone()).collect();
        if input.approved.as_ref().is_some_and(|approved| approved.remember) {
            let remembered = self.deps.secrets.remember_command(&secret_ids, &shape).await;
            run.summary.borrow_mut().remembered = Some(remembered);
        }
        let secrets = self.deps.secrets.clone();
        rt::spawn(async move { secrets.mark_used(&secret_ids, &shape).await }).detach();
        Ok(self.view(&run))
    }

    /// The started run, listed.
    async fn start_process(self: &Rc<Self>, input: &StartSecretRun, checked: &CheckedStart, values: &IndexMap<String, String>) -> Result<Rc<Run>> {
        let run_id = match &self.deps.new_id {
            Some(new_id) => new_id(),
            None => format!("{RUN_ID_PREFIX}{}", base64::encode_url(rt::crypto::random_bytes(12))),
        };
        let started_ms = self.clock.now();
        let mut env = checked.env.clone();
        env.extend(values.clone());
        if checked.machine_id.is_some() {
            self.starting_runs.borrow_mut().insert(run_id.clone());
        }
        let started = match checked.machine_id.as_deref() {
            None => self.start_on_host(&run_id, input, checked, env, started_ms).await,
            Some(machine_id) => self.start_on_machine(&run_id, input, checked, machine_id, env, started_ms).await,
        };
        if let Ok(run) = &started {
            *run.masker.borrow_mut() = Rc::new(create_masker(values));
            self.runs.borrow_mut().insert(run_id.clone(), run.clone());
        }
        self.starting_runs.borrow_mut().shift_remove(&run_id);
        started
    }

    /// A run as `thread_id` may read it (`None`: the owner, any run), after waiting up to `wait_ms` (at most `SECRET_RUN_MAX_WAIT_MS`) for its end. 404
    /// for another chat's run.
    pub async fn read(&self, run_id: &str, thread_id: Option<&str>, wait_ms: i64, signal: Option<AbortSignal>) -> Result<SecretRunSummary> {
        let run = self.visible(run_id, thread_id)?;
        let wait = wait_ms.clamp(0, SECRET_RUN_MAX_WAIT_MS);
        if wait > 0 && run.running.get() {
            self.wait_for_end(&run, wait, signal).await;
        }
        Ok(self.view(&run))
    }

    /// Stop a running run (its own chat, or the owner). Stopping a finished one answers it as it is.
    pub fn cancel(&self, run_id: &str, thread_id: Option<&str>) -> Result<SecretRunSummary> {
        let run = self.visible(run_id, thread_id)?;
        if run.running.get() {
            self.end(&run, SecretRunStatus::Cancelled, None, None);
        }
        Ok(self.view(&run))
    }

    /// A chat closed: its running runs stop.
    pub fn chat_closed(&self, thread_id: &str) {
        {
            let mut closed = self.closed_chats.borrow_mut();
            closed.insert(thread_id.to_owned());
            // Only a start in flight needs it: keep the set small.
            if closed.len() > 1000 {
                closed.shift_remove_index(0);
            }
        }
        for run in self.running_runs() {
            if run.running.get() && run.summary.borrow().thread_id.as_deref() == Some(thread_id) {
                self.end(&run, SecretRunStatus::Cancelled, None, None);
            }
        }
    }

    /// Every running run stops (the plugin was turned off).
    pub fn stop_all(&self, problem: &str) {
        for run in self.running_runs() {
            self.end(&run, SecretRunStatus::Cancelled, Some(problem), None);
        }
    }

    /// Orquester stops: every running run is stopped; host process groups get SIGTERM, a short wait, then SIGKILL (nothing is left holding the secrets).
    /// Machine runs are told to stop; one that cannot be told is stopped by the next daemon's sweep when its machine connects.
    pub async fn shutdown(&self) {
        self.stopped.set(true);
        if let Some(subscription) = self.links_subscription.take() {
            subscription.off();
        }
        self.stop_all("Orquester stopped while it ran.");
        let groups = || self.host_groups.borrow().clone();
        groups().into_iter().for_each(|pgid| signal_group(pgid, SIGTERM));
        if groups().into_iter().any(group_alive) {
            rt::time::sleep(SHUTDOWN_GRACE_MS).await;
        }
        groups().into_iter().filter(|pgid| group_alive(*pgid)).for_each(|pgid| signal_group(pgid, SIGKILL));
        self.host_groups.borrow_mut().clear();
    }

    fn running_runs(&self) -> Vec<Rc<Run>> {
        self.runs.borrow().values().filter(|run| run.running.get()).cloned().collect()
    }

    fn visible(&self, run_id: &str, thread_id: Option<&str>) -> Result<Rc<Run>> {
        let run = self.runs.borrow().get(run_id).cloned();
        run.filter(|run| thread_id.is_none() || run.summary.borrow().thread_id.as_deref() == thread_id).ok_or_else(|| {
            refused(404, SecretsErrorCode::RunNotFound, "No such run in this chat (runs are kept for a day, and not across an Orquester restart).")
        })
    }

    fn view(&self, run: &Run) -> SecretRunSummary {
        let bytes = run.chunks.borrow().concat();
        let tail = &bytes[bytes.len().saturating_sub(SECRET_RUN_OUTPUT_TAIL_BYTES)..];
        let cut = run.total.get() > tail.len() as i64;
        let output = run.masker.borrow().mask(tail, run.running.get(), cut);
        SecretRunSummary { output, output_bytes: run.total.get(), ..run.summary.borrow().clone() }
    }

    fn new_run(run_id: &str, input: &StartSecretRun, checked: &CheckedStart, machine_name: &str, cwd: Option<String>, started_ms: i64) -> Rc<Run> {
        Rc::new(Run {
            summary: RefCell::new(SecretRunSummary {
                run_id: run_id.to_owned(),
                thread_id: input.thread_id.clone(),
                secrets: checked.names.clone(),
                command: checked.command.clone(),
                machine_id: checked.machine_id.clone(),
                machine_name: machine_name.to_owned(),
                cwd,
                status: SecretRunStatus::Running,
                exit_code: None,
                signal: None,
                started_at: date::iso(started_ms),
                finished_at: None,
                deadline_at: date::iso(started_ms + checked.timeout_minutes * 60_000),
                output: String::new(),
                output_bytes: 0,
                problem: None,
                remembered: None,
            }),
            masker: RefCell::new(Rc::new(create_masker(&IndexMap::new()))),
            chunks: RefCell::default(),
            held: Cell::new(0),
            total: Cell::new(0),
            running: Cell::new(true),
            waiters: RefCell::default(),
            next_waiter: Cell::new(0),
            stop: RefCell::new(Rc::new(|_| {})),
            dispose: RefCell::new(Rc::new(|| {})),
            finished_at_ms: Cell::new(None),
        })
    }

    fn push(&self, run: &Run, bytes: &Bytes) {
        if !run.running.get() || bytes.is_empty() {
            return;
        }
        run.total.set(run.total.get() + bytes.len() as i64);
        {
            let mut chunks = run.chunks.borrow_mut();
            chunks.push(bytes.clone());
            run.held.set(run.held.get() + bytes.len());
            if run.held.get() >= SECRET_RUN_OUTPUT_TAIL_BYTES * 2 {
                let held = chunks.concat();
                let tail = Bytes::copy_from_slice(&held[held.len() - SECRET_RUN_OUTPUT_TAIL_BYTES..]);
                run.held.set(tail.len());
                *chunks = vec![tail];
            }
        }
        wake(run);
    }

    /// The run ended (exit) or is ended (cancel, time limit, lost). Idempotent: the first end wins.
    fn end(&self, run: &Run, status: SecretRunStatus, problem: Option<&str>, exit: Option<(Option<i64>, Option<String>)>) {
        if !run.running.get() {
            return;
        }
        run.running.set(false);
        let finished_at_ms = self.clock.now();
        run.finished_at_ms.set(Some(finished_at_ms));
        {
            let mut summary = run.summary.borrow_mut();
            summary.status = status;
            if let Some((code, signal)) = exit {
                summary.exit_code = code;
                summary.signal = signal;
            }
            if let Some(problem) = json::non_empty(problem) {
                summary.problem = Some(problem.to_owned());
            }
            summary.finished_at = Some(date::iso(finished_at_ms));
        }
        if matches!(status, SecretRunStatus::Cancelled | SecretRunStatus::TimedOut | SecretRunStatus::Lost) {
            let stop = run.stop.borrow().clone();
            stop(SIGTERM);
        }
        let dispose = run.dispose.borrow().clone();
        dispose();
        wake(run);
    }

    fn exited(&self, run: &Run, code: Option<i64>, signal: Option<String>) {
        let status = if code == Some(0) { SecretRunStatus::Succeeded } else { SecretRunStatus::Failed };
        self.end(run, status, None, Some((code, signal)));
    }

    async fn wait_for_end(&self, run: &Rc<Run>, ms: i64, signal: Option<AbortSignal>) {
        if !run.running.get() || signal.as_ref().is_some_and(AbortSignal::aborted) {
            return;
        }
        let ended = Deferred::new();
        let finish = ended.clone();
        let timer = self.clock.set_timer(Box::new(move || _ = finish.resolve(())), ms);
        let id = run.next_waiter.get();
        run.next_waiter.set(id + 1);
        let (finish, watched) = (ended.clone(), Rc::downgrade(run));
        let check = move || {
            if watched.upgrade().is_none_or(|run| !run.running.get()) {
                finish.resolve(());
            }
        };
        run.waiters.borrow_mut().insert(id, Rc::new(check));
        let finish = ended.clone();
        let abort = signal.map(|signal| {
            let listener = signal.on_abort(move |_| _ = finish.resolve(()));
            (signal, listener)
        });
        let _wait = Wait { run, id, clock: self.clock.clone(), timer, abort };
        ended.promise().await;
    }

    /// Finished runs past their time, and the oldest beyond the cap, are forgotten.
    fn prune(&self) {
        let now = self.clock.now();
        let mut runs = self.runs.borrow_mut();
        runs.retain(|_, run| run.running.get() || run.finished_at_ms.get().is_none_or(|finished| now - finished <= FINISHED_RUN_TTL_MS));
        let finished = runs.iter().filter(|(_, run)| !run.running.get());
        let mut left: Vec<(i64, String)> = finished.map(|(id, run)| (run.finished_at_ms.get().unwrap_or(0), id.clone())).collect();
        left.sort_by_key(|(finished, _)| *finished);
        let excess = left.len().saturating_sub(FINISHED_RUNS_KEPT);
        for (_, id) in &left[..excess] {
            runs.shift_remove(id);
        }
    }

    // The host

    async fn start_on_host(
        self: &Rc<Self>,
        run_id: &str,
        input: &StartSecretRun,
        checked: &CheckedStart,
        env: IndexMap<String, String>,
        started_ms: i64,
    ) -> Result<Rc<Run>> {
        let Some(project_path) = &input.project_path else {
            return Err(invalid("A chat with no project runs commands with secrets on one of the owner's machines only (machine_id)."));
        };
        let project = self.deps.secrets.resolve_project_path(&project_path.as_str().into()).await?;
        let root = fs::realpath(&project).await?;
        let mut cwd = root.clone();
        if let Some(asked) = &checked.cwd {
            let wanted = if path::is_absolute(asked) { asked.clone() } else { path::resolve(&[&project, asked]) };
            let Ok(real) = fs::realpath(&wanted).await else {
                return Err(invalid("cwd does not exist."));
            };
            if !is_inside(&root, &real) {
                return Err(invalid("On the Orquester host a run's cwd must be inside the chat's project."));
            }
            if !fs::stat(&real).await?.is_directory() {
                return Err(invalid("cwd is not a directory."));
            }
            cwd = real;
        }
        let shell = match &self.deps.host_shell {
            Some(host_shell) => host_shell().await?,
            None => default_host_shell().await,
        };
        let run = Self::new_run(run_id, input, checked, HOST_TARGET_NAME, Some(cwd.clone()), started_ms);
        let mut environment = self.deps.host_env.as_ref().map_or_else(default_host_env, |host_env| host_env());
        environment.extend(env);
        let options = SpawnOptions {
            cwd: Some(cwd),
            env: Some(environment),
            stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
            // Its own process group: a stop reaches everything it started.
            detached: true,
            ..Default::default()
        };
        let child = process::spawn(&shell.command, &(shell.args)(&checked.command), options).map_err(|error| not_started("", error.message()))?;
        let Some(pgid) = child.pid else {
            let reason = child.spawned().await.err();
            return Err(not_started("", reason.as_ref().map_or("no process", Error::message)));
        };
        // Everything is listened to before the first await: a command that exits at once loses nothing.
        self.host_groups.borrow_mut().insert(pgid);
        let host = Rc::new(HostRun {
            engine: self.this.clone(),
            run: Rc::downgrade(&run),
            pgid,
            watching: Cell::new(false),
            open: Cell::new(2),
            exit: RefCell::default(),
            drain: RefCell::default(),
        });
        let stopped = host.clone();
        *run.stop.borrow_mut() = Rc::new(move |signal| stopped.stop_group(signal));
        let mut data = vec![];
        for stream in [child.stdout(), child.stderr()] {
            let (engine, run) = (self.clone(), run.clone());
            data.push(stream.on_data(move |chunk| engine.push(&run, chunk)));
            let host = host.clone();
            stream.once_close(move || host.stream_ended());
        }
        let ended = host.clone();
        child.once_exit(move |code, signal| ended.exited(code, signal.map(|signal| signal.name().to_owned())));
        child.on_error(|_| {});
        *run.dispose.borrow_mut() = Rc::new(move || data.iter().for_each(Subscription::off));
        if let Err(error) = child.spawned().await {
            return Err(not_started("", error.message()));
        }
        Ok(run)
    }

    // A machine

    /// Send `signal` to a machine process; one that cannot be reached now is stopped when its link is back.
    fn signal_machine(self: &Rc<Self>, connection: &Rc<dyn BoxConnection>, proc_id: &str, signal: Signal) {
        if !connection.connected() {
            self.kill_later(connection.box_id(), proc_id);
            return;
        }
        let (this, connection, proc_id) = (self.clone(), connection.clone(), proc_id.to_owned());
        rt::spawn(async move { this.signal_or_later(&connection, &proc_id, signal).await }).detach();
    }

    async fn signal_or_later(&self, connection: &Rc<dyn BoxConnection>, proc_id: &str, signal: Signal) {
        let params = BoxProcSignalParams { proc_id: proc_id.to_owned(), signal: signal.name().to_owned() };
        if connection.request(box_methods::ProcSignal, params, BoxRequestOptions::default()).await.is_err() {
            self.kill_later(connection.box_id(), proc_id);
        }
    }

    fn kill_later(&self, box_id: &str, proc_id: &str) {
        self.pending_kills.borrow_mut().entry(box_id.to_owned()).or_default().insert(proc_id.to_owned());
    }

    /// Free a machine process's buffer (its unmasked output) once it has exited: the machine refuses to release a running one. `proc`: a followed
    /// handle of it (its exit is awaited), or `None` when it has exited already.
    fn release_when_exited(self: &Rc<Self>, connection: &Rc<dyn BoxConnection>, proc_id: &str, proc: Option<&Rc<dyn BoxProcess>>) {
        let Some(proc) = proc.filter(|proc| proc.exit_code().is_none() && proc.signal_code().is_none()) else {
            release(connection, proc_id);
            return;
        };
        proc.on_error(|_| {});
        let (link, id) = (connection.clone(), proc_id.to_owned());
        proc.once_exit(move |_, _| release(&link, &id));
        // The link dropped first: the next connect's sweep stops and releases it.
        let (this, box_id, id) = (self.this.clone(), connection.box_id().to_owned(), proc_id.to_owned());
        proc.once_detached(move || {
            if let Some(this) = this.upgrade() {
                this.kill_later(&box_id, &id);
            }
        });
    }

    /// A link connected: stop and release every run process there that no run follows or is starting: the ones a stop could not reach, and the ones of
    /// an earlier daemon life.
    async fn sweep(self: Rc<Self>, connection: Rc<dyn BoxConnection>) {
        if self.stopped.get() {
            return;
        }
        let box_id = connection.box_id();
        let pending = self.pending_kills.borrow_mut().shift_remove(box_id);
        let Ok(listed) = connection.request(box_methods::ProcList, BoxNoParams {}, BoxRequestOptions::default()).await else {
            for proc_id in pending.into_iter().flatten() {
                self.kill_later(box_id, &proc_id);
            }
            return;
        };
        for proc in listed {
            let proc_id = proc.proc_id.as_str();
            let followed = self.runs.borrow().get(proc_id).is_some_and(|run| run.running.get());
            if !proc_id.starts_with(RUN_ID_PREFIX) || self.starting_runs.borrow().contains(proc_id) || followed {
                continue;
            }
            if !proc.running {
                self.release_when_exited(&connection, proc_id, None);
                continue;
            }
            // Followed from its end (no output wanted): its exit says when the buffer can go.
            match connection.attach(proc_id, proc.output_bytes) {
                Ok(handle) => self.release_when_exited(&connection, proc_id, Some(&handle)),
                Err(_) => self.kill_later(box_id, proc_id),
            }
            self.signal_or_later(&connection, proc_id, SIGKILL).await;
        }
    }

    async fn start_on_machine(
        self: &Rc<Self>,
        run_id: &str,
        input: &StartSecretRun,
        checked: &CheckedStart,
        machine_id: &str,
        env: IndexMap<String, String>,
        started_ms: i64,
    ) -> Result<Rc<Run>> {
        let Some(port) = (self.deps.machines)() else {
            return Err(refused(409, SecretsErrorCode::MachineUnavailable, "Machines are not available right now."));
        };
        let SecretRunMachine { name, connection } = port.for_run(machine_id, input.thread_id.as_deref())?;
        let (command, args) = machine_argv(connection.sys().os, &checked.command);
        let run = Self::new_run(run_id, input, checked, &name, checked.cwd.clone(), started_ms);
        let options = BoxExecOptions {
            command: command.to_owned(),
            args,
            cwd: checked.cwd.clone(),
            env: Some(env),
            detach: Some(BoxDetachSpec { proc_id: run_id.to_owned(), buffer_bytes: None }),
            ..Default::default()
        };
        let target = format!(" on {name}");
        let spawned = connection.exec(options).map_err(|error| not_started(&target, error.message()))?;
        let machine = Rc::new(MachineRun {
            engine: self.this.clone(),
            run: Rc::downgrade(&run),
            connection,
            name,
            run_id: run_id.to_owned(),
            received: Cell::new(0),
            current: RefCell::new(spawned.clone()),
            unfollow: RefCell::new(Rc::new(|| {})),
            reconnect: RefCell::default(),
            stopping: Cell::new(false),
        });
        let stopped = machine.clone();
        *run.stop.borrow_mut() = Rc::new(move |signal| stopped.stop(signal));
        // The spawn report (or an immediate failure) decides the answer; output before it is the run's too.
        let report: Deferred<Option<Error>> = Deferred::new();
        let done = report.clone();
        let timer = self.clock.set_timer(Box::new(move || _ = done.resolve(None)), SPAWN_REPORT_MS);
        let (started, failed, ended) = (report.clone(), report.clone(), report.clone());
        let listeners = [
            spawned.once_spawn(move || _ = started.resolve(None)),
            spawned.once_error(move |error| _ = failed.resolve(Some(error.clone()))),
            spawned.once_exit(move |_, _| _ = ended.resolve(None)),
        ];
        machine.follow(spawned);
        let failure = report.promise().await;
        self.clock.clear_timer(&timer);
        listeners.iter().for_each(Subscription::off);
        if let Some(failure) = failure {
            machine.unfollow();
            return Err(not_started(&target, failure.message()));
        }
        *run.dispose.borrow_mut() = Rc::new(move || {
            machine.unfollow();
            machine.stop_reconnect();
        });
        Ok(run)
    }
}

/// Calls the waiters there are now, in order.
fn wake(run: &Run) {
    let waiters: Vec<_> = run.waiters.borrow().values().cloned().collect();
    waiters.iter().for_each(|waiter| waiter());
}

/// Frees an exited machine process's buffer.
fn release(connection: &Rc<dyn BoxConnection>, proc_id: &str) {
    let (connection, params) = (connection.clone(), BoxProcReleaseParams { proc_id: proc_id.to_owned() });
    rt::spawn(async move { _ = connection.request(box_methods::ProcRelease, params, BoxRequestOptions::default()).await }).detach();
}

/// A read waiting for a run's end; dropping it undoes its timer and listeners.
struct Wait<'r> {
    run: &'r Run,
    id: u64,
    clock: Rc<dyn SecretRunsClock>,
    timer: SecretRunsTimer,
    abort: Option<(AbortSignal, u64)>,
}
impl Drop for Wait<'_> {
    fn drop(&mut self) {
        self.run.waiters.borrow_mut().shift_remove(&self.id);
        self.clock.clear_timer(&self.timer);
        if let Some((signal, listener)) = &self.abort {
            signal.off(*listener);
        }
    }
}

/// A run's process group on the host.
struct HostRun {
    engine: Weak<SecretRuns>,
    run: Weak<Run>,
    pgid: i64,
    /// [`Self::check`] is looking at the group.
    watching: Cell<bool>,
    /// Output streams not closed yet.
    open: Cell<usize>,
    exit: RefCell<Option<(Option<i64>, Option<String>)>>,
    drain: RefCell<Option<SecretRunsTimer>>,
}
impl HostRun {
    /// SIGTERM the group now, SIGKILL whatever is left of it after the grace period. The group is looked at every [`GROUP_CHECK_MS`] and let go as soon
    /// as it is empty, so its id (which the system may give to a new group) is never signalled long after.
    fn stop_group(self: &Rc<Self>, signal: Signal) {
        let Some(engine) = self.engine.upgrade() else { return };
        if !group_alive(self.pgid) {
            engine.host_groups.borrow_mut().shift_remove(&self.pgid);
            return;
        }
        signal_group(self.pgid, signal);
        if self.watching.replace(true) {
            return;
        }
        let kill_at = engine.clock.now() + KILL_GRACE_MS;
        self.clone().check_later(&engine, kill_at, signal == SIGKILL);
    }

    fn check_later(self: Rc<Self>, engine: &Rc<SecretRuns>, kill_at: i64, killed: bool) {
        let this = engine.clone();
        engine.clock.set_timer(Box::new(move || self.check(&this, kill_at, killed)), GROUP_CHECK_MS);
    }

    fn check(self: Rc<Self>, engine: &Rc<SecretRuns>, kill_at: i64, mut killed: bool) {
        if !group_alive(self.pgid) {
            engine.host_groups.borrow_mut().shift_remove(&self.pgid);
            return;
        }
        if !killed && engine.clock.now() >= kill_at {
            signal_group(self.pgid, SIGKILL);
            killed = true;
        }
        // Gone or not, stop looking a grace period after SIGKILL (shutdown still covers it).
        if killed && engine.clock.now() >= kill_at + KILL_GRACE_MS {
            return;
        }
        self.check_later(engine, kill_at, killed);
    }

    fn settle(self: &Rc<Self>) {
        let Some(engine) = self.engine.upgrade() else { return };
        if let Some(drain) = self.drain.take() {
            engine.clock.clear_timer(&drain);
        }
        let Some((code, signal)) = self.exit.borrow().clone() else { return };
        if let Some(run) = self.run.upgrade() {
            engine.exited(&run, code, signal);
        }
        // What the command left running in its group still holds the secrets: it goes too.
        self.stop_group(SIGTERM);
    }

    fn stream_ended(self: &Rc<Self>) {
        self.open.set(self.open.get().saturating_sub(1));
        if self.open.get() == 0 {
            self.settle();
        }
    }

    fn exited(self: &Rc<Self>, code: Option<i64>, signal: Option<String>) {
        *self.exit.borrow_mut() = Some((code, signal));
        if self.open.get() == 0 {
            self.settle();
        } else if let Some(engine) = self.engine.upgrade() {
            // Streams a grandchild keeps open must not hold the end.
            let this = self.clone();
            let drain = engine.clock.set_timer(Box::new(move || this.settle()), OUTPUT_DRAIN_MS);
            *self.drain.borrow_mut() = Some(drain);
        }
    }
}

/// A run's process on a machine, followed across dropped links.
struct MachineRun {
    engine: Weak<SecretRuns>,
    run: Weak<Run>,
    connection: Rc<dyn BoxConnection>,
    name: String,
    run_id: String,
    /// Output bytes seen.
    received: Cell<i64>,
    current: RefCell<Rc<dyn BoxProcess>>,
    unfollow: RefCell<Rc<dyn Fn()>>,
    /// Waiting for the link: the status listener and the time limit.
    reconnect: RefCell<Option<(Subscription, SecretRunsTimer)>>,
    /// The first stop was sent, and SIGKILL is due after the grace period.
    stopping: Cell<bool>,
}
impl MachineRun {
    fn stop(self: &Rc<Self>, signal: Signal) {
        let Some(engine) = self.engine.upgrade() else { return };
        if !self.stopping.replace(true) {
            // Its buffer on the machine (unmasked output) is freed once it has exited.
            if self.connection.connected() {
                let current = self.current.borrow().clone();
                engine.release_when_exited(&self.connection, &self.run_id, Some(&current));
            }
            // Whatever is left of it after the grace period goes.
            let (this, killer) = (self.clone(), engine.clone());
            engine.clock.set_timer(Box::new(move || killer.signal_machine(&this.connection, &this.run_id, SIGKILL)), KILL_GRACE_MS);
        }
        engine.signal_machine(&self.connection, &self.run_id, signal);
    }

    /// The engine and the run, while the run is known.
    fn live(&self) -> Option<(Rc<SecretRuns>, Rc<Run>)> {
        Some((self.engine.upgrade()?, self.run.upgrade()?))
    }

    fn lost(&self, problem: &str) {
        if let Some((engine, run)) = self.live() {
            engine.end(&run, SecretRunStatus::Lost, Some(problem), None);
        }
    }

    fn unfollow(&self) {
        let unfollow = self.unfollow.borrow().clone();
        unfollow();
    }

    fn stop_reconnect(&self) {
        let Some((status, timer)) = self.reconnect.take() else { return };
        status.off();
        if let Some(engine) = self.engine.upgrade() {
            engine.clock.clear_timer(&timer);
        }
    }

    fn follow(self: &Rc<Self>, proc: Rc<dyn BoxProcess>) {
        self.unfollow();
        *self.current.borrow_mut() = proc.clone();
        proc.on_error(|_| {});
        let listeners: Rc<RefCell<Vec<Subscription>>> = Rc::default();
        let followed = listeners.clone();
        let cleanup: Rc<dyn Fn()> = Rc::new(move || followed.take().iter().for_each(Subscription::off));
        let on_data = || {
            let this = self.clone();
            move |bytes: &Bytes| {
                this.received.set(this.received.get() + bytes.len() as i64);
                if let Some((engine, run)) = this.live() {
                    engine.push(&run, bytes);
                }
            }
        };
        let (this, clean) = (self.clone(), cleanup.clone());
        let on_exit = move |code: Option<i64>, signal: Option<&str>| {
            clean();
            if let Some((engine, run)) = this.live() {
                engine.exited(&run, code, signal.map(str::to_owned));
            }
            release(&this.connection, &this.run_id);
        };
        let (this, clean) = (self.clone(), cleanup.clone());
        let on_error = move |error: &Error| {
            clean();
            this.lost(&format!("The run failed on {}: {}", this.name, str16::slice(error.message(), 0, 200)));
        };
        let (this, clean) = (self.clone(), cleanup.clone());
        let on_detached = move || {
            clean();
            this.detached();
        };
        *listeners.borrow_mut() = vec![
            proc.stdout().on_data(on_data()),
            proc.stderr().on_data(on_data()),
            proc.on_exit(on_exit),
            proc.on_error(on_error),
            proc.on_detached(on_detached),
        ];
        *self.unfollow.borrow_mut() = cleanup;
    }

    /// The link dropped: follow again from the last byte seen once it is back; lost (and stopped there later) if it stays away.
    fn detached(self: &Rc<Self>) {
        let Some((engine, run)) = self.live() else { return };
        if !run.running.get() {
            return;
        }
        let this = self.clone();
        let status = self.connection.on_status(Rc::new(move |connected| {
            if !connected || !this.run.upgrade().is_some_and(|run| run.running.get()) {
                return;
            }
            this.stop_reconnect();
            match this.connection.attach(&this.run_id, this.received.get()) {
                Ok(proc) => this.follow(proc),
                Err(error) => {
                    let reason = str16::slice(error.message(), 0, 200);
                    this.lost(&format!("{} reconnected, but the run could not be followed again: {reason}", this.name));
                }
            }
        }));
        let this = self.clone();
        let give_up = move || {
            this.stop_reconnect();
            let minutes = RECONNECT_GRACE_MS / 60_000;
            this.lost(&format!("{} was unreachable for {minutes} minutes; the run is stopped there when it is back.", this.name));
        };
        let timer = engine.clock.set_timer(Box::new(give_up), RECONNECT_GRACE_MS);
        *self.reconnect.borrow_mut() = Some((status, timer));
    }
}

#[cfg(test)]
#[path = "runs_test.rs"]
mod runs_test;
