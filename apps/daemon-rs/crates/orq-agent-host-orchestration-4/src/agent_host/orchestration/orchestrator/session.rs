//! The provider-session lifecycle (lazy recovery): ensure, start, history replay, the requests the host closes itself, stop
//! (orchestrator.ts 1976–2820, 10569–10626).
use super::state::*;
use super::*;
use super::commands::is_unanswered;
use super::commit::{ActivityInput, PersistSessionOptions};
use orq_adapters_1::agent_host::adapters::profile_manifest::load_profile_manifest_of;
use orq_agent_host_1::agent_host::services::IngestionDrainOptions;
use orq_agent_host_boxes_1::agent_host::adapter::{ApprovalResponseOptions, StartSessionInput, StopSessionOptions, UserInputResponseOptions};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::launch_config_from_request;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::{FetchLaunchProfileContext, LaunchProfileAnswer};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{
    CancelledRequestInput, CancelledRequestKind, EventBuilderOptions, MakeActivityInput, cancelled_request_activity, describe_failure, make_activity,
};
use orq_agent_host_orchestration_3::agent_host::orchestration::continuation_policy::request_pending;
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::{
    BoundSessionShape, auto_compact_key_of, decide_session_restart, profile_key_of,
};
use orq_agent_host_store_1::agent_host::orchestration::ownership::thread_not_owned;
use orq_agent_host_store_1::agent_host::orchestration::version_gate::check_minimum_version;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, DomainEventBody, DomainEventMetadata, HistoryImportPhase, HistoryImportProgress, IMAGE_GENERATION_ITEM_TYPE,
    ProviderSessionBindingPatch, RuntimeEventBody, RuntimeItemStatus, ThreadActivityAppendedPayload, ThreadActivityTone, ThreadLineageRelation,
    ThreadMetaUpdatedPayload, ThreadSessionState, UserInputResponseMode, image_tool_reference_of_activity_payload, is_historical_runtime_event,
    mcp_app_reference_of_activity_payload,
};
use indexmap::IndexSet;
use serde_json::{Map, json};
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::DesiredSessionShape;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, ProviderSession, ProviderSessionStatus, ThreadSessionStatus};

rt::string_enum! {
    /// What makes a thread busy for a session restart ([`Core::restart_blocker`]).
    pub(crate) enum RestartBlocker { Turn = "turn", Request = "request", Background = "background", Goal = "goal" }
}

impl Core {
    /// The session the thread should have now.
    pub(crate) fn desired_shape_for(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        auto_compact_limits: &IndexMap<String, i64>,
    ) -> DesiredSessionShape {
        DesiredSessionShape {
            adapter: head.adapter,
            runtime_mode: head.runtime_mode,
            cwd: head.cwd.clone(),
            account_key: account_key_of(head),
            model_selection: head.model_selection.clone(),
            // The profile comes off `launch.json`, the daemon's resolved answer, as the launch env and home do.
            profile_key: launch_profile_key(runtime),
            auto_compact_key: auto_compact_key_of(head.adapter, &head.model_selection.model, auto_compact_limits),
        }
    }

    /// One live session per thread: a resume cursor must never be advanced by two processes. Stops every other adapter's.
    pub(crate) async fn stop_stale_sessions(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, keep: AgentAdapterId) {
        // *T3: `ProviderService.ts:1362-1394`*.
        for (adapter_id, adapter) in self.all_adapters() {
            if adapter_id == keep || !adapter.has_session(&runtime.id) {
                continue;
            }
            if let Err(error) = adapter.stop_session(&runtime.id, StopSessionOptions::default()).await {
                self.logger.warn(&format!("agent-host: failed to stop stale {adapter_id} session"), Some((&error).into()));
            }
        }
    }

    /// What makes a thread busy for a session restart, or `None` when it is idle: a turn running, an approval or question open, live subagents or
    /// monitors, a goal its provider is continuing. A restart kills all of it. The turn is read off the session alone, not `turn_is_active`: the send
    /// that asks is itself a turn on its way.
    pub(crate) fn restart_blocker(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        adapter: Option<&Rc<dyn AgentAdapter>>,
    ) -> Option<RestartBlocker> {
        let live = self.current_session(runtime);
        if live.active_turn_id.is_some() || live.status == ThreadSessionStatus::Running {
            return Some(RestartBlocker::Turn);
        }
        if request_pending(&runtime.state.borrow().pending) {
            return Some(RestartBlocker::Request);
        }
        if self.liveness.liveness(&runtime.id).is_some() {
            return Some(RestartBlocker::Background);
        }
        self.goal_continuing_now(runtime, head, adapter).then_some(RestartBlocker::Goal)
    }

