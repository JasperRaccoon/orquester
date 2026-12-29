//! Thread creation and forks (orchestrator.ts 4745–5442).
use super::state::*;
use super::*;
use super::commit::ActivityInput;
use super::session::box_lost;
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::CopyPagesOptions;
use orq_agent_host_boxes_1::agent_host::adapter::{ForkConversationInput, ForkCut};
use orq_agent_host_orchestration_1::agent_host::ingestion::text_boundary::head_of_text;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::{AgentChatCommandError, command_rejected, invalid_command, thread_not_found};
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::{
    ContinuationTranscriptInput, FORK_TRANSCRIPT_MAX_BYTES, ForkTranscriptInput, build_continuation_transcript, build_fork_transcript, continuation_detail,
    parse_fork_continuation, resolve_fork_cut,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{launch_config_from_request, parse_host_thread_profile};
use orq_agent_host_orchestration_1::agent_host::orchestration::validate::{parse_model_selection, parse_runtime_mode};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{EventBuilderOptions, describe_failure};
use orq_agent_host_store_1::agent_host::orchestration::ownership::host_retiring;
use orq_agent_host_store_1::agent_host::orchestration::resume::{is_usable_conversation_id, resume_cursor_for};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HANDOFF_PREAMBLE_BYTES, HandoffBudgetInput, HandoffContextWindowInput, HandoffWindowSource, agent_adapter_label, agent_model_label,
    continuation_budget_bytes, handoff_budget_bytes, handoff_context_window,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, ForkHandoffSummary, HistoryImportPhase, HistoryImportProgress, ProviderSessionBindingPatch, ProviderSessionStatus, ThreadActivityTone,
    ThreadCreatedPayload, ThreadLineageRelation, ThreadSessionSetPayload, ThreadSessionState, ThreadSessionStatus, default_runtime_mode_for,
    html_render_reference_of_activity_payload, image_tool_reference_of_activity_payload, is_html_render_attachment_id,
    mcp_app_reference_of_activity_payload,
};
use orq_config_3::config_pkg::ForkHandoffRecord;
use rt::str16;
use serde_json::{Map, json};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadCreateFields, HostThreadProfile, HostThreadProfileFallback};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeMode, ThreadActivityItem, ThreadForkStrategy, ThreadLineage};

/// What [`Core::create_thread_now`] creates, resolved and validated by the caller.
pub(crate) struct CreateThreadInput {
    pub adapter_id: AgentAdapterId,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub home: AccountHomeKind,
    pub resume_cursor: Option<Value>,
    pub lineage: Option<ThreadLineage>,
    /// The thread's Agent Profile; `None` is Global.
    pub profile: Option<HostThreadProfile>,
    /// Runs after the create commits and before the eager session starts.
    pub after_create: Option<EffectTask>,
}

impl Core {
    pub(crate) fn create_thread(self: &Rc<Self>, request: CreateHostThreadRequest) -> Promise<Result<Rc<ThreadHead>>> {
        let core = self.clone();
        self.when_ready(move || async move {
            let thread_id = request.thread_id.clone();
            if thread_id.is_empty() {
                return Err(invalid_command("threadId is required.").into());
            }
            // Host updates: a retiring host takes no new thread (a repeat for one it still owns answers its head, as on any host).
            if core.ownership.retiring() && core.ownership.is_foreign(&thread_id) {
                return Err(host_retiring().into());
            }
            // Counted in flight for the whole creation, in the same step as the check above: a retire meanwhile keeps the new thread (its runtime is
            // headless until `thread.created`).
            let ownership = core.ownership.clone();
            ownership.track(&thread_id, rt::spawn(async move { core.create_thread_counted(request).await })).await
        })
    }

