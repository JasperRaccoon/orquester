//! Port of apps/daemon/src/agent-chat/lineage-routes.test.ts
//!
//! Thread lineage's routes (spec 2026-10-14 §6): paths from `agent_chat_routes`, refusals in the §6.2 envelope with their statuses, nothing
//! internal leaked.
use super::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{MergeBackActionOutcome, MergeBackDelivery, ReplyWaitNotifyReason};
use std::cell::RefCell;

use crate::agent_chat::replies::ReplyErrorCode;

/// What one route of the fakes answers instead of its default.
type Refusal = Option<rt::Error>;

/// Answers what the routes ask of the service; a refusal set here comes instead.
#[derive(Default)]
struct FakeLineage {
    merge_back: Refusal,
    act_on_merge: Refusal,
}
#[async_trait(?Send)]
impl LineageRouteService for FakeLineage {
    fn view(&self, session_id: &str) -> rt::Result<SessionLineageResponse> {
        Ok(SessionLineageResponse { session_id: session_id.to_owned(), ..Default::default() })
    }
    async fn merge_back(self: Rc<Self>, _: &str, _: &Value) -> rt::Result<MergeBackResponse> {
        match &self.merge_back {
            Some(refusal) => Err(refusal.clone()),
            None => Ok(MergeBackResponse { parent_session_id: "p".into(), delivery: MergeBackDelivery::Queued, merge_id: "m".into(), seq: None }),
        }
    }
    async fn act_on_merge(self: Rc<Self>, _: &str, merge_id: &str, request: &Value) -> rt::Result<MergeBackActionResponse> {
        if let Some(refusal) = &self.act_on_merge {
            return Err(refusal.clone());
        }
        let outcome = if request["action"] == "deliver" { MergeBackActionOutcome::Sent } else { MergeBackActionOutcome::Discarded };
        Ok(MergeBackActionResponse { merge_id: merge_id.to_owned(), outcome, seq: None })
    }
}

/// The fork TS's fakes answer as `{ ok: true }`: here a real, minimal one.
fn forked() -> ForkSessionResponse {
    rt::json::from_value(json!({
        "session": rt::json::to_value(&orq_api_5::api_pkg::SessionSummary { id: "fork-1".into(), ..Default::default() }),
        "lineage": { "parentThreadId": "chat-1", "relation": "fork" },
        "strategy": "native",
    }))
    .unwrap()
}

fn app_with(lineage: Option<FakeLineage>, fork: Refusal) -> Fastify {
    let server = Fastify::new(FastifyOptions::default());
    let lineage = lineage.map(|lineage| Rc::new(lineage) as Rc<dyn LineageRouteService>);
    register_lineage_routes(
        &server,
        LineageRouteDeps {
            is_chat_session: Rc::new(|id| id == "chat-1"),
            lineage: Rc::new(move || lineage.clone()),
            fork: Rc::new(move |_, _| {
                let answer = fork.clone().map_or_else(|| Ok(forked()), Err);
                Box::pin(async move { answer })
            }),
        },
    );
    server
}
fn app() -> Fastify {
    app_with(Some(FakeLineage::default()), None)
}
fn app_forking(refusal: impl Into<rt::Error>) -> Fastify {
    app_with(Some(FakeLineage::default()), Some(refusal.into()))
}
fn lineage_error(message: &str, code: LineageErrorCode) -> rt::Error {
    LineageError::new(message, code).into()
}

async fn send(server: &Fastify, request: Inject) -> InjectResponse {
    server.inject(request).await.unwrap()
}
async fn post(server: &Fastify, url: String, body: Value) -> InjectResponse {
    send(server, Inject::post(url).json(&body)).await
}
fn code(response: &InjectResponse) -> Value {
    response.json().unwrap()["error"]["code"].clone()
}

/// "the three routes answer on agentChatRoutes' paths"
#[rt::test]
async fn the_three_routes_answer_on_agent_chat_routes_paths() {
    let server = app();
    let read = send(&server, Inject::get(agent_chat_routes::lineage("chat-1"))).await;
    assert_eq!(read.status_code, 200);
    assert_eq!(read.json().unwrap()["sessionId"], "chat-1");
    let merge = post(&server, agent_chat_routes::merge_back("chat-1"), json!({})).await;
    assert_eq!(merge.json().unwrap()["delivery"], "queued");
    let fork = post(&server, agent_chat_routes::fork("chat-1"), json!({})).await;
    assert_eq!(fork.json().unwrap(), rt::json::to_value(&forked()));
    let missing = send(&server, Inject::get(agent_chat_routes::lineage("nope"))).await;
    assert_eq!(missing.status_code, 404);
    assert_eq!(code(&missing), "THREAD_NOT_FOUND");
}

