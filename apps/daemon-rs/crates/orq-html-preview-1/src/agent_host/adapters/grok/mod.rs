//! Port of apps/daemon/src/agent-host/adapters/grok/index.ts
//!
//! Agent host: the Grok adapter (spec §4.5 Grok).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/GrokAdapter.ts` + `apps/server/src/provider/Layers/GrokProvider.ts`.
//!
//! One `grok agent stdio` child **per thread**, speaking ACP plus the `x.ai/*` extensions in both spellings. The generic transport lives in
//! `acp/`; the per-thread machinery in `session.rs`; the frame→event translation in `normalize.rs`, the modules it routes to (`segments.rs`,
//! `tool_calls.rs`, `subagents.rs`, `background_tasks.rs`, `loops.rs`) and the state they share (`normalizer_state.rs`), with the session's goal
//! mirrored by `goal.rs`; the probe in `probe.rs`.
//!
//! Where this adapter deviates from spec §4.5, it is because the CLI installed on this host behaves differently and the fixtures prove it. Each
//! deviation is documented at its call site; the headline ones are:
//!
//! - **Grok DOES emit token usage and a context window**, so `reports_context_window` is `true` and `turn.completed` carries a real
//!   `TurnTokenUsage` (§4.5 says it emits none).
//! - **Permission requests are off unless `[features] support_permission = true`**: the adapter writes that key into a managed account home, or
//!   warns when the home is not ours to edit.
//! - **`allow_always` is advertised**, as `options[0]`; selection keys on `kind`, never on index.
//! - **`session/load` replay arrives as `_x.ai/session/update`**, a method name T3 does not register.
//! - **Plan mode is declared** via `_meta["x.ai/tool"].kind`, not inferred.
//! - **Concurrent prompts are queued, not steered**, so steering is implemented as cancel-then-send under the same turn id.
pub mod fixtures;
pub mod testing {
    pub mod capture_driver;
}

use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_grok_2::agent_host::adapters::grok::history::{ProjectHistoryDeps, project_grok_history};
use orq_adapter_grok_2::agent_host::adapters::grok::normalizer_state::GrokEventStamp;
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::{GrokBoxMcpServers, GrokSessionToolsLaunch};
use orq_adapter_grok_3::agent_host::adapters::grok::acp::connection::AcpClientInfo;
use orq_adapter_grok_3::agent_host::adapters::grok::box_launch::{
    GrokBoxLaunch, GrokBoxMcpServersInput, box_grok_plugin_names, grok_box_mcp_servers, launch_grok_in_box,
};
use orq_adapter_grok_3::agent_host::adapters::grok::launch::{GROK_EXTRA_ENV, grok_auto_compact_percent};
use orq_adapter_grok_3::agent_host::adapters::grok::probe::{
    COMPACT_SLASH_COMMAND, FALLBACK_GROK_MODELS, ProbeDeps, parse_grok_inspect_skills, probe_grok, probe_skills,
};
use orq_adapter_grok_3::agent_host::adapters::grok::profile_launch::{GrokProfileSpawn, GrokProfileSpawnInput, prepare_grok_profile_spawn};
use orq_adapter_grok_3::agent_host::adapters::grok::session::{
    GrokInspectTarget, GrokSendTurnInput, GrokSession, GrokSessionEndCause, GrokSessionOptions, GrokStopOptions,
};
use orq_adapters_1::agent_host::adapters::attachment_lines::{AttachmentPathLine, plan_attachments};
use orq_adapters_1::agent_host::adapters::mcp_app_capture::McpAppSnapshotStore;
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMcpApps, AdapterMcpTool, AdapterMethods, AgentAdapter, ApprovalResponseOptions, BuildEnvInput, McpAppCallToolInput,
    McpAppReadResourceInput, McpAppResourceContents, McpAppSessionUnavailableError, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream,
    SendTurnInput, SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_orchestration_1::agent_host::boxes::box_tools::{RunInBoxInput, run_in_box};
use orq_agent_host_session_tools_2::agent_host::session_tools::{SessionToolsLaunch, issue_session_tools_grant, launch_home_key};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_agent_host_support_2::agent_host::support::env::account_home_env_var;
use orq_agent_host_support_2::agent_host::support::leftover_work::{
    LeftoverLaunch, SweepLeftoverWorkOptions, record_leftover_work, sweep_leftover_work,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AdapterCapabilities, AdapterGoalCommand, AdapterGoalSupport, AgentAdapterId, ApprovalDecision, GoalAction,
    MAX_TURN_INPUT_CHARS, McpAppCallToolResult, ProviderAuth, ProviderAuthStatus, ProviderCompaction, ProviderSession, ProviderSnapshot,
    ProviderSnapshotStatus, RuntimeEvent, SessionModelSwitch, Skill, SlashCommand, ThreadSnapshot, WorkspaceSnapshot,
};
use rt::{Deferred, Env, Error, Promise, Result, path, promise, re, str16};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

/// The registry ids this adapter serves.
const GROK_REF_IDS: [&str; 1] = ["grok"];
const ADAPTER_ID: AgentAdapterId = AgentAdapterId::Grok;

