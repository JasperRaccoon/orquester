//! Port of apps/daemon/src/agent-host/adapters/claude/index.ts
//!
//! Agent host: the Claude adapter (spec §4.5 Claude).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` and `apps/server/src/provider/Layers/ClaudeProvider.ts`,
//! corrected against the traffic captured from the CLI installed on this host (`apps/daemon/test/fixtures/claude/README.md`).
//!
//! The SDK's `query()` drives one CLI per thread with a streaming input kept open across turns; `path_to_claude_code_executable` is always the
//! registry-resolved `claude`, never the SDK's bundled copy (§10); env is `CLAUDE_CONFIG_DIR` only, because relocating `HOME` also relocates
//! the keychain lookup and the CLI then reports "Not logged in" (§4.5).
pub mod project_history;

/// §3.2 layer one: the pending seed the snapshot registry reads at construction.
pub use orq_adapter_claude_4::agent_host::adapters::claude::probe::pending_claude_snapshot;
pub use orq_adapter_claude_4::agent_host::adapters::claude::probe::{CLAUDE_CAPABILITIES, CLAUDE_REF_IDS};

use self::project_history::{ProjectHistoryDeps, project_claude_history};
use indexmap::IndexMap;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::ClaudeScopedLimitNames;
use orq_adapter_claude_2::agent_host::adapters::claude::models::{
    FALLBACK_CLAUDE_MODELS, claude_version_gate_message, meets_minimum_claude_version,
};
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{ClaudeProfileLaunchWhere, load_claude_profile_launch};
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::{
    ClaudeResumeCursor, claude_turn_boundaries_from_cursor, read_claude_resume_cursor,
};
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::{claude_config_dir, claude_json_path};
use orq_adapter_claude_4::agent_host::adapters::claude::deps::{ClaudeAdapterDeps, default_claude_adapter_deps};
use orq_adapter_claude_4::agent_host::adapters::claude::fork::{
    CLAUDE_FORK_EMPTY_HISTORY, ClaudeForkRequest, ForkClaudeConversationInput, claude_rewind_cursor, fork_claude_at_turn, fork_claude_conversation,
};
use orq_adapter_claude_4::agent_host::adapters::claude::history::{ClaudeHistoryReader, ClaudeHistoryReaderOptions, create_claude_history_reader};
use orq_adapter_claude_4::agent_host::adapters::claude::probe::{
    BuildClaudeSnapshotInput, BuildClaudeWorkspaceSnapshotInput, CLAUDE_PROBE_CACHE_MS, ProbeClaudeCapabilitiesInput, ProbeClaudeVersionInput,
    build_claude_snapshot, build_claude_workspace_snapshot, merge_workspace_snapshot, probe_claude_capabilities, probe_claude_version,
};
use orq_adapter_claude_5::agent_host::adapters::claude::async_queue::AsyncEventQueue;
use orq_adapter_claude_5::agent_host::adapters::claude::box_launch::{PrepareClaudeBoxSessionInput, prepare_claude_box_session};
use orq_adapter_claude_5::agent_host::adapters::claude::session::{ClaudeSendTurnInput, ClaudeSession, ClaudeSessionOptions};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMethods, AgentAdapter, ApprovalResponseOptions, BuildEnvInput, ForkConversationInput, ForkConversationResult,
    RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput, SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions,
    UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderModel, ProviderSession, ProviderSnapshot,
    RuntimeEvent, SlashCommand, ThreadSnapshot, WorkspaceSnapshot,
};
use rt::{Env, Error, Promise, Result, json, os, promise, str16};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The registry id whose `bin` the SDK is pointed at.
const DEFAULT_REF_ID: &str = "claude";

/// What a thread's session was last started with, and the cursor a recovery resumes from. Holds the start's whole input: no `Debug`.
#[derive(Clone)]
struct StartRecord {
    input: StartSessionInput,
    cursor: Option<ClaudeResumeCursor>,
}

