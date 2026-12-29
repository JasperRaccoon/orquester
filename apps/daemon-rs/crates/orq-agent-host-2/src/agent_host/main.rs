//! Port of apps/daemon/src/agent-host/main.ts
//!
//! Agent host: the process entry and composition root.
//!
//! A separate long-lived process (the daemon binary's `agent-host` subcommand, `AGENT_HOST_SUBCOMMAND` of the supervisor), in a tmux service session
//! (`orqsvc-agent-host`) so `KillMode=process` cannot take it down with a deploy. It hosts the adapters, owns every provider child, owns the
//! per-thread event logs, and serves the unix-socket HTTP API the daemon proxies.
//!
//! **Readiness is a gate, not a race**. The socket may be bound, but `GET /health` is answered only once the store is open, the adapters
//! are acquired and the reconcile has been scheduled. Every fallible startup step sits before that boundary; a failure fails the gate, and every
//! queued and subsequent command answers with that error rather than hanging.
use super::session_tools::secret_redaction::SessionSecretRedactor;
use indexmap::{IndexMap, IndexSet};
use orq_adapters_2::agent_host::adapters::{ADAPTER_IDS, ADAPTER_PENDING_SNAPSHOTS, SNAPSHOT_TIMEOUTS_MS, adapter_factory};
use orq_agent_host_1::agent_host::services::{AttachmentPutInput, LoadHeadOptions};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterFactory, AdapterLogger, AgentAdapter, AttachmentEncoding, BuildEnvInput, LogDetail, RefreshSnapshotInput, StoreAttachmentInput,
};
use orq_agent_host_boxes_1::agent_host::boxes::daemon_client::{DaemonCallOptions, create_daemon_box_sync_client, create_daemon_box_token_source};
use orq_agent_host_boxes_1::agent_host::boxes::{AgentHostBoxesOptions, BoxConnector, BoxTurnEnd, BoxTurnStart, create_agent_host_boxes};
use orq_agent_host_checkpoints_1::agent_host::checkpoints::service::{CheckpointServiceOptions, create_checkpoint_service};
use orq_agent_host_index_1::agent_host::index::{
    ActivitySeqBeforeInput, CatchUpInput, CatchUpSweep, IndexCoverage, IndexCursor, IndexedItemPosition, IndexedPromptLookup, IndexedPromptsPage,
    IndexedThreadMeta, IndexedTurn, LatestSeqs, LatestSeqsQuery, ObserveInput, PromptsInput, SearchInput, SeqRange, SpanningMessage, ThreadIndex,
    ThreadIndexOptions, create_thread_index, create_unavailable_thread_index,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionLogger, IngestionOptions, create_ingestion};
use orq_agent_host_orchestration_1::agent_host::checkpoints::box_git::is_box_gone;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::create_file_fork_handoff_store;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::create_file_launch_config_store;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::{DaemonLaunchProfileClientOptions, create_daemon_launch_profile_client};
use orq_agent_host_orchestration_1::registry_pkg::REGISTRY;
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::{system_clock, system_id_gen};
use orq_agent_host_orchestration_3::agent_host::orchestration::provider_snapshots::{
    ManagedProviderSnapshotRegistry, ProbeInput, ProviderCacheIdentity, ProviderProbe, ProviderSnapshotRegistryOptions, create_provider_snapshot_registry,
};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{
    AgentAdapters, Orchestrator, OrchestratorOptions, ResolveHomeInput, TurnEndedInput, TurnStartedInput, create_orchestrator,
};
use orq_agent_host_server_1::agent_host::server::{AgentHostServer, AgentHostServerOptions, create_agent_host_server};
use orq_agent_host_session_tools_1::agent_host::session_tools::endpoint::SessionToolsLogger;
use orq_agent_host_session_tools_2::agent_host::session_tools::forwarder::{DaemonForwarderOptions, create_daemon_forwarder, create_daemon_manifest_client};
use orq_agent_host_session_tools_2::agent_host::session_tools::{CreateSessionToolsHostOptions, SessionToolsHost, create_session_tools_host};
use orq_agent_host_store_1::agent_host::orchestration::ownership::{
    ThreadOwnership, ThreadOwnershipInput, create_thread_ownership, guard_thread_writes, parse_foreign_threads_file,
};
use orq_agent_host_store_1::agent_host::store::{AgentThreadStore, SweepScope, ThreadStoreOptions, create_thread_store};
use orq_agent_host_support_1::agent_host::host_protocol::{AGENT_HOST_ENV, RetireHostResponse, SessionToolsRefreshResponse, new_host_instance_id};
use orq_agent_host_support_1::agent_host::support::code_stamp::read_code_stamp;
use orq_agent_host_support_2::agent_host::support::env::{BuildProviderEnvInput, build_provider_env, provider_node_preload};
use orq_agent_host_support_2::agent_host::support::leftover_processes::stop_thread_provider_groups;
use orq_api_5::api_pkg::SYSTEM_ACCOUNT_ID;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, AgentAdapterId, AgentHostStopResponse, ThreadSearchHit};
use orq_boxes_client_1::boxes::client::{ConnectBoxRelayOptions, connect_box_relay};
use orq_config_3::config_pkg::{
    AgentAccountAgent, IdleCompactionMode, ResolveDaemonPathsInput, SessionRecordKind, agent_accounts_file, agent_chat_dir, agent_chat_index_path,
    agent_chat_thread_attachments_dir, agent_chat_thread_fork_handoff_path, agent_chat_thread_leftover_work_path, agent_host_socket_path,
    agent_host_token_path, app_config_path, auto_compact_limits_for, continue_threads_for_project, create_default_app_config, daemon_config_dir,
    daemon_config_path, default_socket_path, expand_vars, parse_agent_accounts, parse_app_config, parse_daemon_config, parse_sessions_config,
    resolve_daemon_paths, resolve_idle_compaction, sessions_index_path,
};
use rt::abort::AbortController;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::process::{SIGINT, SIGTERM};
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, Result, base64, console, crypto, json, num, path, promise, str16, time};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

/// A host teardown lets the consumers read what the adapters' teardown queued, once every `stop_all` resolved ([`Running::stop`]), until one of these
/// spans passes with no event taken. Reading a closed stream to its end takes a few milliseconds per row, longer on a loaded machine; the bound only
/// matters for a stream that never ends. It is the one wait on the consumers: the stop awaits them nowhere else.
const TEARDOWN_CONSUME_MS: i64 = 1_000;
/// The end of that wait for a stream that never stops producing, well inside the supervisor's 30 s for a host to exit.
const TEARDOWN_CONSUME_MAX_MS: i64 = 10_000;

// Small host-local helpers

/// `--appdir <dir>` / `--appdir=<dir>`, the same spelling `cli` accepts.
fn parse_host_args(args: &[String]) -> Option<String> {
    if let Some(appdir) = args.iter().find_map(|arg| arg.strip_prefix("--appdir=")) {
        return Some(appdir.to_owned());
    }
    let index = args.iter().position(|arg| arg == "--appdir")?;
    args.get(index + 1).cloned()
}

/// A `RuntimePlatform`.
fn platform() -> &'static str {
    if rt::process::platform() == "win32" { "win32" } else { "linux" }
}

fn is_executable(path: &str) -> bool {
    fs::sync::stat(path).is_ok_and(|stat| stat.is_file()) && fs::sync::access(path, fs::constants::X_OK).is_ok()
}

/// Resolve a registry `bin` to an **absolute** executable against the session PATH. Must be a real executable, not a shim or a bare name: the Claude
/// SDK spawns the path directly, without a shell and without PATH resolution.
fn resolve_bin_on_path(bin: &str, path: &str) -> Option<String> {
    if path::is_absolute(bin) {
        return is_executable(bin).then(|| bin.to_owned());
    }
    let exts: &[&str] = if rt::process::platform() == "win32" { &[".exe", ".cmd", ".bat", ""] } else { &[""] };
    path.split(path::DELIMITER)
        .filter(|dir| !dir.is_empty())
        .flat_map(|dir| exts.iter().map(move |ext| path::join(&[dir, &format!("{bin}{ext}")])))
        .find(|candidate| is_executable(candidate))
}

/// The first of `bins` that resolves.
fn resolve_first_bin(bins: &[&str], path: &str) -> Option<String> {
    bins.iter().find_map(|bin| resolve_bin_on_path(bin, path))
}

/// The PATH a provider child runs with: deliberately wider than the daemon's own, which under systemd omits the per-user bin dirs sessions get.
/// Mirrors `session_path()` in `tmux`.
pub fn host_session_path(env: &Env) -> String {
    let home = env.get("HOME").cloned().unwrap_or_else(rt::os::homedir);
    let extras =
        [&[".local", "bin"][..], &[".bun", "bin"], &[".cargo", "bin"], &[".deno", "bin"], &["go", "bin"]].map(|dir| path::join(&[&[home.as_str()], dir].concat()));
    let inherited: Vec<&str> = env.get("PATH").map_or("", String::as_str).split(path::DELIMITER).filter(|dir| !dir.is_empty()).collect();
    let mut dirs: Vec<&str> = extras.iter().map(String::as_str).filter(|dir| !inherited.contains(dir)).collect();
    dirs.extend(&inherited);
    dirs.join(&path::DELIMITER.to_string())
}

