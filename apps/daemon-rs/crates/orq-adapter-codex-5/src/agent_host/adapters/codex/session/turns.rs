//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 724-1042, 3339-3350, 3423-3439): a turn sent or steered, the interrupt, and
//! the background work it closes.
use super::super::modes::{
    interaction_mode_to_collaboration_mode, normalise_skill_mentions, runtime_mode_to_thread_config, runtime_mode_to_turn_sandbox_policy,
};
use super::CodexSession;
use super::state::{object, required_str, resume_cursor};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{CodexPeer, is_no_active_turn_error};
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{codex_session_tools_context, codex_turn_hint_context};
use orq_adapters_1::agent_host::adapters::attachment_lines::{AttachmentPathLine, append_attachment_path_lines, plan_attachments};
use orq_agent_host_boxes_1::agent_host::adapter::SendTurnResult;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AttachmentRef, InteractionMode, ModelSelection, ProviderSessionStatus, RuntimeItemStatus};
use rt::{Promise, Result, json};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// How many children are interrupted at once.
const CHILD_INTERRUPT_CONCURRENCY: usize = 8;

/// A selection's option value, when it names a non-empty string.
pub(super) fn selected_option_of(selection: &ModelSelection, id: &str) -> Option<String> {
    let option = selection.options.iter().flatten().find(|entry| entry.id == id)?;
    option.value.as_str().filter(|value| !value.is_empty()).map(str::to_owned)
}

/// The same model, effort and service tier: what a turn would send Codex.
pub(super) fn same_turn_settings(a: &ModelSelection, b: &ModelSelection) -> bool {
    a.model == b.model && ["effort", "serviceTier"].iter().all(|id| selected_option_of(a, id) == selected_option_of(b, id))
}

/// [`CodexSession::send_turn`]'s input.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexSendTurnInput {
    pub input: String,
    pub attachments: Vec<AttachmentRef>,
    pub model_selection: Option<ModelSelection>,
    pub interaction_mode: InteractionMode,
    pub continuation: Option<bool>,
}
impl CodexSendTurnInput {
    /// A turn of `input` alone, in the default mode.
    pub fn text(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            attachments: Vec::new(),
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        }
    }
}

/// [`CodexSession::interrupt_turn`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodexInterruptOptions {
    /// Pause an active goal before anything else.
    pub pause_goal: bool,
}

impl CodexSession {
    /// Start a turn, or STEER the one already running. The answer's `resume_cursor` is always there: `{threadId}`.
    ///
    /// `turn/start` on a thread with an active turn injects into it and is neither an error nor a second turn (§4.1): the reply's turn id is the
    /// active one, which is why the returned id is taken from the response rather than minted here.
    pub fn send_turn(self: &Rc<Self>, input: CodexSendTurnInput) -> Promise<Result<SendTurnResult>> {
        let session = self.clone();
        rt::spawn(async move { session.start_or_steer(input).await })
    }

    /// Stop. Order matters and is the spec's, not the server's (§4.5): settle approvals, settle user inputs, interrupt every live child, then the
    /// parent's `turn/interrupt`.
    ///
    /// **Two shapes of Stop**, and the difference is the whole of R6's blocker:
    ///
    /// - *Turn-scoped*: `turn_id` names a turn. A no-op when that turn is no longer the active one (§4.1), so a Stop racing a settling turn cannot
    ///   kill the next one.
    /// - *Session-scoped*: no `turn_id`, which §6.2 uses for "stop the background work". Background work **outlives the turn that launched it**
    ///   (§3.1), so an early return when no turn is active left subagent fleets and watch loops running with nothing to close them, and the UI's
    ///   Stop sat on "Stopping…" for ever because the liveness registry never cleared.
    ///
    /// `pause_goal` is set by the adapter's `interrupt_turn`, which both the user's Stop and the host's turn watchdog go through: an active goal is
    /// paused before anything else (goals §6.2.4), so a goal whose turn stalls is interrupted AND paused. Before the settle too: a `cancel` ends the
    /// turn by itself (fixtures README obs. 3), and an active goal's next continuation starts the moment it does. [`Self::stop`] passes nothing: a
    /// deploy's drain-restart must let Codex continue the goal on resume. This session's own liveness watchdog passes nothing either, and never
    /// fires while the goal is active.
    pub fn interrupt_turn(self: &Rc<Self>, turn_id: Option<&str>, options: CodexInterruptOptions) -> Promise<Result<()>> {
        let (session, turn_id) = (self.clone(), turn_id.map(str::to_owned));
        rt::spawn(async move { session.interrupt(turn_id.as_deref(), options).await })
    }

