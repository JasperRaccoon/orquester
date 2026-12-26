//! Port of apps/daemon/src/agent-chat/scheduled-prompt-routes.ts
//!
//! Scheduled prompts' routes (`agent_chat_routes::scheduled_prompts`, `scheduled_prompts.rs`): schedule, cancel, send now. Daemon-owned
//! (never proxied to the host) and answered in the §6.2 error envelope, so the client's command error handling reads them as every chat
//! route. Registered on BOTH transports, inheriting their auth unchanged (bearer on HTTP, none on the unix socket).
use super::scheduled_prompts::ChatScheduledPrompts;
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_scheduled_prompt_routes`] needs.
#[derive(Clone)]
pub struct ScheduledPromptRouteDeps {
    /// `None` until the daemon wired the service; the routes then answer 503.
    pub scheduler: Rc<dyn Fn() -> Option<Rc<ChatScheduledPrompts>>>,
    /// The tab exists and is a chat tab.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

/// `POST …/scheduled-prompts`, `DELETE …/scheduled-prompts/:promptId` and `POST …/scheduled-prompts/:promptId/send`.
pub fn register_scheduled_prompt_routes(app: &Fastify, deps: ScheduledPromptRouteDeps) {
    todo!()
}
