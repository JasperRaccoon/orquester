//! Port of apps/daemon/src/mcp/gate/policy.ts
//!
//! The gate (unified MCP design 2026-10-15 §5.2, §5.4, §6): one pure, table-driven decision per chat call: `allow`, a `card`
//! (kind, family) or `deny` (code, the fix in words). The executor (`mcp/executor.rs`) gathers the facts (`mcp/gate/scope.rs`),
//! asks here, and then looks for a grant or opens the card through the `ApprovalPort`. External callers never reach this module:
//! they are full trust (address validation only).
//!
//! The matrix (§5.2), by the caller's permission mode: `full` = `full-access`, `trusted` = `auto` or `full-access`:
//!
//! | Target                        | Read metadata      | Read content          | Act                       | Admin           |
//! |-------------------------------|--------------------|-----------------------|---------------------------|-----------------|
//! | own project / global / none   | allow              | allow                 | allow                     | card            |
//! | other project, same workspace | allow              | trusted: allow · card | full: allow · card        | card (no grant) |
//! | other workspace               | full: allow · card | full: allow · card    | card (grantable for full) | card (no grant) |
//!
//! A workspace-level target (`scope.workspaces`: data a workspace owns outside its projects) uses the `own` row in the caller's
//! own workspace and the `other workspace` row elsewhere, but is never grantable: its Act card names no target project, and an
//! Admin call reaching one is cross-project. Like the Global row, it is only for user-visible, undoable data (todo lists);
//! anything affecting other projects' sessions or execution (the workspace git identity, its settings) is Admin instead.
//!
//! Over it: Admin is a card in EVERY mode (ruling S1), refused while planning, and `ADMIN_NOT_AVAILABLE` for a workflow-owned
//! caller at once; a workflow-owned caller's every card becomes a denial, and its cross-project Act is denied in every mode
//! (§5.4); while planning, a data-changing Act is refused unless `plan_safe` (a turn-causing Act carries the plan on, §5.3); a
//! path outside a project, a refused self target and a target that is not an own child are denied before anything else. Grant
//! options are the executor's (`grant_options_for`).
//!
//! boxes: a tool that spends the owner's money or subscription quota (`spend_family`: `create_box`, `box_lend_accounts`) opens a
//! `spend` card in every mode, for a workflow-owned caller too, and is refused only while planning.
use orq_api_agent_chat_13::api_pkg::agent_chat::{RUNTIME_MODES, RuntimeMode};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AdminFamily, ApprovalFamily, ApprovalKind, ScopeClaim, ScopeReads, ScopeSelf, SpendFamily, ThreadCaller, Tier,
};
use serde::{Deserialize, Serialize};

/// Where a target project lies relative to the caller (§5.2). Global targets and calls naming none are `Own`.
pub use orq_mcp_2::mcp::addressing::TargetClass;

/// A project the call reaches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateTarget {
    /// Canonical project path.
    pub project: String,
    pub workspace: String,
    pub class: TargetClass,
}

/// A target known by its workspace alone: an entry of [`GateFacts::pending_targets`] or [`GateFacts::workspace_targets`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateWorkspaceTarget {
    pub workspace: String,
    pub class: TargetClass,
}

/// The part of a [`GateInput`] that `gate_facts` (`mcp/gate/scope.rs`) looks up. The default reaches nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateFacts {
    /// Every project the call reaches: `scope.projects`, the projects of `scope.paths`, classified.
    pub targets: Vec<GateTarget>,
    /// `scope.pending_projects`, classified by workspace (a project not created yet is never `Own`).
    pub pending_targets: Vec<GateWorkspaceTarget>,
    /// `scope.unknown_projects`: no project now, so unclassifiable: a card in every mode, never grantable.
    pub unknown_targets: Vec<String>,
    /// `scope.workspaces` (workspace-level data, outside any project), classified: the caller's own workspace reads as `Own`, any
    /// other (or every one, for a caller bound to no project) as `OtherWorkspace`, never `SameWorkspace`: the matrix's row for it
    /// applies (S13).
    pub workspace_targets: Vec<GateWorkspaceTarget>,
    /// `scope.paths` that lie inside no project (ruling S6).
    pub denied_paths: Vec<String>,
    /// `scope.sessions` that are not the caller's own children, when `scope.own_children_only` is set.
    pub not_own_children: Vec<String>,
}

