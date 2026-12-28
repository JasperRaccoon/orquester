//! Port of apps/daemon/src/agent-chat/limit-recovery-routes.ts
//!
//! Usage-limit recovery's routes (`agent_chat_routes::usage_limit`, `limit_recovery.rs`): arm or cancel the automatic resume, resume now,
//! switch account and continue, dismiss the switch notice. Daemon-owned (never proxied to the host) and answered in the error envelope,
//! so the client's command error handling reads them as every chat route. Registered on BOTH transports, inheriting their auth unchanged
//! (bearer on HTTP, none on the unix socket).
use super::limit_recovery::{ChatLimitRecovery, SwitchAndContinueInput, UsageLimitError};
use super::proxy_routes::pattern;
use fastify::{Fastify, Payload, Reply};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::status_for_code;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, AgentChatErrorEnvelope, UsageLimitAction, UsageLimitActionResponse, agent_chat_routes,
};
use rt::promise::Promise;
use rt::{Error, Result, json};
use serde_json::{Map, Value};
use std::rc::Rc;

/// What [`register_usage_limit_routes`] needs.
#[derive(Clone)]
pub struct UsageLimitRouteDeps {
    /// `None` until the daemon wired the recovery; the routes then answer 503.
    pub recovery: Rc<dyn Fn() -> Option<Rc<ChatLimitRecovery>>>,
    /// The tab exists and is a chat tab.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

fn answer(reply: &Reply, code: AgentChatErrorCode, message: &str) -> Result<Payload> {
    reply.code(status_for_code(code)).send_json(&AgentChatErrorEnvelope::new(code, message))
}

fn refuse(reply: &Reply, error: &Error) -> Result<Payload> {
    if let Some(refusal) = error.downcast_ref::<UsageLimitError>() {
        return answer(reply, refusal.code, &refusal.message);
    }
    // Anything else may name a host path: logged, never echoed.
    rt::console::error(&format!("[limit-recovery] route failed {error:?}"));
    answer(reply, AgentChatErrorCode::CommandRejected, "The usage-limit action failed.")
}

/// `Promise.reject(new UsageLimitError(message, "INVALID_COMMAND"))`.
fn invalid(message: &str) -> Promise<Result<UsageLimitActionResponse>> {
    Promise::resolved(Err(UsageLimitError::new(message, AgentChatErrorCode::InvalidCommand).into()))
}

/// `String(body.commandId ?? "")`.
fn command_id(body: &Map<String, Value>) -> String {
    body.get("commandId").filter(|value| !value.is_null()).map(json::string).unwrap_or_default()
}

fn route(
    app: &Fastify,
    deps: &UsageLimitRouteDeps,
    action: UsageLimitAction,
    run: fn(&Rc<ChatLimitRecovery>, &str, &Map<String, Value>) -> Promise<Result<UsageLimitActionResponse>>,
) {
    let deps = deps.clone();
    app.post(&pattern(&agent_chat_routes::usage_limit(":id", action)), move |request, reply| {
        let deps = deps.clone();
        async move {
            let id = request.param("id");
            if !(deps.is_chat_session)(id) {
                return answer(&reply, AgentChatErrorCode::ThreadNotFound, "No chat session with that id.");
            }
            let Some(recovery) = (deps.recovery)() else {
                return answer(&reply, AgentChatErrorCode::HostUnavailable, "The daemon is still starting. Try again in a moment.");
            };
            let body = match request.body_value() {
                Some(Value::Object(body)) => body,
                _ => Map::new(),
            };
            match run(&recovery, id, &body).await {
                Ok(state) => Ok(Payload::json(&state)),
                Err(error) => refuse(&reply, &error),
            }
        }
    });
}

/// The four `POST` routes of `agent_chat_routes::usage_limit`.
pub fn register_usage_limit_routes(app: &Fastify, deps: UsageLimitRouteDeps) {
    route(app, &deps, UsageLimitAction::AutoResume, |recovery, id, body| match body.get("armed") {
        Some(Value::Bool(armed)) => recovery.set_auto_resume(id, *armed),
        _ => invalid("armed must be true or false."),
    });
    route(app, &deps, UsageLimitAction::Resume, |recovery, id, body| recovery.resume_now(id, &command_id(body)));
    route(app, &deps, UsageLimitAction::Switch, |recovery, id, body| {
        let account_id = match body.get("accountId") {
            None | Some(Value::Null) => None,
            Some(Value::String(account_id)) => Some(account_id.clone()),
            Some(_) => return invalid("accountId must be a string."),
        };
        recovery.switch_and_continue(id, SwitchAndContinueInput { command_id: command_id(body), account_id })
    });
    route(app, &deps, UsageLimitAction::DismissFailover, |recovery, id, _| recovery.dismiss_failover(id));
}
