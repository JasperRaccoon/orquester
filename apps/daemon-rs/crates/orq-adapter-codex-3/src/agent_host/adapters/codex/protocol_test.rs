//! Port of apps/daemon/src/agent-host/adapters/codex/protocol.test.ts
//!
//! Codex adapter: the NDJSON peer (spec §4.5 "Transport", §3.1), driven over in-memory streams: the framing, the two independent id
//! spaces, the 32 in-flight cap and the terminate-once rule are the units under test.
use super::*;
use crate::agent_host::adapters::codex::generated::client_request::{Initialize, ThreadCompactStart, ThreadTurnsList, TurnInterrupt};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ThreadCompactStartParams, ThreadTurnsListParams, TurnInterruptParams};
use crate::agent_host::adapters::codex::generated::protocol::{ClientInfo, InitializeParams};
use rt::stream::PassThrough;

type OnRequest = Box<dyn Fn() -> Result<Value>>;

#[derive(Default)]
struct Seen {
    notifications: RefCell<Vec<String>>,
    /// The reasons.
    unknown: RefCell<Vec<String>>,
    malformed: RefCell<Vec<String>>,
    requests: RefCell<Vec<Deferred<Result<Value>>>>,
    on_request: Option<OnRequest>,
}

#[async_trait(?Send)]
impl CodexPeerHandlers for Seen {
    async fn on_request(&self, _request: CodexServerRequest) -> Result<Value> {
        if let Some(on_request) = &self.on_request {
            return on_request();
        }
        let answer = Deferred::new();
        self.requests.borrow_mut().push(answer.clone());
        answer.promise().await
    }
    fn on_notification(&self, method: &str, _params: Option<&Value>) -> Result<()> {
        self.notifications.borrow_mut().push(method.to_owned());
        Ok(())
    }
    fn on_unknown_frame(&self, _frame: &Value, reason: &str) {
        self.unknown.borrow_mut().push(reason.to_owned());
    }
    fn on_malformed_line(&self, line: &str, _error: &Error) {
        self.malformed.borrow_mut().push(line.to_owned());
    }
}

struct Harness {
    peer: Rc<CodexPeer>,
    /// Frames the peer wrote to the child's stdin.
    sent: Rc<RefCell<Vec<Value>>>,
    stdout: PassThrough,
    seen: Rc<Seen>,
}

impl Harness {
    /// Deliver one server→client frame.
    fn deliver(&self, frame: Value) {
        self.stdout.write(format!("{}\n", json::stringify(&frame)));
    }
    fn last_sent(&self) -> Value {
        self.sent.borrow().last().cloned().unwrap()
    }
    fn requests(&self) -> usize {
        self.seen.requests.borrow().len()
    }
    fn answer(&self, index: usize, result: Result<Value>) {
        let answer = self.seen.requests.borrow()[index].clone();
        answer.resolve(result);
    }
}

fn harness() -> Harness {
    harness_with(None)
}

fn harness_with(on_request: Option<OnRequest>) -> Harness {
    let stdout = PassThrough::new();
    let sent: Rc<RefCell<Vec<Value>>> = Rc::default();
    let log = sent.clone();
    let stdin = Writable::sink(move |chunk| {
        let text = rt::stream::text(chunk);
        let frames = text.split('\n').filter(|line| !line.trim().is_empty()).map(|line| json::parse(line).unwrap());
        log.borrow_mut().extend(frames);
    });
    let seen = Rc::new(Seen { on_request, ..Default::default() });
    let peer = CodexPeer::new(CodexPeerOptions { stdin, stdout: stdout.clone().into(), handlers: seen.clone(), on_frame: None });
    Harness { peer, sent, stdout, seen }
}

/// `setImmediate`.
async fn tick() {
    rt::promise::after_microtasks(20).await;
}

fn compact() -> ThreadCompactStartParams {
    ThreadCompactStartParams { thread_id: "t".into() }
}

// --- framing ---

