//! Port of apps/daemon/src/devices/http-routes.test.ts
use super::super::hub_proxy::{HubProxyDeps, create_hub_proxy};
use super::*;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{DeviceActor, DeviceController, DeviceHostKind, DeviceLeaseState};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_devices_3::devices::testing::{
    FakeDeviceHost, FakeHostFactory, TestDeviceService, TestDeviceServiceOptions, solid_png, start_test_device_service,
};
use rt::fetch::{Response, fetch_fn};
use std::cell::RefCell;

fn app_with(service: Option<&Rc<DeviceService>>, principal: Option<CallerPrincipal>) -> Fastify {
    let app = Fastify::default();
    if let Some(principal) = principal {
        app.decorate_request("principal");
        app.on_request(move |request, _| {
            request.set("principal", principal.clone());
            async { Ok(()) }
        });
    }
    let service = service.cloned();
    let proxy = create_hub_proxy(HubProxyDeps {
        lease_on_device: Rc::new(|_, _| None),
        user_input: Rc::new(|_, _| {}),
        viewer_active: Rc::new(|_| {}),
        viewers_changed: None,
        logger: rt::console::silent(),
    });
    let deps = DeviceHttpRoutesDeps {
        devices: Rc::new(move || service.clone()),
        hub_proxy: Rc::new(move || proxy.clone()),
        logger: Some(rt::console::silent()),
    };
    register_device_http_routes(&app, deps);
    app
}

/// A service with `host` as its one local Android host, and the app over it.
async fn start(host: &Rc<FakeDeviceHost>, deps: Option<impl FnOnce(&mut orq_devices_3::devices::service::DeviceServiceDeps) + 'static>) -> (TestDeviceService, Fastify) {
    let factory = FakeHostFactory::new(DeviceHostKind::Local, &[DevicePlatform::Android], vec![host.clone()]);
    let mut options = TestDeviceServiceOptions::new(vec![factory]).settings(json!({ "android": { "enabled": true } }));
    if let Some(deps) = deps {
        options = options.deps(deps);
    }
    let t = start_test_device_service(options).await.unwrap();
    let app = app_with(Some(&t.service), None);
    (t, app)
}
const AS_IS: Option<fn(&mut orq_devices_3::devices::service::DeviceServiceDeps)> = None;

async fn stop(t: TestDeviceService, app: Fastify) {
    app.close().await.unwrap();
    t.cleanup().await.unwrap();
}

async fn get(app: &Fastify, url: impl Into<String>) -> InjectResponse {
    app.inject(Inject::get(url)).await.unwrap()
}
async fn send(app: &Fastify, method: &str, url: impl Into<String>, body: Value) -> InjectResponse {
    app.inject(Inject::new(method, url).json(&body)).await.unwrap()
}
fn code_of(response: &InjectResponse) -> String {
    response.json().unwrap()["code"].as_str().unwrap_or_default().to_owned()
}
fn lease_of(response: &InjectResponse) -> orq_api_5::api_pkg::DeviceLeaseSummary {
    response.json_as::<DeviceLeaseResponse>().unwrap().lease
}
async fn open(t: &TestDeviceService) -> orq_api_5::api_pkg::DeviceLeaseSummary {
    let input = json::from_value(json!({ "platform": "android" })).unwrap();
    t.service.tool_open("t1", input, &AbortController::new().signal()).await.unwrap().lease
}

/// "plugin off: the state says so with the default settings; everything else is DEVICES_DISABLED"
#[rt::test]
async fn plugin_off_the_state_says_so_with_the_default_settings_everything_else_is_devices_disabled() {
    let app = app_with(None, None);
    let state = get(&app, device_routes::STATE).await;
    assert_eq!(state.status_code, 200);
    let body: DevicesStateResponse = state.json_as().unwrap();
    assert!(!body.enabled);
    assert_eq!(body.settings, *DEFAULT_DEVICES_SETTINGS);
    assert!(!body.profiles.is_empty());
    for (method, url) in [
        ("GET", device_routes::HOSTS.to_owned()),
        ("GET", device_routes::LEASES.to_owned()),
        ("PUT", device_routes::SETTINGS.to_owned()),
        ("POST", device_routes::setup(DevicePlatform::Android)),
        ("GET", device_routes::hub("local", "api/devices")),
    ] {
        let res = if method == "GET" { get(&app, &url).await } else { send(&app, method, &url, json!({})).await };
        assert_eq!(res.status_code, 409, "{method} {url}");
        assert_eq!(code_of(&res), "DEVICES_DISABLED");
    }
    app.close().await.unwrap();
}