/// What the executor learned about the call before asking the gate.
#[derive(Clone)]
pub struct GateInput {
    pub tool: String,
    /// The tier of THIS call (a per-call tier already resolved).
    pub tier: Tier,
    /// The Admin family of this call (resolved), when the tier is `Admin`.
    pub admin_family: Option<AdminFamily>,
    pub plan_safe: bool,
    /// boxes: the tool's `spend_family`: every call spends money, a `spend` card in every mode.
    pub spend_family: Option<SpendFamily>,
    pub caller: ThreadCaller,
    pub scope: ScopeClaim,
    /// TS spreads these into the input itself.
    pub facts: GateFacts,
}

rt::string_enum! {
    /// The code of a refusal.
    pub enum GateDenyCode { PermissionDenied = "PERMISSION_DENIED", AdminNotAvailable = "ADMIN_NOT_AVAILABLE" }
}

/// The `card` case of a [`GateDecision`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateCard {
    /// `Admin`, `Boundary` or `Spend` (boxes: a call that spends the owner's money); never the legacy `Toolset`.
    pub approval_kind: ApprovalKind,
    pub family: ApprovalFamily,
    /// Admin: the call reaches a project other than the caller's own (never grantable).
    pub cross_project: bool,
    /// `cross-project` Act: the single other-workspace project a grant would be for; `None`: no grant.
    pub target_project_path: Option<String>,
    /// Why a card is needed, in words for the card and the log.
    pub reason: String,
}

/// What the gate decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    Deny { code: GateDenyCode, message: String },
    Card(GateCard),
}

/// One row of [`NO_CARD_FROM`], by access; `None`: always a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoCardFromAccess {
    pub metadata: Option<RuntimeMode>,
    pub content: Option<RuntimeMode>,
    pub act: Option<RuntimeMode>,
}

/// The type of [`NO_CARD_FROM`]: a row per target class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoCardFrom {
    pub own: NoCardFromAccess,
    pub same_workspace: NoCardFromAccess,
    pub other_workspace: NoCardFromAccess,
}

impl NoCardFrom {
    /// The row of `class`.
    pub const fn row(&self, class: TargetClass) -> &NoCardFromAccess {
        match class {
            TargetClass::Own => &self.own,
            TargetClass::SameWorkspace => &self.same_workspace,
            TargetClass::OtherWorkspace => &self.other_workspace,
        }
    }
}

/// The narrowest caller mode that needs NO card, per target class and access; `None`: always a card (§5.2). Modes widen in
/// `RUNTIME_MODES` order: approval-required < auto-accept-edits < auto < full-access.
pub const NO_CARD_FROM: NoCardFrom = NoCardFrom {
    own: NoCardFromAccess {
        metadata: Some(RuntimeMode::ApprovalRequired),
        content: Some(RuntimeMode::ApprovalRequired),
        act: Some(RuntimeMode::ApprovalRequired),
    },
    same_workspace: NoCardFromAccess {
        metadata: Some(RuntimeMode::ApprovalRequired),
        content: Some(RuntimeMode::Auto),
        act: Some(RuntimeMode::FullAccess),
    },
    other_workspace: NoCardFromAccess { metadata: Some(RuntimeMode::FullAccess), content: Some(RuntimeMode::FullAccess), act: None },
};

#[derive(Clone, Copy)]
enum Access {
    Metadata,
    Content,
    Act,
}

impl NoCardFromAccess {
    const fn get(&self, access: Access) -> Option<RuntimeMode> {
        match access {
            Access::Metadata => self.metadata,
            Access::Content => self.content,
            Access::Act => self.act,
        }
    }
}

/// The card family when [`NO_CARD_FROM`] asks for a card for another project of the same workspace, or of another one.
const fn card_family(other_workspace: bool, access: Access) -> ApprovalFamily {
    match access {
        Access::Act => ApprovalFamily::CrossProject,
        Access::Metadata | Access::Content if other_workspace => ApprovalFamily::CrossWorkspaceRead,
        Access::Metadata | Access::Content => ApprovalFamily::CrossProjectRead,
    }
}

