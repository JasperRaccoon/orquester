//! Port of apps/daemon/src/boxes/broker/register.ts
//!
//! The token broker's two entry points (spec 2026-10-19 boxes §7):
//!
//! - [`register_token_broker`]: the box → host `token.get` request (`orq-agent token …` in a box). The box's identity is the
//!   authenticated link's, never a field of the request, and its `minValidSeconds` is lowered to `BOX_MAX_MIN_VALID_SECONDS`.
//! - [`register_token_broker_routes`]: `POST box_routes::INTERNAL_TOKEN`, for the agent host at spawn time and on Codex
//!   `account/chatgptAuthTokens/refresh`. SOCKET-ONLY, like the reply-subscription routes: the daemon calls it with the unix-socket
//!   app alone, never with the remote HTTP app, so no remote client can ask for an agent token.
//!
//! Both cap a wait at [`TOKEN_REQUEST_MAX_WAIT_MS`] on top of the caller's own signal.
use fastify::Fastify;
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, BoxHub};
use std::rc::Rc;

/// Longest a token request waits for a host CLI to renew a held account's login.
pub const TOKEN_REQUEST_MAX_WAIT_MS: i64 = 10 * 60_000;

/// Answers `token.get` on the hub, with `BoxHub::handle_raw`: a box's params are untrusted shapes that `parse_token_request` checks,
/// and its refusal (an `AgentTokenError`) is the answer.
pub fn register_token_broker(hub: &dyn BoxHub, broker: Rc<dyn AgentTokenBroker>) {
    todo!()
}

/// Register on the unix-socket app ONLY.
pub fn register_token_broker_routes(app: &Fastify, broker: Rc<dyn AgentTokenBroker>) {
    todo!()
}