/// `None` of [`StartAgentHostOptions::logger`].
struct ConsoleLogger {
    /// `ORQUESTER_AGENT_HOST_DEBUG=1` of this process.
    debug: bool,
}
impl ConsoleLogger {
    fn write(level: &str, message: &str, detail: Option<LogDetail<'_>>) {
        match detail {
            None => console::error(&format!("[agent-host] {level} {message}")),
            Some(detail) => console::error(&format!("[agent-host] {level} {message} {}", detail.text())),
        }
    }
}
impl AdapterLogger for ConsoleLogger {
    fn debug(&self, message: &str, detail: Option<LogDetail<'_>>) {
        if self.debug {
            Self::write("debug", message, detail);
        }
    }
    fn info(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::write("info", message, detail);
    }
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::write("warn", message, detail);
    }
    fn error(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::write("error", message, detail);
    }
}

/// The host's logger as the services that only warn take it.
struct WarnOnly(Rc<dyn AdapterLogger>);
impl IngestionLogger for WarnOnly {
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.0.warn(message, detail);
    }
}
impl SessionToolsLogger for WarnOnly {
    fn warn(&self, message: &str, detail: Option<&Value>) {
        self.0.warn(message, detail.map(|detail| detail.clone().into()));
    }
}

/// A launcher the chat can run ([`build_ref_id_index`]).
#[derive(Clone, Copy)]
struct RefEntry {
    adapter: AgentAdapterId,
    bins: &'static [&'static str],
}

/// The registry `ref_id → adapter` map, from the catalog's `chat` block.
///
/// Deliberately WITHOUT the row's `args`: those are the terminal launcher's flags (`--dangerously-skip-permissions`, `--effort …`, `--yolo`) and a
/// chat launch never sees them. Permissions come only from the thread's `runtime_mode`, effort only from its model selection.
fn build_ref_id_index() -> IndexMap<&'static str, RefEntry> {
    REGISTRY.agents.iter().filter_map(|entry| Some((entry.id, RefEntry { adapter: entry.chat.as_ref()?.adapter, bins: entry.bin }))).collect()
}

/// The managed-account family for an adapter. OpenCode has no managed account family, so an `account` home there falls back to the daemon user's
/// HOME.
fn account_family_for(adapter: AgentAdapterId) -> Option<AgentAccountAgent> {
    match adapter {
        AgentAdapterId::Claude => Some(AgentAccountAgent::Claude),
        AgentAdapterId::Codex => Some(AgentAccountAgent::Codex),
        AgentAdapterId::Grok => Some(AgentAccountAgent::Grok),
        _ => None,
    }
}

/// `<appdir>/daemon/agent-accounts/<family>/<id>/home`.
fn account_home_path(appdir: &str, family: AgentAccountAgent, account_id: &str) -> String {
    path::join(&[&daemon_config_dir(appdir), "agent-accounts", family.as_str(), account_id, "home"])
}

/// [`read_host_boot_inputs`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostBootInputs {
    pub generation: i64,
    pub socket_path: String,
    pub token_path: String,
    pub foreign_thread_ids: Vec<String>,
}

/// Host updates: what the daemon told this host instance to be: its generation, socket, token file and the threads other
/// live hosts own. Without the variables it is generation 0 on the legacy names with no foreign threads, as every host before generations. A malformed
/// generation, or a foreign-threads file that is named but cannot be read or parsed, fails the boot: a host must never guess which threads are
/// another's.
pub async fn read_host_boot_inputs(env: &Env, appdir: &str) -> Result<HostBootInputs> {
    let set = |name: &str| env.get(name).filter(|value| !value.is_empty());
    let generation = match set(AGENT_HOST_ENV.generation) {
        None => 0,
        Some(raw) => num::safe_int(num::number(raw))
            .filter(|generation| *generation >= 0)
            .ok_or_else(|| Error::new(format!("{} must be a non-negative integer, not '{raw}'.", AGENT_HOST_ENV.generation)))?,
    };
    let socket_path = set(AGENT_HOST_ENV.socket).cloned().unwrap_or_else(|| agent_host_socket_path(appdir, platform(), generation));
    let token_path = set(AGENT_HOST_ENV.token_path).cloned().unwrap_or_else(|| agent_host_token_path(appdir, generation));
    let mut foreign_thread_ids = vec![];
    if let Some(foreign_path) = set(AGENT_HOST_ENV.foreign_threads) {
        let read = fs::read_file_to_string(foreign_path).await.and_then(|raw| parse_foreign_threads_file(&raw));
        foreign_thread_ids = read.map_err(|error| {
            Error::new(format!("The foreign-threads file {} names could not be read: {}", AGENT_HOST_ENV.foreign_threads, error.message()))
        })?;
    }
    Ok(HostBootInputs { generation, socket_path, token_path, foreign_thread_ids })
}

async fn read_or_create_token(token_path: &str) -> Result<String> {
    // A failed read is one not written yet: the host is being started outside the daemon's normal spawn path.
    if let Ok(raw) = fs::read_file_to_string(token_path).await {
        let existing = str16::trim(&raw);
        if !existing.is_empty() {
            return Ok(existing.to_owned());
        }
    }
    let token = base64::encode_url(crypto::random_bytes(32));
    let _ = fs::mkdir(&path::dirname(token_path), MkdirOptions::RECURSIVE).await;
    fs::write_file_with(token_path, format!("{token}\n"), WriteFileOptions::new().mode(0o600)).await?;
    let _ = fs::chmod(token_path, 0o600).await;
    Ok(token)
}

// The host

/// A running host.
pub struct AgentHost {
    pub host_instance_id: String,
    pub orchestrator: Rc<dyn Orchestrator>,
    pub server: Rc<AgentHostServer>,
    /// Settles when the command gate is open (or fails with the startup error).
    pub ready: Promise<Result<()>>,
    running: Rc<Running>,
}
impl AgentHost {
    /// Tear the host down: every provider child stopped, every `session.exited` written, the socket and the stores closed. It has started when this
    /// returns; a repeat waits for the teardown under way.
    pub fn stop(&self) -> Promise<Result<()>> {
        self.running.stop()
    }
}

/// [`start_agent_host`]'s options.
#[derive(Clone, Default)]
pub struct StartAgentHostOptions {
    /// `None`: `ORQUESTER_APPDIR`, else `~/.orquester`.
    pub appdir: Option<String>,
    /// `None`: this process's.
    pub env: Option<Env>,
    /// `None`: stderr, prefixed `[agent-host]`.
    pub logger: Option<Rc<dyn AdapterLogger>>,
    /// Called once an intentional `POST /stop` has fully torn the host down: every provider child stopped, every `session.exited` written. The daemon
    /// waits for this PROCESS to exit (its tmux service session ends with it) before spawning the replacement, so the process entry exits here rather
    /// than trusting an event loop that may still hold a handle to wind down on its own.
    pub on_stopped: Option<Rc<dyn Fn()>>,
    /// boxes: opens a box's local relay socket, `connect_box_relay` in production. `None`: a box thread's start fails with a
    /// message saying this host cannot reach boxes (never runs its CLI here instead).
    pub box_connector: Option<BoxConnector>,
    /// The factory of each adapter id named here instead of the registry's (`adapters`): a stand-in provider for a host booted by a test fixture.
    /// Empty in production.
    pub adapter_factories: IndexMap<AgentAdapterId, AdapterFactory>,
    /// `None`: [`TEARDOWN_CONSUME_MS`]. A test raises it, so a busy machine cannot cut the last rows.
    pub teardown_consume_ms: Option<i64>,
}

/// Where the orchestrator is read from before it exists, and by what it holds itself: weak, or neither would ever go.
#[derive(Clone, Default)]
struct OrchestratorSlot(Rc<OnceCell<Weak<dyn Orchestrator>>>);
impl OrchestratorSlot {
    fn get(&self) -> Option<Rc<dyn Orchestrator>> {
        self.0.get().and_then(Weak::upgrade)
    }
}

type AutoCompactLimits = Rc<dyn Fn(AgentAdapterId) -> LocalBoxFuture<'static, Result<IndexMap<String, i64>>>>;

/// What every adapter's [`AdapterContext`] is made from.
struct ContextParts {
    appdir: String,
    home_dir: String,
    session_path: String,
    tmp_dir: String,
    logger: Rc<dyn AdapterLogger>,
    store: Rc<dyn AgentThreadStore>,
    secret_redactor: Rc<SessionSecretRedactor>,
    orchestrator: OrchestratorSlot,
    /// Exact secrets this host injects into children, masked wherever they could surface (a CLI echoing its resolved config on stderr, an error
    /// message). A launcher-env token can be a bare hex string that matches no credential shape, so nothing but the literal catches it. The server
    /// reads it.
    host_injected_secrets: Rc<RefCell<Vec<String>>>,
    ref_ids: Rc<IndexMap<&'static str, RefEntry>>,
}

impl ContextParts {
    fn note_injected_secret(&self, value: &str) {
        let mut secrets = self.host_injected_secrets.borrow_mut();
        if str16::len(value) >= 8 && !secrets.iter().any(|secret| secret == value) {
            secrets.push(value.to_owned());
        }
    }