    /// "the check runs on the send path, not beside it". Either answers the live session or restarts it and rebinds, and only then does the caller
    /// send. Nothing else starts sessions.
    pub(crate) async fn ensure_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, options: EnsureSessionOptions) -> Result<ProviderSession> {
        // Read before the head: nothing may move between the checks below and the start or the send.
        let auto_compact_limits = match &self.options.auto_compact_limits {
            Some(read) => {
                let read = read(self.require_head(runtime)?.adapter);
                read.await?
            }
            None => IndexMap::new(),
        };
        let head = self.require_head(runtime)?;
        let adapter = self.adapter_for(head.adapter)?;
        let desired = self.desired_shape_for(runtime, &head, &auto_compact_limits);
        let EnsureSessionOptions { pending_turn_start, rewind } = options;

        // A session the thread reads as `error` is never reused: a message sent into it (the one command `decide` lets through) restarts it from the
        // cursor. Its provider is usually gone already (a host restart); one that still runs is stopped first, as a restart, never the user's end, so
        // what its agent left running survives, as it does every other restart.
        if self.current_session(runtime).status == ThreadSessionStatus::Error {
            *runtime.bound.borrow_mut() = None;
            if adapter.has_session(&runtime.id)
                && let Err(error) = adapter.stop_session(&runtime.id, StopSessionOptions::default()).await
            {
                self.logger.warn("agent-host: failed to stop an errored session before restarting it", Some((&error).into()));
            }
        }

        let bound = runtime.bound.borrow().clone();
        if let Some(bound) = bound
            && adapter.has_session(&runtime.id)
            && bound.session.status != ProviderSessionStatus::Stopped
        {
            let mut decision = decide_session_restart(&desired, &bound);
            // A session-tool list the session cannot take in-session, carrying the cursor.
            if !decision.restart && self.options.session_tools_stale.as_ref().is_some_and(|stale| stale(&runtime.id)) {
                decision.restart = true;
                decision.reasons.push("sessionTools");
            }
            // The session itself asks for a fresh process (`AgentAdapter::wants_session_restart`), carrying the cursor.
            if !decision.restart && adapter.wants_session_restart(&runtime.id) {
                decision.restart = true;
                decision.reasons.push("adapterRequested");
            }
            // A restart kills the provider process and everything running inside it (the turn, its subagents, its monitors), so it only ever happens
            // at an idle point; a busy thread keeps its live session (a steer goes into it) and restarts at the first send that finds it idle.
            let blocker = if decision.restart { self.restart_blocker(runtime, &head, Some(&adapter)) } else { None };
            if let Some(blocker) = blocker {
                self.logger.info(
                    "agent-host: provider session restart deferred until idle",
                    Some(json!({ "threadId": runtime.id, "reasons": decision.reasons, "blocker": blocker.as_str() }).into()),
                );
            }
            if !decision.restart || blocker.is_some() {
                self.ensure_workspace_overlay(runtime, &head);
                return Ok(bound.session);
            }
            self.logger.info(
                "agent-host: restarting provider session",
                Some(json!({ "threadId": runtime.id, "reasons": decision.reasons }).into()),
            );
            if let Err(error) = adapter.stop_session(&runtime.id, StopSessionOptions::default()).await {
                self.logger.warn("agent-host: failed to stop session before restart", Some((&error).into()));
            }
            // A null cursor of the session is none (TS's `??`).
            let own_cursor = bound.session.resume_cursor.clone().filter(|cursor| !cursor.is_null());
            let resume_cursor = own_cursor.or_else(|| self.persisted_resume_cursor(runtime, &head));
            let start = SessionStart {
                desired,
                resume_cursor,
                pending_turn_start,
                // The goal may live in the OLD account's home (Codex's `goals_1.sqlite`), which the new session cannot see.
                carry_goal: decision.reasons.contains(&"account"),
                rewind,
                auto_compact_limits,
            };
            return self.start_session(runtime, head, start).await;
        }

        self.stop_stale_sessions(runtime, head.adapter).await;
        // Lazy recovery: a crashed, OOM-killed or restarted session is indistinguishable from a fresh one: start from the persisted cursor,
        // which comes off the BINDING: the head's copy is a projection an event can replace, the binding's is only ever merged field-wise.
        let start = SessionStart {
            resume_cursor: self.persisted_resume_cursor(runtime, &head),
            carry_goal: self.account_moved_since_last_session(runtime, &desired),
            desired,
            pending_turn_start,
            rewind,
            auto_compact_limits,
        };
        self.start_session(runtime, head, start).await
    }

    /// The thread's account moved since its last session, so its goal must be carried over.
    pub(crate) fn account_moved_since_last_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, desired: &DesiredSessionShape) -> bool {
        // The binding names the identity the last session ran under (`provider_instance_id`, written by every start), so a start under another one is
        // exactly an account switch. A binding that never recorded one says nothing.
        let binding = runtime.binding.borrow();
        binding.as_ref().and_then(|binding| binding.provider_instance_id.as_ref()).is_some_and(|previous| *previous != desired.account_key)
    }

    /// The goal the thread shows, handed to every start so an adapter emits only real changes.
    pub(crate) fn known_goal_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<AgentGoal> {
        runtime.state.borrow().goal.as_ref()?.as_ref().map(|goal| goal.goal.clone())
    }

    /// The Agent Profile the thread launches with, off `launch.json`; fails when the head names one the launch config lost (never Global instead).
    pub(crate) fn launch_profile_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Result<Option<HostThreadProfile>> {
        let launch = runtime.launch.borrow().clone();
        let profile = launch.as_ref().and_then(|launch| launch.profile.clone());
        if profile.is_none() && launch.is_some_and(|launch| launch.profile_unreadable) {
            return Err(Error::new(
                "This chat's Agent Profile record could not be read, so the agent was not started. Choose the chat's profile again to continue.",
            ));
        }
        if profile.is_none() && head.profile_id.is_some() {
            return Err(Error::new(
                "This chat's Agent Profile is not known to the agent host, so the agent was not started. Choose the chat's profile again to continue.",
            ));
        }
        Ok(profile)
    }

    /// One start, with the loading screen of a resumed thread around it. Refuses a runtime this host let go of.
    pub(crate) async fn start_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>, start: SessionStart) -> Result<ProviderSession> {
        // Host updates: never a provider start for a runtime this host let go of.
        if !self.serves_runtime(runtime) {
            return Err(thread_not_owned(&runtime.id).into());
        }
        // A resumed thread with no timeline yet: its streams show a loading screen from now (the agent's start-up is part of the wait) until the
        // replay below is over, however it ends.
        let replaying = start.resume_cursor.is_some() && runtime.history_pending.get();
        if !replaying {
            return self.start_session_now(runtime, head, start).await;
        }
        self.report_history_import(runtime, HistoryImportProgress { phase: HistoryImportPhase::Reading, done: 0, total: None });
        let started = self.start_session_now(runtime, head, start).await;
        let total = runtime.history_import.get().and_then(|progress| progress.total).unwrap_or(0);
        self.report_history_import(runtime, HistoryImportProgress { phase: HistoryImportPhase::Done, done: total, total: Some(total) });
        started
    }

    /// Every live session's prepared dir (the one it STARTED on and the pending one in `launch.json`) and every start's in flight.
    pub(crate) fn profile_leases(self: &Rc<Self>) -> Vec<String> {
        let mut dirs: IndexSet<String> = self.starting_profile_dirs.borrow().values().cloned().collect();
        for runtime in self.all_runtimes() {
            let Some(adapter) = self.adapter_serving(&runtime.id) else { continue };
            if !adapter.has_session(&runtime.id) {
                continue;
            }
            dirs.extend(runtime.bound.borrow().as_ref().and_then(|bound| bound.prepared_dir.clone()));
            dirs.extend(runtime.launch.borrow().as_ref().and_then(|launch| launch.profile.as_ref()).map(|pending| pending.prepared_dir.clone()));
        }
        dirs.into_iter().collect()
    }

    /// Agent Profiles: before a profile thread's session starts, ask the daemon for the profile's current prepared version
    /// and launch fields and rewrite `launch.json` with them. A deleted profile's fallback is recorded here. A refusal fails the start with its reason; a
    /// daemon that cannot be asked leaves the persisted profile, only if its manifest still validates (never Global). A Global thread asks nothing.
    pub(crate) async fn refresh_launch_profile(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &Rc<ThreadHead>) -> Result<()> {
        let launch = runtime.launch.borrow().clone();
        let persisted = launch.as_ref().and_then(|launch| launch.profile.clone());
        let Some(profile_id) = persisted.as_ref().map(|profile| profile.profile_id.clone()).or_else(|| head.profile_id.clone()) else { return Ok(()) };
        let answer = match &self.options.launch_profile {
            Some(ask) => {
                let asked = ask(&runtime.id, &profile_id, Some(FetchLaunchProfileContext { account_id: head.account_id.clone() }));
                asked.await
            }
            None => LaunchProfileAnswer::Unavailable { reason: "no daemon to ask".to_owned() },
        };
        let launch = match answer {
            LaunchProfileAnswer::Launch { launch } => launch,
            LaunchProfileAnswer::Refused { message, .. } => return Err(Error::new(message)),
            LaunchProfileAnswer::Unavailable { reason } => return self.launch_persisted_profile(runtime, head, &reason).await,
        };
        let mut next = launch_config_from_request(&launch, launch.profile.clone());
        let current = runtime.launch.borrow().clone();
        // boxes: the profile answer carries no location; a project never leaves its box.
        if let Some(current) = &current {
            if current.box_.is_some() {
                next.box_.clone_from(&current.box_);
            }
            if current.box_unreadable {
                next.box_unreadable = true;
            }
        }
        let unchanged = match &current {
            Some(current) => rt::json::stringify(&next) == rt::json::stringify(&**current),
            None => rt::json::stringify(&next) == "{}",
        };
        if !unchanged {
            // Never launch from an environment `launch.json` does not hold: a host restart would relaunch the thread under another one.
            self.launch_configs
                .save(&runtime.id, &next)
                .await
                .map_err(|error| Error::new(format!("Could not record this chat's Agent Profile launch: {}", describe_failure(&error))))?;
            *runtime.launch.borrow_mut() = Some(Rc::new(next));
        }
        let next_profile_id = launch.profile.as_ref().map(|profile| profile.profile_id.clone());
        if next_profile_id == head.profile_id {
            return Ok(());
        }
        let occurred_at = self.clock.now_iso();
        let at = || EventBuilderOptions { occurred_at: Some(occurred_at.clone()), ..Default::default() };
        let mut events = vec![self.build_event.build(
            &runtime.id,
            ThreadMetaUpdatedPayload {
                // `""` is Global on the log (`ThreadMetaUpdatedPayload`).
                profile_id: Some(next_profile_id.clone().unwrap_or_default()),
                profile_revision: launch.profile.as_ref().map(|profile| profile.revision.clone()),
                ..Default::default()
            },
            at(),
        )];
        if next_profile_id.is_none() {
            let fallback = launch.fallback.as_ref();
            let activity = make_activity(MakeActivityInput {
                id: self.ids.event_id(),
                tone: ThreadActivityTone::Info,
                activity_kind: "runtime.warning".to_owned(),
                summary: fallback.map_or_else(
                    || "This chat's Agent Profile is no longer available; it now uses Global.".to_owned(),
                    |fallback| fallback.notice.clone(),
                ),
                payload: json!({
                    "profileId": null,
                    "previousProfileId": fallback.map(|fallback| &fallback.previous_profile_id).or(head.profile_id.as_ref()),
                    "reason": "profile-deleted"
                }),
                turn_id: None,
                created_at: occurred_at.clone(),
                status: None,
            });
            events.push(self.build_event.build(&runtime.id, ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }, at()));
        }
        self.commit(runtime, events, None).await?;
        self.save_head_now(runtime).await;
        Ok(())
    }

    /// The daemon could not be asked for the thread's profile: the start goes on with the persisted one, only if its manifest still validates.
    async fn launch_persisted_profile(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, reason: &str) -> Result<()> {
        let persisted = runtime.launch.borrow().as_ref().and_then(|launch| launch.profile.clone());
        let unavailable = "Orquester could not be reached to prepare this chat's Agent Profile, and the version it last launched with is no longer available, so the agent was not started. Try again in a moment.";
        // No profile persisted: `launch_profile_of` refuses the start in its own words.
        let Some(persisted) = persisted else { return Ok(()) };
        let Some(agent) = SessionProfileAgentId::from_name(head.adapter.as_str()) else { return Err(Error::new(unavailable)) };
        if load_profile_manifest_of(Some(&persisted), agent).await.is_err() {
            return Err(Error::new(unavailable));
        }
        self.logger.warn(
            &format!("agent-host: could not refresh {}'s Agent Profile ({reason}); launching the version it has", runtime.id),
            None,
        );
        // Visible in the chat too: an edit made since that version does not apply to this start.
        let mut payload = Map::new();
        payload.insert("profileId".to_owned(), persisted.profile_id.into());
        payload.insert("reason".to_owned(), "profile-refresh-unavailable".into());
        let warning = ActivityInput {
            kind: "runtime.warning".to_owned(),
            tone: Some(ThreadActivityTone::Info),
            summary: "Orquester could not be reached in time to refresh this chat's Agent Profile, so the agent started with the version it last launched with. Recent changes to the profile apply at its next start.".to_owned(),
            payload: Some(payload),
            ..Default::default()
        };
        self.append_activity(runtime, warning).await
    }

    /// The thread's per-cwd skills overlay, forked so it never delays a turn. boxes: what this machine has around a box project's path is not the
    /// chat's, so a box thread asks for none.
    fn ensure_workspace_overlay(&self, runtime: &ThreadRuntime, head: &ThreadHead) {
        let boxed = runtime.launch.borrow().as_ref().is_some_and(|launch| launch.box_.is_some());
        if !boxed {
            self.snapshots.ensure_workspace_snapshot(head.adapter, &head.cwd);
        }
    }

    /// The version gate, the profile refresh and its lease, then the start itself.
    pub(crate) async fn start_session_now(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>, start: SessionStart) -> Result<ProviderSession> {
        // An out-of-range CLI is refused with the required version in the message rather than started and allowed to fail on the first frame.
        // boxes: a box thread's CLI is the box's, gated by the adapter against the box's own version.
        let boxed = runtime.launch.borrow().as_ref().is_some_and(|launch| launch.box_.is_some());
        if !boxed {
            let version = self.snapshots.get(head.adapter).and_then(|snapshot| snapshot.version.clone());
            let gate = check_minimum_version(head.adapter, version.as_deref());
            if !gate.ok {
                return Err(Error::new(gate.message.unwrap_or_default()));
            }
        }
        self.refresh_launch_profile(runtime, &head).await?;
        // The refresh may have moved the profile (a new version, the deleted one's fallback): the session is bound to what it actually starts with, so
        // the next ensure sees no change.
        let mut start = start;
        start.desired.profile_key = launch_profile_key(runtime);
        let head = self.require_head(runtime)?;
        let profile = self.launch_profile_of(runtime, &head)?;
        if let Some(profile) = &profile {
            self.starting_profile_dirs.borrow_mut().insert(runtime.id.clone(), profile.prepared_dir.clone());
        }
        let started = self.start_profiled_session(runtime, head, start, profile).await;
        self.starting_profile_dirs.borrow_mut().shift_remove(&runtime.id);
        started
    }

    /// The adapter's start, the binding (written before the session is announced), the history replay, then `thread.session-set`.
    pub(crate) async fn start_profiled_session(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: Rc<ThreadHead>,
        start: SessionStart,
        profile: Option<HostThreadProfile>,
    ) -> Result<ProviderSession> {
        let SessionStart { desired, resume_cursor, pending_turn_start, carry_goal, rewind, auto_compact_limits } = start;
        let adapter = self.adapter_for(head.adapter)?;
        // boxes: a box thread whose `launch.json` lost its box must never run its CLI here instead.
        if box_lost(runtime, &head) {
            return Err(Error::new(
                "This chat's project runs in a box, but the box this chat was launched with could not be read. Close the tab and open a new chat in the project.",
            ));
        }
        let resolving = (self.options.resolve_home)(ResolveHomeInput {
            thread_id: runtime.id.clone(),
            adapter: head.adapter,
            ref_id: head.ref_id.clone(),
            account_id: head.account_id.clone(),
            home: head.home,
        });
        let home = resolving.await?;
        let launch = runtime.launch.borrow().clone();
        let mut input = StartSessionInput::new(&*runtime.id, &*head.cwd, home, head.model_selection.clone(), head.runtime_mode);
        // The PROJECT ROOT, not the thread's `cwd`. OpenCode pools one `opencode serve` per project and keys that pool on this field;
        // omitting it silently keys the pool on `cwd` and a thread opened on a subdirectory spawns a second server for the same checkout.
        input.project_path = Some(head.project_path.clone());
        // The keyed server the daemon named at create, from `launch.json`, so a resumed thread lands on a server with the same key and env after a
        // restart or a handover.
        input.server_pool = launch.as_ref().and_then(|launch| launch.server_pool.clone());
        // The Agent Profile, also from `launch.json`: on every start (create, resume, a crash restart, a host restart's rehydrate, a switch).
        input.profile = profile.clone();
        // boxes: the box the CLI runs in, from `launch.json`.
        input.box_ = launch.as_ref().and_then(|launch| launch.box_.clone());
        input.title = Some(head.title.clone());
        input.auto_compact_limits = (!auto_compact_limits.is_empty()).then_some(auto_compact_limits);
        input.resume_cursor = resume_cursor.clone();
        // On EVERY start, so an adapter emits only real changes: a resumed provider repeating the goal the thread already shows is not one.
        input.known_goal = Some(self.known_goal_of(runtime));
        input.carry_goal = carry_goal.then_some(true);
        input.require_resume = rewind.is_some().then_some(true);
        // `project_history_if_empty` below reads the history right after the start; let the adapter overlap that read with its own start-up.
        input.prefetch_history = (resume_cursor.is_some() && runtime.history_pending.get()).then_some(true);
        let starting = match rewind {
            Some(target) if adapter.methods().start_rewound_session => adapter.start_rewound_session(input, target),
            _ => adapter.start_session(input),
        };
        let session = starting.await?;
        let prepared_dir = profile.map(|profile| profile.prepared_dir);
        *runtime.bound.borrow_mut() = Some(BoundSessionShape { shape: desired, session: session.clone(), prepared_dir });
        runtime.session_started_at.set(Some(self.now_ms()));
        let cursor = session.resume_cursor.clone().or_else(|| resume_cursor.clone());
        // The binding is written BEFORE the session is announced and before any history replay: a host that dies between the provider handing back a
        // cursor and `thread.session-set` landing must still find that cursor on the next boot.
        self.upsert_binding(
            runtime,
            ProviderSessionBindingPatch {
                adapter: Some(head.adapter),
                adapter_key: Some(Some(head.ref_id.clone())),
                runtime_mode: Some(Some(head.runtime_mode)),
                provider_instance_id: Some(Some(account_key_of(&head))),
                status: Some(session.status),
                resume_cursor: cursor.clone(),
                ..Default::default()
            },
        )
        .await;
        // A resumed thread whose log is empty must show the conversation it is resuming. Before the session is announced, not after: otherwise the
        // first live frames interleave with history and the timeline is scrambled.
        if resume_cursor.is_some() {
            self.project_history_if_empty(runtime, &adapter).await?;
        }
        let state = ThreadSessionState {
            status: map_session_status(session.status, pending_turn_start),
            resume_cursor: cursor,
            provider_thread_id: None,
            active_turn_id: session.active_turn_id.clone(),
            last_error: session.last_error.clone(),
            origin: rt::Origin::new(),
        };
        self.persist_session(runtime, state, PersistSessionOptions { fresh_cursor: session.resume_cursor.is_some(), ..Default::default() }).await?;
        self.ensure_workspace_overlay(runtime, &head);
        Ok(session)
    }

    /// Replay the provider's own history into the thread, once, for a thread that resumes from a cursor and has nothing of its own (`read_thread`).
    /// Everything it produces is stamped historical. Its own failure is never fatal: the reason lands as one activity row.
    pub(crate) async fn project_history_if_empty(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: &Rc<dyn AgentAdapter>) -> Result<()> {
        if !runtime.history_pending.replace(false) {
            return Ok(());
        }
        let head = self.require_head(runtime)?;
        let unavailable = |detail: String| ActivityInput {
            kind: "runtime.warning".to_owned(),
            tone: Some(ThreadActivityTone::Info),
            summary: "History not available for this provider".to_owned(),
            detail: Some(detail),
            ..Default::default()
        };
        if !adapter.methods().project_history {
            let detail = "This conversation was resumed, but the agent cannot replay what was said before. New messages appear here as usual.";
            return self.append_activity(runtime, unavailable(detail.to_owned())).await;
        }
        if let Err(error) = self.replay_history(runtime, adapter, &head, &unavailable).await {
            self.append_activity(runtime, unavailable(describe_failure(&error))).await?;
        }
        Ok(())
    }

    /// [`Self::project_history_if_empty`]'s reading and import. `unavailable`: the row that says why nothing was replayed.
    async fn replay_history(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        head: &ThreadHead,
        unavailable: &dyn Fn(String) -> ActivityInput,
    ) -> Result<()> {
        let deadline = DeadlineOptions::new(format!("history:{}", adapter.id()), AGENT_HOST_DEADLINES.session_open_ms);
        let snapshot = with_deadline(adapter.read_thread(&runtime.id), deadline).await?;
        let events = stamp_history_times(adapter.project_history(&snapshot)?, &head.created_at);
        if events.is_empty() {
            // An empty replay is not an empty conversation: say so, as above.
            let detail = "The agent replayed nothing for this conversation. New messages appear here as usual.";
            return self.append_activity(runtime, unavailable(detail.to_owned())).await;
        }
        let total = events.len() as i64;
        let forked = self.forked_references(head).await;
        let importing = |done: i64| HistoryImportProgress { phase: HistoryImportPhase::Importing, done, total: Some(total) };
        self.report_history_import(runtime, importing(0));
        *runtime.history_buffer.borrow_mut() = Some(Vec::new());
        let replayed: Result<()> = async {
            for (index, event) in events.into_iter().enumerate() {
                if index > 0 && index % HISTORY_IMPORT_PROGRESS_STEP == 0 {
                    self.report_history_import(runtime, importing(index as i64));
                }
                if !is_historical_runtime_event(&event) {
                    self.logger.warn(
                        "agent-host: a projected history event was not marked historical",
                        Some(json!({ "threadId": runtime.id, "type": event.event_type().as_str() }).into()),
                    );
                }
                self.ingestion.ingest(Rc::new(with_forked_references(event, &forked))).await?;
            }
            self.ingestion.flush_thread(&runtime.id).await
        }
        .await;
        // Whatever was translated lands, even when the replay failed part-way.
        let rest = runtime.history_buffer.borrow_mut().take().unwrap_or_default();
        self.append(runtime, rest).await?;
        replayed
    }

    /// What a native fork's parent rows lend the child's replayed calls and images, whose provider history never names the app or the image. Only what the
    /// child holds a copy of.
    pub(crate) async fn forked_references(self: &Rc<Self>, head: &ThreadHead) -> ForkedReferences {
        // The reference (`data.mcpApp`) is the adapter's, attached live, and so is Codex's own image (`data.imageRef`), so the parent's rows lend
        // theirs by call id (the provider's fork keeps its item ids). Read from the parent's fold at replay time: a parent deleted before the child's
        // first start, or a row its window no longer holds, lends nothing and the call replays as it was projected.
        let mut lent = ForkedReferences::default();
        let Some(lineage) = head.lineage.as_ref().filter(|lineage| lineage.relation == ThreadLineageRelation::Fork) else { return lent };
        let parent = match self.load_runtime(&lineage.parent_thread_id).await {
            Ok(parent) => parent,
            Err(error) => {
                self.logger.warn(
                    "agent-host: a fork's parent could not lend its MCP App and image rows",
                    Some(
                        json!({ "threadId": head.id, "parentThreadId": lineage.parent_thread_id, "error": describe_failure(&error) }).into(),
                    ),
                );
                return lent;
            }
        };
        let state = parent.state.borrow();
        if parent.deleted.get() || state.deleted {
            return lent;
        }
        for activity in state.activities.iter() {
            let payload = &activity.payload;
            let Some(call_id) = payload.get("toolUseId").and_then(Value::as_str) else { continue };
            if let Some(reference) = mcp_app_reference_of_activity_payload(payload) {
                lent.apps.insert(call_id.to_owned(), reference);
            }
            if payload.get("itemType").and_then(Value::as_str) == Some(IMAGE_GENERATION_ITEM_TYPE)
                && let Some(image) = image_tool_reference_of_activity_payload(payload)
            {
                lent.images.insert(call_id.to_owned(), image);
            }
        }
        lent
    }

    /// The host closed these requests itself: the adapter's own report of it is not a second row.
    pub(crate) fn remember_host_closures(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, request_ids: &[String]) {
        let mut closed = runtime.host_closed_requests.borrow_mut();
        for request_id in request_ids {
            closed.shift_remove(request_id);
            closed.insert(request_id.clone());
        }
        let extra = closed.len().saturating_sub(HOST_CLOSED_REQUESTS_LIMIT);
        closed.drain(..extra);
    }

    /// The event reports a closure the host already wrote. Forgets the id; so does a new request that reuses it.
    pub(crate) fn repeats_host_closure(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, event: &AppendableDomainEvent) -> bool {
        // Only a CANCELLATION repeats the host's closure (an approval's `decision: "cancel"`, a question with no answer: the adapters' echo, and
        // ingestion's `withdrawn` row): a real answer racing the Stop keeps its row. A new request under the same id is not the host's closure (ids may
        // be recycled, `pending`), and the adapter's answer on the wire is never touched: only its row is not written.
        let DomainEventBody::ThreadActivityAppended(appended) = &event.body else { return false };
        let payload = &appended.activity.payload;
        let Some(request_id) = payload.get("requestId").and_then(Value::as_str) else { return false };
        let forget = || runtime.host_closed_requests.borrow_mut().shift_remove(request_id);
        match appended.activity.activity_kind.as_str() {
            "approval.requested" | "user-input.requested" => {
                forget();
                false
            }
            "approval.resolved" => payload.get("decision").and_then(Value::as_str) == Some("cancel") && forget(),
            "user-input.resolved" => is_unanswered(payload.get("answers")) && forget(),
            _ => false,
        }
    }

    /// Cancel every pending request of the thread (`/interrupt`, `/session/stop`): the closing rows first.
    pub(crate) async fn settle_pending_requests(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        // Not a UI nicety: a transport that answers server requests inline on its read loop is blocked by an open prompt, so cancelling after the
        // interrupt RPC deadlocks Stop exactly when a card is open.
        let (approvals, questions): (Vec<String>, Vec<String>) = {
            let state = runtime.state.borrow();
            (
                state.pending.approvals.iter().map(|approval| approval.request_id.clone()).collect(),
                state.pending.user_inputs.iter().map(|question| question.request_id.clone()).collect(),
            )
        };
        if approvals.is_empty() && questions.is_empty() {
            return Ok(());
        }
        let adapter = self.head_of(runtime).and_then(|head| self.adapter(head.adapter));
        let created_at = self.clock.now_iso();
        let turn_id = self.current_session(runtime).active_turn_id;
        let cancelled = |request_id: &String, kind: CancelledRequestKind| {
            let activity = cancelled_request_activity(CancelledRequestInput {
                request_id: request_id.clone(),
                kind,
                turn_id: turn_id.clone(),
                created_at: created_at.clone(),
            });
            self.build_event.build(&runtime.id, ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }, about_request(&created_at, request_id))
        };
        let events = approvals
            .iter()
            .map(|request_id| cancelled(request_id, CancelledRequestKind::Approval))
            .chain(questions.iter().map(|request_id| cancelled(request_id, CancelledRequestKind::Question)))
            .collect();
        self.append(runtime, events).await?;
        // The adapter answers the provider and reports the cancel it is handed: the host's row above is the one closing row
        // (`repeats_host_closure`).
        self.remember_host_closures(runtime, &[approvals.as_slice(), questions.as_slice()].concat());
        let Some(adapter) = adapter else { return Ok(()) };
        // An answer that settled at once still takes a turn of the loop, as an `await` does, and so does the return to the caller: that is
        // the head start an adapter has to put its answers on the wire before the interrupt or the stop that follows.
        for request_id in &approvals {
            let answered = adapter.respond_to_approval(&runtime.id, request_id, ApprovalDecision::Cancel, ApprovalResponseOptions::default());
            if let Err(error) = answered.await {
                self.logger.warn("agent-host: failed to cancel a pending approval", Some((&error).into()));
            }
            rt::promise::after_microtasks(1).await;
        }
        for request_id in &questions {
            // Flagged as the host's cancel: `{}` alone is also what a user's empty answer looks like, and a provider with a cancel of its own (Grok)
            // must not be told the user answered nothing.
            let answered = adapter.respond_to_user_input(&runtime.id, request_id, Map::new(), UserInputResponseOptions { cancel: Some(true) });
            if let Err(error) = answered.await {
                self.logger.warn("agent-host: failed to cancel a pending question", Some((&error).into()));
            }
            rt::promise::after_microtasks(1).await;
        }
        rt::promise::after_microtasks(1).await;
        Ok(())
    }

    /// A turn ended: the blocking questions it left open can never be answered, and are dismissed. A message-mode one stays.
    pub(crate) async fn settle_stranded_questions(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<&str>) -> Result<()> {
        // A terminal turn cannot accept native-callback answers: the provider's request died with the turn, but the card would stay on screen, the
        // thread `waiting` and the composer blocked. A message-mode question may outlive its turn and still accept a later user message.
        // *T3: `ProviderRuntimeIngestion.ts:2330-2360`*.
        let Some(turn_id) = turn_id else { return Ok(()) };
        // Load-bearing: ingestion batches, so the request that opened moments ago may still be in its buffer when the terminal event arrives, and the
        // fold this reads would not yet know about it.
        self.ingestion.drain(IngestionDrainOptions::default()).await?;
        let stranded: Vec<String> = runtime
            .state
            .borrow()
            .pending
            .user_inputs
            .iter()
            .filter(|question| question.response_mode != Some(UserInputResponseMode::Message))
            .filter(|question| question.turn_id.as_ref().and_then(Option::as_deref) == Some(turn_id))
            .map(|question| question.request_id.clone())
            .collect();
        if stranded.is_empty() {
            return Ok(());
        }
        let created_at = self.clock.now_iso();
        let events = stranded
            .iter()
            .map(|request_id| {
                let activity = make_activity(MakeActivityInput {
                    id: format!("turn-end-dismiss:{turn_id}:{request_id}"),
                    tone: ThreadActivityTone::Info,
                    activity_kind: "user-input.resolved".to_owned(),
                    summary: "User input dismissed".to_owned(),
                    payload: json!({ "requestId": request_id }),
                    turn_id: Some(turn_id.to_owned()),
                    created_at: created_at.clone(),
                    status: None,
                });
                self.build_event.build(
                    &runtime.id,
                    ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() },
                    about_request(&created_at, request_id),
                )
            })
            .collect();
        self.append(runtime, events).await?;
        // The adapter is never answered here, so it may still hold the question and report its end later: when the provider says so, or at a Stop.
        self.remember_host_closures(runtime, &stranded);
        Ok(())
    }

    /// The user ends the thread's session: requests settled, its agent's work ended, the provider process stopped, `stopped` written.
    pub(crate) async fn stop_session_internal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        let Some(head) = self.head_of(runtime) else { return Ok(()) };
        let adapter = self.adapter(head.adapter);
        let watchdog = runtime.watchdog.borrow_mut().take();
        if let Some(watchdog) = watchdog {
            watchdog.stop();
        }
        // The user ended the session: nothing of it is to be continued, and no finished background work is handed over later either.
        self.drop_continuation_marker(runtime).await;
        self.drop_crash_resume(runtime).await;
        self.clear_pending_wake(runtime).await;
        // FIRST, before the host answers the session's cards: a card's cancel can end the provider, and an adapter that must read what its provider
        // started while it lives, or mark the end as the user's, does it now (Grok: `prepare_user_end`).
        if let Some(adapter) = &adapter
            && adapter.methods().prepare_user_end
            && adapter.has_session(&runtime.id)
            && let Err(error) = adapter.prepare_user_end(&runtime.id).await
        {
            self.logger.warn("agent-host: failed to prepare the user's end of the session", Some((&error).into()));
        }
        self.settle_pending_requests(runtime).await?;
        // The session stop command and a closed tab are the user ending the session: an adapter whose provider leaves its work running past its own
        // exit stops that work now, and only now (Grok).
        if let Some(adapter) = &adapter
            && adapter.has_session(&runtime.id)
            && let Err(error) = adapter.stop_session(&runtime.id, StopSessionOptions { ended_by_user: Some(true) }).await
        {
            let failed = ActivityInput {
                kind: "provider.session.stop.failed".to_owned(),
                summary: "Provider session stop failed".to_owned(),
                detail: Some(describe_failure(&error)),
                ..Default::default()
            };
            self.append_activity(runtime, failed).await?;
        }
        // And what EARLIER launches left running (a deploy, a restart or a crash ended them without the user), live session or not (Grok).
        if let Some(adapter) = &adapter
            && adapter.methods().sweep_ended_session
            && let Err(error) = adapter.sweep_ended_session(&runtime.id).await
        {
            self.logger.warn("agent-host: failed to sweep the work earlier launches left running", Some((&error).into()));
        }
        *runtime.bound.borrow_mut() = None;
        self.release_provider_threads(&runtime.id);
        self.liveness.clear(&runtime.id);
        if let Some(written) = self.sync_background_work_mark(runtime) {
            written.await;
        }
        // A session the user stopped, or a thread they deleted, which comes through here, is not a goal to resume. The stop wins over
        // a handover's mark the boot has not acted on yet, and over a deploy's hold, which is taken back with nothing resumed.
        let held_released = self.release_goal_hold_for_user(runtime);
        if runtime.resume_goal_after_restart.get() || held_released {
            runtime.resume_goal_after_restart.set(false);
            self.save_head_now(runtime).await;
        }
        let _ = self.ingestion.flush_thread(&runtime.id).await;
        Ok(())
    }
}

