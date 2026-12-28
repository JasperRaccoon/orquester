//! Port of apps/daemon/src/agent-host/adapters/codex/index.ts
//!
//! Agent host: the Codex adapter.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/{CodexAdapter,CodexSessionRuntime,CodexProvider}.ts`,
//! `packages/effect-codex-app-server/src/{protocol,client}.ts`.
//!
//! One `codex app-server` child per thread, speaking hand-written NDJSON JSON-RPC over stdio (`protocol.rs`) typed by the bindings generated from
//! the installed CLI (`generated/`). Everything protocol-shaped lives in the sibling modules (`orq-adapter-codex-1` … `-5`,
//! `orq-adapter-opencode-1`); this file is the [`AgentAdapter`] surface and the per-thread bookkeeping around it.
pub mod box_launch;
pub mod context_windows;
pub mod event_queue;
pub mod fork;

/// Layer one: the pending seed the snapshot registry reads at construction.
pub use orq_adapter_opencode_1::agent_host::adapters::codex::probe::pending_codex_snapshot;

use self::box_launch::{CodexBoxGrant, CodexBoxSessionPieces, CodexBoxSessionPiecesInput, codex_box_session_pieces, launch_codex_in_box};
use self::context_windows::{
    CodexContextWindows, ReadCodexContextWindowsInput, codex_auto_compact_config, read_codex_context_windows, with_codex_auto_compact,
};
use self::event_queue::{AsyncEventQueue, EventQueueOptions};
use self::fork::{CODEX_FORK_NO_THREAD, ForkCodexThreadInput, codex_thread_id_of, fork_codex_thread};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::{ClientInfo, InitializeCapabilities, InitializeParams};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::{ClientNotificationMethod, client_request};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{CodexPeer, CodexPeerHandlers, CodexPeerOptions, CodexServerRequest};
use orq_adapter_codex_4::agent_host::adapters::codex::history::project_codex_history;
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{CODEX_SESSION_TOOLS_TOKEN_ENV, CodexSessionToolsLaunch};
use orq_adapter_codex_5::agent_host::adapters::codex::profile::{CodexProfileLaunch, codex_profile_launch};
use orq_adapter_codex_5::agent_host::adapters::codex::session::{
    CodexBoxLaunch, CodexInterruptOptions, CodexSendTurnInput, CodexSession, CodexSessionOptions, CodexSessionToolsGrant,
};
use orq_adapter_opencode_1::agent_host::adapters::codex::capabilities::CODEX_ADAPTER_CAPABILITIES;
use orq_adapter_opencode_1::agent_host::adapters::codex::probe::{
    CodexProbeInput, MINIMUM_CODEX_VERSION, meets_minimum_version, probe_codex, uninstalled_codex_snapshot,
};
use orq_adapters_1::agent_host::adapters::mcp_app_capture::McpAppSnapshotStore;
use orq_adapters_1::agent_host::adapters::profile_manifest::load_profile_manifest;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMcpApps, AdapterMcpTool, AdapterMethods, AgentAdapter, ApprovalResponseOptions, BuildEnvInput, ForkConversationInput,
    ForkConversationResult, GoalCommandOptions, GoalCommandResult, HostGoalCommand, McpAppCallToolInput, McpAppModelContext,
    McpAppReadResourceInput, McpAppResourceContents, McpAppSessionUnavailableError, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream,
    SendTurnInput, SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunchAgent, BoxLaunchInput, require_boxes};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, describe_exit, spawn_provider_child};
use orq_agent_host_session_tools_2::agent_host::session_tools::{SessionToolsLaunch, issue_session_tools_grant, launch_home_key};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AdapterCapabilities, AgentAdapterId, ApprovalDecision, McpAppCallToolResult, ProviderSession, ProviderSnapshot,
    ProviderSnapshotStatus, RuntimeEvent, ThreadSnapshot, WorkspaceSnapshot,
};
use orq_session_profiles_1::session_profiles::manifest::codex::CodexPreparedSection;
use rt::abort::{AbortController, AbortSignal};
use rt::{Env, Error, Promise, Result, os, path, promise, str16};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The registry id whose resolved bin this adapter launches.
const CODEX_REF_ID: &str = "codex";
/// Provider snapshots are re-probed in the background on this cadence.
const SNAPSHOT_TTL_MS: i64 = 5 * 60_000;
/// The apps whose model context one thread keeps for its next turn.
const MAX_APP_CONTEXTS_PER_THREAD: usize = 16;
/// At most this many cwds per provider, oldest evicted. *T3: `apps/server/src/provider/Layers/ProviderRegistry.ts:80-100`.*
const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// The handlers of a short-lived `codex app-server`, a probe's or a fork's: they answer no server request and ignore everything else.
struct ThrowawayPeerHandlers {
    refusal: &'static str,
}
#[async_trait(?Send)]
impl CodexPeerHandlers for ThrowawayPeerHandlers {
    async fn on_request(&self, _request: CodexServerRequest) -> Result<Value> {
        Err(Error::new(self.refusal))
    }
    fn on_notification(&self, _method: &str, _params: Option<&Value>) -> Result<()> {
        Ok(())
    }
    fn on_unknown_frame(&self, _frame: &Value, _reason: &str) {}
    fn on_malformed_line(&self, _line: &str, _error: &Error) {}
}