    /// An adapter's own bytes (an MCP App's snapshot), claimed exactly as an upload is: staged where the store's `.part` sweep
    /// reaches, copied in by `put_attachment` (which checks the bounds), staged copy removed whatever happens.
    async fn store_attachment(&self, thread_id: String, input: StoreAttachmentInput) -> Result<String> {
        let staging_dir = self.store.pending_attachments_dir().ok_or_else(|| Error::type_error("store.pendingAttachmentsDir is not a function"))?;
        fs::mkdir(&staging_dir, MkdirOptions::RECURSIVE).await?;
        let staged = path::join(&[&staging_dir, &format!("adapter-{}.part", crypto::random_uuid())]);
        let claimed = async {
            let mode = WriteFileOptions::new().mode(0o600);
            // An MCP App's snapshot: a remembered secret is masked here too. A generated image's bytes are binary, written as they decode.
            if input.encoding == Some(AttachmentEncoding::Base64) {
                fs::write_file_with(&staged, base64::decode(&input.bytes), mode).await?;
            } else {
                fs::write_file_with(&staged, self.secret_redactor.mask_text(&thread_id, &input.bytes), mode).await?;
            }
            let claim = AttachmentPutInput { thread_id, name: input.name, mime_type: Some(input.mime_type), source_path: staged.clone() };
            Ok(self.store.put_attachment(claim).await?.id().to_owned())
        }
        .await;
        let _ = fs::rm(&staged, RmOptions::FORCE).await;
        claimed
    }

    fn build_env(&self, adapter: AgentAdapterId, input: BuildEnvInput) -> Env {
        let BuildEnvInput { thread_id, home, project_path, extra_env } = input;
        // The launcher env the daemon composed for this thread: the registry entry's own env (which already carries `<appdir>/daemon/env/<id>.env`)
        // under every `resolve_extra_env` contributor. It layers OVER the adapter's own extras, exactly as the terminal wrapper's `export` wins over
        // `tmux -e`.
        // A child shared by a project (OpenCode's server) names the project rather than a thread, so it resolves the project's launcher env.
        let launch = self.orchestrator.get().and_then(|orchestrator| {
            orchestrator
                .launch_config(&thread_id)
                .or_else(|| orchestrator.launch_config_for_cwd(project_path.as_deref()?))
        });
        let account_home_dir =
            launch.as_ref().and_then(|launch| launch.home_path.clone()).or_else(|| (home.kind != AccountHomeKind::System).then_some(home.path));
        let mut layered = extra_env.unwrap_or_default();
        for (name, value) in launch.iter().filter_map(|launch| launch.launch_env.as_ref()).flatten() {
            layered.insert(name.clone(), Some(value.clone()));
        }
        let mut env = build_provider_env(BuildProviderEnvInput {
            adapter,
            session_path: self.session_path.clone(),
            tmp_dir: self.tmp_dir.clone(),
            home_dir: self.home_dir.clone(),
            account_home_dir,
            extra_env: layered,
            session_id: thread_id,
            // One marker per launch (every call builds one child's env), and never the injectable `uuid()`, whose deterministic test ids two hosts
            // could share. Every adapter's provider and what it starts carry it, so Settings → System can reach what outlives the provider; the
            // adapters sweep by it at a session's end (Grok stamps its own value over this one; the others: `support::provider_leftovers`).
            launch_id: crypto::random_uuid(),
            // Checked per spawn: the plugin can be turned on while the host runs.
            node_preload_path: provider_node_preload(&self.appdir),
        });
        // The `unset` half: the daemon names the ambient vars this launch must not carry, and they are removed after everything else is
        // layered.
        for name in launch.iter().filter_map(|launch| launch.unset_env.as_ref()).flatten() {
            env.shift_remove(name);
        }
        // Remember what we handed out so the redactor can mask it by value.
        for (key, value) in &env {
            if key.ends_with("_API_KEY") || key.ends_with("_TOKEN") {
                self.note_injected_secret(value);
            }
        }
        env
    }

    fn resolve_bin(&self, ref_id: &str) -> Option<String> {
        resolve_first_bin(self.ref_ids.get(ref_id)?.bins, &self.session_path)
    }
}

/// What the host's teardown and its index's boot need.
struct Running {
    appdir: String,
    logger: Rc<dyn AdapterLogger>,
    orchestrator: Rc<dyn Orchestrator>,
    /// Set as soon as the server exists, before it listens.
    server: Rc<OnceCell<Rc<AgentHostServer>>>,
    adapters: AgentAdapters,
    snapshots: Rc<ManagedProviderSnapshotRegistry>,
    session_tools: Rc<dyn SessionToolsHost>,
    thread_index: Rc<DeferredThreadIndex>,
    store: Rc<dyn AgentThreadStore>,
    ownership: Rc<ThreadOwnership>,
    shutdown: AbortController,
    consumers: RefCell<Vec<Promise<()>>>,
    /// Events the consumers took off the adapters' streams: the teardown's sign that they still read.
    events_taken: Rc<Cell<u64>>,
    teardown_consume_ms: i64,
    stopping: Cell<bool>,
    stopped: OnceCell<Promise<Result<()>>>,
    intentional_stop_markers: RefCell<Vec<String>>,
}

impl Running {
    /// Open the index file and start its catch-up: after the gate, never on the readiness path. A missing native driver or an unopenable file leaves
    /// the index unavailable (history 503, search `indexed: false`; `create_thread_index` answers that by itself, so nothing here can fail); it can
    /// never keep the host from serving.
    fn open_thread_index(self: &Rc<Self>) {
        if self.stopping.get() || self.ownership.retiring() {
            return;
        }
        self.thread_index.open(create_thread_index(ThreadIndexOptions {
            file_path: agent_chat_index_path(&self.appdir),
            logger: self.logger.clone(),
            clock: Some(system_clock()),
        }));
        let running = self.clone();
        rt::spawn(async move { running.catch_up_thread_index().await }).detach();
    }

    /// Bring the index up to every log on disk, one thread at a time, AFTER the gate and never awaited by it: the index is written
    /// strictly after the log, so after a crash or a first boot it is behind, and each thread's catch-up reads only the tail past the index's own
    /// cursor. A thread that fails is logged and skipped: it is caught up by the next boot. A stop waits for at most one step of it:
    /// `ThreadIndex::stop` ends the thread in flight at its next check (after its current read, or at its next chunk boundary), its cursor left
    /// behind the log for the next boot, and this loop ends at its next thread.
    async fn catch_up_thread_index(&self) {
        let index = &self.thread_index;
        if !index.available() {
            return;
        }
        // Begun before the first await, so no read can find the file open and the walk not started: until a thread's own catch-up has run, a thread
        // the index is behind on reads `catching-up` (the prompt list answers `catching_up`), not as complete or as left behind.
        let sweep = index.begin_catch_up_sweep();
        self.catch_up_every_thread().await;
        sweep.end();
    }

    async fn catch_up_every_thread(&self) {
        let thread_ids = match self.store.list_threads().await {
            Ok(thread_ids) => thread_ids,
            Err(error) => {
                self.logger.warn("agent-host: the thread index catch-up could not list threads", Some((&error).into()));
                return;
            }
        };
        for thread_id in thread_ids {
            if self.stopping.get() {
                return;
            }
            // Host updates: another host's thread is caught up when it is adopted.
            if self.ownership.is_foreign(&thread_id) {
                continue;
            }
            if let Err(error) = self.catch_up_thread(&thread_id).await {
                if self.stopping.get() {
                    return;
                }
                self.logger.warn(&format!("agent-host: the thread index catch-up failed for {thread_id}"), Some((&error).into()));
            }
        }
    }

    async fn catch_up_thread(&self, thread_id: &str) -> Result<()> {
        let Some(head) = self.store.load_head(thread_id, LoadHeadOptions::default()).await? else { return Ok(()) };
        let log_seq = self.store.last_seq(thread_id).await?;
        let (store, id) = (self.store.clone(), thread_id.to_owned());
        self.thread_index
            .catch_up(CatchUpInput {
                meta: IndexedThreadMeta { thread_id: thread_id.to_owned(), project_path: head.project_path, title: head.title },
                log_seq,
                read: Rc::new(move |cursor| Box::pin(store.read_events_from(&id, cursor))),
            })
            .await;
        Ok(())
    }

    /// A repeat waits for the teardown under way: a signal during a `/stop` must not end the process early.
    fn stop(self: &Rc<Self>) -> Promise<Result<()>> {
        self.stopping.set(true);
        let running = self.clone();
        self.stopped.get_or_init(|| rt::spawn(async move { running.tear_down().await })).clone()
    }

