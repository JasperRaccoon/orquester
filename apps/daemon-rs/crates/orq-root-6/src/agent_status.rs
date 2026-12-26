//! Port of apps/daemon/src/agent-status.ts
use crate::ansi_activity::HookEventClass;
use HookEventClass::{Done, Waiting, Working};
use orq_api_5::api_pkg::AgentEventSource;
use rt::json;
use serde_json::Value;

/// Maps a raw agent hook event to an activity class, as each CLI actually emits them. An unknown event is `None` and is ignored: a hook
/// must never be able to break a session.
pub fn classify_agent_event(source: AgentEventSource, event: &str, payload: Option<&Value>) -> Option<HookEventClass> {
    match source {
        AgentEventSource::Claude => classify_claude(event, payload),
        AgentEventSource::Codex => classify_codex(event),
        AgentEventSource::Opencode => classify_open_code(event),
        AgentEventSource::Grok => classify_grok(event, payload),
    }
}

/// `payload?.[key]`, when it is a string.
fn text_of<'p>(payload: Option<&'p Value>, key: &str) -> Option<&'p str> {
    json::get_str(payload?, &[key])
}

fn is_permission_notification(payload: Option<&Value>) -> bool {
    text_of(payload, "message").is_some_and(|message| rt::re!(r"permission|approv|waiting for your input", "i").test(message))
}

fn classify_claude(event: &str, payload: Option<&Value>) -> Option<HookEventClass> {
    match event {
        "UserPromptSubmit" | "PostToolUse" => Some(Working),
        // Claude auto-allows AskUserQuestion, so it never reaches PermissionRequest.
        "PreToolUse" => Some(if text_of(payload, "tool_name") == Some("AskUserQuestion") { Waiting } else { Working }),
        "PermissionRequest" => Some(Waiting),
        "Notification" => is_permission_notification(payload).then_some(Waiting),
        "Stop" => Some(Done),
        _ => None,
    }
}

fn classify_codex(event: &str) -> Option<HookEventClass> {
    match event {
        "SessionStart" | "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => Some(Working),
        "PermissionRequest" => Some(Waiting),
        "Stop" => Some(Done),
        _ => None,
    }
}

/// Grok fires `Stop` twice over a session's life: once per completed turn (`reason:"end_turn"`) and once observe-only at teardown
/// (`channel_closed`/`shutdown`). Only the former is a finished turn.
fn classify_grok(event: &str, payload: Option<&Value>) -> Option<HookEventClass> {
    match event {
        "UserPromptSubmit" | "PreToolUse" => Some(Working),
        "Notification" | "PermissionDenied" => Some(Waiting),
        "Stop" => (text_of(payload, "reason") == Some("end_turn")).then_some(Done),
        _ => None,
    }
}

fn classify_open_code(event: &str) -> Option<HookEventClass> {
    match event {
        "SessionBusy" => Some(Working),
        "PermissionRequest" | "AskUserQuestion" => Some(Waiting),
        "SessionIdle" => Some(Done),
        _ => None,
    }
}

#[cfg(test)]
#[path = "agent_status_grok_test.rs"]
mod agent_status_grok_test;