/// [`CodexAdapter::get_snapshot`]'s options.
#[derive(Clone, Default)]
struct SnapshotOptions {
    cwd: Option<String>,
    force: bool,
    home: Option<AccountHome>,
}

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the queue or the
/// context is called.
struct CodexAdapter {
    me: Weak<CodexAdapter>,
    context: AdapterContext,
    events: Rc<AsyncEventQueue<RuntimeEvent>>,
    /// By thread id.
    sessions: RefCell<IndexMap<String, Rc<CodexSession>>>,
    /// Every session stop in flight (a restart's, a replaced session's, the host's teardown's), so `stop_all` waits for all of them. The host's
    /// teardown calls it twice: the abort listener takes the session map and starts every stop, and `main.rs`'s own call, right after, finds the
    /// map empty; ending the event stream then would drop every row those stops still write.
    stopping: RefCell<IndexMap<u64, Promise<()>>>,
    stop_seq: Cell<u64>,
    cached_snapshot: RefCell<Option<ProviderSnapshot>>,
    cached_snapshot_at: Cell<i64>,
    /// Keyed by probe key, so probes for different cwds do not share a result.
    in_flight_snapshots: RefCell<IndexMap<String, Promise<Result<ProviderSnapshot>>>>,
    /// The cwds the cached snapshot overlays, oldest first.
    probed_cwds: RefCell<Vec<String>>,
    /// Each model's context windows, off the last catalogue that could be read (`context_windows.rs`).
    context_windows: RefCell<Rc<CodexContextWindows>>,
    /// MCP Apps' model context, per thread and app, in this host's memory: what each app last told the agent, sent with
    /// every turn of the thread (Codex resends an entry only when it changed). A revert drops the thread's: the app it came from may be gone with
    /// the turns. A host restart forgets it; an app sends it again when it next updates.
    app_contexts: RefCell<IndexMap<String, IndexMap<String, String>>>,
    /// Every session's stored app snapshots, so an unchanged document is stored once per thread.
    mcp_app_snapshots: Rc<McpAppSnapshotStore>,
}

/// The Codex adapter over `context`, an `AdapterFactory`. Starts nothing and never fails; a host abort stops every session.
pub async fn create_codex_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    let logger = context.logger.clone();
    let events = Rc::new(AsyncEventQueue::new(EventQueueOptions::on_drop(move |dropped| {
        logger.warn("codex: dropped runtime events under backpressure", Some(json!({ "dropped": dropped }).into()));
    })));
    let adapter = Rc::new_cyclic(|me: &Weak<CodexAdapter>| CodexAdapter {
        me: me.clone(),
        context,
        events,
        sessions: RefCell::default(),
        stopping: RefCell::default(),
        stop_seq: Cell::default(),
        cached_snapshot: RefCell::default(),
        cached_snapshot_at: Cell::default(),
        in_flight_snapshots: RefCell::default(),
        probed_cwds: RefCell::default(),
        context_windows: RefCell::default(),
        app_contexts: RefCell::default(),
        mcp_app_snapshots: Rc::new(McpAppSnapshotStore::new()),
    });
    // Honour host shutdown: every child is owned by its session's scope, and stopping the host closes every scope.
    let me = adapter.me.clone();
    adapter.context.signal.on_abort(move |_| {
        if let Some(adapter) = me.upgrade() {
            adapter.stop_all().detach();
        }
    });
    Ok(adapter)
}

/// `draft` as `thread_id`'s event.
fn stamp(context: &AdapterContext, thread_id: &str, draft: RuntimeEventDraft) -> RuntimeEvent {
    draft.stamp(context.ids.event_id(), thread_id.to_owned(), context.clock.now_iso())
}

fn rejected<T: Clone + 'static>(error: Error) -> Promise<Result<T>> {
    Promise::resolved(Err(error))
}

