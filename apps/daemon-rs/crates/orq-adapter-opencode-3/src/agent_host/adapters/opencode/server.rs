//! Port of apps/daemon/src/agent-host/adapters/opencode/server.ts
//!
//! Agent host: the ref-counted `opencode serve` pool (spec §3.2, §4.5).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/opencodeRuntime.ts` (`startOpenCodeServerProcess`, the readiness scrape, the group
//! kill) and `apps/server/src/provider/OpenCodeServerOwner.ts` (the refcount + idle close).
//!
//! **This is where Orquester deliberately differs from T3** (§3.2): T3 runs one chat server *per thread*; this pool runs **one per (project,
//! pool key)**, shared by the threads that name that pair. The key is [`OPENCODE_GLOBAL_POOL_KEY`] unless a thread's launch config names
//! another one ([`OpenCodeServerPoolSpec`]): an opaque string plus env overrides applied only to that server. `opencode serve` reads its
//! config once, at start, so a different config needs a different process (agent profiles design §6.4). The divergence from T3 holds on
//! exactly two invariants, both enforced elsewhere in this directory:
//!   1. a thread-scoped registration never lets one thread act as another. The only one is the session-tool server (design 2026-10-14 §1.2,
//!      `session_tools.rs`): each thread registers its OWN `orquester-<key>` MCP server, and each thread's session permission ruleset hides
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
use super::box_launch::OpenCodeBoxServer;
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClient;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild};
use orq_agent_host_support_1::agent_host::support::stderr::ClassifiedStderrLine;
use rt::abort::AbortSignal;
use rt::time::Timer;
use rt::{Env, LocalBoxFuture, Promise, Result};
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
/// §4.5: "SIGTERM to the **process group**, 1 s, then SIGKILL". `spawn.rs` defaults to 2 s, which doubles teardown latency on host shutdown.
const OPENCODE_KILL_GRACE_MS: i64 = 1_000;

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
    /// `(project_dir, pool_key)`: a reference to this server was dropped. The adapter re-checks a recycle it had to defer (agent profile §4.8):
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

#[derive(Clone)]
struct Started {
    url: String,
    version: String,
    server_password: String,
    context_maximums: Rc<IndexMap<String, i64>>,
    child: Rc<ProviderChild>,
}

/// One `opencode serve` per (project directory, pool key), ref-counted by its threads and torn down shortly after the last one closes, so a
/// project nobody is working in holds no process (§3.2). Two keys of one project are two independent servers: their own refcount, idle close,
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
    /// Agent profile §4.8: a recycled server's stop, per entry id, until its child is gone. That server's next start waits for it, so one key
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
        todo!()
    }

    /// Is this project's server already warm? Never starts one.
    ///
    /// The snapshot probe uses this to stay inside the host's budget: a cold start plus the ~4.3 MB catalogue read cannot finish in 10 s, while
    /// the same read against a warm server takes ~474 ms.
    pub fn is_warm(&self, project_dir: &str, pool_key: Option<&str>) -> bool {
        todo!()
    }

    /// Whether this server is still being started.
    pub fn is_starting(&self, project_dir: &str, pool_key: Option<&str>) -> bool {
        todo!()
    }

    /// References held on this server: its threads' sessions and any probe in flight.
    pub fn ref_count(&self, project_dir: &str, pool_key: Option<&str>) -> i64 {
        todo!()
    }

    /// Every (project, key) with a server started or starting.
    pub fn servers(&self) -> Vec<OpenCodeServerRef> {
        todo!()
    }

    /// Agent profile §4.8: stop this (project, key)'s server now, so the next acquire starts a fresh one: `opencode serve` reads its config
    /// once, at start, and keeps it for its whole life. Only a server nobody holds is stopped: `None` when a reference is held, a start is
    /// under way, or nothing runs (a dead child's entry is dropped). Other keys of the project are untouched. Resolves once the child is gone;
    /// that server's next start waits for it, and so does [`Self::stop_all`].
    pub fn recycle(self: &Rc<Self>, project_dir: &str, pool_key: Option<&str>) -> Option<Promise<()>> {
        todo!()
    }

    /// Every live server, for the host's own diagnostics.
    pub fn list(&self) -> Vec<OpenCodeServerInfo> {
        todo!()
    }

    /// Stop every server now, regardless of refcount (host shutdown), and wait for every server stop in flight: this call's and an earlier
    /// call's. A failed stop fails the call only once the others are done.
    pub fn stop_all(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }
}
