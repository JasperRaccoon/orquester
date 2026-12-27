//! No TS test file covers these shapes alone; these pin what the Rust types add: decoding by `type`, the JSON kept as written, and an odd field
//! read as absent.
use super::*;
use crate::api_pkg::agent_chat::scheduled_prompts::{ScheduledPrompt, ScheduledPromptState, ScheduledPromptView, scheduled_prompt_view};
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
    origin: rt::Origin::new(),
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

fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

/// TS only casts a thread's log and head: an odd part of a selection, an attachment or a chip costs itself, not the record around it.
#[test]
fn an_odd_field_does_not_lose_what_a_thread_recorded() {
    let selection: ModelSelection = round_trip(json!({ "instanceId": 5, "model": "m", "options": [{ "id": "effort", "value": "high" }, { "id": "x", "value": 3 }, null] }));
    assert_eq!((selection.instance_id, selection.model.as_str(), selection.options.map(|options| options.len())), (None, "m", Some(1)));
    assert_eq!(read::<ModelSelection>(json!({ "model": "m", "options": "bad" })).options, None);
    assert_eq!(read::<ModelSelection>(json!({})).model, "");
    // An image without its size stays an image to whoever asks for the type, and nothing is made up for it.
    let partial = round_trip::<AttachmentRef>(json!({ "type": "image", "id": "a", "name": "n" }));
    assert_eq!((partial.attachment_type(), partial.size_bytes()), ("image", None));
    let odd: AttachmentRef = read(json!({ "type": "file", "id": "b", "name": "n", "mimeType": null, "sizeBytes": 1.0, "path": 4 }));
    assert_eq!((odd.attachment_type(), odd.id(), odd.name(), odd.size_bytes()), ("file", "b", "n", Some(1)));
    let odd: AttachmentRef = read(json!({ "type": "file", "id": "b", "sizeBytes": "big" }));
    assert_eq!((odd.attachment_type(), odd.id(), odd.name(), odd.size_bytes()), ("file", "b", "", None));
    assert_eq!(read::<AttachmentRef>(json!({ "id": "c", "name": "n" })), AttachmentRef::unknown("c", "n", None, None));
    let chip: ComposerContextRecord = read(json!({ "kind": "file", "label": "a.ts", "ref": { "path": "/a.ts" } }));
    assert_eq!((chip.kind.as_str(), chip.r#ref), ("file", None));
}

/// The provider snapshot cache outlives the build that wrote it: a row keeps every field that reads.
#[test]
fn an_odd_field_does_not_lose_a_cached_provider_snapshot() {
    let snapshot: ProviderSnapshot = round_trip(json!({
        "id": "codex", "refIds": ["codex", 1], "installed": true, "status": "sleepy", "checkedAt": "c",
        "models": [
            { "slug": "m", "name": "M", "isDefault": "yes", "contextWindow": 1.5, "autoCompact": { "key": "m", "maxTokens": "all" },
              "capabilities": { "optionDescriptors": [{ "id": "tier", "type": "slider" }, { "id": "effort", "type": "select", "options": [{ "id": "low" }] }] } },
            "bad"
        ],
        "skills": [{ "name": "s", "scope": "team" }],
        "slashCommands": [{ "name": "compact", "input": "none" }],
        "versionAdvisory": { "status": "ahead", "canUpdate": true },
        "capabilities": {
            "compaction": { "type": "native" }, "showPlanModeToggle": true, "supportsTaskStop": "yes",
            "goals": { "command": "host", "actions": ["teleport", "pause"], "continuesAcrossTurns": true }
        }
    }));
    assert_eq!((snapshot.ref_ids.as_slice(), snapshot.version, snapshot.status), (&["codex".to_owned()][..], None, ProviderSnapshotStatus::Unknown));
    assert_eq!(snapshot.auth.status, ProviderAuthStatus::Unknown);
    let [model] = snapshot.models.as_slice() else { panic!("{:?}", snapshot.models) };
    assert_eq!((model.is_default, model.context_window), (None, None));
    assert_eq!(model.auto_compact.as_ref().map(|window| (window.key.as_str(), window.max_tokens)), Some(("m", None)));
    let descriptors = model.capabilities.as_ref().unwrap().option_descriptors.as_ref().unwrap();
    assert_eq!(descriptors.iter().map(ProviderOptionDescriptor::id).collect::<Vec<_>>(), ["effort"]);
    assert_eq!(snapshot.skills[0].scope, Some(SkillScope::Other("team".into())));
    assert_eq!((snapshot.slash_commands[0].name.as_str(), &snapshot.slash_commands[0].input), ("compact", &None));
    assert_eq!(snapshot.version_advisory.map(|advisory| (advisory.status, advisory.can_update)), Some((ProviderVersionAdvisoryStatus::Unknown, true)));
    let capabilities = snapshot.capabilities;
    assert_eq!((capabilities.session_model_switch, capabilities.supports_task_stop), (SessionModelSwitch::Unsupported, None));
    assert_eq!(capabilities.goals.unwrap().actions.as_ref(), [GoalAction::Pause], "an unknown action is dropped, not the block");
}

/// The view cuts the text by UTF-16 units and leaves an absent error out; a row another build wrote keeps its place.
#[test]
fn a_scheduled_prompt_view_is_light_and_reads_back_tolerantly() {
    let prompt: ScheduledPrompt = read(json!({
        "id": "p", "createdAt": "c", "sendAt": "s", "input": format!("{}xyz", "\u{e9}".repeat(279)), "attachments": [{}, {}], "state": "waiting"
    }));
    let view = scheduled_prompt_view(&prompt);
    assert_eq!(view.preview, format!("{}x", "\u{e9}".repeat(279)));
    let written = rt::json::to_value(&view);
    assert_eq!((view.attachment_count, written.get("error")), (2, None));
    let view: ScheduledPromptView = read(json!({ "id": "p", "sendAt": "s", "state": "parked", "attachmentCount": null, "error": 3 }));
    assert_eq!((view.id.as_str(), view.state, view.attachment_count, view.error), ("p", ScheduledPromptState::Scheduled, 0, None));
}

#[test]
fn the_login_command_is_the_acp_command_with_login() {
    assert_eq!(ANTIGRAVITY_LOGIN, format!("agy {} --login", ANTIGRAVITY_ACP_ARGS.join(" ")));
}