/// "refusals keep their code and words; anything else is a generic rejection"
#[rt::test]
async fn refusals_keep_their_code_and_words_anything_else_is_a_generic_rejection() {
    let refused = app_with(
        Some(FakeLineage { merge_back: Some(lineage_error("Orquester is still starting.", LineageErrorCode::HostUnavailable)), ..Default::default() }),
        Some(ChatSessionError::with_code("That reply is still being written.", "COMMAND_REJECTED").into()),
    );
    let fork = post(&refused, agent_chat_routes::fork("chat-1"), json!({})).await;
    assert_eq!(fork.status_code, 409);
    assert_eq!(fork.json().unwrap(), json!({ "error": { "code": "COMMAND_REJECTED", "message": "That reply is still being written." } }));
    let merge = post(&refused, agent_chat_routes::merge_back("chat-1"), json!({})).await;
    assert_eq!(merge.status_code, 503);

    let crashed = app_forking(rt::Error::new("ENOENT /var/lib/secret/path"));
    let leaked = post(&crashed, agent_chat_routes::fork("chat-1"), json!({})).await;
    assert_eq!(leaked.status_code, 409);
    assert!(!leaked.body().contains("secret"), "{}", leaked.body());

    let starting = app_with(None, None);
    let early = post(&starting, agent_chat_routes::merge_back("chat-1"), json!({})).await;
    assert_eq!(early.status_code, 503);
}

/// "a pending merge is acted on by its id, from a tab that may already be closed"
#[rt::test]
async fn a_pending_merge_is_acted_on_by_its_id_from_a_tab_that_may_already_be_closed() {
    let server = app();
    let res = post(&server, agent_chat_routes::merge_back_item("closed-fork", "m 1"), json!({ "action": "discard" })).await;
    assert_eq!(res.status_code, 200);
    assert_eq!(res.json().unwrap(), json!({ "mergeId": "m 1", "outcome": "discarded" }));
    let refusal = lineage_error("No pending merge with that id for this session.", LineageErrorCode::ThreadNotFound);
    let refused = app_with(Some(FakeLineage { act_on_merge: Some(refusal), ..Default::default() }), None);
    let missing = post(&refused, agent_chat_routes::merge_back_item("x", "m"), json!({ "action": "deliver" })).await;
    assert_eq!(missing.status_code, 404);
}

/// "a refusal whose code is not on the wire list (SESSION_UNAVAILABLE) answers 409 COMMAND_REJECTED, as documented"
#[rt::test]
async fn a_refusal_whose_code_is_not_on_the_wire_list_answers_409_command_rejected() {
    let gone = "The account this conversation runs under is no longer available, so it cannot be forked.";
    let server = app_forking(ChatSessionError::with_code(gone, "SESSION_UNAVAILABLE"));
    let res = post(&server, agent_chat_routes::fork("chat-1"), json!({})).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(code(&res), "COMMAND_REJECTED");
    assert!(res.json().unwrap()["error"]["message"].as_str().unwrap().contains("no longer available"));
}

// Unified MCP design 2026-10-15: principal gates and the socket-only reply routes

/// The bodies that reached the session create and the fork.
#[derive(Default)]
struct Record {
    session_body: RefCell<Value>,
    fork_body: RefCell<Value>,
}

/// A test app whose principal comes from a test header (the principal hook stands in).
fn gated_app(record: &Rc<Record>) -> Fastify {
    let server = Fastify::new(FastifyOptions::default());
    server.on_request(|request, _| async move {
        if let Some(header) = request.header("x-test-principal") {
            request.set("principal", rt::json::parse(&header).and_then(rt::json::from_value::<CallerPrincipal>)?);
        }
        Ok(Payload::Undefined)
    });
    let lineage: Rc<dyn LineageRouteService> = Rc::new(FakeLineage::default());
    let forks = record.clone();
    register_lineage_routes(
        &server,
        LineageRouteDeps {
            is_chat_session: Rc::new(|id| id == "chat-1" || id == "chat-2"),
            lineage: Rc::new(move || Some(lineage.clone())),
            fork: Rc::new(move |_, body| {
                forks.fork_body.replace(body);
                Box::pin(async { Ok(forked()) })
            }),
        },
    );
    // Declared after the lineage routes, as the daemon declares it.
    let creates = record.clone();
    server.post("/api/sessions", move |request, _| {
        creates.session_body.replace(request.body_value().unwrap_or_default());
        async { Ok(Payload::json(&json!({ "ok": true }))) }
    });
    server
}

