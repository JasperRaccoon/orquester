//! Port of apps/daemon/src/agent-chat/replies.test.ts
//!
//! Reply subscriptions, service level: turn and steer binding by command id, persisted-before-post, the
//! waiter/router CAS in both orders, needs-input keeping notify, restart conversion, receipt-deduped
//! re-posts, boot reconciliation (exactly once; claimed ones resumed), the empty-reply text, notices, hops.
//!
//! The fake host behind the daemon's own routes and the world over it are in `replies_host.rs`.
use crate::replies_host::{
    Host, World, WorldOptions, agent, answered, body_of, exchange, exchange_of, fresh, hold_waiter_claim, message, outbox_being_written, refusal, released, request,
    request_with, summary, turn, world,
};
use orq_agent_chat_1::agent_chat::delegates::{DelegateStopCascade, DelegateStopCascadeOptions, DelegateStopCommand};
use orq_agent_chat_1::agent_chat::lineage::LineageError;
use orq_agent_chat_2::agent_chat::waits::{register_wait, waits_on};
use orq_agent_chat_6::agent_chat::replies::{
    HELD_AFTER_STOP_TEXT, HISTORY_RETRY_MAX_MS, MAX_REDELIVERY_READS, ReplyError, ReplyErrorCode, ReplyWaitOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ReplyNoticeKind, THREAD_MESSAGE_CONTEXT_KIND, THREAD_REPLY_CONTEXT_KIND, ThreadMessageOrigin, parse_thread_message, reply_notice_text,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use rt::abort::AbortController;
use rt::fs::{MkdirOptions, RmOptions, sync};
use rt::testing::hold_file_calls;
use rt::{Result, crypto, json, path};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Deref;
use std::rc::Rc;

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: ReplyErrorCode) {
    let error = result.unwrap_err();
    assert_eq!(error.downcast_ref::<ReplyError>().map(|error| error.code), Some(code), "{error}");
}
#[track_caller]
fn contains(text: &Value, part: &str) {
    assert!(text.as_str().is_some_and(|text| text.contains(part)), "{text} has no {part:?}");
}
fn ms(date: &str) -> i64 {
    rt::date::parse_ms(date).unwrap()
}
fn notify(reason: &str) -> Value {
    json!({ "outcome": "notify", "reason": reason, "willNotify": true })
}
fn replied(turn_id: &str, reply: &str) -> Value {
    json!({ "outcome": "replied", "turnId": turn_id, "state": "completed", "reply": reply })
}
fn notice(kind: ReplyNoticeKind, error: Option<&str>) -> String {
    reply_notice_text(kind, "Codex review", "tgt", error)
}
/// A reply outbox of these records.
fn outbox(subscriptions: Value, deliveries: Value) -> Option<Value> {
    Some(json!({ "version": 1, "subscriptions": subscriptions, "deliveries": deliveries }))
}
/// A persisted subscription of `req`'s to `tgt`, with `extra` merged over it.
fn sub_record(n: i64, extra: Value) -> Value {
    let command = format!("c-{n}");
    let mut record = json!({
        "id": format!("s-{n}"), "fromThreadId": "req", "toThreadId": "tgt", "commandId": command, "queueEntryId": command, "state": "notify",
        "interactionMode": "default", "exchange": { "id": "ex-1", "hop": 1 }, "createdAt": "t"
    });
    json::spread(record.as_object_mut().unwrap(), &extra);
    record
}
/// A subscription whose waiter took `reply`: its world and its id.
async fn taken(w: &World, request: Value, reply: &str) -> String {
    let id = w.subscribe("tgt", request).await.subscription_id;
    let waiting = w.waiting(&id, 60);
    w.idle().await;
    w.host.settle("tgt", reply);
    assert_eq!(answered(waiting).await["outcome"], "replied");
    id
}

// reply subscriptions: binding

/// persists the subscription BEFORE the message is posted, and binds the turn it caused
#[rt::test]
async fn persists_the_subscription_before_the_message_is_posted_and_binds_its_turn() {
    let w = fresh().await;
    let seen_on_disk: Rc<RefCell<Option<Value>>> = Rc::default();
    w.host.on_before_post({
        let (seen, file) = (seen_on_disk.clone(), w.reply_file.clone());
        move |post| {
            if post.session_id == "tgt" {
                seen.replace(Some(json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap()));
            }
        }
    });
    let res = w.subscribe("tgt", request_with("notify", json!({ "causedBy": exchange(3) }))).await;
    assert_eq!(json::to_value(&res)["delivery"], "sent");
    let disk = seen_on_disk.take().expect("the target's /turn came after the write");
    let subs = disk["subscriptions"].as_array().unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!((&subs[0]["id"], &subs[0]["state"], &subs[0]["commandId"]), (&json!(res.subscription_id), &json!("notify"), &json!(res.command_id)));
    let post = &w.host.posts_to("tgt")[0];
    assert_eq!(post["commandId"], res.command_id, "posted under the subscription's fixed id");
    assert_eq!(post["causedBy"], exchange(3), "the caused turn carries its exchange");
    assert_eq!(post["context"][0]["kind"], THREAD_MESSAGE_CONTEXT_KIND);
    w.idle().await;
    assert_eq!(w.subs()[0]["posted"]["messageId"], "msg-1", "bound by the receipt's events to the user message it opened");
    w.stop().await;
}

/// steers a working target and sends only the answer after the message back into the requester's turn
#[rt::test]
async fn steers_a_working_target_and_sends_only_the_answer_after_the_message() {
    let w = fresh().await;
    w.host.user_turn("req", "user-turn");
    w.host.user_turn("tgt", "user-turn");
    w.host.thread("tgt", |t| {
        t.turns[0]["causedBy"] = json!({ "threadId": "other", "exchangeId": "other", "hop": 6 });
        t.items.push(message("earlier", "assistant", &json!("Earlier work."), &json!("user-turn")));
    });
    let res = w.subscribe("tgt", request("notify")).await;
    assert_eq!(json::to_value(&res)["delivery"], "sent");
    assert_eq!(w.host.posts_to("tgt").len(), 1);
    assert_eq!(w.host.thread("tgt", |t| t.turns.len()), 1);
    assert!(w.queue.pending().is_empty());
    assert!(w.deliveries().is_empty());
    w.host.settle("tgt", "Three findings.");
    w.idle().await;
    let deliveries = w.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0]["outcome"], "reply");
    assert_eq!(body_of(&deliveries[0]), "Three findings.");
    let reply = &w.delivered()[0];
    assert_eq!(reply["commandId"], deliveries[0]["commandId"]);
    assert_eq!(reply["context"][0]["kind"], THREAD_REPLY_CONTEXT_KIND);
    assert_eq!(reply["causedBy"], json!({ "threadId": "tgt", "exchangeId": "ex-1", "hop": 2 }), "a delivery is the next hop");
    assert_eq!(w.subs()[0]["state"], "done");
    w.stop().await;
}

/// binds through a retried post: the attempt that landed, found by its own command id
#[rt::test]
async fn binds_through_a_retried_post() {
    let w = fresh().await;
    let earlier = json!({ "commandId": "earlier", "input": request("notify")["input"], "causedBy": exchange(1) });
    w.host.post("/api/sessions/tgt/turn", earlier).await;
    w.host.settle("tgt", "user");
    let error = json!({ "code": "COMMAND_REJECTED", "message": "timed out", "detail": { "reason": "deadline" } });
    w.host.refuse_next_with(DaemonResponse { status: 409, body: json!({ "error": error }) });
    // The queue's own retry is already on its way (it has no delay here). A task of its own looks as soon as the answer is there, as a JS caller
    // does; the test's own future goes on only once the ready tasks have run.
    let (router, host) = (w.router.clone(), w.host.clone());
    let (res, posts) = rt::spawn(async move {
        let res = router.subscribe("tgt", &request("notify"), None).await.unwrap();
        (res, host.posts_to("tgt").len())
    })
    .await;
    assert_eq!(posts, 1, "the first attempt was refused");
    // The retry delay is the queue's; act on it directly (Deliver now) to keep the test clock-free.
    w.deliver_now("tgt", &res.command_id).await;
    w.idle().await;
    let landed = w.host.posts_to("tgt").pop().unwrap();
    assert_eq!(landed["commandId"], format!("{}:1", res.command_id), "a retry is a new command id");
    w.host.settle("tgt", "Bound anyway.");
    w.idle().await;
    assert_eq!(body_of(&w.deliveries()[0]), "Bound anyway.");
    w.stop().await;
}

// reply subscriptions: when_idle

/// resolves once the evaluation a settled turn starts, its delivery and every write are done — no event-loop counting
#[rt::test]
async fn when_idle_resolves_once_the_evaluation_its_delivery_and_every_write_are_done() {
    let w = fresh().await;
    w.subscribe("tgt", request("notify")).await;
    w.router.when_idle().await;
    w.queue.when_idle().await;
    assert!(!(w.router.has_work_in_flight() || w.queue.has_work_in_flight()));
    w.host.settle("tgt", "Found it.");
    assert!(w.router.has_work_in_flight(), "the bus event started an evaluation");
    w.idle().await;
    assert_eq!(w.deliveries().len(), 1);
    assert_eq!(body_of(&w.delivered()[0]), "Found it.");
    assert_eq!(w.reply_disk()["subscriptions"][0]["state"], "done", "the last write landed");
    w.stop().await;
}

// reply subscriptions: refusals

/// a message the idle target refuses for good is taken back: the sender hears it, nothing stays queued
#[rt::test]
async fn a_message_the_idle_target_refuses_for_good_is_taken_back() {
    let w = fresh().await;
    w.host.refuse_next_with(refusal(409, "COMMAND_REJECTED", "session in error"));
    refused(w.router.subscribe("tgt", &request("notify"), None).await, ReplyErrorCode::CommandRejected);
    assert!(w.queue.pending().is_empty());
    assert_eq!(w.subs()[0]["state"], "done");
    w.stop().await;
}

/// a repeat of a message that never ran is refused, never answered as queued
#[rt::test]
async fn a_repeat_of_a_message_that_never_ran_is_refused() {
    let w = fresh().await;
    w.host.refuse_next_with(refusal(409, "COMMAND_REJECTED", "session in error"));
    let keyed = request_with("notify", json!({ "idempotencyKey": "k1" }));
    refused(w.router.subscribe("tgt", &keyed, None).await, ReplyErrorCode::CommandRejected);
    let again = w.router.subscribe("tgt", &keyed, None).await;
    assert!(again.as_ref().unwrap_err().to_string().contains("so no reply will come"));
    refused(again, ReplyErrorCode::CommandRejected);
    assert_eq!(w.subs().len(), 1);
    assert!(w.host.posts_to("tgt").is_empty());
    w.stop().await;
}

/// a context chip without a kind and a label is refused before anything is saved
#[rt::test]
async fn a_context_chip_without_a_kind_and_a_label_is_refused() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    let result = w.router.subscribe("tgt", &request_with("notify", json!({ "context": [{ "kind": "x" }] })), None).await;
    assert!(result.as_ref().unwrap_err().to_string().contains("context[0] must carry a kind and a label."));
    refused(result, ReplyErrorCode::InvalidCommand);
    assert!(w.subs().is_empty());
    assert!(w.queue.pending().is_empty());
    w.stop().await;
}

// reply subscriptions: the waiter and the router (CAS)

/// router first: the attached waiter gets the reply, and nothing is delivered
#[rt::test]
async fn router_first_the_attached_waiter_gets_the_reply() {
    let w = fresh().await;
    let res = w.subscribe("tgt", request("wait")).await;
    let waiting = w.waiting(&res.subscription_id, 60);
    w.idle().await;
    w.host.settle("tgt", "Done.");
    assert_eq!(answered(waiting).await, replied("turn-1", "Done."));
    w.idle().await;
    assert!(w.deliveries().is_empty());
    assert_eq!(w.subs()[0]["state"], "done");
    // The timer firing late changes nothing.
    w.timers.fire_all();
    w.idle().await;
    assert!(w.deliveries().is_empty());
    w.stop().await;
}

