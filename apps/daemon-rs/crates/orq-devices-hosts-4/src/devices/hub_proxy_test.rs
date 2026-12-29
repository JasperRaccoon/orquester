//! Port of apps/daemon/src/devices/hub-proxy.test.ts
//!
//! The hub proxy against a fake hub on a random port, through the real device routes: allowlists, methods, the device check, the hub token,
//! header stripping, the MJPEG still-frame repeat, the WebSocket relay with its control handoff, and viewer counts.
use super::super::http_routes::{DeviceHttpRoutesDeps, register_device_http_routes};
use super::super::ws_routes::{DeviceWsDeps, register_device_ws_routes};
use super::*;
use fastify::Fastify;
use orq_api_5::api_pkg::{DeviceController, DeviceHostKind, DeviceLeaseSummary, DevicePlatform, device_routes};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_devices_3::devices::service::DeviceService;
use orq_devices_3::devices::testing::{
    FakeDeviceHost, FakeHostFactory, FakeViewerCount, TestDeviceService, TestDeviceServiceOptions, start_test_device_service,
};
use rt::Deferred;
use rt::abort::AbortController;
use rt::fetch::{RequestInit, Response, fetch};
use rt::json;
use ws::{ServerOptions, WebSocketServer};

#[derive(Clone)]
struct HubRequest {
    method: String,
    url: String,
    headers: Rc<HttpHeaders>,
    body: String,
}
#[derive(Clone)]
struct HubUpgrade {
    url: String,
    headers: Rc<HttpHeaders>,
}

struct FakeHub {
    origin: String,
    server: http::Server,
    sockets: WebSocketServer,
    requests: Rc<RefCell<Vec<HubRequest>>>,
    upgrades: Rc<RefCell<Vec<HubUpgrade>>>,
    socket: Rc<RefCell<Option<WebSocket>>>,
}