    /// [`Self::create_thread`] once the thread counts as in flight: everything that can refuse, then the create itself.
    async fn create_thread_counted(self: &Rc<Self>, request: CreateHostThreadRequest) -> Result<Rc<ThreadHead>> {
        let thread_id = request.thread_id.clone();
        let Some(adapter_id) = (self.options.adapter_for_ref_id)(&request.ref_id) else { return Err(no_chat_adapter(&request.ref_id)) };
        let profile = requested_profile(request.profile.as_ref(), request.profile_id.as_ref(), false)?.flatten();
        let runtime = self.load_runtime(&thread_id).await?;
        if runtime.state.borrow().head.is_some() {
            return self.require_head(&runtime);
        }
        let model_selection = parse_model_selection(request.model_selection.as_ref())?;
        let runtime_mode = match &request.runtime_mode {
            None => default_runtime_mode_for(&request.ref_id),
            chosen => parse_runtime_mode(chosen.as_ref())?,
        };
        let Some(home) = request.home else { return Err(invalid_command("home must be system or account.").into()) };

        let mut resume_cursor = None;
        if let Some(resume) = &request.resume {
            // The conversation may already be open in another tab. Resuming it there too would advance one provider cursor from two processes, and
            // what the user actually saw was a silent FRESH thread that remembered nothing. Refuse by name unless the adapter can fork it.
            let owner = self.owner_of_provider_thread(&resume.conversation_id).filter(|owner| *owner != thread_id);
            if let Some(owner) = owner {
                if self.adapter(adapter_id).is_none_or(|adapter| adapter.capabilities().supports_session_fork != Some(true)) {
                    // Titles default to the first prompt, which can be a whole paragraph.
                    let full_title =
                        self.runtime(&owner).and_then(|runtime| self.head_of(&runtime)).map_or_else(|| owner.clone(), |head| head.title.clone());
                    let owner_title =
                        if str16::len(&full_title) > 60 { format!("{}…", head_of_text(&full_title, 59)) } else { full_title };
                    let refusal = AgentChatCommandError::new(
                        AgentChatErrorCode::CommandRejected,
                        format!("That conversation is already open in \"{owner_title}\". Close that tab first, or open a new conversation."),
                    );
                    return Err(refusal.with_detail(json!({ "code": "RESUME_UNAVAILABLE", "ownerThreadId": owner })).into());
                }
                self.logger.info(
                    "agent-host: forking a conversation already open elsewhere",
                    Some(json!({ "threadId": thread_id, "ownerThreadId": owner }).into()),
                );
            }
            // Refused at creation rather than opening a fresh thread the user believes is their old one. The only route that answers this code.
            if !is_usable_conversation_id(&resume.conversation_id) {
                let refusal = AgentChatCommandError::new(
                    AgentChatErrorCode::InvalidCommand,
                    "This conversation cannot be resumed with the selected agent.",
                );
                return Err(refusal.with_detail(json!({ "code": "RESUME_UNAVAILABLE" })).into());
            }
            resume_cursor = Some(resume_cursor_for(adapter_id, &thread_id, &resume.conversation_id));
        }

        let input = CreateThreadInput {
            adapter_id,
            model_selection,
            runtime_mode,
            home,
            resume_cursor,
            // A delegate's parent, as the daemon checked it.
            lineage: request.lineage.clone(),
            profile,
            after_create: None,
        };
        self.create_thread_now(&runtime, &request.fields, input).await
    }

    /// The create itself, once everything that can refuse has run: the `thread.created` (+ a resume's `session-set`), the launch config, the
    /// binding a resume seeds, and a resume's eager session start with its history replay. Shared by create and fork: a native fork IS a create-time
    /// resume of the forked conversation.
    pub(crate) async fn create_thread_now(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request: &HostThreadCreateFields,
        input: CreateThreadInput,
    ) -> Result<Rc<ThreadHead>> {
        let thread_id = runtime.id.clone();
        let CreateThreadInput { adapter_id, model_selection, runtime_mode, home, resume_cursor, lineage, profile, after_create } = input;
        let launch = Rc::new(launch_config_from_request(request, profile.clone()));
        let occurred_at = self.clock.now_iso();
        let at = || EventBuilderOptions { occurred_at: Some(occurred_at.clone()), ..Default::default() };
        let mut events = vec![self.build_event.build(
            &thread_id,
            ThreadCreatedPayload {
                project_path: request.project_path.clone(),
                cwd: request.cwd.clone(),
                title: request.title.clone(),
                adapter: adapter_id,
                ref_id: request.ref_id.clone(),
                account_id: request.account_id.clone(),
                home,
                model_selection,
                runtime_mode,
                lineage,
                // The durable record of the profile (the fold's `head.profile_id`); `launch.json` below is what a launch reads.
                profile_id: profile.as_ref().map(|profile| profile.profile_id.clone()),
                profile_revision: profile.as_ref().map(|profile| profile.revision.clone()),
                // boxes: the durable record that the thread runs in one (`box_lost`).
                box_id: launch.box_.as_ref().map(|box_| box_.box_id.clone()),
                origin: rt::Origin::new(),
            },
            at(),
        )];
        if resume_cursor.is_some() {
            let session = ThreadSessionState { resume_cursor: resume_cursor.clone(), ..ThreadSessionState::new(ThreadSessionStatus::Idle) };
            events.push(self.build_event.build(&thread_id, ThreadSessionSetPayload { session, turn: None, origin: rt::Origin::new() }, at()));
        }
        // Persisted BEFORE the thread exists on the wire: the very first turn may start a session, and it must already see the launcher env.
        // A create whose config cannot be saved is refused: the chat would lose its box, profile and environment at the next host start.
        *runtime.launch.borrow_mut() = Some(launch.clone());
        if let Err(error) = self.launch_configs.save(&thread_id, &launch).await {
            *runtime.launch.borrow_mut() = None;
            return Err(error);
        }
        let committed = {
            let (core, runtime) = (self.clone(), runtime.clone());
            let commands = runtime.commands.clone();
            commands.run(move || async move { core.commit(&runtime, events, None).await })
        };
        committed.await?;
        runtime.history_pending.set(resume_cursor.is_some());
        self.save_head_now(runtime).await;
        if let Some(after_create) = after_create {
            after_create().await?;
        }
        if let Some(resume_cursor) = resume_cursor {
            // create-time resume: the binding is seeded here, not at the first session start, so a host that dies before the eager start still has the
            // cursor the tab was opened with.
            self.upsert_binding(
                runtime,
                ProviderSessionBindingPatch {
                    adapter: Some(adapter_id),
                    adapter_key: Some(Some(request.ref_id.clone())),
                    runtime_mode: Some(Some(runtime_mode)),
                    provider_instance_id: Some(Some(format!("{home}:{}", request.account_id))),
                    status: Some(ProviderSessionStatus::Stopped),
                    resume_cursor: Some(resume_cursor),
                    ..Default::default()
                },
            )
            .await;
            self.open_resumed_session(runtime);
        }
        self.require_head(runtime)
    }

