//! Port of apps/daemon/src/mcp/gate/policy.test.ts
use super::{GateCard, GateDecision, GateDenyCode, GateFacts, GateInput, GateTarget, GateWorkspaceTarget, TargetClass, gate, gate_in_mode};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RUNTIME_MODES, RuntimeMode};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_mcp_catalog_1::mcp::catalog::contract::{AdminFamily, ApprovalKind, ScopeClaim, ScopeReads, ScopeSelf, ThreadCaller, Tier};

const FULL: RuntimeMode = RuntimeMode::FullAccess;

fn target(project: &str, workspace: &str, class: TargetClass) -> GateTarget {
    GateTarget { project: project.into(), workspace: workspace.into(), class }
}
fn own() -> GateTarget {
    target("/w/acme/api", "acme", TargetClass::Own)
}
fn same() -> GateTarget {
    target("/w/acme/web", "acme", TargetClass::SameWorkspace)
}
fn other() -> GateTarget {
    target("/w/beta/app", "beta", TargetClass::OtherWorkspace)
}
/// `TARGETS`, by name.
fn all_targets() -> [(&'static str, Vec<GateTarget>); 4] {
    [("own", vec![own()]), ("global", vec![]), ("same-workspace", vec![same()]), ("other-workspace", vec![other()])]
}

fn caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: "Me".into(),
        project_path: "/w/acme/api".into(),
        workspace: "acme".into(),
        cwd: "/w/acme/api".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "c".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}
fn in_mode(runtime_mode: RuntimeMode) -> ThreadCaller {
    ThreadCaller { runtime_mode, ..caller() }
}
fn workflow_owned(runtime_mode: RuntimeMode) -> ThreadCaller {
    ThreadCaller { workflow_owned: true, ..in_mode(runtime_mode) }
}

fn reads(reads: ScopeReads) -> ScopeClaim {
    ScopeClaim { reads, ..Default::default() }
}
fn writes() -> ScopeClaim {
    ScopeClaim { writes: true, ..Default::default() }
}
fn on_session(id: &str) -> ScopeClaim {
    ScopeClaim { sessions: vec![id.into()], ..Default::default() }
}

fn to(targets: impl Into<Vec<GateTarget>>) -> GateFacts {
    GateFacts { targets: targets.into(), ..Default::default() }
}
fn pending(targets: impl Into<Vec<GateTarget>>) -> GateFacts {
    let pending = GateWorkspaceTarget { workspace: "acme".into(), class: TargetClass::SameWorkspace };
    GateFacts { pending_targets: vec![pending], ..to(targets) }
}
fn denied(path: &str) -> GateFacts {
    GateFacts { denied_paths: vec![path.into()], ..Default::default() }
}

fn input(tier: Tier) -> GateInput {
    GateInput {
        tool: "t".into(),
        tier,
        admin_family: None,
        plan_safe: false,
        spend_family: None,
        caller: caller(),
        scope: ScopeClaim::default(),
        facts: GateFacts::default(),
    }
}
fn read(caller: ThreadCaller, scope: ScopeClaim, facts: GateFacts) -> GateInput {
    GateInput { caller, scope, facts, ..input(Tier::Read) }
}
fn act(caller: ThreadCaller, scope: ScopeClaim, facts: GateFacts) -> GateInput {
    GateInput { caller, scope, facts, ..input(Tier::Act) }
}
fn admin(family: AdminFamily, caller: ThreadCaller, facts: GateFacts) -> GateInput {
    GateInput { admin_family: Some(family), caller, facts, ..input(Tier::Admin) }
}

/// A decision as a short string: `allow`, `card:<kind>:<family>`, `deny:<code>`.
fn short(decision: &GateDecision) -> String {
    match decision {
        GateDecision::Allow => ALLOW.into(),
        GateDecision::Deny { code, .. } => format!("deny:{code}"),
        GateDecision::Card(card) => format!("card:{}:{}", card.approval_kind, card.family),
    }
}
#[track_caller]
fn check(input: &GateInput, expected: &str, what: &str) {
    assert_eq!(short(&gate(input)), expected, "{what}");
}
#[track_caller]
fn card(decision: GateDecision) -> GateCard {
    match decision {
        GateDecision::Card(card) => card,
        other => panic!("not a card: {other:?}"),
    }
}
#[track_caller]
fn denial(decision: GateDecision) -> String {
    match decision {
        GateDecision::Deny { message, .. } => message,
        other => panic!("not a denial: {other:?}"),
    }
}

