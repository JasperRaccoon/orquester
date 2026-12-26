//! Port of apps/daemon/src/agent-chat/lineage-routes.ts
//!
//! Thread lineage's routes (spec 2026-10-14 §6): fork, merge back, and the lineage read. Daemon-owned (none is a proxied §6.2 command) and
//! answered in the §6.2 error envelope, so the client's command error handling and the MCP's `daemon_error` read them as they read every
//! chat route.
//!
//! Registered on BOTH transports, inheriting their auth unchanged (bearer on HTTP, none on the unix socket), exactly as the chat routes are;
//! the session tools reach them through `DaemonApi`.
//!
//! Unified MCP design 2026-10-15: the principal-gated lineage hints (`principal.rs`) are honoured here: `ForkSessionRequest.agentCreated`
//! and, through a hook on `POST /api/sessions`, `lineage.agentCreated` reach the service only from the matching agent principal; and an agent
//! may act on merges only as itself. The reply-subscription routes (§8.3) are SOCKET-ONLY: [`register_reply_subscription_routes`] is called
//! for the unix app alone.
use super::replies::{ReplyError, ReplyRouter, ReplyWaitOptions};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request};
use orq_agent_chat_1::agent_chat::lineage::{LineageError, LineageErrorCode, LineageService};
use orq_agent_chat_3::agent_chat::proxy_routes::{chat_error_status, pattern};
use orq_api_5::api_pkg::{ForkSessionResponse, SessionLineageResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, AgentChatErrorEnvelope, CallerPrincipal, MergeBackActionResponse, MergeBackResponse, ReplySubscriptionReleaseResponse,
    ReplySubscriptionResponse, ReplyWaitResponse, agent_chat_routes, is_agent_principal_for,
};
use rt::LocalBoxFuture;
use rt::abort::AbortController;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::future::Future;
use std::rc::Rc;

/// What the lineage routes use of [`LineageService`]; the tests answer for it. An `Rc<LineageService>` is one as it is.
#[async_trait(?Send)]
pub trait LineageRouteService {
    /// [`LineageService::view`].
    fn view(&self, session_id: &str) -> rt::Result<SessionLineageResponse>;
    /// [`LineageService::merge_back`]; `request` is the raw body (`{}` for none).
    async fn merge_back(self: Rc<Self>, child_id: &str, request: &Value) -> rt::Result<MergeBackResponse>;
    /// [`LineageService::act_on_merge`]; `request` is the raw body (`{}` for none).
    async fn act_on_merge(self: Rc<Self>, session_id: &str, merge_id: &str, request: &Value) -> rt::Result<MergeBackActionResponse>;
}
#[async_trait(?Send)]
impl LineageRouteService for LineageService {
    fn view(&self, session_id: &str) -> rt::Result<SessionLineageResponse> {
        LineageService::view(self, session_id)
    }
    async fn merge_back(self: Rc<Self>, child_id: &str, request: &Value) -> rt::Result<MergeBackResponse> {
        LineageService::merge_back(&self, child_id, request).await
    }
    async fn act_on_merge(self: Rc<Self>, session_id: &str, merge_id: &str, request: &Value) -> rt::Result<MergeBackActionResponse> {
        LineageService::act_on_merge(&self, session_id, merge_id, request).await
    }
}

/// What [`register_lineage_routes`] needs.
#[derive(Clone)]
pub struct LineageRouteDeps {
    /// `None` until the daemon's own API exists; the routes then answer 503.
    pub lineage: Rc<dyn Fn() -> Option<Rc<dyn LineageRouteService>>>,
    /// The tab exists and is a chat tab.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
    /// `(parent_id, body)`: `AgentChatService::fork_session`, with the new tab's order in the parent's project. `body` is the raw
    /// `ForkSessionRequest`, gated ([`gate_fork_body`]) but not validated: the service does that.
    pub fork: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, rt::Result<ForkSessionResponse>>>,
}

