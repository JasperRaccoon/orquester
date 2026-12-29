//! Port of apps/daemon/src/agent-host/adapters/opencode/server.ts
//!
//! Agent host: the ref-counted `opencode serve` pool.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/opencodeRuntime.ts` (`startOpenCodeServerProcess`, the readiness scrape, the group
//! kill) and `apps/server/src/provider/OpenCodeServerOwner.ts` (the refcount + idle close).
//!
//! **This is where Orquester deliberately differs from T3**: T3 runs one chat server *per thread*; this pool runs **one per (project,
//! pool key)**, shared by the threads that name that pair. The key is [`OPENCODE_GLOBAL_POOL_KEY`] unless a thread's launch config names
//! another one ([`OpenCodeServerPoolSpec`]): an opaque string plus env overrides applied only to that server. `opencode serve` reads its
//! config once, at start, so a different config needs a different process. The divergence from T3 holds on
//! exactly two invariants, both enforced elsewhere in this directory:
//!   1. a thread-scoped registration never lets one thread act as another. The only one is the session-tool server (`session_tools.rs`):
//! each thread registers its OWN `orquester-<key>` MCP server, and each thread's session permission ruleset hides
//!      every other thread's (OpenCode drops a tool whose last matching rule is a `*` deny), so co-tenant threads neither replace nor reach
//!      each other's connection; and
//!   2. an automatic approval is a one-shot `once` grant, never a persisted `always` (`normalize.rs`), because OpenCode stores `always` per
//!      **directory** and fixture 04 proves a grant made in one session silences the ask in a brand-new one.
//!
//! Two things the fixtures corrected:
//! - **`--port 0` does not mean ephemeral.** It binds the well-known **4096** when free (fixtures README observation 2), where a co-tenant
//!   `opencode` TUI could already be listening and would then answer this daemon's health check. The port comes from an ephemeral-port probe
//!   **and** the real URL is read off stdout: both halves are mandatory.
//! - **`/global/health` is behind the auth gate** (observation 20), so the post-start version check already carries the credential.
use super::box_launch::{OpenCodeBoxServer, OpenCodeBoxServerSpec, merge_open_code_config_content};
use super::context_limits::open_code_context_limits;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeClientOptions, OpenCodeRequestOptions};
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::open_code_routes;
use orq_adapter_opencode_2::agent_host::adapters::opencode::semver::{meets_minimum_open_code_version, too_old_message};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, LeftoversLogger, LogDetail};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxSpawnInput};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{
    ChildExitReason, ProviderChild, SpawnProviderChildOptions, describe_exit, spawn_provider_child,
};
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifiedStderrLine, ClassifyOptions, StderrCapture, StderrLineClass};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_agent_host_support_2::agent_host::support::provider_leftovers::{ProviderLeftovers, ProviderLeftoversOptions};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxHostForward};
use orq_github_links_1::agent_host::adapters::opencode::cli_inventory::{LoadModelsFromCliInput, OpenCodeCliSpawn, load_models_from_cli};
use orq_api_5::api_pkg::box_methods;
use rt::abort::AbortSignal;
use rt::console::Logged;
use rt::time::{Timer, set_timeout};
use rt::url::Url;
use rt::{Deferred, Env, Error, ErrorClass, LocalBoxFuture, Promise, Result, base64, crypto, json, net, num, str16};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A keyed server: which `opencode serve` of a project a thread runs on, and the env that server starts with on top of the project's launcher
/// env. The same type as the host protocol's, whose value a thread's launch carries.
///
/// `key` is opaque to the pool: two threads naming the same key in the same project share one server, so a key must always stand for the same
/// `env` / `unset_env` (the acquire that STARTS the server decides them; a later acquire with a different env gets the running server and a
/// warning). `unset_env` is removed first, then `env` is layered over what is left.
pub use orq_agent_host_support_1::agent_host::host_protocol::HostThreadServerPool as OpenCodeServerPoolSpec;

/// The pool key of the server every thread without a pool spec shares: the project's launcher env exactly as before keyed pools existed.
/// Reserved: a spec may not name it.
pub const OPENCODE_GLOBAL_POOL_KEY: &str = "global";

/// Variables a pool spec may neither set nor unset: the host decides PATH, TMPDIR and HOME for every provider child (`support/env.rs`), and
/// the server password is minted per start.
const POOL_RESERVED_ENV: [&str; 4] = ["PATH", "TMPDIR", "HOME", "OPENCODE_SERVER_PASSWORD"];

/// T3's ready prefix; the scrape stays **line-oriented** (observation 1).
const OPENCODE_SERVER_READY_PREFIX: &str = "opencode server listening";
/// Startup output is capped (UTF-16 units), then discarded while the pipes keep draining.
const STARTUP_CAPTURE_MAX_CHARS: usize = 64 * 1024;
/// How long a project's server survives its last thread (T3's 30 s).
const SERVER_IDLE_CLOSE_MS: i64 = 30_000;
/// "SIGTERM to the **process group**, 1 s, then SIGKILL". `spawn.rs` defaults to 2 s, which doubles teardown latency on host shutdown.
const OPENCODE_KILL_GRACE_MS: i64 = 1_000;
const HOSTNAME: &str = "127.0.0.1";
/// Another process can bind a port between its probe and the server's own bind: tries, each on a fresh one.
const PORT_ATTEMPTS: usize = 3;

/// The server's child was gone before it printed its readiness line.
#[derive(Debug)]
struct ExitedBeforeReadyError(String);
impl ErrorClass for ExitedBeforeReadyError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.0.clone()
    }
}

