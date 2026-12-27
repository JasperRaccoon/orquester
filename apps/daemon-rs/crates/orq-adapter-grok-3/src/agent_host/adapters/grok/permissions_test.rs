//! Port of apps/daemon/src/agent-host/adapters/grok/permissions.test.ts
//!
//! The §4.3 decision-mapping table (Grok column) and the §4.4 permission-mode table (Grok column), every row.
use super::super::launch::{auto_approves_edits, auto_approves_everything, grok_spawn_args};
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use serde_json::json;

fn option(option_id: &str, name: &str, kind: PermissionOptionKind) -> PermissionOption {
    PermissionOption { option_id: option_id.into(), name: name.into(), kind, meta: None }
}

/// Exactly what CLI 1.0.34 advertises for a file write, in its own order.
fn real_options() -> Vec<PermissionOption> {
    vec![
        option("allow-edits-session", "Yes, allow all edits during this session", PermissionOptionKind::AllowAlways),
        option("allow-once", "Yes", PermissionOptionKind::AllowOnce),
        option("reject-once", "No, and tell Grok what to do differently", PermissionOptionKind::RejectOnce),
    ]
}

fn select(options: &[PermissionOption], decision: ApprovalDecision) -> Option<String> {
    select_permission_option_id(options, decision)
}

// §4.3 decision mapping: the Grok column

/// accept -> the allow_once option id
#[test]
fn accept_is_allow_once() {
    assert_eq!(select(&real_options(), ApprovalDecision::Accept).as_deref(), Some("allow-once"));
}

/// acceptForSession -> allow_always when advertised
#[test]
fn accept_for_session_is_allow_always_when_advertised() {
    // §4.3 says Grok advertises no options and T3 comments that `allow_always` is "often omitted". 1.0.34 offers it, first.
    assert_eq!(select(&real_options(), ApprovalDecision::AcceptForSession).as_deref(), Some("allow-edits-session"));
}

/// acceptForSession -> allow_once when allow_always is absent
#[test]
fn accept_for_session_is_allow_once_without_allow_always() {
    let mut options = real_options();
    options.retain(|option| option.kind != PermissionOptionKind::AllowAlways);
    assert_eq!(select(&options, ApprovalDecision::AcceptForSession).as_deref(), Some("allow-once"));
}

/// acceptAlways falls through to reject_once and is never surfaced
#[test]
fn accept_always_falls_through_to_reject_once() {
    assert_eq!(select(&real_options(), ApprovalDecision::AcceptAlways).as_deref(), Some("reject-once"));
}

/// a blank option id counts as absent
#[test]
fn a_blank_option_id_counts_as_absent() {
    assert_eq!(select(&[option("   ", "Yes", PermissionOptionKind::AllowOnce)], ApprovalDecision::Accept), None);
}

// §4.4 permission modes: the Grok column

/// the argv per runtime mode, including the flag that moves
#[test]
fn the_argv_per_runtime_mode() {
    assert_eq!(grok_spawn_args(RuntimeMode::ApprovalRequired), ["--permission-mode", "default", "agent", "stdio"]);
    assert_eq!(grok_spawn_args(RuntimeMode::AutoAcceptEdits), ["--permission-mode", "acceptEdits", "agent", "stdio"]);
    assert_eq!(grok_spawn_args(RuntimeMode::Auto), ["--permission-mode", "auto", "agent", "stdio"]);
    // `--always-approve` belongs to `agent`, so it comes AFTER it.
    assert_eq!(grok_spawn_args(RuntimeMode::FullAccess), ["agent", "--always-approve", "stdio"]);
}

/// auto approves edits without granting every approval
#[test]
fn auto_approves_edits_without_granting_everything() {
    assert!(auto_approves_edits(RuntimeMode::Auto));
    assert!(!auto_approves_everything(RuntimeMode::Auto));
}

// The session-scoped grant key

fn tool_call(overrides: Value) -> ToolCallUpdate {
    let mut call = json!({ "toolCallId": "call-1" });
    json::spread(call.as_object_mut().unwrap(), &overrides);
    json::from_value(call).unwrap()
}