    /// The steps TS wraps in a `catch` are the ones that can still fail here.
    async fn tear_down(&self) -> Result<()> {
        // Before any adapter stops: background work the teardown ends from here on is named in the chat (`Orchestrator::begin_teardown`).
        self.orchestrator.begin_teardown();
        self.shutdown.abort();
        self.snapshots.stop();
        if let Some(server) = self.server.get() {
            server.close().await;
        }
        // Read live: an adapter may still be on its way in.
        let mut index = 0;
        loop {
            let Some(adapter) = self.adapters.borrow().get_index(index).map(|(_, adapter)| adapter.clone()) else { break };
            index += 1;
            if let Err(error) = adapter.stop_all().await {
                self.logger.warn(&format!("agent-host: {} stopAll failed", adapter.id()), Some((&error).into()));
            }
        }
        // Every provider session is gone: no credential is left to honour.
        self.session_tools.stop().await;
        // Every adapter ends its event stream once its sessions are stopped, and a stop writes its last rows at its very end: Codex's whole teardown
        // (the turn's settle, each live task's `stopped`, the `session.exited`) lands when its child exits. The orchestrator's stop below ends
        // consumption at once, so a row still queued then never reached the log: each consumer reads its stream to the end first. Bounded: a stream
        // that never ends must not hold the stop.
        let consumers = promise::all_settled(self.consumers.borrow().clone());
        let read = rt::spawn(async move { _ = consumers.await });
        let mut waited_ms = 0;
        while waited_ms < TEARDOWN_CONSUME_MAX_MS {
            let seen = self.events_taken.get();
            if time::timeout(self.teardown_consume_ms, read.clone()).await.is_some() || self.events_taken.get() == seen {
                break;
            }
            waited_ms += self.teardown_consume_ms;
        }
        if let Err(error) = self.orchestrator.stop().await {
            self.logger.warn("agent-host: orchestrator stop failed", Some((&error).into()));
        }
        // After the orchestrator, whose last commits still feed it: `stop` applies every observe already queued, ends a catch-up in flight at its next
        // check (after its current read, or at its next chunk boundary, its cursor left behind the log for the next boot's catch-up) and then closes
        // the file. So one big thread's catch-up cannot hold a deploy's stop past the supervisor's exit bound.
        self.thread_index.stop().await;
        // Last: the store's sweep timer and its open raw-log handles. The timer is `unref`'d, so this is about a deterministic stop rather than about
        // the process exiting: a sweep must not start while the log writers close.
        self.store.close();
        // The provider cache's last write, queued before `snapshots.stop()`, lands before the stop resolves; the stopped registry queues none after it.
        self.snapshots.flush().await;
        Ok(())
    }
}

