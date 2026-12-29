//! Port of apps/daemon/src/agent-host/adapters/opencode/ruleset.test.ts
//!
//! The OpenCode column of the decision table and the permission-mode table: every row, asserted against the rules the adapter
//! actually sends. `ruleset.rs` itself is in `orq-adapter-opencode-1`; the last two tests need this crate's snapshot.
use super::snapshot::{BuildSnapshotInput, OpenCodeInventory, UnusableSnapshotInput, build_snapshot, unusable_snapshot};
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::{OpenCodePermissionReply, OpenCodePermissionRequest};
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{OpenCodeCommandRow, ProviderListResponse};
use orq_adapter_opencode_1::agent_host::adapters::opencode::ruleset::{
    OpenCodePermissionAction, OpenCodePermissionRule, approval_options_for, build_open_code_permission_rules, map_permission_to_request_type,
    to_open_code_permission_reply,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, CanonicalRequestType, RuntimeMode, SlashCommand};

use OpenCodePermissionAction::{Allow, Ask};

/// What OpenCode does with `permission` asked for `target`: the last rule matching both decides.
fn decision_for(rules: &[OpenCodePermissionRule], permission: &str, target: &str) -> Option<OpenCodePermissionAction> {
    let matches = |pattern: &str, text: &str| {
        let source = pattern.replace('.', r"\.").replace('*', ".*");
        rt::Regex::new(&format!("^{source}$"), "").unwrap().test(text)
    };
    rules.iter().rev().find(|rule| matches(&rule.permission, permission) && matches(&rule.pattern, target)).map(|rule| rule.action)
}

fn names(commands: &[SlashCommand]) -> Vec<&str> {
    commands.iter().map(|command| command.name.as_str()).collect()
}

// --- the decision mapping table, OpenCode column ---

/// every decision maps to the reply the OpenCode column names
#[test]
fn every_decision_maps_to_the_reply_the_open_code_column_names() {
    let table = [
        (ApprovalDecision::Accept, OpenCodePermissionReply::Once),
        (ApprovalDecision::AcceptForSession, OpenCodePermissionReply::Always),
        (ApprovalDecision::AcceptAlways, OpenCodePermissionReply::Always),
        (ApprovalDecision::Decline, OpenCodePermissionReply::Reject),
        (ApprovalDecision::Cancel, OpenCodePermissionReply::Reject),
    ];
    for (decision, expected) in table {
        assert_eq!(to_open_code_permission_reply(decision), expected, "decision {decision:?}");
    }
}

/// the card falls back to the default four when the ask names no patterns
#[test]
fn the_card_falls_back_to_the_default_four_when_the_ask_names_no_patterns() {
    let options = approval_options_for(&OpenCodePermissionRequest {
        id: "per_1".into(),
        session_id: "ses_1".into(),
        permission: "webfetch".into(),
        patterns: vec![],
        ..Default::default()
    });
    assert_eq!(
        options.iter().map(|option| option.decision).collect::<Vec<_>>(),
        [ApprovalDecision::Accept, ApprovalDecision::AcceptForSession, ApprovalDecision::Decline, ApprovalDecision::Cancel]
    );
    let workspace = options.iter().find(|option| option.decision == ApprovalDecision::AcceptForSession);
    let warning = workspace.and_then(|option| option.warning.as_deref()).unwrap_or_default();
    assert!(warning.contains("other OpenCode sessions in this workspace"), "{warning}");
}

/// a permission maps to a canonical request type
#[test]
fn a_permission_maps_to_a_canonical_request_type() {
    assert_eq!(map_permission_to_request_type("read"), CanonicalRequestType::FileReadApproval);
    assert_eq!(map_permission_to_request_type("edit"), CanonicalRequestType::FileChangeApproval);
    assert_eq!(map_permission_to_request_type("bash"), CanonicalRequestType::CommandExecutionApproval);
    // Every other OpenCode permission still needs an actionable card.
    assert_eq!(map_permission_to_request_type("doom_loop"), CanonicalRequestType::CommandExecutionApproval);
    assert_eq!(map_permission_to_request_type("external_directory"), CanonicalRequestType::CommandExecutionApproval);
}

// --- the permission-mode table, OpenCode column ---