/// a reply past the turn cap is delivered cut between characters, naming where the rest is
#[rt::test]
async fn a_reply_past_the_turn_cap_is_delivered_cut_between_characters() {
    let w = fresh().await;
    w.subscribe("tgt", request("notify")).await;
    w.host.settle("tgt", &format!("a{}", "😀".repeat(60_000)));
    w.idle().await;
    let body = body_of(&w.delivered()[0]);
    let whole = rt::re!(r#"^a(?:😀)+\n\n\[… cut here: read the whole reply with read_transcript \{sessionId: "tgt"\}\.\]$"#, "u").test(&body);
    assert!(whole, "{}", &body[body.len() - 120..]);
    w.stop().await;
}

/// timeout first: the waiter returns notify, and the reply is delivered once as a message
#[rt::test]
async fn timeout_first_the_waiter_returns_notify_and_the_reply_is_delivered_once() {
    let w = fresh().await;
    let res = w.subscribe("tgt", request("wait")).await;
    let waiting = w.waiting(&res.subscription_id, 1);
    w.idle().await;
    w.timers.fire_all();
    assert_eq!(answered(waiting).await, notify("timeout"));
    assert_eq!(w.subs()[0]["state"], "notify");
    w.host.settle("tgt", "Later.");
    w.idle().await;
    w.host.touch("tgt");
    w.idle().await;
    assert_eq!(w.deliveries().len(), 1, "exactly one delivery");
    assert_eq!(w.delivered().len(), 1);
    w.stop().await;
}

/// the edge: settle and timeout in the same tick — exactly one consumer, either way
#[rt::test]
async fn the_edge_settle_and_timeout_in_the_same_tick_have_exactly_one_consumer() {
    for timer_then_router in [true, false] {
        let w = fresh().await;
        let res = w.subscribe("tgt", request("wait")).await;
        let waiting = w.waiting(&res.subscription_id, 1);
        w.idle().await;
        if timer_then_router {
            w.host.settle("tgt", "Edge.");
            w.timers.fire_all();
        } else {
            let claim = hold_waiter_claim(&w);
            w.host.settle("tgt", "Edge.");
            claim.claimed.clone().await;
            w.timers.fire_all();
            claim.release();
        }
        let answer = answered(waiting).await;
        w.idle().await;
        let delivered = w.deliveries().len();
        if answer["outcome"] == "replied" {
            assert_eq!(answer["reply"], "Edge.");
            assert_eq!(delivered, 0, "timer_then_router {timer_then_router}: the waiter had it, so no delivery");
        } else {
            assert_eq!(answer["outcome"], "notify");
            assert_eq!(delivered, 1, "timer_then_router {timer_then_router}: notify, so exactly one delivery");
        }
        if !timer_then_router {
            assert_eq!(answer["outcome"], "replied");
        }
        w.stop().await;
    }
}

/// needs-input: the waiter returns early and the subscription stays notify; the reply follows
#[rt::test]
async fn needs_input_the_waiter_returns_early_and_the_reply_follows() {
    let w = fresh().await;
    let res = w.subscribe("tgt", request("wait")).await;
    let waiting = w.waiting(&res.subscription_id, 60);
    w.idle().await;
    w.host.ask("tgt");
    assert_eq!(answered(waiting).await, notify("needs-input"));
    w.idle().await;
    assert_eq!(w.subs()[0]["state"], "notify");
    w.host.thread("tgt", |t| t.asking = false);
    w.host.settle("tgt", "Answered.");
    w.idle().await;
    assert_eq!(w.deliveries().len(), 1);
    w.stop().await;
}

/// a wait that would close a cycle is WAIT_CYCLE; only the requester may wait
#[rt::test]
async fn a_wait_that_would_close_a_cycle_is_refused_and_only_the_requester_may_wait() {
    let w = fresh().await;
    let res = w.subscribe("tgt", request("wait")).await;
    let release = register_wait("tgt", "req").unwrap();
    refused(w.waiting(&res.subscription_id, 5).await, ReplyErrorCode::WaitCycle);
    release.release();
    let abort = AbortController::new();
    abort.abort();
    let options = ReplyWaitOptions { principal: Some(agent("tgt")), signal: Some(abort.signal()) };
    let waited = w.router.wait("tgt", &res.subscription_id, &json!({ "timeoutSeconds": 5 }), options).await;
    refused(waited, ReplyErrorCode::PermissionDenied);
    refused(w.waiting(&res.subscription_id, 0).await, ReplyErrorCode::InvalidCommand);
    w.stop().await;
}

// reply subscriptions: notices

/// an empty final reply delivers the d text; a waiter gets emptyReply and no reply
#[rt::test]
async fn an_empty_final_reply_delivers_its_text_and_a_waiter_gets_empty_reply() {
    let w = fresh().await;
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    w.host.settle_as("tgt", None, "completed", None);
    w.idle().await;
    let delivery = &w.deliveries()[0];
    assert_eq!(delivery["outcome"], "empty");
    let input = delivery["input"].as_str().unwrap();
    assert!(input.starts_with("[Reply from thread \"Codex review\" · session tgt · jaspersito/orquester-3]\n"), "{input}");
    let text = "\"Codex review\" finished its turn without a written reply. Read what it did with read_transcript {sessionId: \"tgt\"}.";
    contains(&delivery["input"], text);
    w.stop().await;

    let v = fresh().await;
    let res = v.subscribe("tgt", request("wait")).await;
    let waiting = v.waiting(&res.subscription_id, 60);
    v.idle().await;
    v.host.settle_as("tgt", None, "completed", None);
    assert_eq!(answered(waiting).await, json!({ "outcome": "replied", "turnId": "turn-1", "state": "completed", "emptyReply": true }));
    v.stop().await;
}

/// a failed or interrupted bound turn delivers its state and error
#[rt::test]
async fn a_failed_or_interrupted_bound_turn_delivers_its_state_and_error() {
    for (kind, error) in [(ReplyNoticeKind::Failed, Some("rate limited")), (ReplyNoticeKind::Interrupted, None)] {
        let w = fresh().await;
        w.subscribe("tgt", request("notify")).await;
        w.idle().await;
        w.host.settle_as("tgt", None, kind.as_str(), error);
        w.idle().await;
        let delivery = &w.deliveries()[0];
        assert_eq!(delivery["outcome"], kind.as_str());
        assert_eq!(body_of(delivery), notice(kind, error));
        w.stop().await;
    }
}

/// a target closed first delivers 'closed before replying' (a waiter hears closed); a requester closed first drops it
#[rt::test]
async fn a_target_closed_first_delivers_closed_and_a_requester_closed_first_drops_it() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    w.host.open_question("tgt", "q", "Proceed?");
    let res = w.subscribe("tgt", request("notify")).await;
    w.host.close("tgt");
    w.idle().await;
    assert!(!w.queue.has(&res.command_id), "the queued message for the closed target is dropped");
    let delivery = &w.deliveries()[0];
    assert_eq!(delivery["outcome"], "closed");
    assert_eq!(body_of(delivery), "\"Codex review\" was closed before replying.");
    w.stop().await;

    let v = fresh().await;
    let sub = v.subscribe("tgt", request("wait")).await;
    let waiting = v.waiting(&sub.subscription_id, 60);
    v.idle().await;
    v.host.close("tgt");
    assert_eq!(answered(waiting).await, json!({ "outcome": "closed" }));
    v.stop().await;

    let r = fresh().await;
    r.subscribe("tgt", request("notify")).await;
    r.idle().await;
    r.host.close("req");
    r.idle().await;
    assert_eq!(r.subs()[0]["state"], "done");
    r.host.settle("tgt", "nobody reads this");
    r.idle().await;
    assert!(r.deliveries().is_empty(), "the requester is gone: dropped, never delivered");
    r.stop().await;
}

/// a queued message the target's user discards tells the requester; one the requester takes back does not
#[rt::test]
async fn a_queued_message_the_targets_user_discards_tells_the_requester() {
    let discard = json!({ "action": "discard" });
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    w.host.open_question("tgt", "q", "Proceed?");
    let res = w.subscribe("tgt", request("notify")).await;
    w.queue.act_on_merge("tgt", &res.command_id, &discard).await.unwrap();
    w.idle().await;
    let delivery = &w.deliveries()[0];
    assert_eq!(delivery["outcome"], "failed");
    let body = body_of(delivery);
    assert!(body.contains("Your message to \"Codex review\" was discarded from its queue before it ran"), "{body}");
    w.stop().await;

    let v = fresh().await;
    v.host.user_turn("tgt", "user-turn");
    v.host.open_question("tgt", "q", "Proceed?");
    let own = v.subscribe("tgt", request("notify")).await;
    v.queue.act_on_merge("req", &own.command_id, &discard).await.unwrap();
    v.idle().await;
    assert!(v.deliveries().is_empty());
    assert_eq!(v.subs()[0]["state"], "done");
    v.stop().await;
}

// reply subscriptions: exchanges and limits

/// hop: a message carries its own, a reply the replying turn's + 1; past the cap the delivery says so
#[rt::test]
async fn hops_a_message_carries_its_own_a_reply_the_next_and_past_the_cap_says_so() {
    let w = fresh().await;
    w.subscribe("tgt", request_with("notify", json!({ "causedBy": exchange(8) }))).await;
    w.idle().await;
    assert_eq!(w.host.posts_to("tgt")[0]["causedBy"], exchange(8));
    w.host.settle("tgt", "Last word.");
    w.idle().await;
    let delivery = &w.deliveries()[0];
    assert_eq!(delivery["outcome"], "exchange-limit");
    let past = json!({ "threadId": "tgt", "exchangeId": "ex-1", "hop": 9 });
    assert_eq!(delivery["causedBy"], past, "past the cap: no tool call from it causes another turn");
    let body = body_of(delivery);
    assert!(body.starts_with("Last word."), "{body}");
    assert!(body.ends_with(&notice(ReplyNoticeKind::ExchangeLimit, None)), "{body}");
    let further = request_with("notify", json!({ "causedBy": exchange(9) }));
    refused(w.router.subscribe("tgt", &further, None).await, ReplyErrorCode::ExchangeLimit);
    w.stop().await;
}

fn a_fork_of_req(w: &World) {
    w.host.set_session("fork", json!({ "lineage": { "parentThreadId": "req", "relation": "fork", "createdAt": "t" } }));
}
fn fork_exchange(hop: i64) -> Value {
    json!({ "threadId": "fork", "exchangeId": "ex-9", "hop": hop })
}

/// a merge back carries its causedBy, and one past the cap is refused
#[rt::test]
async fn a_merge_back_carries_its_caused_by_and_one_past_the_cap_is_refused() {
    let w = fresh().await;
    a_fork_of_req(&w);
    w.queue.merge_back("fork", &json!({ "text": "B works.", "causedBy": fork_exchange(4) })).await.unwrap();
    assert_eq!(w.delivered()[0]["causedBy"], fork_exchange(4));
    let error = w.queue.merge_back("fork", &json!({ "text": "x", "causedBy": fork_exchange(9) })).await.unwrap_err();
    assert!(error.message().contains("limit of 8"), "{error}");
    w.stop().await;
}

/// caps pending subscriptions per requester, honours an idempotency key, and refuses another principal
#[rt::test]
async fn caps_pending_subscriptions_honours_an_idempotency_key_and_refuses_another_principal() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    let keyed = request_with("notify", json!({ "idempotencyKey": "k1" }));
    let first = w.subscribe("tgt", keyed.clone()).await;
    let again = w.subscribe("tgt", keyed).await;
    assert_eq!(again.subscription_id, first.subscription_id);
    assert_eq!(w.subs().len(), 1);
    refused(w.router.subscribe("tgt", &request("notify"), Some(agent("tgt"))).await, ReplyErrorCode::PermissionDenied);
    for _ in 1..20 {
        w.subscribe("tgt", request("notify")).await;
    }
    refused(w.router.subscribe("tgt", &request("notify"), None).await, ReplyErrorCode::ReplySubscriptionLimit);
    w.stop().await;
}

