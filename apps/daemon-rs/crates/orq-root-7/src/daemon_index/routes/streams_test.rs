//! The event stream and the WebSockets over a loopback port of the test's own: the token check, what goes each way, and what ends them.
use crate::daemon_index::testing::{remote, test_server};
use crate::daemon_index::{BrowserTabs, EventBus, Services};
use async_trait::async_trait;
use fastify::{Fastify, Inject};
use orq_api_5::api_pkg::{BrowserKeyKind, BrowserNavAction, BrowserPointerButton, BrowserPointerKind, BrowserTouchKind, BrowserTouchPoint, BrowserViewportMode};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_root_2::browsers::{BrowserSink, DevtoolsEndpoint};
use orq_root_3::broadcaster::{Broadcaster, Sink};
use rt::events::Subscription;
use rt::fetch::RequestInit;
use rt::json::{self, Value};
use rt::stream::Bytes;
use rt::testing::temp_dir;
use rt::{Deferred, Error, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, SendOptions, ServerOptions, WebSocket, WebSocketServer};

const TAB: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

/// One tab, `TAB`, whose sink sends a frame as soon as it is subscribed.
#[derive(Default)]
struct OneTab {
    ended: Rc<Cell<usize>>,
    pointers: RefCell<Vec<(BrowserPointerKind, f64, f64, BrowserPointerButton, i64, i64)>>,
    touches: RefCell<Vec<(BrowserTouchKind, Vec<BrowserTouchPoint>)>>,
    /// The keys, navigations and viewports asked for.
    others: Cell<usize>,
    devtools_port: Cell<Option<i64>>,
}

#[async_trait(?Send)]
impl BrowserTabs for OneTab {
    async fn subscribe(self: Rc<Self>, id: &str, sink: Rc<dyn BrowserSink>) -> Result<Subscription> {
        if id != TAB {
            return Err(Error::new("no such tab"));
        }
        sink.on_frame(&Bytes::from_static(b"jpeg"));
        let ended = self.ended.clone();
        Ok(Subscription::new(move || ended.set(ended.get() + 1)))
    }
    fn dispatch_pointer(&self, _: &str, kind: BrowserPointerKind, x: f64, y: f64, button: BrowserPointerButton, modifiers: i64, clicks: i64) {
        self.pointers.borrow_mut().push((kind, x, y, button, modifiers, clicks));
    }
    fn dispatch_touch(&self, _: &str, kind: BrowserTouchKind, points: &[BrowserTouchPoint]) {
        self.touches.borrow_mut().push((kind, points.to_vec()));
    }
    fn dispatch_key(&self, _: &str, _: BrowserKeyKind, _: &str, _: &str, _: Option<&str>, _: i64, _: Option<i64>) {
        self.others.set(self.others.get() + 1);
    }
    async fn navigate(self: Rc<Self>, _: &str, _: BrowserNavAction, _: Option<&str>) -> Result<()> {
        self.others.set(self.others.get() + 1);
        Ok(())
    }
    async fn set_viewport(self: Rc<Self>, _: &str, _: BrowserViewportMode) -> Result<()> {
        self.others.set(self.others.get() + 1);
        Ok(())
    }
    async fn devtools_endpoint(self: Rc<Self>, _: &str) -> Result<DevtoolsEndpoint> {
        let port = self.devtools_port.get().ok_or_else(|| Error::new("not running"))?;
        Ok(DevtoolsEndpoint { port, target_id: "target".into() })
    }
}

/// The event bus, telling when a client was added and when it was removed.
#[derive(Default)]
struct WatchedBus {
    bus: Rc<Broadcaster>,
    added: Deferred<()>,
    removed: Deferred<()>,
}

impl EventBus for WatchedBus {
    fn broadcaster(self: Rc<Self>) -> Rc<Broadcaster> {
        self.bus.clone()
    }
    fn add(&self, sink: Rc<dyn Sink>) {
        self.bus.add(sink);
        self.added.resolve(());
    }
    fn remove(&self, sink: &Rc<dyn Sink>) {
        self.bus.remove(sink);
        self.removed.resolve(());
    }
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.bus.publish(channel, r#type, payload);
    }
}

struct Listening {
    app: Fastify,
    auth: TestAuthSessions,
    port: u16,
}

