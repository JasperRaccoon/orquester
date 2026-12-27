//! Port of apps/daemon/src/agent-chat/secret-requests.test.ts
//!
//! The daemon's `request_secret` cards (design 2026-10-14 §5 "Secrets"): the wait and its endings, and the answer routes: the value
//! goes to the waiting call and to no response, bus event or log line.
use super::*;
use fastify::{FastifyOptions, Inject, LogStream, LoggerOptions};
use rt::abort::AbortController;
use rt::json::stringify;
use serde_json::json;

const VALUE: &str = "hunter2-but-longer-0815";
const ID: &str = "t1";

fn input() -> SessionSecretRequestInput {
    SessionSecretRequestInput { name: "API_KEY".into(), prompt: "Paste your API key.".into(), purpose: Some("Call the API".into()) }
}
fn provide(value: impl Into<String>) -> SecretAnswer {
    SecretAnswer::Provide { value: value.into() }
}
fn provided(value: &str) -> SessionSecretRequestResult {
    SessionSecretRequestResult::Provided { value: value.into() }
}

struct Harness {
    registry: Rc<SecretRequestRegistry>,
    events: Rc<RefCell<Vec<AgentChatSecretRequestEventPayload>>>,
    waiters: Rc<RefCell<Vec<Deferred<AgentChatSecretRequestEventPayload>>>>,
}
impl Harness {
    /// The next published event: the open of a request just made.
    fn next(&self) -> Promise<AgentChatSecretRequestEventPayload> {
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push(waiter.clone());
        waiter.promise()
    }
    fn last(&self) -> AgentChatSecretRequestEventPayload {
        self.events.borrow().last().cloned().unwrap()
    }
    /// `[open, outcome]` of every event.
    fn trail(&self) -> Vec<(bool, Option<&'static str>)> {
        self.events.borrow().iter().map(|event| (event.open, event.outcome.map(|outcome| outcome.as_str()))).collect()
    }
    fn ask(&self, signal: AbortSignal, delivered: Option<Promise<bool>>) -> Promise<SessionSecretRequestResult> {
        self.registry.request(ID, input(), signal, delivered)
    }
}
fn registry() -> Harness {
    let events: Rc<RefCell<Vec<_>>> = Rc::default();
    let waiters: Rc<RefCell<Vec<Deferred<AgentChatSecretRequestEventPayload>>>> = Rc::default();
    let registry = {
        let (events, waiters) = (events.clone(), waiters.clone());
        SecretRequestRegistry::new(SecretRequestRegistryOptions::new(move |payload: AgentChatSecretRequestEventPayload| {
            events.borrow_mut().push(payload.clone());
            for waiter in waiters.take() {
                waiter.resolve(payload.clone());
            }
        }))
    };
    Harness { registry, events, waiters }
}

// the wait

#[rt::test]
async fn hands_the_value_to_the_waiting_call_once_and_publishes_only_the_request() {
    rt::time::mock_now(rt::date::parse_ms("2026-10-14T10:00:00.000Z").unwrap());
    let h = registry();
    let opened = h.next();
    let answer = h.ask(AbortSignal::never(), None);
    let request = opened.await.request;
    assert_eq!(h.registry.list(ID), [request.clone()]);
    assert_eq!(h.registry.list("other"), []);
    assert_eq!(h.registry.answer(ID, &request.request_id, provide(VALUE)).await, Some(SecretAnswerOutcome::Provided));
    assert_eq!(answer.await, provided(VALUE));
    // Answered once: a second answer finds nothing, and nothing is held.
    assert_eq!(h.registry.answer(ID, &request.request_id, provide("again")).await, None);
    assert_eq!(h.registry.list(ID), []);
    assert_eq!(h.trail(), [(true, None), (false, Some("provided"))]);
    assert!(!stringify(&*h.events.borrow()).contains(VALUE), "the bus never carries the value");
    assert_eq!(
        h.events.borrow()[0].request,
        SecretRequestSummary {
            request_id: request.request_id.clone(),
            session_id: ID.into(),
            name: "API_KEY".into(),
            prompt: "Paste your API key.".into(),
            purpose: Some("Call the API".into()),
            created_at: "2026-10-14T10:00:00.000Z".into(),
        }
    );
}

#[rt::test]
async fn only_the_asking_thread_can_answer_its_card() {
    let h = registry();
    let opened = h.next();
    let controller = AbortController::new();
    let answer = h.ask(controller.signal(), None);
    let request = opened.await.request;
    assert_eq!(h.registry.answer("t2", &request.request_id, SecretAnswer::Decline).await, None);
    assert_eq!(h.registry.list(ID).len(), 1);
    controller.abort();
    assert_eq!(answer.await, SessionSecretRequestResult::Cancelled);
}

