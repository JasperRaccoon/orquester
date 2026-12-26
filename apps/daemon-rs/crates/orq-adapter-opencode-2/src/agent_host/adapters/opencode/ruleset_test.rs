//! Port of apps/daemon/src/agent-host/adapters/opencode/ruleset.test.ts
//!
//! The OpenCode column of the §4.3 decision table and the §4.4 permission-mode table: every row, asserted against the rules the adapter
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

fn rule_for(rules: &[OpenCodePermissionRule], permission: &str, pattern: &str) -> Option<OpenCodePermissionAction> {
    rules.iter().find(|rule| rule.permission == permission && rule.pattern == pattern).map(|rule| rule.action)
}

fn names(commands: &[SlashCommand]) -> Vec<&str> {
    commands.iter().map(|command| command.name.as_str()).collect()
}

// --- §4.3: the decision mapping table, OpenCode column ---

/// §4.3: every decision maps to the reply the OpenCode column names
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

/// §4.3: the card falls back to the default four when the ask names no patterns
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

/// §4.3: a permission maps to a canonical request type
#[test]
fn a_permission_maps_to_a_canonical_request_type() {
    assert_eq!(map_permission_to_request_type("read"), CanonicalRequestType::FileReadApproval);
    assert_eq!(map_permission_to_request_type("edit"), CanonicalRequestType::FileChangeApproval);
    assert_eq!(map_permission_to_request_type("bash"), CanonicalRequestType::CommandExecutionApproval);
    // Every other OpenCode permission still needs an actionable card.
    assert_eq!(map_permission_to_request_type("doom_loop"), CanonicalRequestType::CommandExecutionApproval);
    assert_eq!(map_permission_to_request_type("external_directory"), CanonicalRequestType::CommandExecutionApproval);
}

// --- §4.4: the permission-mode table, OpenCode column ---

/// §4.4 full access: `*`→allow plus an explicit external_directory allow
#[test]
fn full_access_allows_everything_plus_an_explicit_external_directory() {
    assert_eq!(
        build_open_code_permission_rules(RuntimeMode::FullAccess),
        [OpenCodePermissionRule::new("*", "*", Allow), OpenCodePermissionRule::new("external_directory", "*", Allow)]
    );
}

/// §4.4 supervised: `*`→ask, reads allow except `.env`
#[test]
fn supervised_asks_and_allows_reads_except_env() {
    let rules = build_open_code_permission_rules(RuntimeMode::ApprovalRequired);
    assert_eq!(rule_for(&rules, "*", "*"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*"), Some(Allow));
    assert_eq!(rule_for(&rules, "read", "*.env"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*.env.*"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*.env.example"), Some(Allow));
    assert_eq!(rule_for(&rules, "edit", "*"), Some(Ask));
}

/// §4.4 accept edits permits edits while shell and sensitive reads still ask
#[test]
fn accept_edits_permits_edits_while_shell_and_sensitive_reads_still_ask() {
    let rules = build_open_code_permission_rules(RuntimeMode::AutoAcceptEdits);
    assert_eq!(rule_for(&rules, "edit", "*"), Some(Allow));
    assert_eq!(rule_for(&rules, "bash", "*"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*.env"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*.env.*"), Some(Ask));
}

/// §4.4 auto keeps supervised approval for edits, shell and sensitive reads
#[test]
fn auto_keeps_supervised_approval_for_edits_shell_and_sensitive_reads() {
    let rules = build_open_code_permission_rules(RuntimeMode::Auto);
    assert_eq!(rule_for(&rules, "*", "*"), Some(Ask));
    assert_eq!(rule_for(&rules, "edit", "*"), Some(Ask));
    assert_eq!(rule_for(&rules, "bash", "*"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*.env"), Some(Ask));
    assert_eq!(rule_for(&rules, "read", "*.env.*"), Some(Ask));
}

/// §4.4: the read-only and always-allowed tools are exactly the documented set
#[test]
fn the_read_only_and_always_allowed_tools_are_exactly_the_documented_set() {
    let rules = build_open_code_permission_rules(RuntimeMode::ApprovalRequired);
    for permission in ["glob", "grep", "lsp", "skill", "todowrite", "question"] {
        assert_eq!(rule_for(&rules, permission, "*"), Some(Allow), "{permission} must be allowed");
    }
    for permission in ["bash", "webfetch", "websearch", "codesearch", "external_directory", "doom_loop"] {
        assert_eq!(rule_for(&rules, permission, "*"), Some(Ask), "{permission} must ask");
    }
}

// --- §4.6.3 / §4.6.5(a): what the adapter synthesises ---

/// §4.6.3: a real command list keeps `/compact` first and drops skill-sourced rows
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

/// R2-11: a not-installed snapshot advertises no `/effort` either
#[test]
fn a_not_installed_snapshot_advertises_no_effort_either() {
    // It carries `models: []`, so no reasoning descriptor exists at all.
    let snapshot =
        unusable_snapshot(UnusableSnapshotInput { installed: false, version: None, checked_at: "2026-09-21T00:00:00.000Z", ..Default::default() });
    assert_eq!(names(&snapshot.slash_commands), ["compact"]);
    assert_eq!(snapshot.models, []);
}
