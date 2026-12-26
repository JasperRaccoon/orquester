//! Port of apps/daemon/src/devices/ws-routes.test.ts
use super::*;
use async_trait::async_trait;
use fastify::{Payload, Reply};
use orq_api_5::api_pkg::{DeviceHostKind, DevicePlatform, device_routes};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_devices_3::devices::testing::{FakeDeviceHost, FakeHostFactory, TestDeviceServiceOptions, start_test_device_service};
use rt::abort::AbortController;
use rt::json;
use serde_json::json;
use std::cell::{Cell, RefCell};
use ws::ClientOptions;

const TOKEN: &str = "good";

/// Keeps what it is handed, and closes it.
#[derive(Default)]
struct FakeProxy {
    /// `(host_id, hub_path, search)`.
    handed: RefCell<Vec<(String, String, String)>>,
}
#[async_trait(?Send)]
impl HubProxy for FakeProxy {
    async fn handle_http(&self, _: &Request, _: &Reply, _: HubProxyTarget) -> rt::Result<Payload> {
        Ok(Payload::Undefined)
    }
    fn direct_viewers(&self, _: &str, _: &str, _: i64) {}
    fn direct_input(&self, _: &str, _: &str) {}
    fn handle_web_socket(&self, socket: &WebSocket, _: &Request, target: HubProxyTarget) -> rt::Result<()> {
        self.handed.borrow_mut().push((target.host_id, target.hub_path, target.search));
        socket.close_with(1000, "handed")
    }
}

async fn closes_with(port: u16, host_id: &str, token: &str) -> (u16, String) {
    let url = format!("ws://127.0.0.1:{port}{}?device=d1&token={token}", device_routes::socket(host_id, "vendor/serve-emu/ws"));
    let client = WebSocket::new(&url, ClientOptions::default()).unwrap();
    let (code, reason) = client.closed().await;
    (code, String::from_utf8(reason.to_vec()).unwrap())
}

/// "the device relay checks the token, the plugin, the host and its lease before handing over"
#[rt::test]
async fn the_device_relay_checks_the_token_the_plugin_the_host_and_its_lease_before_handing_over() {
    let host = FakeDeviceHost::local();
    let factory = FakeHostFactory::new(DeviceHostKind::Local, &[DevicePlatform::Android], vec![host]);
    let options = TestDeviceServiceOptions::new(vec![factory]).settings(json!({ "android": { "enabled": true } }));
    let svc = start_test_device_service(options).await.unwrap();
    let on = Rc::new(Cell::new(false));
    let proxy = Rc::new(FakeProxy::default());
    let app = Fastify::default();
    app.register_websocket().await.unwrap();
    let (running, service, handing) = (on.clone(), svc.service.clone(), proxy.clone());
    let deps = DeviceWsDeps {
        authorize: Rc::new(|token, _| token == Some(TOKEN)),
        devices: Rc::new(move || running.get().then(|| service.clone())),
        hub_proxy: Rc::new(move || handing.clone()),
    };
    register_device_ws_routes(&app, deps).await.unwrap();
    app.listen((0, "127.0.0.1")).await.unwrap();
    let port = app.server().port();

    let closed = |code: u16, reason: &str| (code, reason.to_owned());
    assert_eq!(closes_with(port, "local", "bad").await, closed(1008, "unauthorized"));
    assert_eq!(closes_with(port, "local", TOKEN).await, closed(1011, "device simulators are off"));
    on.set(true);
    assert_eq!(closes_with(port, "box:x", TOKEN).await, closed(1011, "unknown device host"));
    assert_eq!(closes_with(port, "local", TOKEN).await, closed(1008, "no leased device on this host"));
    let input = json::from_value(json!({ "platform": "android" })).unwrap();
    svc.service.tool_open("t1", input, &AbortController::new().signal()).await.unwrap();
    assert_eq!(closes_with(port, "local", TOKEN).await, closed(1000, "handed"));
    assert_eq!(*proxy.handed.borrow(), [("local".to_owned(), "/vendor/serve-emu/ws".to_owned(), "?device=d1".to_owned())]);

    for client in app.websocket_server().unwrap().clients() {
        client.terminate();
    }
    app.close().await.unwrap();
    svc.cleanup().await.unwrap();
}