/// One server's name: a project directory and a pool key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OpenCodeServerRef {
    pub project_dir: String,
    /// [`OPENCODE_GLOBAL_POOL_KEY`] or a spec's key.
    pub pool_key: String,
}

/// One live server, as [`OpenCodeServerPool::list`] shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeServerInfo {
    pub project_dir: String,
    pub pool_key: String,
    pub url: String,
    pub version: String,
    /// `None` for a server in a box.
    pub pid: Option<i64>,
}

/// One reference to a running server, shared as `Rc<OpenCodeServerHandle>`. Every field is public so that a test's fake can be built literally;
/// callers use the methods for what TS spells `server.client(…)`, `server.hasExited()` and `server.release()`.
pub struct OpenCodeServerHandle {
    pub url: String,
    pub version: String,
    pub project_dir: String,
    /// [`OPENCODE_GLOBAL_POOL_KEY`] or the spec's key this server was acquired under.
    pub pool_key: String,
    /// `None` for a server in a box.
    pub pid: Option<i64>,
    /// The real `limit.context` of the models this server started with a smaller one, by `provider/model`.
    pub context_maximums: Rc<IndexMap<String, i64>>,
    /// [`Self::client`].
    pub client: Rc<dyn Fn(&str, Option<&AbortSignal>) -> OpenCodeClient>,
    /// Resolves when the child exits, whatever the reason. The same promise for every handle of one server.
    pub exited: Promise<ChildExitReason>,
    /// [`Self::has_exited`].
    pub has_exited: Rc<dyn Fn() -> bool>,
    /// [`Self::release`].
    pub release: Rc<dyn Fn()>,
}
impl OpenCodeServerHandle {
    /// A client for this server scoped to `directory`. `signal`: the host's shutdown when `None`.
    pub fn client(&self, directory: &str, signal: Option<&AbortSignal>) -> OpenCodeClient {
        (self.client)(directory, signal)
    }
    /// True once [`Self::exited`] has resolved.
    pub fn has_exited(&self) -> bool {
        (self.has_exited)()
    }
    /// Drop one reference; a second call does nothing. The server closes shortly after the last one. Never done by `Drop`.
    pub fn release(&self) {
        (self.release)();
    }
}

/// What an [`OpenCodeServerPool`] is made for.
#[derive(Clone)]
pub struct OpenCodeServerPoolOptions {
    pub logger: Rc<dyn AdapterLogger>,
    /// Absolute path to the resolved `opencode` binary.
    pub resolve_bin: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>>,
    /// `support/env.rs`'s output, per project: the launcher env every server of the project starts from. A keyed server's spec is applied on
    /// top by the pool, so this never needs to know about keys.
    pub build_env: Rc<dyn Fn(OpenCodeServerRef) -> Result<Env>>,
    /// The user's autocompact limits by `provider/model`, read at each server start (`context_limits.rs`).
    pub auto_compact_limits: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<IndexMap<String, i64>>>>>,
    /// Host shutdown.
    pub signal: AbortSignal,
    /// `(project_dir, line, pool_key)`: surfaced as `runtime.warning` / `runtime.error` on the owning thread.
    pub on_stderr: Option<Rc<dyn Fn(&str, &ClassifiedStderrLine, &str)>>,
    /// `(project_dir, pool_key)`: a reference to this server was dropped. The adapter re-checks a recycle it had to defer:
    /// a snapshot probe holding the server is in-flight work too.
    pub on_release: Option<Rc<dyn Fn(&str, &str)>>,
}
impl OpenCodeServerPoolOptions {
    /// The required fields; no limits, no callbacks.
    pub fn new(
        logger: Rc<dyn AdapterLogger>,
        resolve_bin: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>>,
        build_env: Rc<dyn Fn(OpenCodeServerRef) -> Result<Env>>,
        signal: AbortSignal,
    ) -> Self {
        Self { logger, resolve_bin, build_env, auto_compact_limits: None, signal, on_stderr: None, on_release: None }
    }
}

/// A validated spec; the global server's is empty.
struct ResolvedPoolSpec {
    key: String,
    env: IndexMap<String, String>,
    unset_env: Vec<String>,
    /// Order-independent identity of `env` + `unset_env`, to spot a key reused with another env.
    fingerprint: String,
}

impl ResolvedPoolSpec {
    /// Validate a caller's spec; none is the global server's. Refused rather than repaired: a spec the pool cannot apply as written would
    /// run the thread on a server with a different config than its owner asked for, silently.
    fn of(spec: Option<&OpenCodeServerPoolSpec>) -> Result<Self> {
        let Some(spec) = spec else {
            return Ok(Self { key: OPENCODE_GLOBAL_POOL_KEY.into(), env: IndexMap::new(), unset_env: vec![], fingerprint: "[[],[]]".into() });
        };
        if spec.key.is_empty() {
            return Err(Error::new("An OpenCode server pool key must be a non-empty string."));
        }
        if spec.key == OPENCODE_GLOBAL_POOL_KEY {
            return Err(Error::new(format!("The OpenCode server pool key '{OPENCODE_GLOBAL_POOL_KEY}' is reserved.")));
        }
        let env = spec.env.clone().unwrap_or_default();
        let unset_env: IndexSet<String> = spec.unset_env.iter().flatten().cloned().collect();
        if let Some(name) = env.keys().chain(&unset_env).find(|name| name.is_empty() || POOL_RESERVED_ENV.contains(&name.as_str())) {
            return Err(Error::new(format!("An OpenCode server pool may not override '{name}'.")));
        }
        let mut entries: Vec<_> = env.iter().collect();
        entries.sort();
        let mut names: Vec<_> = unset_env.iter().collect();
        names.sort();
        let fingerprint = json::stringify(&(entries, names));
        Ok(Self { key: spec.key.clone(), env, unset_env: unset_env.into_iter().collect(), fingerprint })
    }
}