/// A permission mode's breadth; an unknown mode is the narrowest (fail closed).
fn breadth(mode: &str) -> Option<usize> {
    RUNTIME_MODES.iter().position(|known| known.as_str() == mode)
}

fn needs_card(class: TargetClass, access: Access, mode: &str) -> bool {
    NO_CARD_FROM.row(class).get(access).is_none_or(|from| breadth(mode) < breadth(from.as_str()))
}

fn deny(code: GateDenyCode, message: impl Into<String>) -> GateDecision {
    GateDecision::Deny { code, message: message.into() }
}

/// What a spend family's call spends, as the planning denial and the card's reason say it.
const fn spend_words(family: SpendFamily) -> (&'static str, &'static str) {
    match family {
        SpendFamily::Boxes | SpendFamily::Devices => ("rents a machine that costs money", "renting a machine that costs money"),
        SpendFamily::Accounts => ("lends account logins that use subscription quota", "lending account logins that use subscription quota"),
        SpendFamily::Machines => ("turns on one of the owner's machines", "waking one of your machines set to Ask first"),
    }
}

const WORKFLOW_OWNED: &str = "This chat runs inside an automated workflow, where nobody can approve";

/// The gate. Pure: every fact it needs is in `input`.
pub fn gate(input: &GateInput) -> GateDecision {
    gate_in_mode(input, input.caller.runtime_mode.as_str())
}