/// §4.1 capabilities.
///
/// `reports_context_window: true` is the reality correction of §4.5: the context size rides `_meta.totalTokens` on every streamed chunk and the
/// window is `initialize._meta.modelState…totalContextTokens` (500 000).
///
/// `show_plan_mode_toggle: false` stays: plan mode is entered by the *model* through `enter_plan_mode`, not by a per-turn client flag, so a toggle
/// would promise a control that does not exist.
///
/// `supports_conversation_rollback: false` stays too: there is no provider-side rollback, and §5.5 step 2 refuses before anything is touched.
///
/// `goals` (goals §4.5): `/goal …` is forwarded and the CLI parses it; the goal runs inside the prompt that set it (fixture 30), and the CLI never
/// continues a goal across turns by itself (`continues_across_turns: false`): the prompts it starts on its own (fixtures README observation 40) are
/// turns of their own; and `/goal status|pause|resume|clear` are prompts like any other. Grok would queue a second prompt behind the running one
/// (fixtures README observation 19), but a steer cancels the running prompt first (the whole goal run, which Grok then reports paused; read off
/// 1.0.3, not captured), so the chip offers only resume and clear, and nothing while a turn runs.
const GROK_CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(false),
    supports_session_fork: None,
    show_plan_mode_toggle: false,
    reports_context_window: true,
    compaction: ProviderCompaction::SlashCommand { command: Cow::Borrowed("/compact") },
    supports_background_tasks: None,
    supports_task_stop: None,
    approval_feedback_to_subagents: None,
    // `subagent-completed-<id>` / `task-completed-<id>`: the CLI prompts the parent itself when background work ends (`open_wake_turn`).
    wakes_on_background_completion: Some(true),
    // Its shells and monitors run in sessions of their own: a deploy, a restart or a crash leaves them running (`stop_background_tasks`'
    // `left_running`); only the user's end sweeps them.
    background_shells_outlive_session: Some(true),
    goals: Some(AdapterGoalSupport {
        command: AdapterGoalCommand::Provider,
        actions: Cow::Borrowed(&[GoalAction::Resume, GoalAction::Clear]),
        continues_across_turns: false,
    }),
    origin: rt::Origin::new(),
};

/// The §3.2 PENDING snapshot: what `GET /providers` answers for Grok before any probe has run in this host process. Synchronous, no I/O.
///
/// *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73`, `initialSnapshot(settings)`; `Layers/ClaudeProvider.ts:595-640`, the pending
/// shape (`installed:false`, `auth:{status:"unknown"}`, the "has not been checked in this session yet" message) **plus a bundled catalog**.*
///
/// `status` is `"unknown"`, never `"error"`: an unlooked-at provider must not raise the client's "sign in again" toast (`adapters/pending.rs`).
pub fn pending_grok_snapshot(checked_at: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        id: ADAPTER_ID,
        ref_ids: GROK_REF_IDS.map(str::to_owned).to_vec(),
        installed: false,
        version: None,
        status: ProviderSnapshotStatus::Unknown,
        message: Some(pending_status_message("Grok")),
        auth: ProviderAuth { status: ProviderAuthStatus::Unknown, r#type: None, label: None, email: None, origin: rt::Origin::new() },
        checked_at: checked_at.to_owned(),
        models: FALLBACK_GROK_MODELS.clone(),
        slash_commands: vec![COMPACT_SLASH_COMMAND.clone()],
        command_catalog_note: None,
        skills: Vec::new(),
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: GROK_CAPABILITIES,
        origin: rt::Origin::new(),
    }
}

/// At most this many per-cwd overlays are retained (§4.6.4).
const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// The home a probe uses before any session has named one. An EMPTY path is deliberate: `support/env.rs` only sets `GROK_HOME` for a non-empty
/// path, so this means "the CLI's own identity" rather than "an empty directory that looks logged out".
const PROBE_SYSTEM_HOME: AccountHome = AccountHome { kind: AccountHomeKind::System, account_id: None, path: String::new() };

/// `grok inspect --json` of a box may print this much.
const BOX_INSPECT_MAX_BYTES: usize = 8 * 1024 * 1024;

fn extra_env() -> Option<IndexMap<String, Option<String>>> {
    Some(GROK_EXTRA_ENV.iter().map(|(name, value)| ((*name).to_owned(), Some((*value).to_owned()))).collect())
}

/// The adapter's event stream: unbounded, one consumer. A consumer that leaves does not end it.
#[derive(Default)]
struct GrokEvents {
    queue: RefCell<VecDeque<RuntimeEvent>>,
    waiter: RefCell<Option<Deferred<()>>>,
    closed: Cell<bool>,
}
impl GrokEvents {
    fn emit(&self, event: RuntimeEvent) {
        self.queue.borrow_mut().push_back(event);
        self.wake();
    }
    fn wake(&self) {
        let waiter = self.waiter.take();
        if let Some(waiter) = waiter {
            waiter.resolve(());
        }
    }
    /// End the event stream. Only the host shutting down does this: `stop_all()` alone must NOT, or a host that stops every session and then
    /// starts a new one would find its consumer already finished.
    fn close(&self) {
        self.closed.set(true);
        self.wake();
    }
}
#[async_trait(?Send)]
impl RuntimeEventStream for GrokEvents {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        loop {
            let next = self.queue.borrow_mut().pop_front();
            if next.is_some() {
                return Ok(next);
            }
            if self.closed.get() {
                return Ok(None);
            }
            let waiter = Deferred::new();
            self.waiter.replace(Some(waiter.clone()));
            waiter.promise().await;
        }
    }
}

/// One live session's skills, read once.
type SessionSkills = Promise<Result<Vec<Skill>>>;

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the stream or the
/// context is called.
struct GrokAdapter {
    me: Weak<GrokAdapter>,
    context: AdapterContext,
    /// By thread id.
    sessions: RefCell<IndexMap<String, Rc<GrokSession>>>,
    /// [`AgentAdapter::session_catalog`]'s skills, read once per live session. A session that is gone takes its entry with it.
    session_skills: RefCell<Vec<(Weak<GrokSession>, SessionSkills)>>,
    /// Every session's stored MCP App snapshots, so an unchanged document is stored once per thread.
    mcp_app_snapshots: Rc<McpAppSnapshotStore>,
    /// The leftover sweeps of sessions that already left the map (a CLI that exited on its own), so the host's teardown still waits for them
    /// (`GrokSession::stop_leftovers`).
    sweeps: RefCell<Vec<Promise<()>>>,
    /// Every session stop in flight (a restart's, a replaced session's, the host's teardown's), so [`AgentAdapter::stop_all`] waits for all of
    /// them, not only for the ones its own call started. The host's teardown calls it twice: this adapter's abort listener takes the session map
    /// and starts every stop, and `main.rs`'s own call, right after, used to find the map empty and return at once; the process then exited with
    /// the helper sweep and the closing rows still in flight (final review A, I1).
    stopping: RefCell<Vec<Promise<Result<()>>>>,
    events: Rc<GrokEvents>,
    /// By cwd, oldest first.
    workspace_snapshots: RefCell<IndexMap<String, WorkspaceSnapshot>>,
    last_snapshot: RefCell<Option<ProviderSnapshot>>,
    refresh_in_flight: RefCell<Option<Promise<Result<ProviderSnapshot>>>>,
    /// The last account home a session was started under, so the probe reads the identity the user actually selected. Without it `grok models`
    /// runs against whatever `~/.grok` the daemon user has, which on a managed deployment is nothing, and the snapshot then reports
    /// `unauthenticated` for an account that works perfectly (observed on the first smoke run).
    probe_home: RefCell<AccountHome>,
}