// reply subscriptions: restart

/// waiting becomes notify on load; a turn that settled while down is delivered exactly once
#[rt::test]
async fn restart_a_turn_that_settled_while_down_is_delivered_exactly_once() {
    let w = fresh().await;
    let res = w.subscribe("tgt", request("wait")).await;
    w.idle().await;
    w.stop().await;
    // Down: the target's turn ends.
    w.host.settle("tgt", "While you were away.");
    let again = w.restarted().await;
    again.idle().await;
    assert_eq!(again.sub(&res.subscription_id)["state"], "done");
    assert_eq!(again.deliveries().len(), 1);
    assert_eq!(again.delivered().len(), 1, "delivered once");
    again.stop().await;
    // A second restart delivers nothing more.
    let third = w.restarted().await;
    third.idle().await;
    assert_eq!(third.delivered().len(), 1);
    third.stop().await;
}

/// an open wait survives a restart as notify (no waiter outlives the process)
#[rt::test]
async fn an_open_wait_survives_a_restart_as_notify() {
    let w = fresh().await;
    let res = w.subscribe("tgt", request("wait")).await;
    w.idle().await;
    w.stop().await;
    let again = w.restarted().await;
    assert_eq!(again.sub(&res.subscription_id)["state"], "notify");
    assert_eq!(again.wait(&res.subscription_id, 5).await, notify("timeout"));
    again.stop().await;
}

/// a claimed-by-router subscription is resumed, not claimed again: its delivery re-posts under its id and the receipt dedupes
#[rt::test]
async fn a_claimed_by_router_subscription_is_resumed_and_the_receipt_dedupes() {
    let host = Host::new();
    // The delivery's first post landed before the crash (the host has its receipt) …
    host.post("/api/sessions/req/turn", json!({ "commandId": "d-1", "input": "the reply" })).await;
    host.settle("req", "ok");
    let posted = json!({ "commandId": "c-1", "seq": 3, "messageId": "msg-x" });
    let mut reply_outbox = outbox(
        json!([sub_record(1, json!({ "state": "claimed-by-router", "posted": posted }))]),
        // … but the crash came before the router recorded it.
        json!([{
            "id": "d-1", "subscriptionId": "s-1", "toThreadId": "req", "fromThreadId": "tgt", "commandId": "d-1", "queueEntryId": "d-1",
            "outcome": "reply", "input": "the reply", "interactionMode": "default",
            "causedBy": { "threadId": "tgt", "exchangeId": "ex-1", "hop": 2 }, "state": "pending", "createdAt": "t"
        }]),
    );
    reply_outbox.as_mut().unwrap()["futureKey"] = json!({ "kept": true });
    let w = world(WorldOptions { host: Some(host), reply_outbox, ..Default::default() }).await;
    w.idle().await;
    assert_eq!(w.delivered().len(), 1, "the re-post was answered by the receipt, not a second turn");
    assert_eq!(w.deliveries().len(), 1, "no second delivery");
    assert_eq!(w.deliveries()[0]["state"], "delivered");
    assert_eq!(w.subs()[0]["state"], "done");
    assert_eq!(w.reply_disk()["futureKey"], json!({ "kept": true }), "unknown top-level keys survive the rewrite");
    w.stop().await;
}

/// a subscription whose message never reached the queue is dropped at boot
#[rt::test]
async fn a_subscription_whose_message_never_reached_the_queue_is_dropped_at_boot() {
    let reply_outbox = outbox(json!([sub_record(9, json!({ "exchange": { "id": "e", "hop": 1 } }))]), json!([]));
    let w = world(WorldOptions { reply_outbox, ..Default::default() }).await;
    w.idle().await;
    assert_eq!(w.subs()[0]["state"], "done");
    assert!(w.host.posts_to("tgt").is_empty());
    w.stop().await;
}

// released waiters

/// a released waiter is never handed the reply: it is delivered as a message instead
#[rt::test]
async fn a_released_waiter_is_never_handed_the_reply() {
    let w = fresh().await;
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    let waiting = w.waiting(&id, 60);
    w.idle().await;
    // The tool call was cancelled; its inject cannot be aborted, so the tool releases the wait.
    assert_eq!(w.release(&id).await, (true, "notify".to_owned()));
    assert_eq!(answered(waiting).await, notify("timeout"));
    assert_eq!(w.timers.pending(), 0, "its timer is cleared");
    w.host.settle("tgt", "Here it is.");
    w.idle().await;
    assert_eq!(w.deliveries().len(), 1);
    assert_eq!(body_of(&w.delivered()[0]), "Here it is.");
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    w.idle().await;
    assert_eq!(w.delivered().len(), 1, "a delivered reply is never sent twice");
    w.stop().await;
}

/// release racing the router's claim: exactly one consumer — the reply is delivered, never lost
#[rt::test]
async fn a_release_racing_the_routers_claim_has_exactly_one_consumer() {
    let w = fresh().await;
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    let waiting = w.waiting(&id, 60);
    w.idle().await;
    let claim = hold_waiter_claim(&w);
    w.host.settle("tgt", "Raced.");
    claim.claimed.clone().await;
    let release = w.router.release("tgt", &id, None);
    claim.release();
    let (released, _) = released(release).await;
    let answer = answered(waiting).await;
    w.idle().await;
    assert!(released);
    assert_eq!(answer["outcome"], "notify", "the released waiter got nothing");
    assert_eq!(w.deliveries().len(), 1, "so the reply was delivered");
    assert_eq!(w.delivered().len(), 1, "exactly one message either way");
    w.stop().await;
}

/// a requester closed while it waits: the wait ends 'closed' and its registration is released
#[rt::test]
async fn a_requester_closed_while_it_waits_ends_the_wait_closed() {
    let w = fresh().await;
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    let waiting = w.waiting(&id, 60);
    w.idle().await;
    assert!(waits_on("req", "tgt"));
    w.host.close("req");
    assert_eq!(answered(waiting).await, json!({ "outcome": "closed" }));
    assert!(!waits_on("req", "tgt"));
    w.stop().await;
}

// reply subscriptions during a running turn

/// Deliver now steers a queued message and the waiter gets the running turn's answer once
#[rt::test]
async fn deliver_now_steers_a_queued_message_and_the_waiter_gets_the_answer_once() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    w.host.open_question("tgt", "q", "Proceed?");
    let res = w.subscribe("tgt", request("wait")).await;
    assert_eq!(json::to_value(&res)["delivery"], "queued");
    w.idle().await;
    let busy = w.queue.act_on_merge("tgt", &res.command_id, &json!({ "action": "deliver" })).await.unwrap_err();
    assert_eq!(busy.downcast_ref::<LineageError>().map(|error| error.code.as_str()), Some("TARGET_BUSY"), "{busy}");
    assert!(w.host.posts_to("tgt").is_empty());
    // The question has closed on the host, before the next drain.
    w.host.thread("tgt", |t| t.questions.clear());
    w.host.set_session("tgt", json!({}));
    assert_eq!(w.deliver_now("tgt", &res.command_id).await["outcome"], "sent");
    assert!(!w.queue.has(&res.command_id));
    assert_eq!(w.host.posts_to("tgt")[0]["commandId"], res.command_id);
    let waiting = w.waiting(&res.subscription_id, 60);
    w.idle().await;
    w.host.settle("tgt", "Fixed.");
    w.idle().await;
    w.timers.fire_all();
    assert_eq!(answered(waiting).await, replied("user-turn", "Fixed."));
    assert!(w.deliveries().is_empty());
    w.stop().await;
}

/// drains queued messages in order as soon as the question closes, even under a continuing goal
#[rt::test]
async fn drains_queued_messages_in_order_as_soon_as_the_question_closes() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    w.host.set_session("tgt", json!({ "goal": { "continuing": true } }));
    w.host.open_question("tgt", "q", "Proceed?");
    let first = w.subscribe("tgt", request("notify")).await;
    let next = w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    assert!(w.host.posts_to("tgt").is_empty());
    w.host.answer_question("tgt", "q");
    w.idle().await;
    let posted: Vec<Value> = w.host.posts_to("tgt").iter().map(|post| post["commandId"].clone()).collect();
    assert_eq!(posted, [first.command_id, next.command_id]);
    assert!(w.queue.pending().is_empty());
    w.stop().await;
}

/// binds by receipt when a turn starts between the head read and the post, even across a restart
#[rt::test]
async fn binds_by_receipt_when_a_turn_starts_between_the_head_read_and_the_post() {
    let w = fresh().await;
    w.host.race_next_post("tgt");
    // Delivery succeeds, but the first attempt to read its receipt loses the connection.
    let lost = Rc::new(Cell::new(false));
    w.host.intercept.replace(Some({
        let lost = lost.clone();
        Rc::new(move |method, _, opts| {
            let after = opts.query.as_ref().is_some_and(|query| query.contains_key("after"));
            let answer = (method == DaemonMethod::Get && after && !lost.replace(true)).then(unavailable);
            Box::pin(async move { answer })
        })
    }));
    let res = w.subscribe("tgt", request("notify")).await;
    assert_eq!(json::to_value(&res)["delivery"], "sent");
    w.idle().await;
    assert!(lost.get());
    w.stop().await;
    w.host.settle("tgt", "Received.");
    let again = w.restarted().await;
    again.idle().await;
    assert_eq!(again.deliveries().len(), 1);
    assert_eq!(body_of(&again.deliveries()[0]), "Received.");
    again.stop().await;
}
fn unavailable() -> DaemonResponse {
    DaemonResponse { status: 503, body: Value::Null }
}

// crash windows and duplicates