/// the key is the operation, so the same write twice matches
#[test]
fn the_same_write_twice_matches() {
    let write = json!({
        "kind": "edit",
        "title": "Write `/tmp/a.txt`",
        "rawInput": { "variant": "Write", "file_path": "/tmp/a.txt", "content": "x" },
        "locations": [{ "path": "/tmp/a.txt" }]
    });
    let first = approval_grant_key(&tool_call(write.clone()));
    let second = approval_grant_key(&ToolCallUpdate { tool_call_id: "call-2".into(), ..tool_call(write) });
    assert_eq!(first, second, "the tool-call id must not be part of the key");
    assert!(first.is_some());
}

/// a Bash description is stripped, because the model rewords it every run
#[test]
fn a_bash_description_is_stripped() {
    let key = |description: &str| {
        let raw_input = json!({ "variant": "Bash", "command": "ls", "description": description });
        approval_grant_key(&tool_call(json!({ "kind": "execute", "title": "Execute `ls`", "rawInput": raw_input })))
    };
    let a = key("List the files");
    assert!(a.is_some(), "the operation can be remembered as a session grant");
    assert_eq!(a, key("Show what is here"));
}

/// no command and no input means NO key, so nothing blanket-approves
#[test]
fn no_command_and_no_input_means_no_key() {
    assert_eq!(approval_grant_key(&tool_call(json!({ "kind": "other", "title": "Terminal" }))), None);
    assert_eq!(approval_grant_key(&tool_call(json!({ "kind": "other", "title": "Terminal", "rawInput": {} }))), None);
}

/// a generic title with different commands does not collide
#[test]
fn a_generic_title_with_different_commands_does_not_collide() {
    let key = |command: &str| {
        let raw_input = json!({ "variant": "Bash", "command": command });
        approval_grant_key(&tool_call(json!({ "kind": "execute", "title": "Terminal", "rawInput": raw_input })))
    };
    assert_ne!(key("ls"), key("rm -rf /"));
}

/// session grants ignore object key order but distinguish ordered operation arguments
#[test]
fn session_grants_ignore_key_order_but_not_argument_order() {
    // The TS test's third case, an `undefined` field, has no JSON form.
    let key = |raw_input: Value| approval_grant_key(&tool_call(json!({ "kind": "edit", "rawInput": raw_input })));
    assert_eq!(key(json!({ "path": "/tmp/a", "content": "text" })), key(json!({ "content": "text", "path": "/tmp/a" })));
    assert_ne!(key(json!({ "paths": ["/tmp/a", "/tmp/b"] })), key(json!({ "paths": ["/tmp/b", "/tmp/a"] })));
}

// Classification

/// the vendor tool kind beats ACP's coarser one
#[test]
fn the_vendor_tool_kind_beats_acps() {
    let vendor = |name: &str, kind: &str, namespace: &str, label: &str, read_only: bool| {
        json!({ "x.ai/tool": { "version": 1, "name": name, "kind": kind, "namespace": namespace, "label": label, "read_only": read_only } })
    };

    let meta = vendor("write", "write", "opencode", "Write", false);
    let write = tool_call(json!({ "kind": "execute", "title": "Write `/tmp/a.txt`", "_meta": meta }));
    assert_eq!(permission_request_type(&write), CanonicalRequestType::FileChangeApproval);
    assert!(is_edit_approval(&write));

    let meta = vendor("read_file", "read", "grok_build", "Read", true);
    let read = tool_call(json!({ "kind": "read", "title": "Read `/tmp/a.txt`", "_meta": meta }));
    assert_eq!(permission_request_type(&read), CanonicalRequestType::FileReadApproval);
    assert!(!is_edit_approval(&read));

    let exec = tool_call(json!({ "kind": "execute", "title": "Execute `ls`", "rawInput": { "variant": "Bash", "command": "ls" } }));
    assert_eq!(permission_request_type(&exec), CanonicalRequestType::ExecCommandApproval);

    let meta = vendor("exit_plan_mode", "exit_plan", "grok_build", "Exit Plan Mode", true);
    let plan = tool_call(json!({ "kind": "other", "title": "Plan: Exit", "_meta": meta }));
    assert_eq!(permission_request_type(&plan), CanonicalRequestType::PermissionApproval);
}