/// "leases over HTTP: the panel opens (201, starting), lists, hands control over, reads the log and releases"
#[rt::test]
async fn leases_over_http_the_panel_opens_lists_hands_control_over_reads_the_log_and_releases() {
    let (t, app) = start(&FakeDeviceHost::local(), AS_IS).await;
    let bad = send(&app, "POST", device_routes::LEASES, json!({ "threadId": "t1", "platform": "android", "profile": "iphone-17-pro" })).await;
    assert_eq!(bad.status_code, 400);
    let opened = send(&app, "POST", device_routes::LEASES, json!({ "threadId": "t1", "platform": "android" })).await;
    assert_eq!(opened.status_code, 201);
    let lease = lease_of(&opened);
    assert_eq!(lease.opened_by, DeviceActor::User);
    assert_eq!(lease.controller, DeviceController::User);
    t.service.flush().await;

    let listed: DeviceLeasesResponse = get(&app, format!("{}?threadId=t1", device_routes::LEASES)).await.json_as().unwrap();
    assert_eq!(listed.leases.iter().map(|entry| &entry.id).collect::<Vec<_>>(), [&lease.id]);
    let others: DeviceLeasesResponse = get(&app, format!("{}?threadId=t2", device_routes::LEASES)).await.json_as().unwrap();
    assert!(others.leases.is_empty());

    let handed = send(&app, "PUT", device_routes::controller(&lease.id), json!({ "controller": "agent" })).await;
    assert_eq!(lease_of(&handed).controller, DeviceController::Agent);
    assert_eq!(send(&app, "PUT", device_routes::controller(&lease.id), json!({ "controller": "x" })).await.status_code, 400);
    assert_eq!(get(&app, device_routes::actions(&lease.id)).await.json().unwrap(), json!({ "leaseId": lease.id, "actions": [] }));
    assert_eq!(get(&app, device_routes::actions("nope")).await.status_code, 404);
    assert_eq!(get(&app, device_routes::screenshot(&lease.id, "nope")).await.status_code, 404);

    let released = app.inject(Inject::delete(format!("{}?shutdown=1", device_routes::lease(&lease.id)))).await.unwrap();
    assert_eq!(lease_of(&released).state, DeviceLeaseState::Released);
    assert_eq!(app.inject(Inject::delete(device_routes::lease(&lease.id))).await.unwrap().status_code, 404);
    stop(t, app).await;
}

/// "settings and setup over HTTP"
#[rt::test]
async fn settings_and_setup_over_http() {
    let (t, app) = start(&FakeDeviceHost::local(), AS_IS).await;
    let put = send(&app, "PUT", device_routes::SETTINGS, json!({ "android": { "maxLocalDevices": 4 } })).await;
    assert_eq!(put.status_code, 200);
    assert_eq!(put.json().unwrap()["settings"]["android"]["maxLocalDevices"], 4);
    let refused = send(&app, "PUT", device_routes::SETTINGS, json!({ "android": { "maxLocalDevices": 0 } })).await;
    assert_eq!(refused.status_code, 400);
    assert_eq!(code_of(&refused), "INVALID_ARGUMENT");

    assert_eq!(get(&app, device_routes::setup(DevicePlatform::Android)).await.json().unwrap(), json!({ "job": null }));
    let ios = send(&app, "POST", device_routes::setup(DevicePlatform::Ios), json!({})).await;
    assert_eq!(ios.status_code, 409);
    assert_eq!(code_of(&ios), "PLATFORM_NOT_READY");
    let started = send(&app, "POST", device_routes::setup(DevicePlatform::Android), json!({})).await;
    assert_eq!(started.status_code, 202);
    assert_eq!(started.json_as::<DeviceSetupResponse>().unwrap().job.unwrap().platform, DevicePlatform::Android);
    assert_eq!(get(&app, "/api/devices/setup/windows").await.status_code, 400);
    let state: DevicesStateResponse = get(&app, device_routes::STATE).await.json_as().unwrap();
    assert!(state.enabled);
    assert_eq!(state.local_streams, Some(true), "the desktop's relay trusts the hub on the unix socket only on this word");
    assert_eq!(state.hosts.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["local"]);
    stop(t, app).await;
}