impl GrokAdapter {
    fn new(context: AdapterContext) -> Rc<Self> {
        let adapter = Rc::new_cyclic(|me: &Weak<Self>| Self {
            me: me.clone(),
            context,
            sessions: RefCell::default(),
            session_skills: RefCell::default(),
            mcp_app_snapshots: Rc::new(McpAppSnapshotStore::new()),
            sweeps: RefCell::default(),
            stopping: RefCell::default(),
            events: Rc::default(),
            workspace_snapshots: RefCell::default(),
            last_snapshot: RefCell::default(),
            refresh_in_flight: RefCell::default(),
            probe_home: RefCell::new(PROBE_SYSTEM_HOME),
        });
        let me = adapter.me.clone();
        adapter.context.signal.on_abort(move |_| {
            let Some(adapter) = me.upgrade() else { return };
            // `stop_all` waits for every `session.stop()`, any of which can fail; `main.rs` checks its own call for exactly this reason and the
            // signal handler must too (Q1 #26).
            let stopped = adapter.stop_all();
            rt::spawn(async move {
                if let Err(error) = stopped.await {
                    adapter.context.logger.warn("grok: stopAll failed during shutdown", Some((&error).into()));
                }
                adapter.events.close();
            })
            .detach();
        });
        adapter
    }

    /// What a call that outlives its `&self` holds.
    fn this(&self) -> Rc<Self> {
        self.me.upgrade().expect("an adapter being called is alive")
    }

    fn session(&self, thread_id: &str) -> Option<Rc<GrokSession>> {
        self.sessions.borrow().get(thread_id).cloned()
    }

    fn all_sessions(&self) -> Vec<Rc<GrokSession>> {
        self.sessions.borrow().values().cloned().collect()
    }

    fn require_session(&self, thread_id: &str) -> Result<Rc<GrokSession>> {
        self.session(thread_id)
            .filter(|session| !session.is_stopped())
            .ok_or_else(|| Error::new(format!("grok: no live session for thread {thread_id}")))
    }

    fn app_session(&self, thread_id: &str) -> Result<Rc<GrokSession>> {
        self.session(thread_id).filter(|session| !session.is_stopped()).ok_or_else(|| McpAppSessionUnavailableError::default().into())
    }

    /// Each event's id and time.
    fn stamp(&self) -> Rc<dyn Fn() -> GrokEventStamp> {
        let (ids, clock) = (self.context.ids.clone(), self.context.clock.clone());
        Rc::new(move || GrokEventStamp { event_id: ids.event_id(), created_at: clock.now_iso() })
    }

    // Lifecycle

