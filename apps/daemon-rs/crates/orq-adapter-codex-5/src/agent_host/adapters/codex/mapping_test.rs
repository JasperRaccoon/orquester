//! Port of apps/daemon/src/agent-host/adapters/codex/mapping.test.ts
//!
//! The decision and permission-mode tables, every row of the Codex column, plus the minimum-version gate.
use super::{interaction_mode_to_collaboration_mode, runtime_mode_to_thread_config, runtime_mode_to_turn_sandbox_policy};
use orq_adapter_codex_3::agent_host::adapters::codex::decisions::{
    approval_options_from_available_decisions, to_command_decision, to_elicitation_action, to_file_change_decision, to_permissions_response,
    unknown_available_decisions,
};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::{CommandExecutionApprovalDecision, RequestPermissionProfile};
use orq_adapter_opencode_1::agent_host::adapters::codex::probe::{MINIMUM_CODEX_VERSION, codex_version_from_user_agent};
use orq_agent_host_support_2::agent_host::support::minimum_version::meets_minimum_version;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, InteractionMode, RUNTIME_MODES, RuntimeMode};
use rt::json;
use serde::Serialize;
use serde_json::{Value, json};

fn wire(value: impl Serialize) -> Value {
    json::to_value(&value)
}
fn advertised(decisions: Value) -> Vec<CommandExecutionApprovalDecision> {
    json::from_value(decisions).unwrap()
}
fn offered(available: &[CommandExecutionApprovalDecision]) -> Vec<ApprovalDecision> {
    approval_options_from_available_decisions(Some(available)).unwrap().iter().map(|option| option.decision).collect()
}

// --- decision mapping: the Codex column ---

/// maps every decision on a command approval
#[test]
fn every_decision_on_a_command_approval() {
    assert_eq!(wire(to_command_decision(ApprovalDecision::Accept, None)), "accept");
    assert_eq!(wire(to_command_decision(ApprovalDecision::AcceptForSession, None)), "acceptForSession");
    assert_eq!(wire(to_command_decision(ApprovalDecision::Decline, None)), "decline");
    assert_eq!(wire(to_command_decision(ApprovalDecision::Cancel, None)), "cancel");
}

/// acceptAlways downgrades to acceptForSession when no amendment is proposed
#[test]
fn accept_always_downgrades_without_an_amendment() {
    assert_eq!(wire(to_command_decision(ApprovalDecision::AcceptAlways, None)), "acceptForSession");
}

/// maps every decision on a file-change approval, with no amendment arm
#[test]
fn every_decision_on_a_file_change_approval() {
    assert_eq!(wire(to_file_change_decision(ApprovalDecision::Accept)), "accept");
    assert_eq!(wire(to_file_change_decision(ApprovalDecision::AcceptForSession)), "acceptForSession");
    // The FileChange enum has no amendment arms at all.
    assert_eq!(wire(to_file_change_decision(ApprovalDecision::AcceptAlways)), "acceptForSession");
    assert_eq!(wire(to_file_change_decision(ApprovalDecision::Decline)), "decline");
    assert_eq!(wire(to_file_change_decision(ApprovalDecision::Cancel)), "cancel");
}

/// maps every decision on an MCP elicitation
#[test]
fn every_decision_on_an_elicitation() {
    assert_eq!(wire(to_elicitation_action(ApprovalDecision::Accept)), "accept");
    assert_eq!(wire(to_elicitation_action(ApprovalDecision::AcceptForSession)), "accept");
    assert_eq!(wire(to_elicitation_action(ApprovalDecision::AcceptAlways)), "accept");
    assert_eq!(wire(to_elicitation_action(ApprovalDecision::Decline)), "decline");
    assert_eq!(wire(to_elicitation_action(ApprovalDecision::Cancel)), "cancel");
}

/// uses session scope for a session grant and turn scope for one-off or denied grants
#[test]
fn permission_grant_scopes() {
    let scope = |decision| wire(to_permissions_response(decision, &RequestPermissionProfile::default()))["scope"].clone();
    assert_eq!(scope(ApprovalDecision::Accept), "turn");
    assert_eq!(scope(ApprovalDecision::AcceptForSession), "session");
    assert_eq!(scope(ApprovalDecision::Decline), "turn");
    assert_eq!(scope(ApprovalDecision::Cancel), "turn");
}

/// denying a permission answers with an EMPTY grant so it is withheld
#[test]
fn denied_permission_is_an_empty_grant() {
    let requested = RequestPermissionProfile { network: Some(Default::default()), file_system: None };
    let granted = |decision| wire(to_permissions_response(decision, &requested))["permissions"].clone();
    assert_eq!(granted(ApprovalDecision::Decline), json!({}));
    assert_eq!(granted(ApprovalDecision::Cancel), json!({}));
    assert!(granted(ApprovalDecision::Accept).get("network").is_some());
}

// --- options: availableDecisions is a hint, not a whitelist ---

