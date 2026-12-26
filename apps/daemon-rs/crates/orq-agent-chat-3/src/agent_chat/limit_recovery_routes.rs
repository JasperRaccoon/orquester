//! Port of apps/daemon/src/agent-chat/limit-recovery-routes.ts
//!
//! Usage-limit recovery's routes (`agent_chat_routes::usage_limit`, `limit_recovery.rs`): arm or cancel the automatic resume, resume now,
//! switch account and continue, dismiss the switch notice. Daemon-owned (never proxied to the host) and answered in the §6.2 error envelope,
//! so the client's command error handling reads them as every chat route. Registered on BOTH transports, inheriting their auth unchanged
//! (bearer on HTTP, none on the unix socket).
use super::limit_recovery::ChatLimitRecovery;
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_usage_limit_routes`] needs.
#[derive(Clone)]
pub struct UsageLimitRouteDeps {
    /// `None` until the daemon wired the recovery; the routes then answer 503.
    pub recovery: Rc<dyn Fn() -> Option<Rc<ChatLimitRecovery>>>,
    /// The tab exists and is a chat tab.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

/// The four `POST` routes of `agent_chat_routes::usage_limit`.
pub fn register_usage_limit_routes(app: &Fastify, deps: UsageLimitRouteDeps) {
    todo!()
}
