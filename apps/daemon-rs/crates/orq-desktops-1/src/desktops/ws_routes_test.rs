//! Port of apps/daemon/src/desktops/ws-routes.test.ts
//!
//! Route-level coverage for /ws-desktop and /ws-desktop-audio against a real fastify + its WebSocket plugin. A fake unix socket stands in for
//! Xvnc's `vnc.sock`, and a fake hub for the audio encoder.
use super::super::audio::DesktopAudioSpawn;
use super::*;
use orq_api_5::api_pkg::desktop_routes;
use rt::json::{parse_bytes, stringify};
use rt::net::{Server, Socket, connect as connect_tcp, create_server};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Promise};
use std::collections::VecDeque;

const TOKEN: &str = "good-token";
const DESKTOP_ID: &str = "desk-1";

struct FakeVnc {
    path: String,
    server: Server,
    connections: RefCell<Vec<Socket>>,
    /// The accepted connections not handed out yet, and who waits for one.
    ready: RefCell<VecDeque<Socket>>,
    waiters: RefCell<VecDeque<Deferred<Socket>>>,
    _dir: TempDir,
}
impl FakeVnc {
    async fn start() -> Rc<Self> {
        let dir = temp_dir("orq-desktop-ws-");
        let path = dir.join("vnc.sock");
        let vnc = Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            let this = this.clone();
            let server = create_server(Default::default(), move |socket| {
                let Some(vnc) = this.upgrade() else { return };
                vnc.connections.borrow_mut().push(socket.clone());
                let waiter = vnc.waiters.borrow_mut().pop_front();
                match waiter {
                    Some(waiter) => _ = waiter.resolve(socket.clone()),
                    None => vnc.ready.borrow_mut().push_back(socket.clone()),
                }
            });
            Self { path: path.clone(), server, connections: RefCell::default(), ready: RefCell::default(), waiters: RefCell::default(), _dir: dir }
        });
        vnc.server.listen(&path).await.unwrap();
        vnc
    }
    /// The next connection not yet handed out (already accepted, or the next to arrive).
    fn next_connection(&self) -> Promise<Socket> {
        if let Some(ready) = self.ready.borrow_mut().pop_front() {
            return Promise::resolved(ready);
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    }
    async fn close(&self) {
        for socket in self.connections.take() {
            socket.destroy();
        }
        self.server.close().await.unwrap();
    }
}

struct FakeHub {
    sinks: RefCell<Vec<Rc<dyn DesktopAudioSink>>>,
    subscribed: Deferred<()>,
    unsubscribed: Deferred<()>,
}
impl FakeHub {
    fn new() -> Rc<Self> {
        Rc::new(Self { sinks: RefCell::default(), subscribed: Deferred::new(), unsubscribed: Deferred::new() })
    }
    async fn subscribed(&self) -> Rc<dyn DesktopAudioSink> {
        self.subscribed.promise().await;
        self.sinks.borrow()[0].clone()
    }
}
impl DesktopAudioSubscribe for FakeHub {
    fn subscribe(&self, desktop_id: &str, pulse_socket_path: &str, sink: Rc<dyn DesktopAudioSink>, _: Option<DesktopAudioSpawn>) -> Subscription {
        assert_eq!(desktop_id, DESKTOP_ID);
        assert_eq!(pulse_socket_path, "/run/desk-1/pulse/native");
        self.sinks.borrow_mut().push(sink.clone());
        sink.send_state(&desktop_audio_state(DesktopAudioAvailability::Available, None)).unwrap();
        self.subscribed.resolve(());
        let unsubscribed = self.unsubscribed.clone();
        Subscription::new(move || _ = unsubscribed.resolve(()))
    }
}

/// Every desktop unknown; override what a test uses.
fn deps() -> DesktopWsDeps {
    DesktopWsDeps {
        authorize: Rc::new(|token, _| token == Some(TOKEN)),
        vnc_socket_path: Rc::new(|_| None),
        vnc_stream: None,
        audio_source: Rc::new(|_| None),
        audio: FakeHub::new(),
        voxl_upstream: None,
    }
}
fn vnc_at(path: &str) -> DesktopWsDeps {
    let path = path.to_owned();
    DesktopWsDeps { vnc_socket_path: Rc::new(move |id| (id == DESKTOP_ID).then(|| path.clone())), ..deps() }
}
fn audio_from(hub: &Rc<FakeHub>, source: impl Fn() -> DesktopAudioSource + 'static) -> DesktopWsDeps {
    DesktopWsDeps { audio_source: Rc::new(move |id| (id == DESKTOP_ID).then(&source)), audio: hub.clone(), ..deps() }
}
fn pulse() -> DesktopAudioSource {
    DesktopAudioSource::Pulse { pulse_socket_path: "/run/desk-1/pulse/native".to_owned(), spawn: None }
}