/// The last snapshot a probe built, under the probe key it was built for.
struct CachedSnapshot {
    snapshot: ProviderSnapshot,
    /// `binaryPath\0configDir\0cwd`.
    key: String,
    /// Epoch ms.
    at_ms: i64,
}

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the queue or the
/// context is called.
struct ClaudeAdapter {
    me: Weak<ClaudeAdapter>,
    context: AdapterContext,
    deps: ClaudeAdapterDeps,
    events: Rc<AsyncEventQueue<RuntimeEvent>>,
    /// By thread id. A session leaves the map when it reports itself closed, unless a later one of the thread took its place.
    sessions: RefCell<IndexMap<String, Rc<ClaudeSession>>>,
    /// By thread id; kept past the session's end, for the lazy recovery (§4.1).
    starts: RefCell<IndexMap<String, StartRecord>>,
    cached: RefCell<Option<CachedSnapshot>>,
    /// Keyed by the probe key, not a single slot: a Settings-wide probe and a per-project probe issued together must not hand one caller the
    /// other's snapshot, which silently dropped the §4.6.4 per-cwd overlay for that call.
    in_flight: RefCell<IndexMap<String, Promise<Result<ProviderSnapshot>>>>,
    scoped_limit_names: RefCell<ClaudeScopedLimitNames>,
    workspace_snapshots: RefCell<Vec<WorkspaceSnapshot>>,
    /// A session saw its usage limits change: the cached snapshot is no longer fresh.
    usage_stale: Cell<bool>,
}

/// The Claude adapter over `context`, an `AdapterFactory`: [`create_claude_adapter_with`] production's deps.
pub async fn create_claude_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    create_claude_adapter_with(context, default_claude_adapter_deps()).await
}

/// The tested seam. Production calls [`create_claude_adapter`]; the lifecycle tests inject a scripted `query` and a fake `spawn` so the real
/// adapter runs against a peer that speaks the same surface (§9). Starts nothing and never fails; a host abort stops every session and then
/// ends the event stream.
pub async fn create_claude_adapter_with(context: AdapterContext, deps: ClaudeAdapterDeps) -> Result<Rc<dyn AgentAdapter>> {
    let adapter = Rc::new_cyclic(|me: &Weak<ClaudeAdapter>| ClaudeAdapter {
        me: me.clone(),
        context,
        deps,
        events: Rc::new(AsyncEventQueue::new()),
        sessions: RefCell::default(),
        starts: RefCell::default(),
        cached: RefCell::default(),
        in_flight: RefCell::default(),
        scoped_limit_names: RefCell::default(),
        workspace_snapshots: RefCell::default(),
        usage_stale: Cell::new(false),
    });
    if adapter.context.signal.aborted() {
        // An `abort` listener added to an ALREADY aborted signal never fires, so a host shutting down during adapter acquisition would leave
        // every session running and the ingestion iterator hanging on a queue nobody closes.
        adapter.on_host_abort();
    } else {
        let me = adapter.me.clone();
        adapter.context.signal.on_abort(move |_| {
            if let Some(adapter) = me.upgrade() {
                adapter.on_host_abort();
            }
        });
    }
    Ok(adapter)
}

fn rejected<T: Clone + 'static>(error: Error) -> Promise<Result<T>> {
    Promise::resolved(Err(error))
}

/// A wait that cannot fail, as the interface's promise.
fn done(work: Promise<()>) -> Promise<Result<()>> {
    rt::spawn(async move {
        work.await;
        Ok(())
    })
}

/// A cursor as the contract's opaque value.
fn cursor_value(cursor: &ClaudeResumeCursor) -> Value {
    json::to_value(cursor)
}

fn millis_now(context: &AdapterContext) -> i64 {
    context.clock.now().get_time() as i64
}