/// writes {id, method, params} with NO jsonrpc field
#[rt::test]
async fn writes_id_method_params_with_no_jsonrpc_field() {
    let h = harness();
    let pending = h.peer.request::<Initialize>(InitializeParams {
        client_info: ClientInfo { name: "x".into(), title: None, version: "1".into() },
        capabilities: None,
    });
    let mut request = h.sent.borrow()[0].clone();
    let id = request.as_object_mut().unwrap().shift_remove("id").unwrap();
    assert!(id.is_number() || id.is_string());
    let params = json!({ "clientInfo": { "name": "x", "title": null, "version": "1" }, "capabilities": null });
    assert_eq!(request, json!({ "method": "initialize", "params": params }));
    h.deliver(json!({ "id": id, "result": { "userAgent": "orquester/0.154.0" } }));
    assert_eq!(pending.await.unwrap().user_agent, "orquester/0.154.0");
}

/// omits params entirely on a notification that takes none
#[rt::test]
async fn omits_params_on_a_notification_that_takes_none() {
    let h = harness();
    h.peer.notify(ClientNotificationMethod::Initialized, None);
    tick().await;
    assert_eq!(h.sent.borrow()[0], json!({ "method": "initialized" }));
}

/// resolves a response and rejects an error with the method named
#[rt::test]
async fn resolves_a_response_and_rejects_an_error_with_the_method_named() {
    let h = harness();
    let ok = h.peer.request::<ThreadCompactStart>(compact());
    h.deliver(json!({ "id": h.last_sent()["id"], "result": {} }));
    assert!(ok.await.unwrap().is_empty());

    let bad = h.peer.request::<TurnInterrupt>(TurnInterruptParams { thread_id: "t".into(), turn_id: "x".into() });
    h.deliver(json!({ "id": h.last_sent()["id"], "error": { "code": -32600, "message": "no active turn to interrupt" } }));
    let error = bad.await.unwrap_err();
    let error = error.downcast_ref::<CodexRpcError>().expect("a CodexRpcError");
    assert_eq!(error.code, -32600);
    assert_eq!(error.method, "turn/interrupt");
    assert!(error.message().contains("no active turn to interrupt"));
}

/// isNoActiveTurnError separates the benign race from a real failure
///
/// Both arrive as `-32600` from the SAME method, so a code-only test would call a malformed request of ours a successful Stop (V1).
#[rt::test]
async fn is_no_active_turn_error_separates_the_benign_race_from_a_real_failure() {
    let h = harness();
    for (message, benign) in [
        ("no active turn to interrupt", true),
        ("unknown turn id", true),
        ("Invalid request: missing field `turnId`", false),
        ("stream disconnected before completion", false),
    ] {
        let pending = h.peer.request::<TurnInterrupt>(TurnInterruptParams { thread_id: "t".into(), turn_id: "x".into() });
        h.deliver(json!({ "id": h.last_sent()["id"], "error": { "code": -32600, "message": message } }));
        assert_eq!(is_no_active_turn_error(&pending.await.unwrap_err()), benign, "{message}");
    }

    // Not every rejection is even an RPC error: a transport teardown or a deadline must never be mistaken for "already settled".
    assert!(!is_no_active_turn_error(&Error::new("no active turn to interrupt")));
    assert!(!is_no_active_turn_error(&CodexTransportClosedError::new("child exited").into()));
}

/// reports a malformed line instead of taking the read loop down
#[rt::test]
async fn reports_a_malformed_line_instead_of_taking_the_read_loop_down() {
    let h = harness();
    h.stdout.write("not json\n");
    h.deliver(json!({ "method": "warning", "params": { "threadId": null, "message": "still alive" } }));
    tick().await;
    assert_eq!(h.seen.malformed.borrow().len(), 1);
    assert_eq!(h.seen.notifications.borrow().len(), 1);
}

/// surfaces a frame that is neither request, response nor notification
#[rt::test]
async fn surfaces_a_frame_that_is_neither_request_response_nor_notification() {
    let h = harness();
    h.deliver(json!({ "something": "else" }));
    h.deliver(json!([1, 2, 3]));
    tick().await;
    assert_eq!(h.seen.unknown.borrow().len(), 2);
}

// --- the two id spaces are independent ---