/// The pool's map key for one server. NUL cannot occur in a path.
fn server_key(project_dir: &str, pool_key: Option<&str>) -> String {
    format!("{project_dir}\0{}", pool_key.unwrap_or(OPENCODE_GLOBAL_POOL_KEY))
}

/// Scrape the readiness URL out of accumulated stdout. Line-oriented on purpose: without a server password the readiness line is preceded
/// by `Warning: OPENCODE_SERVER_PASSWORD is not set; server is unsecured.` on the same stream, and a whole-buffer regex would happily match
/// inside it.
fn parse_server_url(output: &str) -> Option<String> {
    let line = output.split('\n').find(|line| line.starts_with(OPENCODE_SERVER_READY_PREFIX))?;
    Some(rt::re!(r"on\s+(https?:\/\/[^\s]+)").exec(line)?.str(1).to_owned())
}

/// Keep the tail under `max_chars` without ever cutting inside a line: drop whole leading lines until it fits.
fn trim_to_last_lines(mut text: String, max_chars: usize) -> String {
    let length = str16::len(&text);
    if length <= max_chars {
        return text;
    }
    let start = str16::byte_index(&text, length - max_chars);
    // No newline left in the tail: keep the tail as-is rather than everything.
    let start = text[start..].find('\n').map_or(start, |newline| start + newline + 1);
    text.drain(..start);
    text
}

/// Bind `port` (0: any free one), read the assigned port, release it.
async fn probe_free_port(host: &str, port: u16) -> Result<u16> {
    let probe = net::create_server(net::ServerOptions::default(), |_| {});
    probe.listen((port, host)).await?;
    let port = probe.port();
    probe.close().await?;
    Ok(port)
}

/// A new server password.
fn new_password() -> String {
    base64::encode_url(crypto::random_bytes(24))
}

struct PoolEntry {
    project_dir: String,
    /// `<project_dir>\0<key>`: this entry's key in `entries`.
    id: String,
    spec: ResolvedPoolSpec,
    /// boxes: the project runs in a box, so its server does too (the acquire that starts it decides).
    box_: RefCell<Option<OpenCodeBoxServer>>,
    refs: Cell<i64>,
    idle_timer: RefCell<Option<Timer>>,
    starting: RefCell<Option<Promise<Result<Started>>>>,
    started: RefCell<Option<Started>>,
}

impl PoolEntry {
    fn is_starting(&self) -> bool {
        self.starting.borrow().is_some()
    }
    /// The running server. One whose child just died is none, even before the exit watch has cleared `started`.
    fn running(&self) -> Option<Started> {
        self.started.borrow().clone().filter(|started| !started.child.has_exited())
    }
    fn clear_idle_timer(&self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.clear();
        }
    }
}

#[derive(Clone)]
struct Started {
    url: String,
    version: String,
    server_password: String,
    context_maximums: Rc<IndexMap<String, i64>>,
    child: Rc<ProviderChild>,
}

/// What a server's config content became with the user's autocompact limits in it.
struct LimitedConfig {
    config_content: String,
    context_maximums: Rc<IndexMap<String, i64>>,
}

/// The box's readiness URL → the one clients use here.
type ToHostUrl = Box<dyn FnOnce(String) -> LocalBoxFuture<'static, Result<String>>>;

struct AwaitReadyInput {
    home_dir: String,
    password: String,
    context_maximums: Rc<IndexMap<String, i64>>,
    to_host_url: Option<ToHostUrl>,
}

/// One `opencode serve` per (project directory, pool key), ref-counted by its threads and torn down shortly after the last one closes, so a
/// project nobody is working in holds no process. Two keys of one project are two independent servers: their own refcount, idle close,
/// crash handling, recycle and retirement. In every query below a `pool_key` of `None` is [`OPENCODE_GLOBAL_POOL_KEY`].
///
/// A call that answers a [`Promise`] has started when it returns, and runs to its end whether or not the promise is awaited.
pub struct OpenCodeServerPool {
    options: OpenCodeServerPoolOptions,
    /// By [`PoolEntry::id`].
    entries: RefCell<IndexMap<String, Rc<PoolEntry>>>,
    /// The server stops in flight, so every `stop_all` waits for all of them: the host's teardown calls it twice (the adapter's abort listener,
    /// then its own `stop()`), and the second must not return while the first one's kills are still in their SIGTERM grace, or the host could
    /// exit before a `serve` that ignored SIGTERM got its SIGKILL.
    stopping: RefCell<Vec<Promise<Result<()>>>>,
    /// The stop of a recycled or idle-closed server, per entry id, until its child is gone. That server's next start waits for it, so one key
    /// never has two `opencode serve` of its own config running at once. (Servers of DIFFERENT keys do share the data directory concurrently,
    /// by design: that is what lets a session move between them, verified on 1.18.34.)
    retiring: RefCell<IndexMap<String, Promise<()>>>,
}

impl OpenCodeServerPool {
    /// No server yet.
    pub fn new(options: OpenCodeServerPoolOptions) -> Rc<Self> {
        Rc::new(Self { options, entries: RefCell::default(), stopping: RefCell::default(), retiring: RefCell::default() })
    }