/// the claim and its delivery record are one write: on disk together before the reply is posted
#[rt::test]
async fn the_claim_and_its_delivery_record_are_one_write() {
    let w = fresh().await;
    // How many deliveries each written outbox that holds the claim carries.
    let claims: Rc<RefCell<Vec<usize>>> = Rc::default();
    let _writes = hold_file_calls({
        let (claims, reply_file) = (claims.clone(), w.reply_file.clone());
        move |call, _| {
            let written = outbox_being_written(call, &reply_file).and_then(|text| json::parse(&text).ok());
            if let Some(written) = written.filter(|written| written["subscriptions"][0]["state"] == "claimed-by-router") {
                claims.borrow_mut().push(written["deliveries"].as_array().unwrap().len());
            }
            Box::pin(async { Ok(()) })
        }
    });
    let disk: Rc<RefCell<Option<Value>>> = Rc::default();
    w.host.on_before_post({
        let (disk, file) = (disk.clone(), w.reply_file.clone());
        move |post| {
            if post.session_id == "req" {
                disk.replace(Some(json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap()));
            }
        }
    });
    w.host.user_turn("req", "user-turn");
    w.host.open_question("req", "q", "Proceed?");
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    w.host.settle("tgt", "x");
    w.idle().await;
    let claims: HashSet<_> = claims.take().into_iter().collect();
    assert_eq!(claims, HashSet::from([1]), "no write holds the claim without its delivery");
    // The requester is busy: the delivery is queued. What is on disk now is what a crash leaves.
    let now = w.reply_disk();
    assert_eq!(now["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(now["subscriptions"][0]["state"], "done");
    w.host.settle_as("req", None, "completed", None);
    w.host.answer_question("req", "q");
    w.idle().await;
    let disk = disk.take().expect("posted");
    assert_eq!(disk["deliveries"].as_array().unwrap().len(), 1);
    w.stop().await;
}

/// a claimed-by-router subscription with no delivery record (an older build's crash) is delivered once
#[rt::test]
async fn a_claimed_by_router_subscription_with_no_delivery_record_is_delivered_once() {
    let host = Host::new();
    host.post("/api/sessions/tgt/turn", json!({ "commandId": "c-1", "input": "Review", "causedBy": exchange(1) })).await;
    host.settle("tgt", "Recovered.");
    let posted = json!({ "commandId": "c-1", "seq": 3, "messageId": "msg-1" });
    let reply_outbox = outbox(json!([sub_record(1, json!({ "state": "claimed-by-router", "posted": posted }))]), json!([]));
    let w = world(WorldOptions { host: Some(host), reply_outbox, ..Default::default() }).await;
    w.idle().await;
    assert_eq!(w.deliveries().len(), 1);
    assert_eq!(body_of(&w.delivered()[0]), "Recovered.");
    w.stop().await;
}

/// a wait that would close a cycle is refused at subscribe, with nothing saved or queued
#[rt::test]
async fn a_wait_that_would_close_a_cycle_is_refused_at_subscribe() {
    let w = fresh().await;
    let release = register_wait("tgt", "req").unwrap();
    refused(w.router.subscribe("tgt", &request("wait"), None).await, ReplyErrorCode::WaitCycle);
    release.release();
    assert!(w.subs().is_empty());
    assert!(w.queue.pending().is_empty());
    assert!(w.host.posts_to("tgt").is_empty());
    w.stop().await;
}

// late waiters, lost turns, quiet events

/// a reply that settled before the waiter attached is returned to it (taken back from the queue), not delivered
#[rt::test]
async fn a_reply_that_settled_before_the_waiter_attached_is_returned_to_it() {
    let w = fresh().await;
    w.host.user_turn("req", "user-turn"); // the requester is in its tool call: busy
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    w.idle().await;
    w.host.settle("tgt", "Early.");
    w.idle().await;
    assert_eq!(w.deliveries()[0]["state"], "queued");
    assert_eq!(w.wait(&id, 60).await, replied("turn-1", "Early."));
    assert!(w.queue.pending().is_empty(), "taken back");
    w.host.settle_as("req", None, "completed", None);
    w.idle().await;
    assert!(w.delivered().is_empty(), "exactly once: the waiter had it");
    w.stop().await;
}

/// a bound turn rewound away ends with a notice and frees the slot
#[rt::test]
async fn a_bound_turn_rewound_away_ends_with_a_notice() {
    let w = fresh().await;
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    w.host.rewind_last("tgt");
    w.idle().await;
    let body = body_of(&w.deliveries()[0]);
    assert!(body.contains("lost track of the turn your message to \"Codex review\" started"), "{body}");
    assert_eq!(w.subs()[0]["state"], "done");
    w.stop().await;
}

/// the fallback match needs the message's own text: a reply-none turn of the same hop is never taken
#[rt::test]
async fn the_fallback_match_needs_the_messages_own_text() {
    let now = Rc::new(Cell::new(ms("2026-10-15T10:00:00.000Z")));
    let w = world(WorldOptions { now: Some(now.clone()), ..Default::default() }).await;
    // A `reply: "none"` message of the same exchange and hop is already the target's turn.
    w.host.post("/api/sessions/tgt/turn", json!({ "commandId": "none-1", "input": "fire and forget", "causedBy": exchange(1) })).await;
    w.host.settle("tgt", "not for the subscription");
    // The subscription's message landed, but its receipt events could not be read back.
    let at = rt::date::iso(now.get());
    let posted = json!({ "commandId": "c-2", "seq": 9, "at": at, "inputHash": "0".repeat(32) });
    let reply_outbox = outbox(json!([sub_record(2, json!({ "createdAt": at, "posted": posted }))]), json!([]));
    w.stop().await;
    let options = WorldOptions { host: Some(w.host.clone()), dir: Some(w.dir.clone()), reply_outbox, now: Some(now.clone()) };
    let again = world(options).await;
    again.idle().await;
    assert!(again.deliveries().is_empty(), "the reply-none turn is not its reply");
    // Unidentified past the grace period: a notice, the slot freed.
    now.set(now.get() + 61 * 60 * 1000);
    again.router.recheck_now().await;
    again.idle().await;
    let body = body_of(&again.deliveries()[0]);
    assert!(body.contains("lost track of the turn"), "{body}");
    again.stop().await;
}

const EIGHT_DAYS: i64 = 8 * 24 * 60 * 60 * 1000;

/// a subscription past its maximum age ends with a notice
#[rt::test]
async fn a_subscription_past_its_maximum_age_ends_with_a_notice() {
    let now = Rc::new(Cell::new(ms("2026-10-15T10:00:00.000Z")));
    let w = world(WorldOptions { now: Some(now.clone()), ..Default::default() }).await;
    w.host.user_turn("tgt", "user-turn");
    w.subscribe("tgt", request("notify")).await;
    now.set(now.get() + EIGHT_DAYS);
    w.host.touch("tgt");
    w.idle().await;
    let body = body_of(&w.deliveries()[0]);
    assert!(body.contains("came within 7 days; Orquester stopped waiting"), "{body}");
    assert_eq!(w.subs()[0]["state"], "done");
    w.stop().await;
}

/// a sessions event that moves nothing in the target's summary reads no thread
#[rt::test]
async fn a_sessions_event_that_moves_nothing_reads_no_thread() {
    let w = fresh().await;
    // Posted at once: the bound turn runs, nothing waits in the target's queue.
    w.subscribe("tgt", request("notify")).await;
    w.host.touch("tgt");
    w.idle().await;
    let reads = || (w.host.head_reads("tgt"), w.host.snapshot_reads("tgt"));
    let before = reads();
    for _ in 0..5 {
        w.host.touch("tgt");
    }
    w.idle().await;
    assert_eq!(reads(), before);
    w.stop().await;
}

// exchanges

/// merge-back causedBy must name the merging session
#[rt::test]
async fn a_merge_backs_caused_by_must_name_the_merging_session() {
    let w = fresh().await;
    a_fork_of_req(&w);
    let merge = json!({ "text": "x", "causedBy": { "threadId": "req", "exchangeId": "e", "hop": 2 } });
    let error = w.queue.merge_back("fork", &merge).await.unwrap_err();
    assert!(error.message().contains("causedBy.threadId"), "{error}");
    w.stop().await;
}

/// a delivery queued behind a question keeps its causedBy
#[rt::test]
async fn a_delivery_queued_behind_a_question_keeps_its_caused_by() {
    let w = fresh().await;
    w.subscribe("tgt", request_with("notify", json!({ "causedBy": exchange(4) }))).await;
    w.idle().await;
    w.host.user_turn("req", "user-spoke-first");
    w.host.open_question("req", "q", "Proceed?");
    w.host.settle("tgt", "later");
    w.idle().await;
    assert!(w.delivered().is_empty(), "queued behind the open question");
    w.host.answer_question("req", "q");
    w.idle().await;
    assert_eq!(w.delivered()[0]["causedBy"], json!({ "threadId": "tgt", "exchangeId": "ex-1", "hop": 5 }));
    w.stop().await;
}

// history lookup and take-backs

/// a bound turn that left the snapshot's window is looked up in the history, not declared lost
#[rt::test]
async fn a_bound_turn_that_left_the_snapshots_window_is_looked_up_in_the_history() {
    let w = fresh().await;
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    // Lazy boot / retention: the bound turn is below the window now, still running.
    w.host.archive("tgt", 1);
    w.host.user_turn("tgt", "newer");
    w.host.touch("tgt");
    w.idle().await;
    assert!(w.deliveries().is_empty(), "not lost: the index still has it, unsettled");
    assert_eq!(w.subs()[0]["state"], "notify");
    // It settles (the index records completion), with its reply.
    w.host.thread("tgt", |t| {
        let bound = &mut t.archived[0];
        bound["state"] = json!("completed");
        bound["completedAt"] = json!("t2");
        t.items.push(message("a-old", "assistant", &json!("From the index."), &bound["turnId"].clone()));
    });
    w.host.settle("tgt", "the newer turn");
    w.idle().await;
    assert_eq!(body_of(&w.deliveries()[0]), "From the index.");
    w.stop().await;
}

/// Deliver now on a message no reply waits for may steer
#[rt::test]
async fn deliver_now_on_a_message_no_reply_waits_for_may_steer() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    let entry = json!({
        "mergeId": "plain-1", "parentSessionId": "tgt", "childSessionId": "req", "input": "no reply wanted", "queuedAt": "t", "state": "queued",
        "attempts": 0, "kind": "message"
    });
    w.queue.enqueue(json::from_value(entry).unwrap()).await.unwrap();
    assert_eq!(w.deliver_now("tgt", "plain-1").await["outcome"], "sent");
    let post = &w.host.posts_to("tgt")[0];
    assert_eq!(post.get("ifIdle"), None, "no precondition for a message no reply is bound to");
    w.stop().await;
}

/// the fallback match compares the trimmed text the host stores
#[rt::test]
async fn the_fallback_match_compares_the_trimmed_text_the_host_stores() {
    let host = Host::new();
    // The host trims the input; the subscription hashed it trimmed too.
    host.post("/api/sessions/tgt/turn", json!({ "commandId": "c-3", "input": "Review it.", "causedBy": exchange(1) })).await;
    host.settle("tgt", "Matched by text.");
    let at = rt::date::iso(rt::time::now_ms());
    let posted = json!({ "commandId": "c-3", "seq": 3, "at": at, "inputHash": crypto::sha256_hex("Review it.")[..32] });
    let reply_outbox = outbox(json!([sub_record(3, json!({ "createdAt": at, "posted": posted }))]), json!([]));
    let w = world(WorldOptions { host: Some(host), reply_outbox, ..Default::default() }).await;
    w.idle().await;
    assert_eq!(body_of(&w.deliveries()[0]), "Matched by text.");
    w.stop().await;
}

/// a second wait after a take-back answers truthfully: the same reply, and no message follows
#[rt::test]
async fn a_second_wait_after_a_take_back_answers_the_same_reply() {
    let w = fresh().await;
    w.host.user_turn("req", "user-turn");
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    w.idle().await;
    w.host.settle("tgt", "Early.");
    w.idle().await;
    assert_eq!(w.wait(&id, 60).await["outcome"], "replied");
    assert_eq!(w.wait(&id, 60).await, replied("turn-1", "Early."));
    w.host.settle_as("req", None, "completed", None);
    w.idle().await;
    assert!(w.delivered().is_empty());
    w.stop().await;
}

/// a take-back whose queue write fails leaves the reply queued, delivered without a restart
#[rt::test]
async fn a_take_back_whose_queue_write_fails_leaves_the_reply_queued() {
    let w = fresh().await;
    w.host.user_turn("req", "user-turn");
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    w.idle().await;
    w.host.settle("tgt", "Kept.");
    w.idle().await;
    let entry_id = w.deliveries()[0]["queueEntryId"].as_str().unwrap().to_owned();
    // The merge outbox cannot be written now.
    sync::rm(&w.merge_file, RmOptions::FORCE).unwrap();
    sync::mkdir(&path::join(&[&w.merge_file, "blocked"]), MkdirOptions::RECURSIVE).unwrap();
    assert!(!w.queue.retract(&entry_id).await);
    assert!(w.queue.has(&entry_id), "restored in memory");
    // So the late waiter is told it comes as a message, and it does.
    assert_eq!(w.wait(&id, 60).await, notify("timeout"));
    sync::rm(&w.merge_file, RmOptions::RECURSIVE_FORCE).unwrap();
    w.host.settle_as("req", None, "completed", None);
    w.idle().await;
    assert_eq!(body_of(&w.delivered()[0]), "Kept.");
    w.stop().await;
}

// lost turns, look-up back-off and expiry

/// A settled turn of the target's own at a given time (the window's turns carry real times).
fn old_turn(host: &Host, turn_id: &str, requested_at: &str) {
    host.thread("tgt", |t| t.turns.push(turn(turn_id, "completed", requested_at)));
}

/// a bound turn posted after the window's oldest turn and missing from it is lost at once — no history read
#[rt::test]
async fn a_bound_turn_missing_from_the_window_it_belongs_to_is_lost_at_once() {
    let now = Rc::new(Cell::new(ms("2026-10-15T10:00:00.000Z")));
    let w = world(WorldOptions { now: Some(now), ..Default::default() }).await;
    old_turn(&w.host, "older", "2026-10-15T08:00:00.000Z");
    old_turn(&w.host, "in-window", "2026-10-15T09:00:00.000Z");
    w.host.archive("tgt", 1); // the window now starts at 09:00 and has older history below it
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    w.host.rewind_last("tgt");
    w.idle().await;
    let body = body_of(&w.deliveries()[0]);
    assert!(body.contains("lost track of the turn"), "{body}");
    assert_eq!(w.host.history_reads(), 0);
    w.stop().await;
}

/// an inconclusive history lookup backs off instead of re-reading pages on every look
#[rt::test]
async fn an_inconclusive_history_lookup_backs_off() {
    let now = Rc::new(Cell::new(ms("2026-10-15T10:00:00.000Z")));
    let host = Host::new();
    old_turn(&host, "below", "2026-10-15T07:00:00.000Z");
    old_turn(&host, "window", "2026-10-15T09:30:00.000Z");
    host.archive("tgt", 1);
    host.endless_history();
    // Posted BEFORE the window's oldest turn: its turn may be anywhere below, so nothing is conclusive.
    let at = "2026-10-15T09:00:00.000Z";
    let posted = json!({ "commandId": "c-5", "seq": 2, "at": at, "messageId": "msg-far-below" });
    let reply_outbox = outbox(json!([sub_record(5, json!({ "createdAt": at, "posted": posted }))]), json!([]));
    let w = world(WorldOptions { host: Some(host.clone()), reply_outbox, now: Some(now.clone()), ..Default::default() }).await;
    w.idle().await;
    assert_eq!(host.history_reads(), 5, "one lookup: five pages, no answer");
    let look = async || {
        w.router.recheck_now().await;
        w.idle().await;
        host.history_reads()
    };
    assert_eq!(look().await, 5, "within the backoff: no history read");
    now.set(now.get() + 61_000);
    assert_eq!(look().await, 10, "after it: one more lookup");
    now.set(now.get() + 61_000);
    assert_eq!(look().await, 10, "the delay doubled (2 min)");
    assert!(w.deliveries().is_empty(), "never declared lost while inconclusive");
    w.stop().await;
}

/// expiry drops the still-queued message: it never runs after the requester was told no reply comes
#[rt::test]
async fn expiry_drops_the_still_queued_message() {
    let now = Rc::new(Cell::new(ms("2026-10-15T10:00:00.000Z")));
    let w = world(WorldOptions { now: Some(now.clone()), ..Default::default() }).await;
    w.host.user_turn("tgt", "user-turn");
    w.host.open_question("tgt", "q", "Proceed?");
    let res = w.subscribe("tgt", request("notify")).await;
    assert!(w.queue.has(&res.command_id));
    now.set(now.get() + EIGHT_DAYS);
    w.host.touch("tgt");
    w.idle().await;
    let body = body_of(&w.deliveries()[0]);
    assert!(body.contains("stopped waiting"), "{body}");
    assert!(!w.queue.has(&res.command_id), "the queued message is dropped");
    w.host.settle("tgt", "the user's turn");
    w.idle().await;
    assert!(w.host.posts_to("tgt").is_empty(), "never delivered afterwards");
    w.stop().await;
}

// the release tombstone

/// a release before the waiter attached: the late wait answers notify at once, and the reply is a message — never claimed-by-waiter
#[rt::test]
async fn a_release_before_the_waiter_attached_makes_the_reply_a_message() {
    let w = fresh().await;
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    assert_eq!(w.release(&id).await, (false, "notify".to_owned()));
    let waiting = w.waiting(&id, 60);
    w.idle().await;
    assert_eq!(w.timers.pending(), 0, "the late wait never attached");
    assert_eq!(answered(waiting).await, notify("timeout"));
    w.host.settle("tgt", "As a message.");
    w.idle().await;
    let sub = &w.subs()[0];
    assert_eq!(sub["released"], true, "the tombstone is persisted with the record");
    assert_eq!(sub["ended"], "delivered");
    assert_eq!(body_of(&w.delivered()[0]), "As a message.");
    w.stop().await;
}

/// a reply the waiter took, whose call never got it (released after): re-delivered as a message, once
#[rt::test]
async fn a_reply_the_waiter_took_and_released_is_redelivered_once() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Took it.").await;
    w.idle().await;
    assert!(w.delivered().is_empty(), "the waiter had it");
    // The provider dropped the tool result (`delivered` false): the tool releases.
    assert_eq!(w.release(&id).await, (true, "done".to_owned()));
    w.idle().await;
    assert_eq!(body_of(&w.delivered()[0]), "Took it.");
    w.release(&id).await;
    w.idle().await;
    assert_eq!(w.delivered().len(), 1, "never twice");
    w.stop().await;
}

