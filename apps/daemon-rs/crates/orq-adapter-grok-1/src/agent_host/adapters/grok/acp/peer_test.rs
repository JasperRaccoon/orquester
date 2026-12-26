//! Port of apps/daemon/src/agent-host/adapters/grok/acp/peer.test.ts
//!
//! Every test drives the peer through an injected transport (no child process) and waits on events rather than sleeps (§9).
use super::*;
use rt::abort::AbortController;

struct Warning {
    message: String,
    detail: Option<Value>,
}

struct Harness {
    peer: Rc<AcpPeer>,
    sent: Rc<RefCell<Vec<Value>>>,
    warnings: Rc<RefCell<Vec<Warning>>>,
}

impl Harness {
    fn new() -> Self {
        Self::with(None)
    }
    fn with(agent_own_reply_ids: Option<IndexSet<String>>) -> Self {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let warnings = Rc::new(RefCell::new(Vec::new()));
        let (out, warned) = (sent.clone(), warnings.clone());
        let mut options = AcpPeerOptions::new(move |line| {
            out.borrow_mut().push(json::parse(line)?);
            Ok(())
        });
        options.on_warning = Some(Rc::new(move |message, detail| {
            warned.borrow_mut().push(Warning { message: message.to_owned(), detail: detail.cloned() });
        }));
        options.agent_own_reply_ids = agent_own_reply_ids;
        Self { peer: AcpPeer::new(options), sent, warnings }
    }
    /// Feed a frame as if the agent had written it.
    fn recv(&self, frame: Value) {
        self.peer.handle_line(&json::stringify(&frame));
    }
    fn last_id(&self) -> Value {
        let sent = self.sent.borrow();
        sent.iter().rev().find(|frame| frame["id"].is_number() && frame.get("method").is_some()).unwrap()["id"].clone()
    }
    /// Answer the last request with a result.
    fn reply(&self, result: Value) {
        self.recv(json!({ "jsonrpc": "2.0", "id": self.last_id(), "result": result }));
    }
    fn reply_error(&self, error: Value) {
        self.recv(json!({ "jsonrpc": "2.0", "id": self.last_id(), "error": error }));
    }
    fn sent(&self, index: usize) -> Value {
        self.sent.borrow()[index].clone()
    }
    fn sent_len(&self) -> usize {
        self.sent.borrow().len()
    }
    fn warned(&self, text: &str) -> bool {
        self.warnings.borrow().iter().any(|warning| warning.message.contains(text))
    }
    fn first_warning(&self) -> String {
        self.warnings.borrow()[0].message.clone()
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.peer.close("test finished", None);
    }
}

/// `setImmediate`: everything already settled has run its course.
async fn tick() {
    rt::promise::after_microtasks(8).await;
}

// ---------------------------------------------------------------------- framing

/// concurrent requests are framed as JSON-RPC and resolved by response id
#[rt::test]
async fn concurrent_requests_are_resolved_by_response_id() {
    let h = Harness::new();
    let first = h.peer.request("initialize", Some(json!({ "protocolVersion": 1 })), Default::default());
    let second = h.peer.request("session/new", Some(json!({ "cwd": "/tmp" })), Default::default());
    let mut first_frame = h.sent(0);
    let first_id = json::delete(first_frame.as_object_mut().unwrap(), "id").unwrap();
    let second_id = h.sent(1)["id"].clone();
    assert_ne!(first_id, second_id);
    assert_eq!(first_frame, json!({ "jsonrpc": "2.0", "method": "initialize", "params": { "protocolVersion": 1 } }));
    h.recv(json!({ "jsonrpc": "2.0", "id": second_id, "result": { "ok": 2 } }));
    h.recv(json!({ "jsonrpc": "2.0", "id": first_id, "result": { "ok": 1 } }));
    assert_eq!(first.await.unwrap(), json!({ "ok": 1 }));
    assert_eq!(second.await.unwrap(), json!({ "ok": 2 }));
}

