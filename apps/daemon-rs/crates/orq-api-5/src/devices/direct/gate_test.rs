//! Port of apps/daemon/src/devices/direct/gate.test.ts
//!
//! `gate.mjs` runs on the owner's device machines and stays JavaScript: Node runs it here as well, behind [`GATE`], which calls what
//! it exports with the options the TS test injects. The hub, the browser and the sockets around it are this process's.
use rt::fetch::{RequestInit, Response, fetch};
use rt::http::{IncomingMessage, Server, create_server};
use rt::process::{ChildProcess, SIGKILL, node_path, spawn};
use rt::readline::{Interface, create_interface};
use rt::uri::encode_uri_component;
use rt::{Deferred, base64};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use ws::{ClientOptions, ServerOptions, WebSocket, WebSocketServer};

use crate::api_pkg::{DEVICE_HOST_IDENTITY_PATH, DEVICE_STREAM_TICKET_PARAM};

const HOST: &str = "box:mac1";
const DEVICE: &str = "UDID-1";
const NOW: i64 = 1_800_000_000_000;

/// `node --input-type=module -e GATE - <gate.mjs>` (as its first argument, the module would run its `main`): a JSON line `[name, …arguments]` in, its result as a JSON line out. A secret is
/// the byte it is 32 times.
const GATE: &str = r#"
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
const gate = await import(pathToFileURL(process.argv[2]).href);
const secretOf = (byte) => Buffer.alloc(32, byte);
const calls = {
  constants: () => ({ identityPath: gate.IDENTITY_PATH, ticketParam: gate.TICKET_PARAM }),
  controlToken: (secret) => gate.controlToken(secretOf(secret)),
  sign: (secret, claims) => gate.signStreamTicket(secretOf(secret), claims),
  verify: (secret, ticket, expect) => gate.verifyStreamTicket(secretOf(secret), ticket, expect),
  start: async (secret, { now, lan, hubPort, ...options }) => {
    const { server } = gate.createStreamGate({ ...options, secret: secretOf(secret), hub: () => ({ port: hubPort, token: "hub-token" }), now: () => now, lan: () => lan });
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    return server.address().port;
  }
};
const lines = createInterface({ input: process.stdin });
lines.on("line", async (line) => {
  const [name, ...args] = JSON.parse(line);
  console.log(JSON.stringify(await calls[name](...args)));
});
lines.on("close", () => process.exit(0));
"#;
const SECRET: u8 = 7;

/// The Node process `gate.mjs` runs in.
struct GateProcess {
    child: ChildProcess,
    answers: Interface,
}
impl GateProcess {
    fn new() -> Self {
        let gate = rt::assets::path("devices/direct/gate.mjs");
        let child = spawn(&node_path(), &["--input-type=module", "-e", GATE, "-", &gate], Default::default()).unwrap();
        child.stderr().on_data(|text| eprint!("{}", String::from_utf8_lossy(text)));
        let answers = create_interface(&child.stdout());
        GateProcess { child, answers }
    }
    async fn call(&self, call: Value) -> Value {
        let answer = self.answers.once_line();
        self.child.stdin().write(format!("{}\n", rt::json::stringify(&call)));
        let gone = self.child.close_event();
        let gone = rt::spawn(async move { Err(rt::Error::new(format!("the gate process ended: {:?}", gone.await))) });
        rt::json::parse(&rt::promise::race([answer, gone]).await.unwrap()).unwrap()
    }
    async fn text(&self, call: Value) -> String {
        self.call(call).await.as_str().unwrap().to_owned()
    }
    async fn ticket_of(&self, secret: u8, claims: Value) -> String {
        let mut all = json!({ "hostId": HOST, "device": DEVICE, "expiresAt": NOW + 120_000 });
        rt::json::spread(all.as_object_mut().unwrap(), &claims);
        self.text(json!(["sign", secret, all])).await
    }
    async fn ticket(&self, claims: Value) -> String {
        self.ticket_of(SECRET, claims).await
    }
    /// The same, as a query's value.
    async fn encoded_ticket(&self, claims: Value) -> String {
        encode_uri_component(&self.ticket(claims).await)
    }
    async fn events(&self, origin: &str, query: &str) -> Value {
        let token = self.text(json!(["controlToken", SECRET])).await;
        let response = get(&format!("{origin}/.orq/gate/events{query}"), &[("authorization", &format!("Bearer {token}"))]).await;
        assert_eq!(response.status(), 200);
        response.json().await.unwrap()
    }
    async fn start(&self, hub_port: u16) -> u16 {
        let options = json!({
            "hostId": HOST, "machineId": "ts:mac", "version": "v1", "hubPort": hub_port, "now": NOW, "lan": ["192.168.2.6"], "longPollMs": 50
        });
        self.call(json!(["start", SECRET, options])).await.as_u64().unwrap() as u16
    }
    async fn close(self) {
        let closed = self.child.close_event();
        self.child.kill(SIGKILL);
        closed.await.unwrap();
    }
}

