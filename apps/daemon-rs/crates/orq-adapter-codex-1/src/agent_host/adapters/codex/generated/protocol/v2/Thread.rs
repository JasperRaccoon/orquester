//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Thread.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, ReasoningEffort};
use crate::agent_host::adapters::codex::generated::protocol::v2::{GitInfo, SessionSource, ThreadEnvironment, ThreadExtra, ThreadHistoryMode, ThreadSection, ThreadSource, ThreadStatus, Turn};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Thread {
    /// Identifier for this thread. Codex-generated thread IDs are UUIDv7.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Current environments for a loaded thread, in priority order, primary first.
    /// `null` means the thread is not loaded or the server does not expose its selection.
    /// An empty list means no environments are selected. This does not report connection status.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub environments: Option<Vec<ThreadEnvironment>>,
    /// Optional implementation-specific thread data.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub extra: Option<ThreadExtra>,
    /// Session id shared by threads that belong to the same session tree.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub session_id: String,
    /// Source thread id when this thread was created by forking another thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub forked_from_id: Option<String>,
    /// The ID of the parent thread. This will only be set if this thread is a subagent.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub parent_thread_id: Option<String>,
    /// Usually the first user message in the thread, if available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub preview: String,
    /// Whether the thread is ephemeral and should not be materialized on disk.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub ephemeral: bool,
    /// The independently persisted section selected for this thread, if any.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub section: Option<ThreadSection>,
    /// Unix timestamp in seconds when the thread entered its current section.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub section_entered_at: Option<i64>,
    /// Canonical project assignment owned by app-server, if any.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub project_id: Option<String>,
    /// Persisted thread history contract selected when this thread was created.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub history_mode: ThreadHistoryMode,
    /// Model provider used for this thread (for example, 'openai').
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_provider: String,
    /// Current configured model when loaded, otherwise the latest persisted model.
    /// Null when unavailable. This is not per-turn execution telemetry.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: Option<String>,
    /// Current configured reasoning effort when loaded, otherwise the latest persisted effort.
    /// Null when unset or unavailable. This is not per-turn execution telemetry.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Unix timestamp (in seconds) when the thread was created.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub created_at: i64,
    /// Unix timestamp (in seconds) when the thread was last updated.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub updated_at: i64,
    /// Unix timestamp (in seconds) used for thread recency ordering.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub recency_at: Option<i64>,
    /// Current runtime status for the thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: ThreadStatus,
    /// [UNSTABLE] Path to the thread on disk.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: Option<String>,
    /// Working directory captured for the thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: AbsolutePathBuf,
    /// Version of the CLI that created the thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cli_version: String,
    /// Originator recorded when the thread was created, independent of its current client or executor.
    /// Null when the recorded originator is unavailable.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub originator: Option<String>,
    /// Origin of the thread (CLI, VSCode, codex exec, codex app-server, etc.).
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: SessionSource,
    /// Whether the app server accepts direct turn input for this loaded thread.
    /// `None` means the capability is unavailable, such as for an unloaded stored thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub can_accept_direct_input: Option<bool>,
    /// Optional analytics source classification for this thread.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_source: Option<ThreadSource>,
    /// Optional random unique nickname assigned to an AgentControl-spawned sub-agent.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub agent_nickname: Option<String>,
    /// Optional role (agent_role) assigned to an AgentControl-spawned sub-agent.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub agent_role: Option<String>,
    /// Optional Git metadata captured when the thread was created.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub git_info: Option<GitInfo>,
    /// Optional user-facing thread title.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: Option<String>,
    /// Saved Daybreak choice, independent of turn execution. Null if unset.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub daybreak_enabled: Option<bool>,
    /// Only populated on `thread/resume`, `thread/rollback`, `thread/fork`, and `thread/read`
    /// (when `includeTurns` is true) responses.
    /// For all other responses and notifications returning a Thread,
    /// the turns field will be an empty list.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turns: Vec<Turn>,
}