/// a notification carries NO id and no extra keys
#[test]
fn a_notification_carries_no_id_and_no_extra_keys() {
    let h = Harness::new();
    h.peer.notify("session/cancel", Some(json!({ "sessionId": "s1" })));
    assert_eq!(h.sent(0), json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": "s1" } }));
    assert!(h.sent(0).get("id").is_none(), "Grok drops a notification that carries an id");
}

/// a malformed line is surfaced and the stream keeps going
#[test]
fn a_malformed_line_is_surfaced_and_the_stream_keeps_going() {
    let h = Harness::new();
    h.peer.handle_line("{not json");
    assert_eq!(h.warnings.borrow().len(), 1);
    assert!(h.first_warning().contains("unparsable"));
    // The next line still parses: a bad frame must not tear down the session.
    let seen = Rc::new(Cell::new(false));
    let flag = seen.clone();
    h.peer.on_notification("session/update", move |_| {
        flag.set(true);
        Ok(())
    });
    h.recv(json!({ "jsonrpc": "2.0", "method": "session/update", "params": {} }));
    assert!(seen.get());
}

/// a blank line is ignored without a warning
#[test]
fn a_blank_line_is_ignored_without_a_warning() {
    let h = Harness::new();
    h.peer.handle_line("   ");
    assert_eq!(h.warnings.borrow().len(), 0);
}

// ---------------------------------------------------------------- duplex

/// an inbound request with id 0 is a request, not a notification
#[rt::test]
async fn an_inbound_request_with_id_0_is_a_request() {
    let h = Harness::new();
    h.peer.on_request("session/request_permission", |_, _| async { Ok(Some(json!({ "outcome": { "outcome": "cancelled" } }))) });
    h.recv(json!({ "jsonrpc": "2.0", "id": 0, "method": "session/request_permission", "params": {} }));
    tick().await;
    assert_eq!(h.sent(0), json!({ "jsonrpc": "2.0", "id": 0, "result": { "outcome": { "outcome": "cancelled" } } }));
}

/// the inbound id is echoed verbatim, string or number
#[rt::test]
async fn the_inbound_id_is_echoed_verbatim() {
    let h = Harness::new();
    h.peer.on_request("ping", |_, _| async { Ok(Some(json!({}))) });
    h.recv(json!({ "jsonrpc": "2.0", "id": "abc", "method": "ping" }));
    tick().await;
    assert_eq!(h.sent(0)["id"], "abc");
}

/// a slow request handler does not block the read loop
#[rt::test]
async fn a_slow_request_handler_does_not_block_the_read_loop() {
    let h = Harness::new();
    let blocked = Deferred::<()>::new();
    let release = blocked.clone();
    h.peer.on_request("session/request_permission", move |_, _| {
        let blocked = blocked.promise();
        async move {
            blocked.await;
            Ok(Some(json!({ "outcome": { "outcome": "cancelled" } })))
        }
    });
    let notifications = Rc::new(RefCell::new(Vec::new()));
    let seen = notifications.clone();
    h.peer.on_notification("session/update", move |params| {
        seen.borrow_mut().push(params);
        Ok(())
    });

    h.recv(json!({ "jsonrpc": "2.0", "id": 1, "method": "session/request_permission", "params": {} }));
    // The permission card is open; frames must keep arriving.
    h.recv(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "n": 1 } }));
    h.recv(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "n": 2 } }));
    assert_eq!(notifications.borrow().len(), 2, "an open approval must not stall the pipe");
    release.resolve(());
    tick().await;
    assert_eq!(h.sent_len(), 1);
}

/// a handler that throws answers -32603 rather than dying
#[rt::test]
async fn a_handler_that_throws_answers_internal_error() {
    let h = Harness::new();
    h.peer.on_request("boom", |_, _| async {
        rt::promise::after_microtasks(1).await;
        Err(Error::new("nope"))
    });
    h.recv(json!({ "jsonrpc": "2.0", "id": 4, "method": "boom" }));
    tick().await;
    assert_eq!(h.sent(0)["error"], json!({ "code": -32603, "message": "nope" }));
}

// ---------------------------------------------------------- unknown methods

/// an unknown inbound REQUEST is answered -32601 and warned about
#[rt::test]
async fn an_unknown_inbound_request_is_answered_and_warned_about() {
    let h = Harness::new();
    h.recv(json!({ "jsonrpc": "2.0", "id": 9, "method": "orquester/definitely_not_a_method", "params": { "hello": "world" } }));
    tick().await;
    assert_eq!(h.sent(0), json!({ "jsonrpc": "2.0", "id": 9, "error": { "code": -32601, "message": "Method not found" } }));
    assert!(h.first_warning().contains("unknown method"));
}

/// an unknown inbound NOTIFICATION is warned about and not answered
#[test]
fn an_unknown_inbound_notification_is_warned_about_and_not_answered() {
    let h = Harness::new();
    h.recv(json!({ "jsonrpc": "2.0", "method": "_x.ai/brand_new_thing", "params": { "a": 1 } }));
    assert_eq!(h.sent_len(), 0);
    assert!(h.first_warning().contains("unhandled notification"));
}

