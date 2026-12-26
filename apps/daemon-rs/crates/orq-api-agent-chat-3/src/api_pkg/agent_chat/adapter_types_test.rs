//! No TS test file covers these shapes alone; these pin what the Rust types add: decoding by `type`, and the JSON kept as written.
use super::*;
use crate::api_pkg::agent_chat::scheduled_prompts::ScheduledPrompt;
use serde::de::DeserializeOwned;
use serde_json::json;

fn round_trip<T: DeserializeOwned + Serialize>(value: Value) -> T {
    let read: T = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(rt::json::stringify(&read), rt::json::stringify(&value));
    read
}

/// Capabilities can be a constant, its strings and lists included.
const CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(false),
    supports_session_fork: None,
    show_plan_mode_toggle: true,
    reports_context_window: true,
    compaction: ProviderCompaction::SlashCommand { command: Cow::Borrowed("/compact") },
    supports_background_tasks: None,
    supports_task_stop: None,
    approval_feedback_to_subagents: None,
    wakes_on_background_completion: None,
    background_shells_outlive_session: None,
    goals: Some(AdapterGoalSupport {
        command: AdapterGoalCommand::Provider,
        actions: Cow::Borrowed(&[GoalAction::Continue, GoalAction::Clear]),
        continues_across_turns: false,
    }),
};

#[test]
fn capabilities_round_trip() {
    let read: AdapterCapabilities = round_trip(json!({
        "sessionModelSwitch": "in-session", "supportsConversationRollback": false, "showPlanModeToggle": true,
        "reportsContextWindow": true, "compaction": { "type": "slash-command", "command": "/compact" },
        "goals": { "command": "provider", "actions": ["continue", "clear"], "continuesAcrossTurns": false }
    }));
    assert_eq!(read, CAPABILITIES);
    assert_eq!(round_trip::<ProviderCompaction>(json!({ "type": "native" })), ProviderCompaction::Native);
}

/// Every `type` but `image` and `file` is the catch-all arm, spelled as it came.
#[test]
fn attachments_decode_by_type() {
    let image = round_trip::<AttachmentRef>(json!({ "type": "image", "id": "a", "name": "a.png", "mimeType": "image/png", "sizeBytes": 3 }));
    assert_eq!(image, AttachmentRef::image("a", "a.png", "image/png", 3));
    let file = round_trip::<AttachmentRef>(json!({ "type": "file", "id": "b", "name": "b", "sizeBytes": 0, "path": "/x/b" }));
    assert!(matches!(&file, AttachmentRef::File(f) if f.path.as_deref() == Some("/x/b")));
    let unknown = round_trip::<AttachmentRef>(json!({ "type": "unknown", "id": "c", "name": "c" }));
    assert_eq!(unknown, AttachmentRef::unknown("c", "c", None, None));
    let newer = round_trip::<AttachmentRef>(json!({ "type": "video", "id": "d", "name": "d", "mimeType": "video/mp4", "sizeBytes": 9 }));
    assert_eq!((newer.attachment_type(), newer.size_bytes()), ("video", Some(9)));
}

/// A descriptor keeps `type` in its place and decodes by it.
#[test]
fn descriptors_decode_by_type() {
    let model: ProviderModel = round_trip(json!({
        "slug": "m", "name": "M",
        "capabilities": { "optionDescriptors": [
            { "id": "effort", "label": "Effort", "description": "d", "type": "select", "options": [{ "id": "low", "label": "Low", "isDefault": true }] },
            { "id": "fastMode", "label": "Fast", "type": "boolean", "currentValue": false }
        ] },
        "contextWindow": 200000
    }));
    let descriptors = model.capabilities.unwrap().option_descriptors.unwrap();
    assert!(descriptors[0].as_select().is_some());
    assert_eq!(descriptors[1].as_boolean().unwrap().current_value, Some(false));
    round_trip::<ProviderModel>(json!({ "slug": "m", "name": "M", "capabilities": null }));
}

/// The nested parts of a scheduled prompt are kept as written, what the host would refuse included.
#[test]
fn a_scheduled_prompt_keeps_its_nested_parts() {
    let prompt: ScheduledPrompt = round_trip(json!({
        "id": "p", "createdAt": "c", "sendAt": "s", "input": "hi",
        "attachments": [{ "type": "image", "id": "a", "name": "n", "later": 1 }],
        "interactionMode": "plan", "modelSelection": { "model": "m", "options": "bad" }, "state": "failed", "error": "e", "attempts": 2
    }));
    assert_eq!((prompt.input.as_str(), prompt.interaction_mode, prompt.attempts), ("hi", Some(InteractionMode::Plan), 2));
}

#[test]
fn the_login_command_is_the_acp_command_with_login() {
    assert_eq!(ANTIGRAVITY_LOGIN, format!("agy {} --login", ANTIGRAVITY_ACP_ARGS.join(" ")));
}