impl ClaudeAdapter {
    /// Runs `work` on the adapter: started before this returns, and to its end whether or not it is awaited.
    fn run<T, F>(&self, work: impl FnOnce(Rc<Self>) -> F) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        match self.me.upgrade() {
            Some(adapter) => rt::spawn(work(adapter)),
            None => rejected(Error::new("claude: the adapter is gone")),
        }
    }

    fn session(&self, thread_id: &str) -> Option<Rc<ClaudeSession>> {
        self.sessions.borrow().get(thread_id).cloned()
    }

    fn require_session(&self, thread_id: &str) -> Result<Rc<ClaudeSession>> {
        self.session(thread_id).ok_or_else(|| Error::new(format!("No live Claude session for thread {thread_id}.")))
    }

    fn require_start(&self, thread_id: &str) -> Result<StartRecord> {
        let start = self.starts.borrow().get(thread_id).cloned();
        start.ok_or_else(|| Error::new(format!("No Claude session has been started for thread {thread_id}.")))
    }

    /// Stop every session, then end the event stream, whether or not the stops succeeded.
    fn on_host_abort(&self) {
        let (stopped, events, logger) = (self.stop_all(), self.events.clone(), self.context.logger.clone());
        rt::spawn(async move {
            if let Err(error) = stopped.await {
                logger.error("claude: failed to stop sessions on host shutdown", Some((&error).into()));
            }
            events.close();
        })
        .detach();
    }

    /// The probe's environment. With no `home` it runs under the **host's** own identity (it never authenticates and never opens a session,
    /// §4.1), but when the caller names the thread's account home, `auth`, the subscription label and the usage windows describe the identity
    /// the thread actually runs under rather than the daemon user's login. The 5-minute cache is keyed on the resulting config dir exactly as
    /// §4.5 prescribes.
    fn probe_env(&self, home: Option<AccountHome>) -> Result<Env> {
        self.thread_env("agent-chat-probe", home.unwrap_or(AccountHome { kind: AccountHomeKind::System, path: String::new(), account_id: None }))
    }

    fn thread_env(&self, thread_id: &str, home: AccountHome) -> Result<Env> {
        self.context.build_env(BuildEnvInput { thread_id: thread_id.to_owned(), home, project_path: None, extra_env: None })
    }

    async fn refresh(self: &Rc<Self>, input: RefreshSnapshotInput) -> Result<ProviderSnapshot> {
        let cwd = input.cwd;
        let binary_path = self.context.resolve_bin(DEFAULT_REF_ID).await?;
        let env = self.probe_env(input.home)?;
        let config_dir = claude_config_dir(&env);
        let key = format!("{}\0{config_dir}\0{}", binary_path.as_deref().unwrap_or_default(), cwd.as_deref().unwrap_or_default());
        let of_key = |cached: &&CachedSnapshot| cached.key == key && !self.usage_stale.get();
        let cached = self.cached.borrow().as_ref().filter(of_key).map(|cached| (cached.snapshot.clone(), cached.at_ms));
        if let Some((snapshot, at_ms)) = cached
            && millis_now(&self.context) - at_ms < CLAUDE_PROBE_CACHE_MS
        {
            return Ok(self.with_workspaces(snapshot));
        }
        // Refreshes are serialised per key: two clients opening Settings must not run two probes (§3.2).
        let pending = self.in_flight.borrow().get(&key).cloned();
        if let Some(pending) = pending {
            return pending.await;
        }
        // Without a binary and a cwd TS's run never waits, so it leaves the map before it was entered there, and its answer then stays: a missing
        // CLI is probed once, until the key's binary changes. Any other run leaves the map when it ends.
        let stays = binary_path.is_none() && cwd.is_none();
        let (adapter, probe_key) = (self.clone(), key.clone());
        let run = rt::spawn(async move {
            let built = adapter.probe(binary_path, env, config_dir, cwd, probe_key.clone()).await;
            adapter.in_flight.borrow_mut().shift_remove(&probe_key);
            built
        });
        if stays || !run.is_settled() {
            self.in_flight.borrow_mut().insert(key, run.clone());
        }
        run.await
    }

    /// One probe, and what it changes: the cached snapshot, the sessions' limit names and the cwd's overlay.
    async fn probe(&self, binary_path: Option<String>, env: Env, config_dir: String, cwd: Option<String>, key: String) -> Result<ProviderSnapshot> {
        let mut version = None;
        let mut probe = None;
        if let Some(executable_path) = &binary_path {
            version = probe_claude_version(ProbeClaudeVersionInput {
                spawn: self.deps.spawn.clone(),
                executable_path: executable_path.clone(),
                env: env.clone(),
                cwd: cwd.clone().unwrap_or_else(os::homedir),
            })
            .await?;
            if meets_minimum_claude_version(version.as_deref()) {
                probe = probe_claude_capabilities(ProbeClaudeCapabilitiesInput {
                    query: self.deps.query.clone(),
                    executable_path: executable_path.clone(),
                    env: env.clone(),
                    cwd: cwd.clone(),
                    on_stderr: None,
                })
                .await;
            }
        }
        let built = build_claude_snapshot(BuildClaudeSnapshotInput {
            checked_at: self.context.clock.now_iso(),
            binary_path,
            version,
            probe,
            cwd: cwd.clone(),
            config_dir: Some(config_dir.clone()),
            workspace_snapshots: None,
        })?;
        self.scoped_limit_names.replace(built.scoped_limit_names.clone());
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        for session in sessions {
            session.normalizer.set_scoped_limit_names(built.scoped_limit_names.clone());
        }
        if let Some(cwd) = cwd {
            let (checked_at, commands) = (built.snapshot.checked_at.clone(), built.snapshot.slash_commands.clone());
            self.merge_workspace(cwd, config_dir, &env, checked_at, commands).await;
        }
        self.cached.replace(Some(CachedSnapshot { snapshot: built.snapshot.clone(), key, at_ms: millis_now(&self.context) }));
        self.usage_stale.set(false);
        Ok(self.with_workspaces(built.snapshot))
    }

    /// Scan `cwd`'s skills and commands and put them in the overlays, over the overlays as they were when the scan began.
    async fn merge_workspace(&self, cwd: String, config_dir: String, env: &Env, checked_at: String, slash_commands: Vec<SlashCommand>) {
        let existing = self.workspace_snapshots.borrow().clone();
        let next = build_claude_workspace_snapshot(BuildClaudeWorkspaceSnapshotInput {
            cwd,
            config_dir,
            plugin_cache_dir: env.get("CLAUDE_CODE_PLUGIN_CACHE_DIR").cloned(),
            checked_at,
            slash_commands: Some(slash_commands),
        })
        .await;
        self.workspace_snapshots.replace(merge_workspace_snapshot(&existing, next));
    }

    fn with_workspaces(&self, base: ProviderSnapshot) -> ProviderSnapshot {
        let overlays = self.workspace_snapshots.borrow();
        if overlays.is_empty() {
            return base;
        }
        ProviderSnapshot { workspace_snapshots: Some(overlays.clone()), origin: base.origin.then("workspaceSnapshots"), ..base }
    }

    fn models(&self) -> Vec<ProviderModel> {
        self.cached.borrow().as_ref().map_or_else(|| FALLBACK_CLAUDE_MODELS.clone(), |cached| cached.snapshot.models.clone())
    }

    async fn ensure_version_gate(&self) -> Result<String> {
        let Some(binary_path) = self.context.resolve_bin(DEFAULT_REF_ID).await? else {
            return Err(Error::new("The claude CLI is not installed or could not be resolved. Install it from Settings → Agents."));
        };
        let current = self.cached.borrow().as_ref().and_then(|cached| cached.snapshot.version.clone());
        if current.is_some() && meets_minimum_claude_version(current.as_deref()) {
            return Ok(binary_path);
        }
        let version = probe_claude_version(ProbeClaudeVersionInput {
            spawn: self.deps.spawn.clone(),
            executable_path: binary_path.clone(),
            env: self.probe_env(None)?,
            cwd: os::homedir(),
        })
        .await?;
        // A version gate refuses rather than degrades (§10): an out-of-range CLI is never started and told to fail on the first unrecognised frame.
        if !meets_minimum_claude_version(version.as_deref()) {
            return Err(Error::new(claude_version_gate_message(version.as_deref())));
        }
        Ok(binary_path)
    }

    async fn start(self: &Rc<Self>, input: StartSessionInput) -> Result<ProviderSession> {
        let context = &self.context;
        let thread_id = input.thread_id.clone();
        if let Some(existing) = self.session(&thread_id) {
            // One live session per thread: a resume cursor must never be advanced by two processes (§3.1).
            existing.stop(Some("Replaced by a new session for this thread.")).await;
        }

        // boxes: a box thread's CLI is the box's, gated in the box (`box_launch.rs`).
        let executable_path = match &input.box_ {
            Some(_) => None,
            None => Some(self.ensure_version_gate().await?),
        };
        // The host attaches the launcher's extra env (the daemon-composed `launchEnv`); the adapter passes it through untouched (§4.5).
        let env = self.thread_env(&thread_id, input.home.clone())?;
        let cursor = read_claude_resume_cursor(input.resume_cursor.as_ref(), Some(&thread_id));
        if input.require_resume == Some(true) && cursor.is_none() {
            return Err(Error::new("Cannot rewind without a saved Claude conversation."));
        }

        // An Agent Profile thread launches from its prepared directory; one that cannot be read fails the start here, never a Global launch (spec
        // 2026-10-18 §2).
        let profile_where = ClaudeProfileLaunchWhere {
            config_dir: claude_config_dir(&env),
            claude_json: claude_json_path(&env),
            home: env.get("HOME").cloned().unwrap_or_else(os::homedir),
            project_fs: None,
        };
        let (box_, profile_launch) = match &input.box_ {
            None => (None, load_claude_profile_launch(input.profile.as_ref(), &input.cwd, &profile_where).await?),
            // boxes (spec 2026-10-19 §8.5): sync, the box's CLI, a brokered token, bridged MCP servers. A box project's files are in its box, so
            // its profile launch is loaded once the box launch is up, reading the project through the box (`box_launch.rs`).
            Some(target) => {
                let (profile, cwd) = (input.profile.clone(), input.cwd.clone());
                let prepared = prepare_claude_box_session(PrepareClaudeBoxSessionInput {
                    context: context.clone(),
                    start: input.clone(),
                    box_: target.clone(),
                    host_env: env.clone(),
                    resume_session_id: cursor.as_ref().map(|cursor| cursor.resume.clone()),
                    load_profile_launch: Rc::new(move |project| {
                        let (profile, cwd) = (profile.clone(), cwd.clone());
                        let place = ClaudeProfileLaunchWhere { project_fs: Some(project.project_fs), home: project.home, ..profile_where.clone() };
                        Box::pin(async move { load_claude_profile_launch(profile.as_ref(), &cwd, &place).await })
                    }),
                })
                .await?;
                let profile_launch = prepared.profile_launch.clone();
                (Some(prepared), profile_launch)
            }
        };

        if self.cached.borrow().is_none() {
            // A first session should not wait on a full probe, but it must not run with an empty model catalogue either; the probe is cheap and
            // cached.
            let _ = self.refresh(RefreshSnapshotInput { cwd: Some(input.cwd.clone()), home: Some(input.home.clone()), background: None }).await;
        }

        let box_launch = box_.as_ref().map(|prepared| prepared.launch.clone());
        let session = ClaudeSession::new(ClaudeSessionOptions {
            // boxes: attachments are copied into the box and named by their box path.
            context: box_launch.as_ref().map_or_else(|| context.clone(), |launch| launch.adapter_context(context)),
            deps: self.deps.clone(),
            thread_id: thread_id.clone(),
            cwd: input.cwd.clone(),
            home: input.home.clone(),
            runtime_mode: input.runtime_mode,
            model_selection: input.model_selection.clone(),
            models: self.models(),
            executable_path: box_.as_ref().map(|prepared| prepared.executable_path.clone()).or(executable_path).unwrap_or_default(),
            env,
            box_,
            resume_cursor: cursor.clone(),
            known_goal: input.known_goal.clone().flatten(),
            auto_compact_limits: input.auto_compact_limits.clone(),
            prefetch_history: input.prefetch_history == Some(true),
            profile_launch,
            scoped_limit_names: self.scoped_limit_names.borrow().clone(),
            emit: {
                let events = self.events.clone();
                Rc::new(move |batch| events.push_all(batch))
            },
            on_closed: {
                let me = self.me.clone();
                Rc::new(move |closed| {
                    if let Some(adapter) = me.upgrade() {
                        adapter.on_session_closed(closed);
                    }
                })
            },
            on_usage_limits_stale: {
                let me = self.me.clone();
                Some(Rc::new(move || {
                    if let Some(adapter) = me.upgrade() {
                        adapter.usage_stale.set(true);
                    }
                }))
            },
        });
        self.sessions.borrow_mut().insert(thread_id.clone(), session.clone());
        self.starts.borrow_mut().insert(thread_id.clone(), StartRecord { input: input.clone(), cursor: cursor.clone() });

        match session.start().await {
            Ok(record) => {
                let (cwd, home) = (input.cwd.clone(), input.home.clone());
                let cursor = session.current_cursor().or(cursor);
                self.starts.borrow_mut().insert(thread_id, StartRecord { input, cursor });
                // The per-cwd skills overlay is refreshed off the session start, forked so it never delays the turn (§4.6.4), under the thread's
                // own home so the user-scope skills are that account's.
                self.refresh_workspace(cwd, home);
                Ok(record)
            }
            Err(error) => {
                self.sessions.borrow_mut().shift_remove(&thread_id);
                // boxes: a start that failed early releases its bridge registrations (idempotent).
                if let Some(launch) = box_launch {
                    launch.close().await;
                }
                Err(error)
            }
        }
    }

    /// §4.1 "cursor per turn", plus Claude's own refresh on every assistant message: the cursor a lazy recovery resumes from is the one the dying
    /// session last held, not the one `send_turn` happened to return. The same for the goal: the thread now shows the last goal the dying
    /// session reported, not the one the host passed when it started, and that is what the next session must compare against (goals §6).
    ///
    /// Only the thread's CURRENT session writes its record: a session that was already replaced has nothing left to say about the next start, and
    /// its late write once overwrote the new session's.
    fn on_session_closed(&self, closed: &Rc<ClaudeSession>) {
        if !self.session(&closed.thread_id).is_some_and(|current| Rc::ptr_eq(&current, closed)) {
            return;
        }
        let latest = closed.current_cursor();
        let goal = closed.tracked_goal();
        if let Some(start) = self.starts.borrow_mut().get_mut(&closed.thread_id) {
            start.input.known_goal = Some(goal);
            if latest.is_some() {
                start.cursor = latest;
            }
        }
        self.sessions.borrow_mut().shift_remove(&closed.thread_id);
    }

    fn refresh_workspace(self: &Rc<Self>, cwd: String, home: AccountHome) {
        let adapter = self.clone();
        rt::spawn(async move {
            // Best effort: a failed scan keeps the previous overlay.
            let Ok(env) = adapter.probe_env(Some(home)) else { return };
            // The machine list rides along, or the client's `overlay.slashCommands ?? provider.slashCommands` resolves to an EMPTY array and the
            // tab has no provider commands at all.
            let commands = adapter.cached.borrow().as_ref().map(|cached| cached.snapshot.slash_commands.clone()).unwrap_or_default();
            adapter.merge_workspace(cwd, claude_config_dir(&env), &env, adapter.context.clock.now_iso(), commands).await;
        })
        .detach();
    }

    /// §4.1 lazy recovery: a crashed session is indistinguishable from a fresh one.
    async fn ensure_session(self: &Rc<Self>, thread_id: &str) -> Result<Rc<ClaudeSession>> {
        if let Some(live) = self.session(thread_id) {
            if live.is_alive() {
                return Ok(live);
            }
            // Dead, or still dying: its teardown (goal reads settling, `session.exited`, `on_closed` writing the record this recovery resumes from)
            // must be OVER before the next session starts. Started in that gap, the new session's events preceded the old `session.exited`.
            live.until_closed().await;
            if let Some(next) = self.session(thread_id).filter(|next| next.is_alive()) {
                return Ok(next);
            }
        }
        let start = self.require_start(thread_id)?;
        let resume_cursor = start.cursor.as_ref().map(cursor_value).or(start.input.resume_cursor);
        self.start(StartSessionInput { resume_cursor, ..start.input }).await?;
        self.session(thread_id).ok_or_else(|| Error::new(format!("Could not recover the Claude session for thread {thread_id}.")))
    }

    async fn send(self: &Rc<Self>, input: SendTurnInput) -> Result<SendTurnResult> {
        if input.continuation == Some(true) && str16::trim(&input.input).is_empty() && input.attachments.is_empty() {
            // Promptless continuation is validated, not assumed (§4.1): Claude does not declare `promptless_turn_continuation`.
            return Err(Error::new("Claude cannot continue a turn without a prompt. Send the continuation text with the turn."));
        }
        let session = self.ensure_session(&input.thread_id).await?;
        // boxes (spec 2026-10-19 §7): a box CLI's login file is rewritten before it runs short; the running CLI re-reads it on its next request, so
        // no restart is needed.
        if let Some(launch) = session.box_launch() {
            launch.refresh_credentials().await?;
        }
        let sent = session
            .send_turn(ClaudeSendTurnInput {
                text: input.input,
                attachments: input.attachments,
                model_selection: input.model_selection,
                interaction_mode: input.interaction_mode,
            })
            .await?;
        let resume_cursor = sent.resume_cursor.as_ref().map(cursor_value);
        if sent.resume_cursor.is_some()
            && let Some(start) = self.starts.borrow_mut().get_mut(&input.thread_id)
        {
            start.cursor = sent.resume_cursor;
        }
        Ok(SendTurnResult { turn_id: sent.turn_id, resume_cursor })
    }

    fn history_for(&self, thread_id: &str, home: AccountHome, cwd: &str) -> Result<Rc<dyn ClaudeHistoryReader>> {
        Ok(create_claude_history_reader(ClaudeHistoryReaderOptions {
            env: self.thread_env(thread_id, home)?,
            cwd: cwd.to_owned(),
            host_config_dir: self.deps.host_config_dir.clone(),
            spawn: Some(self.deps.spawn.clone()),
            node_path: Some(self.deps.node_path.clone()),
        }))
    }

    async fn start_rewound(self: &Rc<Self>, input: StartSessionInput, target: RollbackTarget) -> Result<ProviderSession> {
        let thread_id = &input.thread_id;
        let Some(cursor) = read_claude_resume_cursor(input.resume_cursor.as_ref(), Some(thread_id)) else {
            return Err(Error::new(CLAUDE_FORK_EMPTY_HISTORY));
        };
        let history = self.history_for(thread_id, input.home.clone(), &input.cwd)?;
        let boundaries = claude_turn_boundaries_from_cursor(Some(&cursor));
        let request = ClaudeForkRequest {
            session_id: cursor.resume,
            cwd: input.cwd.clone(),
            resume_session_at: cursor.resume_session_at,
            boundaries,
            first_removed_turn_id: Some(target.first_removed_turn_id),
            preserved_uuids: None,
        };
        let fork = fork_claude_at_turn(&*history, &request).await?;
        let resume_cursor = claude_rewind_cursor(thread_id, &fork).as_ref().map(cursor_value);
        let require_resume = Some(fork.session_id.is_some());
        self.start(StartSessionInput { require_resume, resume_cursor, prefetch_history: Some(false), ..input }).await
    }

    async fn rollback(self: &Rc<Self>, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Result<ProviderSession> {
        if num_turns < 1 {
            return Err(Error::new("numTurns must be an integer >= 1."));
        }
        let session = self.ensure_session(thread_id).await?;
        let start = self.require_start(thread_id)?;
        // Phase 1: everything that can refuse runs BEFORE anything is torn down or written (§5.5 step 2). A misaligned fork is a hard error here.
        // With a `target` the cut is its turn id, never the count (`plan_claude_rollback_by_id`).
        let plan = session.plan_rollback(num_turns, target).await?;

        session.stop(Some("Rewinding the conversation.")).await;
        // A rewind never touches the thread's goal (goals §4.4), so the forked session compares the transcript it resumes with the goal the stopped
        // one last reported: a cut before the `/goal` ends it (§6.1.5).
        self.start(StartSessionInput {
            known_goal: Some(session.tracked_goal()),
            require_resume: Some(plan.cursor.is_some()),
            resume_cursor: plan.cursor.as_ref().map(cursor_value),
            prefetch_history: Some(false),
            ..start.input
        })
        .await?;
        let Some(next) = self.session(thread_id) else {
            return Err(Error::new("The Claude session could not be restarted after the rewind."));
        };
        next.seed_turns(&plan.retained_turns);
        Ok(next.session())
    }

    async fn fork(&self, input: ForkConversationInput) -> Result<ForkConversationResult> {
        let live = self.session(&input.source_thread_id).filter(|session| session.is_alive());
        let cursor = live
            .as_ref()
            .and_then(|session| session.current_cursor())
            .or_else(|| read_claude_resume_cursor(Some(&input.source_resume_cursor), Some(&input.source_thread_id)));
        let Some(cursor) = cursor else { return Err(Error::new(CLAUDE_FORK_EMPTY_HISTORY)) };
        let history = self.history_for(&input.source_thread_id, input.home, &input.cwd)?;
        let preserved_uuids = live.and_then(|session| session.normalizer.preserved_message_uuids());
        let child = fork_claude_conversation(ForkClaudeConversationInput {
            history: &*history,
            cursor: &cursor,
            thread_id: &input.thread_id,
            cwd: &input.cwd,
            first_removed_turn_id: input.cut.first_removed_turn_id.as_deref(),
            preserved_uuids: preserved_uuids.as_deref(),
        })
        .await?;
        Ok(ForkConversationResult { resume_cursor: cursor_value(&child) })
    }
}

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> AgentAdapterId {
        AgentAdapterId::Claude
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(CLAUDE_CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods {
            start_rewound_session: true,
            background_tasks: true,
            stop_task: true,
            session_catalog: true,
            project_history: true,
            fork_conversation: true,
            ..Default::default()
        }
    }

    /// One live session per thread: a resume cursor must never be advanced by two processes (§3.1), so a live one is stopped first.
    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        self.run(|adapter| async move { adapter.start(input).await })
    }
    fn start_rewound_session(&self, input: StartSessionInput, target: RollbackTarget) -> Promise<Result<ProviderSession>> {
        self.run(|adapter| async move { adapter.start_rewound(input, target).await })
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        self.run(|adapter| async move { adapter.send(input).await })
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let Some(session) = self.session(thread_id) else { return Promise::resolved(Ok(())) };
        done(session.interrupt_turn(turn_id))
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        Promise::resolved(self.require_session(thread_id).and_then(|session| session.respond_to_approval(request_id, decision, options)))
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        Promise::resolved(self.require_session(thread_id).and_then(|session| session.respond_to_user_input(request_id, answers)))
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        let thread_id = thread_id.to_owned();
        self.run(|adapter| async move { adapter.ensure_session(&thread_id).await?.compact().await })
    }
    fn background_tasks(&self, thread_id: &str, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        self.require_session(thread_id).map_or_else(rejected, |session| session.background_tasks(tool_use_id))
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        let Some(session) = self.session(thread_id) else { return Promise::resolved(Ok(None)) };
        let catalog = session.catalog();
        rt::spawn(async move { Ok(catalog.await) })
    }
    fn stop_task(&self, thread_id: &str, task_id: &str) -> Promise<Result<()>> {
        self.require_session(thread_id).map_or_else(rejected, |session| session.stop_task(task_id))
    }
    /// A thread whose session is gone has no provider-side items to reconcile; an empty snapshot is the truthful answer (§4.1).
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        let Some(session) = self.session(thread_id) else {
            return Promise::resolved(Ok(ThreadSnapshot { thread_id: thread_id.to_owned(), turns: Vec::new() }));
        };
        let read = session.read_thread();
        rt::spawn(async move { Ok(read.await) })
    }
    /// §E6: a resumed thread replays nothing onto the message stream, so its timeline is rebuilt from the provider's own transcript instead.
    /// Pure: the reading happened in `read_thread`.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        Ok(project_claude_history(snapshot, &ProjectHistoryDeps { clock: self.context.clock.clone(), ids: self.context.ids.clone() }))
    }
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        let thread_id = thread_id.to_owned();
        self.run(|adapter| async move { adapter.rollback(&thread_id, num_turns, target).await.map(Some) })
    }
    /// Thread lineage (spec 2026-10-14 §6): the SDK's `forkSession`, cut by turn id (`fork.rs`). A live source session's own cursor wins over
    /// the persisted one (Claude's moves with every assistant message), and its compaction record decides whether the cut is still reachable.
    /// The fork is written under the source's config dir, the home the child runs in.
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        self.run(|adapter| async move { adapter.fork(input).await })
    }

    fn list_sessions(&self) -> Vec<ProviderSession> {
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        sessions.iter().map(|session| session.session()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.session(thread_id).is_some_and(|session| session.is_alive())
    }
    fn wants_session_restart(&self, thread_id: &str) -> bool {
        self.session(thread_id).is_some_and(|session| session.wants_restart())
    }
    fn background_task_live(&self, thread_id: &str, task_id: &str) -> Option<bool> {
        match self.session(thread_id) {
            Some(session) if session.is_alive() => session.normalizer.background_task_live(task_id),
            // The CLI that ran it is gone: so is every shell and agent it ran.
            _ => Some(false),
        }
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        let Some(session) = self.session(thread_id) else { return Promise::resolved(Ok(())) };
        done(session.stop(None))
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        let stops: Vec<_> = sessions.iter().map(|session| session.stop(Some("Host is stopping."))).collect();
        let me = self.me.clone();
        rt::spawn(async move {
            promise::all_settled(stops).await;
            if let Some(adapter) = me.upgrade() {
                adapter.sessions.borrow_mut().clear();
            }
            Ok(())
        })
    }

    /// Refreshes are serialised per probe key: two clients opening Settings must not run two probes (§3.2).
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        self.run(|adapter| async move { adapter.refresh(input).await })
    }
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_claude_snapshot(checked_at)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}
