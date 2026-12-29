//! What else is done to a whole thread: rename, account and profile switch, notice, delete (orchestrator.ts 5444–5833).
use super::create::requested_profile;
use super::state::*;
use super::*;
use orq_agent_host_1::agent_host::services::DeleteThreadRefsInput;
use orq_agent_host_orchestration_1::agent_host::ingestion::text_boundary::head_of_text;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::{command_rejected, invalid_command};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::launch_config_from_request;
use orq_agent_host_orchestration_1::agent_host::orchestration::validate::require_command_id;
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{EventBuilderOptions, MakeActivityInput, describe_failure, make_activity};
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::{
    IdentitySwitchState, IdentitySwitchSubject, identity_switch_refusal, profile_key_of,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoalStatus, CommandReceiptStatus, IDENTITY_CHANGED_ACTIVITY_KIND, PROFILE_CHANGED_ACTIVITY_KIND, ThreadActivityAppendedPayload,
    ThreadActivityTone, ThreadDeletedPayload, ThreadMetaUpdatedPayload,
};
use rt::str16;
use serde_json::{Map, json};

/// `requireCommandId(requireBody(request))` of a request already read.
fn command_id_of(command_id: &str) -> Result<String> {
    Ok(require_command_id(&Map::from_iter([("commandId".to_owned(), Value::from(command_id))]))?)
}

fn accepted(command_id: &str) -> CommitReceipt {
    CommitReceipt { command_id: command_id.to_owned(), status: CommandReceiptStatus::Accepted, error: None }
}

