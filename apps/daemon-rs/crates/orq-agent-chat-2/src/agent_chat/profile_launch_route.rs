//! Port of apps/daemon/src/agent-chat/profile-launch-route.ts
//!
//! Agent Profiles: the daemon's socket-only route the agent host calls before every provider session start of a profile thread
//! (`daemon_routes_for_host::THREAD_LAUNCH_PROFILE`, spec 2026-10-18 §5.6, §6.5): the thread's current prepared profile and
//! launch fields, or a refusal the host fails the start with.
//!
//! Registered ONLY on the unix-socket app, never on remote HTTP, and it requires the agent host's own bearer besides (it answers
//! a thread's launch environment, which may carry credentials).
use fastify::{Fastify, Payload};
use orq_agent_host_support_1::agent_host::host_protocol::{
    ThreadLaunchProfileRequest, ThreadLaunchProfileResponse, daemon_routes_for_host,
};
use rt::console::Logger;
use rt::{LocalBoxFuture, str16};
use serde_json::{Value, json};
use std::rc::Rc;

/// `(thread_id, profile_id, account_id)`; `account_id` is the host's thread's, when sent. Its errors carry a `code`.
pub type ResolveThreadLaunchProfile =
    Rc<dyn Fn(String, String, Option<String>) -> LocalBoxFuture<'static, rt::Result<ThreadLaunchProfileResponse>>>;

/// What [`register_thread_launch_profile_route`] needs.
#[derive(Clone)]
pub struct ThreadLaunchProfileRouteDeps {
    /// The request's `authorization` header: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    /// `AgentChatService::thread_launch_profile`.
    pub resolve: ResolveThreadLaunchProfile,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `POST daemon_routes_for_host::THREAD_LAUNCH_PROFILE` on the unix-socket app.
pub fn register_thread_launch_profile_route(app: &Fastify, deps: ThreadLaunchProfileRouteDeps) {
    let deps = Rc::new(deps);
    app.post(daemon_routes_for_host::THREAD_LAUNCH_PROFILE, move |request, reply| {
        let deps = deps.clone();
        async move {
            let refuse = |status: i64, code: &str, message: &str| {
                reply.code(status).send_json(&json!({ "code": code, "message": message }))
            };
            if !(deps.authorize_host)(request.header("authorization").as_deref()) {
                return refuse(401, "UNAUTHORIZED", "Only the agent host may ask for a thread's launch.");
            }
            let Some(body) = request.body_value().as_ref().and_then(parse_request) else {
                return refuse(400, "INVALID_ARGUMENT", "threadId and profileId are required.");
            };
            let error = match (deps.resolve)(body.thread_id, body.profile_id, body.account_id).await {
                Ok(launch) => return Ok(Payload::json(&launch)),
                Err(error) => error,
            };
            let message = error.message();
            match error.code() {
                Some(code @ "THREAD_NOT_FOUND") => refuse(404, code, message),
                // Not a refusal: the host launches from its persisted profile if that still validates.
                Some("PROFILES_UNAVAILABLE") => refuse(503, "UNAVAILABLE", message),
                None => {
                    if let Some(logger) = &deps.logger {
                        logger.warn(&format!("agent chat: resolving a thread's Agent Profile failed {error:?}"));
                    }
                    refuse(503, "UNAVAILABLE", message)
                }
                Some(code) => refuse(409, code, message),
            }
        }
    });
}

fn parse_request(body: &Value) -> Option<ThreadLaunchProfileRequest> {
    let text = |name: &str, limit: usize| body.get(name).and_then(Value::as_str).filter(|s| str16::len(s) <= limit).map(str::to_owned);
    Some(ThreadLaunchProfileRequest {
        thread_id: text("threadId", 256).filter(|id| !id.is_empty())?,
        profile_id: text("profileId", 128).filter(|id| !id.is_empty())?,
        account_id: match body.get("accountId") {
            None => None,
            Some(_) => Some(text("accountId", 256)?),
        },
    })
}

#[cfg(test)]
#[path = "profile_launch_route_test.rs"]
mod profile_launch_route_test;
