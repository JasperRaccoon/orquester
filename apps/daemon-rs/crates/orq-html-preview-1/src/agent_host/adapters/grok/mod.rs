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

use orq_adapter_grok_3::agent_host::adapters::grok::probe::{COMPACT_SLASH_COMMAND, FALLBACK_GROK_MODELS};
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AgentAdapter};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AdapterGoalCommand, AdapterGoalSupport, AgentAdapterId, GoalAction, ProviderAuth, ProviderAuthStatus, ProviderCompaction,
    ProviderSnapshot, ProviderSnapshotStatus, SessionModelSwitch,
};
use rt::{Result, re, str16};
use std::borrow::Cow;
use std::rc::Rc;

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
        auth: ProviderAuth { status: ProviderAuthStatus::Unknown, r#type: None, label: None, email: None },
        checked_at: checked_at.to_owned(),
        models: FALLBACK_GROK_MODELS.clone(),
        slash_commands: vec![COMPACT_SLASH_COMMAND.clone()],
        command_catalog_note: None,
        skills: Vec::new(),
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: GROK_CAPABILITIES,
    }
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

/// The Grok adapter over `context`: an [`AdapterFactory`](orq_agent_host_boxes_1::agent_host::adapter::AdapterFactory)'s function
/// (`Rc::new(|context| Box::pin(create_grok_adapter(context)))`). It stops its sessions and ends its event stream when `context.signal` aborts.
pub async fn create_grok_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    todo!()
}