    async fn start(self: Rc<Self>, input: StartSessionInput) -> Result<ProviderSession> {
        let thread_id = input.thread_id.clone();
        let existing = self.session(&thread_id);
        if let Some(existing) = existing {
            // One live session per thread: a cursor must never be advanced by two processes (§3.1).
            self.track(existing.stop(GrokStopOptions::default())).await?;
            self.sessions.borrow_mut().shift_remove(&thread_id);
        }

        let host_command = self.context.resolve_bin("grok").await?;
        if host_command.is_none() && input.box_.is_none() {
            return Err(Error::new("Grok CLI (`grok`) is not installed or not on PATH."));
        }
        let host_command = host_command.unwrap_or_default();

        let env = self.context.build_env(BuildEnvInput {
            thread_id: thread_id.clone(),
            home: input.home.clone(),
            project_path: None,
            extra_env: extra_env(),
        })?;

        // Agent Profiles (spec §6.3): a profile thread renders its home's `config.toml` and gets `--no-leader` / `--plugin-dir` before every
        // spawn; a home it cannot launch from fails the start (`profile_launch.rs`). `None` for a Global thread: nothing below changes for it.
        // boxes (spec 2026-10-19 §8.5): sync, then the box's grok. A profile's home is rendered on this machine (the source its box copy syncs
        // from) with the plugins `grok inspect` finds IN the box, then synced into the box again.
        let profile_input = |command: &str| GrokProfileSpawnInput {
            profile: input.profile.clone(),
            env: env.clone(),
            command: command.to_owned(),
            inspect: None,
        };
        let (profile_spawn, box_launch) = match input.box_.clone() {
            None => (prepare_grok_profile_spawn(profile_input(&host_command)).await?, None),
            Some(box_) => {
                let config_root = env.get(account_home_env_var(ADAPTER_ID)).unwrap_or(&input.home.path);
                let launch = launch_grok_in_box(&self.context, &input, box_, Some(config_root)).await?;
                let prepared = async {
                    let inspect = Some(box_grok_plugin_names(&launch));
                    let spawn = prepare_grok_profile_spawn(GrokProfileSpawnInput { inspect, ..profile_input(&launch.bin) }).await?;
                    if spawn.is_some() {
                        launch.sync_profile().await?;
                    }
                    Ok(spawn)
                }
                .await;
                match prepared {
                    Ok(spawn) => (spawn, Some(launch)),
                    Err(error) => {
                        launch.close().await;
                        return Err(error);
                    }
                }
            }
        };
        let command = box_launch.as_ref().map_or(host_command, |launch| launch.bin.clone());

        // Design 2026-10-14 §1.2: a fresh credential per `grok agent stdio` launch, carried by the ACP `mcpServers` entry (`session_tools.rs`);
        // this issue revokes the thread's previous one, and `on_closed` revokes this.
        let launch = SessionToolsLaunch {
            agent: ADAPTER_ID,
            home: launch_home_key(&input.home),
            project: input.project_path.clone().unwrap_or_else(|| input.cwd.clone()),
        };
        let tools = issue_session_tools_grant(&self.context, &thread_id, &launch).await?;
        let grant = tools.grant;
        let revoke = grant.as_ref().map(|grant| grant.revoke.clone());
        let revoke: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(revoke) = &revoke {
                revoke();
            }
        });

        // boxes: the box env, the servers that run here behind the bridge, and ours behind it too.
        let mut session_env = env.clone();
        let mut box_ = None;
        if let Some(launch) = &box_launch {
            let bridged = async {
                let box_env = launch.env(&merged_env(&env, profile_spawn.as_ref()));
                let bridged = grok_box_mcp_servers(GrokBoxMcpServersInput {
                    launch: launch.clone(),
                    env: box_env.env.clone(),
                    env_unset: box_env.unset.clone(),
                    cwd: input.cwd.clone(),
                    logger: self.context.logger.clone(),
                })
                .await?;
                let session_tools_bridge = match &grant {
                    Some(grant) => {
                        let headers = IndexMap::from([("Authorization".to_owned(), grant.authorization.clone())]);
                        Some(launch.bridge_http("orquester", &grant.url, headers).await?)
                    }
                    None => None,
                };
                Ok::<_, Error>((box_env, GrokBoxMcpServers { session_tools_bridge, bridged }))
            }
            .await;
            match bridged {
                Ok((box_env, mcp)) => {
                    box_ = Some(GrokBoxLaunch { launch: launch.clone(), env_unset: box_env.unset, mcp });
                    session_env = box_env.env;
                }
                Err(error) => {
                    revoke();
                    launch.close().await;
                    return Err(error);
                }
            }
        }

        let auto_compact_percent = self.auto_compact_percent_for(&input).await;
        let session_tools = match grant {
            Some(grant) => Some(GrokSessionToolsLaunch {
                url: Some(grant.url),
                authorization: Some(grant.authorization),
                instructions: grant.prepared.instructions.clone(),
                tool_names: grant.prepared.names.clone(),
                deny: Some(grant.prepared.deny.clone()),
                denied_url: Some(grant.denied_url),
            }),
            // No grant: no tools, but every denied server, and a user's `orquester`, is still shadowed (§12.1 never fails open).
            None if self.context.session_tools.is_some() => Some(GrokSessionToolsLaunch {
                url: None,
                authorization: None,
                instructions: String::new(),
                tool_names: IndexSet::new(),
                deny: Some(tools.prepared.map(|prepared| prepared.deny.clone()).unwrap_or_default()),
                denied_url: tools.denied_url,
            }),
            None => None,
        };
        let is_profile = profile_spawn.is_some();
        let session = GrokSession::new(GrokSessionOptions {
            auto_compact_percent,
            box_,
            session_tools,
            thread_id: thread_id.clone(),
            // boxes: the box's cwd (identity on a POSIX box).
            cwd: box_launch.as_ref().map_or_else(|| input.cwd.clone(), |launch| launch.to_box(&input.cwd)),
            home: input.home.clone(),
            profile_spawn,
            runtime_mode: input.runtime_mode,
            model_selection: input.model_selection.clone(),
            resume_cursor: input.resume_cursor.clone(),
            // Goals §5.3. `carry_goal` needs nothing here: a Grok goal lives in the session's own files, which every account home shares, so a
            // load under the new account replays it like any other.
            known_goal: input.known_goal.clone().flatten(),
            now: Some({
                let clock = self.context.clock.clone();
                Rc::new(move || clock.now().get_time() as i64)
            }),
            command,
            env: session_env,
            client_info: AcpClientInfo { name: "orquester".to_owned(), version: "1".to_owned() },
            emit: {
                let events = self.events.clone();
                Rc::new(move |event| events.emit(event))
            },
            stamp: self.stamp(),
            uuid: {
                let ids = self.context.ids.clone();
                Rc::new(move || ids.uuid())
            },
            log_raw: {
                let (log, thread_id) = (self.context.log_raw_frame.clone(), thread_id.clone());
                Rc::new(move |direction, frame| log(&thread_id, &json!({ "direction": direction, "frame": frame })))
            },
            logger: self.context.logger.clone(),
            // Under the host's own tmp dir: the overlay is ours, and `/tmp` is unavailable under `ProtectSystem=strict`.
            overlay_dir: path::join(&[&self.context.tmp_dir(), "grok-config", &thread_id]),
            persist_task_sessions: Some({
                let (context, thread_id) = (self.context.clone(), thread_id.clone());
                Rc::new(move |launch_id, sessions| {
                    let (context, thread_id, launch_id) = (context.clone(), thread_id.clone(), launch_id.to_owned());
                    Box::pin(async move {
                        let Some(path) = context.leftover_work_path.as_ref().map(|path| path(&thread_id)) else { return Ok(()) };
                        record_leftover_work(&path, LeftoverLaunch { launch_id, recorded_at: context.clock.now_iso(), sessions }).await
                    })
                })
            }),
            // A crashed child would otherwise leave a dead session in the map, so `has_session` stays true and `list_sessions()` keeps reporting
            // it to the §3.3 reconcile and the drain-restart (Q1 #30).
            on_closed: Some({
                let (me, revoke, box_launch) = (self.me.clone(), revoke.clone(), box_launch.clone());
                Rc::new(move |session| {
                    revoke();
                    // boxes: the session's bridge registrations go with it.
                    if let Some(launch) = &box_launch {
                        launch.close().detach();
                    }
                    let Some(adapter) = me.upgrade() else {
                        session.sweep_leftovers().detach();
                        return;
                    };
                    let current = adapter.session(&session.thread_id);
                    if current.is_some_and(|current| Rc::ptr_eq(&current, session)) {
                        adapter.sessions.borrow_mut().shift_remove(&session.thread_id);
                    }
                    let sweep = session.sweep_leftovers();
                    adapter.sweeps.borrow_mut().push(sweep.clone());
                    rt::spawn(async move {
                        sweep.clone().await;
                        adapter.sweeps.borrow_mut().retain(|other| !other.ptr_eq(&sweep));
                    })
                    .detach();
                })
            }),
            store_attachment: self.context.store_attachment.clone(),
            resolve_attachment_path: Some(self.context.resolve_attachment_path.clone()),
            mcp_app_snapshots: Some(self.mcp_app_snapshots.clone()),
            home_dirs: [Some(&input.home.path), env.get("HOME")].into_iter().flatten().filter(|dir| str16::len(dir) > 1).cloned().collect(),
        });

        if !is_profile {
            // A profile home is no account home: the probe keeps reading the last Global one (a profile's `GROK_HOME` has no credential of its own
            // and a profile's own config).
            self.probe_home.replace(input.home.clone());
        }
        self.sessions.borrow_mut().insert(thread_id.clone(), session.clone());
        if let Err(error) = session.start().await {
            revoke();
            self.sessions.borrow_mut().shift_remove(&thread_id);
            if let Some(launch) = &box_launch {
                launch.close().await;
            }
            return Err(error);
        }

        // §4.6.4: refresh the per-cwd skill overlay off session start, forked so it never delays the first turn. boxes: the box's skills are not
        // this machine's to probe.
        if box_launch.is_none() {
            let (adapter, cwd) = (self.clone(), input.cwd.clone());
            rt::spawn(async move {
                let _ = adapter.refresh_workspace(&cwd).await;
            })
            .detach();
        }

        Ok(session.summary())
    }

    async fn send(self: Rc<Self>, input: SendTurnInput) -> Result<SendTurnResult> {
        let text = str16::trim(&input.input);
        if str16::len(text) > MAX_TURN_INPUT_CHARS {
            return Err(Error::new(format!("grok: turn input exceeds {MAX_TURN_INPUT_CHARS} characters")));
        }
        // §4.6.5: a provider-side permission change would desynchronise the host's runtime mode; and `/always-approve off` is additionally a no-op
        // on this CLI, so the user would believe they had changed something.
        if is_blocked_grok_command(text) {
            return Err(grok_blocked_command_error());
        }
        if text.is_empty() && input.attachments.is_empty() {
            // Grok does not declare `promptless_turn_continuation`, so an empty continuation is a validation error rather than a silently empty turn.
            return Err(Error::new("grok: a turn needs text"));
        }

        let session = self.require_session(&input.thread_id)?;
        // References only (§4.1): the host owns the bytes, the adapter only ever hands the agent a path it can read for itself.
        // boxes: a box session's attachments are copied into its box and named by their box path.
        let resolve = match session.box_launch() {
            Some(launch) => launch.adapter_context(&self.context).resolve_attachment_path,
            None => self.context.resolve_attachment_path.clone(),
        };
        let attachments = promise::all(plan_attachments(&input.attachments, |_| false, None).into_iter().map(|planned| {
            let (path, name) = (resolve(&input.thread_id, planned.attachment.id()), planned.path_label);
            async move { Ok(AttachmentPathLine { name, path: path.await? }) }
        }))
        .await?;
        let result = session
            .send_turn(GrokSendTurnInput {
                text: text.to_owned(),
                attachments,
                model_selection: input.model_selection,
                interaction_mode: input.interaction_mode,
            })
            .await?;
        Ok(SendTurnResult { turn_id: result.turn_id, resume_cursor: Some(rt::json::to_value(&result.resume_cursor)) })
    }

    /// One `grok inspect` per session; a failed one is not kept, so the next read tries again.
    async fn inspect_session_skills(self: Rc<Self>, session: Rc<GrokSession>) -> Result<Vec<Skill>> {
        let GrokInspectTarget { env, cwd } = session.inspect_target();
        let skills = match session.box_launch() {
            Some(launch) => {
                // boxes: what the session loads is the box's, inspected there, with the session's env.
                let input = RunInBoxInput {
                    command: launch.bin.clone(),
                    args: vec!["inspect".to_owned(), "--json".to_owned()],
                    env,
                    cwd: Some(cwd),
                    timeout_ms: Some(AGENT_HOST_DEADLINES.probe_ms),
                    max_output_bytes: Some(BOX_INSPECT_MAX_BYTES),
                    label: "grok inspect in the box".to_owned(),
                    ..RunInBoxInput::default()
                };
                let output = run_in_box(&launch.connection, input).await.ok();
                output.filter(|output| output.code == Some(0)).and_then(|output| parse_grok_inspect_skills(&output.stdout))
            }
            None => match self.context.resolve_bin("grok").await? {
                Some(command) => probe_skills(&command, &env, &cwd).await?,
                None => None,
            },
        };
        let Some(skills) = skills else {
            // Never before the caller kept the read.
            promise::tick().await;
            self.session_skills.borrow_mut().retain(|(kept, _)| !std::ptr::eq(kept.as_ptr(), Rc::as_ptr(&session)));
            return Ok(Vec::new());
        };
        Ok(skills)
    }

    /// Keep `stop` in [`Self::stopping`] until it settles, and hand it back.
    fn track(&self, stop: Promise<Result<()>>) -> Promise<Result<()>> {
        self.stopping.borrow_mut().push(stop.clone());
        let (adapter, tracked) = (self.this(), stop.clone());
        rt::spawn(async move {
            let _ = tracked.clone().await;
            adapter.stopping.borrow_mut().retain(|other| !other.ptr_eq(&tracked));
        })
        .detach();
        stop
    }

    /// The user's limit for the chat's model as the CLI takes it, a percentage of the window, which only the catalogue knows before the CLI runs,
    /// so a start ahead of the first probe waits for it.
    async fn auto_compact_percent_for(self: &Rc<Self>, input: &StartSessionInput) -> Option<i64> {
        let slug = &input.model_selection.model;
        let tokens = *input.auto_compact_limits.as_ref()?.get(slug)?;
        let window_of = |snapshot: Option<&ProviderSnapshot>| snapshot?.models.iter().find(|model| model.slug == *slug)?.context_window;
        let mut window = window_of(self.last_snapshot.borrow().as_ref());
        if window.is_none() {
            window = window_of(self.clone().refresh(None).await.ok().as_ref());
        }
        let Some(window) = window else {
            self.context.logger.warn(
                "grok: the model's context window is unknown; its autocompact limit is not applied",
                Some(json!({ "threadId": input.thread_id, "model": slug }).into()),
            );
            return None;
        };
        Some(grok_auto_compact_percent(tokens, window))
    }

    // Snapshot

    /// One call, not two (§4.1). Refreshes are serialised so two clients opening Settings cannot run two probes.
    async fn refresh(self: Rc<Self>, cwd: Option<String>) -> Result<ProviderSnapshot> {
        if let Some(cwd) = &cwd {
            self.refresh_workspace(cwd).await?;
            let last = self.last_snapshot.borrow().clone();
            if let Some(last) = last {
                return Ok(self.with_workspaces(last));
            }
        }
        let in_flight = self.refresh_in_flight.borrow().clone();
        if let Some(in_flight) = in_flight {
            return in_flight.await;
        }
        let work = rt::spawn(self.clone().run_probe(cwd));
        self.refresh_in_flight.replace(Some(work.clone()));
        let probed = work.await;
        self.refresh_in_flight.take();
        probed
    }

    async fn run_probe(self: Rc<Self>, cwd: Option<String>) -> Result<ProviderSnapshot> {
        let command = self.context.resolve_bin("grok").await?;
        let home = self.probe_home.borrow().clone();
        let env = self.context.build_env(BuildEnvInput { thread_id: "probe".to_owned(), home, project_path: None, extra_env: None })?;
        let probe = probe_grok(ProbeDeps {
            command,
            env,
            cwd: cwd.unwrap_or_else(|| self.context.tmp_dir()),
            client_info: AcpClientInfo { name: "orquester-probe".to_owned(), version: "1".to_owned() },
            home_dirs: Vec::new(),
            logger: Some(self.context.logger.clone()),
        })
        .await?;

        // §4.5: "typed probe errors so a failure never caches an empty catalogue". One timed-out `grok inspect --json` must not blank the Settings
        // card and the composer's skill menu (R4 #5); the per-cwd overlay already had this rule, the machine-level snapshot did not.
        let previous = self.last_snapshot.borrow().clone();
        let previous = previous.as_ref();
        let slash_commands = if probe.slash_commands.is_empty() { vec![COMPACT_SLASH_COMMAND.clone()] } else { probe.slash_commands };
        let snapshot = ProviderSnapshot {
            id: ADAPTER_ID,
            ref_ids: GROK_REF_IDS.map(str::to_owned).to_vec(),
            installed: probe.installed,
            version: probe.version,
            status: probe.status,
            message: probe.message,
            auth: probe.auth,
            checked_at: self.context.clock.now_iso(),
            models: keep(probe.models, probe.unavailable.models, previous.map(|snapshot| &snapshot.models)),
            slash_commands: keep(slash_commands, probe.unavailable.slash_commands, previous.map(|snapshot| &snapshot.slash_commands)),
            command_catalog_note: None,
            skills: keep(probe.skills, probe.unavailable.skills, previous.map(|snapshot| &snapshot.skills)),
            workspace_snapshots: None,
            usage_limits: None,
            version_advisory: None,
            capabilities: GROK_CAPABILITIES,
            origin: rt::Origin::new(),
        };
        self.last_snapshot.replace(Some(snapshot.clone()));
        Ok(self.with_workspaces(snapshot))
    }

    fn with_workspaces(&self, mut snapshot: ProviderSnapshot) -> ProviderSnapshot {
        // A live session's `available_commands_update` carries the REAL catalog (69 commands against the 7 `initialize` advertises), so any live
        // session beats the probe, and the last update wins because the list grows as plugins load (observation 20).
        let live = self.all_sessions().iter().map(|session| session.slash_commands()).find(|commands| !commands.is_empty());
        if let Some(live) = live {
            snapshot.slash_commands = merge_commands(&snapshot.slash_commands, &live);
        }
        let overlays = self.workspace_snapshots.borrow();
        if !overlays.is_empty() {
            snapshot.origin = snapshot.origin.then("workspaceSnapshots");
            snapshot.workspace_snapshots = Some(overlays.values().cloned().collect());
        }
        snapshot
    }

    /// Only **skills** are re-scoped per cwd for Grok; the command list is machine-level. A probe that comes back empty never blanks a non-empty
    /// cached list, and at most 16 cwds are retained, oldest evicted.
    async fn refresh_workspace(&self, cwd: &str) -> Result<()> {
        let Some(command) = self.context.resolve_bin("grok").await? else { return Ok(()) };
        let home = self.probe_home.borrow().clone();
        let env = self.context.build_env(BuildEnvInput { thread_id: "probe".to_owned(), home, project_path: None, extra_env: extra_env() })?;
        // `None` is "could not read"; an empty list is a real, empty directory.
        let skills = probe_skills(&command, &env, cwd).await?;
        let Some(skills) = skills else { return Ok(()) };
        let mut overlays = self.workspace_snapshots.borrow_mut();
        if skills.is_empty() && overlays.get(cwd).is_some_and(|previous| !previous.skills.is_empty()) {
            return Ok(());
        }
        overlays.shift_remove(cwd);
        // The machine-level catalog is the command source; the overlay carries only skills, per §4.6.4.
        let slash_commands =
            self.last_snapshot.borrow().as_ref().map_or_else(|| vec![COMPACT_SLASH_COMMAND.clone()], |last| last.slash_commands.clone());
        let checked_at = self.context.clock.now_iso();
        overlays.insert(cwd.to_owned(), WorkspaceSnapshot { cwd: cwd.to_owned(), checked_at, slash_commands, skills, origin: rt::Origin::new() });
        while overlays.len() > MAX_WORKSPACE_SNAPSHOTS {
            overlays.shift_remove_index(0);
        }
        Ok(())
    }
}

