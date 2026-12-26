//! Port of apps/daemon/src/agent-host/adapters/opencode/index.ts
//!
//! Agent host: the OpenCode adapter (spec §4.5 OpenCode).
//!
//! One `opencode serve` **per (project, pool key)**, shared by the threads that name that pair and ref-counted inside this adapter (§3.2, a
//! deliberate divergence from T3's per-thread server). HTTP + SSE, every call with a deadline, no cwd on the process: the directory travels per
//! request.
//!
//! **Keyed servers.** A thread runs on its project's GLOBAL server (key `"global"`, the project's launcher env unchanged) unless its start input
//! carries `server_pool: {key, env?, unset_env?}`, persisted in the thread's `launch.json` from `CreateHostThreadRequest.server_pool`, so a host
//! started after a restart or a handover puts the resumed thread back on a server with the same key and env. The spec's env is layered over the
//! launcher env of that server only (`server.rs`). Everything per-server here (the thread → server map, recycling, the context-window cache keyed
//! by URL, each thread's event stream, permission ruleset and session-tool `POST /mcp`) follows the thread's OWN server handle, never "the
//! project's server". Sessions live in the shared data dir, so a cursor made on one key's server resumes on another's. The catalogue probe
//! (`refresh_snapshot`) always reads the global server.
//!
//! **`StartSessionInput.home` is deliberately not honoured.** The server is shared by a project's threads (§3.2), and `OPENCODE_DATA` is a property
//! of that one process, so a per-thread account home is not expressible without giving up the sharing. Every OpenCode server therefore runs under
//! the system identity, and a non-`system` home is **refused** rather than silently ignored, so an account selection can never look applied when it
//! is not. There is no OpenCode account family today, so nothing reaches that refusal.
pub mod fork;

/// §3.2 layer one: the pending seed the snapshot registry reads at construction.
pub use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::pending_snapshot as pending_open_code_snapshot;

use self::fork::{ForkOpenCodeSessionInput, OPENCODE_FORK_NO_SESSION, fork_open_code_session};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_opencode_1::agent_host::adapters::opencode::history::{ProjectHistoryContext, project_open_code_history};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeRequestOptions;
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{ProviderListResponse, open_code_routes};
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::{
    OpenCodeSessionToolsBridge, OpenCodeSessionToolsLaunch, open_code_session_tools_server_name,
};
use orq_adapter_opencode_2::agent_host::adapters::opencode::semver::{meets_minimum_open_code_version, parse_semver};
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::{
    BuildSnapshotInput, OPENCODE_CAPABILITIES, OpenCodeInventory, UnusableSnapshotInput, build_snapshot, keep_non_empty, load_open_code_catalog,
    load_open_code_inventory, model_context_limits, retain_workspace_snapshots, unusable_snapshot,
};
use orq_adapter_opencode_3::agent_host::adapters::opencode::box_launch::{
    OpenCodeBoxServer, OpenCodeBoxStart, PrepareOpenCodeBoxServerInput, prepare_open_code_box_server,
};
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::{
    OpenCodeServerHandle, OpenCodeServerPool, OpenCodeServerPoolOptions, OpenCodeServerPoolSpec, OpenCodeServerRef,
};
use orq_adapter_opencode_4::agent_host::adapters::opencode::session::{
    OpenCodeForkSource, OpenCodeResumeCursor, OpenCodeStopInput, OpenCodeThreadSession, OpenCodeThreadSessionDeps, StartOpenCodeSessionInput,
    parse_open_code_resume,
};
use orq_adapters_1::agent_host::adapters::profile_manifest::{ProfileLaunchError, load_profile_manifest};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMethods, AgentAdapter, ApprovalResponseOptions, BuildEnvInput, ForkConversationInput, ForkConversationResult,
    RecycleIdleServersResult, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput, SendTurnResult, SessionCatalog,
    StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_orchestration_1::agent_host::boxes::launch_info::map_host_value;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_session_tools_2::agent_host::session_tools::{SessionToolsLaunch, issue_session_tools_grant, launch_home_key};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifyOptions, StderrCapture, StderrLineClass};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderSession, ProviderSnapshot,
    ProviderSnapshotStatus, RuntimeEvent, Skill, SlashCommand, ThreadSnapshot, WorkspaceSnapshot,
};
use orq_github_links_1::agent_host::adapters::opencode::cli_inventory::{LoadInventoryFromCliInput, load_inventory_from_cli};
use orq_github_links_1::agent_host::adapters::opencode::util::Mutex;
use orq_session_profiles_1::session_profiles::manifest::opencode::{OpenCodePreparedSection, opencode_profile_pool_key};
use rt::path::resolve;
use rt::time::now_ms;
use rt::{Deferred, Error, Promise, Result, fs, num, promise, str16};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

const ADAPTER_ID: AgentAdapterId = AgentAdapterId::Opencode;
const OPENCODE_REF_ID: &str = "opencode";

/// How long a computed snapshot is served without re-probing. §3.2: snapshots refresh on a slow interval, not per request, and refreshes are
/// serialised so two clients opening Settings cannot run two probes, moving ~5 MB each.
const SNAPSHOT_TTL_MS: i64 = 5 * 60_000;

/// `opencode --version` is a cold Bun start like the CLI catalogue probes, not a quick version flag: ~3 s of CPU, measured at 4.6–6 s on a loaded
/// host. The generic 4 s probe window cut it off and the user saw "Could not read an OpenCode version" for a perfectly good install.
const VERSION_PROBE_TIMEOUT_MS: i64 = 15_000;

/// The ceiling the host must give this adapter's snapshot probe (E9).
///
/// Unlike every other provider, OpenCode's catalogue is not on disk: it lives behind a per-project `opencode serve` that a **cold** probe has to
/// start first. That is two phases, spawn to readiness and then the catalogue reads, and each keeps its own deadline inside (`handshake_ms` +
/// `health_ms` in `server.rs`, `auth_probe_ms`/`probe_ms` per call in `load_open_code_inventory`), which the host's default `auth_probe_ms` does
/// not cover together.
///
/// This is a ceiling for the pathological case, not a target: a warm probe returns in ~20 ms, and a genuinely stuck phase is still cut by that
/// phase's own (much tighter) deadline.
pub const OPENCODE_SNAPSHOT_TIMEOUT_MS: i64 = AGENT_HOST_DEADLINES.cold_snapshot_ms;

/// A cached read and when it was made.
#[derive(Clone)]
struct CachedAt<T> {
    value: T,
    at: i64,
}
impl<T> CachedAt<T> {
    fn now(value: T) -> Self {
        Self { value, at: now_ms() }
    }
    fn is_fresh(&self) -> bool {
        now_ms() - self.at < SNAPSHOT_TTL_MS
    }
}

/// What `opencode --version` said.
#[derive(Clone, Debug, PartialEq, Eq)]
struct VersionProbe {
    installed: bool,
    version: Option<String>,
}

/// The adapter's canonical event stream. One consumer: the host's ingestion. Backed by an unbounded FIFO so a slow consumer can never make the SSE
/// pump drop a frame: the ingestion layer (§5.6) is what batches.
struct OpenCodeEvents {
    queue: RefCell<VecDeque<RuntimeEvent>>,
    /// The parked reads. An emitted event, and the adapter's stop, wake them all.
    waiters: RefCell<Vec<Deferred<()>>>,
    /// The adapter's `stopped`: set once `stop_all` has stopped every session and server. The stream ends once it is read empty.
    stopped: Cell<bool>,
    /// For the recycle a stream read empty may let go ahead.
    adapter: Weak<OpenCodeAdapter>,
}