fn frame(n: u8) -> Vec<u8> {
    [&b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\n\r\n"[..], &[0xff, 0xd8, n, 0xd9], b"\r\n"].concat()
}

impl FakeHub {
    async fn start() -> Self {
        let requests: Rc<RefCell<Vec<HubRequest>>> = Rc::default();
        let seen = requests.clone();
        let server = http::create_server(move |req, res| {
            let (seen, req, res) = (seen.clone(), req.clone(), res.clone());
            let body: Rc<RefCell<Vec<u8>>> = Rc::default();
            let chunks = body.clone();
            req.on_data(move |chunk| chunks.borrow_mut().extend_from_slice(chunk));
            let request = req.clone();
            req.on_end(move || {
                let url = request.url();
                seen.borrow_mut().push(HubRequest {
                    method: request.method(),
                    url: url.clone(),
                    headers: request.headers(),
                    body: String::from_utf8(body.borrow().clone()).unwrap(),
                });
                if url.contains("stream.mjpeg") {
                    res.write_head(200, HttpHeaders::from([("content-type", "multipart/x-mixed-replace; boundary=frame")])).unwrap();
                    // Stays open and quiet.
                    res.write(frame(1));
                    return;
                }
                let headers =
                    [("content-type", "application/json"), ("set-cookie", "hub=1"), ("access-control-allow-origin", "*"), ("x-secret", "no")];
                res.write_head(200, HttpHeaders::from(headers)).unwrap();
                res.end_with(json::stringify(&json!({ "ok": true, "url": url })));
            });
        });
        let sockets = WebSocketServer::new(ServerOptions {
            server: Some(server.clone()),
            handle_protocols: Some(Rc::new(|protocols, _| protocols.iter().find(|protocol| *protocol == "other").cloned())),
            ..Default::default()
        })
        .unwrap();
        let upgrades: Rc<RefCell<Vec<HubUpgrade>>> = Rc::default();
        let socket: Rc<RefCell<Option<WebSocket>>> = Rc::default();
        let (upgraded, last) = (upgrades.clone(), socket.clone());
        sockets.on_connection(move |socket, req| {
            *last.borrow_mut() = Some(socket.clone());
            upgraded.borrow_mut().push(HubUpgrade { url: req.url(), headers: req.headers() });
            socket.send(vec![0x53u8, 0x45, 0x4d, 0x55]).unwrap();
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        Self { origin: format!("http://127.0.0.1:{}", server.port()), server, sockets, requests, upgrades, socket }
    }
    fn last_request(&self) -> HubRequest {
        self.requests.borrow().last().unwrap().clone()
    }
    async fn close(&self) {
        for client in self.sockets.clients() {
            client.terminate();
        }
        let closed = self.sockets.close();
        self.server.close_all_connections();
        self.server.close().await.unwrap();
        closed.await.unwrap();
    }
}

struct Setup {
    hub: FakeHub,
    host: Rc<FakeDeviceHost>,
    svc: TestDeviceService,
    app: Fastify,
    port: u16,
    /// Resolves once the host heard that nobody watches a device any more.
    viewers_closed: Deferred<()>,
    lease: DeviceLeaseSummary,
    device: String,
}
impl Setup {
    async fn new() -> Self {
        Self::with_token(Some("hub-secret")).await
    }
    async fn with_token(token: Option<&str>) -> Self {
        let hub = FakeHub::start().await;
        let host = FakeDeviceHost::local();
        host.hub_origin_value.replace(hub.origin.clone());
        host.hub_token_value.replace(token.map(str::to_owned));
        let factory = FakeHostFactory::new(DeviceHostKind::Local, &[DevicePlatform::Android], vec![host.clone()]);
        let options = TestDeviceServiceOptions::new(vec![factory]).settings(json!({ "android": { "enabled": true } }));
        let svc = start_test_device_service(options).await.unwrap();
        let input = json::from_value(json!({ "platform": "android" })).unwrap();
        let lease = svc.service.tool_open("t1", input, &AbortController::new().signal()).await.unwrap().lease;
        let device = lease.device_id.clone().unwrap();
        let viewers_closed = Deferred::new();
        let (app, port) = start_app(&svc.service, viewers_closed.clone()).await;
        Self { hub, host, svc, app, port, viewers_closed, lease, device }
    }
    fn hub_url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, device_routes::hub("local", path))
    }
    fn socket_url(&self, path: &str) -> String {
        let join = if path.contains('?') { '&' } else { '?' };
        format!("ws://127.0.0.1:{}{}{join}token=good", self.port, device_routes::socket("local", path))
    }
    async fn request(&self, method: &str, path: &str, body: Option<&str>) -> Response {
        let headers = match body {
            Some(_) => HttpHeaders::from([("content-type", "application/json")]),
            None => HttpHeaders::new(),
        };
        let init = RequestInit { method: Some(method.to_owned()), headers: headers.into(), body: body.into(), ..Default::default() };
        fetch(self.hub_url(path), init).await.unwrap()
    }
    async fn status(&self, method: &str, path: &str, body: Option<&str>) -> u16 {
        self.request(method, path, body).await.status()
    }
    fn controller(&self) -> DeviceController {
        self.svc.service.lease(&self.lease.id).unwrap().controller
    }
    async fn close(self) {
        for client in self.app.websocket_server().unwrap().clients() {
            client.terminate();
        }
        self.app.close().await.unwrap();
        self.svc.cleanup().await.unwrap();
        self.hub.close().await;
    }
}

async fn start_app(service: &Rc<DeviceService>, viewers_closed: Deferred<()>) -> (Fastify, u16) {
    let (leases, input, active, viewers, devices) = (service.clone(), service.clone(), service.clone(), service.clone(), service.clone());
    let proxy = create_hub_proxy(HubProxyDeps {
        lease_on_device: Rc::new(move |host_id, device| leases.lease_on_device(host_id, device).map(|lease| lease.id)),
        user_input: Rc::new(move |host_id, device| input.user_input(host_id, device)),
        viewer_active: Rc::new(move |lease_id| active.viewer_active(lease_id)),
        viewers_changed: Some(Rc::new(move |host_id, device, count| {
            viewers.stream_viewers(host_id, device, count);
            if count == 0 {
                viewers_closed.resolve(());
            }
        })),
        logger: rt::console::silent(),
    });
    let devices: Rc<dyn Fn() -> Option<Rc<DeviceService>>> = Rc::new(move || Some(devices.clone()));
    let hub_proxy: Rc<dyn Fn() -> Rc<dyn HubProxy>> = Rc::new(move || proxy.clone());
    let app = Fastify::default();
    app.register_websocket().await.unwrap();
    register_device_http_routes(
        &app,
        DeviceHttpRoutesDeps { devices: devices.clone(), hub_proxy: hub_proxy.clone(), logger: Some(rt::console::silent()) },
    );
    let authorize = Rc::new(|token: Option<&str>, _: &WebSocket| token == Some("good"));
    register_device_ws_routes(&app, DeviceWsDeps { authorize, devices, hub_proxy }).await.unwrap();
    app.listen((0, "127.0.0.1")).await.unwrap();
    let port = app.server().port();
    (app, port)
}

/// "HTTP: allowlisted paths only, methods per path, the device must be leased here"
#[rt::test]
async fn http_allowlisted_paths_only_methods_per_path_the_device_must_be_leased_here() {
    let t = Setup::new().await;
    let device = &t.device;
    let body = Some("{}");
    assert_eq!(t.status("GET", "api/devices", None).await, 200);
    assert_eq!(t.status("POST", "api/devices", body).await, 405);
    assert_eq!(t.status("DELETE", "api/devices", None).await, 405);
    assert_eq!(t.status("GET", "vendor/serve-sim/exec", None).await, 404);
    assert_eq!(t.status("POST", "vendor/serve-sim/exec-ws", body).await, 404);
    assert_eq!(t.status("GET", "vendor/serve-emu/api/devices", None).await, 404);
    assert_eq!(t.status("GET", "api/devices/../vendor/serve-sim/exec", None).await, 404);
    // serve-sim's grid start is the box host's own call; clients never reach it.
    assert_eq!(t.status("POST", "vendor/serve-sim/grid/api/start", body).await, 404);
    // serve-sim screenshots the first booted simulator without `device`: it must name a leased one.
    assert_eq!(t.status("POST", "vendor/serve-sim/api/screenshot", body).await, 400);
    assert_eq!(t.status("POST", "vendor/serve-sim/api/screenshot?device=OTHER-UDID", body).await, 404);
    assert_eq!(t.status("POST", &format!("vendor/serve-sim/api/screenshot?device={device}"), body).await, 200);
    // serve-emu answers its screenshot to POST (the panel's poll fallback).
    assert_eq!(t.status("POST", &format!("vendor/serve-emu/api/screenshot?device={device}"), body).await, 200);
    assert_eq!(t.status("POST", "vendor/serve-emu/api/screenshot", body).await, 400);
    assert_eq!(t.status("POST", "vendor/serve-emu/api/screenshot?device=emulator-9999", body).await, 404);
    assert_eq!(t.status("GET", "vendor/serve-sim/helper/OTHER-UDID/stream.avcc", None).await, 404);
    t.close().await;
}

/// "HTTP: the hub token goes upstream as a bearer; client credentials, cookies and forwarding headers never do"
#[rt::test]
async fn http_the_hub_token_goes_upstream_as_a_bearer_client_credentials_cookies_and_forwarding_headers_never_do() {
    let t = Setup::new().await;
    let headers = HttpHeaders::from([
        ("authorization", "Bearer client-bearer"),
        ("cookie", "orq=session"),
        ("dpop", "proof"),
        ("origin", "https://orquester.example"),
        ("x-forwarded-for", "1.2.3.4"),
        ("x-forwarded-proto", "https"),
        ("accept", "application/json"),
    ]);
    let init = RequestInit { headers: headers.into(), ..Default::default() };
    let response = fetch(format!("{}?token=client-bearer&x=1", t.hub_url("api/devices")), init).await.unwrap();
    assert_eq!(response.status(), 200);
    let seen = t.hub.last_request();
    assert_eq!(seen.url, "/api/devices?x=1");
    assert_eq!(seen.headers.get("authorization"), Some("Bearer hub-secret"));
    for name in ["cookie", "dpop", "x-forwarded-for", "x-forwarded-proto"] {
        assert!(!seen.headers.has(name), "{name}");
    }
    assert_eq!(seen.headers.get("origin"), Some(t.hub.origin.as_str()));
    assert_eq!(seen.headers.get("host"), Some(Url::parse(&t.hub.origin).unwrap().host()));
    assert_eq!(seen.headers.get("accept"), Some("application/json"));
    for name in ["set-cookie", "access-control-allow-origin", "x-secret"] {
        assert_eq!(response.header(name), None, "{name}");
    }
    assert_eq!(response.header("cache-control"), Some("no-store, no-transform"));
    assert_eq!(response.json().await.unwrap(), json!({ "ok": true, "url": "/api/devices?x=1" }));
    t.close().await;
}

/// "HTTP: a hub without a token gets no authorization header; a POST body streams through"
#[rt::test]
async fn http_a_hub_without_a_token_gets_no_authorization_header_a_post_body_streams_through() {
    let t = Setup::with_token(None).await;
    let body = json::stringify(&json!({ "format": "jpeg" }));
    let init = RequestInit {
        method: Some("POST".into()),
        headers: HttpHeaders::from([("content-type", "application/json"), ("authorization", "Bearer client")]).into(),
        body: body.as_str().into(),
        ..Default::default()
    };
    let response = fetch(t.hub_url(&format!("vendor/serve-emu/api/screenshot?device={}", t.device)), init).await.unwrap();
    assert_eq!(response.status(), 200);
    let seen = t.hub.last_request();
    assert!(!seen.headers.has("authorization"));
    assert_eq!((seen.method, seen.body), ("POST".to_owned(), body));
    t.close().await;
}

/// "HTTP: a hub that does not answer is a 502, for a POST whose body was already read too"
#[rt::test]
async fn http_a_hub_that_does_not_answer_is_a_502_for_a_post_whose_body_was_already_read_too() {
    let t = Setup::new().await;
    let closed = http::create_server(|_, _| {});
    closed.listen((0, "127.0.0.1")).await.unwrap();
    t.host.hub_origin_value.replace(format!("http://127.0.0.1:{}", closed.port()));
    closed.close().await.unwrap();
    let path = format!("vendor/serve-emu/api/fold?device={}", t.device);
    for (method, body) in [("GET", None), ("POST", Some(r#"{"posture":"closed"}"#))] {
        let response = t.request(method, &path, body).await;
        assert_eq!(response.status(), 502);
        assert_eq!(response.json().await.unwrap()["code"], "UNAVAILABLE");
    }
    t.close().await;
}

/// "HTTP: the fold route — reading is watching, a POST is the user's input; the panel's URL (with ?token=) works"
#[rt::test]
async fn http_the_fold_route_reading_is_watching_a_post_is_the_users_input_the_panels_url_works() {
    let t = Setup::new().await;
    let device = t.device.clone();
    // A stray `?token=` on the URL (the panel now sends the bearer as a header) never reaches the hub.
    let path = format!("vendor/serve-emu/api/fold?token=client-bearer&device={device}");
    assert_eq!(t.status("GET", &path, None).await, 200);
    assert_eq!(t.hub.last_request().url, format!("/vendor/serve-emu/api/fold?device={device}"), "the client's token never reaches the hub");
    assert_eq!(t.controller(), DeviceController::Agent, "reading the posture leaves control alone");

    let body = json::stringify(&json!({ "posture": "closed" }));
    assert_eq!(t.status("POST", &path, Some(&body)).await, 200);
    let seen = t.hub.last_request();
    assert_eq!((seen.method.as_str(), &seen.body, seen.headers.get("authorization")), ("POST", &body, Some("Bearer hub-secret")));
    assert_eq!(t.controller(), DeviceController::User, "folding takes control");

    assert_eq!(t.status("DELETE", &format!("vendor/serve-emu/api/fold?device={device}"), None).await, 405);
    assert_eq!(t.status("POST", "vendor/serve-emu/api/fold", None).await, 400);
    assert_eq!(t.status("POST", "vendor/serve-emu/api/fold?device=emulator-9999", None).await, 404);
    t.close().await;
}

/// "HTTP: an MJPEG stream repeats its still frame, counts viewers, and leaves agent control intact"
#[rt::test]
async fn http_an_mjpeg_stream_repeats_its_still_frame_counts_viewers_and_leaves_agent_control_intact() {
    let t = Setup::new().await;
    assert_eq!(t.controller(), DeviceController::Agent);

    // A stream: the hub sends one part and goes quiet; the proxy repeats it once.
    let url = t.hub_url(&format!("vendor/serve-sim/helper/{}/stream.mjpeg", t.device));
    let request = http::get(RequestOptions::from_url(&Url::parse(&url).unwrap())).unwrap();
    let response = request.response().await.unwrap();
    assert_eq!(response.headers().get("cache-control"), Some("no-store, no-transform"));
    let (twice, received) = (Deferred::new(), Rc::<RefCell<Vec<u8>>>::default());
    let done = twice.clone();
    response.on_data(move |chunk| {
        let mut received = received.borrow_mut();
        received.extend_from_slice(chunk);
        if received.len() >= frame(1).len() * 2 {
            done.resolve(received.clone());
        }
    });
    let received = twice.promise().await;
    request.destroy();
    assert_eq!(received[..frame(1).len() * 2], [frame(1), frame(1)].concat());
    assert_eq!(t.controller(), DeviceController::Agent, "watching never takes control");
    // The viewer was counted while the stream was open, and leaves.
    t.viewers_closed.promise().await;
    let count = |count| FakeViewerCount { device_id: t.device.clone(), count };
    assert_eq!(*t.host.viewer_counts.borrow(), [count(1), count(0)]);
    t.close().await;
}

fn dial(url: &str, protocols: &[&str]) -> WebSocket {
    let protocols = protocols.iter().map(|protocol| protocol.to_string()).collect();
    WebSocket::new(url, ClientOptions { protocols, ..Default::default() }).unwrap()
}

async fn close_of(socket: &WebSocket) -> (u16, String) {
    let (code, reason) = socket.closed().await;
    (code, String::from_utf8(reason.to_vec()).unwrap())
}

/// "WebSocket: the relay adds the hub token, drops client token subprotocols, pumps frames, and hands control over on input only"
#[rt::test]
async fn websocket_the_relay_adds_the_hub_token_drops_client_token_subprotocols_pumps_frames_and_hands_control_over_on_input_only() {
    let t = Setup::new().await;
    let path = format!("vendor/serve-emu/ws?device={}&frame-meta=1", t.device);
    let client = dial(&t.socket_url(&path), &["serve-emu.token.stolen", "other"]);
    let first = client.next_message();
    client.opened().await.unwrap();
    assert_eq!(first.await.unwrap(), (Bytes::from_static(&[0x53, 0x45, 0x4d, 0x55]), true));
    let upgrade = t.hub.upgrades.borrow().last().unwrap().clone();
    assert_eq!(upgrade.url, format!("/{path}"));
    assert_eq!(upgrade.headers.get("authorization"), Some("Bearer hub-secret"));
    assert_eq!(upgrade.headers.get("origin"), Some(t.hub.origin.as_str()));
    assert_eq!(upgrade.headers.get("sec-websocket-protocol"), Some("other"));

    // A keyframe request is not input: watching never changes control.
    let hub_socket = t.hub.socket.borrow().clone().unwrap();
    let text = json::stringify(&json!({ "type": "reset-video" }));
    let reset = hub_socket.next_message();
    client.send(text.clone()).unwrap();
    assert_eq!(reset.await.unwrap(), (text.into(), false));
    assert_eq!(t.controller(), DeviceController::Agent);
    // A touch is: the user takes control at once, and the frame still goes through.
    let text = json::stringify(&json!({ "type": "touch", "action": "down", "x": 0.5, "y": 0.5 }));
    let touch = hub_socket.next_message();
    client.send(text.clone()).unwrap();
    assert_eq!(touch.await.unwrap(), (text.into(), false));
    assert_eq!(t.controller(), DeviceController::User);
    assert_eq!(t.host.viewer_counts.borrow().last(), Some(&FakeViewerCount { device_id: t.device.clone(), count: 1 }));

    let closed = client.closed();
    client.close();
    closed.await;
    t.viewers_closed.promise().await;
    t.close().await;
}

/// "WebSocket: off-list paths and devices not leased here are refused"
#[rt::test]
async fn websocket_off_list_paths_and_devices_not_leased_here_are_refused() {
    let t = Setup::new().await;
    for (path, reason) in [
        ("vendor/serve-sim/exec-ws", "hub path not available"),
        ("api/devices/ws", "hub path not available"),
        ("vendor/serve-emu/ws?device=emulator-9999", "device not leased"),
        ("vendor/serve-sim/helper/ws", "device not leased"),
    ] {
        assert_eq!(close_of(&dial(&t.socket_url(path), &[])).await, (1008, reason.to_owned()), "{path}");
    }
    // The helper socket on a leased device is relayed (the fake hub accepts it).
    let ok = dial(&t.socket_url(&format!("vendor/serve-sim/helper/ws?device={}", t.device)), &["other"]);
    ok.opened().await.unwrap();
    ok.terminate();
    t.close().await;
}

/// "direct routes: the gate's open streams count with the proxied ones, and its input switches control only on a leased device"
#[rt::test]
async fn direct_routes_the_gates_open_streams_count_and_its_input_switches_control_only_on_a_leased_device() {
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let (input, active, viewers) = (calls.clone(), calls.clone(), calls.clone());
    let proxy = create_hub_proxy(HubProxyDeps {
        lease_on_device: Rc::new(|_, device| (device == "SIM-1").then(|| "lease-1".to_owned())),
        user_input: Rc::new(move |_, device| input.borrow_mut().push(format!("input {device}"))),
        viewer_active: Rc::new(move |lease_id| active.borrow_mut().push(format!("active {lease_id}"))),
        viewers_changed: Some(Rc::new(move |_, device, count| viewers.borrow_mut().push(format!("viewers {device} {count}")))),
        logger: rt::console::silent(),
    });
    proxy.direct_viewers("box:mac", "SIM-1", 2);
    proxy.direct_viewers("box:mac", "SIM-1", 2);
    proxy.direct_viewers("box:mac", "SIM-1", 0);
    proxy.direct_input("box:mac", "SIM-1");
    proxy.direct_input("box:mac", "SIM-9");
    assert_eq!(*calls.borrow(), ["active lease-1", "viewers SIM-1 2", "viewers SIM-1 0", "input SIM-1"]);
}
