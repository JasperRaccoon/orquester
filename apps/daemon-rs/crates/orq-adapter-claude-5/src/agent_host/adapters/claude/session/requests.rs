//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 126-131, 251-278, 1728-1761, 1771-2139, 3026-3030): the approval surface
//! (`canUseTool`), questions, the resume dialog, and their answers.
use super::super::async_queue::create_deferred;
use super::super::decisions::{PermissionResultForDecisionInput, claude_approval_presentation, permission_result_for_decision};
use super::ClaudeSession;
use super::state::{PendingApproval, PendingUserInput};
use claude_sdk::{CanUseTool, CanUseToolOptions, DialogOptions, OnUserDialog, PermissionResult, UserDialogRequest, UserDialogResult};
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{classify_request_type, summarize_tool_request};
use orq_adapter_claude_2::agent_host::adapters::claude::questions::{build_ask_user_question_reply, parse_ask_user_question_input};
use orq_adapter_claude_2::agent_host::adapters::claude::session_tools::is_claude_session_tool;
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::{
    ClaudeProposedPlan, ClaudeRequestOpened, ClaudeRequestResolved, ClaudeUserInputRequested, ClaudeUserInputResolved, extract_exit_plan_mode_plan,
};
use orq_agent_host_boxes_1::agent_host::adapter::ApprovalResponseOptions;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, RuntimeEvent, RuntimeEventRawSource, RuntimeMode};
use orq_config_3::config_pkg::IdleCompactionMode;
use rt::abort::AbortSignal;
use rt::{Error, Result, intl, json, num, str16};
use serde_json::{Map, Value, json};
use std::rc::Rc;

/// The fixed message `ExitPlanMode` is always denied with: the plan is a client-owned card, never the SDK's gate (§4.5).
const EXIT_PLAN_MODE_DENY_MESSAGE: &str =
    "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.";

/// The denial of a cancelled question.
const CANCELLED_MESSAGE: &str = "User cancelled tool execution.";

/// One question card's request.
struct AskUserQuestion {
    tool_input: Map<String, Value>,
    signal: AbortSignal,
    tool_use_id: Option<String>,
    request_id: String,
}

impl ClaudeSession {
    /// The SDK's `canUseTool`: holds no session that is gone. The SDK awaits it where it calls it, so it starts at the call; a `spawn` around it
    /// would cost the answer a turn of the loop.
    pub(super) fn can_use_tool_callback(&self) -> CanUseTool {
        let me = self.me.clone();
        Rc::new(move |tool_name, tool_input, options| {
            let session = me.upgrade();
            Box::pin(async move {
                Ok(Some(match session {
                    Some(session) => session.can_use_tool(tool_name, tool_input, options).await,
                    None => PermissionResult::deny("The Claude session is no longer running."),
                }))
            })
        })
    }

    /// The SDK's `onUserDialog`, likewise.
    pub(super) fn on_user_dialog_callback(&self) -> OnUserDialog {
        let me = self.me.clone();
        Rc::new(move |request, options| {
            let session = me.upgrade();
            Box::pin(async move {
                match session {
                    Some(session) => Ok(session.on_user_dialog(request, options).await),
                    None => Ok(None),
                }
            })
        })
    }

