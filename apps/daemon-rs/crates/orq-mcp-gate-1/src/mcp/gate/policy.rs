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
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_mcp_catalog_1::mcp::catalog::contract::{AdminFamily, ApprovalFamily, ApprovalKind, ScopeClaim, SpendFamily, ThreadCaller, Tier};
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

/// The gate. Pure: every fact it needs is in `input`.
pub fn gate(input: &GateInput) -> GateDecision {
    let _ = input;
    todo!()
}