impl CodexAdapter {
    /// Runs `work` on the adapter: started before this returns, and to its end whether or not it is awaited.
    fn run<T, F>(&self, work: impl FnOnce(Rc<Self>) -> F) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        match self.me.upgrade() {
            Some(adapter) => rt::spawn(work(adapter)),
            None => rejected(Error::new("codex: the adapter is gone")),
        }
    }

    /// Counts `stop` among the stops in flight until it is done.
    fn track(&self, stop: Promise<()>) -> Promise<()> {
        let seq = self.stop_seq.get();
        self.stop_seq.set(seq + 1);
        self.stopping.borrow_mut().insert(seq, stop.clone());
        let (me, stopped) = (self.me.clone(), stop.clone());
        rt::spawn(async move {
            stopped.await;
            if let Some(adapter) = me.upgrade() {
                adapter.stopping.borrow_mut().shift_remove(&seq);
            }
        })
        .detach();
        stop
    }

    /// Resolved on every use, never once at construction: the host outlives an install from Settings → Agents, and a bin captured when the
    /// host started left every later probe reporting "not found" for a CLI that was there.
    async fn require_bin(&self) -> Result<String> {
        self.context.resolve_bin(CODEX_REF_ID).await?.ok_or_else(|| {
            Error::new("codex is not installed on this host. Install it from Settings → Agents, then try again.")
        })
    }

    /// The minimum-version gate. **Refuses rather than degrades**: an out-of-range CLI is refused with the required version in the
    /// message rather than started and allowed to fail on the first unrecognised frame. A version the CLI answers
    /// unreadably counts as unsupported. After a failed probe the installed version is unknown, and the refusal is the probe's error.
    async fn assert_version_supported(self: &Rc<Self>) -> Result<()> {
        let snapshot = self.get_snapshot(SnapshotOptions::default()).await?;
        if !snapshot.installed {
            return Err(Error::new(snapshot.message.unwrap_or_else(|| "codex is not installed on this host.".to_owned())));
        }
        if !meets_minimum_version(snapshot.version.as_deref(), MINIMUM_CODEX_VERSION) {
            if probe_failed(&snapshot) {
                return Err(Error::new(format!(
                    "codex could not be checked on this host: {}",
                    snapshot.message.as_deref().unwrap_or("the probe failed")
                )));
            }
            return Err(Error::new(format!(
                "codex {} is below the required {MINIMUM_CODEX_VERSION}. Update it from Settings → Agents.",
                snapshot.version.as_deref().unwrap_or("(version unreadable)")
            )));
        }
        Ok(())
    }

    /// Run one short-lived `codex app-server` for a probe.
    ///
    /// Probes NEVER authenticate and NEVER open a real session: the child is handshaken, read from, and killed.
    async fn run_probe(self: &Rc<Self>, cwd: Option<String>, home: Option<AccountHome>) -> Result<ProviderSnapshot> {
        let now_iso = self.context.clock.now_iso();
        let Some(bin) = self.context.resolve_bin(CODEX_REF_ID).await? else {
            return Ok(uninstalled_codex_snapshot(&now_iso, Some("codex was not found on the session PATH.")));
        };

        let env = self.context.build_env(BuildEnvInput {
            thread_id: "codex-probe".to_owned(),
            home: home.unwrap_or_else(probe_home),
            project_path: None,
            extra_env: None,
        })?;
        let child = spawn_provider_child(SpawnProviderChildOptions {
            command: bin.clone(),
            args: vec!["app-server".to_owned()],
            env: env.clone(),
            cwd: cwd.clone().unwrap_or_else(|| self.context.tmp_dir()),
            kill_grace_ms: None,
        })?;
        let ended = AbortController::new();
        let peer = CodexPeer::new(CodexPeerOptions {
            stdin: child.stdin.clone(),
            stdout: child.stdout.clone(),
            handlers: Rc::new(ThrowawayPeerHandlers { refusal: "probe answers no server requests" }),
            on_frame: None,
        });
        // stderr is drained but never surfaced from a probe: a probe's noise is not a session's problem.
        child.stderr.resume();
        // A child that dies before it answers fails the probe NOW. Nothing else closes a probe's transport, so `initialize` waited out the
        // whole handshake window after the child was gone.
        let (exited, closing) = (child.exited.clone(), peer.clone());
        rt::spawn(async move { closing.close(&format!("probe child {}", describe_exit(&exited.await))) }).detach();

        let probed = self.ask_probe(&peer, bin, env, cwd, now_iso.clone(), ended.signal()).await;
        ended.abort();
        peer.close("probe finished");
        child.kill().await;
        Ok(probed.unwrap_or_else(|error| ProviderSnapshot {
            installed: true,
            status: ProviderSnapshotStatus::Error,
            message: Some(error.message().to_string()),
            ..uninstalled_codex_snapshot(&now_iso, None)
        }))
    }

    async fn ask_probe(
        self: &Rc<Self>,
        peer: &Rc<CodexPeer>,
        bin: String,
        env: Env,
        cwd: Option<String>,
        now_iso: String,
        ended: AbortSignal,
    ) -> Result<ProviderSnapshot> {
        // Read beside the probe: a failure keeps the last catalogue and costs the probe nothing.
        let adapter = self.clone();
        let reading_windows = rt::spawn(async move {
            let input = ReadCodexContextWindowsInput { bin, env, cwd: adapter.context.tmp_dir(), signal: Some(ended.clone()) };
            match read_codex_context_windows(input).await {
                Ok(windows) if windows.is_empty() => {}
                Ok(windows) => {
                    adapter.context_windows.replace(Rc::new(windows));
                }
                Err(_) if ended.aborted() => {}
                Err(error) => {
                    adapter.context.logger.warn("codex probe: context windows unavailable", Some(json!(error.message()).into()));
                }
            }
        });
        let params = InitializeParams {
            client_info: ClientInfo { name: "orquester".to_owned(), title: Some("Orquester".to_owned()), version: "1".to_owned() },
            capabilities: Some(InitializeCapabilities { experimental_api: true, request_attestation: false, ..Default::default() }),
        };
        let initialize = with_deadline(
            peer.request::<client_request::Initialize>(params),
            DeadlineOptions::new("codex probe initialize", AGENT_HOST_DEADLINES.handshake_ms),
        )
        .await?;
        peer.notify(ClientNotificationMethod::Initialized, None);

        let logger = self.context.logger.clone();
        let snapshot = probe_codex(CodexProbeInput {
            peer: peer.clone(),
            initialize,
            cwd,
            now_iso,
            on_warning: Some(Rc::new(move |message, detail| logger.warn(message, detail.map(|detail| detail.clone().into())))),
        })
        .await?;
        reading_windows.await;
        let windows = self.context_windows.borrow().clone();
        Ok(ProviderSnapshot { models: with_codex_auto_compact(&snapshot.models, &windows), ..snapshot })
    }

    /// Refreshes are serialised by a single in-flight promise so two clients opening Settings cannot run two probes, and an identical
    /// configuration short-circuits to the cache.
    fn get_snapshot(self: &Rc<Self>, options: SnapshotOptions) -> Promise<Result<ProviderSnapshot>> {
        let cached = self.cached_snapshot.borrow().clone();
        let fresh = rt::time::now_ms() - self.cached_snapshot_at.get() < SNAPSHOT_TTL_MS && !options.force;
        if let Some(cached) = cached.filter(|cached| {
            let probed = |cwd: &String| cached.workspace_snapshots.iter().flatten().any(|entry| entry.cwd == *cwd);
            fresh && options.cwd.as_ref().is_none_or(probed)
        }) {
            return Promise::resolved(Ok(cached));
        }
        // Coalesce by the PROBE KEY, not globally: a Settings-wide probe and a per-project one issued together must not hand one caller the
        // other's snapshot, or the per-cwd overlay is silently absent for that call. `force` is part of the key so an
        // explicit refresh is never served by a passive probe already in flight.
        let key = format!(
            "{}\0{}\0{}",
            options.cwd.as_deref().unwrap_or_default(),
            if options.force { "force" } else { "" },
            options.home.as_ref().map_or("", |home| &home.path)
        );
        if let Some(running) = self.in_flight_snapshots.borrow().get(&key) {
            return running.clone();
        }
        let (adapter, probe_key) = (self.clone(), key.clone());
        let probe = rt::spawn(async move {
            let next = adapter.run_probe(options.cwd, options.home).await.map(|next| {
                // A failed probe is never fresh: the next caller that needs an answer probes again.
                let probed_at = if probe_failed(&next) { 0 } else { rt::time::now_ms() };
                let previous = adapter.cached_snapshot.take();
                let merged = merge_snapshot(previous.as_ref(), next, &mut adapter.probed_cwds.borrow_mut());
                adapter.cached_snapshot.replace(Some(merged.clone()));
                adapter.cached_snapshot_at.set(probed_at);
                merged
            });
            adapter.in_flight_snapshots.borrow_mut().shift_remove(&probe_key);
            next
        });
        // A probe that never had to wait has already left the map (TS: its first wait always comes before this line).
        if !probe.is_settled() {
            self.in_flight_snapshots.borrow_mut().insert(key, probe.clone());
        }
        probe
    }

    fn session(&self, thread_id: &str) -> Option<Rc<CodexSession>> {
        self.sessions.borrow().get(thread_id).cloned()
    }

    fn require_session(&self, thread_id: &str) -> Result<Rc<CodexSession>> {
        self.session(thread_id).ok_or_else(|| Error::new(format!("codex: no live session for thread {thread_id}")))
    }

    /// Lazy recovery: a crashed, OOM-killed or restarted session is indistinguishable from a fresh one, so a thread with no live session
    /// is not an error the host sees here: the host's ensure-session step starts one from the persisted cursor BEFORE calling, and a session
    /// that died mid-flight is reported rather than silently restarted without one.
    fn require_live_session(&self, thread_id: &str) -> Result<Rc<CodexSession>> {
        self.session(thread_id).filter(|session| session.is_live()).ok_or_else(|| {
            Error::new(format!("codex: thread {thread_id} has no live session; start one from the persisted cursor first"))
        })
    }

    /// A thread's live session for an app's request; never started here.
    fn app_session(&self, thread_id: &str) -> Result<Rc<CodexSession>> {
        self.session(thread_id).filter(|session| session.is_live()).ok_or_else(|| McpAppSessionUnavailableError::default().into())
    }

    async fn start(self: &Rc<Self>, input: StartSessionInput) -> Result<ProviderSession> {
        let context = &self.context;
        // One live session per thread: stop whatever the thread still holds before starting, so a resume cursor is never advanced by two
        // processes.
        if let Some(existing) = self.session(&input.thread_id) {
            self.track(existing.stop()).await;
            self.sessions.borrow_mut().shift_remove(&input.thread_id);
        }
        // boxes: a box thread's CLI is the box's, gated there (`box_launch.rs`).
        if input.box_.is_none() {
            self.assert_version_supported().await?;
        }

        // An Agent Profile thread runs in its prepared home, whatever home the launch names; a manifest that does not
        // read fails the start (`ProfileLaunchError`).
        let profile_section = load_profile_manifest::<CodexPreparedSection>(input.profile.as_ref()).await?;
        let profile_home = prepared_home(profile_section.as_ref(), input.profile.as_ref());
        let codex_home = profile_home.clone().or_else(|| resolve_codex_home(&input.home.path));
        // boxes: sync, then the box's codex, before any credential is issued.
        let box_launch = match &input.box_ {
            Some(box_) => Some(launch_codex_in_box(context, &input, box_, codex_home.as_deref()).await?),
            None => None,
        };
        // A fresh credential per `codex app-server` launch, in the child's env only (`session_tools.rs`); this issue
        // revokes the thread's previous one, and the session revokes this one when its child exits.
        let bin = match &box_launch {
            Some(launch) => launch.bin.clone(),
            None => self.require_bin().await?,
        };
        let tools = issue_session_tools_grant(
            context,
            &input.thread_id,
            &SessionToolsLaunch {
                agent: AgentAdapterId::Codex,
                home: launch_home_key(&input.home),
                project: input.project_path.clone().unwrap_or_else(|| input.cwd.clone()),
            },
        )
        .await?;
        let grant = tools.grant;
        let mut env = context.build_env(BuildEnvInput {
            thread_id: input.thread_id.clone(),
            home: home_at(&input.home, codex_home.as_deref()),
            project_path: None,
            extra_env: grant.as_ref().map(|grant| IndexMap::from([(CODEX_SESSION_TOOLS_TOKEN_ENV.to_owned(), Some(grant.token.clone()))])),
        })?;
        // What a step that fails before the session exists takes back.
        let abandon = async |error: Error| {
            if let Some(grant) = &grant {
                grant.revoke();
            }
            if let Some(launch) = &box_launch {
                launch.close().await;
            }
            error
        };
        let mut profile: Option<CodexProfileLaunch> = None;
        if let (Some(section), Some(profile_home)) = (&profile_section, &profile_home) {
            env.insert("CODEX_HOME".to_owned(), profile_home.clone());
            match codex_profile_launch(profile_home, section, env.get("HOME").map(String::as_str)).await {
                Ok(launch) => profile = Some(launch),
                Err(error) => return Err(abandon(error).await),
            }
        }
        // boxes: the box env, cwd, home and profile, and the session tools behind the bridge.
        let mut pieces = CodexBoxSessionPieces {
            env,
            env_unset: Vec::new(),
            cwd: input.cwd.clone(),
            codex_home: codex_home.clone(),
            profile,
            bridge: None,
        };
        if let Some(launch) = &box_launch {
            let boxed = codex_box_session_pieces(CodexBoxSessionPiecesInput {
                launch: launch.clone(),
                host_env: pieces.env,
                cwd: pieces.cwd,
                codex_home: pieces.codex_home,
                profile: pieces.profile,
                grant: grant.as_ref().map(|grant| CodexBoxGrant { url: grant.url.clone(), token: grant.token.clone() }),
            });
            pieces = match boxed.await {
                Ok(boxed) => boxed,
                Err(error) => return Err(abandon(error).await),
            };
        }
        let model = &input.model_selection.model;
        let auto_compact_at = input.auto_compact_limits.as_ref().and_then(|limits| limits.get(model)).copied();
        let session = CodexSession::new(CodexSessionOptions {
            // boxes: attachments are copied into the box and named by their box path.
            context: box_launch.as_ref().map_or_else(|| context.clone(), |launch| launch.adapter_context(context)),
            thread_id: input.thread_id.clone(),
            cwd: pieces.cwd,
            codex_home: pieces.codex_home,
            bin,
            env: pieces.env,
            profile: pieces.profile,
            box_: box_launch.clone().map(|launch| CodexBoxLaunch { launch, env_unset: pieces.env_unset, host_codex_home: codex_home }),
            // No grant: no tools, but the thread's MCP denials still apply.
            denied_mcp_servers: match &grant {
                Some(_) => Vec::new(),
                None => tools.prepared.as_ref().map(|prepared| prepared.deny.clone()).unwrap_or_default(),
            },
            session_tools: grant.as_ref().map(|grant| CodexSessionToolsGrant {
                launch: CodexSessionToolsLaunch {
                    url: grant.url.clone(),
                    instructions: grant.prepared.instructions.clone(),
                    deny: Some(grant.prepared.deny.clone()),
                    names: Some(grant.prepared.names.clone()),
                    bridge: pieces.bridge,
                    ..Default::default()
                },
                revoke: grant.revoke.clone(),
            }),
            runtime_mode: input.runtime_mode,
            auto_compact: auto_compact_at.map(|tokens| codex_auto_compact_config(tokens, self.context_windows.borrow().get(model))),
            model_selection: input.model_selection.clone(),
            resume_cursor: input.resume_cursor.clone(),
            require_resume: input.require_resume == Some(true),
            // The fold's goal, so only a real change is a row, and whether this start is an account switch that must carry
            // it.
            known_goal: input.known_goal.clone().flatten(),
            carry_goal: input.carry_goal == Some(true),
            emit: {
                let (context, events, thread_id) = (context.clone(), self.events.clone(), input.thread_id.clone());
                Rc::new(move |draft| events.push(stamp(&context, &thread_id, draft)))
            },
            app_context: {
                let (me, thread_id) = (self.me.clone(), input.thread_id.clone());
                Some(Rc::new(move || me.upgrade().and_then(|adapter| adapter.app_contexts.borrow().get(&thread_id).cloned()).unwrap_or_default()))
            },
            mcp_app_snapshots: Some(self.mcp_app_snapshots.clone()),
            on_closed: {
                let (me, launch) = (self.me.clone(), box_launch.clone());
                Rc::new(move |session| {
                    if let Some(adapter) = me.upgrade() {
                        adapter.sessions.borrow_mut().retain(|_, live| !Rc::ptr_eq(live, session));
                    }
                    // boxes: the session's bridge registrations go with it.
                    if let Some(launch) = &launch {
                        launch.close().detach();
                    }
                })
            },
        });
        self.sessions.borrow_mut().insert(input.thread_id.clone(), session.clone());
        match session.start().await {
            Ok(summary) => {
                // Refresh the per-cwd overlay off the session start, forked so it never delays the turn.
                if box_launch.is_none() {
                    self.get_snapshot(SnapshotOptions { cwd: Some(input.cwd), ..Default::default() }).detach();
                }
                Ok(summary)
            }
            Err(error) => {
                session.stop().await;
                if let Some(grant) = &grant {
                    grant.revoke();
                }
                self.sessions.borrow_mut().shift_remove(&input.thread_id);
                if let Some(launch) = &box_launch {
                    launch.close().await;
                }
                Err(error)
            }
        }
    }

    async fn fork(self: &Rc<Self>, input: ForkConversationInput) -> Result<ForkConversationResult> {
        let context = &self.context;
        if input.box_.is_none() {
            self.assert_version_supported().await?;
        }
        let live_cursor = self.session(&input.source_thread_id).and_then(|session| session.summary().resume_cursor);
        let source = codex_thread_id_of(live_cursor.as_ref()).or_else(|| codex_thread_id_of(Some(&input.source_resume_cursor)));
        let (Some(source_codex_thread_id), Some(last_turn_id)) = (source, input.cut.retained_turn_ids.last().cloned()) else {
            return Err(Error::new(CODEX_FORK_NO_THREAD));
        };
        // A profile child is forked in its prepared home, where it will run; the shared `sessions/` lets that home read
        // the source's rollout.
        let section = load_profile_manifest::<CodexPreparedSection>(input.profile.as_ref()).await?;
        let profile_home = prepared_home(section.as_ref(), input.profile.as_ref());
        let codex_home = profile_home.clone().or_else(|| resolve_codex_home(&input.home.path));
        let mut env = context.build_env(BuildEnvInput {
            thread_id: input.source_thread_id.clone(),
            home: home_at(&input.home, codex_home.as_deref()),
            project_path: None,
            extra_env: None,
        })?;
        if let Some(profile_home) = profile_home {
            env.insert("CODEX_HOME".to_owned(), profile_home);
        }
        let forked_id = match input.box_ {
            Some(box_) => {
                // boxes: the source's rollout lives in its box, so the short-lived app-server runs there.
                let launch = require_boxes(context.boxes.as_ref())?
                    .launch(BoxLaunchInput {
                        profile: input.profile,
                        sync: false,
                        signal: Some(context.signal.clone()),
                        ..BoxLaunchInput::new(input.thread_id, BoxLaunchAgent::Codex, box_, input.home, input.cwd.clone())
                    })
                    .await?;
                let mut box_env = launch.env(&env);
                if let Some(codex_home) = &codex_home {
                    box_env.env.insert("CODEX_HOME".to_owned(), launch.to_box(codex_home));
                }
                let forked = fork_codex_thread(ForkCodexThreadInput {
                    bin: launch.bin.clone(),
                    env: box_env.env,
                    cwd: launch.to_box(&input.cwd),
                    source_codex_thread_id,
                    last_turn_id,
                    logger: context.logger.clone(),
                    spawn: Some(launch.spawn_fn(&box_env.unset)),
                })
                .await;
                launch.close().await;
                forked?
            }
            None => {
                fork_codex_thread(ForkCodexThreadInput {
                    bin: self.require_bin().await?,
                    env,
                    cwd: input.cwd,
                    source_codex_thread_id,
                    last_turn_id,
                    logger: context.logger.clone(),
                    spawn: None,
                })
                .await?
            }
        };
        Ok(ForkConversationResult { resume_cursor: json!({ "threadId": forked_id }) })
    }
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> AgentAdapterId {
        AgentAdapterId::Codex
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(CODEX_ADAPTER_CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods { session_catalog: true, goal_command: true, project_history: true, fork_conversation: true, ..Default::default() }
    }

    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        self.run(|adapter| async move { adapter.start(input).await })
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        match self.require_live_session(&input.thread_id) {
            Ok(session) => session.send_turn(CodexSendTurnInput {
                input: input.input,
                attachments: input.attachments,
                model_selection: input.model_selection,
                interaction_mode: input.interaction_mode,
                continuation: input.continuation,
            }),
            Err(error) => rejected(error),
        }
    }
    /// The user's Stop (and the host's watchdog): an active goal is paused first, or Codex starts its next continuation the moment this turn
    /// settles.
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        match self.session(thread_id) {
            Some(session) => session.interrupt_turn(turn_id, CodexInterruptOptions { pause_goal: true }),
            None => Promise::resolved(Ok(())),
        }
    }
    /// A redirect declines as any decline does (`decline`, so the turn goes on): the approval reply takes no reason, and the host's steer that
    /// follows carries the user's message.
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, _options: ApprovalResponseOptions) -> Promise<Result<()>> {
        if let Some(session) = self.session(thread_id) {
            session.respond_to_approval(request_id, decision);
        }
        Promise::resolved(Ok(()))
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        if let Some(session) = self.session(thread_id) {
            session.respond_to_user_input(request_id, answers);
        }
        Promise::resolved(Ok(()))
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        self.require_session(thread_id).map_or_else(rejected, |session| session.compact())
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        Promise::resolved(Ok(self.session(thread_id).and_then(|session| session.catalog())))
    }
    /// A host-parsed `/goal …`. The session is required exactly as `send_turn` requires it: the host's ensure-session step
    /// runs first, and a thread with none is refused, never started here.
    fn goal_command(&self, thread_id: &str, command: HostGoalCommand, options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        self.require_live_session(thread_id).map_or_else(rejected, |session| session.goal_command(command, options))
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        self.require_session(thread_id).map_or_else(rejected, |session| session.read_thread())
    }
    /// The timeline for a resumed thread. Stamped here, as every other event is, so the ids and clock come from the one seam a
    /// test can make deterministic.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        Ok(project_codex_history(snapshot).into_iter().map(|draft| stamp(&self.context, &snapshot.thread_id, draft)).collect())
    }
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        self.app_contexts.borrow_mut().shift_remove(thread_id);
        self.require_session(thread_id).map_or_else(rejected, |session| session.rollback_thread(num_turns, target))
    }
    /// Thread lineage: `thread/fork` through the last kept turn, inclusive, on a short-lived app-server under the source's
    /// `CODEX_HOME` (`fork.rs`). A live source session is only read (its provider thread wins over the persisted cursor), never stopped.
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        self.run(|adapter| async move { adapter.fork(input).await })
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.sessions.borrow().values().map(|session| session.summary()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.sessions.borrow().get(thread_id).is_some_and(|session| session.is_live())
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        let session = self.sessions.borrow_mut().shift_remove(thread_id);
        let Some(session) = session else { return Promise::resolved(Ok(())) };
        let stopped = self.track(session.stop());
        rt::spawn(async move {
            stopped.await;
            Ok(())
        })
    }
    /// Stop every session, wait for EVERY stop in flight (this call's, an earlier call's, a restart's) and only then end the stream, so no row a
    /// stop writes is pushed at a closed queue.
    fn stop_all(&self) -> Promise<Result<()>> {
        let live = self.sessions.take();
        for session in live.into_values() {
            self.track(session.stop()).detach();
        }
        let stopping: Vec<Promise<()>> = self.stopping.borrow().values().cloned().collect();
        let events = self.events.clone();
        rt::spawn(async move {
            promise::all_settled(stopping).await;
            events.close();
            Ok(())
        })
    }
    /// `home` is the account the snapshot describes; without it the probe reads the host's own login.
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        self.run(|adapter| adapter.get_snapshot(SnapshotOptions { cwd: input.cwd, home: input.home, force: true }))
    }
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_codex_snapshot(checked_at)
    }
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        self.me.upgrade().map(|adapter| adapter as Rc<dyn AdapterMcpApps>)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}

