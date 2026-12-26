//! Port of apps/daemon/src/agent-status.ts
use crate::ansi_activity::HookEventClass;
use orq_api_5::api_pkg::AgentEventSource;
use serde_json::Value;

/// Maps a raw agent hook event to an activity class, as each CLI actually emits them. An unknown event is `None` and is ignored: a hook
/// must never be able to break a session.
pub fn classify_agent_event(source: AgentEventSource, event: &str, payload: Option<&Value>) -> Option<HookEventClass> {
    todo!()
}