fn agent_of(thread_id: &str) -> String {
    json!({ "kind": "agent", "threadId": thread_id, "projectPath": "/w/p" }).to_string()
}
async fn post_as(server: &Fastify, url: String, body: Value, principal: Option<&str>) -> InjectResponse {
    let request = Inject::post(url).json(&body);
    send(server, principal.map_or_else(|| request.clone(), |principal| request.clone().header("x-test-principal", principal))).await
}

/// "lineage.agentCreated on session create survives only from the parent's own agent (principal-gated)"
#[rt::test]
async fn lineage_agent_created_on_session_create_survives_only_from_the_parents_own_agent() {
    let record = Rc::new(Record::default());
    let server = gated_app(&record);
    let lineage = json!({ "parentThreadId": "chat-1", "relation": "opened", "agentCreated": true });
    // Both spellings the service reads: top-level `lineage` and `chat.lineage`.
    let shapes = [
        (json!({ "kind": "agent-chat", "lineage": lineage }), "/lineage"),
        (json!({ "kind": "agent-chat", "chat": { "lineage": lineage } }), "/chat/lineage"),
    ];
    let create = async |payload: &Value, at: &str, principal: Option<&str>| {
        post_as(&server, "/api/sessions".into(), payload.clone(), principal).await;
        record.session_body.borrow().pointer(at).cloned().unwrap()
    };
    let (own, other, external) = (agent_of("chat-1"), agent_of("chat-2"), json!({ "kind": "external" }).to_string());
    for (payload, at) in shapes {
        assert_eq!(create(&payload, at, Some(&own)).await["agentCreated"], true, "the parent's agent: kept");
        for principal in [None, Some(other.as_str()), Some(external.as_str())] {
            let read = create(&payload, at, principal).await;
            assert!(read.get("agentCreated").is_none(), "{principal:?}");
            assert_eq!(read["relation"], "opened", "the rest of the lineage is untouched");
        }
    }
    assert_eq!(gate_session_create_body(json!("not an object"), None), "not an object");
}

/// "ForkSessionRequest.agentCreated survives only from the forked chat's agent; merges only as oneself"
#[rt::test]
async fn fork_session_request_agent_created_survives_only_from_the_forked_chats_agent_merges_only_as_oneself() {
    let record = Rc::new(Record::default());
    let server = gated_app(&record);
    let (own, other) = (agent_of("chat-1"), agent_of("chat-2"));
    let fork = agent_chat_routes::fork("chat-1");
    post_as(&server, fork.clone(), json!({ "agentCreated": true }), Some(&own)).await;
    assert_eq!(*record.fork_body.borrow(), json!({ "agentCreated": true }));
    post_as(&server, fork.clone(), json!({ "agentCreated": true, "title": "x" }), None).await;
    assert_eq!(*record.fork_body.borrow(), json!({ "title": "x" }), "the GUI's fork is nobody's child");
    post_as(&server, fork, json!({ "agentCreated": true }), Some(&other)).await;
    assert_eq!(*record.fork_body.borrow(), json!({}));

    let as_other = post_as(&server, agent_chat_routes::merge_back("chat-1"), json!({}), Some(&other)).await;
    assert_eq!(as_other.status_code, 403);
    let discard = json!({ "action": "discard" });
    let item = post_as(&server, agent_chat_routes::merge_back_item("chat-1", "m"), discard.clone(), Some(&other)).await;
    assert_eq!(item.status_code, 403);
    let own_item = post_as(&server, agent_chat_routes::merge_back_item("chat-1", "m"), discard, Some(&own)).await;
    assert_eq!(own_item.status_code, 200);
}