/// Builds the host and binds its socket; [`AgentHost::ready`] settles later. Fails on bad boot inputs, before anything is bound.
pub async fn start_agent_host(options: StartAgentHostOptions) -> Result<Rc<AgentHost>> {
    let env = options.env.unwrap_or_else(rt::process::env);
    let logger = options.logger.unwrap_or_else(|| {
        Rc::new(ConsoleLogger { debug: rt::process::env_var("ORQUESTER_AGENT_HOST_DEBUG").as_deref() == Some("1") })
    });
    let home_dir = env.get("HOME").cloned().unwrap_or_else(rt::os::homedir);
    let appdir = options.appdir.or_else(|| env.get("ORQUESTER_APPDIR").cloned()).unwrap_or_else(|| path::join(&[&home_dir, ".orquester"]));
    let appdir = path::resolve(&[&appdir]);
    let clock = system_clock();
    let ids = system_id_gen();
    let started_at = clock.now_iso();
    let host_instance_id = new_host_instance_id();
    let state_dir = agent_chat_dir(&appdir);
    let tmp_dir = env.get("TMPDIR").cloned().unwrap_or_else(|| path::join(&[&appdir, "tmp"]));
    let session_path = host_session_path(&env);
    let ref_ids = Rc::new(build_ref_id_index());

    fs::mkdir(&state_dir, MkdirOptions::RECURSIVE).await?;
    fs::mkdir(&tmp_dir, MkdirOptions::RECURSIVE).await?;

    // Host updates: first, before anything is bound or read: a bad input fails the boot.
    let boot = read_host_boot_inputs(&env, &appdir).await?;
    let token = read_or_create_token(&boot.token_path).await?;
    // Which threads this host owns: every guard below reads it.
    let other_host_serves = !boot.foreign_thread_ids.is_empty();
    let ownership = create_thread_ownership(ThreadOwnershipInput { foreign_thread_ids: boot.foreign_thread_ids });

    let orchestrator_slot = OrchestratorSlot::default();

    // Session tools The static chat catalog, advertised per thread: each provider session's list,
    // instruction block and MCP denials come from the DAEMON's manifest (the frozen legacy definitions
    // from a daemon that predates it). Calls and manifests go to the daemon's socket (the path the
    // daemon passed, `ORQUESTER_DAEMON_SOCK`, else the appdir's default) with this host's own token.
    let daemon_socket: Rc<dyn Fn() -> String> = {
        let path = env.get("ORQUESTER_DAEMON_SOCK").cloned().unwrap_or_else(|| default_socket_path(&appdir, platform()));
        Rc::new(move || path.clone())
    };
    let forwarding = DaemonForwarderOptions { socket_path: daemon_socket.clone(), token: token.clone() };
    // Secrets a session tool hands a thread (`request_secret`) are masked in everything of that thread the host persists.
    let secret_redactor = Rc::new(SessionSecretRedactor::new());
    let session_tools = create_session_tools_host(CreateSessionToolsHostOptions {
        logger: Some(Rc::new(WarnOnly(logger.clone()))),
        // A degraded denial is a row on the thread, never silent.
        on_warning: {
            let orchestrator = orchestrator_slot.clone();
            Some(Rc::new(move |thread_id, message| {
                if let Some(orchestrator) = orchestrator.get() {
                    orchestrator.note_session_tools_warning(thread_id, message);
                }
            }))
        },
        on_secret_values: {
            let redactor = secret_redactor.clone();
            Some(Rc::new(move |thread_id, values| redactor.remember(thread_id, values)))
        },
        ..CreateSessionToolsHostOptions::new(create_daemon_forwarder(forwarding.clone()), create_daemon_manifest_client(forwarding, None))
    });

    // boxes Agent CLIs of box projects run in their box: the relay
    // connector, the token broker and the sync seams (both on the
    // daemon's socket, with this host's bearer).
    let daemon_call = DaemonCallOptions { socket_path: daemon_socket.clone(), token: token.clone() };
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions {
        other_host_serves,
        ..AgentHostBoxesOptions::new(
            appdir.clone(),
            options.box_connector,
            create_daemon_box_token_source(daemon_call.clone()),
            create_daemon_box_sync_client(daemon_call.into()),
            logger.clone(),
        )
    });

    // Services
    let liveness = create_liveness_registry(LivenessRegistryOptions::default());
    let launch_configs = create_file_launch_config_store(&state_dir);
    let fork_handoffs = create_file_fork_handoff_store({
        let appdir = appdir.clone();
        Rc::new(move |thread_id| agent_chat_thread_fork_handoff_path(&appdir, thread_id))
    });
    // Exactly ONE checkpoint service for the host: its git permit pool is per instance, so a second one would double the concurrency limit.
    let checkpoints = create_checkpoint_service(CheckpointServiceOptions {
        clock: Some(clock.clone()),
        git_env: Env::from([
            ("PATH".to_owned(), session_path.clone()),
            ("HOME".to_owned(), home_dir.clone()),
            ("TMPDIR".to_owned(), tmp_dir.clone()),
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
        ]),
        // boxes: a box project's git runs in its box (refs in the box's repository).
        runner_for: {
            let (orchestrator, boxes) = (orchestrator_slot.clone(), boxes.clone());
            Some(Rc::new(move |cwd: String| {
                let launch = orchestrator.get().and_then(|orchestrator| orchestrator.launch_config_for_cwd(&cwd));
                let runner = launch.and_then(|launch| Some(boxes.git_runner(launch.box_.as_ref()?)));
                Box::pin(async move {
                    Ok(match runner {
                        Some(runner) => Some(runner.await?),
                        None => None,
                    })
                })
            }))
        },
        repository_gone: {
            let (orchestrator, appdir) = (orchestrator_slot.clone(), appdir.clone());
            Some(Rc::new(move |cwd: String| {
                let launch = orchestrator.get().and_then(|orchestrator| orchestrator.launch_config_for_cwd(&cwd));
                let box_id = launch.and_then(|launch| Some(launch.box_.as_ref()?.box_id.clone()));
                let appdir = appdir.clone();
                Box::pin(async move {
                    match box_id {
                        Some(box_id) => is_box_gone(&appdir, &box_id).await,
                        None => false,
                    }
                })
            }))
        },
        log: {
            let logger = logger.clone();
            Some(Rc::new(move |message, detail| logger.debug(message, detail.map(|detail| detail.clone().into()))))
        },
    });

    // `root_dir` is `<appdir>/daemon/agent`, NOT the appdir. The delete hook runs before the directory is removed and a failure there aborts the delete,
    // so a thread can never be deleted and leave its checkpoint refs behind.
    //
    // Host updates: wrapped so no write of another host's thread reaches its files, from the orchestrator, a route or an adapter; and its
    // sweeps never touch such a thread, nor run at all while this host retires.
    let store = guard_thread_writes(
        create_thread_store(ThreadStoreOptions {
            root_dir: state_dir.clone(),
            clock: Some(clock.clone()),
            id_gen: Some(ids.clone()),
            home_dirs: vec![home_dir.clone()],
            delete_thread_refs: {
                let checkpoints = checkpoints.clone();
                Some(Rc::new(move |input| Box::pin(checkpoints.delete_thread_refs(input))))
            },
            warn: {
                let logger = logger.clone();
                Some(Rc::new(move |message, detail| logger.warn(message, Some(detail.into()))))
            },
            sweep_scope: Some(SweepScope {
                owns: {
                    let ownership = ownership.clone();
                    Rc::new(move |thread_id| !ownership.is_foreign(thread_id))
                },
                suspended: {
                    let ownership = ownership.clone();
                    Rc::new(move || ownership.retiring())
                },
            }),
            shared_receipts: {
                let ownership = ownership.clone();
                Some(Rc::new(move || ownership.shared()))
            },
        }),
        ownership.clone(),
    );

    // The optional refresh `cwd` becomes a spawn cwd and a `<cwd>/.claude/skills` readdir, so it is confined to the workspaces root the way every
    // other path-taking route on this daemon is.
    let workspaces_root = resolve_workspaces_root(&appdir, &home_dir, &env).await;
    let is_allowed_cwd = move |candidate: &str| {
        // The daemon's config could not be read, so there is no root to confine to; refusing every per-cwd refresh would be worse than today.
        let Some(root) = &workspaces_root else { return true };
        path::is_inside(root, candidate)
    };

    let shutdown = AbortController::new();

    // Adapters (acquired BEFORE the gate opens)
    let adapters: AgentAdapters = Rc::default();
    let auto_compact_limits = auto_compact_limits_reader(&appdir, logger.clone());
    let host_injected_secrets: Rc<RefCell<Vec<String>>> = Rc::default();
    let parts = Rc::new(ContextParts {
        appdir: appdir.clone(),
        home_dir: home_dir.clone(),
        session_path: session_path.clone(),
        tmp_dir: tmp_dir.clone(),
        logger: logger.clone(),
        store: store.clone(),
        secret_redactor: secret_redactor.clone(),
        orchestrator: orchestrator_slot.clone(),
        host_injected_secrets: host_injected_secrets.clone(),
        ref_ids: ref_ids.clone(),
    });
    let adapter_context = {
        let (clock, ids, signal) = (clock.clone(), ids.clone(), shutdown.signal());
        let (session_tools, boxes, auto_compact_limits) = (session_tools.clone(), boxes.clone(), auto_compact_limits.clone());
        move |adapter: AgentAdapterId| {
            let of = || parts.clone();
            AdapterContext {
                logger: parts.logger.clone(),
                clock: clock.clone(),
                ids: ids.clone(),
                resolve_attachment_path: {
                    let parts = of();
                    Rc::new(move |thread_id, attachment_id| Box::pin(parts.store.resolve_attachment(thread_id, attachment_id)))
                },
                attachments_dir: {
                    let parts = of();
                    Rc::new(move |thread_id| agent_chat_thread_attachments_dir(&parts.appdir, thread_id))
                },
                store_attachment: {
                    let parts = of();
                    Some(Rc::new(move |thread_id, input| {
                        let (parts, thread_id) = (parts.clone(), thread_id.to_owned());
                        Box::pin(async move { parts.store_attachment(thread_id, input).await })
                    }))
                },
                leftover_work_path: {
                    let parts = of();
                    Some(Rc::new(move |thread_id| agent_chat_thread_leftover_work_path(&parts.appdir, thread_id)))
                },
                idle_compaction_mode: {
                    let parts = of();
                    Some(Rc::new(move |home| {
                        let (parts, home) = (parts.clone(), home.clone());
                        Box::pin(async move { Ok(idle_compaction_mode_for(&parts.appdir, &home).await) })
                    }))
                },
                auto_compact_limits: {
                    let limits = auto_compact_limits.clone();
                    Some(Rc::new(move || limits(adapter)))
                },
                log_raw_frame: {
                    let parts = of();
                    Rc::new(move |thread_id, frame| parts.store.log_raw_frame(thread_id, &parts.secret_redactor.redact_frame(thread_id, frame)))
                },
                build_env: {
                    let parts = of();
                    Rc::new(move |input| Ok(parts.build_env(adapter, input)))
                },
                resolve_bin: {
                    let parts = of();
                    Rc::new(move |ref_id| {
                        let bin = parts.resolve_bin(ref_id);
                        Box::pin(async move { Ok(bin) })
                    })
                },
                tmp_dir: {
                    let parts = of();
                    Rc::new(move || parts.tmp_dir.clone())
                },
                signal: signal.clone(),
                session_tools: Some(session_tools.clone()),
                // boxes:
                boxes: Some(boxes.clone()),
            }
        }
    };

    // Provider snapshots
    let snapshots = create_provider_snapshot_registry(ProviderSnapshotRegistryOptions {
        probes: ADAPTER_IDS.iter().map(|id| provider_probe(*id, &appdir, &session_path, &ref_ids, &adapters)).collect(),
        state_dir: state_dir.clone(),
        logger: logger.clone(),
        clock: Some(clock.clone()),
    });

    // Thread index A disposable cache of turn boundaries and full text, derived from the logs.
    // The orchestrator is built with a stand-in the real file is plugged into only AFTER the gate
    // (`Running::open_thread_index`): opening it runs SQLite's `quick_check` over every page, and
    // that cost grows with the history it indexes: nothing new may block readiness.
    let thread_index = Rc::new(DeferredThreadIndex::new());

    // Orchestration
    // The ingestion sink is late-bound: ingestion needs somewhere to deliver translated events, and that somewhere is the orchestrator's own append path,
    // which needs ingestion to exist first.
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(ids.clone()),
        // Without these three the behaviour is silently off: no seeded session state after a restart, a provider retitle overwriting a manual rename, no
        // placeholder, and nothing routing `account.rate-limits.updated` onto the provider snapshot.
        thread_context: {
            let orchestrator = orchestrator_slot.clone();
            Some(Rc::new(move |thread_id| Ok(orchestrator.get().and_then(|orchestrator| orchestrator.thread_context(thread_id)))))
        },
        placeholder_checkpoint: {
            let orchestrator = orchestrator_slot.clone();
            Some(Rc::new(move |input| {
                Ok(orchestrator.get().and_then(|orchestrator| orchestrator.placeholder_checkpoint(&input.thread_id, &input.turn_id)))
            }))
        },
        on_account_event: {
            let orchestrator = orchestrator_slot.clone();
            Some(Rc::new(move |event| {
                if let Some(orchestrator) = orchestrator.get() {
                    orchestrator.on_account_event(event);
                }
                Ok(())
            }))
        },
        logger: Some(Rc::new(WarnOnly(logger.clone()))),
        // The provenance of a session-tool row.
        session_tool_names: Some(session_tools.known_names()),
        secrets: Some(secret_redactor.clone()),
        ..IngestionOptions::new(
            {
                let orchestrator = orchestrator_slot.clone();
                Rc::new(move |thread_id, events| match orchestrator.get() {
                    Some(orchestrator) => Box::pin(orchestrator.ingestion_sink(thread_id, events)),
                    None => Box::pin(async { Ok(()) }),
                })
            },
            liveness.clone(),
        )
    });

    // The server is created after the orchestrator; a release ends the thread's streams there.
    let server_slot: Rc<OnceCell<Rc<AgentHostServer>>> = Rc::default();
    let events_taken = Rc::<Cell<u64>>::default();
    let orchestrator = create_orchestrator(OrchestratorOptions {
        on_event_taken: {
            let events_taken = events_taken.clone();
            Some(Rc::new(move || events_taken.set(events_taken.get() + 1)))
        },
        store: store.clone(),
        ownership: Some(ownership.clone()),
        on_thread_released: {
            let server = server_slot.clone();
            Some(Rc::new(move |thread_id| {
                if let Some(server) = server.get() {
                    server.end_thread_streams(thread_id);
                }
                Ok(())
            }))
        },
        stop_foreign_provider_processes: {
            let logger = logger.clone();
            Some(Rc::new(move |thread_id| {
                let (logger, thread_id) = (logger.clone(), thread_id.to_owned());
                Box::pin(async move {
                    let swept = stop_thread_provider_groups(&thread_id, Default::default()).await;
                    if swept.found > 0 {
                        logger.warn(
                            "agent-host: stopped provider processes another host left for a thread it adopts",
                            Some(json!({ "threadId": thread_id, "found": swept.found, "terminated": swept.terminated, "killed": swept.killed }).into()),
                        );
                    }
                    Ok(())
                })
            }))
        },
        ingestion,
        checkpoints,
        liveness,
        snapshots: snapshots.clone(),
        adapters: adapters.clone(),
        logger: logger.clone(),
        adapter_for_ref_id: {
            let ref_ids = ref_ids.clone();
            Rc::new(move |ref_id| ref_ids.get(ref_id).map(|entry| entry.adapter))
        },
        resolve_home: {
            let (orchestrator, appdir, home_dir) = (orchestrator_slot.clone(), appdir.clone(), home_dir.clone());
            Rc::new(move |input: ResolveHomeInput| {
                let ResolveHomeInput { thread_id, adapter, account_id, home, .. } = input;
                // The daemon resolved the absolute home when it created the thread and it is the authority: it read the same `ACCOUNT_HOME_ENV_VAR` the
                // child itself will read. The conventions below are the fallback for a thread created before the daemon sent one.
                let sent = orchestrator.get().and_then(|orchestrator| orchestrator.launch_config(&thread_id)?.home_path.clone());
                let conventional = account_family_for(adapter)
                    .filter(|_| home == AccountHomeKind::Account && !account_id.is_empty())
                    .map(|family| account_home_path(&appdir, family, &account_id));
                let managed = home == AccountHomeKind::Account && (sent.as_ref().is_some_and(|path| !path.is_empty()) || conventional.is_some());
                let resolved = if managed {
                    AccountHome { kind: AccountHomeKind::Account, account_id: Some(account_id), path: sent.or(conventional).unwrap_or_default() }
                } else {
                    AccountHome { kind: AccountHomeKind::System, account_id: None, path: sent.unwrap_or_else(|| home_dir.clone()) }
                };
                Box::pin(async move { Ok(resolved) })
            })
        },
        continuation_enabled: {
            let (appdir, always) = (appdir.clone(), env.get("ORQUESTER_AGENT_CONTINUE_AFTER_RESTART").is_some_and(|value| value == "1"));
            Some(Rc::new(move |project_path| {
                let (appdir, project_path) = (appdir.clone(), project_path.to_owned());
                Box::pin(async move { Ok(always || continuation_enabled_for(&appdir, &project_path).await) })
            }))
        },
        is_thread_closed: {
            let appdir = appdir.clone();
            Some(Rc::new(move |thread_id| {
                let (appdir, thread_id) = (appdir.clone(), thread_id.to_owned());
                Box::pin(async move { Ok(is_thread_closed_for(&appdir, &thread_id).await) })
            }))
        },
        launch_configs,
        fork_handoffs: Some(fork_handoffs),
        clock: Some(clock.clone()),
        ids: Some(ids.clone()),
        index: Some(thread_index.clone()),
        // An interrupted turn ends the session-tool calls it was waiting on.
        on_turn_interrupt: {
            let session_tools = session_tools.clone();
            Some(Rc::new(move |thread_id| session_tools.abort_thread_calls(thread_id)))
        },
        // A pushed manifest the live session could not take in-session: restart it with resume at its next idle point.
        session_tools_stale: {
            let session_tools = session_tools.clone();
            Some(Rc::new(move |thread_id| session_tools.needs_restart(thread_id)))
        },
        auto_compact_limits: Some(auto_compact_limits),
        // boxes: a box thread's turn end mirrors its transcript back, closes its config-change set and renews a login file that runs short.
        on_turn_ended: {
            let boxes = boxes.clone();
            Some(Rc::new(move |input| {
                let TurnEndedInput { thread_id, adapter, cwd, launch, resume_cursor } = input;
                if let Some((launch, box_)) = launch.as_ref().and_then(|launch| Some((launch, launch.box_.clone()?))) {
                    boxes.turn_ended(BoxTurnEnd {
                        thread_id,
                        adapter,
                        cwd,
                        box_,
                        profile: launch.profile.clone(),
                        launch_env: launch.launch_env.clone(),
                        home_path: launch.home_path.clone(),
                        resume_cursor: resume_cursor.unwrap_or(Value::Null),
                    });
                }
                Ok(())
            }))
        },
        // boxes: a box thread's turn start marks the turn, so its box config changes group per turn.
        on_turn_started: {
            let boxes = boxes.clone();
            Some(Rc::new(move |input| {
                let TurnStartedInput { thread_id, launch } = input;
                if let Some(box_) = launch.and_then(|launch| launch.box_.clone()) {
                    boxes.turn_started(BoxTurnStart { thread_id, box_ });
                }
                Ok(())
            }))
        },
        on_thread_deleted: {
            let session_tools = session_tools.clone();
            Some(Rc::new(move |thread_id| session_tools.forget_thread(thread_id)))
        },
        // Agent Profiles: the daemon's current launch for a profile thread, before each session start.
        launch_profile: Some(create_daemon_launch_profile_client(DaemonLaunchProfileClientOptions {
            socket_path: daemon_socket,
            token: token.clone(),
            timeout_ms: None,
        })),
        // A fork's child masked with its parent's secrets; an MCP App's answers masked.
        secrets: Some(secret_redactor),
    });
    let _ = orchestrator_slot.0.set(Rc::downgrade(&orchestrator));

    let running = Rc::new(Running {
        appdir,
        logger: logger.clone(),
        orchestrator: orchestrator.clone(),
        server: server_slot.clone(),
        adapters: adapters.clone(),
        snapshots: snapshots.clone(),
        session_tools: session_tools.clone(),
        thread_index: thread_index.clone(),
        store: store.clone(),
        ownership,
        shutdown,
        consumers: RefCell::default(),
        events_taken,
        teardown_consume_ms: options.teardown_consume_ms.unwrap_or(TEARDOWN_CONSUME_MS),
        stopping: Cell::new(false),
        stopped: OnceCell::new(),
        intentional_stop_markers: RefCell::default(),
    });

    // Server
    let server = create_agent_host_server(AgentHostServerOptions {
        orchestrator: orchestrator.clone(),
        store: store.clone(),
        // The daemon's new manifest for a thread.
        session_tools_refresh: Some(Rc::new(move |thread_id, body| {
            let applied = session_tools.apply_manifest(thread_id, body.manifest);
            Box::pin(async move { Ok(SessionToolsRefreshResponse { applied: applied.await }) })
        })),
        logger: logger.clone(),
        host_instance_id: host_instance_id.clone(),
        token,
        socket_path: boot.socket_path.clone(),
        tmp_dir,
        started_at,
        pid: None,
        generation: Some(boot.generation),
        // Host updates: the owned set kept and the rest released first (their last rows still reach the index), then the shared caches this
        // host stops writing: the thread index (flushed and closed) and the provider-snapshot file. Store sweeps stop by themselves (`sweep_scope`).
        // Repeatable. The supervisor unretires a host whose retire is still under way, so each cache is let go only while the host still retires.
        on_retire: {
            let running = running.clone();
            Some(Rc::new(move || {
                let running = running.clone();
                Box::pin(async move {
                    let owned_thread_ids = running.orchestrator.retire().await?;
                    if running.ownership.retiring() {
                        running.snapshots.suspend_persistence();
                        running.snapshots.flush().await;
                    }
                    if running.ownership.retiring() {
                        running.thread_index.suspend().await;
                    }
                    Ok(RetireHostResponse { owned_thread_ids })
                })
            }))
        },
        // The caches back: the index reopened and caught up over every thread this host owns (it wrote them while the file was closed), the
        // snapshot file written again. Not for a host retired again meanwhile.
        on_unretire: {
            let running = running.clone();
            Some(Rc::new(move || {
                let running = running.clone();
                Box::pin(async move {
                    let owned_thread_ids = running.orchestrator.unretire().await?;
                    if !running.ownership.retiring() {
                        running.snapshots.resume_persistence();
                    }
                    running.open_thread_index();
                    Ok(RetireHostResponse { owned_thread_ids })
                })
            }))
        },
        // Read ONCE at boot: this is the code this process is running, which is the whole point: after a deploy the checkout moves and this does not.
        code_stamp: read_code_stamp(),
        // Everything that leaves the host as a message goes through the same redaction the stderr path uses.
        home_dirs: vec![home_dir],
        secret_literals: host_injected_secrets,
        is_allowed_cwd: Some(Rc::new(is_allowed_cwd)),
        on_stop: {
            let running = running.clone();
            Rc::new(move || {
                let running = running.clone();
                Box::pin(async move {
                    // The intentional stop: write every continuation marker for a running thread with a usable cursor (where its project opted
                    // in) and, the goal resume mark (`resume_goal_after_restart`) for every thread whose goal is continuing on a live
                    // session with a usable cursor, no opt-in needed, so the next host resumes its session after the gate; all before acknowledging the
                    // request. Marking also tells the host it is going away: a goal resume still owed from the previous boot keeps its mark rather than
                    // start a provider child now.
                    // Teardown starts from `after_stop_response` below: scheduled here as a microtask it would race the route's own answer, and
                    // the caller would see a socket hang-up instead of it.
                    let marked_thread_ids = running.orchestrator.mark_threads_for_continuation().await?;
                    *running.intentional_stop_markers.borrow_mut() = marked_thread_ids.clone();
                    Ok(AgentHostStopResponse { ok: true, marked_thread_ids, host_instance_id: None })
                })
            })
        },
        after_stop_response: {
            let (running, on_stopped) = (running.clone(), options.on_stopped);
            Some(Rc::new(move || {
                let (running, on_stopped, stopped) = (running.clone(), on_stopped.clone(), running.stop());
                rt::spawn(async move {
                    let Err(error) = stopped.await else {
                        if let Some(on_stopped) = on_stopped {
                            on_stopped();
                        }
                        return;
                    };
                    running.logger.error("agent-host: intentional stop failed", Some((&error).into()));
                    // A cancelled restart must not inject a phantom continuation on the next boot.
                    let markers = running.intentional_stop_markers.borrow().clone();
                    let _ = running.orchestrator.clear_continuation_markers(&markers).await;
                })
                .detach();
            }))
        },
        add_provider_watcher: {
            let snapshots = snapshots.clone();
            Some(Rc::new(move || snapshots.add_watcher()))
        },
    });
    let _ = server_slot.set(server.clone());

    // The socket is bound first so the daemon's connect succeeds; the health request itself waits on the gate (a bound socket is not readiness).
    server.listen().await?;

    let ready: Promise<Result<()>> = {
        let (running, adapter_factories, host_instance_id) = (running.clone(), options.adapter_factories, host_instance_id.clone());
        rt::spawn(async move {
            running.snapshots.load().await;
            for id in ADAPTER_IDS {
                let factory = adapter_factories.get(id).cloned().unwrap_or_else(|| adapter_factory(*id));
                match factory(adapter_context(*id)).await {
                    Ok(adapter) => {
                        running.adapters.borrow_mut().insert(*id, adapter.clone());
                        // One consumer per adapter: the host's ingestion is the only reader of an adapter's canonical event stream.
                        let consumer = running.orchestrator.consume(adapter);
                        running.consumers.borrow_mut().push(consumer);
                    }
                    // An adapter that cannot be acquired must not keep the host from serving the others.
                    Err(error) => running.logger.warn(&format!("agent-host: adapter '{id}' is unavailable"), Some((&error).into())),
                }
            }
            // The reconcile runs before the gate opens, and never blocks or fails startup.
            running.orchestrator.reconcile().await;
            // Only the cheap pass at boot (partial uploads, rotated raw logs): folding 40-100 MB event logs here blocks the event loop and times out
            // health and `/stop`. The store's six-hour sweep does the attachment references.
            let (swept, logger) = (running.store.sweep_startup(), running.logger.clone());
            rt::spawn(async move {
                if let Err(error) = swept.await {
                    // Housekeeping that cannot run costs disk, not correctness.
                    logger.warn("agent-host: the boot sweep failed", Some((&error).into()));
                }
            })
            .detach();
            running.orchestrator.open_gate();
            // Probe providers without a correlated cache after readiness, without awaiting them: a slow CLI must not delay the command gate.
            running.snapshots.start_boot_refresh();
            // C: the index file opens on the NEXT turn of the loop (`setImmediate`), so the health answer the gate just released goes out first; then the
            // catch-up, never awaited by anything.
            {
                let running = running.clone();
                rt::spawn(async move {
                    // The first step only leaves this stack.
                    promise::after_microtasks(1).await;
                    promise::tick().await;
                    running.open_thread_index();
                })
                .detach();
            }
            let adapters: Vec<&str> = running.adapters.borrow().keys().map(|id| id.as_str()).collect();
            running.logger.info(
                &format!("agent-host ready on {}", boot.socket_path),
                Some(json!({ "hostInstanceId": host_instance_id, "adapters": adapters }).into()),
            );
            Ok(())
        })
    };

    {
        let (ready, orchestrator) = (ready.clone(), orchestrator.clone());
        rt::spawn(async move {
            if let Err(error) = ready.await {
                logger.error("agent-host: startup failed", Some((&error).into()));
                orchestrator.fail_gate(error);
            }
        })
        .detach();
    }

    Ok(Rc::new(AgentHost { host_instance_id, orchestrator, server, ready, running }))
}

