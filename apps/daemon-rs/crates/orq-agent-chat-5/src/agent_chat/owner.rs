//! Port of apps/daemon/src/agent-chat/owner.ts
//!
//! The owner a chat tab may carry: the automated workflow run, and the block in it, that started the session (workflows spec §5.10), or the
//! Knowledge Graph indexer's linking run. One validation for the create route and the service, on the SAME schema `sessions.json` is read with
//! (`SESSION_OWNER_SCHEMA`), so an owner the route accepts always survives a restart.
use orq_api_5::api_pkg::SessionOwner;
use rt::json::Value;

/// The refusal's code.
pub const INVALID_OWNER: &str = "INVALID_OWNER";

/// The refusal's message.
pub const INVALID_OWNER_MESSAGE: &str = "owner must be {kind:\"workflow\", workflowId, runId, nodeId} or {kind:\"knowledge-indexer\", runId} with non-empty ids of at most 200 characters.";

/// [`parse_session_owner`]'s refusal (TS `{ ok: false, code, message }`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionOwnerRefusal {
    /// [`INVALID_OWNER`].
    pub code: &'static str,
    /// [`INVALID_OWNER_MESSAGE`].
    pub message: &'static str,
}

/// `None` (the field is absent) → no owner. Anything else, `null` included, must parse; unknown keys are stripped so only the documented fields
/// of its kind are ever persisted or broadcast.
pub fn parse_session_owner(value: Option<&Value>) -> Result<Option<SessionOwner>, SessionOwnerRefusal> {
    todo!()
}