struct App {
    app: Fastify,
    port: u16,
}
impl App {
    async fn start(deps: DesktopWsDeps) -> Self {
        let app = Fastify::default();
        app.register_websocket().await.unwrap();
        register_desktop_ws_routes(&app, deps).await.unwrap();
        app.listen((0, "127.0.0.1")).await.unwrap();
        let port = app.server().port();
        Self { app, port }
    }
    async fn close(self) {
        // A hand-built upgrade client has no WebSocket close-handshake implementation. End fixture-owned peers before fastify waits for its
        // upgraded connections.
        for client in self.app.websocket_server().unwrap().clients() {
            client.terminate();
        }
        self.app.close().await.unwrap();
    }
    fn url(&self, path: String, token: &str) -> String {
        format!("ws://127.0.0.1:{}{path}?token={}", self.port, rt::uri::encode_uri_component(token))
    }
    fn vnc(&self, token: &str) -> String {
        self.url(desktop_routes::vnc_socket(DESKTOP_ID), token)
    }
    fn audio(&self, token: &str) -> String {
        self.url(desktop_routes::audio_socket(DESKTOP_ID), token)
    }
}

fn dial(url: &str) -> WebSocket {
    WebSocket::new(url, ClientOptions::default()).unwrap()
}
async fn close_of(client: &WebSocket) -> (u16, String) {
    let (code, reason) = client.closed().await;
    (code, String::from_utf8(reason.to_vec()).unwrap())
}

/// Resolved once `socket` has received `length` bytes.
fn read_bytes(socket: &Socket, length: usize) -> Promise<String> {
    let (done, read) = (Deferred::new(), Rc::<RefCell<Vec<u8>>>::default());
    let settle = done.clone();
    socket.on_data(move |chunk| {
        let mut read = read.borrow_mut();
        read.extend_from_slice(chunk);
        if read.len() >= length {
            settle.resolve(String::from_utf8(read.clone()).unwrap());
        }
    });
    done.promise()
}

/// One masked client→server WebSocket frame (RFC 6455 §5.2), for hand-built upgrades.
fn client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < 126);
    let mask = [0x11, 0x22, 0x33, 0x44];
    let masked = payload.iter().enumerate().map(|(i, byte)| byte ^ mask[i % 4]);
    [0x80 | opcode, 0x80 | payload.len() as u8].into_iter().chain(mask).chain(masked).collect()
}

/// "both routes reject a missing or invalid token with 1008 after the upgrade"
#[rt::test]
async fn both_routes_reject_a_missing_or_invalid_token_with_1008() {
    let looked = Rc::new(Cell::new(0));
    let (vnc, audio) = (looked.clone(), looked.clone());
    let app = App::start(DesktopWsDeps {
        vnc_socket_path: Rc::new(move |_| {
            vnc.set(vnc.get() + 1);
            Some("/nonexistent".to_owned())
        }),
        audio_source: Rc::new(move |_| {
            audio.set(audio.get() + 1);
            Some(DesktopAudioSource::Unavailable("x".to_owned()))
        }),
        ..deps()
    })
    .await;
    let without = app.vnc(TOKEN).split('?').next().unwrap().to_owned();
    for url in [app.vnc("bad"), app.audio("bad"), without] {
        let client = dial(&url);
        let closed = client.closed();
        client.opened().await.unwrap();
        let (code, reason) = closed.await;
        assert_eq!((code, &reason[..]), (1008, &b"unauthorized"[..]));
    }
    assert_eq!(looked.get(), 0);
    app.close().await;
}

/// "a desktop that isn't running closes with 1011"
#[rt::test]
async fn a_desktop_that_isnt_running_closes_with_1011() {
    let dir = temp_dir("orq-desktop-ws-");
    let vnc_path = Rc::<RefCell<Option<String>>>::default();
    let path = vnc_path.clone();
    let app = App::start(DesktopWsDeps { vnc_socket_path: Rc::new(move |_| path.borrow().clone()), ..deps() }).await;
    let not_running = (1011, "desktop not running".to_owned());
    for url in [app.vnc(TOKEN), app.audio(TOKEN)] {
        assert_eq!(close_of(&dial(&url)).await, not_running);
    }
    // Known but its socket is gone (Xvnc died between lookup and connect).
    *vnc_path.borrow_mut() = Some(dir.join("missing.sock"));
    assert_eq!(close_of(&dial(&app.vnc(TOKEN))).await, not_running);
    app.close().await;
}