    /// Open a resumed tab's session now, not on the first turn: history is read through a live provider session, so until one starts the tab stays
    /// blank, and history read by the first turn's would land under the user's new prompt. Queued on `effects`, so it neither delays the create's
    /// answer nor races a later turn's session start.
    fn open_resumed_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        // The tab's loading screen starts now, before the create answers, so the client's first stream already shows it rather than an empty thread.
        self.report_history_import(runtime, HistoryImportProgress { phase: HistoryImportPhase::Reading, done: 0, total: None });
        let opening = {
            let (core, runtime) = (self.clone(), runtime.clone());
            let effects = runtime.effects.clone();
            effects.run(move || async move { core.ensure_session(&runtime, EnsureSessionOptions::default()).await })
        };
        let (core, opened) = (self.clone(), runtime.clone());
        let settled = rt::spawn(async move {
            if let Err(error) = opening.await {
                // A resume that cannot open its session is reported by the turn that needs it; opening early is an optimisation, not a contract.
                let detail = describe_failure(&error);
                core.logger.info(
                    "agent-host: eager resume session did not open",
                    Some(json!({ "threadId": opened.id, "error": detail }).into()),
                );
                // But the tab must say so: without a row it showed an empty thread, as if the conversation had never existed (a signed-out account's
                // "Authentication required" was only in this log).
                let row = ActivityInput {
                    kind: "runtime.warning".to_owned(),
                    tone: Some(ThreadActivityTone::Info),
                    summary: "This conversation could not be opened".to_owned(),
                    detail: Some(detail),
                    ..Default::default()
                };
                let _ = core.append_activity(&opened, row).await;
            }
            // However the eager start went, the loading screen ends with it.
            if opened.history_import.get().is_some() {
                core.report_history_import(&opened, HistoryImportProgress { phase: HistoryImportPhase::Done, done: 0, total: Some(0) });
            }
        });
        // Counted in flight like every effect (host updates); `start_session` refuses a runtime this host has let go of meanwhile.
        self.ownership.track(&runtime.id, settled).detach();
    }

    /// Create `request.thread_id` as a fork of the parent, its conversation the parent's up to the fork point (`resolve_fork_cut`). The parent is only
    /// read. The adapter's native fork answers a cursor the child resumes; without one, or when it refuses, the child starts fresh and the parent's
    /// conversation waits in `fork-handoff.json` for its first message, a row saying so; nothing before the fork point is a fresh child with the lineage
    /// alone.
    pub(crate) fn fork_thread(self: &Rc<Self>, parent_thread_id: &str, request: ForkHostThreadRequest) -> Promise<Result<ForkHostThreadResponse>> {
        let core = self.clone();
        let parent_thread_id = parent_thread_id.to_owned();
        self.when_ready(move || async move {
            let thread_id = request.thread_id.clone();
            if thread_id.is_empty() || thread_id == parent_thread_id {
                return Err(invalid_command("threadId is required and must name a new thread.").into());
            }
            // Host updates: a fork creates a thread, which a retiring host does not; the child counts in flight for the whole fork (its runtime
            // is headless while the provider forks).
            if core.ownership.retiring() && core.ownership.is_foreign(&thread_id) {
                return Err(host_retiring().into());
            }
            let ownership = core.ownership.clone();
            let child = thread_id.clone();
            ownership.track(&thread_id, rt::spawn(async move { core.fork_thread_counted(&parent_thread_id, request, &child).await })).await
        })
    }

    /// A repeat answers the child it made; one in flight is waited for; `confirm_only` never creates.
    pub(crate) async fn fork_thread_counted(
        self: &Rc<Self>,
        parent_thread_id: &str,
        request: ForkHostThreadRequest,
        thread_id: &str,
    ) -> Result<ForkHostThreadResponse> {
        // One fork per child at a time: a repeat (the daemon's retry of an answer it lost, or its reconcile) that arrives while the first is still cutting
        // waits for it and gets its answer, never a second `thread.created` racing the first.
        self.running_fork_settled(thread_id).await;
        if request.confirm_only == Some(true) {
            let runtime = self.load_runtime(thread_id).await?;
            if !runtime.deleted.get()
                && !runtime.state.borrow().deleted
                && let Some(repeated) = self.repeated_fork(&runtime, parent_thread_id)
            {
                return Ok(repeated);
            }
            return Err(thread_not_found(thread_id).into());
        }
        let run = {
            let (core, parent, child) = (self.clone(), parent_thread_id.to_owned(), thread_id.to_owned());
            rt::spawn(async move { core.fork_thread_now(&parent, request, &child).await })
        };
        self.forks_in_flight.borrow_mut().insert(thread_id.to_owned(), run.clone());
        let answer = run.clone().await;
        self.forget_fork(thread_id, &run);
        answer
    }

    /// Once no fork of this child is being cut.
    pub(crate) async fn running_fork_settled(self: &Rc<Self>, thread_id: &str) {
        loop {
            let running = self.forks_in_flight.borrow().get(thread_id).cloned();
            let Some(running) = running else { return };
            let _ = running.clone().await;
            // Its own caller may not have run yet to take it out.
            self.forget_fork(thread_id, &running);
        }
    }

    /// Take a settled fork out of [`Core::forks_in_flight`], unless another took its place.
    fn forget_fork(self: &Rc<Self>, thread_id: &str, run: &Promise<Result<ForkHostThreadResponse>>) {
        let mut running = self.forks_in_flight.borrow_mut();
        if running.get(thread_id).is_some_and(|current| current.ptr_eq(run)) {
            running.shift_remove(thread_id);
        }
    }

    /// The answer of a fork of `parent_thread_id` that `runtime` already is; `None` when it is anything else.
    fn repeated_fork(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, parent_thread_id: &str) -> Option<ForkHostThreadResponse> {
        let head = self.head_of(runtime)?;
        let lineage = head.lineage.clone()?;
        if lineage.relation != ThreadLineageRelation::Fork || lineage.parent_thread_id != parent_thread_id {
            return None;
        }
        let strategy = self.recorded_fork_strategy(runtime);
        Some(ForkHostThreadResponse { head: (*head).clone(), strategy, lineage, handoff: None })
    }

    /// The parent loaded (another host's read in place), then [`Self::fork_from_parent`].
    pub(crate) async fn fork_thread_now(
        self: &Rc<Self>,
        parent_thread_id: &str,
        request: ForkHostThreadRequest,
        thread_id: &str,
    ) -> Result<ForkHostThreadResponse> {
        let Some(adapter_id) = (self.options.adapter_for_ref_id)(&request.ref_id) else { return Err(no_chat_adapter(&request.ref_id)) };
        // Host updates: a parent a retiring host still serves is read in place, never folded into this host, never written, and the child is
        // this host's own thread.
        let parent = if self.ownership.is_foreign(parent_thread_id) {
            self.build_runtime(parent_thread_id, true).await?
        } else {
            self.load_runtime(parent_thread_id).await?
        };
        let parent_head = self.head_of(&parent).filter(|_| !parent.deleted.get());
        let Some(parent_head) = parent_head else { return Err(thread_not_found(parent_thread_id).into()) };
        if !self.ownership.is_foreign(parent_thread_id) {
            return self.fork_from_parent(&parent, parent_head, adapter_id, request, thread_id).await;
        }
        self.foreign_parents.borrow_mut().insert(parent_thread_id.to_owned(), parent.clone());
        let forked = self.fork_from_parent(&parent, parent_head, adapter_id, request, thread_id).await;
        let mut reading = self.foreign_parents.borrow_mut();
        if reading.get(parent_thread_id).is_some_and(|current| Rc::ptr_eq(current, &parent)) {
            reading.shift_remove(parent_thread_id);
        }
        forked
    }

    pub(crate) async fn fork_from_parent(
        self: &Rc<Self>,
        parent: &Rc<ThreadRuntime>,
        parent_head: Rc<ThreadHead>,
        adapter_id: AgentAdapterId,
        request: ForkHostThreadRequest,
        thread_id: &str,
    ) -> Result<ForkHostThreadResponse> {
        let parent_thread_id = parent.id.as_str();
        // "Continue in another agent" (`continuation`): another adapter, or another account of this one. Without it a fork runs on its parent's agent,
        // exactly as before.
        let continuation = request.continuation.as_ref().and_then(|raw| parse_fork_continuation(&rt::json::to_value(raw)));
        let cross_agent = parent_head.adapter != adapter_id;
        if cross_agent && continuation.is_none() {
            return Err(invalid_command("A fork runs on its parent's agent.").into());
        }
        let runtime = self.load_runtime(thread_id).await?;
        // A child being deleted (or deleted, its log's last word `thread.deleted`) is never handed back for a repeated fork: refused while it goes. Once it
        // is gone its id is free: the daemon, which knows the tab was closed, refuses such a repeat before it gets here.
        if runtime.deleted.get() || runtime.state.borrow().deleted {
            return Err(invalid_command(format!("Thread '{thread_id}' was deleted.")).into());
        }
        if self.head_of(&runtime).is_some() {
            // The daemon's repeat of a fork it already asked for (its `commandId` names the child): the same answer, never a second fork. Anything else is
            // refused.
            return match self.repeated_fork(&runtime, parent_thread_id) {
                Some(repeated) => Ok(repeated),
                None => Err(invalid_command(format!("Thread '{thread_id}' already exists.")).into()),
            };
        }
        // The cut's own reading. The parent may be running: what the native attempt's waits let it write is read again below.
        let (turns, cut_items) = {
            let state = parent.state.borrow();
            (state.turns.clone(), state.items.clone())
        };
        let cut = resolve_fork_cut(&turns, &cut_items, &request.fork).map_err(|refusal| command_rejected(refusal.message))?;
        if cross_agent && request.model_selection.is_none() {
            return Err(invalid_command("modelSelection is required to continue in another agent.").into());
        }
        let model_selection = match &request.model_selection {
            None => parent_head.model_selection.clone(),
            chosen => parse_model_selection(chosen.as_ref())?,
        };
        let runtime_mode = match &request.runtime_mode {
            None if cross_agent && adapter_id == AgentAdapterId::Antigravity => default_runtime_mode_for(&request.ref_id),
            None => parent_head.runtime_mode,
            chosen => parse_runtime_mode(chosen.as_ref())?,
        };
        // A continuation's home is its own (another agent's, or another account's), never the parent's.
        let child_home = if continuation.is_some() { request.home } else { Some(parent_head.home) };
        let Some(child_home) = child_home else { return Err(invalid_command("home must be system or account.").into()) };
        // The child's Agent Profile: the parent's own (`launch.json`) unless the request names one, `null` for Global. The account is the parent's too, so
        // the parent's prepared directory is the child's. A continuation's agent or account is another, so the parent's prepared directory is not its own:
        // only a profile the request names applies, else Global.
        let requested = requested_profile(request.profile.as_ref(), request.profile_id.as_ref(), true)?;
        let parent_launch = parent.launch.borrow().clone();
        let child_profile = match &requested {
            None if continuation.is_some() => None,
            None => parent_launch.as_ref().and_then(|launch| launch.profile.clone()),
            Some(named) => named.clone(),
        };
        if continuation.is_none() && requested.is_none() && child_profile.is_none() && parent_head.profile_id.is_some() {
            // The parent names a profile its launch config lost: never fork it as Global.
            return Err(command_rejected("The parent chat's Agent Profile is not known to the agent host; choose a profile for the fork.").into());
        }
        if request.fields.box_.is_none() && box_lost(parent, &parent_head) {
            return Err(command_rejected("The box the parent chat runs in is not known to the agent host. Open a new chat in the project instead.").into());
        }
        // The daemon made the child Global because the parent's profile was deleted: its notice.
        let fallback = if requested == Some(None) { parse_profile_fallback(request.profile_fallback.as_ref()) } else { None };
        let source_model = str16::trim(&parent_head.model_selection.model).to_owned();
        let lineage = ThreadLineage {
            parent_thread_id: parent_thread_id.to_owned(),
            relation: ThreadLineageRelation::Fork,
            forked_from: cut.forked_from.clone(),
            created_at: self.clock.now_iso(),
            delegation_depth: None,
            agent_created: false,
            workflow_owned: false,
            // A continuation says where it came from: the lineage bar and the timeline name the agent.
            source_agent: continuation.is_some().then(|| parent_head.adapter.as_str().to_owned()),
            source_model: (continuation.is_some() && !source_model.is_empty() && str16::len(&source_model) <= 200).then(|| source_model.clone()),
            origin: rt::Origin::new(),
        };

        let retained_turn_ids: Vec<String> = cut.retained.iter().map(|turn| turn.turn_id.to_owned()).collect();
        let parent_box = || parent.launch.borrow().as_ref().and_then(|launch| launch.box_.clone());
        let mut strategy = ThreadForkStrategy::Empty;
        let mut resume_cursor = None;
        let mut native_failure = None;
        // A continuation is never native: another agent cannot read this one's conversation, and another account's home does not hold it (a resume identity
        // stays where it was made).
        if !cut.retained.is_empty()
            && continuation.is_none()
            && let Some(adapter) = self.adapter(adapter_id).filter(|adapter| adapter.methods().fork_conversation)
            && let Some(source_resume_cursor) = self.persisted_resume_cursor(parent, &parent_head)
        {
            let forked: Result<Value> = async {
                let resolving = (self.options.resolve_home)(ResolveHomeInput {
                    thread_id: parent_thread_id.to_owned(),
                    adapter: parent_head.adapter,
                    ref_id: parent_head.ref_id.clone(),
                    account_id: parent_head.account_id.clone(),
                    home: parent_head.home,
                });
                let home = resolving.await?;
                let child_launch = launch_config_from_request(&request.fields, None);
                let forking = adapter.fork_conversation(ForkConversationInput {
                    source_thread_id: parent_thread_id.to_owned(),
                    source_resume_cursor,
                    thread_id: thread_id.to_owned(),
                    project_path: request.project_path.clone(),
                    cwd: request.cwd.clone(),
                    home,
                    server_pool: child_launch.server_pool,
                    profile: child_profile.clone(),
                    // boxes: a box parent's conversation lives in its box; the fork is made there.
                    box_: child_launch.box_.or_else(parent_box),
                    cut: ForkCut { retained_turn_ids: retained_turn_ids.clone(), first_removed_turn_id: cut.first_removed_turn_id.clone() },
                });
                Ok(forking.await?.resume_cursor)
            }
            .await;
            match forked {
                Ok(cursor) => {
                    resume_cursor = Some(cursor);
                    strategy = ThreadForkStrategy::Native;
                }
                Err(error) => {
                    let failure = describe_failure(&error);
                    self.logger.warn(
                        "agent-host: native fork failed; handing the conversation over as a transcript",
                        Some(json!({ "threadId": thread_id, "parentThreadId": parent_thread_id, "error": failure }).into()),
                    );
                    native_failure = Some(failure);
                }
            }
        }
        let items = parent.state.borrow().items.clone();
        let mut transcript = None;
        let mut handoff = None;
        let source_snapshot = self.snapshots.get(parent_head.adapter);
        let source_name = source_snapshot.as_ref().and_then(|snapshot| snapshot.models.iter().find(|model| model.slug == source_model));
        let source_label =
            agent_model_label(agent_adapter_label(parent_head.adapter.as_str()), Some(source_name.map_or(source_model.as_str(), |model| &model.name)));
        let target_label = agent_adapter_label(adapter_id.as_str()).to_owned();
        // The child's model's window sizes its handoff: its catalogue entry's, else the parent's own reading when the child runs the very same model, else
        // the fallback (`handoff_context_window`).
        let target_snapshot = self.snapshots.get(adapter_id);
        let child_window = handoff_context_window(&HandoffContextWindowInput {
            target: Some(&model_selection),
            catalog: target_snapshot.as_ref().map(|snapshot| snapshot.models.as_slice()),
            same_agent: !cross_agent,
            source: HandoffWindowSource { model_selection: Some(&parent_head.model_selection), items: &items },
        });
        if let Some(continuation) = continuation.as_ref().filter(|_| !cut.retained.is_empty()) {
            let built = build_continuation_transcript(ContinuationTranscriptInput {
                items: &items,
                retained: &cut.retained,
                parent_thread_id,
                parent_title: &parent_head.title,
                source_label: &source_label,
                target_label: &target_label,
                git_status: continuation.git_status.as_deref(),
                budget_bytes: Some(continuation_budget_bytes(child_window)),
            });
            strategy = if built.is_some() { ThreadForkStrategy::Transcript } else { ThreadForkStrategy::Unavailable };
            if let Some(built) = built {
                transcript = Some(built.transcript);
                handoff = Some(built.summary);
            }
        } else if strategy != ThreadForkStrategy::Native && !cut.retained.is_empty() {
            transcript = build_fork_transcript(ForkTranscriptInput {
                items: &items,
                retained: &cut.retained,
                parent_title: &parent_head.title,
                budget_bytes: Some(handoff_budget_bytes(HandoffBudgetInput {
                    context_window: child_window.map(|window| window as f64),
                    reserved_bytes: Some(HANDOFF_PREAMBLE_BYTES),
                    cap_bytes: Some(FORK_TRANSCRIPT_MAX_BYTES),
                })),
            });
            strategy = if transcript.is_some() { ThreadForkStrategy::Transcript } else { ThreadForkStrategy::Unavailable };
        }

        // The child's rows, the parent's turns its history replay carries over first, are masked with the parent's secrets, never given them.
        if let Some(secrets) = &self.options.secrets {
            secrets.link(thread_id, parent_thread_id);
        }
        // On the head from its first save, so a repeated request answers it however long the child's timeline grows (`recorded_fork_strategy`).
        runtime.fork_strategy.set(Some(strategy));
        // boxes: the child runs where its parent's conversation lives, in the parent's box when the request (from a daemon that predates boxes) does not
        // name one.
        let mut child_request = request.fields.clone();
        if child_request.box_.is_none() {
            child_request.box_ = parent_box();
        }
        let row = forked_row(ForkedRow {
            parent_thread_id,
            parent_head: &parent_head,
            adapter_id,
            strategy,
            continued: continuation.is_some(),
            source_model: &source_model,
            source_label: &source_label,
            target_label: &target_label,
            handoff: handoff.as_ref(),
            native_failure: native_failure.as_deref(),
        });
        let after_create = {
            let (core, runtime, parent, thread_id) = (self.clone(), runtime.clone(), parent.clone(), thread_id.to_owned());
            let created_at = lineage.created_at.clone();
            effect(move || async move {
                if let Some(fallback) = fallback {
                    let mut payload = Map::new();
                    payload.insert("profileId".to_owned(), Value::Null);
                    payload.insert("previousProfileId".to_owned(), fallback.previous_profile_id.into());
                    payload.insert("reason".to_owned(), "profile-deleted".into());
                    let notice = ActivityInput {
                        kind: "runtime.warning".to_owned(),
                        tone: Some(ThreadActivityTone::Info),
                        summary: fallback.notice,
                        payload: Some(payload),
                        ..Default::default()
                    };
                    core.append_activity(&runtime, notice).await?;
                }
                if strategy == ThreadForkStrategy::Native {
                    let activities = parent.state.borrow().activities.clone();
                    core.copy_retained_pages(&parent.id, &thread_id, &activities, &retained_turn_ids).await;
                }
                if let Some(transcript) = transcript {
                    let record = ForkHandoffRecord {
                        version: 1,
                        parent_thread_id: parent.id.clone(),
                        transcript,
                        created_at,
                        delivered_turn_id: None,
                        extra: Default::default(),
                        key_order: Default::default(),
                    };
                    core.fork_handoffs.save(&thread_id, &record).await?;
                }
                if strategy == ThreadForkStrategy::Native {
                    return Ok(());
                }
                core.append_activity(&runtime, row).await
            })
        };
        let created = CreateThreadInput {
            adapter_id,
            model_selection,
            runtime_mode,
            home: child_home,
            resume_cursor,
            lineage: Some(lineage.clone()),
            profile: child_profile,
            after_create: Some(after_create),
        };
        let head = self.create_thread_now(&runtime, &child_request, created).await?;
        Ok(ForkHostThreadResponse { head: (*head).clone(), strategy, lineage, handoff })
    }

    /// The child's own copies of the HTML pages, app snapshots and images the retained turns' rows show. Best effort: a failure is logged.
    pub(crate) async fn copy_retained_pages(
        self: &Rc<Self>,
        parent_thread_id: &str,
        thread_id: &str,
        activities: &[Rc<ThreadActivityItem>],
        retained_turn_ids: &[String],
    ) {
        // Copied: every page a retained turn's row references, and every page no row of the parent's fold references any more: the window drops the OLDEST
        // rows first, and a fork keeps the oldest turns, so such a page belongs to a kept turn (one past the cut is swept from the child once its grace
        // ends). A transcript fork replays no rows, so names no page. A copy that fails costs the child its pages, never the fork.
        let mut named: IndexSet<String> = IndexSet::new();
        let mut kept: IndexSet<String> = IndexSet::new();
        for activity in activities {
            let payload = &activity.payload;
            let page = html_render_reference_of_activity_payload(payload).map(|page| page.attachment_id);
            let app = mcp_app_reference_of_activity_payload(payload).map(|app| app.attachment_id);
            let images = image_tool_reference_of_activity_payload(payload).map(|shown| shown.images).unwrap_or_default();
            let retained = activity.turn_id.as_ref().is_some_and(|turn_id| retained_turn_ids.contains(turn_id));
            for attachment_id in page.into_iter().chain(app).chain(images.into_iter().map(|image| image.attachment_id)) {
                if retained {
                    kept.insert(attachment_id.clone());
                }
                named.insert(attachment_id);
            }
        }
        // An image row's image when a retained turn's row shows it, or, no fold row naming it, when the parent's log names it as an
        // image reference: a row the window dropped, so one of the oldest, which a fork keeps (as a page no row names). An image the log names only as a
        // message's attachment is a pasted upload, never copied.
        let named = Rc::new(named);
        let unnamed = named.clone();
        let copying = self.store.copy_pages(
            parent_thread_id,
            thread_id,
            Rc::new(move |id: &str| kept.contains(id) || (!named.contains(id) && is_html_render_attachment_id(id))),
            CopyPagesOptions { or_logged_image: Some(Rc::new(move |id: &str| !unnamed.contains(id))) },
        );
        let Some(copying) = copying else { return };
        if let Err(error) = copying.await {
            self.logger.warn(
                "agent-host: a fork's pages could not be copied to the child",
                Some(json!({ "threadId": thread_id, "parentThreadId": parent_thread_id, "error": describe_failure(&error) }).into()),
            );
        }
    }

    /// How an existing fork was carried over, for a repeat's answer.
    pub(crate) fn recorded_fork_strategy(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> ThreadForkStrategy {
        // The strategy its head recorded; for a head an older build wrote, the one its `thread.forked` row recorded while the fold still holds it, else
        // `native`: the one strategy that writes no row (its history replay says it all).
        if let Some(strategy) = runtime.fork_strategy.get() {
            return strategy;
        }
        let state = runtime.state.borrow();
        state
            .activities
            .iter()
            .filter(|item| item.activity_kind == "thread.forked")
            .filter_map(|item| item.payload.get("strategy").and_then(Value::as_str).and_then(ThreadForkStrategy::from_name))
            .find(|strategy| *strategy != ThreadForkStrategy::Native)
            .unwrap_or(ThreadForkStrategy::Native)
    }
}