/// the warning summarises the payload rather than copying it
#[test]
fn the_warning_summarises_the_payload() {
    let h = Harness::new();
    h.recv(json!({ "jsonrpc": "2.0", "method": "_x.ai/brand_new_thing", "params": { "secret": "x".repeat(400), "list": [1, 2, 3] } }));
    let detail = json::stringify(h.warnings.borrow()[0].detail.as_ref().unwrap());
    assert!(!detail.contains("xxxx"), "a payload must never be logged raw");
}

// -------------------------------------------------------------- extensions

/// an extension is registered under BOTH spellings
#[rt::test]
async fn an_extension_is_registered_under_both_spellings() {
    let h = Harness::new();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let calls = seen.clone();
    h.peer.register_extension("x.ai/exit_plan_mode", move |params, _| {
        calls.borrow_mut().push(params["toolCallId"].as_str().unwrap().to_owned());
        async { Ok(Some(json!({ "outcome": "abandoned" }))) }
    });
    h.recv(json!({ "jsonrpc": "2.0", "id": 1, "method": "x.ai/exit_plan_mode", "params": { "toolCallId": "a" } }));
    h.recv(json!({ "jsonrpc": "2.0", "id": 2, "method": "_x.ai/exit_plan_mode", "params": { "toolCallId": "b" } }));
    tick().await;
    assert_eq!(*seen.borrow(), ["a", "b"], "1.0.34 uses the underscore spelling only; both must work");
}

/// extension dispatch unwraps matching envelopes and preserves unrelated method fields
#[rt::test]
async fn extension_dispatch_unwraps_matching_envelopes_only() {
    let h = Harness::new();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let calls = seen.clone();
    h.peer.register_extension("x.ai/exit_plan_mode", move |params, _| {
        calls.borrow_mut().push(params);
        async { Ok(Some(json!({ "outcome": "abandoned" }))) }
    });
    let frames = [
        json!({ "method": "_x.ai/exit_plan_mode", "params": { "toolCallId": "wrapped" } }),
        json!({ "method": "something-else", "params": { "a": 1 } }),
        json!({ "toolCallId": "plain" }),
    ];
    for (index, params) in frames.into_iter().enumerate() {
        h.recv(json!({ "jsonrpc": "2.0", "id": index + 1, "method": "_x.ai/exit_plan_mode", "params": params }));
    }
    tick().await;
    assert_eq!(
        *seen.borrow(),
        [json!({ "toolCallId": "wrapped" }), json!({ "method": "something-else", "params": { "a": 1 } }), json!({ "toolCallId": "plain" })]
    );
}

// ----------------------------------------------------- errors and deadlines

/// an error response becomes a typed AcpRpcError carrying data
#[rt::test]
async fn an_error_response_becomes_a_typed_rpc_error() {
    let h = Harness::new();
    let promise = h.peer.request("session/set_model", Some(json!({ "modelId": "grok-build" })), Default::default());
    h.reply_error(json!({ "code": -32602, "message": "Invalid params", "data": "unknown model id" }));
    let error = promise.await.unwrap_err();
    let rpc = error.downcast_ref::<AcpRpcError>().unwrap();
    assert_eq!(rpc.code, -32602);
    assert_eq!(rpc.data, Some(json!("unknown model id")));
    assert_eq!(rpc.method, "session/set_model");
    assert!(error.message().contains("unknown model id"));
}

/// a request deadline rejects and sends nothing to the peer
#[rt::test(paused)]
async fn a_request_deadline_rejects_and_sends_nothing() {
    let h = Harness::new();
    let before = h.sent_len();
    let pending = h.peer.request("session/load", Some(json!({})), AcpRequestOptions::timeout(30_000));
    rt::time::advance(29_999).await;
    assert!(!pending.is_settled());
    rt::time::advance(1).await;
    let error = pending.await.unwrap_err();
    assert!(error.is::<AcpRpcError>());
    assert!(error.message().contains("timed out after 30000ms"));
    assert_eq!(h.sent_len(), before + 1, "no cancel frame is invented for a timeout");
    h.reply(json!({ "late": true }));
    assert!(h.warned("unknown request id"));
}