/// "the hub proxy needs a known host with a lease, and strips the token from the query"
#[rt::test]
async fn the_hub_proxy_needs_a_known_host_with_a_lease_and_strips_the_token_from_the_query() {
    let (t, app) = start(&FakeDeviceHost::local(), AS_IS).await;
    assert_eq!(code_of(&get(&app, device_routes::hub("box:x", "api/devices")).await), "HOST_NOT_FOUND");
    assert_eq!(code_of(&get(&app, device_routes::hub("local", "api/devices")).await), "DEVICE_NOT_LEASED");
    open(&t).await;
    // Past the route's checks the proxy answers: a fold names its device; a path off the allowlist is 404.
    let fold = Inject::post(device_routes::hub("local", "vendor/serve-emu/api/fold")).header("content-type", "application/octet-stream");
    assert_eq!(app.inject(fold.payload(vec![1u8, 2])).await.unwrap().status_code, 400);
    assert_eq!(get(&app, device_routes::hub("local", "vendor/serve-sim/exec")).await.status_code, 404);
    assert_eq!(hub_search("/x?token=secret&device=d1"), "?device=d1");
    assert_eq!(hub_search("/x?token=secret"), "");
    stop(t, app).await;
}

/// "user actions: the user takes control first (never refused for the agent's), each is logged as theirs, power off releases"
#[rt::test]
async fn user_actions_the_user_takes_control_first_each_is_logged_as_theirs_power_off_releases() {
    let host = FakeDeviceHost::local();
    let (t, app) = start(&host, AS_IS).await;
    let agent = json::from_value(json!({ "kind": "agent", "threadId": "t1", "projectPath": "" })).unwrap();
    let denied_apps = [agent, CallerPrincipal::External { credential_id: None }].map(|principal| app_with(Some(&t.service), Some(principal)));
    let abort = AbortController::new();
    let lease = open(&t).await;
    assert_eq!(lease.controller, DeviceController::Agent);
    let post = |body: Value| send(&app, "POST", device_routes::user_action(&lease.id), body);
    let answer = |response: InjectResponse| response.json_as::<orq_api_5::api_pkg::DeviceUserActionResponse>().unwrap();

    let rotated = post(json!({ "kind": "rotate", "orientation": "landscape" })).await;
    assert_eq!(rotated.status_code, 200, "{}", rotated.body());
    let body = answer(rotated);
    assert_eq!(body.lease.controller, DeviceController::User);
    assert_eq!((body.entry.actor, body.entry.kind.to_string().as_str(), body.entry.ok), (DeviceActor::User, "rotate", true));
    let last = json::to_value(&t.actions.calls.borrow().last().unwrap().input);
    assert_eq!(last, json!({ "action": "rotate", "orientation": "landscape" }));
    // The agent now waits for the user.
    let tap = json::from_value(json!({ "action": "tap", "x": 1, "y": 2 })).unwrap();
    let refused = t.service.tool_action("t1", None, tap, &abort.signal()).await.unwrap_err();
    assert_eq!(refused.downcast_ref::<DeviceError>().unwrap().code, Code::DeviceControlledByUser);

    let restarted = answer(post(json!({ "kind": "restart_app" })).await);
    assert_eq!((restarted.entry.actor, restarted.entry.ok), (DeviceActor::User, true));
    assert_eq!(*t.actions.restarts.borrow(), [lease.id.clone()]);
    let dark = answer(post(json!({ "kind": "appearance", "appearance": "dark" })).await);
    assert_eq!(dark.entry.kind.to_string(), "appearance");

    // A refusal is logged as the user's failed row and answered with its code.
    t.actions.restart_impl.replace(Rc::new(|| Box::pin(async { Err(invalid("No app is open: the home screen is in front.")) })));
    let refused = post(json!({ "kind": "restart_app" })).await;
    assert_eq!(refused.status_code, 400);
    assert!(refused.json().unwrap()["message"].as_str().unwrap().contains("home screen"));
    let log = t.service.actions(&lease.id);
    let rows: Vec<_> = log.iter().map(|entry| (entry.actor, entry.ok)).collect();
    assert_eq!(rows, [(DeviceActor::User, true), (DeviceActor::User, true), (DeviceActor::User, true), (DeviceActor::User, false)]);
    assert_eq!(log.last().unwrap().kind.to_string(), "open_app");

    assert_eq!(post(json!({ "kind": "rotate" })).await.status_code, 400);
    assert_eq!(post(json!({ "kind": "explode" })).await.status_code, 400);
    assert_eq!(send(&app, "POST", device_routes::user_action("nope"), json!({ "kind": "restart_app" })).await.status_code, 404);
    // An agent's (or external client's) principal is refused: agents use device_action.
    let before_denied = t.actions.calls.borrow().len();
    for denied in &denied_apps {
        let result = send(denied, "POST", device_routes::user_action(&lease.id), json!({ "kind": "rotate", "orientation": "portrait" })).await;
        assert_eq!(result.status_code, 403);
        assert_eq!(code_of(&result), "PERMISSION_DENIED");
    }
    assert_eq!(t.actions.calls.borrow().len(), before_denied);

    let closed = t.next_event(|event, _| event.as_str() == "devices.lease.closed");
    let off = post(json!({ "kind": "power_off" })).await;
    assert_eq!(off.status_code, 200);
    assert_eq!(answer(off).lease.state, DeviceLeaseState::Released);
    assert_eq!(closed.await, json!({ "leaseId": lease.id, "threadId": "t1", "reason": "user" }));
    assert_eq!(host.released.borrow().iter().map(|entry| entry.shutdown).collect::<Vec<_>>(), [true]);
    assert_eq!(post(json!({ "kind": "power_off" })).await.status_code, 404);
    for denied in denied_apps {
        denied.close().await.unwrap();
    }
    stop(t, app).await;
}