/// `ForkHostThreadRequest::profile_fallback`, its id and notice cut to length; `None` for a blank notice.
pub(crate) fn parse_profile_fallback(raw: Option<&HostThreadProfileFallback>) -> Option<HostThreadProfileFallback> {
    let raw = raw.filter(|raw| !str16::trim(&raw.notice).is_empty())?;
    Some(HostThreadProfileFallback {
        previous_profile_id: head_of_text(&raw.previous_profile_id, 128).into_owned(),
        notice: head_of_text(&raw.notice, 500).into_owned(),
    })
}

/// The Agent Profile a create, fork or identity request names: `None` when it names none (create: Global; fork: the parent's; identity: the thread's own),
/// `Some(None)` for an explicit Global (fork and identity only, `allow_global`), else the profile. `profile_id` is a mirror of the profile's id and may
/// only agree with it: one alone, or a profile that does not read, would otherwise launch the thread as Global, so it is refused.
pub(crate) fn requested_profile(
    profile: Option<&Option<HostThreadProfile>>,
    profile_id: Option<&Option<String>>,
    allow_global: bool,
) -> Result<Option<Option<HostThreadProfile>>> {
    match profile {
        None if profile_id.is_some() => Err(invalid_command("profileId needs the prepared profile (profile) beside it.").into()),
        None => Ok(None),
        Some(None) if !allow_global => Err(invalid_command("profile must be an object; omit it for Global.").into()),
        Some(None) if profile_id.is_some_and(Option::is_some) => Err(invalid_command("profileId does not match profile.").into()),
        Some(None) => Ok(Some(None)),
        Some(Some(raw)) => {
            let Some(profile) = parse_host_thread_profile(&rt::json::to_value(raw)) else {
                return Err(invalid_command("profile must carry a profileId, a revision and an absolute preparedDir.").into());
            };
            if profile_id.is_some_and(|named| named.as_ref() != Some(&profile.profile_id)) {
                return Err(invalid_command("profileId does not match profile.").into());
            }
            Ok(Some(Some(profile)))
        }
    }
}

