//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnStartParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, CollaborationMode, MultiAgentMode, Personality, ReasoningEffort, ReasoningSummary};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AdditionalContextEntry, ApprovalsReviewer, AskForApproval, CyberAccessProgram, SandboxPolicy, TurnEnvironmentParams, TurnToolOutput, UserInput};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnStartParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub client_user_message_id: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub input: Vec<UserInput>,
    /// Optional source classification for the caller that starts this turn.
    /// Ignored when this request steers an already-active turn.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub turn_trigger: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<Option<TurnToolOutput>>,
    /// Optional metadata to enrich Codex's ResponsesAPI turn metadata.
    ///
    /// Entries are flattened into the JSON string sent as
    /// `client_metadata["x-codex-turn-metadata"]` on ResponsesAPI HTTP and websocket requests.
    ///
    /// They are not sent as top-level ResponsesAPI `client_metadata` keys, and reserved keys
    /// such as `session_id`, `thread_id`, `turn_id`, and `window_id` cannot be overridden.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub responsesapi_client_metadata: Option<Option<IndexMap<String, String>>>,
    /// Optional client-provided context fragments keyed by an opaque source identifier.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<Option<IndexMap<String, AdditionalContextEntry>>>,
    /// Optional environments for this turn and subsequent turns.
    ///
    /// Omitted uses the thread sticky environments. Empty disables
    /// environment access for this turn. Non-empty selects the first
    /// environment as the current turn environment for this turn.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub environments: Option<Option<Vec<TurnEnvironmentParams>>>,
    /// Override the working directory for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    /// Replace the thread's runtime workspace roots for this turn and
    /// subsequent turns. Paths must be absolute.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub runtime_workspace_roots: Option<Option<Vec<AbsolutePathBuf>>>,
    /// Override the approval policy for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<Option<AskForApproval>>,
    /// Override where approval requests are routed for review on this turn and
    /// subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<Option<ApprovalsReviewer>>,
    /// Override the sandbox policy for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sandbox_policy: Option<Option<SandboxPolicy>>,
    /// Select a named permissions profile id for this turn and subsequent
    /// turns. Cannot be combined with `sandboxPolicy`.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Option<String>>,
    /// Override the model for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    /// Override the service tier for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
    /// Override the service tier only when this request starts a new turn.
    /// Use "default" for standard speed. Omitted or null inherits the thread's tier.
    /// Does not change the thread's tier or a turn being steered.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub service_tier_for_turn: Option<Option<String>>,
    /// Override the reasoning effort for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub effort: Option<Option<ReasoningEffort>>,
    /// Override the reasoning summary for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub summary: Option<Option<ReasoningSummary>>,
    /// Override the personality for this turn and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub personality: Option<Option<Personality>>,
    /// Optional JSON Schema used to constrain the final assistant message for
    /// this turn.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Option<JsonValue>>,
    /// EXPERIMENTAL - Set a pre-set collaboration mode.
    /// Takes precedence over model, reasoning_effort, and developer instructions if set.
    ///
    /// For `collaboration_mode.settings.developer_instructions`, `null` means
    /// "use the built-in instructions for the selected mode".
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub collaboration_mode: Option<Option<CollaborationMode>>,
    /// @deprecated Ignored. Use `effort: "ultra"` for proactive multi-agent behavior.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub multi_agent_mode: Option<Option<MultiAgentMode>>,
    /// EXPERIMENTAL - Request a workspace-authorized cyber program for this
    /// turn. Omission preserves automatic behavior. This does not grant access.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cyber_access_program: Option<Option<CyberAccessProgram>>,
}