const ALLOW: &str = "allow";
const DENIED: &str = "deny:PERMISSION_DENIED";
const CARD_XWS_READ: &str = "card:boundary:cross-workspace-read";
const CARD_XP_READ: &str = "card:boundary:cross-project-read";
const CARD_XP_ACT: &str = "card:boundary:cross-project";

/// The §5.2 matrix, written out per mode ([approval-required, auto-accept-edits, auto, full-access]); its rows are in the order of
/// `all_targets`.
const MATRIX: [(&str, [[&str; 4]; 4]); 3] = [
    ("metadata", [[ALLOW; 4], [ALLOW; 4], [ALLOW; 4], [CARD_XWS_READ, CARD_XWS_READ, CARD_XWS_READ, ALLOW]]),
    (
        "content",
        [[ALLOW; 4], [ALLOW; 4], [CARD_XP_READ, CARD_XP_READ, ALLOW, ALLOW], [CARD_XWS_READ, CARD_XWS_READ, CARD_XWS_READ, ALLOW]],
    ),
    ("act", [[ALLOW; 4], [ALLOW; 4], [CARD_XP_ACT, CARD_XP_ACT, CARD_XP_ACT, ALLOW], [CARD_XP_ACT; 4]]),
];

/// "the §5.2 matrix: reads and acts by target class and permission mode"
#[test]
fn the_matrix() {
    assert_eq!(RUNTIME_MODES.iter().map(|mode| mode.as_str()).collect::<Vec<_>>(), ["approval-required", "auto-accept-edits", "auto", "full-access"]);
    for (access, rows) in MATRIX {
        for ((name, targets), expected) in all_targets().into_iter().zip(rows) {
            for (&mode, expected) in RUNTIME_MODES.iter().zip(expected) {
                let input = match ScopeReads::from_name(access) {
                    Some(class) => read(in_mode(mode), reads(class), to(targets.clone())),
                    None => act(in_mode(mode), writes(), to(targets.clone())),
                };
                check(&input, expected, &format!("{access} × {name} × {mode}"));
            }
        }
    }
}

/// "Admin: a card in EVERY permission mode, cross-project marked, never while planning, never for a workflow-owned chat"
#[test]
fn admin_is_a_card_in_every_permission_mode() {
    for &mode in RUNTIME_MODES {
        for (name, targets) in all_targets() {
            let decision = gate(&admin(AdminFamily::Desktops, in_mode(mode), to(targets)));
            assert_eq!(short(&decision), "card:admin:desktops", "{name} × {mode}");
            assert_eq!(card(decision).cross_project, name == "same-workspace" || name == "other-workspace", "{name} crossProject");
        }
        let planning = gate(&admin(AdminFamily::Workflows, ThreadCaller { planning: true, ..in_mode(mode) }, to([own()])));
        assert_eq!(short(&planning), DENIED);
        assert!(denial(planning).contains("planning"));
        let owned = admin(AdminFamily::Workflows, ThreadCaller { planning: true, ..workflow_owned(mode) }, to([own()]));
        check(&owned, "deny:ADMIN_NOT_AVAILABLE", "workflow-owned wins over planning: never a card");
    }
    // A temp project not created yet is never the caller's own.
    assert!(card(gate(&admin(AdminFamily::Workflows, caller(), pending([own()])))).cross_project);
    // An Admin call that names no family is refused, never a card the user cannot judge.
    check(&GateInput { facts: to([own()]), ..input(Tier::Admin) }, DENIED, "no family");
}

