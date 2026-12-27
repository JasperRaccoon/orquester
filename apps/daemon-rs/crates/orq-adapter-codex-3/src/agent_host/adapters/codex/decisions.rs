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
    CommandExecutionApprovalDecision, FileChangeApprovalDecision, GrantedPermissionProfile, McpServerElicitationAction, PermissionGrantScope,
    PermissionsRequestApprovalResponse, RequestPermissionProfile,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, ApprovalOption};
use rt::json;
use serde_json::Value;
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
    .map(|(decision, label)| ApprovalOption { decision, label: label.into(), warning: None, origin: rt::Origin::new() })
});

/// Map one of our five decisions onto the command-approval enum.
///
/// `acceptAlways` takes `{acceptWithExecpolicyAmendment}` when the server proposed one ("allow this command shape permanently"),
/// otherwise it is downgraded to `acceptForSession`.
pub fn to_command_decision(
    decision: ApprovalDecision,
    proposed_execpolicy_amendment: Option<&ExecPolicyAmendment>,
) -> CommandExecutionApprovalDecision {
    match decision {
        ApprovalDecision::Accept => CommandExecutionApprovalDecision::Accept,
        ApprovalDecision::AcceptForSession => CommandExecutionApprovalDecision::AcceptForSession,
        ApprovalDecision::AcceptAlways => match proposed_execpolicy_amendment {
            Some(amendment) => CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment { execpolicy_amendment: amendment.clone() },
            None => CommandExecutionApprovalDecision::AcceptForSession,
        },
        ApprovalDecision::Decline => CommandExecutionApprovalDecision::Decline,
        ApprovalDecision::Cancel | ApprovalDecision::Unknown(_) => CommandExecutionApprovalDecision::Cancel,
    }
}

/// The file-change enum has no amendment arms, so `acceptAlways` always downgrades.
pub fn to_file_change_decision(decision: ApprovalDecision) -> FileChangeApprovalDecision {
    match decision {
        ApprovalDecision::Accept => FileChangeApprovalDecision::Accept,
        ApprovalDecision::AcceptForSession | ApprovalDecision::AcceptAlways => FileChangeApprovalDecision::AcceptForSession,
        ApprovalDecision::Decline => FileChangeApprovalDecision::Decline,
        ApprovalDecision::Cancel | ApprovalDecision::Unknown(_) => FileChangeApprovalDecision::Cancel,
    }
}

/// MCP elicitation answers `{action, content, _meta}` (fixtures README observation 12). Only `accept` runs the tool; everything
/// else is a refusal, and `cancel` is the one the host issues when it settles an open request.
pub fn to_elicitation_action(decision: ApprovalDecision) -> McpServerElicitationAction {
    match decision {
        ApprovalDecision::Accept | ApprovalDecision::AcceptForSession | ApprovalDecision::AcceptAlways => McpServerElicitationAction::Accept,
        ApprovalDecision::Decline => McpServerElicitationAction::Decline,
        ApprovalDecision::Cancel | ApprovalDecision::Unknown(_) => McpServerElicitationAction::Cancel,
    }
}

/// `item/permissions/requestApproval` answers `{permissions, scope}`: approving grants the requested profile, denying answers with
/// an **empty** grant so the app-server treats the permission as withheld, and `scope: "session"` is sent only for
/// `acceptForSession` and `acceptAlways` (§4.5).
pub fn to_permissions_response(decision: ApprovalDecision, requested: &RequestPermissionProfile) -> PermissionsRequestApprovalResponse {
    let allow = matches!(decision, ApprovalDecision::Accept | ApprovalDecision::AcceptForSession | ApprovalDecision::AcceptAlways);
    let permissions = if allow {
        GrantedPermissionProfile { network: requested.network.clone(), file_system: requested.file_system.clone() }
    } else {
        GrantedPermissionProfile::default()
    };
    let scope = match decision {
        ApprovalDecision::AcceptForSession | ApprovalDecision::AcceptAlways => PermissionGrantScope::Session,
        _ => PermissionGrantScope::Turn,
    };
    PermissionsRequestApprovalResponse { permissions, scope, strict_auto_review: None }
}

