//! Port of apps/daemon/src/desktops/ws-routes.voxl.test.ts
//!
//! The /ws-desktop-voxl relay against a real fastify + its WebSocket plugin and a fake voxl (a `ws` server on 127.0.0.1 that checks what voxl
//! checks: the Bearer password, the Host, no Origin).
use super::super::audio::DesktopAudioSpawn;
use super::super::voxl_streams::VoxlUnavailableError;
use super::*;
use orq_api_5::api_pkg::desktop_routes;
use rt::{Deferred, Promise};
use std::collections::VecDeque;
use ws::{ServerOptions, WebSocketServer};

const TOKEN: &str = "good-token";
const DESKTOP_ID: &str = "desk-1";
const PASSWORD: &str = "0123456789abcdef";

/// What an upgrade request said of these headers.
#[derive(Debug, PartialEq)]
struct Upgrade {
    authorization: Option<String>,
    host: Option<String>,
    origin: Option<String>,
    extensions: Option<String>,
}

struct FakeVoxl {
    port: u16,
    /// The upgrade requests' headers, in order.
    upgrades: Rc<RefCell<Vec<Upgrade>>>,
    /// The clients not handed out yet, and who waits for one.
    ready: Rc<RefCell<VecDeque<WebSocket>>>,
    waiters: Rc<RefCell<VecDeque<Deferred<WebSocket>>>>,
    server: WebSocketServer,
}
impl FakeVoxl {
    async fn start() -> Self {
        let upgrades = Rc::<RefCell<Vec<Upgrade>>>::default();
        let seen = upgrades.clone();
        let server = WebSocketServer::new(ServerOptions {
            host: Some("127.0.0.1".to_owned()),
            port: Some(0),
            path: Some("/ws".to_owned()),
            // As voxl's login and access checks: the password, an IP Host, no foreign Origin.
            verify_client: Some(Rc::new(move |info, done| {
                let header = |name: &str| info.req.header(name);
                let upgrade = Upgrade {
                    authorization: header("authorization"),
                    host: header("host"),
                    origin: header("origin"),
                    extensions: header("sec-websocket-extensions"),
                };
                let authorized = upgrade.authorization == Some(format!("Bearer {PASSWORD}"));
                let foreign = upgrade.origin.is_some();
                seen.borrow_mut().push(upgrade);
                match (authorized, foreign) {
                    (true, false) => done.accept(),
                    (true, true) => done.reject(403),
                    (false, _) => done.reject(401),
                }
            })),
            ..Default::default()
        })
        .unwrap();
        server.listening().await.unwrap();
        let ready = Rc::<RefCell<VecDeque<WebSocket>>>::default();
        let waiters = Rc::<RefCell<VecDeque<Deferred<WebSocket>>>>::default();
        let (accepted, waiting) = (ready.clone(), waiters.clone());
        server.on_connection(move |ws, _| {
            let waiter = waiting.borrow_mut().pop_front();
            match waiter {
                Some(waiter) => _ = waiter.resolve(ws.clone()),
                None => accepted.borrow_mut().push_back(ws.clone()),
            }
        });
        Self { port: server.port(), upgrades, ready, waiters, server }
    }
    fn next_client(&self) -> Promise<WebSocket> {
        if let Some(ready) = self.ready.borrow_mut().pop_front() {
            return Promise::resolved(ready);
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    }
    /// A lease, and what its release resolves.
    fn lease(&self, password: &str) -> (VoxlLease, Promise<()>) {
        let (port, released) = (self.port, Deferred::new());
        let promise = released.promise();
        let lease = VoxlLease {
            port,
            password: password.to_owned(),
            connect: Rc::new(move || Box::pin(async move { Ok(rt::net::connected((port, "127.0.0.1")).await?.into()) })),
            release: Rc::new(move || _ = released.resolve(())),
        };
        (lease, promise)
    }
    async fn close(&self) {
        for ws in self.server.clients() {
            ws.terminate();
        }
        self.server.close().await.unwrap();
    }
}

/// Not used by these tests.
struct NoAudio;
impl DesktopAudioSubscribe for NoAudio {
    fn subscribe(&self, _: &str, _: &str, _: Rc<dyn DesktopAudioSink>, _: Option<DesktopAudioSpawn>) -> Subscription {
        unreachable!("no audio socket here")
    }
}

type Upstream = Rc<dyn Fn(&str) -> Option<AcquireVoxl>>;
fn leasing(lease: &VoxlLease) -> Upstream {
    let lease = lease.clone();
    Rc::new(move |_| {
        let lease = lease.clone();
        Some(Rc::new(move || {
            let lease = lease.clone();
            Box::pin(async move { Ok(lease) })
        }))
    })
}

struct App {
    app: Fastify,
    port: u16,
}
impl App {
    async fn start(voxl_upstream: Upstream) -> Self {
        let app = Fastify::default();
        app.register_websocket().await.unwrap();
        let deps = DesktopWsDeps {
            authorize: Rc::new(|token, _| token == Some(TOKEN)),
            vnc_socket_path: Rc::new(|_| None),
            vnc_stream: None,
            audio_source: Rc::new(|_| None),
            audio: Rc::new(NoAudio),
            voxl_upstream: Some(voxl_upstream),
        };
        register_desktop_ws_routes(&app, deps).await.unwrap();
        app.listen((0, "127.0.0.1")).await.unwrap();
        let port = app.server().port();
        Self { app, port }
    }
    async fn close(self) {
        for client in self.app.websocket_server().unwrap().clients() {
            client.terminate();
        }
        self.app.close().await.unwrap();
    }
    fn url(&self, token: &str) -> String {
        format!("ws://127.0.0.1:{}{}?token={}", self.port, desktop_routes::voxl_socket(DESKTOP_ID), rt::uri::encode_uri_component(token))
    }
}

fn dial(url: &str) -> WebSocket {
    WebSocket::new(url, ClientOptions::default()).unwrap()
}

/// The next `count` messages on `ws`, as they arrived.
fn messages(ws: &WebSocket, count: usize) -> Promise<Vec<(bool, Bytes)>> {
    let (done, got) = (Deferred::new(), Rc::<RefCell<Vec<(bool, Bytes)>>>::default());
    let settle = done.clone();
    ws.on_message(move |data, binary| {
        if settle.is_settled() {
            return;
        }
        got.borrow_mut().push((binary, data.clone()));
        if got.borrow().len() == count {
            settle.resolve(got.take());
        }
    });
    done.promise()
}
fn text(text: &'static str) -> (bool, Bytes) {
    (false, Bytes::from_static(text.as_bytes()))
}
fn binary(bytes: &'static [u8]) -> (bool, Bytes) {
    (true, Bytes::from_static(bytes))
}

/// "voxl relay: a missing or wrong token closes with 1008 and never reaches voxl"
#[rt::test]
async fn a_missing_or_wrong_token_closes_with_1008() {
    let asked = Rc::new(Cell::new(0));
    let count = asked.clone();
    let app = App::start(Rc::new(move |_| {
        count.set(count.get() + 1);
        None
    }))
    .await;
    let without = app.url(TOKEN).split('?').next().unwrap().to_owned();
    for url in [without, app.url("bad")] {
        assert_eq!(dial(&url).closed().await.0, 1008);
    }
    assert_eq!(asked.get(), 0);
    app.close().await;
}

/// "voxl relay: voxl dialed with the Bearer password, a loopback Host and no Origin; frames 1:1 both ways"
#[rt::test]
async fn voxl_dialed_with_the_bearer_password_frames_1_to_1() {
    let voxl = FakeVoxl::start().await;
    let (lease, released) = voxl.lease(PASSWORD);
    let app = App::start(leasing(&lease)).await;
    // The browser's Origin stays on its side of the relay.
    let origin = Some("https://orquester.example.com".to_owned());
    let client = WebSocket::new(&app.url(TOKEN), ClientOptions { origin, ..Default::default() }).unwrap();
    client.opened().await.unwrap();
    let upstream = voxl.next_client().await;
    let expected = Upgrade {
        authorization: Some(format!("Bearer {PASSWORD}")),
        host: Some(format!("127.0.0.1:{}", voxl.port)),
        origin: None,
        extensions: None, // permessage-deflate is off
    };
    assert_eq!(voxl.upgrades.borrow()[0], expected);

    // voxl → viewer: a text hello, then binary frames, boundaries kept.
    const HELLO: &str = r#"{"t":"hello","w":1280,"h":800}"#;
    let to_viewer = messages(&client, 3);
    upstream.send(HELLO).unwrap();
    upstream.send(Bytes::from_static(&[1, 2, 3])).unwrap();
    upstream.send(Bytes::from_static(&[4])).unwrap();
    assert_eq!(to_viewer.await, [text(HELLO), binary(&[1, 2, 3]), binary(&[4])]);

    // viewer → voxl: text commands as sent (an oversized `sz` clamped, a malformed one dropped), binary as is.
    let to_voxl = messages(&upstream, 4);
    for command in ["a,7", "sz,99999,100", "sz,abc", "kf"] {
        client.send(command).unwrap();
    }
    client.send(Bytes::from_static(&[9, 9])).unwrap();
    assert_eq!(to_voxl.await, [text("a,7"), text("sz,7680,240"), text("kf"), binary(&[9, 9])]);

    // voxl closing closes the viewer with its code; the lease goes with it.
    let closed = client.closed();
    upstream.close_with(4001, "bye").unwrap();
    assert_eq!(closed.await, (4001, Bytes::from_static(b"bye")));
    released.await;
    app.close().await;
    voxl.close().await;
}

/// "voxl relay: the viewer closing closes voxl's socket and releases the lease"
#[rt::test]
async fn the_viewer_closing_closes_voxls_socket_and_releases_the_lease() {
    let voxl = FakeVoxl::start().await;
    let (lease, released) = voxl.lease(PASSWORD);
    let app = App::start(leasing(&lease)).await;
    let client = dial(&app.url(TOKEN));
    client.opened().await.unwrap();
    let upstream_closed = voxl.next_client().await.closed();
    client.close_with(1000, "done").unwrap();
    assert_eq!(upstream_closed.await.0, 1000);
    released.await;
    app.close().await;
    voxl.close().await;
}

/// "voxl relay: every frame arrives intact and in order through a viewer that stops reading (past the high-water mark)"
#[rt::test]
async fn every_frame_arrives_intact_through_a_viewer_that_stops_reading() {
    let voxl = FakeVoxl::start().await;
    let (mut lease, _) = voxl.lease(PASSWORD);
    // The relay's connection to voxl.
    let relayed = Rc::<RefCell<Option<Duplex>>>::default();
    let (connect, dialed) = (lease.connect.clone(), relayed.clone());
    lease.connect = Rc::new(move || {
        let (connecting, dialed) = (connect(), dialed.clone());
        Box::pin(async move {
            let stream = connecting.await?;
            *dialed.borrow_mut() = Some(stream.clone());
            Ok(stream)
        })
    });
    let app = App::start(leasing(&lease)).await;
    let client = dial(&app.url(TOKEN));
    client.opened().await.unwrap();
    let upstream = voxl.next_client().await;
    // 48 MiB in 1 MiB frames while the viewer reads nothing: far past the relay's 8 MiB mark, so the relay pauses voxl's socket and must resume
    // it as the viewer drains.
    let relayed = relayed.take().expect("connected");
    let stalled = Deferred::new();
    let (stream, paused) = (relayed.clone(), stalled.clone());
    // A pause that outlives the turn is the relay's own: the WebSocket parser ends its pauses at once.
    relayed.on_data(move |_| {
        let (stream, paused) = (stream.clone(), paused.clone());
        rt::time::set_timeout(0, move || {
            if stream.is_paused() {
                paused.resolve("paused");
            }
        });
    });
    const FRAMES: usize = 48;
    const FRAME: usize = 1024 * 1024;
    client.pause();
    let received = messages(&client, FRAMES);
    let sent: Vec<Promise<bool>> = (0..FRAMES)
        .map(|i| {
            let sent = Deferred::new();
            let done = sent.clone();
            upstream.send_cb(vec![i as u8; FRAME], SendOptions::default(), move |result| _ = done.resolve(result.is_ok())).unwrap();
            sent.promise()
        })
        .collect();
    let sent = rt::spawn(async move {
        for sent in sent {
            assert!(sent.await);
        }
        "read everything"
    });
    assert_eq!(rt::promise::race([stalled.promise(), sent.clone()]).await, "paused");
    client.resume();
    let got = received.await;
    sent.await;
    assert_eq!(got.len(), FRAMES);
    for (i, (binary, data)) in got.iter().enumerate() {
        assert!(binary);
        assert_eq!(data.len(), FRAME);
        assert!(data.iter().all(|byte| usize::from(*byte) == i), "frame {i} intact");
    }
    app.close().await;
    voxl.close().await;
}

/// "voxl relay: a desktop without voxl, voxl that cannot start, or a refused password closes with 1011"
#[rt::test]
async fn no_voxl_a_failed_start_or_a_refused_password_closes_with_1011() {
    let voxl = FakeVoxl::start().await;
    let (wrong, released) = voxl.lease("wrong-password");
    let cannot_start: Upstream =
        Rc::new(|_| Some(Rc::new(|| Box::pin(async { Err(VoxlUnavailableError::new("voxl exited while starting (1)").into()) }))));
    for upstream in [Rc::new(|_: &str| None) as Upstream, cannot_start, leasing(&wrong)] {
        let app = App::start(upstream).await;
        assert_eq!(dial(&app.url(TOKEN)).closed().await, (1011, Bytes::from_static(b"voxl unavailable")));
        app.close().await;
    }
    released.await;
    voxl.close().await;
}