/// [`gate`] with the caller's permission mode as spelled: one this build does not know is the narrowest.
fn gate_in_mode(input: &GateInput, mode: &str) -> GateDecision {
    use GateDenyCode::{AdminNotAvailable, PermissionDenied};
    let GateInput { tool, caller, scope, facts, .. } = input;
    let unknown = !facts.unknown_targets.is_empty();
    let away = facts.targets.iter().any(|target| target.class != TargetClass::Own)
        || !facts.pending_targets.is_empty()
        || facts.workspace_targets.iter().any(|target| target.class != TargetClass::Own);
    if let Some(path) = facts.denied_paths.first() {
        let path = clip_text(path, MAX_ECHO_CHARS);
        return deny(
            PermissionDenied,
            format!("\"{path}\" is not inside a project: paths must lie inside a project directory (\"<workspace>/<project>/…\", list_projects)."),
        );
    }
    if scope.self_ == Some(ScopeSelf::Refuse) && scope.sessions.contains(&caller.thread_id) {
        return deny(PermissionDenied, format!("{tool} cannot target this chat itself."));
    }
    if !facts.not_own_children.is_empty() {
        return deny(PermissionDenied, scope.own_children_only.clone().unwrap_or_else(|| format!("{tool} acts only on chats this chat created.")));
    }
    let workflow_acts_away = input.tier == Tier::Act && caller.workflow_owned && (away || unknown);
    let deny_acting_away =
        || deny(PermissionDenied, format!("{WORKFLOW_OWNED} work in another project: {tool} may act only in this chat's own project."));

    // boxes: a call that spends the owner's money or quota (Ephemeral AI VMs spec §13.2): a card in EVERY mode, a workflow-owned
    // chat included (its card waits for the owner, who gets a push, and expires as a timeout); never a grant; never while planning.
    if let Some(family) = input.spend_family {
        // A spend that also reaches another project (an account card on `create_session`) stays refused for a workflow's chat (§5.4).
        if workflow_acts_away {
            return deny_acting_away();
        }
        let (planning, reason) = spend_words(family);
        if caller.planning {
            return deny(PermissionDenied, format!("You are planning: {tool} {planning}. Propose it in your plan instead."));
        }
        return GateDecision::Card(GateCard {
            approval_kind: ApprovalKind::Spend,
            family: family.into(),
            cross_project: false,
            target_project_path: None,
            reason: reason.into(),
        });
    }

    // Admin (§6): a card in every permission mode; never while planning; never for a workflow-owned chat.
    if input.tier == Tier::Admin {
        if caller.workflow_owned {
            return deny(
                AdminNotAvailable,
                format!("{WORKFLOW_OWNED} {tool}: it is not available here. Say what you need in your final reply instead."),
            );
        }
        if caller.planning {
            return deny(
                PermissionDenied,
                format!("You are planning: {tool} makes a change that needs the user's approval. Propose it in your plan instead."),
            );
        }
        let Some(family) = input.admin_family else {
            // A catalog tool whose Admin call names no family is a bug: never a card the user cannot judge.
            return deny(PermissionDenied, format!("{tool} is not available: it declares no approval family."));
        };
        // Workspace-level data lies outside the caller's project wherever it is: never a grant.
        let cross_project = away || !facts.workspace_targets.is_empty() || unknown;
        let reason = if cross_project { "a change outside this chat's project" } else { "a change that needs the user's approval" };
        return GateDecision::Card(GateCard {
            approval_kind: ApprovalKind::Admin,
            family: family.into(),
            cross_project,
            target_project_path: None,
            reason: reason.into(),
        });
    }

    if input.tier == Tier::Act && caller.planning && !input.plan_safe && scope.writes {
        return deny(PermissionDenied, format!("You are planning: {tool} changes data. Propose it in your plan instead."));
    }

    // Workflow-owned callers never act across projects, in any mode (§5.4).
    if workflow_acts_away {
        return deny_acting_away();
    }

    let boundary = |family: ApprovalFamily, target_project_path: Option<String>, reason: &str| GateCard {
        approval_kind: ApprovalKind::Boundary,
        family,
        cross_project: true,
        target_project_path,
        reason: reason.into(),
    };
    // The classes and projects that need a card. A pending project or a workspace-level target names no project (`None`): its card
    // is never grantable.
    let projects = || facts.targets.iter().map(|target| (target.class, Some(&target.project)));
    let by_workspace = |targets: &'_ [GateWorkspaceTarget]| targets.iter().map(|target| (target.class, None)).collect::<Vec<_>>();
    let is_other = |(class, _): &(TargetClass, Option<&String>)| *class == TargetClass::OtherWorkspace;
    // The cards the matrix asks for: Act first (it covers what the call reads), then reads.
    let mut card = None;
    if input.tier == Tier::Act {
        let carded: Vec<_> = projects()
            .chain(by_workspace(&facts.pending_targets))
            .chain(by_workspace(&facts.workspace_targets))
            .filter(|(class, _)| *class != TargetClass::Own && needs_card(*class, Access::Act, mode))
            .collect();
        if unknown {
            // Unclassifiable: a card in every mode, and never a grant (no single known target).
            card = Some(boundary(ApprovalFamily::CrossProject, None, "an action in a project that no longer exists"));
        } else if !carded.is_empty() {
            let single = match carded[..] {
                [(TargetClass::OtherWorkspace, project)] => project.filter(|project| !project.is_empty()).cloned(),
                _ => None,
            };
            let reason = if carded.iter().any(is_other) { "an action in another workspace" } else { "an action in another project" };
            card = Some(boundary(ApprovalFamily::CrossProject, single, reason));
        }
    }
    let access = match scope.reads {
        ScopeReads::None => None,
        ScopeReads::Metadata => Some(Access::Metadata),
        ScopeReads::Content => Some(Access::Content),
    };
    if let (None, Some(access)) = (&card, access) {
        let carded: Vec<_> = projects()
            .chain(by_workspace(&facts.workspace_targets))
            .filter(|(class, _)| *class != TargetClass::Own && needs_card(*class, access, mode))
            .collect();
        if unknown {
            card = Some(boundary(card_family(true, access), None, "reading a project that no longer exists"));
        } else if !carded.is_empty() {
            // The wider boundary names the card.
            let other = carded.iter().any(is_other);
            let reason = if other { "reading another workspace's chats or files" } else { "reading another project's content" };
            card = Some(boundary(card_family(other, access), None, reason));
        }
    }
    let Some(card) = card else { return GateDecision::Allow };
    if caller.workflow_owned {
        return deny(PermissionDenied, format!("{WORKFLOW_OWNED} {}: {tool} may not do it here.", card.reason));
    }
    GateDecision::Card(card)
}

#[cfg(test)]
#[path = "policy_test.rs"]
mod policy_test;
