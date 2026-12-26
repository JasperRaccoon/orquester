//! Port of apps/daemon/src/boxes/lends/routes.ts
//!
//! The account-lend routes (`account_lend_routes`), on both transports: thin calls into [`AccountLends`], which applies the ownership rule with the
//! request's server-stamped principal (`request_principal`; none = a person). The MCP tools reach them through `DaemonApi::request`, which carries the
//! calling chat's agent principal. No route returns a token.
use super::service::AccountLends;
use fastify::Fastify;
use std::rc::Rc;

/// A lend carries a few short strings.
const BODY_LIMIT: i64 = 16 * 1024;

/// `lends` is read per request: the service is built once the broker exists.
pub fn register_account_lend_routes(app: &Fastify, lends: Rc<dyn Fn() -> Option<Rc<AccountLends>>>) {
    todo!()
}
