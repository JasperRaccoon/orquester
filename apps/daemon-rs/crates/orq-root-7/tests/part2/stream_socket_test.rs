//! Port of apps/daemon/src/stream-socket.test.ts
use crate::support::{REMOTE, server};
use fastify::Fastify;
use orq_api_5::api_pkg::{EventMessage, EventsHelloPayload, decode_stream_data};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_root_3::broadcaster::{Broadcaster, Resumed};
use orq_root_7::daemon_index::Services;
use orq_root_7::stream_socket::{StreamSocketTarget, serve_stream_socket};
use rt::Deferred;
use rt::http::{self, HttpHeaders, ServerResponse};
use rt::json::{self, Value, from_value, parse, parse_as};
use rt::net::ListenOptions;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use ws::{ClientOptions, PerMessageDeflate, ServerOptions, WebSocket, WebSocketServer};

/// A client whose frames are awaited one by one.
struct Client {
    socket: WebSocket,
    frames: Rc<RefCell<(VecDeque<String>, Deferred<()>)>>,
    lines: RefCell<VecDeque<String>>,
}

impl Client {
    async fn connect(url: &str) -> Self {
        let socket = WebSocket::new(url, ClientOptions::default()).unwrap();
        let frames = Rc::new(RefCell::new((VecDeque::new(), Deferred::new())));
        let heard = frames.clone();
        socket.on_message(move |raw, _| {
            let mut heard = heard.borrow_mut();
            heard.0.push_back(String::from_utf8(raw.to_vec()).unwrap());
            std::mem::take(&mut heard.1).resolve(());
        });
        let client = Self { socket, frames, lines: RefCell::default() };
        assert_eq!(client.control().await, json!({ "t": "ready" }));
        client
    }
    async fn frame(&self) -> String {
        loop {
            let (frame, more) = {
                let mut frames = self.frames.borrow_mut();
                (frames.0.pop_front(), frames.1.promise())
            };
            match frame {
                Some(frame) => return frame,
                None => more.await,
            }
        }
    }
    async fn control(&self) -> Value {
        parse(&self.frame().await).unwrap()
    }
    /// The next event of stream `id`; one of a stream just closed may still be on its way.
    async fn event(&self, id: &str) -> EventMessage {
        loop {
            let line = self.lines.borrow_mut().pop_front();
            if let Some(line) = line {
                return parse_as(&line).unwrap();
            }
            let frame = self.frame().await;
            if let Some(data) = decode_stream_data(&frame).filter(|data| data.id == id) {
                self.lines.borrow_mut().extend(data.chunk.split('\n').filter(|line| !line.is_empty()).map(str::to_owned));
            }
        }
    }
    fn send(&self, message: Value) {
        self.socket.send(json::stringify(&message)).unwrap();
    }
}

/// A listening daemon and one `/ws-streams` client.
struct Daemon {
    app: Fastify,
    auth: TestAuthSessions,
    broadcaster: Rc<Broadcaster>,
    client: Client,
    port: u16,
    _root: TempDir,
}

impl Daemon {
    fn url(&self, path: &str) -> String {
        format!("ws://127.0.0.1:{}{path}?token={}", self.port, self.auth.token)
    }
    async fn close(self) {
        self.client.socket.terminate();
        self.app.close().await.unwrap();
    }
}

async fn stream_client() -> Daemon {
    let (root, auth, broadcaster) = (temp_dir("orq-stream-socket-"), test_auth_sessions().await, Rc::new(Broadcaster::new()));
    let services = Services { auth_sessions: Some(auth.auth_sessions.clone()), broadcaster: Some(broadcaster.clone()), ..Services::default() };
    let app = server(&root, services, REMOTE);
    app.listen((0, "127.0.0.1")).await.unwrap();
    let port = app.server().port();
    let client = Client::connect(&format!("ws://127.0.0.1:{port}/ws-streams?token={}", auth.token)).await;
    Daemon { app, auth, broadcaster, client, port, _root: root }
}