/// The session status the thread shows. A `ready` session with a turn start pending is `starting`, so the UI never shows idle between the restart and
/// the send.
pub(crate) fn map_session_status(status: ProviderSessionStatus, pending_turn_start: bool) -> ThreadSessionStatus {
    // *T3: `ProviderCommandReactor.ts:734-750`*.
    if pending_turn_start && status == ProviderSessionStatus::Ready { ThreadSessionStatus::Starting } else { status.into() }
}

/// A replayed history's events, each stamped before `created_at` in order, where the provider gave no time.
pub(crate) fn stamp_history_times(events: Vec<RuntimeEvent>, created_at: &str) -> Vec<RuntimeEvent> {
    // An adapter that reads a real timestamp out of its transcript keeps it: that is the honest answer and the only one that survives a sort. One
    // that stamps `now` would render a year-old conversation as having happened after the prompt the user just typed, so those rows are laid out on
    // a ramp of one millisecond each, ending just before the thread was created. An unparseable stamp is treated as missing: history that renders
    // at an approximate time beats no history.
    let Some(anchor_ms) = rt::date::parse_ms(created_at) else { return events };
    let total = events.len();
    events
        .into_iter()
        .enumerate()
        .map(|(index, mut event)| {
            if rt::date::parse_ms(&event.created_at).is_none_or(|own_ms| own_ms >= anchor_ms) {
                event.created_at = rt::date::iso(anchor_ms - (total - index) as i64);
            }
            event
        })
        .collect()
}