impl Core {
    pub(crate) fn update_thread(self: &Rc<Self>, thread_id: &str, input: UpdateThreadInput) -> Promise<Result<CommandReceiptResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let queue = runtime.commands.clone();
            let renaming = move || async move {
                core.require_head(&runtime)?;
                let Some(title) = input.title.as_deref().filter(|title| !str16::trim(title).is_empty()) else {
                    return Err(invalid_command("title is required.").into());
                };
                if str16::len(title) > 300 {
                    return Err(invalid_command("title is too long.").into());
                }
                // A client-minted `rename:` id marks the user's OWN rename, which a provider retitle may never overwrite. The client's auto-seed from
                // the first message travels this same route but is not a rename: it carries no such id and leaves `title_manual` alone, so the
                // provider's generated name can still land. Without this split every real thread (they all get seeded) froze at the seed forever.
                let seeded = input.seed;
                let command_id = (!seeded).then(|| format!("rename:{}", core.ids.uuid()));
                let meta = ThreadMetaUpdatedPayload { title: Some(str16::trim(title).to_owned()), ..Default::default() };
                let event = core.build_event.build(&thread_id, meta, EventBuilderOptions { command_id, ..Default::default() });
                let result = core.commit(&runtime, vec![event], None).await?;
                if !seeded {
                    runtime.title_manual.set(true);
                }
                core.save_head_now(&runtime).await;
                Ok(CommandReceiptResponse { seq: result.seq })
            };
            queue.run(renaming).await
        })
    }

    /// "account changed", for a thread that already exists; on the command queue. Answers the receipt's `seq`.
    ///
    /// **`launch.json` is rewritten before the head is.** The host's `build_env` and `resolve_home` both prefer the launch config over the head's account
    /// (they have to, it is the daemon's resolved answer), so a head that moved first would name the new account while every relaunch kept the old home's
    /// credentials, silently billing the wrong identity. If the append then fails the launch config is rolled back, because the reverse (a launch config
    /// ahead of the head) is the same bug mirrored.
    ///
    /// Nothing is started here: the next `/turn` runs `ensure_session`, which sees the changed `account_key`, restarts with reason `"account"` and carries
    /// the resume cursor. A thread with no live session simply starts under the new identity, the same rule `/mode` follows.
    ///
    /// The same request switches the Agent Profile: `profile` absent keeps the thread's, null is Global, a profile is that one. A
    /// profile-only switch is NOT an account switch: the head's account and the binding's `provider_instance_id` stay, so the restart (reason `"profile"`,
    /// from the changed `profile_key`) carries the cursor and no goal. OpenCode takes a profile switch (`server_pool` moves it to the new profile's
    /// server) but still never an account switch.
    pub(crate) async fn apply_identity(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request: &SetThreadIdentityRequest,
        command_id: &str,
    ) -> Result<i64> {
        let head = self.require_head(runtime)?;
        let Some(account_id) = request.account_id.clone() else {
            return Err(invalid_command("accountId is required.").into());
        };
        let Some(home) = request.home else {
            return Err(invalid_command("home must be system or account.").into());
        };
        if home == AccountHomeKind::Account && account_id.is_empty() {
            return Err(invalid_command("An account home needs an account id.").into());
        }
        let requested = requested_profile(request.profile.as_ref(), request.profile_id.as_ref(), true)?;
        let account_changed = account_id != head.account_id || home != head.home;
        // One live session per thread, and OpenCode's is shared by every thread of the project and runs under the server's own identity: there is no
        // per-thread account to move. Its profile can move: that is a server key.
        if head.adapter == AgentAdapterId::Antigravity && account_changed {
            return Err(invalid_command("Antigravity uses the CLI login on this host.").into());
        }
        if head.adapter == AgentAdapterId::Opencode && account_changed {
            return Err(invalid_command("OpenCode threads always run under the server's own identity.").into());
        }
        let previous_launch = runtime.launch.borrow().clone();
        let previous_profile = previous_launch.as_ref().and_then(|launch| launch.profile.clone());
        let profile_requested = requested.is_some();
        let next_profile = requested.unwrap_or_else(|| previous_profile.clone());
        let next_profile_id = next_profile.as_ref().map(|profile| profile.profile_id.clone());
        // A launch config that lost or garbled the profile the log names is repaired by naming it again, so that counts as a change too.
        let profile_changed = profile_requested
            && (profile_key_of(next_profile.as_ref()) != profile_key_of(previous_profile.as_ref())
                || previous_launch.as_ref().is_some_and(|launch| launch.profile_unreadable)
                || next_profile_id != head.profile_id);
        if !account_changed && !profile_changed {
            // Unchanged: still a receipt and still a `{seq}`, so a retry of the same `command_id` is free, but no event, no activity and no restart.
            return Ok(self.commit(runtime, Vec::new(), Some(accepted(command_id))).await?.seq);
        }

        let session = self.current_session(runtime);
        let adapter = self.adapter(head.adapter);
        let (pending_request_count, goal_active) = {
            let state = runtime.state.borrow();
            let goal = state.goal.as_ref().and_then(Option::as_ref);
            let pending = state.pending.approvals.len() + state.pending.user_inputs.len();
            (pending, goal.is_some_and(|goal| goal.status == AgentGoalStatus::Active))
        };
        let switch = IdentitySwitchState {
            status: session.status,
            active_turn_id: session.active_turn_id,
            has_unsettled_turn: self.turn_is_active(runtime),
            pending_request_count,
            queued_turn_count: runtime.queued_turns.borrow().len(),
            compacting: runtime.compacting.borrow().is_some(),
            background_live: self.liveness.liveness(&runtime.id).is_some(),
            // In the summary's sense: only a goal continuing NOW blocks the switch. A stopped or errored session may switch (pausing a stopped
            // Codex session would itself resume it and start a goal turn) and `carry_goal` re-creates the goal on the new account; except one whose resume
            // mark is still pending (after a handover it may read `stopped` or `error`), which reads as continuing and is refused.
            goal_continuing: self.goal_continuing_now(runtime, &head, adapter.as_ref()),
            // A held goal continues too, but it is paused already: the refusal names the hold, and the user's own `/goal pause` that takes it
            // back. One the host has just set going again (`goal_just_resumed`) is not held: it gets the pause advice.
            goal_held_for_update: self.goal_held(runtime, adapter.as_ref()),
            // The daemon's busy switch stopped the work (pausing a continuing goal) or found a held goal, whose marks this switch
            // leaves on the head.
            busy_switch: request.busy_switch,
            goal_running: goal_active || self.goal_just_resumed(runtime, &head, adapter.as_ref()),
        };
        let subject = if account_changed { IdentitySwitchSubject::Accounts } else { IdentitySwitchSubject::Profiles };
        if let Some(refusal) = identity_switch_refusal(&switch, subject) {
            return Err(command_rejected(refusal).into());
        }

        // Every launch field the request carries replaces the old one, `server_pool` included; the profile is the one resolved above.
        let launch = launch_config_from_request(request, next_profile.clone());
        if let Err(error) = self.launch_configs.save(&runtime.id, &launch).await {
            // Refused, not warned: an unwritten launch config means the next child launches under the OLD credentials while the user is told otherwise.
            let what = if account_changed { "account" } else { "profile" };
            return Err(command_rejected(format!("Could not record the new {what} for this thread: {}", describe_failure(&error))).into());
        }
        *runtime.launch.borrow_mut() = Some(Rc::new(launch));

        let occurred_at = self.clock.now_iso();
        let switched = |kind: &str, summary: &str, payload: Value| {
            let activity = make_activity(MakeActivityInput {
                id: self.ids.event_id(),
                tone: ThreadActivityTone::Info,
                activity_kind: kind.to_owned(),
                summary: summary.to_owned(),
                payload,
                turn_id: None,
                created_at: occurred_at.clone(),
                status: None,
            });
            let options = EventBuilderOptions { occurred_at: Some(occurred_at.clone()), ..Default::default() };
            self.build_event.build(&runtime.id, ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }, options)
        };
        let meta = ThreadMetaUpdatedPayload {
            account_id: account_changed.then(|| account_id.clone()),
            home: account_changed.then_some(home),
            // `""` is Global on the log (`ThreadMetaUpdatedPayload`).
            profile_id: profile_changed.then(|| next_profile_id.clone().unwrap_or_default()),
            profile_revision: next_profile.as_ref().filter(|_| profile_changed).map(|profile| profile.revision.clone()),
            ..Default::default()
        };
        let options =
            EventBuilderOptions { command_id: Some(command_id.to_owned()), occurred_at: Some(occurred_at.clone()), ..Default::default() };
        let mut events = vec![self.build_event.build(&runtime.id, meta, options)];
        if account_changed {
            let mut payload = json!({ "accountId": account_id, "home": home });
            if !head.account_id.is_empty() {
                payload["previousAccountId"] = json!(head.account_id);
            }
            events.push(switched(IDENTITY_CHANGED_ACTIVITY_KIND, "Switched account", payload));
        }
        if profile_changed {
            let summary = if next_profile.is_some() { "Switched Agent Profile" } else { "Switched to Global" };
            let payload = json!({ "profileId": next_profile_id, "previousProfileId": head.profile_id });
            events.push(switched(PROFILE_CHANGED_ACTIVITY_KIND, summary, payload));
        }
        match self.commit(runtime, events, Some(accepted(command_id))).await {
            Ok(result) => {
                self.save_head_now(runtime).await;
                Ok(result.seq)
            }
            Err(error) => {
                *runtime.launch.borrow_mut() = previous_launch.clone();
                // A thread that had no readable launch.json is left without one.
                let rolled_back = match &previous_launch {
                    Some(previous) => self.launch_configs.save(&runtime.id, previous).await,
                    None => self.launch_configs.remove(&runtime.id).await,
                };
                if let Err(write_error) = rolled_back {
                    let message = format!("agent-host: failed to roll the launch config back for {}", runtime.id);
                    self.logger.warn(&message, Some((&write_error).into()));
                }
                Err(error)
            }
        }
    }

    pub(crate) fn set_identity(self: &Rc<Self>, thread_id: &str, request: SetThreadIdentityRequest) -> Promise<Result<SetThreadIdentityResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let queue = runtime.commands.clone();
            let switching = move || async move {
                let command_id = command_id_of(&request.command_id)?;
                // Receipt first, exactly as `command` does: a receipt only ever proves that one command was handled.
                let seq = match core.recorded_answer(&thread_id, &command_id).await? {
                    Some(seq) => seq,
                    None => match core.apply_identity(&runtime, &request, &command_id).await {
                        Ok(seq) => seq,
                        Err(error) => {
                            core.record_rejection(&runtime, &command_id, &error).await;
                            return Err(error);
                        }
                    },
                };
                // Every acceptance, a replayed receipt too, names the profile the thread has now.
                let profile_id = core.head_of(&runtime).and_then(|head| head.profile_id.clone());
                Ok(SetThreadIdentityResponse { seq, profile_id: Some(profile_id) })
            };
            queue.run(switching).await
        })
    }

    pub(crate) fn append_notice(self: &Rc<Self>, thread_id: &str, request: AppendThreadNoticeRequest) -> Promise<Result<CommandReceiptResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let queue = runtime.commands.clone();
            let noting = move || async move {
                let command_id = command_id_of(&request.command_id)?;
                if let Some(receipt) = core.receipt_of(&thread_id, &command_id).await? {
                    return Ok(CommandReceiptResponse { seq: receipt.seq });
                }
                core.require_head(&runtime)?;
                let summary = str16::trim(&request.summary);
                if summary.is_empty() {
                    return Err(invalid_command("summary is required.").into());
                }
                let detail = request.detail.as_deref().map(str16::trim).filter(|detail| !detail.is_empty());
                let occurred_at = core.clock.now_iso();
                let mut payload = json!({ "message": head_of_text(summary, 2_000) });
                if let Some(detail) = detail {
                    payload["detail"] = json!(head_of_text(detail, 4_000));
                }
                let activity = make_activity(MakeActivityInput {
                    id: core.ids.event_id(),
                    tone: ThreadActivityTone::Info,
                    activity_kind: "runtime.warning".to_owned(),
                    summary: head_of_text(summary, 200).into_owned(),
                    payload,
                    turn_id: None,
                    created_at: occurred_at.clone(),
                    status: None,
                });
                let options = EventBuilderOptions { occurred_at: Some(occurred_at), ..Default::default() };
                let event = core.build_event.build(&runtime.id, ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }, options);
                let result = core.commit(&runtime, vec![event], Some(accepted(&command_id))).await?;
                Ok(CommandReceiptResponse { seq: result.seq })
            };
            queue.run(noting).await
        })
    }

    /// Stops its session, writes `thread.deleted`, then frees everything of it: refs, ingestion's state, index rows, timers, its directory.
    pub(crate) fn delete_thread(self: &Rc<Self>, thread_id: &str) -> Promise<Result<()>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move { core.delete_thread_now(&thread_id).await })
    }

    async fn delete_thread_now(self: &Rc<Self>, thread_id: &str) -> Result<()> {
        // A fork still being cut has no log to delete yet, and writes one when the provider answers: the child is deleted once it is there.
        self.running_fork_settled(thread_id).await;
        let runtime = self.load_runtime(thread_id).await?;
        let head = self.head_of(&runtime);
        // The host settles pending requests, stops the provider child, prunes every checkpoint ref under the thread's prefix and removes the directory. A
        // closed tab whose record is gone is gone.
        let (core, on) = (self.clone(), runtime.clone());
        self.enqueue_stop(&runtime, effect(move || async move { core.stop_session_internal(&on).await })).await?;
        if let Some(head) = head {
            // One last frame for anything still watching this thread, before the log it would replay from stops existing.
            let deleted = ThreadDeletedPayload { deleted_at: self.clock.now_iso(), origin: rt::Origin::new() };
            let _ = self.append(&runtime, vec![self.build_event.build(thread_id, deleted, EventBuilderOptions::default())]).await;
            // A capture still running would publish its ref after the refs were deleted.
            runtime.captures.drain().await;
            // The store also calls `delete_thread_refs` through its own hook before it removes the directory (a failure there aborts the delete). Doing it
            // here too keeps the cascade honest for any store that has no hook wired; deleting refs under a prefix is idempotent.
            let refs = DeleteThreadRefsInput { thread_id: thread_id.to_owned(), cwd: head.cwd.clone() };
            if let Err(error) = self.checkpoints.delete_thread_refs(refs).await {
                self.logger.warn("agent-host: failed to prune checkpoint refs", Some((&error).into()));
            }
        }
        self.store.delete_thread(thread_id).await?;
        runtime.deleted.set(true);
        // The index's rows are a cache of a log that no longer exists (C). The `thread.deleted` above already reached it through `commit`; this is the
        // idempotent backstop for a thread whose head could not be read.
        if let Some(index) = self.index() {
            index.delete_thread(thread_id);
        }
        // The `thread.deleted` event above is the last frame every open stream gets; detach them so a stream that outlives this call cannot be published
        // into, and free the per-thread ingestion state: nothing else ever tells ingestion a thread is gone.
        runtime.subscribers.borrow_mut().clear();
        let watchdog = runtime.watchdog.borrow().clone();
        if let Some(watchdog) = watchdog {
            watchdog.stop();
        }
        self.ingestion.forget(thread_id).await?;
        self.release_provider_threads(thread_id);
        self.live_usage_limits.borrow_mut().shift_remove(thread_id);
        self.runtimes.borrow_mut().shift_remove(thread_id);
        self.loading_runtimes.borrow_mut().shift_remove(thread_id);
        if let Some(on_thread_deleted) = &self.options.on_thread_deleted {
            on_thread_deleted(thread_id);
        }
        Ok(())
    }
}
