//! Port of apps/daemon/src/agent-host/adapters/codex/decisions.ts
//!
//! Codex adapter: approval decisions (spec §4.3, the Codex column).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexSessionRuntime.ts:2107, 2165, 2287-2294`.
//!
//! Three things reality changed (fixtures README observation 2):
//!
//! - `availableDecisions` **exists** on `item/commandExecution/requestApproval` and is the provider's own button set. It is a
//!   *presentation* hint, not a validation whitelist: `decline`, `cancel` and `acceptForSession` are honoured without being
//!   advertised. So we render from it and never gate on it.
//! - The structured `{acceptWithExecpolicyAmendment}` arm is the nearest thing Codex has to §4.3's `acceptAlways`, and the server
//!   offers it paired with `proposedExecpolicyAmendment`: `acceptAlways` takes the amendment when one is proposed and only then
//!   falls back to the documented downgrade to `acceptForSession`.
//! - `item/fileChange/requestApproval` carries **no** `availableDecisions` and its enum has no amendment arms, so it always uses
//!   the default four.
use super::generated::protocol::ExecPolicyAmendment;
use super::generated::protocol::v2::{
    CommandExecutionApprovalDecision, FileChangeApprovalDecision, McpServerElicitationAction, PermissionsRequestApprovalResponse,
    RequestPermissionProfile,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, ApprovalOption};
use std::sync::LazyLock;

/// The default set the UI shows when a provider advertises nothing (§4.3), in T3's order: Cancel, Decline, Always allow this
/// session, Approve.
pub static DEFAULT_APPROVAL_OPTIONS: LazyLock<[ApprovalOption; 4]> = LazyLock::new(|| {
    [
        (ApprovalDecision::Cancel, "Cancel"),
        (ApprovalDecision::Decline, "Decline"),
        (ApprovalDecision::AcceptForSession, "Always allow this session"),
        (ApprovalDecision::Accept, "Approve"),
    ]
    .map(|(decision, label)| ApprovalOption { decision, label: label.into(), warning: None })
});

/// Map one of our five decisions onto the command-approval enum.
///
/// `acceptAlways` takes `{acceptWithExecpolicyAmendment}` when the server proposed one ("allow this command shape permanently"),
/// otherwise it is downgraded to `acceptForSession`.
pub fn to_command_decision(
    decision: ApprovalDecision,
    proposed_execpolicy_amendment: Option<&ExecPolicyAmendment>,
) -> CommandExecutionApprovalDecision {
    let _ = (decision, proposed_execpolicy_amendment);
    todo!()
}

/// The file-change enum has no amendment arms, so `acceptAlways` always downgrades.
pub fn to_file_change_decision(decision: ApprovalDecision) -> FileChangeApprovalDecision {
    let _ = decision;
    todo!()
}

/// MCP elicitation answers `{action, content, _meta}` (fixtures README observation 12). Only `accept` runs the tool; everything
/// else is a refusal, and `cancel` is the one the host issues when it settles an open request.
pub fn to_elicitation_action(decision: ApprovalDecision) -> McpServerElicitationAction {
    let _ = decision;
    todo!()
}

/// `item/permissions/requestApproval` answers `{permissions, scope}`: approving grants the requested profile, denying answers with
/// an **empty** grant so the app-server treats the permission as withheld, and `scope: "session"` is sent only for
/// `acceptForSession` and `acceptAlways` (§4.5).
pub fn to_permissions_response(decision: ApprovalDecision, requested: &RequestPermissionProfile) -> PermissionsRequestApprovalResponse {
    let _ = (decision, requested);
    todo!()
}

/// Turn the provider's advertised decisions into §4.3's per-request `options`.
///
/// Both structured arms are mapped: `acceptWithExecpolicyAmendment` is the permanent grant (our `acceptAlways`), and
/// `applyNetworkPolicyAmendment` is the managed-network equivalent, surfaced as `acceptForSession` with a caution because it
/// widens network policy.
///
/// `None` when nothing usable was advertised, which is the signal to fall back to [`DEFAULT_APPROVAL_OPTIONS`].
pub fn approval_options_from_available_decisions(available: Option<&[CommandExecutionApprovalDecision]>) -> Option<Vec<ApprovalOption>> {
    let _ = available;
    todo!()
}

/// The arms of `availableDecisions` this build does not understand (an unknown string, or an object's keys joined by `,`): the
/// caller emits a `runtime.warning` rather than dropping them silently (§10).
pub fn unknown_available_decisions(available: Option<&[CommandExecutionApprovalDecision]>) -> Vec<String> {
    let _ = available;
    todo!()
}