fn no_chat_adapter(ref_id: &str) -> Error {
    invalid_command(format!("Registry entry '{ref_id}' has no chat adapter.")).into()
}

/// What [`forked_row`] words.
struct ForkedRow<'a> {
    parent_thread_id: &'a str,
    parent_head: &'a ThreadHead,
    adapter_id: AgentAdapterId,
    strategy: ThreadForkStrategy,
    /// "Continue in another agent".
    continued: bool,
    source_model: &'a str,
    source_label: &'a str,
    target_label: &'a str,
    handoff: Option<&'a ForkHandoffSummary>,
    native_failure: Option<&'a str>,
}

/// The child's `thread.forked` row: where it came from and how its conversation was carried over. A native fork writes none.
fn forked_row(fork: ForkedRow<'_>) -> ActivityInput {
    let title = &fork.parent_head.title;
    let mut payload = Map::new();
    payload.insert("parentThreadId".to_owned(), fork.parent_thread_id.into());
    payload.insert("strategy".to_owned(), fork.strategy.as_str().into());
    let (summary, detail) = if fork.continued {
        let mut continuation = Map::new();
        continuation.insert("sourceAgent".to_owned(), fork.parent_head.adapter.as_str().into());
        if !fork.source_model.is_empty() {
            continuation.insert("sourceModel".to_owned(), fork.source_model.into());
        }
        continuation.insert("sourceLabel".to_owned(), fork.source_label.into());
        continuation.insert("sourceTitle".to_owned(), title.as_str().into());
        continuation.insert("targetAgent".to_owned(), fork.adapter_id.as_str().into());
        if let Some(handoff) = fork.handoff {
            continuation.insert("handoff".to_owned(), rt::json::to_value(handoff));
        }
        payload.insert("continuation".to_owned(), Value::Object(continuation));
        (format!("Continued from \"{title}\" ({})", fork.source_label), continuation_detail(fork.strategy, fork.handoff, fork.target_label))
    } else {
        let detail = match (fork.strategy, fork.native_failure) {
            (ThreadForkStrategy::Transcript, Some(failure)) => format!(
                "The agent could not fork the conversation itself ({failure}), so the conversation so far is handed to it with your first message."
            ),
            (ThreadForkStrategy::Transcript, None) => {
                "This agent has no fork of its own, so the conversation so far is handed to it with your first message.".to_owned()
            }
            (ThreadForkStrategy::Unavailable, failure) => format!(
                "The conversation before this point could not be carried over{}: its messages are no longer held here, so the agent starts fresh.",
                failure.map(|failure| format!(" ({failure})")).unwrap_or_default()
            ),
            _ => "Forked before the first message: the agent starts fresh.".to_owned(),
        };
        (format!("Forked from \"{title}\""), detail)
    };
    ActivityInput {
        kind: "thread.forked".to_owned(),
        tone: Some(ThreadActivityTone::Info),
        summary,
        detail: Some(detail),
        payload: Some(payload),
        ..Default::default()
    }
}