/// "a merge past the exchange cap answers 409 EXCHANGE_LIMIT"
#[rt::test]
async fn a_merge_past_the_exchange_cap_answers_409_exchange_limit() {
    let refusal = lineage_error("This exchange reached its limit.", LineageErrorCode::ExchangeLimit);
    let server = app_with(Some(FakeLineage { merge_back: Some(refusal), ..Default::default() }), None);
    let res = post(&server, agent_chat_routes::merge_back("chat-1"), json!({})).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(code(&res), "EXCHANGE_LIMIT");
}

/// A router that takes no more subscriptions, times every wait out and releases `s-1` of `chat-1`.
#[derive(Default)]
struct FakeReplies {
    calls: RefCell<Vec<Value>>,
}
#[async_trait(?Send)]
impl ReplySubscriptionRouter for FakeReplies {
    async fn subscribe(self: Rc<Self>, target_id: &str, raw: &Value, _: Option<CallerPrincipal>) -> rt::Result<ReplySubscriptionResponse> {
        self.calls.borrow_mut().push(json!([target_id, raw]));
        Err(ReplyError::new("This chat already waits for 20 replies.", ReplyErrorCode::ReplySubscriptionLimit).into())
    }
    async fn wait(self: Rc<Self>, _: &str, _: &str, _: &Value, _: ReplyWaitOptions) -> rt::Result<ReplyWaitResponse> {
        Ok(ReplyWaitResponse::Notify { reason: ReplyWaitNotifyReason::Timeout, will_notify: true })
    }
    async fn release(
        self: Rc<Self>,
        target_id: &str,
        subscription_id: &str,
        _: Option<CallerPrincipal>,
    ) -> rt::Result<ReplySubscriptionReleaseResponse> {
        Ok(ReplySubscriptionReleaseResponse { released: target_id == "chat-1" && subscription_id == "s-1", state: "notify".into() })
    }
}

/// "the reply-subscription routes exist only where registered (the unix app), and answer the router's refusals"
#[rt::test]
async fn the_reply_subscription_routes_exist_only_where_registered_and_answer_the_routers_refusals() {
    let remote = app();
    let missing = post(&remote, agent_chat_routes::reply_subscriptions("chat-1"), json!({})).await;
    assert_eq!(missing.status_code, 404, "register_lineage_routes never adds them");

    let server = Fastify::new(FastifyOptions::default());
    let router = Rc::new(FakeReplies::default());
    let replies: Rc<dyn ReplySubscriptionRouter> = router.clone();
    register_reply_subscription_routes(
        &server,
        ReplySubscriptionRouteDeps { is_chat_session: Rc::new(|id| id == "chat-1"), replies: Rc::new(move || Some(replies.clone())) },
    );
    let limited = post(&server, agent_chat_routes::reply_subscriptions("chat-1"), json!({ "fromThreadId": "x" })).await;
    assert_eq!(limited.status_code, 429);
    assert_eq!(code(&limited), "REPLY_SUBSCRIPTION_LIMIT");
    assert_eq!(*router.calls.borrow(), [json!(["chat-1", { "fromThreadId": "x" }])]);
    let not_chat = post(&server, agent_chat_routes::reply_subscriptions("nope"), json!({})).await;
    assert_eq!(not_chat.status_code, 404);
    let waited = post(&server, agent_chat_routes::reply_subscription_wait("chat-1", "s-1"), json!({ "timeoutSeconds": 5 })).await;
    assert_eq!(waited.json().unwrap(), json!({ "outcome": "notify", "reason": "timeout", "willNotify": true }));
    let release = agent_chat_routes::reply_subscription_release("chat-1", "s-1");
    let released = send(&server, Inject::post(release.clone())).await;
    assert_eq!(released.json().unwrap(), json!({ "released": true, "state": "notify" }));
    assert_eq!(agent_chat_routes::reply_subscription_release("a b", "s/1"), "/api/sessions/a%20b/reply-subscriptions/s%2F1/release");
    let remote_release = send(&remote, Inject::post(release)).await;
    assert_eq!(remote_release.status_code, 404, "socket-only");
}

/// "Deliver now refused while the target works answers 409 TARGET_BUSY"
#[rt::test]
async fn deliver_now_refused_while_the_target_works_answers_409_target_busy() {
    let refusal = lineage_error("That chat is working.", LineageErrorCode::TargetBusy);
    let server = app_with(Some(FakeLineage { act_on_merge: Some(refusal), ..Default::default() }), None);
    let res = post(&server, agent_chat_routes::merge_back_item("chat-1", "m"), json!({ "action": "deliver" })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(code(&res), "TARGET_BUSY");
}