/// Not in TS: a record's keys stand in the file in the order the router sets them.
#[rt::test]
async fn a_records_keys_stand_where_the_router_sets_them() {
    let w = fresh().await;
    let on_disk = |list: &str, at: usize| json::parse(&sync::read_file_to_string(&w.reply_file).unwrap()).unwrap()[list][at].clone();
    let keys = |record: &Value| record.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
    let made = "id,fromThreadId,toThreadId,commandId,state,interactionMode,exchange,queueEntryId,createdAt,toTitle,posted,updatedAt,turnId,ended";
    let id = taken(&w, request("wait"), "Took it.").await;
    w.idle().await;
    let sub = on_disk("subscriptions", 0);
    assert_eq!(keys(&sub), format!("{made},handOuts"));
    assert_eq!(keys(&sub["posted"]), "commandId,seq,at,inputHash,messageId");
    w.release(&id).await;
    w.idle().await;
    assert_eq!(keys(&on_disk("subscriptions", 0)), format!("{made},handOuts,lostHandOuts,released"));
    let delivery = "id,subscriptionId,toThreadId,fromThreadId,commandId,queueEntryId,turnId,outcome,input,interactionMode,causedBy,state,createdAt";
    assert_eq!(keys(&on_disk("deliveries", 0)), format!("{delivery},deliveredAt"));
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    w.host.close("tgt");
    w.idle().await;
    assert_eq!(keys(&on_disk("subscriptions", 1)), made);
    assert_eq!(keys(&on_disk("deliveries", 1)), format!("{},notice", delivery.replace("turnId,", "")));
    w.stop().await;
}

/// The queue's entries that carry a reply.
fn queued_replies(w: &World) -> usize {
    w.queue.pending().iter().filter(|entry| json::to_value(entry)["kind"] == "reply").count()
}

/// a reply taken back from the queue for a late waiter, then released: put back and delivered
#[rt::test]
async fn a_reply_taken_back_for_a_late_waiter_then_released_is_put_back() {
    let w = fresh().await;
    w.host.user_turn("req", "user-turn");
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    w.host.settle("tgt", "Taken back.");
    w.idle().await;
    // The requester is busy: the reply waits in its queue; a late waiter takes it back.
    assert_eq!(w.wait(&id, 60).await["outcome"], "replied");
    assert_eq!(queued_replies(&w), 0);
    w.release(&id).await;
    w.idle().await;
    assert_eq!(queued_replies(&w), 1, "queued again for the requester");
    w.host.settle("req", "user turn done");
    w.idle().await;
    assert_eq!(body_of(w.delivered().last().unwrap()), "Taken back.");
    w.stop().await;
}

// re-delivery after a release

/// the tombstone and the re-delivery are one write: a crash before the hand is delivered once by the restarted router
#[rt::test]
async fn the_tombstone_and_the_redelivery_are_one_write() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Survives a crash.").await;
    w.idle().await;
    // The queue refuses the hand (the process dies right after the release's write).
    w.hand_over.crashed.set(true);
    w.release(&id).await;
    let disk = w.reply_disk();
    let sub = disk["subscriptions"].as_array().unwrap().iter().find(|sub| sub["id"] == id).unwrap();
    assert_eq!(sub["released"], true);
    let deliveries: Vec<_> = disk["deliveries"].as_array().unwrap().iter().map(|d| (d["subscriptionId"].clone(), d["state"].clone())).collect();
    assert_eq!(deliveries, [(json!(id), json!("pending"))], "written with the tombstone");
    w.hand_over.crashed.set(false);
    w.stop().await;
    let again = w.restarted().await;
    again.idle().await;
    assert_eq!(body_of(&again.delivered()[0]), "Survives a crash.");
    again.release(&id).await;
    again.idle().await;
    assert_eq!(again.delivered().len(), 1, "exactly once");
    again.stop().await;
}

/// a reply that cannot be read again is recorded: a later wait says so truthfully, never willNotify
#[rt::test]
async fn a_reply_that_cannot_be_read_again_is_recorded() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Gone soon.").await;
    w.host.rewind_last("tgt");
    w.idle().await;
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    // Retried by the safety re-check, a bounded number of reads, before it is given up.
    assert_eq!(w.wait(&id, 60).await, notify("timeout"), "still being retried");
    for _ in 1..MAX_REDELIVERY_READS {
        w.router.recheck_now().await;
    }
    assert_eq!(w.subs()[0]["unreadable"], true);
    let later = w.wait(&id, 60).await;
    assert_eq!((&later["outcome"], &later["state"]), (&json!("replied"), &json!("failed")));
    contains(&later["error"], "no message will follow");
    w.idle().await;
    assert!(w.delivered().is_empty());
    w.stop().await;
}

/// Releases the waiter at the target's next snapshot read; with `first`, that read is answered only once the release was. The release's own
/// reads pass.
fn release_at_the_next_snapshot_read(w: &World, id: &str, first: bool) -> Rc<RefCell<Option<rt::Promise<(bool, String)>>>> {
    let landed: Rc<RefCell<Option<rt::Promise<(bool, String)>>>> = Rc::default();
    let (router, id, slot, started) = (Rc::downgrade(&w.router), id.to_owned(), landed.clone(), Cell::new(false));
    w.host.intercept.replace(Some(Rc::new(move |method, path, opts| {
        let snapshot = path == "/api/sessions/tgt/thread" && !opts.query.as_ref().is_some_and(|query| query.contains_key("after"));
        let mut held = None;
        if method == DaemonMethod::Get && snapshot && !started.replace(true) {
            let release = rt::spawn(released(router.upgrade().unwrap().release("tgt", &id, None)));
            slot.replace(Some(release.clone()));
            held = first.then_some(release);
        }
        Box::pin(async move {
            if let Some(release) = held {
                release.await;
            }
            None
        })
    })));
    landed
}

/// a waiter released while its take-back reads the reply never receives it: the reply stays a message
#[rt::test]
async fn a_waiter_released_while_its_take_back_reads_the_reply_never_receives_it() {
    let w = fresh().await;
    w.host.user_turn("req", "user-turn");
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    w.host.settle("tgt", "Not for a cancelled call.");
    w.idle().await;
    assert_eq!(queued_replies(&w), 1);
    // The take-back's thread read is where the cancel lands.
    let landed = release_at_the_next_snapshot_read(&w, &id, false);
    let answer = w.wait(&id, 60).await;
    let release = landed.take().expect("the release landed during the read");
    release.await;
    w.host.intercept.replace(None);
    assert_eq!(answer["outcome"], "notify", "a cancelled waiter gets nothing");
    w.host.settle("req", "user turn done");
    w.idle().await;
    assert_eq!(body_of(w.delivered().last().unwrap()), "Not for a cancelled call.");
    assert_eq!(w.delivered().len(), 1);
    w.stop().await;
}

/// a host re-sending the same call gets the reply again; the first call's lost result then delivers nothing — exactly one holder delivers
#[rt::test]
async fn a_host_resending_the_same_call_gets_the_reply_again() {
    let w = fresh().await;
    let call = request_with("wait", json!({ "idempotencyKey": "call-1" }));
    let id = taken(&w, call.clone(), "Once.").await;
    // The host restarts and re-sends the call: the same subscription answers it again.
    assert_eq!(w.subscribe("tgt", call).await.subscription_id, id);
    let second = w.wait(&id, 60).await;
    assert_eq!((&second["outcome"], &second["reply"]), (&json!("replied"), &json!("Once.")));
    // The first call's result never reached the provider: its release finds another holder.
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    w.idle().await;
    assert!(w.delivered().is_empty(), "the re-sent call holds the reply");
    // Had the re-sent call's result been lost too, the reply goes out once.
    w.release(&id).await;
    w.idle().await;
    assert_eq!(w.delivered().len(), 1);
    w.stop().await;
}