/// `{ ...env, ...profile_spawn?.env }`.
fn merged_env(env: &Env, profile_spawn: Option<&GrokProfileSpawn>) -> Env {
    let mut merged = env.clone();
    if let Some(spawn) = profile_spawn {
        merged.extend(spawn.env.clone());
    }
    merged
}

/// What a probe could not read keeps what the last one did.
fn keep<T: Clone>(next: Vec<T>, stale: bool, before: Option<&Vec<T>>) -> Vec<T> {
    match before {
        Some(before) if stale && !before.is_empty() => before.clone(),
        _ => next,
    }
}

fn merge_commands(base: &[SlashCommand], live: &[SlashCommand]) -> Vec<SlashCommand> {
    let mut by_name: IndexMap<&str, &SlashCommand> = base.iter().map(|command| (command.name.as_str(), command)).collect();
    for command in live {
        // The same two names the probe filters are filtered here too: a live catalog must not smuggle back a command the host refuses to forward.
        if matches!(command.name.to_lowercase().as_str(), "always-approve" | "context") {
            continue;
        }
        by_name.insert(&command.name, command);
    }
    by_name.into_values().cloned().collect()
}

impl AgentAdapter for GrokAdapter {
    fn id(&self) -> AgentAdapterId {
        ADAPTER_ID
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(GROK_CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods { session_catalog: true, project_history: true, prepare_user_end: true, sweep_ended_session: true, ..Default::default() }
    }

    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        rt::spawn(self.this().start(input))
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        rt::spawn(self.this().send(input))
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        match self.session(thread_id) {
            Some(session) => session.interrupt(turn_id),
            None => Promise::resolved(Ok(())),
        }
    }
    /// A redirect declines as any decline does (`reject_once`): ACP's permission reply takes no reason, and the host's steer that follows carries
    /// the user's message.
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, _options: ApprovalResponseOptions) -> Promise<Result<()>> {
        Promise::resolved(self.require_session(thread_id).and_then(|session| session.respond_to_approval(request_id, decision)))
    }
    /// The host's cancel (`options.cancel`: a Stop, the session's stop, a closed tab) withdraws the question: `{outcome: "cancelled"}` to the CLI,
    /// as the adapter's own teardown answers it. Passed through as an answer, its `{}` reached the CLI as `{outcome: "accepted", answers: {}}`: the
    /// user had answered, nothing. A user's own answer, an empty one or a skip included, stays an answer.
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, options: UserInputResponseOptions) -> Promise<Result<()>> {
        Promise::resolved(self.require_session(thread_id).and_then(|session| {
            if options.cancel == Some(true) { session.withdraw_user_input(request_id) } else { session.respond_to_user_input(request_id, answers) }
        }))
    }
    /// Compaction is the `/compact` slash command sent as an ordinary turn; there is no compaction RPC. The boundary comes back on the private
    /// channel as `auto_compact_completed`, which the normaliser turns into `thread.state.changed {compacted, beforeTokens, afterTokens}`; without
    /// that channel compaction is invisible.
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        let sent = self.require_session(thread_id).and_then(|session| {
            if session.has_active_turn() {
                return Err(Error::new("grok: cannot compact while a turn is running"));
            }
            Ok(session.send_turn(GrokSendTurnInput::text("/compact")))
        });
        rt::spawn(async move { sent?.await.map(drop) })
    }

    /// E6: rebuild a timeline for a thread whose history the host has never seen: a §6.1 resume of somebody else's conversation, or one whose
    /// `events.ndjson` predates this host.
    ///
    /// Grok has no transcript RPC; the only source is what `session/load` replays: the session's persisted update log, its chunks coalesced
    /// (README 10: capture `02` produced 39 events, replay returned 5 with the same text). Each turn comes back as its prompt, reasoning, answer and
    /// one row per tool call (`history.rs`), and every projected turn reports `tokenUsage: unavailable`. A thread with nothing replayed projects
    /// `[]`.
    ///
    /// The replay needs a signed-in identity: `session/load` under a home with no login answers "Authentication required", the session never opens
    /// and nothing reaches here: a resume must launch under an account that works.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        Ok(project_grok_history(snapshot, &ProjectHistoryDeps { thread_id: snapshot.thread_id.clone(), stamp: self.stamp() }))
    }
    /// The provider-side snapshot used to reconcile after a restart.
    ///
    /// Grok exposes no transcript RPC, and `session/load` replays only a fraction of the history (39 events produced, 5 replayed), so the only
    /// honest source is what this adapter itself observed: one opaque item per settled turn, carrying the provider's own prompt id and stop reason.
    /// §4.1 calls the items opaque, and that is exactly what they are here.
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        Promise::resolved(
            self.require_session(thread_id).map(|session| ThreadSnapshot { thread_id: session.thread_id.clone(), turns: session.turns() }),
        )
    }
    /// §4.5: **no rollback.** Validated first so a malformed request is still a validation error, then always refused: a provider that cannot roll
    /// back its conversation must reject the operation rather than half-perform it (§10), and the refusal happens at step 2 of §5.5, before anything
    /// on disk or in the provider is touched. A `target` changes nothing: there is no turn to find.
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, _target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        Promise::resolved(self.require_session(thread_id).and_then(|_| {
            if num_turns < 1 {
                return Err(Error::new("grok: numTurns must be an integer >= 1"));
            }
            Err(Error::new("Grok sessions do not support provider-side conversation rollback."))
        }))
    }

    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.all_sessions().iter().map(|session| session.summary()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.sessions.borrow().contains_key(thread_id)
    }
    fn background_task_live(&self, thread_id: &str, task_id: &str) -> Option<bool> {
        // The CLI that reported it is gone: nothing of this thread reports on it.
        let Some(session) = self.session(thread_id) else { return Some(false) };
        session.background_task_live(task_id)
    }

    /// MCP Apps (spec 2026-10-14 §3), through the thread's live session. Grok has no additive context channel for a turn (ACP's `session/prompt`
    /// takes content blocks only, which would read as the user's own words), so an app's `ui/update-model-context` is not offered.
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        Some(self.this())
    }

    /// The live session's own catalog (an Agent Profile chat's composer): the commands of its last `available_commands_update` (skills and plugin
    /// commands included, the two refused names left out) and the skills `grok inspect` lists under the session's own home and profile. `None` until
    /// the session reported its commands.
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        let session = self.session(thread_id).filter(|session| !session.is_stopped());
        let Some((session, commands)) = session.map(|session| (session.clone(), session.slash_commands())).filter(|(_, commands)| !commands.is_empty())
        else {
            return Promise::resolved(Ok(None));
        };
        let kept = {
            let mut kept = self.session_skills.borrow_mut();
            kept.retain(|(session, _)| session.strong_count() > 0);
            kept.iter().find(|(of, _)| std::ptr::eq(of.as_ptr(), Rc::as_ptr(&session))).map(|(_, skills)| skills.clone())
        };
        let skills = kept.unwrap_or_else(|| {
            let skills = rt::spawn(self.this().inspect_session_skills(session.clone()));
            self.session_skills.borrow_mut().push((Rc::downgrade(&session), skills.clone()));
            skills
        });
        rt::spawn(async move {
            let slash_commands = merge_commands(std::slice::from_ref(&*COMPACT_SLASH_COMMAND), &commands);
            Ok(Some(SessionCatalog { slash_commands, skills: skills.await? }))
        })
    }

    fn stop_session(&self, thread_id: &str, options: StopSessionOptions) -> Promise<Result<()>> {
        let session = self.sessions.borrow_mut().shift_remove(thread_id);
        let Some(session) = session else { return Promise::resolved(Ok(())) };
        // Anything but the user's end (an account, permission-mode or cwd restart, a stale session) is a restart of a thread that goes on.
        let ended_by_user = options.ended_by_user == Some(true);
        self.track(session.stop(GrokStopOptions { ended_by_user, cause: Some(GrokSessionEndCause::Restart) }))
    }

    /// Stop every session and wait for EVERY stop in flight (this call's, an earlier call's, a restart's) and every sweep a session's own exit
    /// started. Every call waits for the same set, so the second of the host's two calls cannot return before the first one's stops have swept and
    /// written their rows. A failed stop fails the call only once the others are done.
    fn stop_all(&self) -> Promise<Result<()>> {
        let sessions = self.sessions.take();
        for session in sessions.into_values() {
            // The host's teardown, a deploy's drain-restart included, is never the user ending a session: the work each left running is remembered.
            self.track(session.stop(GrokStopOptions { ended_by_user: false, cause: Some(GrokSessionEndCause::Host) })).detach();
        }
        let stopping = self.stopping.borrow().clone();
        let sweeps = self.sweeps.borrow().clone();
        rt::spawn(async move {
            let results = promise::all_settled(stopping).await;
            promise::all_settled(sweeps).await;
            results.into_iter().collect()
        })
    }

    /// The user is ending the thread's session, and the host is about to answer its cards: the live session records its work while the CLI lives and
    /// marks the end as the user's (`GrokSession::prepare_user_end`).
    fn prepare_user_end(&self, thread_id: &str) -> Promise<Result<()>> {
        let prepared = self.session(thread_id).map(|session| session.prepare_user_end());
        rt::spawn(async move {
            if let Some(prepared) = prepared {
                prepared.await;
            }
            Ok(())
        })
    }

    /// The user ended the thread's session: stop what EARLIER launches left running (a deploy, a restart or a crash ended them without the user)
    /// from the thread's `leftover-work.json`, each launch by its own marker in its own recorded sessions, then forget them
    /// (`support/leftover_work.rs`). The live session, if any, was stopped first and swept its own launch's.
    fn sweep_ended_session(&self, thread_id: &str) -> Promise<Result<()>> {
        let Some(path) = self.context.leftover_work_path.as_ref().map(|path| path(thread_id)) else { return Promise::resolved(Ok(())) };
        let (logger, thread_id) = (self.context.logger.clone(), thread_id.to_owned());
        rt::spawn(async move {
            let result = sweep_leftover_work(&path, SweepLeftoverWorkOptions::default()).await;
            if result.found > 0 {
                let detail = json!({ "threadId": thread_id, "found": result.found, "terminated": result.terminated, "killed": result.killed });
                logger.debug("grok: stopped the work earlier launches left running", Some(detail.into()));
            }
            Ok(())
        })
    }

    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        rt::spawn(self.this().refresh(input.cwd))
    }
    /// §3.2 layer one. Synchronous, no I/O; see `adapters/pending.rs`.
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_grok_snapshot(checked_at)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}

