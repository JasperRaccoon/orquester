//! Port of apps/daemon/src/devtools-routes.test.ts
//!
//! Route-level coverage for the two DevTools proxies: the remote-only gate, the traversal 404 short-circuit, `?token=` auth, the
//! pre-handshake client-message queue, and the loopback Host rewrite. A fake `ws` upstream stands in for Chromium so no real browser launches.
use crate::support::{LOCAL, REMOTE, call, q, resolved, server};
use async_trait::async_trait;
use fastify::{Fastify, Inject};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_root_2::browsers::DevtoolsEndpoint;
use orq_root_7::daemon_index::{BrowserTabs, CreateServerOptions, Services};
use rt::{Deferred, Result};
use std::cell::Cell;
use std::rc::Rc;
use ws::{ClientOptions, ServerOptions, WebSocket, WebSocketServer};

const BROWSER_ID: &str = "tab-abc";
const TARGET_ID: &str = "TARGET-1";

struct Browsers {
    upstream_port: i64,
    port_calls: Cell<i64>,
}
#[async_trait(?Send)]
impl BrowserTabs for Browsers {
    async fn devtools_port(&self, _: &str) -> Result<i64> {
        self.port_calls.set(self.port_calls.get() + 1);
        Ok(self.upstream_port)
    }
    async fn devtools_endpoint(self: Rc<Self>, _: &str) -> Result<DevtoolsEndpoint> {
        Ok(DevtoolsEndpoint { port: self.upstream_port, target_id: TARGET_ID.into() })
    }
}

struct Harness {
    app: Fastify,
    auth: TestAuthSessions,
    browsers: Rc<Browsers>,
    /// A fake loopback ws upstream in place of the tab's Chromium debug port; tests that never dial it trigger no connection.
    upstream: WebSocketServer,
}
async fn harness(options: CreateServerOptions) -> Harness {
    let upstream = WebSocketServer::new(ServerOptions { host: Some("127.0.0.1".into()), port: Some(0), ..ServerOptions::default() }).unwrap();
    upstream.listening().await.unwrap();
    let browsers = Rc::new(Browsers { upstream_port: upstream.port().into(), port_calls: Cell::new(0) });
    let auth = test_auth_sessions().await;
    let services = Services { auth_sessions: Some(auth.auth_sessions.clone()), browsers: Some(browsers.clone()), ..Services::default() };
    let app = server(resolved("/nonexistent-orquester-test", "/nonexistent-orquester-test"), services, options);
    Harness { app, auth, browsers, upstream }
}
impl Harness {
    async fn listen(&self) -> u16 {
        self.app.listen((0, "127.0.0.1")).await.unwrap();
        self.app.server().port()
    }
    /// The DevTools socket's URL with the owner's token.
    async fn socket_url(&self) -> String {
        format!("ws://127.0.0.1:{}/ws-devtools/{BROWSER_ID}?token={}", self.listen().await, q(&self.auth.token))
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.upstream.close().await.unwrap();
    }
}

/// asset route 404s on path traversal and never reaches upstream
#[rt::test]
async fn asset_route_404s_on_path_traversal_and_never_reaches_upstream() {
    let h = harness(REMOTE).await;
    let res = call(&h.app, "GET", &format!("/devtools-frontend/{BROWSER_ID}/..%2fjson%2flist")).await;
    assert_eq!(res.status_code, 404);
    // devtools_port is only consulted after the sanitizer passes; a rejected path must short-circuit before any upstream lookup.
    assert_eq!(h.browsers.port_calls.get(), 0);
    h.close().await;
}

/// asset + ws routes are absent on the local (unix) transport
#[rt::test]
async fn asset_and_ws_routes_are_absent_on_the_local_transport() {
    let h = harness(LOCAL).await;
    let asset = call(&h.app, "GET", &format!("/devtools-frontend/{BROWSER_ID}/inspector.html")).await;
    assert_eq!(asset.status_code, 404);

    // The WS route is gated to remote too; the upgrade request finds no route and is refused (never upgraded). inject routes it without a
    // real socket.
    let upgrade = Inject::get(format!("/ws-devtools/{BROWSER_ID}"))
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("sec-websocket-version", "13");
    assert_eq!(h.app.inject(upgrade).await.unwrap().status_code, 404);
    h.close().await;
}

/// ws route rejects a missing/invalid token with 1008 on the remote transport
#[rt::test]
async fn ws_route_rejects_a_missing_token_with_1008() {
    let h = harness(REMOTE).await;
    h.upstream.on_connection(|socket, _| socket.close());
    let client = WebSocket::new(&format!("ws://127.0.0.1:{}/ws-devtools/{BROWSER_ID}", h.listen().await), ClientOptions::default()).unwrap();
    client.opened().await.expect("the socket opens before it is refused");
    assert_eq!(client.closed().await.0, 1008);
    h.close().await;
}

/// ws route preserves a client message sent before the upstream handshake
#[rt::test]
async fn ws_route_preserves_a_client_message_sent_before_the_upstream_handshake() {
    let h = harness(REMOTE).await;
    let received = Deferred::new();
    let message = received.promise();
    h.upstream.on_connection(move |socket, _| {
        let received = received.clone();
        socket.on_message(move |data, _| _ = received.resolve(data.to_vec()));
    });
    let client = WebSocket::new(&h.socket_url().await, ClientOptions::default()).unwrap();
    // Sent synchronously on open, before the daemon's upstream handshake can complete, to prove the pre-open queue delivers it.
    let opened = client.clone();
    client.on_open(move || opened.send("CDP_ENABLE").unwrap());
    assert_eq!(message.await, b"CDP_ENABLE");
    client.close();
    h.close().await;
}

/// ws route forwards the loopback Host header to upstream
#[rt::test]
async fn ws_route_forwards_the_loopback_host_header_to_upstream() {
    let h = harness(REMOTE).await;
    let seen = Deferred::new();
    let host = seen.promise();
    h.upstream.on_connection(move |_, request| _ = seen.resolve(request.header("host")));
    let client = WebSocket::new(&h.socket_url().await, ClientOptions::default()).unwrap();
    assert_eq!(host.await, Some(format!("127.0.0.1:{}", h.browsers.upstream_port)));
    client.close();
    h.close().await;
}