#[rt::test]
async fn declining_and_the_call_ending_each_close_the_card() {
    let h = registry();
    // Declined.
    let opened = h.next();
    let declined = h.ask(AbortSignal::never(), None);
    let request_id = opened.await.request.request_id;
    assert_eq!(h.registry.answer(ID, &request_id, SecretAnswer::Decline).await, Some(SecretAnswerOutcome::Declined));
    assert_eq!(declined.await, SessionSecretRequestResult::Declined);
    // Cancelled: the provider cancelled, the turn was stopped, the session ended.
    let controller = AbortController::new();
    let opened = h.next();
    let cancelled = h.ask(controller.signal(), None);
    opened.await;
    controller.abort();
    assert_eq!(cancelled.await, SessionSecretRequestResult::Cancelled);
    // Already aborted: no card at all.
    let before = h.events.borrow().len();
    let aborted = AbortController::new();
    aborted.abort();
    assert_eq!(h.ask(aborted.signal(), None).await, SessionSecretRequestResult::Cancelled);
    assert_eq!(h.events.borrow().len(), before);
    let closed: Vec<_> = h.trail().into_iter().filter(|(open, _)| !open).map(|(_, outcome)| outcome).collect();
    assert_eq!(closed, [Some("declined"), Some("cancelled")]);
}

#[rt::test(paused)]
async fn the_deadline_closes_a_card_nobody_answers() {
    let h = registry();
    let waiting = h.ask(AbortSignal::never(), None);
    rt::time::advance(10 * 60_000 - 1).await;
    assert_eq!(h.registry.list(ID).len(), 1);
    rt::time::advance(1).await;
    assert_eq!(waiting.await, SessionSecretRequestResult::TimedOut);
    assert_eq!(h.registry.list(ID), []);
    assert_eq!(h.trail(), [(true, None), (false, Some("timed_out"))]);
}

// delivery

#[rt::test]
async fn a_provided_answer_the_call_can_no_longer_hand_over_is_reported_not_delivered_and_the_card_closes_cancelled() {
    let h = registry();
    let delivered = Deferred::<bool>::new();
    let opened = h.next();
    let call = h.ask(AbortSignal::never(), Some(delivered.promise()));
    let request = opened.await.request;
    let answered = h.registry.answer(ID, &request.request_id, provide(VALUE));
    // The handler got it, but its result never left the daemon (the route answered 499).
    assert_eq!(call.await, provided(VALUE));
    delivered.resolve(false);
    assert_eq!(answered.await, Some(SecretAnswerOutcome::NotDelivered));
    assert!(!h.last().open);
    assert_eq!(h.last().outcome, Some(SecretRequestOutcome::Cancelled));
}

#[rt::test]
async fn and_is_reported_provided_once_the_route_handed_the_result_over() {
    let h = registry();
    let opened = h.next();
    let call = h.ask(AbortSignal::never(), Some(Promise::resolved(true)));
    let request = opened.await.request;
    assert_eq!(h.registry.answer(ID, &request.request_id, provide(VALUE)).await, Some(SecretAnswerOutcome::Provided));
    call.await;
    assert_eq!(h.last().outcome, Some(SecretRequestOutcome::Provided));
}

// an unconfirmed delivery

#[rt::test(paused)]
async fn a_result_that_has_not_left_the_daemon_within_the_bound_is_reported_unconfirmed_never_not_delivered() {
    let h = registry();
    let opened = h.next();
    // The route never says either way (a stalled socket).
    let silent = Deferred::<bool>::new();
    let call = h.ask(AbortSignal::never(), Some(silent.promise()));
    opened.await;
    let request_id = h.events.borrow()[0].request.request_id.clone();
    let outcome = h.registry.answer(ID, &request_id, provide(VALUE));
    rt::time::advance(30_000).await;
    assert_eq!(outcome.await, Some(SecretAnswerOutcome::Unconfirmed));
    assert_eq!(call.await, provided(VALUE), "the call did receive it");
    assert_eq!(h.last().outcome, Some(SecretRequestOutcome::Provided), "handed to the call");
}

// the routes

async fn app() -> (Fastify, Harness, Rc<RefCell<String>>) {
    let logs: Rc<RefCell<String>> = Rc::default();
    let stream: LogStream = {
        let logs = logs.clone();
        Rc::new(move |line: &str| logs.borrow_mut().push_str(line))
    };
    // The daemon's own logger settings (index.ts): info level, method + url only.
    let logger = LoggerOptions {
        level: fastify::Level::Info,
        stream: Some(stream),
        req: Some(Rc::new(|request: &fastify::Request| json!({ "method": request.method(), "url": request.url() }))),
        ..Default::default()
    };
    let server = Fastify::new(FastifyOptions { logger: Some(logger), ..Default::default() });
    let h = registry();
    let deps = SecretRequestRouteDeps { registry: h.registry.clone(), is_chat_session: Rc::new(|id| id == "t1" || id == "t2") };
    register_secret_request_routes(&server, deps);
    server.ready().await.unwrap();
    (server, h, logs)
}

fn post(thread: &str, request_id: &str, body: Value) -> Inject {
    Inject::post(agent_chat_routes::secret_request(thread, request_id)).json(&body)
}
fn get(thread: &str) -> Inject {
    Inject::get(agent_chat_routes::secret_requests(thread))
}