fn answer(reply: &Reply, code: AgentChatErrorCode, message: &str) -> rt::Result<Payload> {
    reply.code(chat_error_status(code)).send_json(&AgentChatErrorEnvelope::new(code, message))
}
/// A refusal whose code is not on the closed §6.2 list.
fn answer_raw(reply: &Reply, status: i64, code: &str, message: &str) -> rt::Result<Payload> {
    reply.code(status).send_json(&json!({ "error": { "code": code, "message": message } }))
}
fn no_chat(reply: &Reply) -> rt::Result<Payload> {
    answer(reply, AgentChatErrorCode::ThreadNotFound, "No chat session with that id.")
}
fn starting(reply: &Reply) -> rt::Result<Payload> {
    answer(reply, AgentChatErrorCode::HostUnavailable, "Orquester is still starting. Try again in a moment.")
}
fn not_as_another(reply: &Reply) -> rt::Result<Payload> {
    answer_raw(reply, 403, "PERMISSION_DENIED", "A chat may act on merges only as itself.")
}

/// A daemon-side refusal's code on the closed §6.2 list; anything else is a 409 rejection.
fn code_of(error: &rt::Error) -> AgentChatErrorCode {
    error.code().and_then(AgentChatErrorCode::from_name).unwrap_or(AgentChatErrorCode::CommandRejected)
}

fn refuse(reply: &Reply, error: &rt::Error, fallback: &str) -> rt::Result<Payload> {
    let lineage = error.downcast_ref::<LineageError>();
    if let Some(refusal) = lineage.filter(|refusal| matches!(refusal.code, LineageErrorCode::ExchangeLimit | LineageErrorCode::TargetBusy)) {
        return answer_raw(reply, 409, refusal.code.as_str(), &refusal.message);
    }
    let code = code_of(error);
    // A thrown non-refusal can name a host path: only a refusal's own words leave.
    if lineage.is_some() || error.name() == "ChatSessionError" {
        return answer(reply, code, &error.message());
    }
    rt::console::error(&format!("[lineage] route failed {error:?}"));
    answer(reply, code, fallback)
}

/// What a route's work came to: its answer, or its refusal in `refuse`'s words.
fn done<T: Serialize>(
    reply: &Reply,
    result: rt::Result<T>,
    fallback: &str,
    refuse: fn(&Reply, &rt::Error, &str) -> rt::Result<Payload>,
) -> rt::Result<Payload> {
    match result {
        Ok(value) => Ok(Payload::json(&value)),
        Err(error) => refuse(reply, &error, fallback),
    }
}

/// `request.body ?? {}`.
fn body_of(request: &Request) -> Value {
    request.body_value().filter(|body| !body.is_null()).unwrap_or_else(|| Value::Object(Map::new()))
}

/// The request's server-stamped principal (`principal.rs`): set by the principal hook on both apps; a request without one (the GUI, a local
/// client, a build before the hook) is the user.
pub fn principal_of(request: &Request) -> Option<CallerPrincipal> {
    request.get::<CallerPrincipal>("principal")
}

/// An agent principal acting through a route about another session: refused (403).
fn acts_as_another(request: &Request, session_id: &str) -> bool {
    principal_of(request).as_ref().and_then(CallerPrincipal::as_agent).is_some_and(|agent| agent.thread_id != session_id)
}

/// `POST /api/sessions` with `lineage.agentCreated` (PRINCIPAL-GATED, `CreateAgentChatSessionFields`): the flag stays only when the
/// principal is the agent of `lineage.parentThreadId`; from any other caller, socket callers included, it is removed before the service reads
/// the body. Both spellings the service reads are gated: top-level `lineage` and `chat.lineage`. TS changes `body` in place and returns it;
/// here the caller stores the answer. A body that is not an object comes back as it is.
pub fn gate_session_create_body(mut body: Value, principal: Option<&CallerPrincipal>) -> Value {
    let gate = |holder: &mut Value| {
        let Some(fields) = holder.get_mut("lineage").and_then(Value::as_object_mut) else { return };
        let parent = fields.get("parentThreadId").and_then(Value::as_str).unwrap_or_default();
        if fields.get("agentCreated") != Some(&Value::Bool(true)) || is_agent_principal_for(principal, parent).is_none() {
            fields.shift_remove("agentCreated");
        }
    };
    gate(&mut body);
    if let Some(chat) = body.get_mut("chat") {
        gate(chat);
    }
    body
}