    /// Take a reference to this project's server for `pool`'s key (the global server when `None`), starting it if nobody holds one. The
    /// reference counts from the call. Concurrent acquires for the same (project, key) collapse onto one start. `box_`: the project runs in
    /// that box.
    pub fn acquire(
        self: &Rc<Self>,
        project_dir: &str,
        pool: Option<&OpenCodeServerPoolSpec>,
        box_: Option<OpenCodeBoxServer>,
    ) -> Promise<Result<Rc<OpenCodeServerHandle>>> {
        let (this, project_dir, pool) = (self.clone(), project_dir.to_owned(), pool.cloned());
        rt::spawn(async move { this.take_reference(project_dir, pool, box_).await })
    }

    /// Is this project's server already warm? Never starts one.
    ///
    /// The snapshot probe uses this to stay inside the host's budget: a cold start plus the ~4.3 MB catalogue read cannot finish in 10 s, while
    /// the same read against a warm server takes ~474 ms.
    pub fn is_warm(&self, project_dir: &str, pool_key: Option<&str>) -> bool {
        self.entry(project_dir, pool_key).is_some_and(|entry| entry.running().is_some())
    }

    /// Whether this server is still being started.
    pub fn is_starting(&self, project_dir: &str, pool_key: Option<&str>) -> bool {
        self.entry(project_dir, pool_key).is_some_and(|entry| entry.is_starting())
    }

    /// References held on this server: its threads' sessions and any probe in flight.
    pub fn ref_count(&self, project_dir: &str, pool_key: Option<&str>) -> i64 {
        self.entry(project_dir, pool_key).map_or(0, |entry| entry.refs.get())
    }

    /// Every (project, key) with a server started or starting.
    pub fn servers(&self) -> Vec<OpenCodeServerRef> {
        let entries = self.entries.borrow();
        let held = entries.values().filter(|entry| entry.running().is_some() || entry.is_starting());
        held.map(|entry| OpenCodeServerRef { project_dir: entry.project_dir.clone(), pool_key: entry.spec.key.clone() }).collect()
    }

    /// Stop this (project, key)'s server now, so the next acquire starts a fresh one: `opencode serve` reads its config
    /// once, at start, and keeps it for its whole life. Only a server nobody holds is stopped: `None` when a reference is held, a start is
    /// under way, or nothing runs (a dead child's entry is dropped). Other keys of the project are untouched. Resolves once the child is gone;
    /// that server's next start waits for it, and so does [`Self::stop_all`].
    pub fn recycle(self: &Rc<Self>, project_dir: &str, pool_key: Option<&str>) -> Option<Promise<()>> {
        let id = server_key(project_dir, pool_key);
        let entry = self.entry(project_dir, pool_key).filter(|entry| entry.refs.get() <= 0 && !entry.is_starting())?;
        self.entries.borrow_mut().shift_remove(&id);
        entry.clear_idle_timer();
        let started = entry.started.take().filter(|started| !started.child.has_exited())?;
        // SIGTERM to the process GROUP, then SIGKILL on the grace deadline: `opencode serve` is a bun binary that spawns its own children.
        let killed = started.child.kill();
        let stop = rt::spawn(async move {
            killed.await;
        });
        self.retiring.borrow_mut().insert(id.clone(), stop.clone());
        let done = stop.clone();
        self.track_stop(rt::spawn(async move {
            done.await;
            Ok(())
        }));
        let (this, done) = (self.clone(), stop.clone());
        rt::spawn(async move {
            done.clone().await;
            let mut retiring = this.retiring.borrow_mut();
            if retiring.get(&id).is_some_and(|stop| stop.ptr_eq(&done)) {
                retiring.shift_remove(&id);
            }
        })
        .detach();
        Some(stop)
    }

    /// Every live server, for the host's own diagnostics.
    pub fn list(&self) -> Vec<OpenCodeServerInfo> {
        let entries = self.entries.borrow();
        let info = |entry: &Rc<PoolEntry>| {
            let started = entry.running()?;
            Some(OpenCodeServerInfo {
                project_dir: entry.project_dir.clone(),
                pool_key: entry.spec.key.clone(),
                url: started.url,
                version: started.version,
                pid: started.child.pid,
            })
        };
        entries.values().filter_map(info).collect()
    }

    /// Stop every server now, regardless of refcount (host shutdown), and wait for every server stop in flight: this call's and an earlier
    /// call's. A failed stop fails the call only once the others are done.
    pub fn stop_all(self: &Rc<Self>) -> Promise<Result<()>> {
        let this = self.clone();
        rt::spawn(async move {
            let entries = this.entries.take();
            for entry in entries.into_values() {
                this.track_stop(rt::spawn(async move {
                    entry.clear_idle_timer();
                    let (started, starting) = (entry.started.borrow().clone(), entry.starting.borrow().clone());
                    let started = match (started, starting) {
                        (Some(started), _) => Some(started),
                        (None, Some(starting)) => starting.await.ok(),
                        (None, None) => None,
                    };
                    if let Some(started) = started {
                        started.child.kill().await;
                    }
                    Ok(())
                }));
            }
            let stopping = this.stopping.borrow().clone();
            rt::promise::all_settled(stopping).await.into_iter().collect()
        })
    }

    fn entry(&self, project_dir: &str, pool_key: Option<&str>) -> Option<Rc<PoolEntry>> {
        self.entries.borrow().get(&server_key(project_dir, pool_key)).cloned()
    }