/// "pool routes: drain / undrain a host, warm caches, the pool summary (validated bodies)"
#[rt::test]
async fn pool_routes_drain_and_undrain_a_host_warm_caches_the_pool_summary() {
    let (t, app) = start(&FakeDeviceHost::local(), AS_IS).await;
    let drain = |id: &str, draining: Value| send(&app, "PUT", device_routes::host_drain(id), json!({ "draining": draining }));
    let drained = drain("local", json!(true)).await;
    assert_eq!(drained.status_code, 200);
    assert!(drained.json_as::<DeviceHostResponse>().unwrap().host.pool.unwrap().draining);
    assert_eq!(drain("local", json!(false)).await.json_as::<DeviceHostResponse>().unwrap().host.pool, None);
    assert_eq!(drain("local", json!("yes")).await.status_code, 400);
    assert_eq!(code_of(&drain("box:none", json!(true)).await), "HOST_NOT_FOUND");
    assert_eq!(send(&app, "POST", device_routes::CACHE_WARM, json!({ "platform": "windows" })).await.status_code, 400);
    // No box service here: refused for the owner to read.
    assert_eq!(code_of(&send(&app, "POST", device_routes::CACHE_WARM, json!({ "platform": "android" })).await), "UNAVAILABLE");
    let pool = get(&app, device_routes::POOL).await;
    assert_eq!(pool.status_code, 200);
    assert_eq!(pool.json_as::<DevicePoolResponse>().unwrap().pool.queue, 0);
    stop(t, app).await;
}

/// "thumbnail: a ready lease's screen as a no-store JPEG; width checked; unknown leases refused"
#[rt::test]
async fn thumbnail_a_ready_leases_screen_as_a_no_store_jpeg_width_checked_unknown_leases_refused() {
    let host = FakeDeviceHost::local();
    host.hub_token_value.replace(Some("hub-token".to_owned()));
    let fetched: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = fetched.clone();
    let (t, app) = start(
        &host,
        Some(move |deps: &mut orq_devices_3::devices::service::DeviceServiceDeps| {
            // A still clock: the 1 s cache must not expire mid-test.
            deps.now = Some(Rc::new(|| rt::date::parse("2026-10-27T12:00:00.000Z") as i64));
            deps.thumbnail_fetch = Some(fetch_fn(move |url, init| {
                let bearer = rt::fetch::Headers::new(init.headers).unwrap().get("authorization").unwrap_or_default().to_owned();
                seen.borrow_mut().push(format!("{} {url} {bearer}", init.method.unwrap_or_default()));
                async { Response::new(solid_png(72, 128), ()) }
            }));
        }),
    )
    .await;
    let lease = open(&t).await;
    let url = device_routes::thumbnail(&lease.id, None);
    let res = get(&app, &url).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(res.header("content-type"), Some("image/jpeg"));
    assert_eq!(res.header("cache-control"), Some("no-store"));
    assert_eq!(res.raw_payload[0], 0xff);
    let device = &lease.stream.as_ref().unwrap().device_param;
    let expected = format!("POST http://127.0.0.1:9/vendor/serve-emu/api/screenshot?device={device} Bearer hub-token");
    assert_eq!(*fetched.borrow(), [expected]);
    // Within a second: the same frame, no second capture.
    get(&app, &url).await;
    assert_eq!(fetched.borrow().len(), 1);
    let bare = url.split('?').next().unwrap();
    assert_eq!(get(&app, format!("{bare}?w=5000")).await.status_code, 400);
    assert_eq!(code_of(&get(&app, device_routes::thumbnail("nope", None)).await), "DEVICE_NOT_LEASED");
    stop(t, app).await;
}