    async fn start_or_steer(&self, input: CodexSendTurnInput) -> Result<SendTurnResult> {
        let peer = self.require_peer()?;
        let provider_thread_id = self.require_provider_thread_id()?;
        if let Some(selection) = input.model_selection {
            self.model_selection.replace(selection);
        }

        // Images by PATH, never base64 (§4.5). Everything else is a path line the agent reads itself, appended here, because the host forwards the
        // text verbatim (§4.6.9) and adds nothing of its own (`attachment_lines.rs`).
        let mut image_items = Vec::new();
        let mut path_lines = Vec::new();
        for planned in plan_attachments(&input.attachments, |attachment| matches!(attachment, AttachmentRef::Image(_)), None) {
            let path = (self.options.context.resolve_attachment_path)(&self.thread_id, planned.attachment.id()).await?;
            if planned.native {
                image_items.push(json!({ "type": "localImage", "path": path }));
            } else {
                path_lines.push(AttachmentPathLine { name: planned.path_label, path });
            }
        }
        // Forwarded verbatim except for the §4.6.8 skill-mention normalisation and the path-line suffix. The host does not validate a `/command`
        // against any catalog, does not rewrite it and does not block it: the CLI decides (§4.6.5 c).
        let text = append_attachment_path_lines(&normalise_skill_mentions(&input.input), &path_lines, None);
        let mut items = Vec::new();
        if !text.is_empty() {
            items.push(json!({ "type": "text", "text": text, "text_elements": [] }));
        }
        items.append(&mut image_items);

        let selection = self.model_selection.borrow().clone();
        let config = runtime_mode_to_thread_config(self.options.runtime_mode);
        let effort = selected_option_of(&selection, "effort");
        let service_tier = selected_option_of(&selection, "serviceTier");
        let launch = self.session_tools_launch();

        // The thread's MCP Apps' context (spec 2026-10-14 §3) rides beside the "Orquester" instruction block (design 2026-10-14 §1.4: additive
        // application context beside the user's input, never in it), never in place of it: the apps' keys are `mcp-app:<itemId>`, and the block's own
        // key is written last regardless.
        let mut additional_context = Map::new();
        let contexts = [
            self.additional_app_context(),
            codex_session_tools_context(launch.as_ref()).map(|context| json::to_value(&context)),
            codex_turn_hint_context(launch.as_ref(), &input.input).map(|context| json::to_value(&context)),
        ];
        for (key, entry) in contexts.iter().flatten().filter_map(Value::as_object).flatten() {
            additional_context.insert(key.clone(), json!({ "kind": entry["kind"], "value": entry["value"] }));
        }

        let params = object([
            ("threadId", Some(provider_thread_id.clone().into())),
            ("input", Some(items.into())),
            ("approvalPolicy", Some(json::to_value(&config.approval_policy))),
            // ALWAYS explicit, including on resume: omitting it keeps the thread's previous reviewer and leaves `auto_review` sticky (§4.4).
            ("approvalsReviewer", Some(json::to_value(&config.approvals_reviewer))),
            ("sandboxPolicy", Some(json::to_value(&runtime_mode_to_turn_sandbox_policy(self.options.runtime_mode)))),
            ("model", Some(selection.model.clone().into())),
            ("effort", effort.clone().map(Value::from)),
            ("serviceTier", service_tier.map(Value::from)),
            // Sent on EVERY turn, `{mode:"default"}` included: leaving it off does not return the thread to default and traps it in plan mode
            // forever (fixtures README observation 9).
            (
                "collaborationMode",
                Some(json::to_value(&interaction_mode_to_collaboration_mode(input.interaction_mode, &selection.model, effort.as_deref()))),
            ),
            ("additionalContext", contexts.iter().any(Option::is_some).then(|| additional_context.into())),
        ]);

        // Best-effort, before the turn (§4.5 "Turn"): an MCP server added to `~/.codex/config.toml` mid-session is otherwise not picked up until the
        // thread restarts (R3 finding 10). Awaited so the reload really precedes the turn, but never allowed to fail it: a server that cannot reload
        // its MCP config still runs the turn.
        if self.saw_mcp_server.get() {
            let options = DeadlineOptions::new("codex config/mcpServer/reload", AGENT_HOST_DEADLINES.probe_ms);
            let _ = with_deadline(peer.request_raw("config/mcpServer/reload", None), options).await;
        }

        let response = self.request_on(&peer, "turn/start", params, AGENT_HOST_DEADLINES.submit_ms).await?;

        // Steering reuses the ACTIVE turn id (§4.1): `turn/start` on a live turn injects into it and is neither an error nor a second turn, so the id
        // is read off the response rather than minted here, and the usage baseline is left alone, or a steered turn would report only the delta since
        // the steer.
        let turn_id = required_str(&response, &["turn", "id"])?.to_owned();
        let is_steering = self.active_turn_id.borrow().as_ref() == Some(&turn_id);
        let answer = SendTurnResult { turn_id: turn_id.clone(), resume_cursor: Some(resume_cursor(&provider_thread_id)) };

        // The response can land AFTER the turn has already finished: a fast turn completes on the notification stream while `turn/start`'s reply is
        // still in flight. Re-activating it would leave the active turn pointing at a settled one and the session stuck `running` for ever, with
        // `interrupt` unable to recover it (Q1 finding 3). A settled id is reported back to the caller unchanged; it is a real turn that really ran.
        if self.normaliser.has_settled(&turn_id) {
            return Ok(answer);
        }

        self.active_turn_id.replace(Some(turn_id.clone()));
        if !is_steering {
            let model = self.model_selection.borrow().model.clone();
            self.normaliser.note_turn_started(&turn_id, Some(&model), effort.as_deref());
        }
        self.set_status(ProviderSessionStatus::Running);
        self.note_activity();
        Ok(answer)
    }