    /// Whether `entry` is still the pool's own for its server.
    fn holds(&self, entry: &Rc<PoolEntry>) -> bool {
        self.entries.borrow().get(&entry.id).is_some_and(|held| Rc::ptr_eq(held, entry))
    }

    /// Keeps `stop` in `stopping` until it settles.
    fn track_stop(self: &Rc<Self>, stop: Promise<Result<()>>) {
        self.stopping.borrow_mut().push(stop.clone());
        let this = self.clone();
        rt::spawn(async move {
            let _ = stop.clone().await;
            this.stopping.borrow_mut().retain(|held| !held.ptr_eq(&stop));
        })
        .detach();
    }

    /// [`Self::acquire`].
    async fn take_reference(
        self: Rc<Self>,
        project_dir: String,
        pool: Option<OpenCodeServerPoolSpec>,
        box_: Option<OpenCodeBoxServer>,
    ) -> Result<Rc<OpenCodeServerHandle>> {
        if self.options.signal.aborted() {
            return Err(Error::new("agent host is shutting down"));
        }
        let spec = ResolvedPoolSpec::of(pool.as_ref())?;
        let id = server_key(&project_dir, Some(&spec.key));
        let known = self.entries.borrow().get(&id).cloned();
        let entry = match known {
            None => {
                let entry = Rc::new(PoolEntry {
                    project_dir,
                    id: id.clone(),
                    spec,
                    box_: RefCell::new(box_),
                    refs: Cell::new(0),
                    idle_timer: RefCell::default(),
                    starting: RefCell::default(),
                    started: RefCell::default(),
                });
                self.entries.borrow_mut().insert(id, entry.clone());
                entry
            }
            Some(entry) => {
                if box_.is_some() && entry.started.borrow().is_none() && !entry.is_starting() {
                    // boxes: a server that is not running starts with the latest launch's pieces.
                    entry.box_.replace(box_);
                } else if entry.spec.fingerprint != spec.fingerprint {
                    // Keys are the caller's promise of one env; keep the running server (its threads depend on it) and say so rather
                    // than guess.
                    let detail = json!({ "projectDir": project_dir, "poolKey": spec.key });
                    self.options.logger.warn("opencode server pool key reused with a different env", Some(detail.into()));
                }
                entry
            }
        };
        entry.clear_idle_timer();
        // A server whose child died while parked must not be handed out again.
        if entry.started.borrow().as_ref().is_some_and(|started| started.child.has_exited()) {
            entry.started.take();
            entry.starting.take();
        }
        entry.refs.set(entry.refs.get() + 1);
        let started = entry.started.borrow().clone();
        let started = match started {
            Some(started) => Ok(started),
            None => self.starting(&entry).await,
        };
        match started {
            Ok(started) => Ok(self.handle(&entry, started)),
            Err(error) => {
                entry.refs.set(entry.refs.get() - 1);
                if entry.refs.get() <= 0 && entry.started.borrow().is_none() && self.holds(&entry) {
                    self.entries.borrow_mut().shift_remove(&entry.id);
                }
                Err(error)
            }
        }
    }

    /// The start under way for `entry`, or a new one. Its result is in `entry.started` by the time it settles.
    fn starting(self: &Rc<Self>, entry: &Rc<PoolEntry>) -> Promise<Result<Started>> {
        if let Some(starting) = &*entry.starting.borrow() {
            return starting.clone();
        }
        let settled = Deferred::new();
        entry.starting.replace(Some(settled.promise()));
        let (this, entry, promise) = (self.clone(), entry.clone(), settled.promise());
        rt::spawn(async move {
            let result = this.start(&entry).await;
            if this.holds(&entry) {
                entry.starting.take();
            }
            if let Ok(started) = &result {
                entry.started.replace(Some(started.clone()));
            }
            settled.resolve(result);
        })
        .detach();
        promise
    }

    fn handle(self: &Rc<Self>, entry: &Rc<PoolEntry>, started: Started) -> Rc<OpenCodeServerHandle> {
        let Started { url, version, server_password, context_maximums, child } = started;
        let (base_url, shutdown) = (url.clone(), self.options.signal.clone());
        let client = move |directory: &str, signal: Option<&AbortSignal>| {
            OpenCodeClient::new(OpenCodeClientOptions {
                base_url: base_url.clone(),
                directory: directory.to_owned(),
                server_password: Some(server_password.clone()),
                signal: Some(signal.unwrap_or(&shutdown).clone()),
                fetch_impl: None,
            })
        };
        let (pool, held, released) = (self.clone(), entry.clone(), Cell::new(false));
        let release = move || {
            if !released.replace(true) {
                pool.release(&held);
            }
        };
        Rc::new(OpenCodeServerHandle {
            url,
            version,
            project_dir: entry.project_dir.clone(),
            pool_key: entry.spec.key.clone(),
            pid: child.pid,
            context_maximums,
            client: Rc::new(client),
            exited: child.exited.clone(),
            has_exited: child.has_exited.clone(),
            release: Rc::new(release),
        })
    }

    fn release(self: &Rc<Self>, entry: &Rc<PoolEntry>) {
        entry.refs.set((entry.refs.get() - 1).max(0));
        if let Some(on_release) = &self.options.on_release {
            on_release(&entry.project_dir, &entry.spec.key);
        }
        if entry.refs.get() > 0 || entry.idle_timer.borrow().is_some() {
            return;
        }
        let (this, idle) = (self.clone(), entry.clone());
        let timer = set_timeout(SERVER_IDLE_CLOSE_MS, move || {
            idle.idle_timer.take();
            if idle.refs.get() > 0 || !this.holds(&idle) {
                return;
            }
            if let Some(stop) = this.recycle(&idle.project_dir, Some(&idle.spec.key)) {
                stop.detach();
            }
        });
        entry.idle_timer.replace(Some(timer.unref()));
    }