/// full access: `*`→allow plus an explicit external_directory allow
#[test]
fn full_access_allows_everything_plus_an_explicit_external_directory() {
    assert_eq!(
        build_open_code_permission_rules(RuntimeMode::FullAccess),
        [OpenCodePermissionRule::new("*", "*", Allow), OpenCodePermissionRule::new("external_directory", "*", Allow)]
    );
}

/// supervised: `*`→ask, reads allow except `.env`
#[test]
fn supervised_asks_and_allows_reads_except_env() {
    let rules = build_open_code_permission_rules(RuntimeMode::ApprovalRequired);
    assert_eq!(decision_for(&rules, "a_tool_no_rule_names", "anything"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/a.ts"), Some(Allow));
    assert_eq!(decision_for(&rules, "read", "/repo/.env"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/.env.local"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/.env.example"), Some(Allow));
    assert_eq!(decision_for(&rules, "edit", "anything"), Some(Ask));
}

/// accept edits permits edits while shell and sensitive reads still ask
#[test]
fn accept_edits_permits_edits_while_shell_and_sensitive_reads_still_ask() {
    let rules = build_open_code_permission_rules(RuntimeMode::AutoAcceptEdits);
    assert_eq!(decision_for(&rules, "edit", "anything"), Some(Allow));
    assert_eq!(decision_for(&rules, "bash", "anything"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/.env"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/.env.local"), Some(Ask));
}

/// auto keeps supervised approval for edits, shell and sensitive reads
#[test]
fn auto_keeps_supervised_approval_for_edits_shell_and_sensitive_reads() {
    let rules = build_open_code_permission_rules(RuntimeMode::Auto);
    assert_eq!(decision_for(&rules, "a_tool_no_rule_names", "anything"), Some(Ask));
    assert_eq!(decision_for(&rules, "edit", "anything"), Some(Ask));
    assert_eq!(decision_for(&rules, "bash", "anything"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/.env"), Some(Ask));
    assert_eq!(decision_for(&rules, "read", "/repo/.env.local"), Some(Ask));
}

/// the read-only and always-allowed tools are exactly the documented set
#[test]
fn the_read_only_and_always_allowed_tools_are_exactly_the_documented_set() {
    let rules = build_open_code_permission_rules(RuntimeMode::ApprovalRequired);
    for permission in ["glob", "grep", "lsp", "skill", "todowrite", "question"] {
        assert_eq!(decision_for(&rules, permission, "anything"), Some(Allow), "{permission} must be allowed");
    }
    for permission in ["bash", "webfetch", "websearch", "codesearch", "external_directory", "doom_loop"] {
        assert_eq!(decision_for(&rules, permission, "anything"), Some(Ask), "{permission} must ask");
    }
}

// --- what the adapter synthesises ---

/// a real command list keeps `/compact` first and drops skill-sourced rows
#[test]
fn a_real_command_list_keeps_compact_first_and_drops_skill_sourced_rows() {
    let inventory = OpenCodeInventory {
        providers: ProviderListResponse { default: Some(Default::default()), ..Default::default() },
        commands: vec![
            OpenCodeCommandRow {
                name: "fixture".into(),
                description: Some("a fixture command".into()),
                hints: Some(vec!["arg".into()]),
                ..Default::default()
            },
            OpenCodeCommandRow { name: "a-skill".into(), source: Some("skill".into()), ..Default::default() },
            OpenCodeCommandRow { name: "compact".into(), description: Some("the provider's own".into()), ..Default::default() },
        ],
        ..Default::default()
    };
    let commands = build_snapshot(BuildSnapshotInput::new("1.18.32", "2026-09-21T00:00:00.000Z", &inventory)).slash_commands;
    assert_eq!(
        names(&commands),
        ["compact", "fixture"],
        "skill rows reappear as skills; a provider `compact` never shadows the host one"
    );
    assert_eq!(commands[1].input.as_ref().map(|input| input.hint.as_str()), Some("arg"));
}

/// a not-installed snapshot advertises no `/effort` either
#[test]
fn a_not_installed_snapshot_advertises_no_effort_either() {
    // It carries `models: []`, so no reasoning descriptor exists at all.
    let snapshot =
        unusable_snapshot(UnusableSnapshotInput { installed: false, version: None, checked_at: "2026-09-21T00:00:00.000Z", ..Default::default() });
    assert_eq!(names(&snapshot.slash_commands), ["compact"]);
    assert_eq!(snapshot.models, []);
}