/// "workflow-owned callers: every card becomes a denial; cross-project Act is denied in every mode; own-project work is allowed"
#[test]
fn a_workflow_owned_callers_every_card_becomes_a_denial() {
    for &mode in RUNTIME_MODES {
        let who = || workflow_owned(mode);
        check(&act(who(), writes(), to([own()])), ALLOW, mode.as_str());
        check(&read(who(), reads(ScopeReads::Content), to([own()])), ALLOW, mode.as_str());
        check(&act(who(), writes(), to([same()])), DENIED, &format!("act same {mode}"));
        check(&act(who(), writes(), to([other()])), DENIED, &format!("act other {mode}"));
        check(&act(who(), ScopeClaim::default(), pending([])), DENIED, "pending");
        let expected = if mode == FULL { ALLOW } else { DENIED };
        check(&read(who(), reads(ScopeReads::Content), to([other()])), expected, &format!("read other {mode}"));
    }
}

/// "plan mode: reads allowed; turn-causing Act carries on; data-changing Act refused unless planSafe"
#[test]
fn plan_mode_refuses_a_data_changing_act() {
    let planner = || ThreadCaller { planning: true, ..in_mode(FULL) };
    let causes_turn = ScopeClaim { causes_turn_in: vec!["x".into()], ..Default::default() };
    check(&read(planner(), reads(ScopeReads::Content), to([own()])), ALLOW, "read");
    check(&act(planner(), causes_turn, to([own()])), ALLOW, "turn-causing");
    check(&act(planner(), writes(), to([own()])), DENIED, "data-changing");
    check(&GateInput { plan_safe: true, ..act(planner(), writes(), to([own()])) }, ALLOW, "planSafe");
}

/// "paths outside a project, self targets and not-own children are refused before anything else"
#[test]
fn outside_paths_self_targets_and_not_own_children_are_refused_first() {
    let full = || in_mode(FULL);
    let outside = gate(&read(full(), ScopeClaim::default(), denied("/w/acme")));
    assert_eq!(short(&outside), DENIED);
    assert!(denial(outside).contains("inside a project"));
    for (id, on_self, expected) in [("me", ScopeSelf::Refuse, DENIED), ("me", ScopeSelf::Allow, ALLOW), ("other", ScopeSelf::Refuse, ALLOW)] {
        let scope = ScopeClaim { self_: Some(on_self), ..on_session(id) };
        check(&act(full(), scope, GateFacts::default()), expected, &format!("{id} {on_self}"));
    }
    let children_only = |text: &str| ScopeClaim { own_children_only: Some(text.into()), ..on_session("c2") };
    let not_child = GateFacts { not_own_children: vec!["c2".into()], ..Default::default() };
    assert_eq!(
        gate(&act(full(), children_only("Only chats you created."), not_child)),
        GateDecision::Deny { code: GateDenyCode::PermissionDenied, message: "Only chats you created.".into() }
    );
    check(&act(full(), children_only("x"), GateFacts::default()), ALLOW, "own child");
    // Even Admin: an outside path is refused, not carded.
    check(&admin(AdminFamily::Desktops, full(), denied("/etc")), DENIED, "admin outside");
}

/// "cards: Act covers what it reads; the wider boundary names a read card; a grantable cross-project card names its one target"
#[test]
fn cards_name_the_wider_boundary_and_the_one_grantable_target() {
    let scope = ScopeClaim { causes_turn_in: vec!["x".into()], ..reads(ScopeReads::Content) };
    let act_and_read = gate(&act(in_mode(RuntimeMode::Auto), scope, to([same()])));
    assert_eq!(short(&act_and_read), CARD_XP_ACT);
    assert_eq!(card(act_and_read).target_project_path, None, "same workspace: no grant target");
    check(&read(caller(), reads(ScopeReads::Content), to([same(), other()])), CARD_XWS_READ, "both");
    let one = gate(&act(in_mode(FULL), ScopeClaim::default(), to([other()])));
    assert_eq!(card(one).target_project_path, Some(other().project));
    let gamma = target("/w/gamma/x", "gamma", TargetClass::OtherWorkspace);
    let two = gate(&act(in_mode(FULL), ScopeClaim::default(), to([other(), gamma])));
    assert_eq!(short(&two), CARD_XP_ACT);
    assert_eq!(card(two).target_project_path, None, "two targets: no single grant target");
}