    async fn start(&self, entry: &Rc<PoolEntry>) -> Result<Started> {
        let (project_dir, spec) = (&entry.project_dir, &entry.spec);
        let retiring = self.retiring.borrow().get(&entry.id).cloned();
        if let Some(retiring) = retiring {
            retiring.await;
        }
        // boxes: the project's server runs in its box, reached through a forwarded port.
        let box_ = entry.box_.borrow().clone();
        if let Some(box_) = box_ {
            return self.start_in_box(entry, box_).await;
        }
        let bin = (self.options.resolve_bin)().await?;
        let password = new_password();

        // The global server's env is exactly `build_env`'s, as it always was; a keyed server's spec is layered on top: its unsets first,
        // then its env.
        let mut env = (self.options.build_env)(OpenCodeServerRef { project_dir: project_dir.clone(), pool_key: spec.key.clone() })?;
        for name in &spec.unset_env {
            env.shift_remove(name);
        }
        env.extend(spec.env.clone());
        // The provider env never spreads the process's own, so both variables are set explicitly. `{}` is only a fallback: setting
        // `OPENCODE_CONFIG_CONTENT` unconditionally clobbers the user's own config and hides their providers.
        let base = env.get("OPENCODE_CONFIG_CONTENT").cloned().or_else(|| rt::env::get("OPENCODE_CONFIG_CONTENT")).unwrap_or_else(|| "{}".into());
        env.insert("OPENCODE_CONFIG_CONTENT".into(), base.clone());
        let run = SpawnProviderChildOptions { command: bin, args: vec![], env, cwd: project_dir.clone(), kill_grace_ms: None };
        let probe = run.clone();
        let spawn: OpenCodeCliSpawn = Rc::new(move |args| spawn_provider_child(SpawnProviderChildOptions { args: args.to_vec(), ..probe.clone() }));
        let LimitedConfig { config_content, context_maximums } = self.with_context_limits(project_dir, base, spawn).await?;
        let mut child_env = run.env;
        child_env.insert("OPENCODE_CONFIG_CONTENT".into(), config_content);
        child_env.insert("OPENCODE_SERVER_PASSWORD".into(), password.clone());

        let (command, cwd) = (run.command, run.cwd);
        let serve = async |port: u16| {
            let child = spawn_provider_child(SpawnProviderChildOptions {
                command: command.clone(),
                args: vec!["serve".into(), format!("--hostname={HOSTNAME}"), format!("--port={port}")],
                env: child_env.clone(),
                cwd: cwd.clone(),
                // The whole process group is what a kill must signal: `opencode serve` is a Bun binary that spawns its own children.
                kill_grace_ms: Some(OPENCODE_KILL_GRACE_MS),
            })?;
            let home_dir = child_env.get("HOME").cloned().unwrap_or_default();
            // A stop signals the server's whole group; its own exit (a crash) now does the same, by the launch marker and never a shared
            // daemon (`support/provider_leftovers.rs`).
            let leftovers = ProviderLeftovers::new(ProviderLeftoversOptions {
                env: child_env.clone(),
                label: "opencode".into(),
                logger: Rc::new(LeftoversLogger(self.options.logger.clone())),
            });
            leftovers.watch_group(child.pid).detach();
            let exited = child.exited.clone();
            rt::spawn(async move {
                exited.await;
                leftovers.sweep().await;
            })
            .detach();
            let (password, context_maximums) = (password.clone(), context_maximums.clone());
            self.await_ready(entry, child, AwaitReadyInput { home_dir, password, context_maximums, to_host_url: None }).await
        };
        let is_taken = async |port| probe_free_port(HOSTNAME, port).await.is_err_and(|error| error.code() == Some("EADDRINUSE"));
        self.serve_on_free_port(entry, async || probe_free_port(HOSTNAME, 0).await, is_taken, serve).await
    }

    /// `serve` on a port from `free_port`, again on a fresh one while another process took the port first.
    async fn serve_on_free_port(
        &self,
        entry: &PoolEntry,
        free_port: impl AsyncFn() -> Result<u16>,
        is_taken: impl AsyncFn(u16) -> bool,
        serve: impl AsyncFn(u16) -> Result<Started>,
    ) -> Result<Started> {
        let mut attempt = 1;
        loop {
            let port = free_port().await?;
            let error = match serve(port).await {
                Err(error) if attempt < PORT_ATTEMPTS && error.downcast_ref::<ExitedBeforeReadyError>().is_some() => error,
                result => return result,
            };
            // What a bind failure prints (Node, Bun); OpenCode 1.19 says only "Unexpected error", so the port is looked at too.
            if !rt::re!("EADDRINUSE|address already in use", "i").test(error.message()) && !is_taken(port).await {
                return Err(error);
            }
            let detail = json!({ "projectDir": entry.project_dir, "poolKey": entry.spec.key, "port": port });
            self.options.logger.warn("opencode server found its port taken; starting it on another", Some(detail.into()));
            attempt += 1;
        }
    }