/// a server request sharing our request id cannot resolve it
#[rt::test]
async fn a_server_request_sharing_our_request_id_cannot_resolve_it() {
    let h = harness_with(Some(Box::new(|| Ok(json!({ "decision": "accept" })))));
    // Both directions may use the same numeric id (fixtures README obs. 15).
    let pending = h.peer.request::<ThreadCompactStart>(compact());
    let id = h.sent.borrow()[0]["id"].clone();
    h.deliver(json!({ "id": id, "method": "item/fileChange/requestApproval", "params": { "threadId": "t" } }));
    tick().await;
    tick().await;
    // The server request was answered, and our request is still parked.
    assert_eq!(h.last_sent(), json!({ "id": id, "result": { "decision": "accept" } }));
    assert!(!pending.is_settled());
    h.deliver(json!({ "id": id, "result": { "from": "server response" } }));
    assert_eq!(Value::Object(pending.await.unwrap()), json!({ "from": "server response" }));
}

/// a response for an unknown id is surfaced, not silently dropped
#[rt::test]
async fn a_response_for_an_unknown_id_is_surfaced() {
    let h = harness();
    h.deliver(json!({ "id": 99, "result": {} }));
    tick().await;
    assert!(h.seen.unknown.borrow()[0].contains("unknown request id 99"));
}

// --- inbound requests ---

/// does not block the read loop while a handler is parked
#[rt::test]
async fn does_not_block_the_read_loop_while_a_handler_is_parked() {
    let h = harness();
    h.deliver(json!({ "id": 0, "method": "item/commandExecution/requestApproval", "params": {} }));
    tick().await;
    assert_eq!(h.requests(), 1, "the handler is running");
    // A notification delivered while the approval is parked still arrives.
    h.deliver(json!({ "method": "warning", "params": { "threadId": null, "message": "meanwhile" } }));
    tick().await;
    assert_eq!(h.seen.notifications.borrow().len(), 1);
    h.answer(0, Ok(json!({ "decision": "accept" })));
    tick().await;
    assert_eq!(h.last_sent(), json!({ "id": 0, "result": { "decision": "accept" } }));
}

/// refuses an unknown server request with -32601 AND surfaces it
#[rt::test]
async fn refuses_an_unknown_server_request_and_surfaces_it() {
    let h = harness();
    h.deliver(json!({ "id": 3, "method": "some/futureRequest", "params": {} }));
    tick().await;
    assert_eq!(h.last_sent()["error"]["code"], -32601);
    assert!(h.seen.unknown.borrow()[0].contains("unknown server request some/futureRequest"));
}

/// answers a handler's CodexRequestRefusal with its own code
#[rt::test]
async fn answers_a_handlers_refusal_with_its_own_code() {
    let h = harness_with(Some(Box::new(|| Err(CodexRequestRefusal::invalid_params("no answerable questions").into()))));
    h.deliver(json!({ "id": 0, "method": "item/tool/requestUserInput", "params": {} }));
    tick().await;
    tick().await;
    assert_eq!(h.last_sent(), json!({ "id": 0, "error": { "code": -32602, "message": "no answerable questions" } }));
}

/// answers an unexpected handler throw with -32603, never a wedged turn
#[rt::test]
async fn answers_an_unexpected_handler_error_with_32603() {
    let h = harness_with(Some(Box::new(|| Err(Error::new("boom")))));
    h.deliver(json!({ "id": 0, "method": "item/fileChange/requestApproval", "params": {} }));
    tick().await;
    tick().await;
    assert_eq!(h.last_sent(), json!({ "id": 0, "error": { "code": -32603, "message": "boom" } }));
}

/// writes nothing for a request its handler withdrew, and still frees its slot
///
/// The wait on it has ended (`serverRequest/resolved` named it, or a collab child's turn ended or its thread closed): nothing
/// consumes an answer, and the server may no longer hold the request at all. The handler must not dangle either, or the cap and a
/// Stop's `when_server_requests_settled` count it for ever.
#[rt::test]
async fn writes_nothing_for_a_withdrawn_request_and_frees_its_slot() {
    let h = harness();
    for id in 0..32 {
        h.deliver(json!({ "id": id, "method": "item/commandExecution/requestApproval", "params": {} }));
    }
    tick().await;
    let settled = h.peer.when_server_requests_settled();
    assert!(!settled.is_settled());

    for index in 0..h.requests() {
        h.answer(index, Err(CodexRequestWithdrawn::new("the child's turn ended").into()));
    }
    settled.await;
    assert!(!h.sent.borrow().iter().any(|frame| frame["id"] == 0), "no result and no error: the server resolved it itself");

    // The slot is free: the next request reaches its handler instead of -32001.
    h.deliver(json!({ "id": 1, "method": "item/commandExecution/requestApproval", "params": {} }));
    tick().await;
    assert_eq!(h.requests(), 33);
    assert_eq!(h.sent.borrow().len(), 0);
}

