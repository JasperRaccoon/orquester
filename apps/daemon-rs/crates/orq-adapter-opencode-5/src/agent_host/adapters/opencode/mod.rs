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

use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::{OPENCODE_CAPABILITIES, OpenCodeInventory};
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::{
    OpenCodeServerHandle, OpenCodeServerPool, OpenCodeServerPoolOptions, OpenCodeServerRef,
};
use orq_adapter_opencode_4::agent_host::adapters::opencode::session::OpenCodeThreadSession;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMethods, AgentAdapter, ApprovalResponseOptions, BuildEnvInput, ForkConversationInput, ForkConversationResult,
    RecycleIdleServersResult, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput, SendTurnResult, SessionCatalog,
    StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_support_1::agent_host::support::stderr::StderrLineClass;
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderSession, ProviderSnapshot, RuntimeEvent,
    ThreadSnapshot, WorkspaceSnapshot,
};
use orq_github_links_1::agent_host::adapters::opencode::util::Mutex;
use rt::{Deferred, Error, Promise, Result};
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
        todo!()
    }
}

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the pool, an event
/// waiter or the context is called.
struct OpenCodeAdapter {
    me: Weak<OpenCodeAdapter>,
    ctx: AdapterContext,
    pool: Rc<OpenCodeServerPool>,
    events: Rc<OpenCodeEvents>,
    /// By thread id, as every map below that does not say otherwise.
    sessions: RefCell<IndexMap<String, Rc<OpenCodeThreadSession>>>,
    starting: RefCell<IndexMap<String, Promise<Result<Rc<OpenCodeThreadSession>>>>>,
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

    /// Re-check a deferred recycle of `server` once the current burst of work has run (never a timer).
    fn schedule_recycle_check(self: &Rc<Self>, server: &OpenCodeServerRef) {
        todo!()
    }

    /// The `opencode` binary of the session PATH, resolved once.
    async fn resolve_bin(&self) -> Result<String> {
        todo!()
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
        todo!()
    }
    /// A turn on a thread a server recycle let go of brings its session back first; any other thread with no live session is refused.
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    /// The live thread's own catalog: `/command` and `/skill` of the server IT runs on (a profile thread's keyed server reads the profile's config
    /// dir), scoped to its cwd, never the global server the snapshot probe reads. `None` without a live session or when neither read answered.
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        todo!()
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }
    /// E6: replay a conversation this host never saw. A thread adopted from an upstream `ses_…` has no `events.ndjson` behind it: the transcript
    /// lives only in OpenCode's own store, which `read_thread` already reads.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        todo!()
    }
    /// OpenCode **can** roll back (by forking, never by `session.revert`), so the only refusals here are a missing session and a count that is not
    /// positive; with `target` the session itself cuts at the named turn, and refuses an id it cannot find (§5.5, `RollbackTarget`).
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        todo!()
    }
    /// Thread lineage (spec 2026-10-14 §6): `POST /session/:id/fork` on the child's server (`fork.rs`), the source's too unless their pool keys
    /// differ, and either way the session store behind it is the same. A live source session is only read (its current upstream session and its
    /// rewinds' id map), never re-pointed.
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        todo!()
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.sessions.borrow().values().map(|session| session.session()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.sessions.borrow().contains_key(thread_id)
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        todo!()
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
        todo!()
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        todo!()
    }
    /// One call, not two (§4.1). Probes **never authenticate** and never open a real session: the whole inventory comes off `GET /provider` and
    /// friends on a server this adapter may already be running for the project. Without a `cwd` it comes from the CLI, and no server is started.
    ///
    /// The gate runs on **both** `opencode --version` and the server's own health response, because an already-running server can be older than the
    /// binary on PATH (§3.2).
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        todo!()
    }
    /// §3.2 layer one. No I/O (`adapters/pending.rs`).
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_open_code_snapshot(checked_at)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}
