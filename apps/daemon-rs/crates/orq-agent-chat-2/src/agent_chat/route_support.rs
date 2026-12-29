//! Port of apps/daemon/src/agent-chat/route-support.ts
//!
//! What the chat route files share: the path patterns, and the error envelope every chat route answers, whose status is the code's own
//! (`status_for_code`).
use fastify::{Payload, Reply};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::status_for_code;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatErrorCode, AgentChatErrorEnvelope};
use rt::{Error, Result, uri};

/// Build a Fastify path pattern from the shared route builders, so the daemon and the client can never drift on a path. The builders
/// percent-encode their arguments (correct for a real id), which turns `:id` into `%3Aid`; decode it back so Fastify sees a parameter.
pub fn pattern(path: &str) -> String {
    uri::decode_uri_component(path).expect("a route path decodes")
}

/// Answers `code` in the envelope; TS's `chatError` is [`AgentChatErrorEnvelope::new`].
pub fn refuse_chat(reply: &Reply, code: AgentChatErrorCode, message: &str) -> Result<Payload> {
    reply.code(status_for_code(code)).send_json(&AgentChatErrorEnvelope::new(code, message))
}

/// Map a `ChatSessionError`/host envelope code onto the closed list. A daemon-side refusal that names no code is a 409
/// `COMMAND_REJECTED`, the same shape the client's command-rejection banner already understands.
pub fn chat_error_code(error: &Error) -> AgentChatErrorCode {
    error.code().and_then(AgentChatErrorCode::from_name).unwrap_or(AgentChatErrorCode::CommandRejected)
}
