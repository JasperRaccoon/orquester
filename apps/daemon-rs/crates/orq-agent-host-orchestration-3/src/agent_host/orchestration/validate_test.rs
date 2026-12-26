//! Port of apps/daemon/src/agent-host/orchestration/validate.test.ts
use super::slash::is_host_native_compact;
use orq_agent_host_orchestration_1::agent_host::orchestration::validate::{
    ValidationResult, parse_attachments, parse_target_turn_count, parse_turn_input, require_command_id,
};
use orq_agent_host_store_1::agent_host::orchestration::resume::{is_usable_conversation_id, resume_cursor_for};
use orq_agent_host_store_1::agent_host::orchestration::version_gate::check_minimum_version;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, AgentChatErrorCode, AttachmentRef, MAX_TURN_ATTACHMENTS};
use rt::json;
use serde_json::{Map, Value, json};

#[track_caller]
fn rejects<T>(parsed: ValidationResult<T>) {
    assert_eq!(parsed.err().expect("expected a rejection").code, AgentChatErrorCode::InvalidCommand);
}

fn attachments(value: Value) -> ValidationResult<Vec<AttachmentRef>> {
    parse_attachments(Some(&value), None)
}

fn turn_input(value: Value) -> ValidationResult<String> {
    parse_turn_input(Some(&value), false)
}

/// "requires a commandId"
#[test]
fn requires_a_command_id() {
    rejects(require_command_id(&Map::new()));
    assert_eq!(require_command_id(json!({ "commandId": "abc" }).as_object().unwrap()).unwrap(), "abc");
}

/// "trims input and enforces the character cap"
#[test]
fn trims_input_and_enforces_the_character_cap() {
    assert_eq!(turn_input(json!("  hi  ")).unwrap(), "hi");
    rejects(turn_input(json!("x".repeat(120_001))));
    rejects(turn_input(json!(42)));
}

/// "caps the attachment count"
#[test]
fn caps_the_attachment_count() {
    let many: Vec<Value> = (0..=MAX_TURN_ATTACHMENTS)
        .map(|index| json!({ "type": "file", "id": format!("a{index}"), "name": "f.txt", "sizeBytes": 1 }))
        .collect();
    assert_eq!(attachments(json!(many[..25])).unwrap().len(), 25);
    rejects(attachments(json!(many)));
}

/// "refuses the whole set if any member fails"
#[test]
fn refuses_the_whole_set_if_any_member_fails() {
    rejects(attachments(json!([
        { "type": "file", "id": "a", "name": "ok.txt", "sizeBytes": 1 },
        { "type": "image", "id": "b", "name": "big.png", "mimeType": "image/png", "sizeBytes": 10 * 1024 * 1024 + 1 }
    ])));
}

/// "lowercases the mime before judging it and accepts only the four image types"
#[test]
fn lowercases_the_mime_and_accepts_only_the_four_image_types() {
    let parsed = attachments(json!([{ "type": "image", "id": "a", "name": "x.PNG", "mimeType": "IMAGE/PNG", "sizeBytes": 10 }])).unwrap();
    assert_eq!(json::to_value(&parsed[0])["mimeType"], "image/png");
    rejects(attachments(json!([{ "type": "image", "id": "a", "name": "x.bmp", "mimeType": "image/bmp", "sizeBytes": 10 }])));
}

/// "keeps the unknown arm as a forward-compat catch-all, still bounded"
#[test]
fn keeps_the_unknown_arm_still_bounded() {
    let parsed = attachments(json!([{ "type": "future", "id": "a", "name": "x" }])).unwrap();
    assert_eq!(json::to_value(&parsed[0])["type"], "unknown");
    rejects(attachments(json!([{ "type": "future", "id": "a", "name": "x", "sizeBytes": 50 * 1024 * 1024 + 1 }])));
}

/// "strips a client-supplied path: a command's ref is a reference and nothing else (§6.3)"
#[test]
fn strips_a_client_supplied_path() {
    let file = attachments(json!([{ "type": "file", "id": "a", "name": "q3.xlsx", "sizeBytes": 10, "path": "/etc/passwd" }])).unwrap();
    assert_eq!(json::to_value(&file), json!([{ "type": "file", "id": "a", "name": "q3.xlsx", "sizeBytes": 10 }]));
    let image =
        attachments(json!([{ "type": "image", "id": "b", "name": "x.png", "mimeType": "image/png", "sizeBytes": 10, "path": "/x" }])).unwrap();
    assert_eq!(json::to_value(&image), json!([{ "type": "image", "id": "b", "name": "x.png", "mimeType": "image/png", "sizeBytes": 10 }]));
}

/// "targetTurnCount must be a non-negative integer"
#[test]
fn target_turn_count_must_be_a_non_negative_integer() {
    assert_eq!(parse_target_turn_count(Some(&json!(0))).unwrap(), 0);
    rejects(parse_target_turn_count(Some(&json!(-1))));
    rejects(parse_target_turn_count(Some(&json!(1.5))));
    rejects(parse_target_turn_count(Some(&json!("2"))));
}

/// "recognises exactly /compact with no attachments"
#[test]
fn recognises_exactly_compact_with_no_attachments() {
    assert!(is_host_native_compact("/compact", &[]));
    assert!(is_host_native_compact("  /COMPACT  ", &[]));
    assert!(!is_host_native_compact("/compact now", &[]));
    let file = attachments(json!([{ "type": "file", "id": "a", "name": "x", "sizeBytes": 1 }])).unwrap();
    assert!(!is_host_native_compact("/compact", &file));
}

/// "enforces the minimum supported OpenCode CLI version"
#[test]
fn enforces_the_minimum_supported_opencode_cli_version() {
    assert!(check_minimum_version(AgentAdapterId::Opencode, Some("1.14.19")).ok);
    assert!(!check_minimum_version(AgentAdapterId::Opencode, Some("1.14.18")).ok);
    assert!(check_minimum_version(AgentAdapterId::Opencode, Some("1.15.0")).ok);
    assert!(check_minimum_version(AgentAdapterId::Opencode, Some("v2.0.0-beta.1")).ok);
}

/// "never refuses on an unknown version"
#[test]
fn never_refuses_on_an_unknown_version() {
    assert!(check_minimum_version(AgentAdapterId::Opencode, None).ok);
    assert!(check_minimum_version(AgentAdapterId::Claude, Some("0.0.1")).ok);
}

/// "refuses a traversal-shaped or flag-shaped id"
#[test]
fn refuses_a_traversal_shaped_or_flag_shaped_id() {
    assert!(is_usable_conversation_id("abc-123"));
    assert!(is_usable_conversation_id("a/b/c"));
    assert!(!is_usable_conversation_id("../etc/passwd"));
    assert!(!is_usable_conversation_id("-rf"));
    assert!(!is_usable_conversation_id(""));
    assert!(!is_usable_conversation_id("a b"));
}

/// "builds the documented cursor shape per adapter"
#[test]
fn builds_the_documented_cursor_shape_per_adapter() {
    assert_eq!(resume_cursor_for(AgentAdapterId::Codex, "t1", "c1"), json!({ "threadId": "c1" }));
    assert_eq!(resume_cursor_for(AgentAdapterId::Opencode, "t1", "c1"), json!({ "schemaVersion": 1, "sessionId": "c1" }));
    assert_eq!(resume_cursor_for(AgentAdapterId::Grok, "t1", "c1"), json!({ "schemaVersion": 1, "sessionId": "c1" }));
    assert_eq!(resume_cursor_for(AgentAdapterId::Claude, "t1", "c1"), json!({ "threadId": "t1", "resume": "c1" }));
}