// re-delivery edges

/// a release that lands while a re-sent call's answer is read: that call answers notify, and one message goes out
#[rt::test]
async fn a_release_while_a_resent_calls_answer_is_read_makes_it_a_message() {
    let w = fresh().await;
    let call = request_with("wait", json!({ "idempotencyKey": "call-2" }));
    let id = taken(&w, call.clone(), "Raced again.").await;
    w.idle().await;
    // The re-sent call's wait reads the reply again; the first call's release lands during that read.
    let landed = release_at_the_next_snapshot_read(&w, &id, true);
    w.subscribe("tgt", call).await;
    let answer = w.wait(&id, 60).await;
    assert!(landed.take().is_some(), "the release landed during the read");
    w.host.intercept.replace(None);
    assert_eq!(answer, notify("timeout"));
    w.idle().await;
    assert_eq!(w.delivered().len(), 1, "the reply is a message, once");
    w.stop().await;
}

/// a transient read failure is retried by the safety re-check, and the reply is then delivered once
#[rt::test]
async fn a_transient_read_failure_is_retried_by_the_safety_recheck() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Read on the retry.").await;
    w.idle().await;
    w.host.intercept.replace(Some(Rc::new(|method, path, _| {
        let answer = (method == DaemonMethod::Get && path == "/api/sessions/tgt/thread").then(unavailable);
        Box::pin(async move { answer })
    })));
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    w.idle().await;
    assert!(w.delivered().is_empty());
    assert_eq!(w.subs()[0].get("unreadable"), None, "not given up after one failed read");
    w.host.intercept.replace(None);
    w.router.recheck_now().await;
    w.idle().await;
    assert_eq!(body_of(&w.delivered()[0]), "Read on the retry.");
    w.router.recheck_now().await;
    w.idle().await;
    assert_eq!(w.delivered().len(), 1);
    w.stop().await;
}

/// after a daemon restart the old holder's call is gone: a re-sent call's lost result still delivers exactly once
#[rt::test]
async fn after_a_restart_a_resent_calls_lost_result_still_delivers_exactly_once() {
    let w = fresh().await;
    let call = request_with("wait", json!({ "idempotencyKey": "call-3" }));
    let id = taken(&w, call.clone(), "After the restart.").await;
    w.idle().await;
    // The daemon restarts: the first call died with it, and its release never comes.
    w.stop().await;
    let again = w.restarted().await;
    let sub = &again.subs()[0];
    assert_eq!((&sub["handOuts"], &sub["lostHandOuts"]), (&json!(0), &json!(0)), "holders are counted afresh");
    again.subscribe("tgt", call).await;
    let answer = again.wait(&id, 60).await;
    assert_eq!((&answer["outcome"], &answer["reply"]), (&json!("replied"), &json!("After the restart.")));
    // The re-sent call's result is lost too: its release delivers the reply as a message, once.
    assert!(again.release(&id).await.0);
    again.idle().await;
    assert_eq!(again.delivered().len(), 1);
    again.release(&id).await;
    again.idle().await;
    assert_eq!(again.delivered().len(), 1);
    again.stop().await;
}

// re-delivery reads and closed targets

/// a look skipped while the history lookup backs off is no failed read: only lookups that ran count toward giving up
#[rt::test]
async fn a_look_skipped_while_the_history_lookup_backs_off_is_no_failed_read() {
    let now = Rc::new(Cell::new(ms("2026-10-15T00:00:00.000Z")));
    let w = world(WorldOptions { now: Some(now.clone()), ..Default::default() }).await;
    let id = taken(&w, request("wait"), "Below the window.").await;
    w.idle().await;
    // The bound turn leaves the retained window, and the history index never reaches it.
    w.host.archive("tgt", 1);
    w.host.endless_history();
    let sub = || w.subs().remove(0);
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    assert_eq!(sub()["rereads"], 1, "the first lookup ran and failed");
    let history_reads = w.host.history_reads();
    for _ in 0..MAX_REDELIVERY_READS + 2 {
        w.router.recheck_now().await;
    }
    assert_eq!(w.host.history_reads(), history_reads, "backing off: no lookup ran");
    assert_eq!(sub()["rereads"], 1, "so none was counted");
    assert_eq!(sub().get("unreadable"), None, "and the reply is not given up");
    // Each time the back-off has passed, a lookup runs and counts; given up after the last one.
    for read in 2..=MAX_REDELIVERY_READS {
        now.set(now.get() + HISTORY_RETRY_MAX_MS);
        w.router.recheck_now().await;
        assert_eq!(sub()["rereads"], read);
    }
    assert!(w.host.history_reads() > history_reads);
    assert_eq!(sub()["unreadable"], true);
    w.idle().await;
    assert!(w.delivered().is_empty());
    w.stop().await;
}

/// a target closed after its reply was taken: a re-sent call and the re-delivery still carry the reply text
#[rt::test]
async fn a_target_closed_after_its_reply_was_taken_still_carries_the_reply_text() {
    let w = fresh().await;
    let id = taken(&w, request_with("wait", json!({ "idempotencyKey": "call-c" })), "Still yours.").await;
    w.idle().await;
    w.host.close("tgt");
    w.idle().await;
    // A second wait on the taken reply (a re-sent call) is answered with the reply again, not "closed".
    let again = w.wait(&id, 60).await;
    assert!(again["outcome"] == "replied" && again["reply"] == "Still yours.", "{again}");
    // Both calls' results were lost: the reply goes out once, as the reply.
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    assert_eq!(w.release(&id).await, (true, "done".to_owned()));
    w.idle().await;
    let deliveries = w.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0]["outcome"], "reply");
    assert_eq!(body_of(&deliveries[0]), "Still yours.");
    assert_eq!(w.delivered().len(), 1);
    w.stop().await;
}

/// a target closed after replying whose reply can no longer be read: the notice says it replied, never 'closed before replying'
#[rt::test]
async fn a_target_closed_after_replying_is_never_said_closed_before_replying() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Lost with the process.").await;
    w.idle().await;
    // A restart forgets the reply it handed out; the target is closed meanwhile.
    w.stop().await;
    w.host.sessions.borrow_mut().shift_remove("tgt");
    let again = w.restarted().await;
    assert!(again.release(&id).await.0);
    again.idle().await;
    let delivery = &again.deliveries()[0];
    assert_eq!(delivery["outcome"], "closed");
    let body = body_of(delivery);
    assert_eq!(body, notice(ReplyNoticeKind::ClosedAfterReply, None));
    assert!(!body.contains("closed before replying"), "{body}");
    assert_eq!(again.delivered().len(), 1);
    again.stop().await;
}

// deferred releases and closed-after-reply answers

/// a release that lands while the history lookup backs off is saved: after a restart the reply is re-delivered exactly once
#[rt::test]
async fn a_release_that_lands_while_the_history_lookup_backs_off_is_saved() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Survives the back-off.").await;
    w.idle().await;
    // The turn leaves the window and the index never reaches it: a second wait's lookup is inconclusive and starts the back-off (it hands nothing
    // out).
    w.host.archive("tgt", 1);
    w.host.endless_history();
    let second = w.wait(&id, 60).await;
    assert!(second["outcome"] == "replied" && second["state"] == "failed", "{second}");
    let history_reads = w.host.history_reads();
    // The call's result was lost: the release lands while the lookup backs off (no read runs).
    assert_eq!(w.release(&id).await, (false, "done".to_owned()));
    assert_eq!(w.host.history_reads(), history_reads, "no lookup ran");
    w.idle().await;
    let disk = w.reply_disk();
    let saved = disk["subscriptions"].as_array().unwrap().iter().find(|sub| sub["id"] == id).unwrap();
    assert_eq!(saved["released"], true, "the tombstone is on disk");
    assert_eq!(saved["lostHandOuts"], 1);
    assert_eq!(saved.get("rereads"), None, "and no read was counted");
    // The daemon restarts; the index is whole again.
    w.stop().await;
    w.host.finite_history();
    let again = w.restarted().await;
    again.idle().await;
    assert_eq!(body_of(&again.delivered()[0]), "Survives the back-off.");
    again.router.recheck_now().await;
    again.release(&id).await;
    again.idle().await;
    assert_eq!(again.delivered().len(), 1, "exactly once");
    again.stop().await;
}

/// a wait on a taken reply whose target closed and whose reply is gone: a truthful failed answer, never a hand-out
#[rt::test]
async fn a_wait_on_a_taken_reply_that_is_gone_is_a_truthful_failed_answer() {
    let w = fresh().await;
    let id = taken(&w, request("wait"), "Gone with the restart.").await;
    w.idle().await;
    w.stop().await;
    w.host.sessions.borrow_mut().shift_remove("tgt");
    let again = w.restarted().await;
    let error = notice(ReplyNoticeKind::ClosedAfterReply, None);
    assert_eq!(again.wait(&id, 60).await, json!({ "outcome": "replied", "turnId": "turn-1", "state": "failed", "error": error }));
    assert_eq!(again.subs()[0]["handOuts"], 0, "nobody holds the reply: not a hand-out");
    // So the call's release is the last holder gone: the requester hears it once, as the notice.
    assert!(again.release(&id).await.0);
    again.idle().await;
    assert_eq!(again.deliveries()[0]["outcome"], "closed");
    assert_eq!(again.delivered().len(), 1);
    again.stop().await;
}

// head-only re-checks

/// a re-check with every message still queued reads nothing
#[rt::test]
async fn a_recheck_with_every_message_still_queued_reads_nothing() {
    let w = fresh().await;
    w.host.user_turn("tgt", "user-turn");
    w.host.open_question("tgt", "q", "Proceed?");
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    assert_eq!(w.subs()[0].get("posted"), None, "queued behind the open question");
    let (heads, snapshots) = (w.host.head_reads("tgt"), w.host.snapshot_reads("tgt"));
    w.host.ask("tgt");
    w.idle().await;
    // One head read: the delivery queue's own idle check of the target. The router reads nothing.
    assert_eq!(w.host.head_reads("tgt"), heads + 1);
    assert_eq!(w.host.snapshot_reads("tgt"), snapshots);
    w.stop().await;
}

/// while the bound turn runs, the router's re-check and a wait's attach read the target's head, never its snapshot
#[rt::test]
async fn while_the_bound_turn_runs_only_the_targets_head_is_read() {
    let w = fresh().await;
    let id = w.subscribe("tgt", request("wait")).await.subscription_id;
    let waiting = w.waiting(&id, 60);
    w.idle().await;
    let (heads, snapshots) = (w.host.head_reads("tgt"), w.host.snapshot_reads("tgt"));
    // The summary moves (a question opens): the router looks, and the head alone decides.
    w.host.ask("tgt");
    assert_eq!(answered(waiting).await, notify("needs-input"));
    w.idle().await;
    assert!(w.host.head_reads("tgt") > heads, "the head was read");
    assert_eq!(w.host.snapshot_reads("tgt"), snapshots, "no snapshot while the bound turn runs");
    // Once the turn settles, its reply is read whole from the snapshot and delivered once.
    w.host.thread("tgt", |t| t.asking = false);
    w.host.settle("tgt", "Answered.");
    w.idle().await;
    assert_eq!(w.deliveries().len(), 1);
    assert!(w.host.snapshot_reads("tgt") > snapshots);
    w.stop().await;
}

// attention: a delegated child's question wakes its parent

fn delegate_of(parent: &str) -> Value {
    json!({ "lineage": { "parentThreadId": parent, "relation": "delegate", "createdAt": "t", "agentCreated": true } })
}
/// `tgt` is a task `req` delegated (lineage `delegate`), sent with reply "notify".
async fn delegated(hop: i64) -> World {
    let w = fresh().await;
    w.host.set_session("tgt", delegate_of("req"));
    w.subscribe("tgt", request_with("notify", json!({ "origin": "delegated", "causedBy": exchange(hop) }))).await;
    w.idle().await;
    assert_eq!(w.host.posts_to("tgt").len(), 1, "the task is running");
    w
}
fn notices(host: &Host) -> Vec<Value> {
    let is_notice = |post: &Value| parse_thread_message(post["input"].as_str().unwrap()).is_some_and(|parsed| parsed.origin == ThreadMessageOrigin::Attention);
    host.posts_to("req").into_iter().filter(is_notice).collect()
}