async fn listening(services: Services) -> Listening {
    let auth = test_auth_sessions().await;
    let root = temp_dir("orq-streams-");
    let app = test_server(&root, Services { auth_sessions: Some(auth.auth_sessions.clone()), ..services }, remote());
    app.listen((0, "127.0.0.1")).await.unwrap();
    let port = app.server().port();
    Listening { app, auth, port }
}

impl Listening {
    fn connect(&self, path: &str, token: &str) -> WebSocket {
        WebSocket::new(&format!("ws://127.0.0.1:{}{path}?token={token}", self.port), ClientOptions::default()).unwrap()
    }
    async fn revoke(&self) {
        let session = self.auth.auth_sessions.verify(Some(&self.auth.token)).unwrap();
        assert!(self.auth.auth_sessions.revoke(&session.id).await.unwrap());
    }
}

async fn next_json(client: &WebSocket) -> Value {
    let (data, binary) = client.next_message().await.unwrap();
    assert!(!binary);
    json::parse(std::str::from_utf8(&data).unwrap()).unwrap()
}

#[rt::test]
async fn an_event_reaches_the_stream_until_its_session_is_revoked() {
    let bus = Rc::new(WatchedBus::default());
    let h = listening(Services { broadcaster: Some(bus.clone()), ..Services::default() }).await;
    assert_eq!(h.app.inject(Inject::get("/events")).await.unwrap().status_code, 401);

    let init = RequestInit { headers: [("authorization", h.auth.bearer.as_str())].into(), ..Default::default() };
    // The head does not wait for the first line.
    let response = rt::fetch(format!("http://127.0.0.1:{}/events", h.port), init).await.unwrap();
    bus.added.promise().await;
    // Another project's git status is not for a stream that watches none.
    bus.publish("git", "project.git.changed", json!({ "projectPath": "/elsewhere" }));
    bus.publish("todos", "todo.created", json!({ "id": "t1" }));
    assert_eq!(response.status(), 200);
    assert_eq!(response.header("content-type"), Some("application/x-ndjson"));
    let reader = response.body().unwrap().get_reader().unwrap();
    let line = reader.read().await.unwrap().unwrap();
    let event = json::parse(std::str::from_utf8(&line).unwrap().trim_end()).unwrap();
    assert_eq!((&event["type"], &event["payload"]), (&json!("todo.created"), &json!({ "id": "t1" })));

    h.revoke().await;
    assert!(reader.read().await.is_err(), "the revoked session's stream is destroyed");
    bus.removed.promise().await;
    h.app.close().await.unwrap();
}

/// A client that stopped reading is let go of, not written to for ever.
#[rt::test]
async fn an_event_stream_nobody_reads_is_closed() {
    let bus = Rc::new(WatchedBus::default());
    let h = listening(Services { broadcaster: Some(bus.clone()), ..Services::default() }).await;
    let init = RequestInit { headers: [("authorization", h.auth.bearer.as_str())].into(), ..Default::default() };
    let _unread = rt::fetch(format!("http://127.0.0.1:{}/events", h.port), init).await.unwrap();
    bus.added.promise().await;
    let megabyte = json!("x".repeat(1024 * 1024));
    for _ in 0..64 {
        bus.publish("todos", "todo.created", megabyte.clone());
    }
    bus.removed.promise().await;
    h.app.close().await.unwrap();
}