/// maps the network-policy amendment arm with its own caution
#[test]
fn network_policy_amendment_has_its_own_caution() {
    let available = advertised(json!([
        { "applyNetworkPolicyAmendment": { "network_policy_amendment": { "host": "a", "action": "allow" } } },
    ]));
    let options = approval_options_from_available_decisions(Some(&available)).unwrap();
    assert_eq!(options[0].decision, ApprovalDecision::AcceptForSession);
    assert!(options[0].warning.as_deref().is_some_and(|warning| !warning.is_empty()));
}

/// surfaces an unrecognised advertised decision rather than rendering a wrong button
#[test]
fn unrecognised_decision_is_surfaced() {
    let available = advertised(json!(["accept", "somethingNew", { "futureArm": {} }]));
    assert_eq!(offered(&available), [ApprovalDecision::Accept]);
    assert_eq!(unknown_available_decisions(Some(&available)), ["somethingNew", "futureArm"]);
}

/// de-duplicates decisions that map to the same button
#[test]
fn decisions_of_one_button_are_deduplicated() {
    assert_eq!(offered(&advertised(json!(["accept", "accept", "cancel"]))), [ApprovalDecision::Accept, ApprovalDecision::Cancel]);
}

// --- permission modes: the Codex column ---

#[track_caller]
fn assert_mode(mode: RuntimeMode, [approval_policy, sandbox, approvals_reviewer, turn_sandbox]: [&str; 4]) {
    assert_eq!(
        wire(runtime_mode_to_thread_config(mode)),
        json!({ "approvalPolicy": approval_policy, "sandbox": sandbox, "approvalsReviewer": approvals_reviewer })
    );
    assert_eq!(wire(runtime_mode_to_turn_sandbox_policy(mode))["type"], turn_sandbox);
}

/// approval-required maps to all three axes
#[test]
fn approval_required_maps_to_all_three_axes() {
    assert_mode(RuntimeMode::ApprovalRequired, ["untrusted", "read-only", "user", "readOnly"]);
}
/// auto-accept-edits maps to all three axes
#[test]
fn auto_accept_edits_maps_to_all_three_axes() {
    assert_mode(RuntimeMode::AutoAcceptEdits, ["on-request", "workspace-write", "user", "workspaceWrite"]);
}
/// auto maps to all three axes
#[test]
fn auto_maps_to_all_three_axes() {
    assert_mode(RuntimeMode::Auto, ["on-request", "workspace-write", "auto_review", "workspaceWrite"]);
}
/// full-access maps to all three axes
#[test]
fn full_access_maps_to_all_three_axes() {
    assert_mode(RuntimeMode::FullAccess, ["never", "danger-full-access", "user", "dangerFullAccess"]);
}

/// only full access opens the network
#[test]
fn only_full_access_opens_the_network() {
    for mode in RUNTIME_MODES {
        let policy = wire(runtime_mode_to_turn_sandbox_policy(*mode));
        if policy["type"] != "dangerFullAccess" {
            assert_eq!(policy["networkAccess"], false, "{} must not open the network", mode.as_str());
        }
    }
}

// --- plan mode is sticky thread state ---

/// sends developer_instructions: null so the server owns the prompt
#[test]
fn developer_instructions_are_sent_as_null() {
    let mode = wire(interaction_mode_to_collaboration_mode(InteractionMode::Plan, "gpt-5.5", Some("medium")));
    assert_eq!(mode["settings"].get("developer_instructions"), Some(&Value::Null));
    assert_eq!(mode["settings"]["model"], "gpt-5.5");
    assert_eq!(mode["settings"]["reasoning_effort"], "medium");
}

/// passes a null reasoning effort through rather than inventing one
#[test]
fn null_reasoning_effort_passes_through() {
    let mode = wire(interaction_mode_to_collaboration_mode(InteractionMode::Default, "gpt-5.5", None));
    assert_eq!(mode["settings"].get("reasoning_effort"), Some(&Value::Null));
}

// --- the minimum-version gate ---

/// reads the version out of initialize's userAgent, the only source
#[test]
fn version_is_read_from_the_user_agent() {
    let version = codex_version_from_user_agent("orquester/0.154.0 (Ubuntu 24.4.0; x86_64) tmux-256color (orquester; 0.0.0)");
    assert_eq!(version.as_deref(), Some("0.154.0"));
    assert_eq!(codex_version_from_user_agent("no-slash-here"), None);
}

/// refuses rather than degrades, and an unreadable version counts as unsupported
#[test]
fn old_or_unreadable_versions_are_refused() {
    assert!(!meets_minimum_version(None, MINIMUM_CODEX_VERSION));
    assert!(!meets_minimum_version(Some("0.153.9"), MINIMUM_CODEX_VERSION));
    assert!(meets_minimum_version(Some("0.154.0"), MINIMUM_CODEX_VERSION));
    assert!(meets_minimum_version(Some("0.155.0"), MINIMUM_CODEX_VERSION));
    assert!(meets_minimum_version(Some("1.0.0"), MINIMUM_CODEX_VERSION));
    assert!(meets_minimum_version(Some("0.154.0-beta.1"), MINIMUM_CODEX_VERSION));
}