/// An app's requests go to the thread's live session, which is never started here.
impl AdapterMcpApps for CodexAdapter {
    fn model_context(&self) -> bool {
        true
    }
    fn list_tools(&self, thread_id: &str, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        self.app_session(thread_id).map_or_else(rejected, |session| session.mcp_list_tools(server))
    }
    fn call_tool(&self, thread_id: &str, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        self.app_session(thread_id).map_or_else(rejected, |session| session.mcp_call_tool(input))
    }
    fn read_resource(&self, thread_id: &str, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        self.app_session(thread_id).map_or_else(rejected, |session| session.mcp_read_resource(input))
    }
    fn set_model_context(&self, thread_id: &str, key: &str, context: Option<McpAppModelContext>) {
        let mut threads = self.app_contexts.borrow_mut();
        let entries = threads.entry(thread_id.to_owned()).or_default();
        entries.shift_remove(key);
        if let Some(context) = context.filter(|context| !str16::trim(&context.text).is_empty()) {
            // Named by its server and tool, so the agent knows which app said it.
            entries.insert(key.to_owned(), format!("MCP app {}/{} ({key}):\n{}", context.server, context.tool, context.text));
            // Bounded: the newest apps of a thread win.
            while entries.len() > MAX_APP_CONTEXTS_PER_THREAD {
                entries.shift_remove_index(0);
            }
        }
        if entries.is_empty() {
            threads.shift_remove(thread_id);
        }
    }
}