fn hello(event: EventMessage) -> EventsHelloPayload {
    assert_eq!((event.r#type.as_str(), event.seq), ("events.hello", None));
    from_value(event.payload).unwrap()
}

/// a client that comes back gets the events it missed, over the compressed socket
#[rt::test]
async fn a_client_that_comes_back_gets_the_events_it_missed_over_the_compressed_socket() {
    let daemon = stream_client().await;
    let (client, broadcaster) = (&daemon.client, &daemon.broadcaster);
    assert_eq!(client.socket.extensions(), "permessage-deflate");
    client.send(json!({ "t": "open", "id": "a", "path": "/events?after=0" }));
    let first = hello(client.event("a").await);
    assert!(!first.resumed);
    broadcaster.publish("test", "one", json!({ "text": "ñ" }));
    let seen = client.event("a").await;
    assert_eq!((seen.r#type.as_str(), seen.seq, seen.payload), ("one", Some(first.seq + 1), json!({ "text": "ñ" })));

    client.send(json!({ "t": "close", "id": "a" }));
    broadcaster.publish("test", "two", json!({}));
    client.send(json!({ "t": "open", "id": "b", "path": format!("/events?after={}&epoch={}", first.seq + 1, first.epoch) }));
    assert!(hello(client.event("b").await).resumed);
    assert_eq!(client.event("b").await.r#type, "two");
    broadcaster.publish("test", "three", json!({}));
    assert_eq!(client.event("b").await.r#type, "three");
    daemon.close().await;
}

/// a cursor of another daemon process, or older than what is kept, is not resumed
#[test]
fn a_cursor_of_another_daemon_process_or_older_than_what_is_kept_is_not_resumed() {
    let broadcaster = Broadcaster::new();
    let epoch = broadcaster.resume(0.0, None).hello.epoch;
    for i in 0..3000 {
        broadcaster.publish("test", "event", json!(i));
    }
    for (after, epoch) in [(2990.0, "another"), (1.0, &epoch), (3001.0, &epoch), (f64::NAN, &epoch)] {
        assert!(!broadcaster.resume(after, Some(epoch)).hello.resumed, "{after} of {epoch}");
    }
    let Resumed { hello, missed } = broadcaster.resume(2998.0, Some(&epoch));
    let missed: Vec<Value> = missed.iter().map(|data| parse_as::<EventMessage>(data).unwrap().payload).collect();
    assert_eq!((hello.resumed, missed), (true, vec![json!(2998), json!(2999)]));
}

/// only the event streams are served, and a refused one ends with its status
#[rt::test]
async fn only_the_event_streams_are_served_and_a_refused_one_ends_with_its_status() {
    let daemon = stream_client().await;
    let client = &daemon.client;
    client.send(json!({ "t": "open", "id": "a", "path": "/api/info" }));
    assert_eq!(client.control().await, json!({ "t": "end", "id": "a", "status": 400 }));
    client.send(json!({ "t": "open", "id": "b", "path": "/events?project=/etc" }));
    let refused = client.control().await;
    assert_eq!((&refused["t"], &refused["id"]), (&json!("end"), &json!("b")));
    assert!(refused["status"].as_i64().unwrap() >= 400);
    // No HTTP request can carry this path.
    client.send(json!({ "t": "open", "id": "c", "path": "/events?project=/a b" }));
    assert_eq!(client.control().await, json!({ "t": "end", "id": "c", "status": 400 }));
    daemon.close().await;
}

/// revoking the session closes its socket, and a bad token never opens one
#[rt::test]
async fn revoking_the_session_closes_its_socket_and_a_bad_token_never_opens_one() {
    let daemon = stream_client().await;
    let session = daemon.auth.auth_sessions.verify(Some(&daemon.auth.token)).unwrap();
    let closed = daemon.client.socket.closed();
    assert!(daemon.auth.auth_sessions.revoke(&session.id).await.unwrap());
    assert_eq!(closed.await.0, 1008);
    let refused = WebSocket::new(&daemon.url("/ws-streams"), ClientOptions::default()).unwrap();
    assert_eq!(refused.closed().await.0, 1008);
    daemon.close().await;
}

/// sockets that carry frames already compressed do not negotiate compression
#[rt::test]
async fn sockets_that_carry_frames_already_compressed_do_not_negotiate_compression() {
    let daemon = stream_client().await;
    let socket = WebSocket::new(&daemon.url("/ws-browser"), ClientOptions::default()).unwrap();
    socket.opened().await.unwrap();
    assert_eq!(socket.extensions(), "");
    socket.terminate();
    daemon.close().await;
}

/// `serve_stream_socket` alone, over a listener whose every answer is `answer`'s: the client, and the server's side of its socket.
async fn served(answer: impl Fn(&ServerResponse) + 'static) -> (Client, WebSocket, WebSocketServer, http::Server) {
    let listener = http::create_server(move |_, res| answer(res));
    listener.listen(ListenOptions { port: 0, host: Some("127.0.0.1".into()), ..Default::default() }).await.unwrap();
    let per_message_deflate = PerMessageDeflate::from(true);
    let options = ServerOptions { port: Some(0), host: Some("127.0.0.1".into()), per_message_deflate, ..Default::default() };
    let wss = WebSocketServer::new(options).unwrap();
    wss.listening().await.unwrap();
    let (port, accepted) = (listener.port(), Deferred::new());
    let accept = accepted.clone();
    wss.on_connection(move |socket, _| {
        serve_stream_socket(socket, StreamSocketTarget { host: "127.0.0.1".into(), port, headers: HttpHeaders::new() });
        accept.resolve(socket.clone());
    });
    let client = Client::connect(&format!("ws://127.0.0.1:{}", wss.port())).await;
    let socket = accepted.promise().await;
    (client, socket, wss, listener)
}

/// A character whose bytes come in two reads is decoded whole.
#[rt::test]
async fn a_character_split_between_two_chunks_comes_whole() {
    let rest = Deferred::new();
    let come = rest.promise();
    let (client, _, wss, listener) = served(move |res| {
        res.write("a\u{f1}".as_bytes()[..2].to_vec());
        let (res, come) = (res.clone(), come.clone());
        rt::spawn(async move {
            come.await;
            res.end_with("\u{f1}b".as_bytes()[1..].to_vec());
        })
        .detach();
    })
    .await;
    client.send(json!({ "t": "open", "id": "a", "path": "/events" }));
    assert_eq!(client.frame().await, "a\na");
    rest.resolve(());
    assert_eq!(client.frame().await, "a\n\u{f1}b");
    assert_eq!(client.control().await, json!({ "t": "end", "id": "a" }));
    client.socket.terminate();
    wss.close().await.unwrap();
    listener.close().await.unwrap();
}

/// A client that stops reading makes its streams wait, and gets every byte in order once it reads again.
#[rt::test]
async fn a_client_that_stops_reading_stops_its_streams() {
    const LINES: usize = 40_000;
    // Barely compressible, so the socket really fills up.
    let line = |i: usize| format!("{i} {}\n", rt::crypto::sha256().update(&i.to_string()).digest_hex().repeat(12));
    let body: String = (0..LINES).map(line).collect();
    let sent = body.clone();
    let (client, socket, wss, listener) = served(move |res| res.end_with(sent.clone())).await;
    client.socket.pause();
    client.send(json!({ "t": "open", "id": "a", "path": "/events" }));
    while socket.buffered_amount() < 1024 * 1024 {
        rt::promise::tick().await;
    }
    client.socket.resume();
    let mut read = String::new();
    while read.len() < body.len() {
        let frame = client.frame().await;
        // It does not grow with the stream, which is read faster than it is compressed.
        assert!(socket.buffered_amount() < 2 * 1024 * 1024, "{}", socket.buffered_amount());
        read.push_str(decode_stream_data(&frame).unwrap().chunk);
    }
    assert!(read == body);
    assert_eq!(client.control().await, json!({ "t": "end", "id": "a" }));
    client.socket.terminate();
    wss.close().await.unwrap();
    listener.close().await.unwrap();
}