/// One adapter's snapshot probe.
fn provider_probe(
    id: AgentAdapterId,
    appdir: &str,
    session_path: &str,
    ref_ids: &Rc<IndexMap<&'static str, RefEntry>>,
    adapters: &AgentAdapters,
) -> ProviderProbe {
    let (appdir, adapters) = (appdir.to_owned(), adapters.clone());
    let (session_path, ref_ids) = (session_path.to_owned(), ref_ids.clone());
    ProviderProbe {
        // An adapter whose catalogue lives behind a server it must start first needs a window covering the start too. Data, per adapter: every other
        // probe keeps the tight auth window.
        timeout_ms: *SNAPSHOT_TIMEOUTS_MS.get(id),
        // Layer one: the synchronous seed the registry holds from construction, so `GET /providers` is never `[]`. Read from the module rather than
        // from the adapter: no adapter exists yet here.
        pending: Some(Rc::new(*ADAPTER_PENDING_SNAPSHOTS.get(id))),
        // Layer two: what the on-disk cache is correlated against, the CLI it was probed against. Resolved against the SESSION path, exactly as a
        // launch resolves it, so a cache written before an `npm install -g` moved the binary is discarded rather than rendered. A plain PATH walk: cheap
        // enough to run at boot and on every store.
        identity: Some(Rc::new(move || {
            let bin_path = ref_ids.values().filter(|entry| entry.adapter == id).find_map(|entry| resolve_first_bin(entry.bins, &session_path));
            Ok(ProviderCacheIdentity::of_bin(bin_path))
        })),
        ..ProviderProbe::new(id, move |input: ProbeInput| {
            let adapter = adapters.borrow().get(&id).cloned();
            let appdir = appdir.clone();
            async move {
                let adapter = adapter.ok_or_else(|| Error::new(format!("Adapter '{id}' is not available.")))?;
                // Codex's catalogue exists only behind a signed-in `model/list`; the other adapters keep their bundled or host-level catalogues.
                let home = if id == AgentAdapterId::Codex { default_probe_home(&appdir, id).await } else { None };
                adapter.refresh_snapshot(RefreshSnapshotInput { cwd: input.cwd, home, background: input.background.map(|cached| (*cached).clone()) }).await
            }
        })
    }
}