    async fn interrupt(&self, turn_id: Option<&str>, options: CodexInterruptOptions) -> Result<()> {
        let active = self.active_turn_id.borrow().clone();
        if turn_id.is_some() && turn_id != active.as_deref() {
            // Turn-scoped and stale. Enforced HERE because the server answers a stale turn id with a hard `-32600 "no active turn to interrupt"`
            // (fixtures README observation 5).
            return Ok(());
        }

        if options.pause_goal {
            self.pause_goal_before_interrupt().await;
        }

        self.settle_pending_requests();

        let Some(peer) = self.peer.borrow().clone().filter(|peer| !peer.is_closed()) else {
            // The transport is gone, so nothing can be interrupted on the wire, but the live-work bookkeeping must still be closed out or it never
            // clears.
            self.stop_background_work();
            return Ok(());
        };

        let Some(active) = active else {
            // Session-scoped Stop with no running turn: the background work IS the thing being stopped (§6.2, R6 blocker).
            self.interrupt_children(&peer).await;
            self.stop_background_work();
            return Ok(());
        };
        // The settle above only RESOLVES the handlers; their replies are written on the following microtask. Without this the interrupt would reach the
        // wire first and the server would abandon the requests unanswered, which is exactly the leak §4.1's ordering exists to prevent.
        peer.when_server_requests_settled().await;

        // Step (3): every live CHILD turn first. Collab children are full threads, so interrupting only the parent leaves the fleet running and
        // spending tokens (§4.5 "Interrupt, in order"; R3 finding 4).
        self.interrupt_children(&peer).await;

        let params = json!({ "threadId": self.require_provider_thread_id()?, "turnId": active });
        let interrupted = self.request_on(&peer, "turn/interrupt", params, AGENT_HOST_DEADLINES.cancel_ms).await;
        let Err(error) = interrupted else { return Ok(()) };
        // ONLY "no active turn to interrupt" is benign: the turn settled underneath us, so the user's Stop achieved what they asked for. Clear the stale
        // id so the session does not stay `running` for ever (Q1 finding 3).
        //
        // Every other rejection goes to the host, to append as `provider.turn.interrupt.failed`. Swallowing the whole `CodexRpcError` class reports a
        // real failure as a successful Stop and marks the turn settled while the model keeps running and spending, and `-32600` is this server's
        // catch-all, so a malformed `turn/interrupt` of OURS arrives under the very same code (`13-error-envelopes.ndjson` case (c)).
        if !is_no_active_turn_error(&error) {
            return Err(error);
        }
        let stale = self.active_turn_id.borrow().as_ref() == Some(&active);
        if stale {
            self.active_turn_id.take();
            self.normaliser.note_turn_settled();
            self.disarm_liveness_watchdog();
            self.set_status(ProviderSessionStatus::Ready);
        }
        Ok(())
    }

