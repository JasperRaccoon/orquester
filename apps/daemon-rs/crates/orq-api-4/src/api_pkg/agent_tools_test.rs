//! Port of packages/api/src/agent-tools.test.ts: toolsets (grouping only), tiers and the grant table (unified MCP design 2026-10-15
//! §7.6, §9.1).
use super::{ApprovalFamily, GrantOptionsInput, GrantScope, RuntimeMode, agent_tools_routes, grant_options_for};

/// grant options: full-access only, never workflow-owned, never cross-project Admin or referenced prompts
#[test]
fn grant_options_full_access_only_never_workflow_owned_never_cross_project_admin_or_referenced_prompts() {
    let base = |family: ApprovalFamily| GrantOptionsInput {
        family,
        caller_runtime_mode: RuntimeMode::FullAccess,
        workflow_owned: false,
        cross_project: false,
        workflow_referenced_prompt: false,
    };
    let none: [GrantScope; 0] = [];
    assert_eq!(grant_options_for(&base(ApprovalFamily::Desktops)), [GrantScope::Chat, GrantScope::Project]);
    assert_eq!(grant_options_for(&base(ApprovalFamily::Workflows)), [GrantScope::Chat]);
    assert_eq!(grant_options_for(&base(ApprovalFamily::AgentProfile)), none);
    assert_eq!(grant_options_for(&GrantOptionsInput { cross_project: true, ..base(ApprovalFamily::Workflows) }), none);
    assert_eq!(grant_options_for(&GrantOptionsInput { cross_project: true, ..base(ApprovalFamily::CrossProject) }), [GrantScope::Chat]);
    assert_eq!(grant_options_for(&GrantOptionsInput { workflow_referenced_prompt: true, ..base(ApprovalFamily::Workflows) }), none);
    assert_eq!(grant_options_for(&GrantOptionsInput { workflow_owned: true, ..base(ApprovalFamily::Desktops) }), none);
    for mode in [RuntimeMode::ApprovalRequired, RuntimeMode::AutoAcceptEdits, RuntimeMode::Auto] {
        assert_eq!(grant_options_for(&GrantOptionsInput { caller_runtime_mode: mode, ..base(ApprovalFamily::Desktops) }), none, "{mode:?}");
    }
}

/// routes
#[test]
fn routes() {
    assert_eq!(agent_tools_routes::SETTINGS, "/api/agent-tools");
    assert_eq!(agent_tools_routes::GRANTS, "/api/agent-tools/grants");
    assert_eq!(agent_tools_routes::grant("g/1"), "/api/agent-tools/grants/g%2F1");
}