/// The index handle the orchestrator is built with: unavailable until the real index is [`open`](Self::open)ed into it after the
/// gate, then a pass-through. Before that an `observe` is dropped (the boot catch-up reads whatever it missed from the log, the index's only authority)
/// while a `delete_thread` is remembered and replayed, because no catch-up ever visits a thread whose directory is gone.
struct DeferredThreadIndex {
    target: RefCell<Rc<dyn ThreadIndex>>,
    opened: Cell<bool>,
    closed: Cell<bool>,
    /// Host updates: closed for a retirement; an unretire opens it again.
    suspended: Cell<bool>,
    deleted_before_open: RefCell<IndexSet<String>>,
}
impl DeferredThreadIndex {
    fn new() -> Self {
        Self {
            target: RefCell::new(create_unavailable_thread_index()),
            opened: Cell::new(false),
            closed: Cell::new(false),
            suspended: Cell::new(false),
            deleted_before_open: RefCell::default(),
        }
    }
    fn target(&self) -> Rc<dyn ThreadIndex> {
        self.target.borrow().clone()
    }
    fn open(&self, index: Rc<dyn ThreadIndex>) {
        if self.opened.get() || self.closed.get() {
            index.close();
            return;
        }
        self.opened.set(true);
        self.suspended.set(false);
        *self.target.borrow_mut() = index.clone();
        for thread_id in self.deleted_before_open.take() {
            index.delete_thread(&thread_id);
        }
    }
    /// Host updates: a retiring host stops writing the shared file (what is queued is applied, then it closes) and the handle answers as one
    /// not open yet ("unavailable" coverage) until an `open` after an unretire. A delete meanwhile is replayed then.
    async fn suspend(&self) {
        if self.closed.get() {
            return;
        }
        self.suspended.set(true);
        if !self.opened.get() {
            return;
        }
        self.opened.set(false);
        let previous = self.target.replace(create_unavailable_thread_index());
        previous.stop().await;
    }
}
impl ThreadIndex for DeferredThreadIndex {
    fn available(&self) -> bool {
        self.target().available()
    }
    fn read_failures(&self) -> u64 {
        self.target().read_failures()
    }
    fn observe(&self, input: ObserveInput) {
        self.target().observe(input);
    }
    fn drain(&self) -> Promise<()> {
        self.target().drain()
    }
    fn catch_up(&self, input: CatchUpInput) -> Promise<()> {
        self.target().catch_up(input)
    }
    fn delete_thread(&self, thread_id: &str) {
        if !self.opened.get() {
            self.deleted_before_open.borrow_mut().insert(thread_id.to_owned());
            return;
        }
        self.target().delete_thread(thread_id);
    }
    fn cursor(&self, thread_id: &str) -> Option<IndexCursor> {
        self.target().cursor(thread_id)
    }
    fn turn_by_ordinal(&self, thread_id: &str, ordinal: i64) -> Option<IndexedTurn> {
        self.target().turn_by_ordinal(thread_id, ordinal)
    }
    fn turn_by_id(&self, thread_id: &str, turn_id: &str) -> Option<IndexedTurn> {
        self.target().turn_by_id(thread_id, turn_id)
    }
    fn total_turns(&self, thread_id: &str) -> i64 {
        self.target().total_turns(thread_id)
    }
    fn rewindable(&self, thread_id: &str, turn: &IndexedTurn) -> bool {
        self.target().rewindable(thread_id, turn)
    }
    fn item_position(&self, thread_id: &str, item_id: &str) -> Option<IndexedItemPosition> {
        self.target().item_position(thread_id, item_id)
    }
    fn item_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.target().item_position_by_seq(thread_id, seq)
    }
    fn has_items_before(&self, thread_id: &str, seq: i64) -> bool {
        self.target().has_items_before(thread_id, seq)
    }
    fn activity_seq_before(&self, thread_id: &str, input: ActivitySeqBeforeInput) -> Option<i64> {
        self.target().activity_seq_before(thread_id, input)
    }
    fn turns_in_seq_range(&self, thread_id: &str, input: SeqRange) -> Vec<IndexedTurn> {
        self.target().turns_in_seq_range(thread_id, input)
    }
    fn turn_of_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedTurn> {
        self.target().turn_of_seq(thread_id, seq)
    }
    fn event_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.target().event_position_by_seq(thread_id, seq)
    }
    fn messages_spanning(&self, thread_id: &str, seq: i64) -> Vec<SpanningMessage> {
        self.target().messages_spanning(thread_id, seq)
    }
    fn latest_seqs(&self, thread_id: &str, ids: &LatestSeqsQuery) -> LatestSeqs {
        self.target().latest_seqs(thread_id, ids)
    }
    fn first_boundary_after(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.target().first_boundary_after(thread_id, seq)
    }
    fn latest_revert_seq(&self, thread_id: &str) -> i64 {
        self.target().latest_revert_seq(thread_id)
    }
    fn turn_by_prompt(&self, thread_id: &str, message_id: &str) -> Option<IndexedTurn> {
        self.target().turn_by_prompt(thread_id, message_id)
    }
    fn keeps_user_message(&self, thread_id: &str, message_id: &str) -> bool {
        self.target().keeps_user_message(thread_id, message_id)
    }
    fn search(&self, input: SearchInput) -> Vec<ThreadSearchHit> {
        self.target().search(input)
    }
    /// Before the file opens, every thread is catching up: it opens on the loop's next turn, and its catch-up starts right after.
    fn coverage(&self, thread_id: &str, log_seq: i64) -> Promise<IndexCoverage> {
        if self.opened.get() {
            return self.target().coverage(thread_id, log_seq);
        }
        let over = self.closed.get() || self.suspended.get();
        Promise::resolved(if over { IndexCoverage::Unavailable } else { IndexCoverage::CatchingUp })
    }
    fn begin_catch_up_sweep(&self) -> CatchUpSweep {
        self.target().begin_catch_up_sweep()
    }
    fn prompts(&self, thread_id: &str, input: PromptsInput) -> Option<IndexedPromptsPage> {
        self.target().prompts(thread_id, input)
    }
    fn prompt(&self, thread_id: &str, message_id: &str) -> IndexedPromptLookup {
        self.target().prompt(thread_id, message_id)
    }
    /// Like `close`: an index opened after this is closed on arrival.
    fn stop(&self) -> Promise<()> {
        self.closed.set(true);
        self.target().stop()
    }
    fn close(&self) {
        self.closed.set(true);
        self.target().close();
    }
}