/// delivers one short notice naming the child, quoting the question and saying how to answer — once per request id
#[rt::test]
async fn attention_one_short_notice_per_request_id() {
    let w = delegated(1).await;
    w.host.open_question("tgt", "q-7", "Which database should the cache use?");
    w.idle().await;
    let sent = notices(&w.host);
    assert_eq!(sent.len(), 1);
    let parsed = parse_thread_message(sent[0]["input"].as_str().unwrap()).unwrap();
    assert_eq!(parsed.from_title, "Codex review");
    assert_eq!(parsed.from_session_id.as_deref(), Some("tgt"));
    for part in [
        "\"Codex review\" is blocked: it asked its user \"Which database should the cache use?\"",
        "respond_to_request {sessionId: \"tgt\", requestId: \"q-7\"",
        "ask your user",
    ] {
        assert!(parsed.body.contains(part), "{}", parsed.body);
    }
    assert_eq!(sent[0]["context"][0]["kind"], THREAD_MESSAGE_CONTEXT_KIND);
    assert_eq!(sent[0]["causedBy"], json!({ "threadId": "tgt", "exchangeId": "ex-1", "hop": 2 }), "the hop after the child's turn");
    assert_eq!(sent[0]["ifIdle"], true, "a turn of its own, never a steer");

    // The same request announced again (another poll, a re-check): nothing more.
    w.host.announce("tgt", "q-7");
    w.router.recheck_now().await;
    w.idle().await;
    assert_eq!(notices(&w.host).len(), 1);

    // The user answers; a new question is a new notice. (The parent finishes the turn the first notice started, as it would.)
    w.host.settle("req", "Asked my user.");
    w.host.answer_question("tgt", "q-7");
    w.host.open_question("tgt", "q-8", "May I drop the old table?");
    w.idle().await;
    assert_eq!(notices(&w.host).len(), 2);
    let body = body_of(&notices(&w.host)[1]);
    assert!(body.contains("May I drop the old table?"), "{body}");
    w.stop().await;
}

/// queues the notice while the parent is mid-turn (never lost, never steered), and takes it back if the user answers first
#[rt::test]
async fn attention_queues_the_notice_while_the_parent_is_mid_turn() {
    let w = delegated(1).await;
    w.host.user_turn("req", "parent-turn");
    w.host.open_question("tgt", "q-1", "Proceed?");
    w.idle().await;
    assert_eq!(notices(&w.host).len(), 0, "not steered into the running turn");
    let pending: Vec<Value> = w.queue.pending().iter().map(json::to_value).collect();
    assert_eq!(pending.len(), 1);
    assert_eq!((&pending[0]["kind"], &pending[0]["parentSessionId"], &pending[0]["childSessionId"]), (&json!("reply"), &json!("req"), &json!("tgt")));
    w.host.settle("req", "done");
    w.idle().await;
    assert_eq!(notices(&w.host).len(), 1, "delivered at the parent's next idle point");

    // Busy again; a question the user answers before the parent is free never wakes it.
    w.host.settle("req", "ok");
    w.host.user_turn("req", "parent-turn-2");
    w.host.open_question("tgt", "q-2", "And this?");
    w.idle().await;
    assert_eq!(w.queue.pending().len(), 1);
    w.host.answer_question("tgt", "q-2");
    w.idle().await;
    assert_eq!(w.queue.pending().len(), 0, "taken back from the queue");
    w.host.settle("req", "ok");
    w.idle().await;
    assert_eq!(notices(&w.host).len(), 1, "the answered question's notice never posted");
    w.stop().await;
}

/// survives a restart through the outbox: a queued notice is delivered once, and an announced request is not noticed twice
#[rt::test]
async fn attention_survives_a_restart_through_the_outbox() {
    let w = delegated(1).await;
    w.host.user_turn("req", "parent-turn");
    w.host.open_question("tgt", "q-1", "Proceed?");
    w.idle().await;
    w.stop().await;
    let disk = w.reply_disk();
    let kept = disk["attentionNotices"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((&kept[0]["requestId"], &kept[0]["state"]), (&json!("q-1"), &json!("queued")));

    let again = w.restarted().await;
    // A restarted summary service announces every open request afresh.
    w.host.announce("tgt", "q-1");
    again.idle().await;
    w.host.settle("req", "done");
    again.idle().await;
    w.host.settle("req", "notice read");
    again.idle().await;
    assert_eq!(notices(&w.host).len(), 1, "no duplicate queued behind the notice's own turn");
    again.stop().await;
}

/// re-hands a notice whose queue write never landed (a crash between the two writes), under the same id
#[rt::test]
async fn attention_rehands_a_notice_whose_queue_write_never_landed() {
    let w = delegated(1).await;
    w.host.user_turn("req", "parent-turn");
    w.host.open_question("tgt", "q-1", "Proceed?");
    w.idle().await;
    w.stop().await;
    // The delivery queue lost its entry; the reply outbox still says `queued`.
    let mut merge = json::parse(&sync::read_file_to_string(&w.merge_file).unwrap()).unwrap();
    let merge_id = merge["entries"][0]["mergeId"].clone();
    merge["entries"] = json!([]);
    sync::write_file(&w.merge_file, json::stringify(&merge)).unwrap();
    let again = w.restarted().await;
    again.idle().await;
    let handed: Vec<_> = again.queue.pending().iter().map(|entry| json!(entry.merge_id)).collect();
    assert_eq!(handed, [merge_id], "handed to the queue again");
    w.host.settle("req", "done");
    again.idle().await;
    assert_eq!(notices(&w.host).len(), 1);
    again.stop().await;
}

/// respects the exchange-hop cap: past it the notice says so and causes nothing further
#[rt::test]
async fn attention_respects_the_exchange_hop_cap() {
    let w = delegated(8).await;
    w.host.open_question("tgt", "q-1", "Proceed?");
    w.idle().await;
    let sent = notices(&w.host);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["causedBy"], json!({ "threadId": "tgt", "exchangeId": "ex-1", "hop": 9 }));
    let body = body_of(&sent[0]);
    assert!(body.contains("reached its limit of 8 agent-caused turns"), "{body}");
    w.stop().await;
}

/// wakes nobody for a chat that is no delegated task
#[rt::test]
async fn attention_wakes_nobody_for_a_chat_that_is_no_delegated_task() {
    let w = fresh().await;
    w.subscribe("tgt", request("notify")).await;
    w.idle().await;
    w.host.open_question("tgt", "q-1", "Proceed?");
    w.idle().await;
    assert_eq!(notices(&w.host).len(), 0);
    w.stop().await;
}

// a stopped chat is not woken by the delegates its stop interrupted

/// `req` delegated a task to `tgt` (`reply: "notify"`, as `create_session {delegate: true}`), now running; the cascade is wired as the daemon wires it.
struct Stoppable {
    w: World,
    cascade: Rc<DelegateStopCascade>,
    subscription_id: String,
}
impl Deref for Stoppable {
    type Target = World;
    fn deref(&self) -> &World {
        &self.w
    }
}
async fn stoppable_with(reply: &str) -> Stoppable {
    let w = fresh().await;
    w.host.set_session("tgt", delegate_of("req"));
    let cascade = DelegateStopCascade::new(DelegateStopCascadeOptions::new(w.host.clone()));
    cascade.attach_api(w.host.api());
    cascade.set_listener(w.router.clone());
    let subscription_id = w.subscribe("tgt", request_with(reply, json!({ "origin": "delegated" }))).await.subscription_id;
    w.idle().await;
    assert_eq!(w.host.posts_to("tgt").len(), 1, "the task is running");
    // Its summary says so (the cascade interrupts only unfinished chats).
    w.host.touch("tgt");
    Stoppable { w, cascade, subscription_id }
}
async fn stoppable() -> Stoppable {
    stoppable_with("notify").await
}
impl Stoppable {
    fn accepted(&self, command_id: &str) {
        self.cascade.command_accepted("req", DelegateStopCommand::Interrupt, &json!({ "commandId": command_id }));
    }
    async fn stop_with(&self, command: DelegateStopCommand) {
        self.cascade.command_accepted("req", command, &json!({ "commandId": "stop-req" }));
        self.settled().await;
    }
    /// The user stops `req`.
    async fn stop_req(&self) {
        self.stop_with(DelegateStopCommand::Interrupt).await;
    }
    async fn settled(&self) {
        self.cascade.when_idle().await;
        self.idle().await;
    }
    fn own_sub(&self) -> Value {
        self.sub(&self.subscription_id)
    }
    /// `req`'s own wait on its delegate, as its agent calls it.
    fn wait_as_req(&self, timeout_seconds: i64) -> rt::Promise<Result<orq_api_agent_chat_13::api_pkg::agent_chat::ReplyWaitResponse>> {
        let options = ReplyWaitOptions { principal: Some(agent("req")), signal: None };
        self.router.wait("tgt", &self.subscription_id, &json!({ "timeoutSeconds": timeout_seconds }), options)
    }
    /// The stop of `req` lands at the moment the next hand-off reads whether it is idle, just before it posts.
    fn stop_at_the_next_head_read(&self) -> Rc<Cell<bool>> {
        let (stopped, cascade) = (Rc::new(Cell::new(false)), Rc::downgrade(&self.cascade));
        let landed = stopped.clone();
        self.host.on_before_head_read(move |id| {
            if id != "req" || stopped.replace(true) {
                return;
            }
            let cascade = cascade.upgrade().unwrap();
            cascade.command_accepted("req", DelegateStopCommand::Interrupt, &json!({ "commandId": "stop-mid" }));
        });
        landed
    }
}

/// an idle parent stopped by the user gets no 'interrupted before it replied' turn
#[rt::test]
async fn an_idle_parent_stopped_by_the_user_gets_no_interrupted_turn() {
    let w = stoppable().await;
    w.stop_req().await;
    assert_eq!(w.host.interrupts_of("tgt"), 1, "the delegate was interrupted");
    assert_eq!(w.host.thread("tgt", |t| t.turns.last().unwrap()["state"].clone()), "interrupted");
    assert!(w.delivered().is_empty(), "no turn on the chat the user stopped");
    assert_eq!((&w.own_sub()["state"], &w.own_sub()["ended"]), (&json!("done"), &json!("stopped")));
    assert!(w.deliveries().is_empty());
    // Persisted: a restart delivers nothing either.
    let again = w.restarted().await;
    again.idle().await;
    assert!(w.delivered().is_empty());
    again.stop().await;
    w.w.stop().await;
}

/// a session/stop does the same
#[rt::test]
async fn a_session_stop_does_the_same() {
    let w = stoppable().await;
    w.stop_with(DelegateStopCommand::SessionStop).await;
    assert_eq!(w.host.interrupts_of("tgt"), 1);
    assert!(w.delivered().is_empty());
    w.w.stop().await;
}

/// a parent waiting in wait_for_session returns at once, told the task stopped with it, and is not woken after
#[rt::test]
async fn a_parent_waiting_returns_at_once_told_the_task_stopped_with_it() {
    let w = stoppable_with("wait").await;
    let waiting = w.wait_as_req(60);
    w.router.when_idle().await;
    w.stop_req().await;
    let answer = answered(waiting).await;
    assert_eq!(answer["outcome"], "replied");
    contains(&answer["error"], "You were stopped while waiting for \"Codex review\"");
    assert!(w.delivered().is_empty());
    // A later wait on it says the same, truthfully.
    assert_eq!(answered(w.wait_as_req(1)).await["state"], "interrupted");
    w.w.stop().await;
}