    /// Close every live task with `task.completed {status:"stopped"}` (R6).
    ///
    /// This is what §3.1's background-liveness registry folds to drop the thread out of `backgroundLiveness`, and what the roster folds to
    /// `interrupted`. Without it a session-scoped Stop interrupts the fleet on the wire but leaves the host still believing work is live, so the tab
    /// keeps reading "working" and the UI's Stop never resolves.
    ///
    /// Idempotent: the registry is emptied, so a second Stop emits nothing.
    fn stop_background_work(&self) {
        // Close any tool row the abandoned work left spinning FIRST: calls before tasks, as the exit and the host's leftover closers order them: a call
        // never outlives the agent that ran it.
        for draft in self.normaliser.close_open_items(RuntimeItemStatus::Failed, None, None) {
            self.emit(draft);
        }
        self.close_live_tasks();
        // Then forget the agent bookkeeping so `has_subagents` and the child turns do not outlive the work, and the children's request bookkeeping with
        // it.
        self.normaliser.forget_agents();
        self.child_requests.take();
    }

    /// Interrupt every live collab child, bounded exactly as §4.5 states: 3 s per child, 10 s overall, concurrency 8. A child that answers `-32600 "no
    /// active turn to interrupt"` has already finished: swallowed.
    async fn interrupt_children(&self, peer: &Rc<CodexPeer>) {
        let children = self.normaliser.live_child_turns();
        if children.is_empty() {
            return;
        }
        let count = children.len().min(CHILD_INTERRUPT_CONCURRENCY);
        let queue = Rc::new(RefCell::new(VecDeque::from(children)));
        let worker = || {
            let (peer, queue) = (peer.clone(), queue.clone());
            async move {
                loop {
                    let next = queue.borrow_mut().pop_front();
                    let Some((child_thread_id, child_turn_id)) = next else { return };
                    let options =
                        DeadlineOptions::new(format!("codex child turn/interrupt {child_thread_id}"), AGENT_HOST_DEADLINES.interrupt_child_ms);
                    let params = json!({ "threadId": child_thread_id, "turnId": child_turn_id });
                    // A wedged or already-finished child must never stop the parent's interrupt: the runaway-fleet case is exactly when Stop has to work.
                    let _ = with_deadline(peer.request_raw("turn/interrupt", Some(params)), options).await;
                }
            }
        };
        let workers: Vec<_> = (0..count).map(|_| rt::spawn(worker())).collect();
        let options = DeadlineOptions::new("codex child interrupts", AGENT_HOST_DEADLINES.interrupt_all_ms);
        // When the overall bound expires, the parent's interrupt still goes out.
        let _ = with_deadline(
            async move {
                for worker in workers {
                    worker.await;
                }
                Ok(())
            },
            options,
        )
        .await;
    }

    /// The apps' context for `turn/start`, as untrusted entries; `None` when there is none.
    fn additional_app_context(&self) -> Option<Value> {
        let entries = (self.options.app_context.as_ref()?)();
        (!entries.is_empty()).then(|| entries.into_iter().map(|(key, value)| (key, json!({ "kind": "untrusted", "value": value }))).collect())
    }
}