/// `JSON.parse(await readFile(path, "utf8"))`.
async fn read_json(path: &str) -> Result<Value> {
    json::parse(&fs::read_file_to_string(path).await?)
}

/// "archived and deleted threads are settled, never continued".
///
/// The daemon's thread delete is fire-and-forget over the socket, so a tab closed while the host is **down** never gets a `thread.deleted` event: the
/// log alone cannot tell the difference between "closed" and "orphaned", and resuming it spends tokens on a tab that no longer exists. The daemon's own
/// tab index is the authority, so the host reads it.
///
/// An unreadable index answers `false`: never settle a live thread because a file could not be read.
async fn is_thread_closed_for(appdir: &str, thread_id: &str) -> bool {
    let index = read_json(&sessions_index_path(appdir)).await.and_then(|raw| parse_sessions_config(&raw));
    index.is_ok_and(|index| !index.sessions.iter().any(|session| session.id == thread_id && session.kind == SessionRecordKind::AgentChat))
}

/// The workspaces root every chat `cwd` lives under: `daemon.json`'s `workspacesDir`, expanded. Read once at startup; `None` when the config cannot be
/// read, which leaves the guard open rather than breaking refreshes on a host whose daemon config is missing.
async fn resolve_workspaces_root(appdir: &str, home_dir: &str, env: &Env) -> Option<String> {
    let config = parse_daemon_config(&read_json(&daemon_config_path(appdir)).await.ok()?).ok()?;
    let paths = resolve_daemon_paths(&ResolveDaemonPathsInput {
        home_dir: home_dir.to_owned(),
        platform: platform().to_owned(),
        cwd: appdir.to_owned(),
        appdir: Some(appdir.to_owned()),
        env: env.clone(),
    });
    Some(path::resolve(&[&expand_vars(&config.workspaces_dir, &paths.vars)]))
}

/// Continuation is decided **per project** over a host-wide default that is **on**: a chat a restart left silently stopped
/// (its subagents killed, nothing waking it) is worse than one the continue prompt tells to check before repeating anything that changes state.
///
/// The host reads `app.json` itself through the config seam rather than being handed the prefs by the daemon: the reconcile runs at boot, before any
/// daemon has spoken to it, so a pushed value would arrive too late to decide anything. The file is read per pass (a reconcile is rare) and an unreadable
/// or unparseable one falls back to the schema's defaults: on.
async fn continuation_enabled_for(appdir: &str, project_path: &str) -> bool {
    let config = read_json(&app_config_path(appdir)).await.and_then(|raw| parse_app_config(&raw));
    continue_threads_for_project(&config.unwrap_or_else(|_| create_default_app_config()).agents, project_path)
}

/// The account a provider snapshot should describe: the agent's default managed account, which is what a new chat launches with. Without one the probe
/// keeps the host's own login. A host whose only login is a managed account otherwise probed an empty system home and served "Not signed in" with no
/// models, so no chat could start.
async fn default_probe_home(appdir: &str, adapter: AgentAdapterId) -> Option<AccountHome> {
    let family = account_family_for(adapter)?;
    // Only the defaults: an account record this version cannot use must not hide them.
    let index = read_json(&agent_accounts_file(appdir)).await.ok()?;
    let accounts = parse_agent_accounts(&json!({ "defaults": index.get("defaults")? })).ok()?;
    let account_id = accounts.defaults.get(family).filter(|id| !id.is_empty())?;
    Some(AccountHome { kind: AccountHomeKind::Account, account_id: Some(account_id.to_owned()), path: account_home_path(appdir, family, account_id) })
}

/// The idle-compaction mode of a chat on `home` (`resolve_idle_compaction`: its account's override, else the default), read from `app.json` per call like
/// [`continuation_enabled_for`]: the Claude resume question is rare, and a change in Settings applies to the next one. An unreadable file reads as the
/// defaults.
async fn idle_compaction_mode_for(appdir: &str, home: &AccountHome) -> IdleCompactionMode {
    let account_id = home.account_id.as_deref().filter(|id| home.kind == AccountHomeKind::Account && !id.is_empty());
    let config = read_json(&app_config_path(appdir)).await.and_then(|raw| parse_app_config(&raw));
    resolve_idle_compaction(&config.unwrap_or_else(|_| create_default_app_config()).agents, account_id.unwrap_or(SYSTEM_ACCOUNT_ID))
}

/// `AgentPrefs::auto_compact_limits`, read off `app.json` at each call. A file that cannot be read (a write under way) answers what the last read did: an
/// unreadable file is not a changed limit, and must not restart a chat.
fn auto_compact_limits_reader(appdir: &str, logger: Rc<dyn AdapterLogger>) -> AutoCompactLimits {
    let path = app_config_path(appdir);
    let last = Rc::new(RefCell::new(create_default_app_config().agents));
    Rc::new(move |adapter| {
        let (path, last, logger) = (path.clone(), last.clone(), logger.clone());
        Box::pin(async move {
            match read_json(&path).await.and_then(|raw| parse_app_config(&raw)) {
                Ok(config) => *last.borrow_mut() = config.agents,
                Err(error) if error.code() == Some("ENOENT") => {}
                Err(error) => logger.warn("agent-host: could not read the autocompact limits; keeping the last ones", Some((&error).into())),
            }
            Ok(auto_compact_limits_for(&last.borrow(), adapter.as_str()))
        })
    })
}

// Process entry

/// The process entry. `args` are those after the subcommand: `--appdir <dir>` or `--appdir=<dir>`. Resolves to the exit code the process must exit with
/// at once: 0 after an intentional stop, SIGINT or SIGTERM (a stop that hangs is cut off after 3 s), 1 when the host failed to start.
pub async fn run_agent_host(args: &[String]) -> i32 {
    let exit: Deferred<i32> = Deferred::new();
    let started = start_process(parse_host_args(args), exit.clone());
    let failed = exit.clone();
    rt::spawn(async move {
        if let Err(error) = started.await {
            console::error(&format!("[agent-host] failed to start {error:?}"));
            failed.resolve(1);
        }
    })
    .detach();
    exit.promise().await
}

async fn start_process(appdir: Option<String>, exit: Deferred<i32>) -> Result<()> {
    let host = start_agent_host(StartAgentHostOptions {
        appdir,
        // An intentional stop ends the process: the daemon's exit grace waits on the tmux session, which only ends when this command does.
        on_stopped: {
            let exit = exit.clone();
            Some(Rc::new(move || {
                exit.resolve(0);
            }))
        },
        // boxes: box threads reach their box through the daemon hub's per-box relay socket.
        box_connector: Some(Rc::new(|socket_path, box_id| {
            let (socket_path, box_id) = (socket_path.to_owned(), box_id.to_owned());
            Box::pin(async move {
                let relay = connect_box_relay(&socket_path, ConnectBoxRelayOptions { box_id, timeout_ms: None, signal: None }).await?;
                Ok(relay as _)
            })
        })),
        ..Default::default()
    })
    .await?;
    let shutdown = {
        let (host, stopping) = (host.clone(), Cell::new(false));
        Rc::new(move || {
            if stopping.replace(true) {
                return;
            }
            // The same 3 s hard-exit backstop the daemon uses: a stream that refuses to drain must never stall the stop.
            //
            // Note what it costs. Provider children are children of THIS process (the tmux pane's), not of the tmux server, so a backstop exit orphans any
            // child the stop had not reaped, and a `detached` one (OpenCode's per-project server) escapes the process group entirely. That is why the
            // daemon must give the host a grace window before it kills the host's tmux session, rather than assuming tmux owns them.
            let forced = exit.clone();
            let force = time::set_timeout(3_000, move || {
                forced.resolve(0);
            })
            .unref();
            let (stopped, exit) = (host.stop(), exit.clone());
            rt::spawn(async move {
                let _ = stopped.await;
                force.clear();
                exit.resolve(0);
            })
            .detach();
        })
    };
    for signal in [SIGINT, SIGTERM] {
        let shutdown = shutdown.clone();
        rt::process::on_signal(signal, move |_| shutdown())?;
    }
    host.ready.clone().await
}

#[cfg(test)]
#[path = "main_test.rs"]
mod main_test;