/// `ForkSessionRequest.agentCreated` (PRINCIPAL-GATED): kept only from the forked chat's own agent. A TypeError for a `body` that is no
/// object or array (TS's `in` throws), which the route refuses as a failed fork.
pub fn gate_fork_body(mut body: Value, parent_id: &str, principal: Option<&CallerPrincipal>) -> rt::Result<Value> {
    match &mut body {
        Value::Object(fields) => {
            if fields.get("agentCreated") != Some(&Value::Bool(true)) || is_agent_principal_for(principal, parent_id).is_none() {
                fields.shift_remove("agentCreated");
            }
        }
        Value::Array(_) => {}
        other => return Err(rt::Error::type_error(format!("Cannot use 'in' operator to search for 'agentCreated' in {}", rt::json::string(other)))),
    }
    Ok(body)
}

/// The fork, merge-back and lineage routes, and the `POST /api/sessions` hook. Call it before the session routes are declared, so the hook
/// covers them.
pub fn register_lineage_routes(app: &Fastify, deps: LineageRouteDeps) {
    // Before the session routes are declared (this runs first), so the hook covers them.
    app.pre_handler(|request, _| async move {
        if request.method() == "POST"
            && request.route_options().url.as_deref() == Some("/api/sessions")
            && let Some(body) = request.body_value()
        {
            request.set_body(gate_session_create_body(body, principal_of(&request).as_ref()));
        }
        Ok(Payload::Undefined)
    });

    app.post(
        &pattern(&agent_chat_routes::fork(":id")),
        on(&deps, |deps, request, reply| async move {
            let id = request.param("id");
            if !(deps.is_chat_session)(id) {
                return no_chat(&reply);
            }
            let forked = match gate_fork_body(body_of(&request), id, principal_of(&request).as_ref()) {
                Ok(body) => (deps.fork)(id.to_owned(), body).await,
                Err(error) => Err(error),
            };
            done(&reply, forked, "Could not fork the conversation.", refuse)
        }),
    );

    app.post(
        &pattern(&agent_chat_routes::merge_back(":id")),
        on(&deps, |deps, request, reply| async move {
            let id = request.param("id");
            let lineage = (deps.lineage)();
            if !(deps.is_chat_session)(id) {
                return no_chat(&reply);
            }
            let Some(lineage) = lineage else { return starting(&reply) };
            if acts_as_another(&request, id) {
                return not_as_another(&reply);
            }
            done(&reply, lineage.merge_back(id, &body_of(&request)).await, "Could not merge back.", refuse)
        }),
    );

    app.post(
        &pattern(&agent_chat_routes::merge_back_item(":id", ":mergeId")),
        on(&deps, |deps, request, reply| async move {
            let id = request.param("id");
            // A pending merge outlives its fork's tab: the route serves any id the queue names, and the service checks the merge belongs to it.
            let Some(lineage) = (deps.lineage)() else { return starting(&reply) };
            // Deliver now / Discard by the receiving chat or the other one of that entry (the service checks which); an agent only as itself.
            if acts_as_another(&request, id) {
                return not_as_another(&reply);
            }
            let acted = lineage.act_on_merge(id, request.param("mergeId"), &body_of(&request)).await;
            done(&reply, acted, "Could not act on the merge.", refuse)
        }),
    );

    app.get(
        &pattern(&agent_chat_routes::lineage(":id")),
        on(&deps, |deps, request, reply| async move {
            let id = request.param("id");
            let lineage = (deps.lineage)();
            if !(deps.is_chat_session)(id) {
                return no_chat(&reply);
            }
            let Some(lineage) = lineage else { return starting(&reply) };
            done(&reply, lineage.view(id), "Could not read the session's lineage.", refuse)
        }),
    );
}

/// A route handler over its own copy of the deps.
fn on<D: Clone + 'static, F: Future<Output = rt::Result<Payload>> + 'static>(deps: &D, run: fn(D, Request, Reply) -> F) -> impl Fn(Request, Reply) -> F + 'static {
    let deps = deps.clone();
    move |request, reply| run(deps.clone(), request, reply)
}