/// answers -32001 past the 32 in-flight cap
#[rt::test]
async fn answers_32001_past_the_32_in_flight_cap() {
    let h = harness();
    for index in 0..32 {
        h.deliver(json!({ "id": index, "method": "item/fileChange/requestApproval", "params": {} }));
    }
    tick().await;
    assert_eq!(h.requests(), 32);
    h.deliver(json!({ "id": 999, "method": "item/fileChange/requestApproval", "params": {} }));
    tick().await;
    let refusal = h.last_sent();
    assert_eq!(refusal["id"], 999);
    assert_eq!(refusal["error"]["code"], -32001);
    // Answering one frees a slot.
    h.answer(0, Ok(json!({ "decision": "cancel" })));
    tick().await;
    tick().await;
    h.deliver(json!({ "id": 1000, "method": "item/fileChange/requestApproval", "params": {} }));
    tick().await;
    assert_eq!(h.requests(), 33, "a freed slot accepts the next request");
}

// --- termination ---

/// fails every pending request ONCE, and later sends fail fast
#[rt::test]
async fn fails_every_pending_request_once_and_later_sends_fail_fast() {
    let h = harness();
    let a = h.peer.request::<ThreadCompactStart>(compact());
    let b = h.peer.request::<ThreadTurnsList>(ThreadTurnsListParams { thread_id: "t".into(), ..Default::default() });
    h.peer.close("child exited with code 0");

    for error in [a.await.unwrap_err(), b.await.unwrap_err()] {
        assert!(error.is::<CodexTransportClosedError>());
        assert!(error.message().contains("child exited with code 0"));
    }

    let after = h.peer.request::<ThreadCompactStart>(compact()).await.unwrap_err();
    assert!(after.is::<CodexTransportClosedError>());

    // Idempotent: a second close must not fail or re-reject.
    h.peer.close("again");
    assert!(h.peer.is_closed());
}

/// a notification after close is ignored rather than written
#[rt::test]
async fn a_notification_after_close_is_ignored() {
    let h = harness();
    h.peer.close("gone");
    let before = h.sent.borrow().len();
    h.peer.notify(ClientNotificationMethod::Initialized, None);
    tick().await;
    assert_eq!(h.sent.borrow().len(), before);
}

// --- not in protocol.test.ts ---

/// An answer that is ready at once is awaited in TS all the same: the rest of the chunk is read before it is written, and its slot is
/// taken until then.
#[rt::test]
async fn a_ready_answer_is_written_after_the_rest_of_its_chunk_was_read() {
    let h = harness_with(Some(Box::new(|| Ok(json!({ "decision": "accept" })))));
    let mut chunk = String::new();
    for id in 0..33 {
        chunk += &format!("{}\n", json!({ "id": id, "method": "item/fileChange/requestApproval", "params": {} }));
    }
    h.stdout.write(chunk);
    h.peer.when_server_requests_settled().await;
    tick().await;
    let sent = h.sent.borrow();
    assert_eq!(sent.len(), 33);
    assert_eq!((&sent[0]["id"], &sent[0]["error"]["code"]), (&json!(32), &json!(-32001)));
    assert_eq!(sent[1], json!({ "id": 0, "result": { "decision": "accept" } }));
}

/// TS only casts what the server sends: an odd member costs itself, not the object that carries it.
#[test]
fn an_odd_member_of_a_wire_object_costs_only_itself() {
    use crate::agent_host::adapters::codex::generated::protocol::{ServerNotification, v2::RemoteControlEnableResponse};
    let reply = json!({ "status": null, "serverName": "host", "installationId": 7, "environmentId": "env" });
    let reply: RemoteControlEnableResponse = json::from_value(reply).unwrap();
    assert_eq!((reply.server_name.as_str(), reply.installation_id.as_str(), reply.environment_id.as_deref()), ("host", "", Some("env")));
    let notification: ServerNotification = json::from_value(json!({ "method": "warning", "params": null })).unwrap();
    assert!(matches!(notification, ServerNotification::Warning { .. }), "{notification:?}");
}
