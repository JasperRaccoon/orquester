//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecutionRequestApprovalParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AdditionalPermissionProfile, CommandAction, CommandExecutionApprovalDecision, CommandExecutionApprovalKind, ExecPolicyAmendment, NetworkApprovalContext, NetworkPolicyAmendment};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandExecutionRequestApprovalParams {
    /// Kind of action under review. Defaults to `command` for older servers.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub kind: CommandExecutionApprovalKind,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_id: String,
    /// Unix timestamp (in milliseconds) when this approval request started.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub started_at_ms: i64,
    /// Unique identifier for this specific approval callback.
    ///
    /// For regular shell/unified_exec approvals, this is null.
    ///
    /// For zsh-exec-bridge subcommand approvals, multiple callbacks can belong to
    /// one parent `itemId`, so `approvalId` is a distinct opaque callback id
    /// (a UUID) used to disambiguate routing.
    /// Stdin approvals also use a distinct callback id; inspect `kind` to distinguish them.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<Option<String>>,
    /// Environment in which the command will run.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub environment_id: Option<String>,
    /// Optional explanatory reason (e.g. request for network access).
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub reason: Option<Option<String>>,
    /// Optional context for a managed-network approval prompt.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub network_approval_context: Option<Option<NetworkApprovalContext>>,
    /// The command to be executed.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub command: Option<Option<String>>,
    /// The command's working directory.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<LegacyAppPathString>>,
    /// Best-effort parsed command actions for friendly display.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub command_actions: Option<Option<Vec<CommandAction>>>,
    /// Optional additional permissions requested for this command.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub additional_permissions: Option<Option<AdditionalPermissionProfile>>,
    /// Optional proposed execpolicy amendment to allow similar commands without prompting.
    #[serde(deserialize_with = "crate::lenient::nullable_whole", skip_serializing_if = "Option::is_none")]
    pub proposed_execpolicy_amendment: Option<Option<ExecPolicyAmendment>>,
    /// Optional proposed network policy amendments (allow/deny host) for future requests.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub proposed_network_policy_amendments: Option<Option<Vec<NetworkPolicyAmendment>>>,
    /// Ordered list of decisions the client may present for this prompt.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub available_decisions: Option<Option<Vec<CommandExecutionApprovalDecision>>>,
}
