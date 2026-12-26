//! Port of apps/daemon/src/agent-host/adapters/opencode/fork.ts
//!
//! OpenCode adapter: forking a conversation into ANOTHER thread (thread lineage, spec 2026-10-14 §6).
//!
//! Native: `POST /session/:id/fork {messageID?, directory}` copies the source session's messages BEFORE `messageID` (all of them without one)
//! into a new session, re-minting every message id (fixtures README observation 17): the call a rewind already makes (`session.rs`
//! `rollback_thread`), and which is likewise verified here by the fork's message count. The source session is only read: unlike a rewind, nothing
//! re-points it. The child resumes the fork in place (`OpenCodeThreadSession::start`, same directory), which re-asserts its own ruleset.
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClient;
use rt::Result;

/// The refusal of a thread with no upstream session, or of a cut that keeps nothing.
pub const OPENCODE_FORK_NO_SESSION: &str = "OpenCode has no saved conversation for this thread yet, so there is nothing to fork.";
const OPENCODE_FORK_BOUNDARY_GONE: &str = "opencode: the message to fork from is no longer in this conversation";

/// [`fork_open_code_session`]'s input.
#[derive(Clone)]
pub struct ForkOpenCodeSessionInput {
    /// A test's fake is a client over its own `fetch_impl`.
    pub client: OpenCodeClient,
    pub source_session_id: String,
    /// The message the first removed turn is known by; `None` keeps the whole conversation.
    pub first_removed_message_id: Option<String>,
    pub directory: String,
}

/// Fork `source_session_id` before `first_removed_message_id` and answer the new session id. A fork that did not keep the asked part, or that
/// cannot be read back, is deleted before this fails.
pub async fn fork_open_code_session(input: ForkOpenCodeSessionInput) -> Result<String> {
    todo!()
}