// --- availableDecisions → the UI's option set ---

fn command_decision_label(decision: ApprovalDecision) -> &'static str {
    match decision {
        ApprovalDecision::Accept => "Approve",
        ApprovalDecision::AcceptForSession => "Always allow this session",
        ApprovalDecision::AcceptAlways => "Always allow this command",
        ApprovalDecision::Decline => "Decline",
        ApprovalDecision::Cancel | ApprovalDecision::Unknown(_) => "Cancel",
    }
}

/// Turn the provider's advertised decisions into §4.3's per-request `options`.
///
/// Both structured arms are mapped: `acceptWithExecpolicyAmendment` is the permanent grant (our `acceptAlways`), and
/// `applyNetworkPolicyAmendment` is the managed-network equivalent, surfaced as `acceptForSession` with a caution because it
/// widens network policy.
///
/// `None` when nothing usable was advertised, which is the signal to fall back to [`DEFAULT_APPROVAL_OPTIONS`].
pub fn approval_options_from_available_decisions(available: Option<&[CommandExecutionApprovalDecision]>) -> Option<Vec<ApprovalOption>> {
    let mut options: Vec<ApprovalOption> = Vec::new();
    for mapped in available?.iter().filter_map(available_decision_to_approval) {
        if !options.iter().any(|seen| seen.decision == mapped.decision) {
            options.push(mapped);
        }
    }
    (!options.is_empty()).then_some(options)
}

fn available_decision_to_approval(entry: &CommandExecutionApprovalDecision) -> Option<ApprovalOption> {
    let plain = |decision| Some(ApprovalOption { decision, label: command_decision_label(decision).into(), warning: None, origin: rt::Origin::new() });
    let execpolicy = || {
        Some(ApprovalOption {
            decision: ApprovalDecision::AcceptAlways,
            label: command_decision_label(ApprovalDecision::AcceptAlways).into(),
            warning: Some("Allows every command matching this shape, in every future turn.".into()),
            origin: rt::Origin::new(),
        })
    };
    let network_policy = || {
        Some(ApprovalOption {
            decision: ApprovalDecision::AcceptForSession,
            label: "Allow this network access".into(),
            warning: Some("Changes the network policy for the rest of this session.".into()),
            origin: rt::Origin::new(),
        })
    };
    match entry {
        CommandExecutionApprovalDecision::Accept => plain(ApprovalDecision::Accept),
        CommandExecutionApprovalDecision::AcceptForSession => plain(ApprovalDecision::AcceptForSession),
        CommandExecutionApprovalDecision::Decline => plain(ApprovalDecision::Decline),
        CommandExecutionApprovalDecision::Cancel => plain(ApprovalDecision::Cancel),
        CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment { .. } => execpolicy(),
        CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment { .. } => network_policy(),
        // An arm whose payload has a shape this build does not know is still told by its key.
        CommandExecutionApprovalDecision::Unrecognized(Value::Object(entry)) if entry.contains_key("acceptWithExecpolicyAmendment") => execpolicy(),
        CommandExecutionApprovalDecision::Unrecognized(Value::Object(entry)) if entry.contains_key("applyNetworkPolicyAmendment") => network_policy(),
        // A decision this build does not know: surfaced by the caller as a warning, never silently rendered as a wrong button.
        CommandExecutionApprovalDecision::Unrecognized(_) => None,
    }
}

/// The arms of `availableDecisions` this build does not understand (an unknown string, or an object's keys joined by `,`): the
/// caller emits a `runtime.warning` rather than dropping them silently (§10).
pub fn unknown_available_decisions(available: Option<&[CommandExecutionApprovalDecision]>) -> Vec<String> {
    let unknown = available.unwrap_or_default().iter().filter(|entry| available_decision_to_approval(entry).is_none());
    unknown
        .map(|entry| match entry {
            CommandExecutionApprovalDecision::Unrecognized(Value::Object(entry)) => json::keys(entry).join(","),
            CommandExecutionApprovalDecision::Unrecognized(entry) => json::string(entry),
            known => json::string(&json::to_value(known)),
        })
        .collect()
}