/// Also "a malformed frame on the browser socket is ignored" (websocket-plugin.test.ts).
#[rt::test]
async fn a_browser_client_gets_frames_and_drives_its_tab_until_revoked() {
    let tab = Rc::new(OneTab::default());
    let h = listening(Services { browsers: Some(tab.clone()), ..Services::default() }).await;
    let (code, reason) = h.connect("/ws-browser", "bad").closed().await;
    assert_eq!((code, &reason[..]), (1008, &b"unauthorized"[..]));

    let client = h.connect("/ws-browser", &h.auth.token);
    client.opened().await.unwrap();
    client.send(r#"{"t":"sub","id":"gone"}"#).unwrap();
    assert_eq!(next_json(&client).await, json!({ "t": "end", "id": "gone" }));
    client.send(json::stringify(&json!({ "t": "sub", "id": TAB }))).unwrap();
    let (frame, binary) = client.next_message().await.unwrap();
    assert!(binary);
    assert_eq!((frame[0], &frame[1..37], &frame[37..]), (1, TAB.as_bytes(), &b"jpeg"[..]));

    for ignored in ["not json", "null", "1"] {
        client.send(ignored).unwrap();
    }
    let malformed = [json!({ "kind": "start" }), json!({ "kind": "move", "points": [null] }), json!({ "kind": "tap", "points": [] })];
    for touch in malformed.into_iter().chain([json!({ "kind": "start", "points": [{ "x": 1, "y": 2 }] }), json!({ "kind": "end" })]) {
        let mut frame = json!({ "t": "touch", "id": TAB });
        frame.as_object_mut().unwrap().extend(touch.as_object().unwrap().clone());
        client.send(json::stringify(&frame)).unwrap();
    }
    for unknown in [
        json!({ "t": "pointer", "id": TAB, "kind": "tap", "x": 1, "y": 2, "button": "left" }),
        json!({ "t": "key", "id": TAB, "kind": "press", "key": "a", "code": "KeyA", "text": "a" }),
        json!({ "t": "nav", "id": TAB, "action": "stop" }),
        json!({ "t": "viewport", "id": TAB, "mode": "tablet" }),
    ] {
        client.send(json::stringify(&unknown)).unwrap();
    }
    client.send(json::stringify(&json!({ "t": "pointer", "id": TAB, "kind": "down", "x": 1.5, "y": 2, "button": "left", "modifiers": 0, "clickCount": 1 }))).unwrap();
    client.send(r#"{"t":"ping"}"#).unwrap();
    assert_eq!(next_json(&client).await, json!({ "t": "pong" }));
    assert_eq!(*tab.pointers.borrow(), [(BrowserPointerKind::Down, 1.5, 2.0, BrowserPointerButton::Left, 0, 1)]);
    assert_eq!(*tab.touches.borrow(), [(BrowserTouchKind::Start, vec![BrowserTouchPoint { x: 1.0, y: 2.0 }]), (BrowserTouchKind::End, vec![])]);
    assert_eq!(tab.others.get(), 0);

    let closed = client.closed();
    h.revoke().await;
    assert_eq!(closed.await.0, 1008);
    h.app.close().await.unwrap();
    assert_eq!(tab.ended.get(), 1, "a gone client's subscription ended");
}

#[rt::test]
async fn the_devtools_relay_keeps_early_messages_and_carries_both_ways() {
    let tab = Rc::new(OneTab::default());
    let h = listening(Services { browsers: Some(tab.clone()), ..Services::default() }).await;
    let path = format!("/ws-devtools/{TAB}");
    let (code, reason) = h.connect(&path, &h.auth.token).closed().await;
    assert_eq!((code, &reason[..]), (1011, &b"browser tab not running"[..]));

    let chrome = WebSocketServer::new(ServerOptions { port: Some(0), host: Some("127.0.0.1".into()), ..Default::default() }).unwrap();
    chrome.listening().await.unwrap();
    let host = Rc::new(RefCell::new(None));
    let asked = host.clone();
    chrome.on_connection(move |socket, request| {
        *asked.borrow_mut() = Some((request.url(), request.header("host"), request.header("origin")));
        let echo = socket.clone();
        socket.on_message(move |data, binary| echo.send_with(data, SendOptions::binary(binary)).unwrap());
    });
    tab.devtools_port.set(Some(chrome.port().into()));

    let client = h.connect(&path, &h.auth.token);
    client.opened().await.unwrap();
    let (echoed, both) = (Rc::new(RefCell::new(Vec::new())), Deferred::new());
    let (messages, done) = (echoed.clone(), both.clone());
    client.on_message(move |data, binary| {
        messages.borrow_mut().push((data.clone(), binary));
        if messages.borrow().len() == 2 {
            done.resolve(());
        }
    });
    client.send("text").unwrap();
    client.send(&b"bytes"[..]).unwrap();
    both.promise().await;
    assert_eq!(*echoed.borrow(), [(Bytes::from_static(b"text"), false), (Bytes::from_static(b"bytes"), true)]);
    let seen = host.borrow().clone().unwrap();
    assert_eq!(seen, ("/devtools/page/target".to_owned(), Some(format!("127.0.0.1:{}", chrome.port())), None));

    let closed = client.closed();
    chrome.clients().iter().for_each(|socket| socket.close());
    let (code, reason) = closed.await;
    assert_eq!((code, &reason[..]), (1000, &b"devtools upstream closed"[..]));
    h.app.close().await.unwrap();
    chrome.close().await.unwrap();
}
