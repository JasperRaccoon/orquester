//! Port of apps/daemon/src/agent-chat/scheduled-prompt-routes.ts
//!
//! Scheduled prompts' routes (`agent_chat_routes::scheduled_prompts`, `scheduled_prompts.rs`): schedule, cancel, send now. Daemon-owned
//! (never proxied to the host) and answered in the error envelope, so the client's command error handling reads them as every chat
//! route. Registered on BOTH transports, inheriting their auth unchanged (bearer on HTTP, none on the unix socket).
use super::scheduled_prompts::{ChatScheduledPrompts, ScheduledPromptError};
use fastify::{Fastify, Payload, Reply, Request};
use orq_agent_chat_3::agent_chat::proxy_routes::pattern;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::status_for_code;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatErrorCode, AgentChatErrorEnvelope, agent_chat_routes};
use rt::promise::Promise;
use rt::{Error, Result};
use serde::Serialize;
use std::rc::Rc;

/// What [`register_scheduled_prompt_routes`] needs.
#[derive(Clone)]
pub struct ScheduledPromptRouteDeps {
    /// `None` until the daemon wired the service; the routes then answer 503.
    pub scheduler: Rc<dyn Fn() -> Option<Rc<ChatScheduledPrompts>>>,
    /// The tab exists and is a chat tab.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

fn answer(reply: &Reply, code: AgentChatErrorCode, message: &str) -> Result<Payload> {
    reply.code(status_for_code(code)).send_json(&AgentChatErrorEnvelope::new(code, message))
}

fn refuse(reply: &Reply, error: &Error) -> Result<Payload> {
    if let Some(refusal) = error.downcast_ref::<ScheduledPromptError>() {
        return answer(reply, refusal.code, &refusal.message);
    }
    // Anything else may name a host path: logged, never echoed.
    rt::console::error(&format!("[scheduled-prompts] route failed {error:?}"));
    answer(reply, AgentChatErrorCode::CommandRejected, "The scheduled prompt action failed.")
}

async fn handle<T: Serialize + Clone + 'static>(
    deps: ScheduledPromptRouteDeps,
    request: Request,
    reply: Reply,
    run: impl FnOnce(&Rc<ChatScheduledPrompts>, &Request) -> Promise<Result<T>>,
) -> Result<Payload> {
    if !(deps.is_chat_session)(request.param("id")) {
        return answer(&reply, AgentChatErrorCode::ThreadNotFound, "No chat session with that id.");
    }
    let Some(scheduler) = (deps.scheduler)() else {
        return answer(&reply, AgentChatErrorCode::HostUnavailable, "The daemon is still starting. Try again in a moment.");
    };
    match run(&scheduler, &request).await {
        Ok(done) => Ok(Payload::json(&done)),
        Err(error) => refuse(&reply, &error),
    }
}

/// `POST …/scheduled-prompts`, `DELETE …/scheduled-prompts/:promptId` and `POST …/scheduled-prompts/:promptId/send`.
pub fn register_scheduled_prompt_routes(app: &Fastify, deps: ScheduledPromptRouteDeps) {
    let own = deps.clone();
    app.post(&pattern(&agent_chat_routes::scheduled_prompts(":id")), move |request, reply| {
        handle(own.clone(), request, reply, |scheduler, request| {
            scheduler.create(request.param("id"), &request.body_value().unwrap_or_default())
        })
    });
    let own = deps.clone();
    app.delete(&pattern(&agent_chat_routes::scheduled_prompt(":id", ":promptId")), move |request, reply| {
        handle(own.clone(), request, reply, |scheduler, request| scheduler.cancel(request.param("id"), request.param("promptId")))
    });
    app.post(&pattern(&agent_chat_routes::scheduled_prompt_send(":id", ":promptId")), move |request, reply| {
        handle(deps.clone(), request, reply, |scheduler, request| scheduler.send_now(request.param("id"), request.param("promptId")))
    });
}