    /// boxes: the project's server in its box. A free port THERE (the box's listening ports, `sys.ports`), the box env
    /// with the launch's config content merged in, the readiness line scraped as for a local server, and then the box port forwarded to a
    /// loopback port HERE, which every client (the health check included) talks to. The child is detached: a dropped link reattaches rather
    /// than ending every thread on the server.
    async fn start_in_box(&self, entry: &Rc<PoolEntry>, box_: OpenCodeBoxServer) -> Result<Started> {
        let (project_dir, spec, launch) = (&entry.project_dir, &entry.spec, &box_.launch);
        let password = new_password();
        let mut env = box_.env.clone();
        for name in &spec.unset_env {
            env.shift_remove(name);
        }
        for (key, value) in &spec.env {
            env.insert(key.clone(), launch.to_box(value));
        }
        // The bridged MCP servers belong to THIS server: registered now, released when it is gone.
        let config = box_.config_content(OpenCodeBoxServerSpec { env: spec.env.clone(), unset_env: spec.unset_env.clone() }).await?;
        let base = env.get("OPENCODE_CONFIG_CONTENT").map_or("{}", String::as_str);
        let base = merge_open_code_config_content(base, &config.content);
        env.insert("OPENCODE_CONFIG_CONTENT".into(), base.clone());
        let run = BoxSpawnInput {
            command: launch.bin.clone(),
            env,
            env_unset: box_.env_unset.clone(),
            cwd: launch.to_box(project_dir),
            ..BoxSpawnInput::default()
        };
        let (probe, cli) = (run.clone(), launch.clone());
        let spawn: OpenCodeCliSpawn = Rc::new(move |args| Ok(cli.spawn(BoxSpawnInput { args: args.to_vec(), ..probe.clone() }).into()));
        let started = async {
            let LimitedConfig { config_content, context_maximums } = self.with_context_limits(project_dir, base, spawn).await?;
            let mut run = run;
            run.env.insert("OPENCODE_CONFIG_CONTENT".into(), config_content);
            run.env.insert("OPENCODE_SERVER_PASSWORD".into(), password.clone());
            let serve = async |port: u16| {
                let child: Rc<ProviderChild> = launch
                    .spawn(BoxSpawnInput {
                        args: vec!["serve".into(), format!("--hostname={HOSTNAME}"), format!("--port={port}")],
                        kill_grace_ms: Some(OPENCODE_KILL_GRACE_MS),
                        detached: true,
                        ..run.clone()
                    })
                    .into();
                let forward: Rc<RefCell<Option<Rc<dyn BoxHostForward>>>> = Rc::default();
                let (exited, opened) = (child.exited.clone(), forward.clone());
                rt::spawn(async move {
                    exited.await;
                    let opened = opened.take();
                    if let Some(opened) = opened {
                        let _ = opened.close().await;
                    }
                })
                .detach();
                let (connection, server) = (launch.connection.clone(), child.clone());
                let to_host_url: ToHostUrl = Box::new(move |scraped| {
                    Box::pin(async move {
                        let box_port = match num::number(Url::parse(&scraped)?.port()) as u16 {
                            0 => port,
                            given => given,
                        };
                        let opened = connection.forward_to_host(box_port, Default::default()).await?;
                        forward.replace(Some(opened.clone()));
                        if server.has_exited() {
                            let _ = opened.close().await;
                        }
                        Ok(format!("http://127.0.0.1:{}", opened.host_port()))
                    })
                });
                let input = AwaitReadyInput {
                    home_dir: launch.sys().home.clone(),
                    password: password.clone(),
                    context_maximums: context_maximums.clone(),
                    to_host_url: Some(to_host_url),
                };
                self.await_ready(entry, child, input).await
            };
            let is_taken = async |port| box_listening_ports(launch).await.contains(&port);
            self.serve_on_free_port(entry, async || free_box_port(launch).await, is_taken, serve).await
        }
        .await;
        match &started {
            Ok(started) => {
                let exited = started.child.exited.clone();
                rt::spawn(async move {
                    exited.await;
                    config.release().await;
                })
                .detach();
            }
            Err(_) => config.release().await,
        }
        started
    }

    /// `base` with the user's autocompact limits in it. They need the models' real figures, which `spawn` reads with the CLI before the server
    /// exists. Failing that, the server starts without them: a chat that compacts late is better than one that does not open.
    async fn with_context_limits(&self, project_dir: &str, base: String, spawn: OpenCodeCliSpawn) -> Result<LimitedConfig> {
        let limits = match &self.options.auto_compact_limits {
            Some(limits) => limits().await?,
            None => IndexMap::new(),
        };
        let none = LimitedConfig { config_content: base, context_maximums: Rc::default() };
        if limits.is_empty() {
            return Ok(none);
        }
        match load_models_from_cli(LoadModelsFromCliInput { spawn, signal: Some(self.options.signal.clone()) }).await {
            Ok(catalogue) => Ok(match open_code_context_limits(&limits, &catalogue) {
                None => none,
                Some(limited) => LimitedConfig {
                    config_content: merge_open_code_config_content(&none.config_content, &limited.config),
                    context_maximums: Rc::new(limited.originals),
                },
            }),
            Err(error) => {
                let detail = json!({ "projectDir": project_dir, "error": error.message() });
                self.options.logger.warn("opencode autocompact limits not applied: the models could not be read", Some(detail.into()));
                Ok(none)
            }
        }
    }

