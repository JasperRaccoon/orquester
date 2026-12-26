//! Port of apps/daemon/src/devices/direct/routes.test.ts
//!
//! `verifyStreamTicket` is what the gate on the owner's machine runs: Node runs the shipped `gate.mjs` for it here too.
use crate::devices::http_routes::{DeviceHttpRoutesDeps, register_device_http_routes};
use crate::devices::hub_proxy::{HubProxyDeps, create_hub_proxy};
use fastify::{Fastify, Inject};
use orq_api_5::api_pkg::{
    CallerPrincipal, DEVICE_STREAM_TICKET_TTL_MS, DeviceHostKind, DevicePlatform, DeviceStreamClient, DeviceStreamRouteKind, DeviceStreamTicketRequest,
    DeviceStreamTicketResponse, MachineVisibility, device_routes,
};
use orq_devices_1::devices::errors::DeviceError;
use orq_devices_1::devices::host::{DeviceDirectStream, DeviceHost};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_devices_3::devices::service::StreamTicketContext;
use orq_devices_3::devices::testing::{
    FakeDeviceHost, FakeHostFactory, FakeMachineAccess, FakeMachinePolicy, TestDeviceService, TestDeviceServiceOptions, start_test_device_service,
};
use orq_devices_hosts_2::devices::direct::machine_gate::{StreamTicketClaims, sign_stream_ticket};
use rt::abort::AbortController;
use rt::process::{exec_file_sync, node_path};
use rt::time::now_ms;
use serde_json::{Value, json};
use std::rc::Rc;

const SECRET: [u8; 32] = [3; 32];
const PAGE: &str = "https://orq.tail.ts.net:10000";
const TAILNET: &str = "https://jasper.tail.ts.net:10043";
const LAN: &str = "http://192.168.2.6:41000";

/// `gate.mjs`'s `verifyStreamTicket`, with [`SECRET`].
fn verify(ticket: &str, expect: Value) -> Value {
    const VERIFY: &str = r#"
import { pathToFileURL } from "node:url";
const gate = await import(pathToFileURL(process.argv[2]).href);
console.log(JSON.stringify(gate.verifyStreamTicket(Buffer.alloc(32, 3), process.argv[3], JSON.parse(process.argv[4]))));
"#;
    let (gate, expect) = (rt::assets::path("devices/direct/gate.mjs"), rt::json::stringify(&expect));
    let answer = exec_file_sync(&node_path(), &["--input-type=module", "-e", VERIFY, "-", &gate, ticket, &expect], Default::default()).unwrap();
    rt::json::parse(&answer).unwrap()
}

/// An own machine whose stream gate runs: its direct routes are whatever the test sets.
fn set_direct(host: &FakeDeviceHost, tailnet_url: Option<&str>, lan_urls: &[&str]) {
    let host_id = host.id().to_owned();
    let direct = DeviceDirectStream {
        tailnet_url: tailnet_url.map(str::to_owned),
        lan_urls: lan_urls.iter().map(|url| url.to_string()).collect(),
        issue_ticket: Rc::new(move |input| {
            let claims = StreamTicketClaims { host_id: host_id.clone(), device: input.device, expires_at: input.expires_at, origin: input.origin };
            sign_stream_ticket(&SECRET, &claims)
        }),
    };
    host.direct_stream.replace(Some(Rc::new(move || Some(direct.clone()))));
}

struct Setup {
    t: TestDeviceService,
    host: Rc<FakeDeviceHost>,
    device: String,
}
async fn setup() -> Setup {
    let access = FakeMachineAccess::new();
    access.set("jasper", FakeMachinePolicy { machine_id: Some("ts:jasper-node".into()), visibility: MachineVisibility::Free, capabilities: None });
    let host = FakeDeviceHost::new("box:jasper", DeviceHostKind::Byo, &[DevicePlatform::Android], "jasper (your Linux machine)");
    let box_info = json!({ "boxId": "jasper", "provider": "byo", "hourlyUsd": 0, "startedAt": "2026-11-22T00:00:00.000Z", "deadlineAt": null });
    host.box_info.replace(Some(rt::json::from_value(box_info).unwrap()));
    let factory = FakeHostFactory::new(DeviceHostKind::Box, &[DevicePlatform::Android], vec![host.clone()]);
    let options = TestDeviceServiceOptions::new(vec![factory]).settings(json!({ "android": { "enabled": true } }));
    let t = start_test_device_service(options.deps(move |deps| deps.machine_access = Some(access))).await.unwrap();
    let input = rt::json::from_value(json!({ "platform": "android", "hostId": host.id() })).unwrap();
    let opened = t.service.tool_open("t1", input, &AbortController::new().signal()).await.unwrap();
    let device = opened.lease.stream.unwrap().device_param;
    Setup { t, host, device }
}
impl Setup {
    fn ticket(&self, client: DeviceStreamClient, origin: Option<&str>) -> DeviceStreamTicketResponse {
        self.ticket_for(self.host.id(), &self.device, client, origin).unwrap()
    }
    fn ticket_for(&self, host_id: &str, device_id: &str, client: DeviceStreamClient, origin: Option<&str>) -> rt::Result<DeviceStreamTicketResponse> {
        let request = DeviceStreamTicketRequest { device_id: device_id.to_owned(), client: None };
        self.t.service.stream_ticket(host_id, &request, StreamTicketContext { client, origin: origin.map(str::to_owned) })
    }
}

fn kinds(response: &DeviceStreamTicketResponse) -> Vec<DeviceStreamRouteKind> {
    response.routes.iter().map(|route| route.kind).collect()
}
use DeviceStreamRouteKind::{Daemon, Lan, Tailnet};