/// The prepared home of an Agent Profile thread, `None` for a Global one.
fn prepared_home(section: Option<&CodexPreparedSection>, profile: Option<&HostThreadProfile>) -> Option<String> {
    section.and(profile).map(|profile| profile.prepared_dir.clone())
}

/// `home`, at `codex_home` when there is one.
fn home_at(home: &AccountHome, codex_home: Option<&str>) -> AccountHome {
    AccountHome { path: codex_home.unwrap_or(&home.path).to_owned(), ..home.clone() }
}

/// `CODEX_HOME` is **tilde-expanded here**: spawning does not shell-expand env values, so `CODEX_HOME=~/.codex_work` reaches codex
/// verbatim and it errors that the path does not exist.
fn resolve_codex_home(home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    if home == "~" {
        return Some(os::homedir());
    }
    if let Some(rest) = home.strip_prefix("~/") {
        return Some(path::join(&[&os::homedir(), rest]));
    }
    path::is_absolute(home).then(|| home.to_owned())
}

/// The host's own login: `~/.codex`.
fn probe_home() -> AccountHome {
    AccountHome { kind: AccountHomeKind::System, account_id: None, path: path::join(&[&os::homedir(), ".codex"]) }
}

/// An installed CLI whose probe ended before it answered: its version was never read.
fn probe_failed(snapshot: &ProviderSnapshot) -> bool {
    snapshot.installed && snapshot.status == ProviderSnapshotStatus::Error
}