#[async_trait(?Send)]
impl RuntimeEventStream for OpenCodeEvents {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        loop {
            let event = self.queue.borrow_mut().pop_front();
            if event.is_some() || self.stopped.get() {
                return Ok(event);
            }
            // The consumer has taken every event: a recycle deferred only because its threads' events were still undelivered can go now.
            if let Some(adapter) = self.adapter.upgrade() {
                let pending: Vec<_> = adapter.recycle_pending.borrow().iter().cloned().collect();
                for server in pending {
                    adapter.schedule_recycle_check(&server);
                }
            }
            let waiter = Deferred::new();
            let woken = waiter.promise();
            self.waiters.borrow_mut().push(waiter);
            woken.await;
        }
    }
}

impl OpenCodeEvents {
    fn wake(&self) {
        for waiter in self.waiters.take() {
            waiter.resolve(());
        }
    }
}

/// What [`OpenCodeAdapter::try_recycle`] did.
enum Recycle {
    /// Something runs on the server.
    Busy,
    /// No such server runs.
    NotRunning,
    /// It is being stopped; settles once it is gone.
    Stopping(Promise<()>),
}

type StartingSession = Promise<Result<Rc<OpenCodeThreadSession>>>;

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the pool, an event
/// waiter or the context is called.
struct OpenCodeAdapter {
    me: Weak<OpenCodeAdapter>,
    ctx: AdapterContext,
    pool: Rc<OpenCodeServerPool>,
    events: Rc<OpenCodeEvents>,
    /// By thread id, as every map below that does not say otherwise.
    sessions: RefCell<IndexMap<String, Rc<OpenCodeThreadSession>>>,
    starting: RefCell<IndexMap<String, StartingSession>>,
    servers: RefCell<IndexMap<String, Rc<OpenCodeServerHandle>>>,
    /// By cwd, oldest first.
    workspace_snapshots: RefCell<IndexMap<String, WorkspaceSnapshot>>,
    snapshot_lock: Mutex,
    cached_snapshot: RefCell<Option<CachedAt<ProviderSnapshot>>>,
    /// `opencode --version` is a Bun cold start (~1–2 s) and the binary does not change between refreshes, so it is cached for the same window as
    /// the snapshot. Re-spawning it on every probe was a large part of E9's budget.
    cached_version: RefCell<Option<CachedAt<VersionProbe>>>,
    /// The machine-level CLI catalogue: three Bun spawns and several MB (E9).
    cached_cli_inventory: RefCell<Option<CachedAt<Rc<OpenCodeInventory>>>>,
    /// The binary the caches above were filled from (`realpath:mtime:size`; `Some(None)`: there was none). An `npm update -g opencode-ai` rewrites
    /// the file in place, and the daemon's post-update refresh must re-probe rather than be answered from the TTL.
    cached_bin_signature: RefCell<Option<Option<String>>>,
    /// `provider/model → limit.context`, per SERVER (§7.6's denominator). Keyed on the server URL, so the project's threads share one
    /// `GET /provider` rather than each paying for the catalogue, and a restarted server (new port) is a new key rather than a stale map.
    context_limits: RefCell<IndexMap<String, Promise<Rc<IndexMap<String, i64>>>>>,
    bin_path: RefCell<Option<String>>,
    /// Agent profile §4.8, server recycling. Each live session's start input, so a thread whose idle session a recycle let go of can be told apart
    /// and, as a backstop, brought back by `send_turn` (`recycled`).
    start_inputs: RefCell<IndexMap<String, StartSessionInput>>,
    recycled: RefCell<IndexMap<String, StartSessionInput>>,
    /// Servers that were busy when a recycle was asked for: recycled once, when idle.
    recycle_pending: RefCell<IndexSet<OpenCodeServerRef>>,
    /// Servers with a re-check scheduled, so a burst of events costs one check.
    recycle_scheduled: RefCell<IndexSet<OpenCodeServerRef>>,
    /// Per thread: client operations running outside the prompt lock (`read_thread`, and the start that brings a recycled thread back), work a
    /// recycle must not stop the server under.
    in_flight: RefCell<IndexMap<String, i64>>,
}

/// The OpenCode adapter over `context`, an `AdapterFactory`. Starts nothing and never fails, a missing binary included; a host abort stops every
/// session and server.
pub async fn create_open_code_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    let adapter = OpenCodeAdapter::new(context);
    Ok(adapter)
}

/// The env input of a child that belongs to `thread_id` under the system identity, the only one OpenCode runs under.
fn system_env_input(thread_id: String, project_path: Option<String>) -> BuildEnvInput {
    let path = rt::process::env_var("HOME").unwrap_or_else(|| "/".to_owned());
    BuildEnvInput { thread_id, home: AccountHome { kind: AccountHomeKind::System, account_id: None, path }, project_path, extra_env: None }
}

impl OpenCodeAdapter {
    fn new(ctx: AdapterContext) -> Rc<Self> {
        let adapter = Rc::new_cyclic(|me: &Weak<Self>| Self {
            me: me.clone(),
            pool: OpenCodeServerPool::new(Self::pool_options(me, &ctx)),
            ctx,
            events: Rc::new(OpenCodeEvents {
                queue: RefCell::default(),
                waiters: RefCell::default(),
                stopped: Cell::new(false),
                adapter: me.clone(),
            }),
            sessions: RefCell::default(),
            starting: RefCell::default(),
            servers: RefCell::default(),
            workspace_snapshots: RefCell::default(),
            snapshot_lock: Mutex::new(),
            cached_snapshot: RefCell::default(),
            cached_version: RefCell::default(),
            cached_cli_inventory: RefCell::default(),
            cached_bin_signature: RefCell::default(),
            context_limits: RefCell::default(),
            bin_path: RefCell::default(),
            start_inputs: RefCell::default(),
            recycled: RefCell::default(),
            recycle_pending: RefCell::default(),
            recycle_scheduled: RefCell::default(),
            in_flight: RefCell::default(),
        });
        let me = adapter.me.clone();
        adapter.ctx.signal.on_abort(move |_| {
            let Some(adapter) = me.upgrade() else { return };
            rt::spawn(async move {
                if let Err(error) = adapter.stop_all().await {
                    adapter.ctx.logger.warn("opencode stopAll failed during shutdown", Some(json!({ "error": error.message() }).into()));
                }
            })
            .detach();
        });
        adapter
    }