/// A replayed call's completion with the app its parent row named, or a replayed Codex image with its parent row's image; else as it was.
pub(crate) fn with_forked_references(event: RuntimeEvent, lent: &ForkedReferences) -> RuntimeEvent {
    let mut event = event;
    let item_id = event.item_id.clone();
    let RuntimeEventBody::ItemCompleted(payload) = &mut event.body else { return event };
    let Some(item_id) = item_id else { return event };
    let mut record = payload.data.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(app) = lent.apps.get(&item_id) {
        if !record.contains_key("mcpApp") {
            record.insert("mcpApp".to_owned(), rt::json::to_value(app));
            payload.data = Some(Value::Object(record));
        }
        return event;
    }
    if payload.item_type.as_str() == IMAGE_GENERATION_ITEM_TYPE
        && payload.status == Some(RuntimeItemStatus::Completed)
        && !record.contains_key("imageRef")
        && let Some(image) = lent.images.get(&item_id)
    {
        record.insert("imageRef".to_owned(), rt::json::to_value(image));
        // The projection's "not imported" note is about the image now shown.
        payload.detail = None;
        payload.data = Some(Value::Object(record));
    }
    event
}

/// The identity a session runs under, as `DesiredSessionShape::account_key` and the binding's `provider_instance_id` spell it.
fn account_key_of(head: &ThreadHead) -> String {
    format!("{}:{}", head.home, head.account_id)
}

/// boxes: the thread runs in a box, and its launch config no longer says how to reach it.
pub(crate) fn box_lost(runtime: &ThreadRuntime, head: &ThreadHead) -> bool {
    let launch = runtime.launch.borrow();
    launch.as_ref().is_some_and(|launch| launch.box_unreadable)
        || (head.box_id.is_some() && launch.as_ref().is_none_or(|launch| launch.box_.is_none()))
}

/// The profile `launch.json` names now, as [`profile_key_of`] spells it.
fn launch_profile_key(runtime: &ThreadRuntime) -> String {
    profile_key_of(runtime.launch.borrow().as_ref().and_then(|launch| launch.profile.as_ref()))
}

/// The envelope of a row that closes a request.
fn about_request(created_at: &str, request_id: &str) -> EventBuilderOptions {
    EventBuilderOptions {
        occurred_at: Some(created_at.to_owned()),
        metadata: DomainEventMetadata { request_id: Some(request_id.to_owned()), ..Default::default() },
        ..Default::default()
    }
}