/// transport death fails every in-flight request exactly once, then fails fast
#[rt::test]
async fn transport_death_fails_every_request_once_then_fails_fast() {
    let h = Harness::new();
    let a = h.peer.request("session/prompt", Some(json!({})), Default::default());
    let b = h.peer.request("session/new", Some(json!({})), Default::default());
    h.peer.close("grok: child exited with code 143", None);
    assert!(a.await.unwrap_err().is::<AcpTransportClosedError>());
    assert!(b.await.unwrap_err().is::<AcpTransportClosedError>());

    let after = h.peer.request("session/prompt", Some(json!({})), Default::default()).await.unwrap_err();
    assert!(after.is::<AcpTransportClosedError>(), "a later send fails fast");
    h.peer.close("second", None);
}

/// an aborted request rejects with the signal's reason
#[rt::test]
async fn an_aborted_request_rejects_with_the_signals_reason() {
    let h = Harness::new();
    let controller = AbortController::new();
    let options = AcpRequestOptions { signal: Some(controller.signal()), ..Default::default() };
    let promise = h.peer.request("session/prompt", Some(json!({})), options);
    controller.abort_with(Error::new("stopping"));
    assert_eq!(promise.await.unwrap_err().message(), "stopping");
}

/// a frame that is not JSON-RPC 2.0 is warned about but still dispatched
///
/// Tolerant reader, strict writer (R4 #14): a vendor extension that omits the field must not take the session down, but it must not
/// pass unseen either.
#[test]
fn a_frame_that_is_not_json_rpc_2_is_warned_about_but_dispatched() {
    let h = Harness::new();
    let seen = Rc::new(Cell::new(false));
    let flag = seen.clone();
    h.peer.on_notification("session/update", move |_| {
        flag.set(true);
        Ok(())
    });
    h.peer.handle_line(&json::stringify(&json!({ "method": "session/update", "params": {} })));
    assert!(seen.get());
    assert!(h.warned("not JSON-RPC 2.0"));
}

/// an inbound request id that is not a string or a number is refused
///
/// Q1 #32: the one place an untrusted field would otherwise reach the handlers typed-but-wrong and be echoed back verbatim.
#[rt::test]
async fn an_inbound_request_id_of_another_type_is_refused() {
    let h = Harness::new();
    let called = Rc::new(Cell::new(false));
    let flag = called.clone();
    h.peer.on_request("session/request_permission", move |_, _| {
        flag.set(true);
        async { Ok(Some(json!({}))) }
    });
    h.recv(json!({ "jsonrpc": "2.0", "id": { "nested": true }, "method": "session/request_permission", "params": {} }));
    tick().await;
    assert!(!called.get());
    assert_eq!(h.sent_len(), 0, "a reply would echo the bogus id back");
    assert!(h.warned("request id"));
}

/// a re-emitted error keeps the peer's own message, undecorated
///
/// R4 #15: the error's message carries the method and the data for a human; sending THAT back produced "boom: Invalid params (bad)"
/// plus a duplicate.
#[rt::test]
async fn a_re_emitted_error_keeps_the_peers_own_message() {
    let h = Harness::new();
    h.peer.on_request("boom", |_, _| async {
        rt::promise::after_microtasks(1).await;
        Err(AcpRpcError::new("boom", AcpErrorPayload { data: Some(json!("bad")), ..AcpErrorPayload::new(-32602, "Invalid params") }).into())
    });
    h.recv(json!({ "jsonrpc": "2.0", "id": 7, "method": "boom" }));
    tick().await;
    assert_eq!(h.sent(0)["error"], json!({ "code": -32602, "message": "Invalid params", "data": "bad" }));
}

/// a reply carrying one of the agent's own request ids is its own traffic: no warning
///
/// Grok's child session answers its own `skills-reload` / `workflows-reload` requests on our stdout (fixture 15). The peer mints
/// numeric ids only.
#[test]
fn a_reply_with_the_agents_own_request_id_is_no_warning() {
    let h = Harness::with(Some(["skills-reload", "workflows-reload"].map(str::to_owned).into_iter().collect()));
    h.recv(json!({ "jsonrpc": "2.0", "id": "skills-reload", "result": { "result": { "reloaded": 1 } } }));
    h.recv(json!({ "jsonrpc": "2.0", "id": "workflows-reload", "result": { "result": { "reloaded": 1 } } }));
    assert_eq!(h.warnings.borrow().len(), 0);
    h.recv(json!({ "jsonrpc": "2.0", "id": "something-else", "result": {} }));
    h.recv(json!({ "jsonrpc": "2.0", "id": 99, "result": {} }));
    let ids: Vec<Value> = h.warnings.borrow().iter().map(|warning| warning.detail.as_ref().unwrap()["id"].clone()).collect();
    assert_eq!(ids, [json!("something-else"), json!(99)], "any other reply to nothing still warns");
}