/// a delegate the user stops directly, its parent left alone, still reports back
#[rt::test]
async fn a_delegate_the_user_stops_directly_still_reports_back() {
    let w = stoppable().await;
    // The user's own Stop on the child: no cause, no cascade above it.
    w.host.post("/api/sessions/tgt/interrupt", json!({ "commandId": "user-stop" })).await;
    w.idle().await;
    let sent = w.delivered();
    assert_eq!(sent.len(), 1);
    contains(&sent[0]["input"], "interrupted");
    w.w.stop().await;
}

/// deliveries already waiting when the Stop lands are not posted: a notice is dropped, a reply is held for the user
#[rt::test]
async fn deliveries_already_waiting_when_the_stop_lands_are_not_posted() {
    let w = stoppable().await;
    // A second delegate, finished: its reply waits while the parent works.
    w.host.set_session("tgt2", delegate_of("req"));
    w.subscribe("tgt2", request_with("notify", json!({ "origin": "delegated", "causedBy": exchange_of(1, "ex-2") }))).await;
    w.idle().await;
    w.host.user_turn("req", "parent-turn");
    w.host.touch("req");
    w.host.settle("tgt2", "The cache uses Redis.");
    // The first delegate is stopped by its own user meanwhile: an "interrupted" notice waits too.
    w.host.post("/api/sessions/tgt/interrupt", json!({ "commandId": "user-stop" })).await;
    w.idle().await;
    assert_eq!(w.pending_for("req").len(), 2, "both wait for the busy parent");
    // The user stops the parent: its turn settles, and it goes idle.
    w.stop_req().await;
    w.host.settle_as("req", None, "interrupted", None);
    w.idle().await;
    assert!(w.delivered().is_empty(), "nothing wakes the stopped parent");
    let pending = w.pending_for("req");
    assert_eq!(pending.len(), 1, "the notice is gone, the reply is kept");
    assert_eq!(pending[0]["childSessionId"], "tgt2");
    assert_eq!(pending[0]["state"], "failed");
    assert_eq!(pending[0]["error"], HELD_AFTER_STOP_TEXT);
    let dropped = w.deliveries().into_iter().find(|delivery| delivery["fromThreadId"] == "tgt").unwrap();
    assert_eq!((&dropped["state"], &dropped["stopped"]), (&json!("dropped"), &json!(true)));
    // A later turn of the parent's own does not release it either; Deliver now does.
    w.host.user_turn("req", "later-turn");
    w.host.settle("req", "ok");
    w.idle().await;
    assert!(w.delivered().is_empty());
    w.deliver_now("req", pending[0]["mergeId"].as_str().unwrap()).await;
    w.idle().await;
    contains(&w.delivered()[0]["input"], "The cache uses Redis.");
    w.w.stop().await;
}

/// a message still queued for the delegate is taken back, so the stop sticks below too
#[rt::test]
async fn a_message_still_queued_for_the_delegate_is_taken_back() {
    let w = stoppable().await;
    w.host.settle("tgt", "first done");
    w.idle().await;
    w.host.user_turn("tgt", "own-turn");
    w.host.touch("tgt");
    let next = w.subscribe("tgt", request_with("notify", json!({ "origin": "delegated", "causedBy": exchange_of(3, "ex-3") }))).await;
    w.idle().await;
    assert_eq!(w.pending_for("tgt").len(), 1, "queued behind the child's own turn");
    let before = w.delivered().len();
    w.stop_req().await;
    assert!(w.pending_for("tgt").is_empty(), "never runs");
    assert_eq!(w.sub(&next.subscription_id)["ended"], "stopped");
    assert_eq!(w.host.posts_to("tgt").len(), 1, "the child got no new turn");
    assert_eq!(w.delivered().len(), before);
    w.w.stop().await;
}

/// the stop runs down the whole tree: a grandchild's notice wakes neither chat
#[rt::test]
async fn the_stop_runs_down_the_whole_tree() {
    let w = stoppable().await;
    w.host.set_session("g", delegate_of("tgt"));
    let caused_by = json!({ "threadId": "tgt", "exchangeId": "ex-g", "hop": 2 });
    w.subscribe("g", request_with("notify", json!({ "origin": "delegated", "causedBy": caused_by, "fromThreadId": "tgt" }))).await;
    w.idle().await;
    assert_eq!(w.host.posts_to("g").len(), 1);
    w.host.touch("g");
    w.stop_req().await;
    assert_eq!(w.host.interrupts_of("g"), 1);
    assert_eq!(w.host.posts_to("tgt").len(), 1, "the child got no notice turn");
    assert!(w.delivered().is_empty());
    w.w.stop().await;
}

/// a reply being handed over when the Stop lands is held, never posted (the hand-off race)
#[rt::test]
async fn a_reply_being_handed_over_when_the_stop_lands_is_held() {
    let w = stoppable().await;
    let stopped = w.stop_at_the_next_head_read();
    w.host.settle("tgt", "The fix is in.");
    w.settled().await;
    assert!(stopped.get(), "the stop landed mid-hand-off");
    assert!(w.delivered().is_empty(), "the stopped parent is not woken");
    let pending = w.pending_for("req");
    assert_eq!(pending.len(), 1);
    assert_eq!((&pending[0]["state"], &pending[0]["held"]), (&json!("failed"), &json!(true)));
    let delivery = &w.deliveries()[0];
    assert_eq!((&delivery["state"], &delivery["held"]), (&json!("queued"), &json!(true)));
    w.w.stop().await;
}

/// an attention notice being handed over when the Stop lands is dropped, never posted
#[rt::test]
async fn an_attention_notice_being_handed_over_when_the_stop_lands_is_dropped() {
    let w = stoppable().await;
    let stopped = w.stop_at_the_next_head_read();
    w.host.open_question("tgt", "q-1", "Proceed?");
    w.settled().await;
    assert!(stopped.get());
    assert!(w.delivered().is_empty());
    assert!(w.pending_for("req").is_empty(), "taken off the queue");
    w.w.stop().await;
}

/// a delegate that finished just before the Stop keeps its reply: held for the user, never lost
#[rt::test]
async fn a_delegate_that_finished_just_before_the_stop_keeps_its_reply() {
    let w = stoppable().await;
    // It completed; the router has not claimed the reply yet when the stop lands.
    w.host.settle("tgt", "All 42 tests pass.");
    w.accepted("stop-after");
    w.settled().await;
    assert!(w.host.interrupts.borrow().is_empty(), "a finished delegate is not interrupted");
    assert!(w.delivered().is_empty(), "the stopped parent is not woken");
    let pending = w.pending_for("req");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["held"], true);
    contains(&pending[0]["preview"], "All 42 tests pass.");
    assert_ne!(w.own_sub()["ended"], "stopped", "it replied: never said stopped");
    w.deliver_now("req", pending[0]["mergeId"].as_str().unwrap()).await;
    w.idle().await;
    contains(&w.delivered()[0]["input"], "All 42 tests pass.");
    w.w.stop().await;
}

/// after a stop, a wait on a reply still to come says it will be held for the user, never that it comes as a message
#[rt::test]
async fn after_a_stop_a_wait_on_a_reply_still_to_come_says_it_will_be_held() {
    let w = stoppable().await;
    // A finished delegate's turn is not interrupted: its subscription stays open, held.
    w.host.thread("tgt", |t| t.turns.last_mut().unwrap()["state"] = json!("pending"));
    let mut tab = delegate_of("req");
    tab["hasPendingUserInput"] = json!(false);
    tab["chatSessionStatus"] = json!("ready");
    w.host.sessions.borrow_mut().insert("tgt".to_owned(), summary("tgt", tab));
    w.accepted("stop-1");
    w.settled().await;
    assert_eq!(w.own_sub()["state"], "notify");
    let answer = answered(w.wait_as_req(5)).await;
    assert_eq!(answer["outcome"], "replied");
    assert_eq!(answer["state"], "failed");
    contains(&answer["error"], "not delivered as a message: when it comes, it is held for the user to deliver or discard");
    assert_eq!(answer.get("willNotify"), None);
    w.w.stop().await;
}

/// while a stop is on its way to the host, replies to that chat wait; a refused stop lets them go
#[rt::test]
async fn while_a_stop_is_on_its_way_replies_to_that_chat_wait() {
    let w = stoppable().await;
    let done = w.cascade.command_requested("req", DelegateStopCommand::Interrupt, &json!({ "commandId": "stop-pending" }));
    w.host.settle("tgt", "Finished.");
    w.idle().await;
    assert!(w.delivered().is_empty(), "not posted while the stop is in flight");
    assert_eq!(w.pending_for("req").len(), 1);
    // The host refused the stop: nothing was marked, so the reply goes out.
    done();
    w.idle().await;
    assert_eq!(w.delivered().len(), 1);
    w.w.stop().await;
}

/// a stop the host takes in that window marks the reply before it can be posted
#[rt::test]
async fn a_stop_the_host_takes_in_that_window_marks_the_reply_first() {
    let w = stoppable().await;
    let done = w.cascade.command_requested("req", DelegateStopCommand::Interrupt, &json!({ "commandId": "stop-1" }));
    w.host.settle("tgt", "Finished.");
    w.idle().await;
    w.accepted("stop-1");
    done();
    w.settled().await;
    assert!(w.delivered().is_empty());
    assert_eq!(w.pending_for("req")[0]["held"], true);
    w.w.stop().await;
}

/// `req`'s wait takes its delegate's end `end` (attached, or `late`: back from the busy parent's queue), `req` is stopped, and the stopped
/// call is released.
async fn taken_then_stopped(late: bool, end: impl Fn(&Host)) -> Stoppable {
    let w = stoppable_with("wait").await;
    if late {
        w.host.user_turn("req", "user-turn");
        end(&w.host);
        w.idle().await;
    }
    let waiting = w.waiting(&w.subscription_id, 60);
    w.router.when_idle().await;
    if !late {
        end(&w.host);
    }
    assert_eq!(answered(waiting).await["outcome"], "replied");
    w.idle().await;
    if late {
        w.host.settle_as("req", None, "interrupted", None);
    }
    w.stop_req().await;
    w.release(&w.subscription_id).await;
    w.idle().await;
    assert!(w.delivered().is_empty(), "the stopped parent is not woken");
    w
}

/// a reply a wait had already taken when the Stop landed is held once that call is released, never posted
#[rt::test]
async fn a_reply_a_wait_had_already_taken_when_the_stop_landed_is_held() {
    for late in [false, true] {
        let w = taken_then_stopped(late, |host| {
            host.settle("tgt", "The fix is in.");
        })
        .await;
        let pending = w.pending_for("req");
        assert_eq!(pending.len(), 1);
        assert_eq!((&pending[0]["state"], &pending[0]["held"]), (&json!("failed"), &json!(true)));
        contains(&pending[0]["preview"], "The fix is in.");
        let again = answered(w.wait_as_req(5)).await;
        assert_eq!(again["state"], "failed", "no message is promised for a held reply");
        contains(&again["error"], "held for the user to deliver or discard");
        w.w.stop().await;
    }
}

/// a failed turn a wait had already heard of when the Stop landed says nothing more once that call is released
#[rt::test]
async fn a_failed_turn_a_wait_had_already_heard_of_says_nothing_more() {
    for late in [false, true] {
        let w = taken_then_stopped(late, |host| {
            host.settle_as("tgt", None, "failed", Some("boom"));
        })
        .await;
        assert!(w.pending_for("req").is_empty());
        assert_eq!(w.own_sub()["ended"], "stopped");
        w.w.stop().await;
    }
}

/// without the stop's own record, the cascade's row on the interrupted turn still keeps the parent asleep
#[rt::test]
async fn without_the_stops_own_record_the_cascades_row_keeps_the_parent_asleep() {
    let w = stoppable().await;
    // The cascade's interrupt lands, but the router never heard the stop (its write was lost).
    let cause = json!({ "kind": "parent-stopped", "parentSessionId": "req", "parentTitle": "Implement auth", "action": "interrupted" });
    w.host.post("/api/sessions/tgt/interrupt", json!({ "commandId": "cascade", "cause": cause })).await;
    w.idle().await;
    assert!(w.delivered().is_empty());
    assert_eq!(w.own_sub()["ended"], "stopped");
    w.w.stop().await;
}