#[rt::test]
async fn lists_the_threads_cards_and_takes_an_answer_without_ever_echoing_it() {
    let (server, h, logs) = app().await;
    let opened = h.next();
    let answer = h.ask(AbortSignal::never(), None);
    let request = opened.await.request;

    let list = server.inject(get("t1")).await.unwrap();
    assert_eq!(list.status_code, 200);
    assert_eq!(list.json().unwrap(), json!({ "requests": [request] }));
    assert_eq!(server.inject(get("t2")).await.unwrap().json().unwrap(), json!({ "requests": [] }));
    assert_eq!(server.inject(get("nope")).await.unwrap().status_code, 404);

    // Another thread's id cannot answer it.
    let wrong = server.inject(post("t2", &request.request_id, json!({ "answer": "provide", "value": VALUE }))).await.unwrap();
    assert_eq!(wrong.status_code, 404);
    assert!(!wrong.body().contains(VALUE));

    let typed = format!(" {VALUE} ");
    let posted = server.inject(post("t1", &request.request_id, json!({ "answer": "provide", "value": typed }))).await.unwrap();
    assert_eq!(posted.status_code, 200);
    assert_eq!(posted.json().unwrap(), json!({ "ok": true, "outcome": "provided" }));
    assert_eq!(answer.await, provided(&typed), "delivered exactly as typed");

    let again = server.inject(post("t1", &request.request_id, json!({ "answer": "provide", "value": VALUE }))).await.unwrap();
    assert_eq!(again.status_code, 404);
    assert_eq!(again.json().unwrap()["error"]["code"], "SECRET_REQUEST_NOT_FOUND");
    assert!(!again.body().contains(VALUE));

    let declined = h.ask(AbortSignal::never(), None);
    let card = h.registry.list(ID).remove(0);
    let decline = server.inject(post("t1", &card.request_id, json!({ "answer": "decline", "value": VALUE }))).await.unwrap();
    assert_eq!(decline.json().unwrap(), json!({ "ok": true, "outcome": "declined" }));
    assert_eq!(declined.await, SessionSecretRequestResult::Declined);

    server.close().await.unwrap();
    assert!(!logs.borrow().is_empty(), "the server logged its requests");
    assert!(!logs.borrow().contains(VALUE), "no log line holds the value");
}

#[rt::test]
async fn refuses_a_malformed_answer_without_quoting_it_and_keeps_the_card() {
    let (server, h, logs) = app().await;
    let opened = h.next();
    let controller = AbortController::new();
    let answer = h.ask(controller.signal(), None);
    let request = opened.await.request;
    for payload in [
        Value::Null,
        json!("provide"),
        json!({ "answer": "provide", "value": "   " }),
        json!({ "answer": "provide", "value": format!("{VALUE}{}", "x".repeat(SECRET_VALUE_MAX_CHARS as usize)) }),
        json!({ "answer": "provide" }),
        json!({ "answer": "maybe", "value": VALUE }),
        json!([VALUE]),
    ] {
        let post = Inject::post(agent_chat_routes::secret_request("t1", &request.request_id))
            .header("content-type", "application/json")
            .payload(stringify(&payload));
        let response = server.inject(post).await.unwrap();
        assert_eq!(response.status_code, 400);
        assert_eq!(response.json().unwrap()["error"]["code"], "INVALID_ARGUMENT");
        assert!(!response.body().contains(VALUE));
    }
    // Not JSON at all: Fastify's own refusal, which never quotes the body either.
    let broken = Inject::post(agent_chat_routes::secret_request("t1", &request.request_id))
        .header("content-type", "application/json")
        .payload(format!(r#"{{"value":"{VALUE}""#));
    let broken = server.inject(broken).await.unwrap();
    assert_eq!(broken.status_code, 400);
    assert!(!broken.body().contains(VALUE));
    assert_eq!(h.registry.list(ID).len(), 1, "a refused answer leaves the card open");
    controller.abort();
    assert_eq!(answer.await, SessionSecretRequestResult::Cancelled);
    server.close().await.unwrap();
    assert!(!logs.borrow().contains(VALUE), "no log line holds the value");
}

#[rt::test]
async fn an_answer_the_agent_stopped_waiting_for_is_409_secret_not_delivered_never_echoed() {
    let (server, h, logs) = app().await;
    let opened = h.next();
    h.ask(AbortSignal::never(), Some(Promise::resolved(false))).detach();
    let request = opened.await.request;
    let response = server.inject(post("t1", &request.request_id, json!({ "answer": "provide", "value": VALUE }))).await.unwrap();
    assert_eq!(response.status_code, 409);
    assert_eq!(response.json().unwrap()["error"]["code"], "SECRET_NOT_DELIVERED");
    assert!(!response.body().contains(VALUE));
    server.close().await.unwrap();
    assert!(!logs.borrow().contains(VALUE));
}