    fn pool_options(me: &Weak<Self>, ctx: &AdapterContext) -> OpenCodeServerPoolOptions {
        let (resolver, releaser) = (me.clone(), me.clone());
        let (build_env, logger) = (ctx.build_env.clone(), ctx.logger.clone());
        OpenCodeServerPoolOptions {
            auto_compact_limits: ctx.auto_compact_limits.clone(),
            // A shared server's stderr belongs to no single thread, so it is logged rather than injected into an arbitrary timeline. It is already
            // ANSI-stripped, classified and REDACTED by `StderrCapture`.
            on_stderr: Some(Rc::new(move |project_dir, line, pool_key| {
                let detail = Some(json!({ "projectDir": project_dir, "poolKey": pool_key, "line": line.text }).into());
                if line.class == StderrLineClass::Error {
                    logger.error("opencode server stderr", detail);
                } else {
                    logger.warn("opencode server stderr", detail);
                }
            })),
            on_release: Some(Rc::new(move |project_dir, pool_key| {
                if let Some(adapter) = releaser.upgrade() {
                    adapter.schedule_recycle_check(&OpenCodeServerRef { project_dir: project_dir.to_owned(), pool_key: pool_key.to_owned() });
                }
            })),
            ..OpenCodeServerPoolOptions::new(
                ctx.logger.clone(),
                Rc::new(move || {
                    let adapter = resolver.upgrade();
                    Box::pin(async move {
                        match adapter {
                            Some(adapter) => adapter.resolve_bin().await,
                            None => Err(Error::new("The OpenCode adapter is gone.")),
                        }
                    })
                }),
                // The server is shared by a project's threads, so it is stamped with the project rather than any one thread's session id. The host
                // resolves the project's launcher env from `project_path`; the `project:<dir>` thread id is the older convention it still honours.
                Rc::new(move |OpenCodeServerRef { project_dir, .. }| {
                    build_env(system_env_input(format!("project:{project_dir}"), Some(project_dir)))
                }),
                ctx.signal.clone(),
            )
        }
    }