/// "RFB relay round trip: binary both ways, either side closing closes both"
#[rt::test]
async fn rfb_relay_round_trip_binary_both_ways() {
    let vnc = FakeVnc::start().await;
    let app = App::start(vnc_at(&vnc.path)).await;

    let client = dial(&app.vnc(TOKEN));
    let connection = vnc.next_connection();
    client.opened().await.unwrap();
    let upstream = connection.await;

    let from_server = client.next_message();
    upstream.write("RFB 003.008\n");
    assert_eq!(from_server.await.unwrap(), (Bytes::from_static(b"RFB 003.008\n"), true));

    let received = read_bytes(&upstream, 12);
    client.send(Bytes::from_static(b"RFB 003.008\n")).unwrap();
    assert_eq!(received.await, "RFB 003.008\n");

    // Upstream closing closes the client.
    let closed = client.closed();
    upstream.end();
    assert_eq!(closed.await.0, 1000);

    // Client closing closes the upstream.
    let second = dial(&app.vnc(TOKEN));
    let connection = vnc.next_connection();
    second.opened().await.unwrap();
    let upstream = connection.await;
    let upstream_closed = Deferred::new();
    let closed = upstream_closed.clone();
    upstream.once_close(move || _ = closed.resolve(()));
    upstream.resume();
    second.close();
    upstream_closed.promise().await;
    app.close().await;
    vnc.close().await;
}