/// What the reply-subscription routes use of [`ReplyRouter`]; the tests answer for it.
#[async_trait(?Send)]
pub trait ReplySubscriptionRouter {
    /// [`ReplyRouter::subscribe`].
    async fn subscribe(self: Rc<Self>, target_id: &str, raw: &Value, principal: Option<CallerPrincipal>) -> rt::Result<ReplySubscriptionResponse>;
    /// [`ReplyRouter::wait`].
    async fn wait(self: Rc<Self>, target_id: &str, subscription_id: &str, raw: &Value, opts: ReplyWaitOptions) -> rt::Result<ReplyWaitResponse>;
    /// [`ReplyRouter::release`].
    async fn release(
        self: Rc<Self>,
        target_id: &str,
        subscription_id: &str,
        principal: Option<CallerPrincipal>,
    ) -> rt::Result<ReplySubscriptionReleaseResponse>;
}
#[async_trait(?Send)]
impl ReplySubscriptionRouter for ReplyRouter {
    async fn subscribe(self: Rc<Self>, target_id: &str, raw: &Value, principal: Option<CallerPrincipal>) -> rt::Result<ReplySubscriptionResponse> {
        ReplyRouter::subscribe(&self, target_id, raw, principal).await
    }
    async fn wait(self: Rc<Self>, target_id: &str, subscription_id: &str, raw: &Value, opts: ReplyWaitOptions) -> rt::Result<ReplyWaitResponse> {
        ReplyRouter::wait(&self, target_id, subscription_id, raw, opts).await
    }
    async fn release(
        self: Rc<Self>,
        target_id: &str,
        subscription_id: &str,
        principal: Option<CallerPrincipal>,
    ) -> rt::Result<ReplySubscriptionReleaseResponse> {
        ReplyRouter::release(&self, target_id, subscription_id, principal).await
    }
}

/// What [`register_reply_subscription_routes`] needs.
#[derive(Clone)]
pub struct ReplySubscriptionRouteDeps {
    /// `None` until the router is built; the routes then answer 503.
    pub replies: Rc<dyn Fn() -> Option<Rc<dyn ReplySubscriptionRouter>>>,
    /// The tab exists and is a chat tab.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

/// The reply-subscription routes (unified MCP design 2026-10-15 §8.3). SOCKET-ONLY: register them on the unix app alone, never on the remote
/// transport. Every field is socket-trusted; an agent principal must be the requester (`fromThreadId`, or the subscription's).
pub fn register_reply_subscription_routes(app: &Fastify, deps: ReplySubscriptionRouteDeps) {
    app.post(
        &pattern(&agent_chat_routes::reply_subscriptions(":id")),
        on(&deps, |deps, request, reply| async move {
            let id = request.param("id");
            if !(deps.is_chat_session)(id) {
                return no_chat(&reply);
            }
            let Some(replies) = (deps.replies)() else { return starting(&reply) };
            let subscribed = replies.subscribe(id, &request.body_value().unwrap_or_default(), principal_of(&request)).await;
            done(&reply, subscribed, "Could not send the message.", refuse_reply)
        }),
    );

    app.post(
        &pattern(&agent_chat_routes::reply_subscription_wait(":id", ":subscriptionId")),
        on(&deps, |deps, request, reply| async move {
            let Some(replies) = (deps.replies)() else { return starting(&reply) };
            // The caller going away ends the wait as its timeout would (the reply then comes as a message).
            let gone = AbortController::new();
            let opts = ReplyWaitOptions { principal: principal_of(&request), signal: Some(gone.signal()) };
            let raw = reply.raw().clone();
            let closed = reply.raw().once_close(move || {
                if !raw.writable_ended() {
                    gone.abort();
                }
            });
            let body = request.body_value().unwrap_or_default();
            let waited = replies.wait(request.param("id"), request.param("subscriptionId"), &body, opts).await;
            closed.off();
            done(&reply, waited, "Could not wait for the reply.", refuse_reply)
        }),
    );

    // The waiting tool call was cancelled: release its waiter (the reply then comes as a message).
    app.post(
        &pattern(&agent_chat_routes::reply_subscription_release(":id", ":subscriptionId")),
        on(&deps, |deps, request, reply| async move {
            let Some(replies) = (deps.replies)() else { return starting(&reply) };
            let released = replies.release(request.param("id"), request.param("subscriptionId"), principal_of(&request)).await;
            done(&reply, released, "Could not release the wait.", refuse_reply)
        }),
    );
}

fn refuse_reply(reply: &Reply, error: &rt::Error, fallback: &str) -> rt::Result<Payload> {
    if let Some(refusal) = error.downcast_ref::<ReplyError>() {
        return answer_raw(reply, refusal.code.status(), refusal.code.as_str(), &refusal.message);
    }
    rt::console::error(&format!("[replies] route failed {error:?}"));
    answer_raw(reply, 500, "COMMAND_REJECTED", fallback)
}

#[cfg(test)]
#[path = "lineage_routes_test.rs"]
mod lineage_routes_test;