    /// Runs `work` on the adapter: started before this returns, and to its end whether or not it is awaited.
    fn run<T, F>(&self, work: impl FnOnce(Rc<Self>) -> F) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        match self.me.upgrade() {
            Some(adapter) => rt::spawn(work(adapter)),
            None => rejected(Error::new("The OpenCode adapter is gone.")),
        }
    }

    fn emit(self: &Rc<Self>, event: RuntimeEvent) {
        let thread_id = event.thread_id.clone();
        self.events.queue.borrow_mut().push_back(event);
        self.events.wake();
        self.note_settled(&thread_id);
    }

    // --- Server recycling (agent profile §4.8) ---

    /// Recycle `target` if nothing runs on it, synchronously, so no turn can be admitted between the check and the let-go. The project's servers of
    /// other keys are not looked at.
    fn try_recycle(&self, target: &OpenCodeServerRef) -> Recycle {
        let OpenCodeServerRef { project_dir, pool_key } = target;
        let key = Some(pool_key.as_str());
        if self.pool.is_starting(project_dir, key) {
            // It may have read the config before the write: recycle it once it is up and idle.
            return Recycle::Busy;
        }
        if !self.pool.is_warm(project_dir, key) {
            return Recycle::NotRunning;
        }
        let on_server: Vec<(String, Rc<OpenCodeThreadSession>)> = {
            let (sessions, servers) = (self.sessions.borrow(), self.servers.borrow());
            let is_on = |thread_id: &String| servers.get(thread_id).is_some_and(|server| server.project_dir == *project_dir && server.pool_key == *pool_key);
            sessions.iter().filter(|(thread_id, _)| is_on(thread_id)).map(|(thread_id, session)| (thread_id.clone(), session.clone())).collect()
        };
        let busy = |(thread_id, session): &(String, Rc<OpenCodeThreadSession>)| {
            !session.is_idle_for_recycle() || self.in_flight.borrow().contains_key(thread_id)
        };
        let undelivered = |event: &RuntimeEvent| on_server.iter().any(|(thread_id, _)| *thread_id == event.thread_id);
        // A reference no idle session accounts for: a probe, or a session starting.
        if self.pool.ref_count(project_dir, key) != on_server.len() as i64
            || on_server.iter().any(busy)
            // The host has not taken the thread's latest events yet (a turn's end).
            || self.events.queue.borrow().iter().any(undelivered)
        {
            return Recycle::Busy;
        }
        let url = self.pool.list().into_iter().find(|server| server.project_dir == *project_dir && server.pool_key == *pool_key).map(|server| server.url);
        for (thread_id, session) in on_server {
            let input = self.start_inputs.borrow().get(&thread_id).cloned();
            if !session.detach_for_recycle() {
                // Cannot happen after the check above; never stop a server under a live session.
                return Recycle::Busy;
            }
            if let Some(input) = input {
                let resumed = StartSessionInput { resume_cursor: Some(session.resume_cursor().to_value()), ..input };
                self.recycled.borrow_mut().insert(thread_id, resumed);
            }
        }
        if let Some(url) = url {
            self.context_limits.borrow_mut().shift_remove(&url);
        }
        self.pool.recycle(project_dir, key).map_or(Recycle::Busy, Recycle::Stopping)
    }

    /// Re-check a deferred recycle of `server` once the current burst of work has run (never a timer).
    fn schedule_recycle_check(self: &Rc<Self>, server: &OpenCodeServerRef) {
        if self.events.stopped.get() || !self.recycle_pending.borrow().contains(server) || !self.recycle_scheduled.borrow_mut().insert(server.clone()) {
            return;
        }
        let (adapter, target) = (self.clone(), server.clone());
        rt::spawn(async move {
            // `setImmediate`.
            promise::after_microtasks(8).await;
            adapter.recycle_scheduled.borrow_mut().shift_remove(&target);
            if adapter.events.stopped.get() || !adapter.recycle_pending.borrow().contains(&target) {
                return;
            }
            let outcome = adapter.try_recycle(&target);
            if let Recycle::Busy = outcome {
                return;
            }
            adapter.recycle_pending.borrow_mut().shift_remove(&target);
            if let Recycle::Stopping(stop) = outcome {
                let detail = json!({ "projectDir": target.project_dir, "poolKey": target.pool_key });
                adapter.ctx.logger.info("opencode server recycled once idle", Some(detail.into()));
                stop.await;
            }
        })
        .detach();
    }

    /// Something of the thread ended (an operation that held the session's prompt lock, whose release emits no event) or was said: a recycle deferred
    /// behind it may go now.
    fn note_settled(self: &Rc<Self>, thread_id: &str) {
        if self.recycle_pending.borrow().is_empty() {
            return;
        }
        let server = self.servers.borrow().get(thread_id).map(|server| server_ref(server));
        if let Some(server) = server {
            self.schedule_recycle_check(&server);
        }
    }

    // --- Binary ---

    /// The `opencode` binary of the session PATH, resolved once.
    async fn resolve_bin(&self) -> Result<String> {
        let known = self.bin_path.borrow().clone();
        if let Some(known) = known {
            return Ok(known);
        }
        let resolved = self.ctx.resolve_bin(OPENCODE_REF_ID).await?.filter(|bin| !bin.is_empty());
        let resolved = resolved.ok_or_else(|| Error::new("OpenCode is not installed: no `opencode` binary on the session PATH."))?;
        self.bin_path.replace(Some(resolved.clone()));
        Ok(resolved)
    }

    /// `opencode --version`, bounded, never a shell, and cached for the TTL. A read that found no version is never cached, and never replaces the one
    /// the same binary answered before: a slow start is not a downgrade.
    async fn probe_version(&self) -> Result<VersionProbe> {
        let cached = self.cached_version.borrow().clone();
        if let Some(cached) = cached.as_ref().filter(|cached| cached.is_fresh()) {
            return Ok(cached.value.clone());
        }
        let probed = self.probe_version_uncached().await?;
        if probed.installed && probed.version.is_none() {
            return Ok(cached.map(|cached| cached.value).filter(|known| known.version.is_some()).unwrap_or(probed));
        }
        self.cached_version.replace(Some(CachedAt::now(probed.clone())));
        Ok(probed)
    }

    /// `realpath:mtime:size` of the resolved binary; `None` when there is none.
    async fn bin_signature(&self) -> Option<String> {
        let real = fs::realpath(&self.resolve_bin().await.ok()?).await.ok()?;
        let stats = fs::stat(&real).await.ok()?;
        Some(format!("{real}:{}:{}", num::to_string(stats.mtime_ms().trunc()), stats.size))
    }

    async fn probe_version_uncached(&self) -> Result<VersionProbe> {
        let Ok(bin) = self.resolve_bin().await else { return Ok(VersionProbe { installed: false, version: None }) };
        let env = self.ctx.build_env(system_env_input("probe".to_owned(), None))?;
        // Home-redacted like every other capture (S1 #4): this tail reaches a log line on a failed probe, and a host path in a log is a path off the
        // host.
        let stderr = Rc::new(StderrCapture::new(ClassifyOptions { home_dirs: vec![env.get("HOME").cloned().unwrap_or_default()], ..Default::default() }));
        let args = vec!["--version".to_owned()];
        let child = spawn_provider_child(SpawnProviderChildOptions { command: bin, args, env, cwd: self.ctx.tmp_dir(), kill_grace_ms: None })?;
        let stdout = Rc::new(RefCell::new(String::new()));
        let read = stdout.clone();
        child.stdout.on_text(move |chunk| {
            let mut text = read.borrow_mut();
            text.push_str(chunk);
            if str16::len(&text) > 4096 {
                *text = str16::slice(&text, 0, 4096).into_owned();
            }
        });
        let captured = stderr.clone();
        child.stderr.on_text(move |chunk| {
            captured.push(chunk);
        });
        let (exited, wedged) = (child.exited.clone(), child.clone());
        let options = DeadlineOptions::new("opencode --version", VERSION_PROBE_TIMEOUT_MS).on_timeout(move || wedged.kill().detach());
        if let Err(error) = with_deadline(async move { Ok(exited.await) }, options).await {
            let detail = json!({ "error": error.message(), "stderr": stderr.excerpt() });
            self.ctx.logger.warn("opencode --version probe failed", Some(detail.into()));
            return Ok(VersionProbe { installed: true, version: None });
        }
        let version = parse_semver(Some(&stdout.borrow())).map(|parsed| format!("{}.{}.{}", parsed.major, parsed.minor, parsed.patch));
        Ok(VersionProbe { installed: true, version })
    }

    // --- Snapshot ---

    fn cache_snapshot(&self, snapshot: &ProviderSnapshot) {
        self.cached_snapshot.replace(Some(CachedAt::now(snapshot.clone())));
    }

    /// [`AgentAdapter::refresh_snapshot`]'s work, one at a time. `cwd` is resolved.
    async fn probe_snapshot(self: Rc<Self>, cwd: Option<String>) -> Result<ProviderSnapshot> {
        let bin_signature = Some(self.bin_signature().await);
        if bin_signature != *self.cached_bin_signature.borrow() {
            self.cached_bin_signature.replace(bin_signature);
            self.cached_snapshot.take();
            self.cached_version.take();
            self.cached_cli_inventory.take();
        }
        let cached = self.cached_snapshot.borrow().clone();
        // A cwd already present is never re-probed (§4.6.4).
        if let Some(cached) = cached.as_ref().filter(|cached| cached.is_fresh())
            && cwd.as_ref().is_none_or(|cwd| self.workspace_snapshots.borrow().contains_key(cwd))
        {
            return Ok(cached.value.clone());
        }
        let previous = cached.map(|cached| cached.value);

        let checked_at = self.ctx.clock.now_iso();
        let probe = self.probe_version().await?;
        if !probe.installed {
            let snapshot = unusable_snapshot(UnusableSnapshotInput { installed: false, checked_at: &checked_at, ..Default::default() });
            self.cache_snapshot(&snapshot);
            return Ok(snapshot);
        }
        let version = probe.version.as_deref();
        if !meets_minimum_open_code_version(version) {
            let snapshot = unusable_snapshot(UnusableSnapshotInput { installed: true, version, checked_at: &checked_at, ..Default::default() });
            // An unread version is retried by the next refresh, not served for the TTL.
            if version.is_some() {
                self.cache_snapshot(&snapshot);
            }
            return Ok(snapshot);
        }

        let Some(cwd) = cwd else {
            // §4.5 "Catalogue fallbacks": with no project directory there is no server to start, so the machine-level catalogue comes from the CLI.
            // Without this the host's background refresh, which never carries a cwd, would leave the OpenCode card with no models and unknown auth
            // until a thread opened.
            let snapshot = self.machine_snapshot_from_cli(version, &checked_at, previous).await;
            self.cache_snapshot(&snapshot);
            return Ok(snapshot);
        };

        // E9: the cold probe measured 10 435 ms against the host's 10 s budget, so the user's FIRST visit to Settings showed no OpenCode at all. Two
        // things fixed that, and both are load-bearing:
        //
        //  1. the four catalogue reads are CONCURRENT (`load_open_code_inventory`), which alone brought a cold probe to ~7.4 s and a warm one to
        //     ~20 ms;
        //  2. the two phases are budgeted SEPARATELY (waiting for the server to report ready, `handshake_ms` + `health_ms` inside the pool, and then
        //     reading the catalogue, `auth_probe_ms`/`probe_ms` per call), and the host gives this probe `OPENCODE_SNAPSHOT_TIMEOUT_MS` to cover both
        //     rather than the auth window that covered neither.
        //
        // The CLI inventory is deliberately NOT used here as a fast path: it and `opencode serve` open the same SQLite database, and running them
        // together makes the server fail to start with `database is locked` (measured, not theorised). It stays where it is needed and safe: the
        // cwd-less probe, which starts no server at all.
        //
        // The pool is keyed on the PROJECT dir, resolved the same way a session keys it (R4 #6): a probe and a thread in one project must never end up
        // starting two servers because one spelled the path differently. The probe reads the GLOBAL server: the catalogue is the project's, not a
        // keyed thread's.
        let project_dir = project_dir_for(&cwd, None);
        let cold = !self.pool.is_warm(&project_dir, None);
        let started_at = now_ms();
        let server = self.pool.acquire(&project_dir, None, None).await;
        let snapshot = match &server {
            Ok(server) => {
                if cold {
                    let detail = json!({ "projectDir": project_dir, "readyMs": now_ms() - started_at });
                    self.ctx.logger.info("opencode snapshot started a server", Some(detail.into()));
                }
                self.server_snapshot(server, cwd, checked_at, previous).await
            }
            Err(error) => {
                let message = Some(error.message().to_owned());
                self.ctx.logger.warn("opencode snapshot probe failed", Some(json!({ "cwd": cwd, "error": message }).into()));
                match previous {
                    Some(previous) => ProviderSnapshot { checked_at, status: ProviderSnapshotStatus::Degraded, message, ..previous },
                    None => unusable_snapshot(UnusableSnapshotInput {
                        installed: true,
                        version,
                        checked_at: &checked_at,
                        message,
                        status: Some(ProviderSnapshotStatus::Error),
                    }),
                }
            }
        };
        self.cache_snapshot(&snapshot);
        if let Ok(server) = server {
            server.release();
        }
        Ok(snapshot)
    }

    /// The catalogue of `server`, which stays the project's overlay for `cwd`.
    async fn server_snapshot(&self, server: &OpenCodeServerHandle, cwd: String, checked_at: String, previous: Option<ProviderSnapshot>) -> ProviderSnapshot {
        let inventory = load_open_code_inventory(&server.client(&cwd, None)).await;
        let (slash_commands, skills) = self.merge_inventory(&inventory, previous.as_ref());
        let workspace =
            WorkspaceSnapshot { cwd: cwd.clone(), checked_at: checked_at.clone(), slash_commands: slash_commands.clone(), skills: skills.clone(), origin: rt::Origin::new() };
        let workspace_snapshots = {
            let mut overlays = self.workspace_snapshots.borrow_mut();
            overlays.shift_remove(&cwd);
            overlays.insert(cwd, workspace);
            retain_workspace_snapshots(&mut overlays)
        };
        let snapshot = build_snapshot(BuildSnapshotInput {
            context_maximums: Some(&server.context_maximums),
            workspace_snapshots: Some(workspace_snapshots),
            ..BuildSnapshotInput::new(&server.version, &checked_at, &inventory)
        });
        ProviderSnapshot { slash_commands, skills, ..snapshot }
    }

    /// The machine-level snapshot, from the CLI rather than from a server (§4.5 "Catalogue fallbacks"). The probe runs in the appdir tmp dir on
    /// purpose: `opencode` walks **up** from its cwd for project config, and a directory with none is what makes this catalogue machine-level.
    ///
    /// A failure never blanks a good snapshot (§4.6.4): it degrades the status and keeps the last models, commands and skills.
    async fn machine_snapshot_from_cli(&self, version: Option<&str>, checked_at: &str, previous: Option<ProviderSnapshot>) -> ProviderSnapshot {
        let error = match self.cli_inventory().await {
            Ok(inventory) => {
                let overlays = {
                    let mut overlays = self.workspace_snapshots.borrow_mut();
                    (!overlays.is_empty()).then(|| retain_workspace_snapshots(&mut overlays))
                };
                let input = BuildSnapshotInput::new(version.unwrap_or("0.0.0"), checked_at, &inventory);
                let snapshot = build_snapshot(BuildSnapshotInput { workspace_snapshots: overlays, ..input });
                // The CLI has no `command.list` equivalent, so a machine-level probe keeps whatever commands the last server-backed probe found.
                return ProviderSnapshot {
                    slash_commands: keep_non_empty(&snapshot.slash_commands, previous.as_ref().map(|previous| &*previous.slash_commands)),
                    skills: keep_non_empty(&snapshot.skills, previous.as_ref().map(|previous| &*previous.skills)),
                    ..snapshot
                };
            }
            Err(error) => error,
        };
        let message = Some(error.message().to_owned());
        self.ctx.logger.warn("opencode CLI inventory failed", Some(json!({ "error": message }).into()));
        match previous {
            Some(previous) => ProviderSnapshot {
                installed: true,
                version: version.map(str::to_owned),
                checked_at: checked_at.to_owned(),
                status: ProviderSnapshotStatus::Degraded,
                message,
                ..previous
            },
            None => unusable_snapshot(UnusableSnapshotInput { installed: true, version, checked_at, message, status: Some(ProviderSnapshotStatus::Error) }),
        }
    }

    async fn cli_inventory(&self) -> Result<Rc<OpenCodeInventory>> {
        let cached = self.cached_cli_inventory.borrow().clone();
        if let Some(cached) = cached.filter(CachedAt::is_fresh) {
            return Ok(cached.value);
        }
        let bin = self.resolve_bin().await?;
        let input = LoadInventoryFromCliInput {
            bin,
            cwd: self.ctx.tmp_dir(),
            env: self.ctx.build_env(system_env_input("probe".to_owned(), None))?,
            logger: Some(self.ctx.logger.clone()),
            signal: Some(self.ctx.signal.clone()),
        };
        let inventory = Rc::new(load_inventory_from_cli(input).await?);
        self.cached_cli_inventory.replace(Some(CachedAt::now(inventory.clone())));
        Ok(inventory)
    }

    /// The inventory's commands and skills; a list it has none of keeps the previous snapshot's.
    fn merge_inventory(&self, inventory: &OpenCodeInventory, previous: Option<&ProviderSnapshot>) -> (Vec<SlashCommand>, Vec<Skill>) {
        let version = previous.and_then(|previous| previous.version.as_deref()).unwrap_or("0.0.0");
        let built = build_snapshot(BuildSnapshotInput::new(version, &self.ctx.clock.now_iso(), inventory));
        (
            keep_non_empty(&built.slash_commands, previous.map(|previous| &*previous.slash_commands)),
            keep_non_empty(&built.skills, previous.map(|previous| &*previous.skills)),
        )
    }

    // --- Sessions ---

    fn session(&self, thread_id: &str) -> Option<Rc<OpenCodeThreadSession>> {
        self.sessions.borrow().get(thread_id).cloned()
    }

    fn require(&self, thread_id: &str) -> Result<Rc<OpenCodeThreadSession>> {
        self.session(thread_id).ok_or_else(|| Error::new(format!("OpenCode has no live session for thread {thread_id}.")))
    }

    async fn start(self: &Rc<Self>, input: StartSessionInput) -> Result<ProviderSession> {
        let thread_id = input.thread_id.clone();
        let existing = self.starting.borrow().get(&thread_id).cloned();
        if let Some(existing) = existing {
            return Ok(existing.await?.session());
        }
        if let Some(live) = self.session(&thread_id) {
            // One live session per thread (§3.1): a restart stops the old one first, so a resume cursor is never advanced by two processes.
            live.stop(OpenCodeStopInput::new("restarted", true)).await;
        }
        // A thread a server recycle let go of comes back through here like any other start: the host hands in the binding's cursor.
        self.recycled.borrow_mut().shift_remove(&thread_id);

        let (adapter, started) = (self.clone(), thread_id.clone());
        let start = rt::spawn(async move {
            let session = adapter.do_start(input).await;
            adapter.starting.borrow_mut().shift_remove(&started);
            session
        });
        // A start that never had to wait has already left the map (TS: its first wait always comes before this line).
        if !start.is_settled() {
            self.starting.borrow_mut().insert(thread_id, start.clone());
        }
        Ok(start.await?.session())
    }

    async fn do_start(self: &Rc<Self>, input: StartSessionInput) -> Result<Rc<OpenCodeThreadSession>> {
        if input.home.kind != AccountHomeKind::System {
            // Refuse rather than drop: see the module header. A shared server has one `OPENCODE_DATA`, so honouring a per-thread home is not possible
            // while the project's threads share a process.
            return Err(Error::new(format!(
                "OpenCode runs one server per project under the system identity, so it cannot bind the '{}' account home. Use the system identity for OpenCode threads.",
                input.home.kind
            )));
        }
        assert_profile_server_pool(input.profile.as_ref(), input.server_pool.as_ref()).await?;
        // boxes: a box project's directory is named as the box knows it (identity on a POSIX box).
        let cwd = thread_directory(&input.cwd, input.box_.as_ref());
        // The SERVER is keyed by the project and the thread's pool key (global unless its launch config names one); the thread's own `cwd` still travels
        // per request as the client-level `directory` (§4.5 "there is no cwd on the process"), so a subdirectory thread shares the project's server
        // while still scoping every call to itself.
        let project_dir = project_dir_for(&input.cwd, input.project_path.as_deref());
        // boxes (spec 2026-10-19 §8.5): the project's server runs in its box (API-key logins only).
        let box_server = match &input.box_ {
            Some(box_) => {
                let start = OpenCodeBoxStart {
                    profile: input.profile.clone(),
                    resume_cursor: input.resume_cursor.clone(),
                    ..OpenCodeBoxStart::new(input.thread_id.clone(), input.home.clone(), input.cwd.clone(), box_.clone())
                };
                Some(self.prepare_box_server(start, &project_dir).await?)
            }
            None => None,
        };
        let launch = box_server.as_ref().map(|box_server| box_server.launch.clone());
        let server = match self.pool.acquire(&project_dir, input.server_pool.as_ref(), box_server).await {
            Ok(server) => server,
            Err(error) => {
                if let Some(launch) = &launch {
                    launch.close().await;
                }
                return Err(error);
            }
        };
        let thread_id = input.thread_id.clone();
        self.servers.borrow_mut().insert(thread_id.clone(), server.clone());
        let mut revoke: Option<Rc<dyn Fn()>> = None;
        match self.open_session(&input, &cwd, &server, launch.as_ref(), &mut revoke).await {
            Ok(session) => {
                self.sessions.borrow_mut().insert(thread_id.clone(), session.clone());
                self.start_inputs.borrow_mut().insert(thread_id, input);
                // §4.6.4: the per-cwd catalogue refresh is forked so it never delays the turn that follows. boxes: never for a box project (its server is
                // the box's).
                if launch.is_none() {
                    self.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd), ..Default::default() }).detach();
                }
                Ok(session)
            }
            Err(error) => {
                if let Some(revoke) = revoke {
                    revoke();
                }
                server.release();
                self.servers.borrow_mut().shift_remove(&thread_id);
                if let Some(launch) = &launch {
                    launch.close().await;
                }
                Err(error)
            }
        }
    }

    /// The thread's session on `server`. `revoke` is set as soon as its session-tool credential is issued.
    async fn open_session(
        self: &Rc<Self>,
        input: &StartSessionInput,
        cwd: &str,
        server: &Rc<OpenCodeServerHandle>,
        launch: Option<&Rc<BoxLaunch>>,
        revoke: &mut Option<Rc<dyn Fn()>>,
    ) -> Result<Rc<OpenCodeThreadSession>> {
        let thread_id = &input.thread_id;
        // Resolved BEFORE the session starts so the meter has its denominator from the first `step-finish`: a window that arrives late is exactly the
        // on/off flicker §7.6 forbids, because the client keeps only the latest reading.
        let context_limits = self.model_context_limits(server, cwd).await;
        // Design 2026-10-14 §1.2: the thread's own credential, registered on the shared server under the thread's own name (`session_tools.rs`). This
        // issue revokes the thread's previous one; the session revokes this.
        let tools = issue_session_tools_grant(
            &self.ctx,
            thread_id,
            &SessionToolsLaunch {
                agent: AgentAdapterId::Opencode,
                home: launch_home_key(&input.home),
                project: input.project_path.clone().unwrap_or_else(|| input.cwd.clone()),
            },
        )
        .await?;
        let mut session_tools = None;
        if let Some(grant) = tools.grant {
            *revoke = Some(grant.revoke.clone());
            let server_name = open_code_session_tools_server_name(thread_id);
            // boxes: the thread's own session-tool server is a local one in the box, behind the bridge.
            let bridge = match launch {
                Some(launch) => {
                    let headers = IndexMap::from([("Authorization".to_owned(), grant.authorization.clone())]);
                    let argv = launch.bridge_http(&server_name, &grant.url, headers).await?;
                    Some(OpenCodeSessionToolsBridge { command: [argv.command].into_iter().chain(argv.args).collect() })
                }
                None => None,
            };
            session_tools = Some(OpenCodeSessionToolsLaunch {
                server_name,
                url: grant.url.clone(),
                authorization: grant.authorization.clone(),
                instructions: grant.prepared.instructions.clone(),
                deny: Some(grant.prepared.deny.clone()),
                names: Some(grant.prepared.names.clone()),
                revoke: grant.revoke.clone(),
                bridge,
            });
        }
        let (emitter, closer, closing) = (self.me.clone(), self.me.clone(), launch.cloned());
        let deps = OpenCodeThreadSessionDeps {
            // boxes: attachments are copied into the box and named by their box path.
            ctx: launch.map_or_else(|| self.ctx.clone(), |launch| launch.adapter_context(&self.ctx)),
            emit: Rc::new(move |event| {
                if let Some(adapter) = emitter.upgrade() {
                    adapter.emit(event);
                }
            }),
            on_closed: Rc::new(move |thread_id| {
                if let Some(adapter) = closer.upgrade() {
                    adapter.sessions.borrow_mut().shift_remove(thread_id);
                    adapter.servers.borrow_mut().shift_remove(thread_id);
                    adapter.start_inputs.borrow_mut().shift_remove(thread_id);
                }
                if let Some(launch) = &closing {
                    launch.close().detach();
                }
            }),
        };
        let start = StartOpenCodeSessionInput {
            title: input.title.clone(),
            resume_cursor: input.resume_cursor.clone(),
            require_resume: input.require_resume == Some(true),
            context_limits: Some(context_limits),
            // The isolation rules whenever the host has session tools: this thread's own grant may have failed, its co-tenants' did not.
            isolate_session_tools: self.ctx.session_tools.is_some(),
            // §12.1: denied with or without the thread's own grant.
            denied_mcp_servers: Some(tools.prepared.map(|prepared| prepared.deny.clone()).unwrap_or_default()),
            session_tools,
            ..StartOpenCodeSessionInput::new(thread_id, cwd, input.model_selection.clone(), input.runtime_mode, server.clone())
        };
        OpenCodeThreadSession::start(deps, start).await
    }

    /// boxes: what a box project's server starts with, over the project's launcher env.
    async fn prepare_box_server(&self, start: OpenCodeBoxStart, project_dir: &str) -> Result<OpenCodeBoxServer> {
        let host_env = self.ctx.build_env(system_env_input(format!("project:{project_dir}"), Some(project_dir.to_owned())))?;
        prepare_open_code_box_server(PrepareOpenCodeBoxServerInput { context: &self.ctx, start, host_env }).await
    }

    /// The server's `provider/model → limit.context` map, one read per server.
    ///
    /// A failure answers an EMPTY map rather than failing: a missing denominator degrades the meter to a bare token count, and a catalogue read must
    /// never be the reason a thread fails to open.
    async fn model_context_limits(self: &Rc<Self>, server: &Rc<OpenCodeServerHandle>, cwd: &str) -> Rc<IndexMap<String, i64>> {
        let cached = self.context_limits.borrow().get(&server.url).cloned();
        if let Some(cached) = cached {
            return cached.await;
        }
        let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.auth_probe_ms);
        let providers = server.client(cwd, None).get::<Value>(open_code_routes::PROVIDERS, options);
        // A read that failed at once is not cached either.
        let failed = matches!(providers.peek(), Some(Err(_)));
        let (adapter, url) = (self.clone(), server.url.clone());
        let pending = rt::spawn(async move {
            match providers.await {
                // An answer that is no catalogue names no window: it is no failure.
                Ok(answer) => {
                    let providers = Some(answer).filter(Value::is_object).and_then(|answer| rt::json::from_value::<ProviderListResponse>(answer).ok());
                    Rc::new(model_context_limits(&providers.unwrap_or_default()))
                }
                Err(error) => {
                    let detail = json!({ "url": url, "error": error.message() });
                    adapter.ctx.logger.warn("opencode context-window catalogue read failed", Some(detail.into()));
                    // Not cached as a failure: the next thread on this server tries again.
                    adapter.context_limits.borrow_mut().shift_remove(&url);
                    Rc::default()
                }
            }
        });
        if !failed {
            self.context_limits.borrow_mut().insert(server.url.clone(), pending.clone());
        }
        pending.await
    }

    /// Brings back a thread whose idle session a server recycle let go of (agent profile §4.8), from where the recycle left it.
    async fn revive(self: &Rc<Self>, thread_id: &str) -> Result<()> {
        let recycled = self.recycled.borrow().get(thread_id).cloned();
        if let Some(recycled) = recycled.filter(|_| !self.has_session(thread_id)) {
            self.start_session(recycled).await?;
        }
        Ok(())
    }

    /// Runs `op` on the thread's live session. A thread whose idle session a server recycle let go of (agent profile §4.8) is brought back first, as
    /// `send_turn`'s backstop does. The whole call counts as work in flight, so a recycle defers rather than stopping the server under it, and
    /// re-checks once it ends.
    fn with_session<T, F>(&self, thread_id: &str, op: impl FnOnce(Rc<OpenCodeThreadSession>) -> F + 'static) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let thread_id = thread_id.to_owned();
        self.run(|adapter| async move {
            *adapter.in_flight.borrow_mut().entry(thread_id.clone()).or_default() += 1;
            let done = async {
                adapter.revive(&thread_id).await?;
                op(adapter.require(&thread_id)?).await
            }
            .await;
            {
                let mut in_flight = adapter.in_flight.borrow_mut();
                let left = in_flight.get(&thread_id).copied().unwrap_or(1) - 1;
                if left > 0 {
                    in_flight.insert(thread_id.clone(), left);
                } else {
                    in_flight.shift_remove(&thread_id);
                }
            }
            adapter.note_settled(&thread_id);
            done
        })
    }

    async fn fork(self: &Rc<Self>, input: ForkConversationInput) -> Result<ForkConversationResult> {
        if input.home.kind != AccountHomeKind::System {
            return Err(Error::new(format!(
                "OpenCode runs one server per project under the system identity, so it cannot bind the '{}' account home.",
                input.home.kind
            )));
        }
        assert_profile_server_pool(input.profile.as_ref(), input.server_pool.as_ref()).await?;
        let cut = input.cut.first_removed_turn_id.as_deref();
        let source = match self.session(&input.source_thread_id) {
            Some(live) => Some(live.fork_source(cut)),
            None => parse_open_code_resume(Some(&input.source_resume_cursor)).map(|saved| OpenCodeForkSource {
                message_id: cut.map(|cut| {
                    let forked = saved.forked_message_ids.iter().flatten().find(|(id, _)| id == cut);
                    forked.map_or_else(|| cut.to_owned(), |(_, current)| current.clone())
                }),
                session_id: saved.session_id,
            }),
        };
        let source = source.ok_or_else(|| Error::new(OPENCODE_FORK_NO_SESSION))?;
        // boxes: a box parent's session store is the box's: the fork runs on the box's server.
        let directory = thread_directory(&input.cwd, input.box_.as_ref());
        let project_dir = project_dir_for(&input.cwd, Some(&input.project_path));
        let box_server = match input.box_ {
            Some(box_) => {
                let start = OpenCodeBoxStart { profile: input.profile, ..OpenCodeBoxStart::new(input.thread_id, input.home, input.cwd, box_) };
                Some(self.prepare_box_server(start, &project_dir).await?)
            }
            None => None,
        };
        let launch = box_server.as_ref().map(|box_server| box_server.launch.clone());
        // On the CHILD's server: the session store is shared by every key's server, so the fork is visible wherever the child then resumes it.
        let server = self.pool.acquire(&project_dir, input.server_pool.as_ref(), box_server).await;
        if let Some(launch) = launch {
            // The pool keeps what it started with; this launch's own registrations end here.
            launch.close().await;
        }
        let server = server?;
        let forked = fork_open_code_session(ForkOpenCodeSessionInput {
            client: server.client(&directory, None),
            source_session_id: source.session_id,
            first_removed_message_id: source.message_id,
            directory,
        })
        .await;
        server.release();
        Ok(ForkConversationResult { resume_cursor: OpenCodeResumeCursor::new(forked?).to_value() })
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> AgentAdapterId {
        ADAPTER_ID
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(OPENCODE_CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods { session_catalog: true, project_history: true, fork_conversation: true, recycle_idle_servers: true, ..Default::default() }
    }

    /// One live session per thread (§3.1): a restart stops the old one first, so a resume cursor is never advanced by two processes. Concurrent
    /// starts of one thread share one session.
    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        self.run(|adapter| async move { adapter.start(input).await })
    }
    /// A turn on a thread a server recycle let go of brings its session back first; any other thread with no live session is refused.
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        self.run(|adapter| async move {
            let thread_id = input.thread_id.clone();
            // Backstop for agent profile §4.8: the host's `ensure_session` restarts a thread a recycle let go of, and nothing it awaits sits
            // between that and this call; but should a turn ever arrive first, it brings the session back from where the recycle left it rather
            // than failing.
            adapter.revive(&thread_id).await?;
            let Some(session) = adapter.session(&thread_id) else {
                return Err(Error::new(format!("OpenCode has no live session for thread {thread_id}; start one first.")));
            };
            if input.continuation == Some(true) && str16::trim(&input.input).is_empty() {
                // §4.1: promptless continuation is validated, not assumed: OpenCode does not declare `promptless_turn_continuation`.
                return Err(Error::new("OpenCode does not support a continuation turn with no prompt."));
            }
            let sent = session.send_turn(input).await;
            adapter.note_settled(&thread_id);
            sent
        })
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let (thread_id, turn_id) = (thread_id.to_owned(), turn_id.map(str::to_owned));
        self.run(|adapter| async move {
            let interrupted = match adapter.session(&thread_id) {
                Some(session) => session.interrupt_turn(turn_id.as_deref()).await,
                None => Ok(()),
            };
            adapter.note_settled(&thread_id);
            interrupted
        })
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        self.require(thread_id).map_or_else(rejected, |session| session.respond_to_approval(request_id, decision, options))
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        self.require(thread_id).map_or_else(rejected, |session| session.respond_to_user_input(request_id, answers))
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        self.with_session(thread_id, |session| async move { session.compact().await })
    }
    /// The live thread's own catalog: `/command` and `/skill` of the server IT runs on (a profile thread's keyed server reads the profile's config
    /// dir), scoped to its cwd, never the global server the snapshot probe reads. `None` without a live session or when neither read answered.
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        let server = self.servers.borrow().get(thread_id).cloned();
        let cwd = self.start_inputs.borrow().get(thread_id).map(|input| resolve(&[&input.cwd]));
        let (Some(server), Some(cwd), true) = (server, cwd, self.has_session(thread_id)) else { return Promise::resolved(Ok(None)) };
        let client = server.client(&cwd, None);
        rt::spawn(async move { Ok(load_open_code_catalog(&client).await) })
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        self.with_session(thread_id, |session| async move { session.read_thread().await })
    }
    /// E6: replay a conversation this host never saw. A thread adopted from an upstream `ses_…` has no `events.ndjson` behind it: the transcript
    /// lives only in OpenCode's own store, which `read_thread` already reads.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        let (ids, clock) = (self.ctx.ids.clone(), self.ctx.clock.clone());
        let ctx = ProjectHistoryContext { event_id: Rc::new(move || ids.event_id()), now_iso: Rc::new(move || clock.now_iso()) };
        Ok(project_open_code_history(snapshot, &ctx))
    }
    /// OpenCode **can** roll back (by forking, never by `session.revert`), so the only refusals here are a missing session and a count that is not
    /// positive; with `target` the session itself cuts at the named turn, and refuses an id it cannot find (§5.5, `RollbackTarget`).
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        self.with_session(thread_id, move |session| async move {
            if num_turns <= 0 {
                return Err(Error::new("OpenCode rollback needs a positive number of turns."));
            }
            session.rollback_thread(num_turns, target).await?;
            Ok(Some(session.session()))
        })
    }
    /// Thread lineage (spec 2026-10-14 §6): `POST /session/:id/fork` on the child's server (`fork.rs`), the source's too unless their pool keys
    /// differ, and either way the session store behind it is the same. A live source session is only read (its current upstream session and its
    /// rewinds' id map), never re-pointed.
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        self.run(|adapter| async move { adapter.fork(input).await })
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.sessions.borrow().values().map(|session| session.session()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.sessions.borrow().contains_key(thread_id)
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        // A thread a recycle let go of has no session to stop; forget how to bring it back.
        self.recycled.borrow_mut().shift_remove(thread_id);
        let Some(session) = self.session(thread_id) else { return Promise::resolved(Ok(())) };
        let stopped = session.stop(OpenCodeStopInput::new("stopped by host", true));
        rt::spawn(async move {
            stopped.await;
            Ok(())
        })
    }
    /// `POST /opencode/recycle-idle`: `opencode serve` reads its global config once, at start, so after the agent profile writes OpenCode config
    /// every server has to be restarted before a turn sees it. Each project's server is stopped now when nothing runs on it: every session on it
    /// idle (`is_idle_for_recycle`), no probe or session start holding it, none of its threads' events still undelivered. Its threads' sessions are
    /// let go of silently (`detach_for_recycle`: no `session.exited`, cursor untouched), and each thread's next turn starts a fresh server through
    /// the host's usual `ensure_session`. A server with work running is marked instead and recycled ONCE, the first time it is found idle afterwards
    /// (re-checked after its events, a released reference and each operation's end); running turns are never disturbed.
    ///
    /// `recycled` counts servers stopped by this call, `deferred` the ones marked. `pool_key` narrows the call to the servers of that key (every
    /// project's): a keyed server's own config changed, nobody else's.
    fn recycle_idle_servers(&self, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        let mut answer = RecycleIdleServersResult::default();
        if self.events.stopped.get() || self.ctx.signal.aborted() {
            return Promise::resolved(Ok(answer));
        }
        let mut targets: IndexSet<OpenCodeServerRef> = self.pool.servers().into_iter().collect();
        targets.extend(self.recycle_pending.borrow().iter().cloned());
        targets.retain(|server| pool_key.is_none_or(|pool_key| server.pool_key == pool_key));
        let mut stops = vec![];
        for server in targets {
            let outcome = self.try_recycle(&server);
            if let Recycle::Busy = outcome {
                answer.deferred += 1;
                self.recycle_pending.borrow_mut().insert(server);
                continue;
            }
            self.recycle_pending.borrow_mut().shift_remove(&server);
            if let Recycle::Stopping(stop) = outcome {
                answer.recycled += 1;
                stops.push(stop);
            }
        }
        if answer.recycled > 0 || answer.deferred > 0 {
            let detail = json!({ "recycled": answer.recycled, "deferred": answer.deferred });
            self.ctx.logger.info("opencode servers recycled for a config change", Some(detail.into()));
        }
        rt::spawn(async move {
            promise::all_settled(stops).await;
            Ok(answer)
        })
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        self.recycle_pending.take();
        self.recycled.take();
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        let stops: Vec<_> = sessions.iter().map(|session| session.stop(OpenCodeStopInput::new("host is shutting down", true))).collect();
        self.run(|adapter| async move {
            promise::all_settled(stops).await;
            adapter.pool.stop_all().await?;
            adapter.events.stopped.set(true);
            adapter.events.wake();
            Ok(())
        })
    }
    /// One call, not two (§4.1). Probes **never authenticate** and never open a real session: the whole inventory comes off `GET /provider` and
    /// friends on a server this adapter may already be running for the project. Without a `cwd` it comes from the CLI, and no server is started.
    ///
    /// The gate runs on **both** `opencode --version` and the server's own health response, because an already-running server can be older than the
    /// binary on PATH (§3.2).
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        self.run(|adapter| adapter.snapshot_lock.run({
            let adapter = adapter.clone();
            move || async move { adapter.probe_snapshot(input.cwd.map(|cwd| resolve(&[&cwd]))).await }
        }))
    }
    /// §3.2 layer one. No I/O (`adapters/pending.rs`).
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_open_code_snapshot(checked_at)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}