    async fn can_use_tool(&self, tool_name: String, tool_input: Value, options: CanUseToolOptions) -> PermissionResult {
        if self.closed.get() {
            return PermissionResult::deny("The Claude session is no longer running.");
        }
        let tool_use_id = Some(options.tool_use_id.clone()).filter(|id| !id.is_empty());

        if tool_name == "AskUserQuestion" {
            let (signal, request_id) = (options.signal, options.request_id);
            let tool_input = json::record(Some(&tool_input)).cloned().unwrap_or_default();
            let answer = self.handle_ask_user_question(AskUserQuestion { tool_input, signal, tool_use_id, request_id }).await;
            // One turn of the loop more than an approval, as the TypeScript's nested promise takes: a Stop's interrupt can go out in between.
            rt::promise::after_microtasks(1).await;
            return answer;
        }

        // Session tools are pre-approved in every mode (design 2026-10-14 §1.3): `allowedTools` already covers them, this is the belt to its
        // braces. Only the tools this session attached, never a user's own server's that happen to share its name.
        let session_tool_names = self.session_tool_names.borrow().clone();
        if is_claude_session_tool(&tool_name, &session_tool_names()) {
            return PermissionResult::allow(tool_input);
        }

        if tool_name == "ExitPlanMode" {
            if let Some(plan) = extract_exit_plan_mode_plan(Some(&tool_input)) {
                self.emit(self.normalizer.proposed_plan_completed(ClaudeProposedPlan {
                    plan_markdown: plan.plan_markdown,
                    tool_use_id,
                    plan_file_path: plan.plan_file_path,
                    source: RuntimeEventRawSource::ClaudeSdkPermission,
                    method: "canUseTool/ExitPlanMode".to_owned(),
                    payload: json!({ "toolName": tool_name, "input": tool_input }),
                }));
            }
            return PermissionResult::deny(EXIT_PLAN_MODE_DENY_MESSAGE);
        }

        if self.options.runtime_mode == RuntimeMode::FullAccess {
            // Allow with no event at all: nothing is written to the timeline (§4.3).
            return PermissionResult::allow(tool_input);
        }

        let request_id = self.request_key(&options.request_id);
        let existing = self.pending_approvals.borrow().get(&request_id).cloned();
        let (pending, opened) = match existing {
            // Idempotent per request id: the first card stays, and this delivery waits on the same decision.
            Some(existing) => (existing, false),
            None => (self.open_approval(request_id, &tool_name, &tool_input, tool_use_id, &options), true),
        };

        let (decision, response) = pending.decided.promise().await;
        if opened {
            self.note_activity();
        }
        permission_result_for_decision(PermissionResultForDecisionInput {
            suggestions: pending.suggestions.as_deref(),
            redirect: response.redirect == Some(true),
            feedback: response.feedback.as_deref(),
            ..PermissionResultForDecisionInput::new(decision, &tool_name, &tool_input)
        })
    }