/// "an unknown permission mode is the narrowest: every boundary cards"
///
/// A `ThreadCaller` cannot hold such a mode, so this names it to the whole gate as text.
#[test]
fn an_unknown_permission_mode_is_the_narrowest() {
    let odd = |input: GateInput| short(&gate_in_mode(&input, "brand-new-mode"));
    assert_eq!(odd(read(in_mode(FULL), reads(ScopeReads::Content), to([same()]))), CARD_XP_READ);
    assert_eq!(odd(act(in_mode(FULL), ScopeClaim::default(), to([same()]))), CARD_XP_ACT);
}

/// "workspace-level targets (S13): own workspace = own row; another workspace = the other-workspace row (cards below Full access,
/// Act always a card, never grantable)"
#[test]
fn workspace_level_targets_use_the_own_or_the_other_workspace_row() {
    let facts = |workspace: &str, class| GateFacts {
        workspace_targets: vec![GateWorkspaceTarget { workspace: workspace.into(), class }],
        ..Default::default()
    };
    let own = || facts("acme", TargetClass::Own);
    let away = || facts("beta", TargetClass::OtherWorkspace);
    let metadata = || reads(ScopeReads::Metadata);
    // Own workspace: allowed like the caller's own project, in every mode.
    check(&read(caller(), metadata(), own()), ALLOW, "read own");
    check(&act(caller(), writes(), own()), ALLOW, "act own");
    // Another workspace: a read is a card below Full access (never a refusal), allowed in Full access.
    for mode in [RuntimeMode::ApprovalRequired, RuntimeMode::AutoAcceptEdits, RuntimeMode::Auto] {
        check(&read(in_mode(mode), metadata(), away()), CARD_XWS_READ, mode.as_str());
    }
    check(&read(in_mode(FULL), metadata(), away()), ALLOW, "read away, full access");
    // An Act there is a card in every mode, naming no target project: never grantable.
    for mode in [RuntimeMode::ApprovalRequired, FULL] {
        let decision = gate(&act(in_mode(mode), writes(), away()));
        assert_eq!(short(&decision), CARD_XP_ACT, "{mode}");
        assert_eq!(card(decision).target_project_path, None, "no target project: no grant");
    }
    // Admin reaching workspace-level data, even its own workspace's: cross-project (never granted).
    assert!(card(gate(&admin(AdminFamily::Desktops, in_mode(FULL), own()))).cross_project);
    // A workflow-owned chat never acts there, and its read card is a denial.
    check(&act(workflow_owned(FULL), writes(), away()), DENIED, "workflow act");
    check(&read(workflow_owned(RuntimeMode::ApprovalRequired), metadata(), away()), DENIED, "workflow read");
}

/// "an unknown project (a stored path that is no project now): a boundary card in every mode, never a grant target; Admin
/// cross-project; workflow-owned refused"
#[test]
fn an_unknown_project_is_a_boundary_card_in_every_mode() {
    let gone = || vec!["/w/acme/gone".to_owned()];
    let facts = || GateFacts { unknown_targets: gone(), ..Default::default() };
    for &mode in RUNTIME_MODES {
        let decision = gate(&act(in_mode(mode), ScopeClaim { unknown_projects: Some(gone()), ..writes() }, facts()));
        assert_eq!(short(&decision), CARD_XP_ACT, "{mode}");
        let act_card = card(decision);
        assert!(act_card.cross_project && act_card.target_project_path.is_none(), "{mode}");
        let admin_card = card(gate(&GateInput { scope: writes(), ..admin(AdminFamily::SavedPrompts, in_mode(mode), facts()) }));
        assert!(admin_card.approval_kind == ApprovalKind::Admin && admin_card.cross_project, "{mode}");
        check(&read(in_mode(mode), reads(ScopeReads::Metadata), facts()), CARD_XWS_READ, mode.as_str());
    }
    check(&act(workflow_owned(FULL), writes(), facts()), DENIED, "workflow-owned");
}