/// "bytes sent before the upstream connects are delivered in order"
#[rt::test]
async fn bytes_sent_before_the_upstream_connects_are_delivered_in_order() {
    let vnc = FakeVnc::start().await;
    let app = App::start(vnc_at(&vnc.path)).await;

    // Hand-built upgrade with frames in the SAME write: they reach the route as the upgrade's `head`, before its unix connect can complete, so
    // they go through the pre-open queue. A text ping rides along and must not reach the VNC socket.
    let request = format!(
        "GET {}?token={TOKEN} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: MDEyMzQ1Njc4OWFiY2RlZg==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        desktop_routes::vnc_socket(DESKTOP_ID),
        app.port
    );
    let frames = [
        client_frame(0x2, b"one|"),
        client_frame(0x1, br#"{"type":"ping","t":7}"#),
        client_frame(0x2, b"two|"),
        client_frame(0x2, b"three"),
    ];
    let raw = connect_tcp((app.port, "127.0.0.1"));
    let connection = vnc.next_connection();
    raw.write([request.into_bytes(), frames.concat()].concat());

    let expected = "one|two|three";
    assert_eq!(read_bytes(&connection.await, expected.len()).await, expected);

    // Then many messages in a burst from a normal client keep their order too.
    let client = dial(&app.vnc(TOKEN));
    let connection = vnc.next_connection();
    let burst = client.clone();
    client.on_open(move || (0..200).for_each(|i| burst.send(Bytes::from(format!("{i:03},"))).unwrap()));
    let received = read_bytes(&connection.await, 200 * 4).await;
    assert_eq!(received, (0..200).map(|i| format!("{i:03},")).collect::<String>());
    client.close();
    raw.destroy();
    app.close().await;
    vnc.close().await;
}

/// "ping is answered with pong on the same socket, queued behind RFB data already sent"
#[rt::test]
async fn ping_is_answered_with_pong_queued_behind_rfb_data() {
    let vnc = FakeVnc::start().await;
    let app = App::start(vnc_at(&vnc.path)).await;

    let client = dial(&app.vnc(TOKEN));
    let connection = vnc.next_connection();
    client.opened().await.unwrap();
    let upstream = connection.await;
    let forwarded = Rc::<RefCell<Vec<u8>>>::default();
    let seen = forwarded.clone();
    upstream.on_data(move |chunk| seen.borrow_mut().extend_from_slice(chunk));

    // The viewer stops reading while the desktop pushes 4 MB (under the 8 MB HWM, so the relay reads it all and queues it on the WebSocket).
    // Once the fake Xvnc's write has been handed to the kernel, at most the unix socket's buffer is still unread by the relay, so nearly all of
    // it is queued ahead of the pong.
    client.pause();
    const TOTAL: usize = 4 * 1024 * 1024;
    let written = Deferred::new();
    let flushed = written.clone();
    upstream.write_cb(vec![0xab; TOTAL], move |_| _ = flushed.resolve(()));
    written.promise().await;

    let (before_pong, binary_total) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let (pong, done) = (Rc::<RefCell<Option<Value>>>::default(), Deferred::new());
    let (before, total, answer, all) = (before_pong.clone(), binary_total.clone(), pong.clone(), done.clone());
    client.on_message(move |data, binary| {
        if binary {
            total.set(total.get() + data.len());
            if answer.borrow().is_none() {
                before.set(before.get() + data.len());
            }
        } else {
            *answer.borrow_mut() = Some(parse_bytes(data).unwrap());
        }
        if answer.borrow().is_some() && total.get() >= TOTAL {
            all.resolve(());
        }
    });
    client.send(stringify(&json!({ "type": "ping", "t": 1234.5 }))).unwrap();
    client.send("not json").unwrap();
    client.send(stringify(&json!({ "type": "other" }))).unwrap();
    client.resume();
    done.promise().await;

    assert_eq!(*pong.borrow(), Some(json!({ "type": "pong", "t": 1234.5 })));
    assert_eq!(binary_total.get(), TOTAL);
    assert!(before_pong.get() >= TOTAL - 1024 * 1024, "only {} RFB bytes preceded the pong", before_pong.get());

    // Control frames never reach the VNC socket: a later binary frame arrives alone.
    let marker = read_bytes(&upstream, 3);
    client.send(Bytes::from_static(b"end")).unwrap();
    marker.await;
    assert_eq!(*forwarded.borrow(), b"end");
    client.close();
    app.close().await;
    vnc.close().await;
}

/// Collects `client`'s messages; resolved once there are `count`.
fn collect(client: &WebSocket, count: usize) -> Promise<Vec<(Bytes, bool)>> {
    let (done, got) = (Deferred::new(), Rc::<RefCell<Vec<(Bytes, bool)>>>::default());
    let settle = done.clone();
    client.on_message(move |data, binary| {
        got.borrow_mut().push((data.clone(), binary));
        if got.borrow().len() == count {
            settle.resolve(got.borrow().clone());
        }
    });
    done.promise()
}

/// "audio route: state message first, then framed packets; ping/pong; close unsubscribes"
#[rt::test]
async fn audio_route_state_message_first_then_framed_packets() {
    let fake = FakeHub::new();
    let app = App::start(audio_from(&fake, pulse)).await;

    let client = dial(&app.audio(TOKEN));
    let got_all = collect(&client, 4);
    client.opened().await.unwrap();
    let sink = fake.subscribed().await;
    assert_eq!(sink.buffered_amount(), 0);
    let packets: [Bytes; 2] = [vec![1, 0, 0, 0, 0, 0, 0, 0, 0xf4, 1, 2].into(), vec![1, 0, 0, 0, 0, 0, 0, 1, 0xf4, 3].into()];
    for packet in &packets {
        sink.send(packet.clone()).unwrap();
    }
    client.send(stringify(&json!({ "type": "ping" }))).unwrap();
    let messages = got_all.await;

    assert_eq!(messages.iter().map(|(_, binary)| *binary).collect::<Vec<_>>(), [false, true, true, false]);
    let state = json!({ "type": "state", "audio": "available", "sampleRate": 48000, "channels": 2, "frameMs": 10 });
    assert_eq!(parse_bytes(&messages[0].0).unwrap(), state);
    assert_eq!([&messages[1].0, &messages[2].0], [&packets[0], &packets[1]]);
    assert_eq!(parse_bytes(&messages[3].0).unwrap(), json!({ "type": "pong" }));

    client.close();
    fake.unsubscribed.promise().await;
    app.close().await;
}

/// "audio route: sink.close (desktop stopped) closes the socket with 1011"
#[rt::test]
async fn audio_route_sink_close_closes_the_socket_with_1011() {
    let fake = FakeHub::new();
    let app = App::start(audio_from(&fake, pulse)).await;
    let client = dial(&app.audio(TOKEN));
    let closed = client.closed();
    fake.subscribed().await.close();
    let (code, reason) = closed.await;
    assert_eq!((code, &reason[..]), (1011, &b"desktop not running"[..]));
    fake.unsubscribed.promise().await;
    app.close().await;
}

/// "audio route: running without audio sends state unavailable and stays open for pings"
#[rt::test]
async fn audio_route_without_audio_sends_unavailable_and_stays_open() {
    let fake = FakeHub::new();
    let app = App::start(audio_from(&fake, || DesktopAudioSource::Unavailable("pulseaudio is not installed".to_owned()))).await;
    let client = dial(&app.audio(TOKEN));
    let two = collect(&client, 2);
    let pinger = client.clone();
    client.once_message(move |_, _| pinger.send(stringify(&json!({ "type": "ping" }))).unwrap());
    let messages = two.await;
    assert!(messages.iter().all(|(_, binary)| !binary));
    assert_eq!(
        messages.iter().map(|(data, _)| parse_bytes(data).unwrap()).collect::<Vec<_>>(),
        [
            json!({
                "type": "state",
                "audio": "unavailable",
                "reason": "pulseaudio is not installed",
                "sampleRate": 48000,
                "channels": 2,
                "frameMs": 10
            }),
            json!({ "type": "pong" })
        ]
    );
    assert!(client.is_open());
    assert!(fake.sinks.borrow().is_empty());
    client.close();
    app.close().await;
}
