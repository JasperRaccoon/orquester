//! Port of apps/daemon/src/agent-host/adapters/codex/capabilities.ts
//!
//! Codex adapter: static capabilities and identity (spec §4.1), one copy for the probe, the session and the factory.
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AdapterGoalCommand, AdapterGoalSupport, GoalAction, ProviderCompaction, SessionModelSwitch,
};
use std::borrow::Cow;

/// Registry ids this adapter serves. Codex has no launcher variants.
pub const CODEX_REF_IDS: &[&str] = &["codex"];

/// §4.1's Codex row.
///
/// - `session_model_switch: InSession`: `model`, `effort` and `serviceTier` on `turn/start` override "for this turn **and subsequent
///   turns**", which is confirmed sticky on 0.154.0 (fixtures README observation 10), so switching models needs no RPC of its own and
///   never restarts the session.
/// - `promptless_turn_continuation`: Codex is the one provider that can start a turn with no user text (§4.1).
/// - `supports_conversation_rollback`: `thread/revert` on paginated threads (fixtures README observation 7), `thread/fork` on legacy
///   ones.
/// - `compaction: Native`: `thread/compact/start`.
/// - `goals` (goals §4.5): the host parses `/goal` and this adapter maps it onto `thread/goal/*` (`goalCommand`), because the
///   app-server has no slash commands of its own; the chip offers pause, resume and clear; and the app-server starts the goal's turns
///   by itself (`continues_across_turns`).
pub const CODEX_ADAPTER_CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: Some(true),
    supports_conversation_rollback: Some(true),
    supports_session_fork: None,
    show_plan_mode_toggle: true,
    reports_context_window: true,
    compaction: ProviderCompaction::Native,
    supports_background_tasks: None,
    supports_task_stop: None,
    approval_feedback_to_subagents: None,
    wakes_on_background_completion: None,
    background_shells_outlive_session: None,
    goals: Some(AdapterGoalSupport {
        command: AdapterGoalCommand::Host,
        actions: Cow::Borrowed(&[GoalAction::Pause, GoalAction::Resume, GoalAction::Clear]),
        continues_across_turns: true,
    }),
    origin: rt::Origin::new(),
};
