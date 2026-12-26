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
use super::replies::{ReplyRouter, ReplyWaitOptions};
use async_trait::async_trait;
use fastify::{Fastify, Request};
use orq_agent_chat_1::agent_chat::lineage::LineageService;
use orq_api_5::api_pkg::{ForkSessionResponse, SessionLineageResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CallerPrincipal, MergeBackActionResponse, MergeBackResponse, ReplySubscriptionReleaseResponse, ReplySubscriptionResponse,
    ReplyWaitResponse,
};
use rt::LocalBoxFuture;
use serde_json::Value;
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

/// The request's server-stamped principal (`principal.rs`): set by the principal hook on both apps; a request without one (the GUI, a local
/// client, a build before the hook) is the user.
pub fn principal_of(request: &Request) -> Option<CallerPrincipal> {
    request.get::<CallerPrincipal>("principal")
}

/// `POST /api/sessions` with `lineage.agentCreated` (PRINCIPAL-GATED, `CreateAgentChatSessionFields`): the flag stays only when the
/// principal is the agent of `lineage.parentThreadId`; from any other caller, socket callers included, it is removed before the service reads
/// the body. Both spellings the service reads are gated: top-level `lineage` and `chat.lineage`. TS changes `body` in place and returns it;
/// here the caller stores the answer. A body that is not an object comes back as it is.
pub fn gate_session_create_body(body: Value, principal: Option<&CallerPrincipal>) -> Value {
    todo!()
}

/// `ForkSessionRequest.agentCreated` (PRINCIPAL-GATED): kept only from the forked chat's own agent. A TypeError for a `body` that is no
/// object or array (TS's `in` throws), which the route refuses as a failed fork.
pub fn gate_fork_body(body: Value, parent_id: &str, principal: Option<&CallerPrincipal>) -> rt::Result<Value> {
    todo!()
}

/// The fork, merge-back and lineage routes, and the `POST /api/sessions` hook. Call it before the session routes are declared, so the hook
/// covers them.
pub fn register_lineage_routes(app: &Fastify, deps: LineageRouteDeps) {
    todo!()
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
    todo!()
}