impl AdapterMcpApps for GrokAdapter {
    fn model_context(&self) -> bool {
        false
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
}

fn rejected<T: Clone + 'static>(error: Error) -> Promise<Result<T>> {
    Promise::resolved(Err(error))
}

/// §4.6.5(c) / §4.6.6: Grok's `/always-approve` is **refused**, because a provider-side permission change would desynchronise the host's runtime mode;
/// on this CLI it is additionally a no-op, so the user would believe they had changed something (README 6).
///
/// Exported so the refusal can happen where it can still be a 400: the composer pre-check and the host's `decide("turn")` both need the same
/// predicate, and by the time `send_turn` fails, the user message has already been committed (R2 #7). The adapter keeps the check as the backstop.
pub fn is_blocked_grok_command(text: &str) -> bool {
    re!(r"^\/always-approve(?:\s|$)", "i").test(str16::trim(text))
}

/// The message the refusal carries, pointing at the control that does work.
pub const GROK_BLOCKED_COMMAND_MESSAGE: &str = "Change permissions with the permission selector on the composer instead of /always-approve.";

/// A refusal shaped so the host answers `400 INVALID_COMMAND` rather than letting it surface as a failed-turn activity.
fn grok_blocked_command_error() -> Error {
    Error::new(GROK_BLOCKED_COMMAND_MESSAGE).with_code("INVALID_COMMAND").with_prop("status", 400)
}

/// The Grok adapter over `context`: an [`AdapterFactory`](orq_agent_host_boxes_1::agent_host::adapter::AdapterFactory)'s function
/// (`Rc::new(|context| Box::pin(create_grok_adapter(context)))`). It stops its sessions and ends its event stream when `context.signal` aborts.
pub async fn create_grok_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    Ok(GrokAdapter::new(context))
}

#[cfg(test)]
#[path = "mcp_apps_test.rs"]
mod mcp_apps_test;
#[cfg(test)]
#[path = "profile_isolation_live_test.rs"]
mod profile_isolation_live_test;
#[cfg(test)]
#[path = "session_tools_test.rs"]
mod session_tools_test;
#[cfg(test)]
#[path = "subagent_replay_test.rs"]
mod subagent_replay_test;
#[cfg(test)]
#[path = "usage_test.rs"]
mod usage_test;