/// "stream routes go tailnet, then LAN for the desktop app only, then the daemon, with a ticket for that device and page"
#[rt::test]
async fn stream_routes_go_tailnet_then_lan_for_the_desktop_app_only_then_the_daemon_with_a_ticket_for_that_device_and_page() {
    let s = setup().await;
    let (host_id, device) = (s.host.id(), &s.device);
    set_direct(&s.host, Some(TAILNET), &[LAN]);
    let browser = s.ticket(DeviceStreamClient::Browser, Some(PAGE));
    let routes = json!([{ "kind": "tailnet", "url": TAILNET }, { "kind": "daemon", "url": "/api/devices/hosts/box%3Ajasper/hub/" }]);
    assert_eq!(rt::json::to_value(&browser.routes), routes);
    assert_eq!(browser.machine_id.as_deref(), Some("ts:jasper-node"));
    let verdict = verify(&browser.ticket, json!({ "hostId": host_id, "device": device, "now": browser.expires_at - DEVICE_STREAM_TICKET_TTL_MS }));
    assert_eq!((&verdict["ok"], &verdict["claims"]["origin"]), (&json!(true), &json!(PAGE)));
    assert_eq!(verify(&browser.ticket, json!({ "hostId": host_id, "device": "emulator-5556", "now": now_ms() }))["ok"], false);
    assert_eq!(verify(&browser.ticket, json!({ "hostId": host_id, "device": device, "now": browser.expires_at }))["ok"], false);

    assert_eq!(kinds(&s.ticket(DeviceStreamClient::Desktop, None)), [Tailnet, Lan, Daemon]);

    // Serve down: the browser gets only the daemon (and no ticket); the desktop app still its LAN route.
    set_direct(&s.host, None, &[LAN]);
    let down = s.ticket(DeviceStreamClient::Browser, Some(PAGE));
    assert_eq!(kinds(&down), [Daemon]);
    assert_eq!(down.ticket, "");
    assert_eq!(down.machine_id, None);
    assert_eq!(kinds(&s.ticket(DeviceStreamClient::Desktop, None)), [Lan, Daemon]);

    // No gate at all: the daemon's proxy.
    s.host.direct_stream.replace(None);
    assert_eq!(kinds(&s.ticket(DeviceStreamClient::Desktop, None)), [Daemon]);
    s.t.cleanup().await.unwrap();
}

/// "a stream ticket is only for a device leased on a visible host"
#[rt::test]
async fn a_stream_ticket_is_only_for_a_device_leased_on_a_visible_host() {
    let s = setup().await;
    set_direct(&s.host, Some(TAILNET), &[]);
    let refused = |host_id: &str, device_id: &str| {
        let error = s.ticket_for(host_id, device_id, DeviceStreamClient::Browser, None).unwrap_err();
        error.downcast_ref::<DeviceError>().unwrap().code.to_string()
    };
    assert_eq!(refused(s.host.id(), "emulator-9999"), "DEVICE_NOT_LEASED");
    assert_eq!(refused("box:nothing", "x"), "HOST_NOT_FOUND");
    s.t.cleanup().await.unwrap();
}

/// "POST stream-ticket: a person's viewer only, the ticket bound to the asking page"
#[rt::test]
async fn post_stream_ticket_a_persons_viewer_only_the_ticket_bound_to_the_asking_page() {
    let s = setup().await;
    set_direct(&s.host, Some(TAILNET), &[LAN]);
    let app_as = |principal: CallerPrincipal| {
        let app = Fastify::default();
        app.decorate_request("principal");
        app.on_request(move |request, _| {
            request.set("principal", principal.clone());
            async { Ok(()) }
        });
        let service = s.t.service.clone();
        let deps = DeviceHttpRoutesDeps {
            devices: Rc::new(move || Some(service.clone())),
            hub_proxy: Rc::new(|| {
                create_hub_proxy(HubProxyDeps {
                    lease_on_device: Rc::new(|_, _| None),
                    user_input: Rc::new(|_, _| {}),
                    viewer_active: Rc::new(|_| {}),
                    viewers_changed: None,
                    logger: rt::console::silent(),
                })
            }),
            logger: Some(rt::console::silent()),
        };
        register_device_http_routes(&app, deps);
        app
    };
    let user = app_as(CallerPrincipal::User);
    let agent = app_as(CallerPrincipal::Agent(Default::default()));
    let url = device_routes::stream_ticket(s.host.id());
    let post = |body: Value| Inject::post(&url).json(&body);
    let ok = user.inject(post(json!({ "deviceId": s.device, "client": "desktop" })).header("origin", PAGE)).await.unwrap();
    assert_eq!(ok.status_code, 200);
    let body: DeviceStreamTicketResponse = ok.json_as().unwrap();
    assert_eq!(kinds(&body), [Tailnet, Lan, Daemon]);
    let verdict = verify(&body.ticket, json!({ "hostId": s.host.id(), "device": s.device, "now": now_ms() }));
    assert_eq!((&verdict["ok"], &verdict["claims"]["origin"]), (&json!(true), &json!(PAGE)));

    assert_eq!(agent.inject(post(json!({ "deviceId": s.device }))).await.unwrap().status_code, 403);
    assert_eq!(user.inject(post(json!({ "deviceId": s.device, "client": "phone" }))).await.unwrap().status_code, 400);
    user.close().await.unwrap();
    agent.close().await.unwrap();
    s.t.cleanup().await.unwrap();
}