async fn get(url: &str, headers: &[(&str, &str)]) -> Response {
    send("GET", url, headers).await
}
async fn send(method: &str, url: &str, headers: &[(&str, &str)]) -> Response {
    let headers: Vec<(&str, &str)> = headers.to_vec();
    fetch(url, RequestInit { method: Some(method.into()), headers: headers.into(), ..Default::default() }).await.unwrap()
}

#[derive(Clone, Debug, PartialEq)]
struct SeenRequest {
    url: String,
    authorization: Option<String>,
    origin: Option<String>,
}
impl SeenRequest {
    fn of(req: &IncomingMessage) -> Self {
        SeenRequest { url: req.url(), authorization: req.header("authorization"), origin: req.header("origin") }
    }
    fn is_allowed(&self) -> bool {
        self.authorization.as_deref() == Some("Bearer hub-token")
    }
}

/// A hub that answers only its own token, and records what reached it.
struct FakeHub {
    port: u16,
    server: Server,
    wss: WebSocketServer,
    seen: Rc<RefCell<Vec<SeenRequest>>>,
}
impl FakeHub {
    async fn new() -> Self {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        let server = create_server(move |req, res| {
            let request = SeenRequest::of(req);
            let allowed = request.is_allowed();
            log.borrow_mut().push(request);
            if !allowed {
                res.write_head(401, Vec::<(String, String)>::new()).unwrap().end();
                return;
            }
            res.write_head(200, [("content-type", "application/octet-stream"), ("set-cookie", "nope=1")]).unwrap();
            res.end_with("frames");
        });
        let wss = WebSocketServer::new(ServerOptions { no_server: true, ..Default::default() }).unwrap();
        let (log, sockets) = (seen.clone(), wss.clone());
        server.on_upgrade(move |req, socket, head| {
            let request = SeenRequest::of(req);
            let allowed = request.is_allowed();
            log.borrow_mut().push(request);
            if !allowed {
                socket.end_with("HTTP/1.1 401 Unauthorized\r\n\r\n");
                return;
            }
            let echo = |ws: &WebSocket, _: &IncomingMessage| {
                let me = ws.downgrade();
                ws.on_message(move |data, _| {
                    let Some(ws) = me.upgrade() else { return };
                    ws.send(format!("echo:{}", String::from_utf8_lossy(data))).unwrap();
                });
            };
            sockets.handle_upgrade(req, socket, head, echo).unwrap();
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        FakeHub { port: server.port(), server, wss, seen }
    }
    fn seen(&self) -> Vec<SeenRequest> {
        self.seen.borrow().clone()
    }
    async fn close(self) {
        self.wss.close().detach();
        self.server.close_all_connections();
        self.server.close().await.unwrap();
    }
}

/// verify only for this host and device, unexpired and untampered
#[rt::test]
async fn tickets_verify_only_for_this_host_and_device_unexpired_and_untampered() {
    let gate = GateProcess::new();
    let verify = async |ticket: &str, expect: Value| {
        let mut all = json!({ "hostId": HOST, "device": DEVICE, "now": NOW });
        rt::json::spread(all.as_object_mut().unwrap(), &expect);
        gate.call(json!(["verify", SECRET, ticket, all])).await
    };
    let good = gate.ticket(json!({ "origin": "https://orq.example.ts.net" })).await;
    assert_eq!(
        verify(&good, json!({})).await,
        json!({ "ok": true, "claims": { "hostId": HOST, "device": DEVICE, "expiresAt": NOW + 120_000, "origin": "https://orq.example.ts.net" } })
    );

    let refused = async |ticket: &str, expect: Value, reason: &str| {
        assert_eq!(verify(ticket, expect).await, json!({ "ok": false, "reason": reason }), "{ticket}");
    };
    refused(&good, json!({ "now": NOW + 120_000 }), "expired").await;
    refused(&good, json!({ "hostId": "box:other" }), "host").await;
    refused(&good, json!({ "device": "UDID-2" }), "device").await;
    refused(&gate.ticket_of(8, json!({})).await, json!({}), "signature").await;
    // A payload rewritten to another device keeps its old signature: refused.
    let parts: Vec<&str> = good.split('.').collect();
    let forged = base64::encode_url(json!({ "h": HOST, "d": "UDID-2", "e": NOW + 120_000, "n": "x" }).to_string());
    refused(&format!("{}.{forged}.{}", parts[0], parts[2]), json!({ "device": "UDID-2" }), "signature").await;
    refused(&format!("{good}x"), json!({}), "signature").await;
    refused("not-a-ticket", json!({}), "malformed").await;
    gate.close().await;
}

/// use the API's identity path and ticket parameter
#[rt::test]
async fn tickets_use_the_apis_identity_path_and_ticket_parameter() {
    let gate = GateProcess::new();
    assert_eq!(
        gate.call(json!(["constants"])).await,
        json!({ "identityPath": DEVICE_HOST_IDENTITY_PATH, "ticketParam": DEVICE_STREAM_TICKET_PARAM })
    );
    gate.close().await;
}

/// answers its identity to anyone, with no secret
#[rt::test]
async fn answers_its_identity_to_anyone_with_no_secret() {
    let (hub, gate) = (FakeHub::new().await, GateProcess::new());
    let port = gate.start(hub.port).await;
    let response = get(&format!("http://127.0.0.1:{port}{DEVICE_HOST_IDENTITY_PATH}"), &[]).await;
    assert_eq!(response.header("access-control-allow-origin"), Some("*"));
    assert_eq!(response.json().await.unwrap(), json!({ "hostId": HOST, "machineId": "ts:mac" }));
    gate.close().await;
    hub.close().await;
}

/// forwards a ticketed stream with the hub's own token, and refuses anything else before the hub
#[rt::test]
async fn forwards_a_ticketed_stream_and_refuses_anything_else_before_the_hub() {
    let (hub, gate) = (FakeHub::new().await, GateProcess::new());
    let origin = format!("http://127.0.0.1:{}", gate.start(hub.port).await);
    let page = "https://orq.example.ts.net";
    let path = format!("/vendor/serve-sim/helper/{DEVICE}/stream.avcc");

    let ticket = gate.encoded_ticket(json!({ "origin": page })).await;
    let ok = get(&format!("{origin}{path}?{DEVICE_STREAM_TICKET_PARAM}={ticket}"), &[("origin", page)]).await;
    assert_eq!(ok.status(), 200);
    assert_eq!(ok.text().await.unwrap(), "frames");
    assert_eq!(ok.header("access-control-allow-origin"), Some(page));
    assert_eq!(ok.header("set-cookie"), None);
    let forwarded = SeenRequest {
        url: path.clone(),
        authorization: Some("Bearer hub-token".into()),
        origin: Some(format!("http://127.0.0.1:{}", hub.port)),
    };
    assert_eq!(hub.seen(), [forwarded]);

    let refused = async |url: String, headers: &[(&str, &str)], status: u16, why: &str| {
        assert_eq!(get(&format!("{origin}{url}"), headers).await.status(), status, "{why}");
    };
    let plain = gate.encoded_ticket(json!({})).await;
    refused(path.clone(), &[], 403, "no ticket").await;
    refused(format!("/vendor/serve-sim/helper/UDID-2/stream.avcc?ticket={plain}"), &[], 403, "another device").await;
    let other_host = gate.encoded_ticket(json!({ "hostId": "box:other" })).await;
    refused(format!("{path}?ticket={other_host}"), &[], 403, "another host").await;
    let for_page = gate.encoded_ticket(json!({ "origin": page })).await;
    refused(format!("{path}?ticket={for_page}"), &[("origin", "https://evil.example")], 403, "another page").await;
    refused(format!("/api/devices?ticket={plain}"), &[], 404, "a path naming no device").await;
    refused(format!("/api/exec?ticket={plain}"), &[], 404, "a path off the allowlist").await;
    assert_eq!(hub.seen().len(), 1);
    gate.close().await;
    hub.close().await;
}

/// relays a ticketed WebSocket and reports its viewer and its input, not serve-emu's reset-video
#[rt::test]
async fn relays_a_ticketed_websocket_and_reports_its_viewer_and_its_input() {
    let (hub, gate) = (FakeHub::new().await, GateProcess::new());
    let port = gate.start(hub.port).await;
    let origin = format!("http://127.0.0.1:{port}");
    let before = gate.events(&origin, "").await;
    assert_eq!(before["viewers"], json!({}));
    assert_eq!(before["lan"], json!(["192.168.2.6"]));
    let boot = before["boot"].as_str().unwrap();
    let since = async |last: &Value| gate.events(&origin, &format!("?boot={boot}&after={}", last["seq"])).await;

    let ticket = gate.encoded_ticket(json!({})).await;
    let url = format!("ws://127.0.0.1:{port}/vendor/serve-emu/ws?device={DEVICE}&{DEVICE_STREAM_TICKET_PARAM}={ticket}");
    let protocols = vec!["serve-emu.token.stolen".into(), "semu".into()];
    let socket = WebSocket::new(&url, ClientOptions { protocols, ..Default::default() }).unwrap();
    socket.opened().await.unwrap();
    assert_eq!(socket.protocol(), "semu");
    let watched = since(&before).await;
    assert_eq!(watched["viewers"], json!({ DEVICE: 1 }));
    assert_eq!(watched["inputs"], json!([]));

    let answer = socket.next_message();
    socket.send(r#"{"type":"reset-video"}"#).unwrap();
    assert_eq!(answer.await.unwrap().0, r#"echo:{"type":"reset-video"}"#);
    let after_reset = since(&watched).await;
    assert_eq!(after_reset["inputs"], json!([]), "reset-video is no input");

    let answer = socket.next_message();
    socket.send(r#"{"type":"touch","x":1,"y":2}"#).unwrap();
    answer.await.unwrap();
    let touched = since(&after_reset).await;
    assert_eq!(touched["inputs"], json!([DEVICE]));
    let last = hub.seen().pop().unwrap();
    assert_eq!(last.authorization.as_deref(), Some("Bearer hub-token"));
    assert!(!last.url.contains(DEVICE_STREAM_TICKET_PARAM), "the ticket stays at the gate");

    let closed = socket.closed();
    socket.close();
    closed.await;
    let mut after = touched;
    while after["viewers"].get(DEVICE).is_some() {
        after = since(&after).await;
    }
    assert_eq!(after["viewers"], json!({}));
    gate.close().await;
    hub.close().await;
}

/// refuses a WebSocket without a ticket for its device
#[rt::test]
async fn refuses_a_websocket_without_a_ticket_for_its_device() {
    let (hub, gate) = (FakeHub::new().await, GateProcess::new());
    let port = gate.start(hub.port).await;
    let ticket = gate.encoded_ticket(json!({})).await;
    let url = format!("ws://127.0.0.1:{port}/vendor/serve-emu/ws?device=UDID-2&{DEVICE_STREAM_TICKET_PARAM}={ticket}");
    let socket = WebSocket::new(&url, ClientOptions::default()).unwrap();
    let status = Deferred::new();
    let answered = status.clone();
    socket.on_unexpected_response(move |_, response| _ = answered.resolve(response.status_code()));
    assert_eq!(status.promise().await, 403);
    assert_eq!(hub.seen(), []);
    // With a listener for it, the handshake is the listener's to end, which is an error of the socket.
    socket.on_error(|_| {});
    socket.terminate();
    gate.close().await;
    hub.close().await;
}

/// answers the control routes only to the daemon's bearer, and never replays another boot's input
#[rt::test]
async fn answers_the_control_routes_only_to_the_daemons_bearer() {
    let (hub, gate) = (FakeHub::new().await, GateProcess::new());
    let origin = format!("http://127.0.0.1:{}", gate.start(hub.port).await);
    assert_eq!(get(&format!("{origin}/.orq/gate/events"), &[]).await.status(), 401);
    let other = format!("Bearer {}", gate.text(json!(["controlToken", 9])).await);
    assert_eq!(get(&format!("{origin}/.orq/gate/status"), &[("authorization", &other)]).await.status(), 401);

    let ticket = gate.encoded_ticket(json!({})).await;
    let fold = format!("{origin}/vendor/serve-emu/api/fold?device={DEVICE}&{DEVICE_STREAM_TICKET_PARAM}={ticket}");
    assert_eq!(send("POST", &fold, &[]).await.status(), 200);
    let current = gate.events(&origin, "?after=0").await;
    assert_eq!(current["inputs"], json!([]), "a caller of another boot gets the state, not old input");
    let updated = gate.events(&origin, &format!("?boot={}&after=0&machineId=ts:renamed", current["boot"].as_str().unwrap())).await;
    assert_eq!(updated["inputs"], json!([DEVICE]));
    let identity = get(&format!("{origin}{DEVICE_HOST_IDENTITY_PATH}"), &[]).await;
    assert_eq!(identity.json().await.unwrap(), json!({ "hostId": HOST, "machineId": "ts:renamed" }));
    gate.close().await;
    hub.close().await;
}
