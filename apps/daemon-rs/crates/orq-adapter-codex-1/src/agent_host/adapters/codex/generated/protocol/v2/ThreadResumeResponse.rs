//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadResumeResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, LegacyAppPathString, MultiAgentMode, ReasoningEffort};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ActivePermissionProfile, ApprovalsReviewer, AskForApproval, SandboxPolicy, Thread, TurnsPage};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadResumeResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread: Thread,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_provider: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub service_tier: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: AbsolutePathBuf,
    /// Thread-scoped runtime workspace roots used to materialize
    /// `:workspace_roots`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub runtime_workspace_roots: Vec<AbsolutePathBuf>,
    /// Environment-native paths to instruction source files currently loaded for this thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub instruction_sources: Vec<LegacyAppPathString>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approval_policy: AskForApproval,
    /// Reviewer currently used for approval requests on this thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approvals_reviewer: ApprovalsReviewer,
    /// Legacy sandbox policy retained for compatibility. Experimental clients
    /// should prefer `activePermissionProfile` for profile provenance.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sandbox: SandboxPolicy,
    /// Named or implicit built-in profile that produced the active
    /// permissions, when known.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub active_permission_profile: Option<ActivePermissionProfile>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// @deprecated Always `explicitRequestOnly`. Use `reasoningEffort` for Ultra behavior.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub multi_agent_mode: MultiAgentMode,
    /// `thread/turns/list` page returned when requested by `initialTurnsPage`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub initial_turns_page: Option<TurnsPage>,
    /// Opaque cursor for hydrating paginated turns backwards.
    ///
    /// Pass this as `cursor` to `thread/turns/list` with
    /// `sortDirection: "desc"`. The first page includes the turn identified by the cursor.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turns_backwards_cursor: Option<String>,
    /// Opaque cursor for hydrating paginated items backwards.
    ///
    /// Pass this as `cursor` to `thread/items/list` with
    /// `sortDirection: "desc"`. The first page includes the item identified by the cursor.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub items_backwards_cursor: Option<String>,
}