fn rejected<T: Clone + 'static>(error: Error) -> Promise<Result<T>> {
    Promise::resolved(Err(error))
}

/// The server a handle holds.
fn server_ref(server: &OpenCodeServerHandle) -> OpenCodeServerRef {
    OpenCodeServerRef { project_dir: server.project_dir.clone(), pool_key: server.pool_key.clone() }
}

/// The directory a thread's calls are scoped to: its `cwd`, as the box knows it when it has one.
fn thread_directory(cwd: &str, box_: Option<&HostThreadBox>) -> String {
    let resolved = resolve(&[cwd]);
    match box_ {
        Some(box_) => map_host_value(&box_.paths, &resolved),
        None => resolved,
    }
}

/// Agent Profiles: OpenCode reads no per-thread profile: a profile thread is isolated ONLY by running on its prepared version's keyed server
/// (`server_pool.key` = [`opencode_profile_pool_key`], its env pointing the server at the version's config). A profile start or fork without that key
/// (the account's global server, another version's key) would run with the GLOBAL setup, so it is refused, as is one whose manifest does not load.
async fn assert_profile_server_pool(profile: Option<&HostThreadProfile>, server_pool: Option<&OpenCodeServerPoolSpec>) -> Result<()> {
    let Some(profile) = profile else { return Ok(()) };
    load_profile_manifest::<OpenCodePreparedSection>(Some(profile)).await?;
    let expected = opencode_profile_pool_key(&profile.profile_id, &profile.prepared_dir);
    if server_pool.is_none_or(|pool| pool.key != expected) {
        return Err(ProfileLaunchError::new(
            "This chat's Agent Profile was not handed its own OpenCode server, so the agent was not started (it would have run with the Global setup). Try again in a moment.",
        )
        .into());
    }
    Ok(())
}

/// The project directory a thread belongs to: half the pool's key, and the whole basis of §3.2's "one `opencode serve` **per project**, shared by its
/// threads". `cwd` is the fallback for a start that names no project.
///
/// The path is resolved, never trusted verbatim: a directory that does not exist is **not** rejected by the server; it silently serves a different
/// instance scope (fixtures README observation 21). The **snapshot probe**, which carries a `cwd` and nothing else, keys the pool through this same
/// function: two spellings of one project must not start two servers, whichever surface asked.
fn project_dir_for(cwd: &str, project_path: Option<&str>) -> String {
    resolve(&[project_path.filter(|path| !str16::trim(path).is_empty()).unwrap_or(cwd)])
}

#[cfg(test)]
#[path = "context_windows_test.rs"]
mod context_windows_test;
#[cfg(test)]
#[path = "project_key_test.rs"]
mod project_key_test;
#[cfg(test)]
#[path = "recycle_test.rs"]
mod recycle_test;
#[cfg(test)]
#[path = "snapshot_budget_test.rs"]
mod snapshot_budget_test;