    /// Show an approval card; the answer settles [`PendingApproval::decided`].
    fn open_approval(
        &self,
        request_id: String,
        tool_name: &str,
        tool_input: &Value,
        tool_use_id: Option<String>,
        options: &CanUseToolOptions,
    ) -> PendingApproval {
        let request_type = classify_request_type(tool_name);
        let trimmed = |text: &Option<String>| text.as_deref().map(str16::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        // The provider's own one-line summary beats anything reconstructed here.
        let detail = trimmed(&options.description)
            .unwrap_or_else(|| summarize_tool_request(tool_name, json::record(Some(tool_input)).unwrap_or(&Map::new())));

        // Why Claude asked, and whether it allows a standing grant for it.
        let presentation = claude_approval_presentation(&detail, options);

        // A subagent's request (the Task tool's agent): a message sent over it is its answer, so it is said whose it is. The call's owner while it
        // is in flight, else the SDK's own word for it.
        let owner = tool_use_id.as_deref().and_then(|id| self.normalizer.tool_use_owner(id));
        let requesting_agent_id = owner.or_else(|| trimmed(&options.agent_id));

        let pending = PendingApproval {
            request_id: request_id.clone(),
            request_type,
            tool_name: tool_name.to_owned(),
            tool_input: tool_input.clone(),
            tool_use_id: tool_use_id.clone(),
            suggestions: options.suggestions.clone(),
            decided: create_deferred(),
        };
        self.pending_approvals.borrow_mut().insert(request_id.clone(), pending.clone());

        self.emit(vec![self.normalizer.request_opened(ClaudeRequestOpened {
            request_id: request_id.clone(),
            request_type,
            detail: Some(detail),
            reason: presentation.reason,
            requesting_agent_id,
            tool_name: tool_name.to_owned(),
            tool_input: tool_input.clone(),
            tool_use_id,
            options: presentation.options,
            app_name: options.mcp_server.as_ref().map(|server| server.name.clone()).filter(|name| !name.is_empty()),
        })]);
        // A pending request pauses the liveness watchdog: a turn waiting on a human is not a stalled turn (§3.1).
        self.note_activity();

        // The CLI withdrew it: nobody answered.
        self.on_withdrawn(&options.signal, move |session| {
            let Some(open) = session.pending_approvals.borrow_mut().shift_remove(&request_id) else { return };
            let resolved = session.withdraw_approval(open);
            session.emit(vec![resolved]);
        });
        pending
    }

    /// Run `withdraw` when `signal` aborts: at once when it already has, as it may have while the card was emitted.
    fn on_withdrawn(&self, signal: &AbortSignal, withdraw: impl Fn(&ClaudeSession) + 'static) {
        if signal.aborted() {
            withdraw(self);
            return;
        }
        let me = self.me.clone();
        signal.on_abort(move |_| {
            if let Some(session) = me.upgrade() {
                withdraw(&session);
            }
        });
    }

    /// Settle a card nobody answered with `cancel`; answers its resolution.
    fn withdraw_approval(&self, open: PendingApproval) -> RuntimeEvent {
        open.decided.resolve((ApprovalDecision::Cancel, ApprovalResponseOptions::default()));
        self.normalizer.request_resolved(ClaudeRequestResolved {
            request_id: open.request_id,
            request_type: open.request_type,
            decision: ApprovalDecision::Cancel,
            tool_use_id: open.tool_use_id,
            withdrawn: true,
        })
    }

    /// Settle a question nobody answered; answers its resolution.
    fn withdraw_user_input(&self, open: PendingUserInput) -> RuntimeEvent {
        open.answered.resolve(None);
        self.normalizer.user_input_resolved(ClaudeUserInputResolved {
            request_id: open.request_id,
            answers: Map::new(),
            tool_use_id: open.tool_use_id,
            withdrawn: true,
        })
    }

    /// Settle every parked request with `cancel`, and report each resolution, `withdrawn`: nobody answered it, so it reads "Request cancelled" /
    /// "Question cancelled", never "Approval resolved" / "User input submitted".
    pub(super) fn cancel_pending_requests(&self) -> Vec<RuntimeEvent> {
        let mut events: Vec<RuntimeEvent> = Vec::new();
        for (_, open) in self.pending_approvals.take() {
            events.push(self.withdraw_approval(open));
        }
        for (_, open) in self.pending_user_inputs.take() {
            events.push(self.withdraw_user_input(open));
        }
        events
    }

    /// Redelivered SDK requests share their original card; a request without an id gets a new key.
    fn request_key(&self, request_id: &str) -> String {
        let trimmed = str16::trim(request_id);
        if trimmed.is_empty() { self.options.context.ids.uuid() } else { trimmed.to_owned() }
    }

    async fn handle_ask_user_question(&self, input: AskUserQuestion) -> PermissionResult {
        let AskUserQuestion { tool_input, signal, tool_use_id, request_id } = input;
        let parsed = parse_ask_user_question_input(&tool_input);
        if let Some(duplicate) = parsed.duplicate_question_text {
            // The answer key is the question text, so two identical questions in one request are indistinguishable. Refuse rather than answer one
            // of them.
            let message = format!("Claude asked two questions with the same text (\"{duplicate}\"), which cannot be answered unambiguously.");
            self.emit(vec![self.normalizer.warning(&message, None, None)]);
            return PermissionResult::deny(
                "Two of those questions have identical text, which the answer format cannot distinguish. Ask them one at a time.",
            );
        }

        let request_id = self.request_key(&request_id);
        // Idempotent per request id, like the approval path: the SDK redelivers a request whose response was lost in a transport gap, and a second
        // entry would park the first control request forever (nothing could reach its deferred any more) and open a second question card.
        let existing = self.pending_user_inputs.borrow().get(&request_id).map(|open| open.answered.clone());
        let opened = existing.is_none();
        let answered = existing.unwrap_or_else(|| {
            let answered = create_deferred();
            let pending = PendingUserInput {
                request_id: request_id.clone(),
                tool_input: Value::Object(tool_input.clone()),
                tool_use_id: tool_use_id.clone(),
                answered: answered.clone(),
            };
            self.pending_user_inputs.borrow_mut().insert(request_id.clone(), pending);
            self.emit(vec![self.normalizer.user_input_requested(ClaudeUserInputRequested {
                request_id: request_id.clone(),
                questions: parsed.questions,
                tool_input: Value::Object(tool_input.clone()),
                tool_use_id,
            })]);
            self.note_activity();
            // The CLI withdrew it: nobody answered.
            self.on_withdrawn(&signal, move |session| {
                let Some(open) = session.pending_user_inputs.borrow_mut().shift_remove(&request_id) else { return };
                let resolved = session.withdraw_user_input(open);
                session.emit(vec![resolved]);
            });
            answered
        });

        let answers = answered.promise().await;
        if opened {
            self.note_activity();
        }
        match answers {
            None => PermissionResult::deny(CANCELLED_MESSAGE),
            Some(answers) => PermissionResult::allow(json::to_value(&build_ask_user_question_reply(&tool_input, &answers))),
        }
    }

    /// The CLI's "this resume is old, compact it?" dialog, turned into an ordinary question so the same card answers it (§4.5).
    async fn on_user_dialog(&self, request: UserDialogRequest, options: DialogOptions) -> Option<UserDialogResult> {
        if request.dialog_kind != "resume_return" {
            // `None`, never `Cancelled`. The SDK's contract is explicit: a host that receives a kind it did not declare MUST NOT answer it:
            // `cancelled` is a real settlement, read as the user dismissing the dialog, and in a multi-client session that would dismiss it for
            // everyone. `None` leaves it pending for a host that declared it.
            return None;
        }
        // Idle compaction set to "Never": keep the full history without asking (T3 Code's `off`). An unreadable setting asks, as before.
        if let Some(mode) = &self.options.context.idle_compaction_mode
            && matches!(mode(&self.options.home).await, Ok(IdleCompactionMode::Off))
        {
            return Some(UserDialogResult::Completed { result: json!("continue") });
        }
        // `Number(value ?? 0)`.
        let number = |key: &str| request.payload.get(key).filter(|value| !value.is_null()).map_or(0.0, num::number_value);
        let (age_minutes, estimated_tokens) = (number("sessionAgeMinutes"), number("estimatedTokens"));
        let minutes = if age_minutes.is_finite() { num::max(0.0, num::round(age_minutes)) } else { 0.0 };
        let held = if estimated_tokens.is_finite() && estimated_tokens > 0.0 {
            format!(" and holds about {} tokens", intl::to_locale_string(num::round(estimated_tokens)))
        } else {
            String::new()
        };
        let question =
            format!("This conversation was last used {} minutes ago{held}. Compact it before continuing?", num::to_string(minutes));

        let tool_input = json!({
            "questions": [{
                "header": "Resume conversation",
                "question": question,
                "options": [
                    { "label": "Compact and continue", "description": "Resume with a summary and use fewer tokens." },
                    { "label": "Keep full history", "description": "Resume without changing the conversation." },
                    { "label": "Keep full history and never ask again", "description": "Keep full history and skip future resume prompts." },
                ],
                "multiSelect": false,
            }],
        });
        let result = self
            .handle_ask_user_question(AskUserQuestion {
                tool_input: json::record(Some(&tool_input)).cloned().unwrap_or_default(),
                signal: options.signal,
                tool_use_id: request.tool_use_id,
                request_id: options.request_id,
            })
            .await;
        // As in `can_use_tool`: the question's own promise takes a turn.
        rt::promise::after_microtasks(1).await;

        let PermissionResult::Allow { updated_input, .. } = result else { return Some(UserDialogResult::Cancelled) };
        let selection = updated_input.as_ref().and_then(|input| input.get("answers")?.as_object()?.get(&question)?.as_str());
        let action = match selection {
            Some("Compact and continue") => "compact",
            Some("Keep full history and never ask again") => "never",
            _ => "continue",
        };
        Some(UserDialogResult::Completed { result: json!(action) })
    }

    /// Settle an approval card. Fails when no such card is open.
    pub fn respond_to_approval(&self, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Result<()> {
        let pending = self.pending_approvals.borrow_mut().shift_remove(request_id);
        let Some(pending) = pending else { return Err(Error::new(format!("Unknown pending approval request: {request_id}"))) };
        pending.decided.resolve((decision, options));
        self.emit(vec![self.normalizer.request_resolved(ClaudeRequestResolved {
            request_id: request_id.to_owned(),
            request_type: pending.request_type,
            decision,
            tool_use_id: pending.tool_use_id,
            withdrawn: false,
        })]);
        Ok(())
    }

    /// Settle a question card with its answers. Fails when no such card is open.
    pub fn respond_to_user_input(&self, request_id: &str, answers: Map<String, Value>) -> Result<()> {
        let pending = self.pending_user_inputs.borrow_mut().shift_remove(request_id);
        let Some(pending) = pending else { return Err(Error::new(format!("Unknown pending user-input request: {request_id}"))) };
        pending.answered.resolve(Some(answers.clone()));
        self.emit(vec![self.normalizer.user_input_resolved(ClaudeUserInputResolved {
            request_id: request_id.to_owned(),
            answers,
            tool_use_id: pending.tool_use_id,
            withdrawn: false,
        })]);
        Ok(())
    }
}
