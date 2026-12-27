//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadForkParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::{ApprovalsReviewer, AskForApproval, SandboxMode, ThreadSource};

/// There are two ways to fork a thread:
/// 1. By thread_id: load the thread from disk by thread_id and fork it into a new thread.
/// 2. By path: load the thread from disk by path and fork it into a new thread.
///
/// If using a non-empty path, the thread_id param will be ignored.
/// Empty string path values are treated as absent.
///
/// Prefer using thread_id whenever possible.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadForkParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    /// Optional last turn id to fork through, inclusive.
    ///
    /// When specified, turns after `last_turn_id` are omitted from the fork.
    /// The referenced turn cannot be in progress.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub last_turn_id: Option<Option<String>>,
    /// Optional turn id to fork before, excluding that turn and all later turns.
    /// Cannot be combined with `last_turn_id`.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub before_turn_id: Option<Option<String>>,
    /// [UNSTABLE] Specify the rollout path to fork from.
    /// If specified, the thread_id param will be ignored.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub path: Option<Option<String>>,
    /// Configuration overrides for the forked thread, if any.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    /// Replace the thread's runtime workspace roots. Paths must be absolute.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub runtime_workspace_roots: Option<Option<Vec<AbsolutePathBuf>>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<Option<AskForApproval>>,
    /// Override where approval requests are routed for review on this thread
    /// and subsequent turns.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<Option<ApprovalsReviewer>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<Option<SandboxMode>>,
    /// Named profile id for the forked thread. Cannot be combined with
    /// `sandbox`.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub config: Option<Option<IndexMap<String, JsonValue>>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
    /// Optional client-supplied analytics source classification for this forked thread.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub thread_source: Option<Option<ThreadSource>>,
    /// When true, return only thread metadata and live fork state without
    /// populating `thread.turns`. This is useful when the client plans to call
    /// `thread/turns/list` immediately after forking. Full-history hydration
    /// is deprecated for paginated threads; use this with `thread/turns/list`
    /// and `thread/items/list` instead.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub exclude_turns: Option<bool>,
    /// When true, carry the source thread's current goal into the fork without
    /// starting its initial automatic continuation. The next explicit turn owns
    /// the goal lifecycle, and normal automatic continuation resumes after it.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub defer_goal_continuation: Option<bool>,
}
