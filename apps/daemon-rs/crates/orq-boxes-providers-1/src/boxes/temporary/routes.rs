//! Port of apps/daemon/src/boxes/temporary/routes.ts
//!
//! The temporary-box routes ([`temporary_box_routes`](orq_api_5::api_pkg::temporary_box_routes)), on both transports: thin calls
//! into [`TemporaryBoxTools`], which applies the ownership rule with the request's server-stamped principal
//! ([`request_principal`](orq_agent_chat_2::agent_chat::tool_approvals::request_principal); none = a person). The box MCP tools
//! reach them through `DaemonApi::request`, which carries the calling chat's agent principal.
use fastify::Fastify;
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxTools;
use std::rc::Rc;

/// A create carries a few short strings.
const CREATE_BODY_LIMIT: i64 = 16 * 1024;

/// List, create, read and destroy temporary boxes. A refusal answers `{code, message}` with its own status.
pub fn register_temporary_box_routes(app: &Fastify, tools: Rc<TemporaryBoxTools>) {
    todo!()
}