    /// The readiness scrape, then the version check against the server: a local one's or, through `to_host_url`, a box one's forwarded port.
    /// Kills the child on any failure.
    async fn await_ready(&self, entry: &Rc<PoolEntry>, child: Rc<ProviderChild>, input: AwaitReadyInput) -> Result<Started> {
        let AwaitReadyInput { home_dir, password, context_maximums, to_host_url } = input;
        let stderr = Rc::new(StderrCapture::new(ClassifyOptions { home_dirs: vec![home_dir], ..ClassifyOptions::default() }));
        // `None` once the server is up.
        let capture = Rc::new(RefCell::new(Some(String::new())));
        let ready: Deferred<Result<String>> = Deferred::new();

        let (captured, found) = (capture.clone(), ready.clone());
        child.stdout.on_text(move |chunk| {
            let mut captured = captured.borrow_mut();
            let Some(mut output) = captured.take() else { return };
            output.push_str(chunk);
            // Trim on a LINE boundary. Front-truncating mid-line would make the line-oriented scrape skip a real readiness line, and a healthy
            // server would then be killed at the handshake deadline.
            let output = captured.insert(trim_to_last_lines(output, STARTUP_CAPTURE_MAX_CHARS));
            let url = if found.is_settled() { None } else { parse_server_url(output) };
            drop(captured);
            if let Some(url) = url {
                found.resolve(Ok(url));
            }
        });
        let (lines, on_stderr, owner) = (stderr.clone(), self.options.on_stderr.clone(), entry.clone());
        child.stderr.on_text(move |chunk| {
            for line in lines.push(chunk).iter().filter(|line| line.class != StderrLineClass::Drop) {
                if let Some(on_stderr) = &on_stderr {
                    on_stderr(&owner.project_dir, line, &owner.spec.key);
                }
            }
        });

        let (owner, gone, failed) = (entry.clone(), child.clone(), ready.clone());
        rt::spawn(async move {
            let reason = gone.exited.clone().await;
            // Diagnostics must never report a dead pid as live.
            if owner.started.borrow().as_ref().is_some_and(|started| Rc::ptr_eq(&started.child, &gone)) {
                owner.started.take();
            }
            if !failed.is_settled() {
                let excerpt = stderr.excerpt();
                let tail = match str16::trim(&excerpt) {
                    "" => ".".to_owned(),
                    tail => format!(":\n{tail}"),
                };
                failed.reject(ExitedBeforeReadyError(format!("OpenCode server {} before startup completed{tail}", describe_exit(&reason))).into());
            }
        })
        .detach();

        let wedged = child.clone();
        let deadline = DeadlineOptions::new("opencode serve readiness", AGENT_HOST_DEADLINES.handshake_ms)
            .on_timeout(move || wedged.kill().detach())
            .signal(self.options.signal.clone());
        let url = match (with_deadline(ready.promise(), deadline).await, to_host_url) {
            // boxes: the box's readiness URL names a box port; clients use the forwarded one.
            (Ok(url), Some(to_host_url)) => to_host_url(url).await,
            (url, _) => url,
        };
        let url = match url {
            Ok(url) => url,
            Err(error) => {
                child.kill().await;
                return Err(error);
            }
        };

        // Startup output is no longer needed, but the readers must keep
        // draining: stopping them blocks OpenCode once its output buffers fill.
        capture.take();

        let client = OpenCodeClient::new(OpenCodeClientOptions {
            base_url: url.clone(),
            directory: entry.project_dir.clone(),
            server_password: Some(password.clone()),
            signal: Some(self.options.signal.clone()),
            fetch_impl: None,
        });
        let version = match verify_server_version(&client).await {
            Ok(version) => version,
            Err(error) => {
                child.kill().await;
                return Err(error);
            }
        };

        let detail = LogDetail::Fields(vec![
            ("projectDir", entry.project_dir.as_str().into()),
            ("poolKey", entry.spec.key.as_str().into()),
            ("url", url.as_str().into()),
            ("version", version.as_str().into()),
            ("pid", Logged::or_undefined(child.pid)),
        ]);
        self.options.logger.info("opencode server ready", Some(detail));
        Ok(Started { url, version, server_password: password, context_maximums, child })
    }
}

/// boxes: the ports something listens on in the box; none when it does not say.
async fn box_listening_ports(launch: &BoxLaunch) -> Vec<u16> {
    let listening = launch.connection.request(box_methods::SysPorts, Default::default(), Default::default()).await.unwrap_or_default();
    listening.into_iter().map(|entry| entry.port).collect()
}

/// boxes: a port nothing listens on in the box. Random in the ephemeral range, so two servers starting at once rarely pick the same one.
async fn free_box_port(launch: &BoxLaunch) -> Result<u16> {
    let taken = box_listening_ports(launch).await;
    let port = (0..64).map(|_| crypto::random_int(20_000, 60_000) as u16).find(|port| !taken.contains(port));
    port.ok_or_else(|| Error::new("Could not find a free port in the box for the OpenCode server."))
}

/// `GET /global/health` must answer `{healthy:true, version}` within 5 s and satisfy the minimum. The check runs against the
/// **server**, not only the binary, because an already-running server can be older than the `opencode` on PATH.
async fn verify_server_version(client: &OpenCodeClient) -> Result<String> {
    let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.health_ms).label("opencode global.health");
    let health: Value = client.get(open_code_routes::HEALTH, options).await?;
    let version = json::get_str(&health, &["version"]).filter(|_| json::get_bool(&health, &["healthy"]) == Some(true));
    let Some(version) = version else {
        return Err(Error::new(format!("OpenCode server returned an invalid health response. {}", too_old_message(None))));
    };
    if !meets_minimum_open_code_version(Some(version)) {
        return Err(Error::new(too_old_message(Some(version))));
    }
    Ok(version.to_owned())
}

#[cfg(test)]
#[path = "server_test.rs"]
mod server_test;