/// A probe that comes back empty NEVER blanks a non-empty cached list, a failed one keeps the version the last good one read, and at most 16
/// cwds are retained per provider, oldest evicted.
fn merge_snapshot(previous: Option<&ProviderSnapshot>, mut next: ProviderSnapshot, probed_cwds: &mut Vec<String>) -> ProviderSnapshot {
    let mut overlays: IndexMap<String, WorkspaceSnapshot> = IndexMap::new();
    if let Some(previous) = previous {
        if probe_failed(&next) {
            next.version = previous.version.clone();
        }
        if next.models.is_empty() {
            next.models = previous.models.clone();
        }
        if next.slash_commands.is_empty() {
            next.slash_commands = previous.slash_commands.clone();
        }
        if next.skills.is_empty() {
            next.skills = previous.skills.clone();
        }
        overlays.extend(previous.workspace_snapshots.iter().flatten().map(|entry| (entry.cwd.clone(), entry.clone())));
    }
    for mut entry in next.workspace_snapshots.iter().flatten().cloned() {
        if let Some(existing) = overlays.get(&entry.cwd) {
            if entry.skills.is_empty() {
                entry.skills = existing.skills.clone();
            }
            if entry.slash_commands.is_empty() {
                entry.slash_commands = existing.slash_commands.clone();
            }
        }
        probed_cwds.retain(|cwd| *cwd != entry.cwd);
        probed_cwds.push(entry.cwd.clone());
        overlays.insert(entry.cwd.clone(), entry);
    }
    while probed_cwds.len() > MAX_WORKSPACE_SNAPSHOTS {
        overlays.shift_remove(&probed_cwds.remove(0));
    }
    if !overlays.is_empty() {
        if next.workspace_snapshots.is_none() {
            next.origin = next.origin.then("workspaceSnapshots");
        }
        next.workspace_snapshots = Some(overlays.into_values().collect());
    }
    next
}
