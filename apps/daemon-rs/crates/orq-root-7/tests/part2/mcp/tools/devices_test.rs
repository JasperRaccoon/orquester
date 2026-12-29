//! Port of apps/daemon/src/mcp/tools/devices.test.ts
//!
//! The device tools through the executor, over a real `DeviceService` with fake hosts: chat-only schemas, the principal
//! forced onto the calling chat, per-call tiers, the conditional `devices` spend card (only when a rental needs approval, pinned into the
//! open), the quick start and `deviceRef` in results, screenshots as image blocks, and refusals passing through.
use crate::assert_matches_re;
use crate::support::{Root, card, cards, chat_of, execute, list, ok, refused, text_of, with};
use async_trait::async_trait;
use bytes::Bytes;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_5::api_pkg::{
    DEVICE_TOOL_REFERENCE_KEY, DeviceActionKind, DeviceCapacityBasis, DeviceHostAccel, DeviceHostBoxInfo, DeviceHostKind, DevicePlatform,
    DeviceToolReference, MachineProblem, MachineProblemCode, read_device_tool_reference,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonApiOptional, DeviceImageMimeType, DeviceRentalQuote};
use orq_devices_1::devices::host::{DeviceActionImage, DeviceCommandResult};
use orq_devices_1::devices::tools_port::{DeviceToolsPort, run_device_tool};
use orq_devices_2::devices::actions::{DeviceActionLogFields, DeviceActionResult};
use orq_devices_3::devices::forwards::{DeviceForwardLink, DeviceListenOptions, DeviceListener, DeviceMachine, DeviceUpstream};
use orq_devices_3::devices::testing::{
    FakeDeviceHost, FakeHostFactory, FakeProvisioned, TestDeviceService, TestDeviceServiceOptions, start_test_device_service,
};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::audience_schema;
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, Audience, ThreadCaller};
use orq_mcp_tools_4::mcp::tools::devices::devices_family;
use rt::fs::sync;
use rt::json::{Value, parse, to_value};
use rt::stream::Duplex;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const PROJECT: &str = "acme/app";
const ANDROID: &str = "local/dev-1";

/// The project of the calling chats, with a build in it.
fn project() -> Root {
    let root = Root::new("mcp-devices-", &["acme/app/build"]);
    sync::write_file(&root.join("acme/app/build/app.apk"), "apk").unwrap();
    root
}

/// Device calls reach the real service through the same principal gate as `InjectDaemonApi`.
fn api_for(root: &Root, port: Option<Rc<dyn DeviceToolsPort>>) -> Rc<dyn DaemonApi> {
    let api = FakeDaemonApi::new();
    api.set_roots(&root.path);
    /// One operation: its input, and what the port is asked with it.
    macro_rules! operation {
        ($(($input:ident))?, |$port:ident, $id:ident, $signal:ident| $run:expr) => {{
            let port = port.clone();
            Some(Rc::new(move |$($input,)? options| {
                let port = port.clone();
                Box::pin(async move { Ok(run_device_tool(port, Some(&options), |$port, $id, $signal| async move { $run }).await) })
            }))
        }};
    }
    let action_port = port.clone();
    api.optional.replace(DaemonApiOptional {
        devices_list: operation!(, |port, id, _signal| port.tool_list(&id)),
        devices_plan_open: operation!((platform), |port, id, _signal| port.tool_plan_open(&id, platform)),
        device_open: operation!((input), |port, id, signal| port.tool_open(&id, input, &signal).await),
        device_action: Some(Rc::new(move |device, input, options| {
            let port = action_port.clone();
            Box::pin(async move {
                let run = |port: Rc<dyn DeviceToolsPort>, id: String, signal| async move { port.tool_action(&id, device.as_deref(), input, &signal).await };
                Ok(run_device_tool(port, Some(&options), run).await)
            })
        })),
        device_install: operation!((input), |port, id, signal| port.tool_install(&id, input, &signal).await),
        device_close: operation!((input), |port, id, _signal| port.tool_close(&id, input).await),
        device_forward: operation!((input), |port, id, _signal| port.tool_forward(&id, input).await),
        ..Default::default()
    });
    api
}

/// The device tools over one service (or none), called from chats of the project.
struct Tools {
    root: Root,
    api: Rc<dyn DaemonApi>,
}
impl Tools {
    fn over(root: Root, service: &TestDeviceService) -> Self {
        Self { api: api_for(&root, Some(service.service.clone())), root }
    }
    fn chat(&self) -> ThreadCaller {
        chat_of(&self.root.join(PROJECT), "App", RuntimeMode::FullAccess)
    }
    fn chat_named(&self, thread_id: &str) -> ThreadCaller {
        ThreadCaller { thread_id: thread_id.into(), ..self.chat() }
    }
    async fn result(&self, name: &str, args: Value) -> CallToolResult {
        execute(&self.api, &FakeApprovalPort::new(), Some(&self.chat()), name, args).await
    }
    /// What the calling chat's call answers.
    async fn value(&self, name: &str, args: Value) -> Value {
        ok(&self.result(name, args).await)
    }
    async fn refused(&self, name: &str, args: Value, code: &str) -> String {
        refused(&self.result(name, args).await, code)
    }
}

/// The `deviceRef` of a result.
fn reference(value: &Value) -> DeviceToolReference {
    read_device_tool_reference(&value[DEVICE_TOOL_REFERENCE_KEY]).expect("a device reference")
}
fn says(summary: impl Into<String>) -> DeviceActionLogFields {
    DeviceActionLogFields { summary: summary.into(), ..Default::default() }
}
/// A kind of rented Mac hosts, whose rental asks first.
fn rentable_macs() -> Rc<FakeHostFactory> {
    let mac = || FakeDeviceHost::new("box:m1", DeviceHostKind::Box, &[DevicePlatform::Ios], "Mac host") as _;
    let factory = FakeHostFactory::with_rentable(DeviceHostKind::Box, &[DevicePlatform::Ios], vec![], mac);
    factory.quote.replace(Some(DeviceRentalQuote {
        platform: DevicePlatform::Ios,
        provider: "blacksmith".into(),
        provider_label: "Blacksmith".into(),
        size: "6vcpu".into(),
        size_label: "6 vCPU macOS".into(),
        hourly_usd: Some(4.8),
        lifetime_minutes: 240,
        needs_approval: true,
        caps: None,
    }));
    factory
}

/// the device tools are chat-only; schemas refuse bad and unknown arguments
#[rt::test]
async fn the_device_tools_are_chat_only_and_schemas_refuse_bad_and_unknown_arguments() {
    let root = project();
    let api = api_for(&root, None);
    for name in ["list_devices", "open_device", "device_action", "device_install", "device_forward_port", "close_device"] {
        refused(&execute(&api, &FakeApprovalPort::new(), None, name, json!({})).await, "TOOL_NOT_FOUND");
    }
    let accepts = |name: &str, args: Value| {
        let family = devices_family();
        let tool = family.iter().find(|tool| tool.name == name).expect("the tool");
        audience_schema(tool, Audience::Chat).safe_parse(&args).is_ok()
    };
    assert!(accepts("open_device", json!({ "platform": "android", "profile": "pixel-fold", "app": "com.example.app" })));
    assert!(!accepts("open_device", json!({ "platform": "windows" })));
    assert!(!accepts("open_device", json!({ "platform": "ios", "profile": "galaxy-s99" })));
    assert!(!accepts("open_device", json!({ "platform": "ios", "app": "rm -rf /" })));
    assert!(!accepts("open_device", json!({ "platform": "ios", "threadId": "other" })), "unknown keys are refused");
    assert!(accepts("device_action", json!({ "action": "tap", "ref": "@e7" })));
    assert!(accepts("device_action", json!({ "action": "swipe", "from": { "x": 1, "y": 2 }, "to": { "x": 3, "y": 400 } })));
    assert!(!accepts("device_action", json!({ "action": "explode" })));
    assert!(!accepts("device_action", json!({ "action": "logs", "seconds": 61 })));
    assert!(!accepts("device_action", json!({ "action": "tap", "ref": "e7; rm" })));
    assert!(!accepts("device_action", json!({ "action": "press", "key": "power" })));
}

/// an unavailable device backend returns DEVICES_DISABLED
#[rt::test]
async fn an_unavailable_device_backend_returns_devices_disabled() {
    let root = project();
    let api = api_for(&root, None);
    let tools = Tools { root, api };
    tools.refused("list_devices", json!({}), "DEVICES_DISABLED").await;
    let bare = Tools { api: FakeDaemonApi::new(), ..tools };
    bare.refused("close_device", json!({}), "DEVICES_DISABLED").await;
}

/// open → act → screenshot → install → close, acting for the calling chat only
#[rt::test]
async fn open_act_screenshot_install_and_close_for_the_calling_chat_only() {
    let root = project();
    let own = root.join(PROJECT);
    let factory = FakeHostFactory::new(DeviceHostKind::Local, &[DevicePlatform::Android], vec![FakeDeviceHost::local()]);
    let options = TestDeviceServiceOptions::new(vec![factory])
        .settings(json!({ "android": { "enabled": true } }))
        .deps(move |deps| deps.thread_project = Some(Rc::new(move |_| Some(own.clone()))));
    let t = start_test_device_service(options).await.unwrap();
    let tools = Tools::over(root, &t);

    let opened = tools.value("open_device", json!({ "platform": "android" })).await;
    assert_eq!((&opened["device"], &opened["ready"]), (&json!(ANDROID), &json!(true)));
    let quick_start = text_of(&opened, "quick_start");
    assert!(quick_start.split('\n').count() <= 6);
    for needle in ["snapshot", "@eN", ".apk", "device_install", "DEVICE_CONTROLLED_BY_USER", "close_device"] {
        assert!(quick_start.contains(needle), "{needle}");
    }
    // The reference names the device, so a reloaded (slimmed) row still reads "Opened Pixel 9".
    let pixel = DeviceToolReference {
        device: ANDROID.into(),
        lease_id: Some(text_of(&opened, "lease_id")),
        name: Some("Pixel 9".into()),
        ..Default::default()
    };
    assert_eq!(reference(&opened), pixel);

    let tap = json!({ "action": "tap", "ref": "e3" });
    let tapped = tools.value("device_action", tap.clone()).await;
    assert_eq!(to_value(&t.actions.calls.borrow().last().unwrap().input)["ref"], "@e3");
    assert_eq!(tapped["summary"], "did tap");
    assert_eq!(reference(&tapped), DeviceToolReference { action: Some(DeviceActionKind::Tap), summary: Some("did tap".into()), ..pixel });
    // A summary that would not survive the reader (a line break, too long) is made one line and clipped.
    t.actions.result.replace(Rc::new(|_| {
        let summary = format!("Tapped @e3 “{}”\nsecond line", "x".repeat(300));
        Ok(DeviceActionResult { log: says(summary), ..Default::default() })
    }));
    let long = reference(&tools.value("device_action", tap).await);
    assert_eq!(long.action, Some(DeviceActionKind::Tap));
    let summary = long.summary.unwrap();
    assert_eq!(summary.chars().count(), 200);
    assert!(summary.ends_with('…'));

    t.actions.result.replace(Rc::new(|_| {
        let image = DeviceActionImage { mime_type: DeviceImageMimeType::Png, data: Bytes::from("png"), width: 2, height: 4 };
        Ok(DeviceActionResult { log: says("Took a screenshot"), image: Some(image), ..Default::default() })
    }));
    let result = tools.result("device_action", json!({ "device": ANDROID, "action": "screenshot" })).await;
    let shot = ok(&result);
    assert_eq!(to_value(&result.content[0]), json!({ "type": "image", "data": "cG5n", "mimeType": "image/png" }));
    let ContentBlock::Text(text) = &result.content[1] else { panic!("a text block") };
    assert_eq!(parse(&text.text).unwrap(), shot);
    let kept = reference(&shot);
    assert!(kept.screenshot_id.is_some());
    assert_eq!((kept.action, kept.name.as_deref()), (Some(DeviceActionKind::Screenshot), Some("Pixel 9")));

    let installed = tools.value("device_install", json!({ "path": "build/app.apk" })).await;
    assert_eq!(installed["app"], "com.example.app");
    assert_eq!(*t.actions.installs.borrow(), [tools.root.join("acme/app/build/app.apk")]);
    assert_eq!(reference(&installed).name.as_deref(), Some("Pixel 9"));

    // Another chat cannot touch it.
    let snapshot = json!({ "action": "snapshot" });
    let theirs = with(snapshot.clone(), json!({ "device": ANDROID }));
    let stranger = tools.chat_named("other");
    refused(&execute(&tools.api, &FakeApprovalPort::new(), Some(&stranger), "device_action", theirs).await, "DEVICE_NOT_LEASED");

    // The user takes over: input is refused, a read still works.
    t.service.user_input("local", "dev-1");
    tools.refused("device_action", json!({ "action": "tap", "x": 1, "y": 2 }), "DEVICE_CONTROLLED_BY_USER").await;
    t.actions.result.replace(Rc::new(|input| {
        Ok(DeviceActionResult { log: says(format!("did {}", input.action)), text: Some("tree".into()), ..Default::default() })
    }));
    tools.value("device_action", snapshot.clone()).await;

    let closed = tools.value("close_device", json!({ "shutdown": true })).await;
    assert_eq!(closed["closed"], true);
    assert_eq!(reference(&closed).name.as_deref(), Some("Pixel 9"));
    assert_eq!(tools.value("list_devices", json!({})).await["my_devices"], json!([]));
    // Errors name the next call.
    assert!(tools.refused("device_action", snapshot, "DEVICE_NOT_LEASED").await.contains("open_device"));
    t.cleanup().await.unwrap();
}

/// open_device: a rental the owner did not pre-approve raises a devices spend card, and the approval reaches the open
#[rt::test]
async fn a_rental_not_approved_beforehand_raises_a_spend_card_and_the_approval_reaches_the_open() {
    let factory = rentable_macs();
    let options = TestDeviceServiceOptions::new(vec![factory.clone()]).settings(json!({ "ios": { "enabled": true } }));
    let t = start_test_device_service(options).await.unwrap();
    let tools = Tools::over(project(), &t);
    let ios = json!({ "platform": "ios" });
    let open = async |caller: &ThreadCaller, port: &Rc<FakeApprovalPort>| execute(&tools.api, port, Some(caller), "open_device", ios.clone()).await;
    let port = FakeApprovalPort::new();
    refused(&open(&ThreadCaller { planning: true, ..tools.chat() }, &port).await, "PERMISSION_DENIED");
    assert_eq!(cards(&port), 0, "planning cannot raise a spend card");
    assert!(factory.provisioned.borrow().is_empty());

    let opened = ok(&open(&tools.chat(), &port).await);
    let quick_start = text_of(&opened, "quick_start");
    assert!(quick_start.split('\n').count() <= 6);
    let first = |needle: &str| quick_start.find(needle);
    assert!(first("open_app").is_some_and(|at| at < first("snapshot").unwrap()), "iOS needs an app session before its first snapshot");
    assert!(quick_start.contains(".app"));
    assert!(!quick_start.contains(".apk"));
    assert_eq!(cards(&port), 1);
    let spend = card(&port, 0);
    assert_eq!((&spend["kind"], &spend["family"], &spend["grantOptions"]), (&json!("spend"), &json!("devices"), &json!([])));
    assert_eq!(*factory.provisioned.borrow(), [FakeProvisioned { platform: DevicePlatform::Ios, approved: true }]);

    // A host with room now: no card for the next one.
    ok(&open(&tools.chat_named("second"), &port).await);
    assert_eq!(cards(&port), 1);

    // The host is full (capacity 2): a third device needs another rental. Denied: nothing is rented.
    factory.provisioned.borrow_mut().clear();
    let deny = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: Some("too pricey".into()) });
    refused(&open(&tools.chat_named("third"), &deny).await, "APPROVAL_DENIED");
    assert_eq!(cards(&deny), 1);
    assert!(factory.provisioned.borrow().is_empty());
    t.cleanup().await.unwrap();
}

/// research hosts: list_devices marks them, and open_device reaches one by name with its notice and no spend card
#[rt::test]
async fn research_hosts_are_marked_and_opened_by_name_with_their_notice_and_no_spend_card() {
    let notice = "Research — real iOS in a VM";
    let research = FakeDeviceHost::new("vphone:b1", DeviceHostKind::Byo, &[DevicePlatform::Ios], "Studio Mac");
    research.research_notice.replace(Some(notice.into()));
    let factory = rentable_macs();
    let own = FakeHostFactory::new(DeviceHostKind::Byo, &[DevicePlatform::Ios], vec![research]);
    let options = TestDeviceServiceOptions::new(vec![factory.clone(), own]).settings(json!({ "ios": { "enabled": true } }));
    let t = start_test_device_service(options).await.unwrap();
    let tools = Tools::over(project(), &t);
    let listed = tools.value("list_devices", json!({})).await;
    let host = list(&listed["hosts"]).iter().find(|host| host["id"] == "vphone:b1").expect("the host");
    assert_eq!((&host["research"], &host["notice"]), (&json!(true), &json!(notice)));

    let port = FakeApprovalPort::new();
    let args = json!({ "platform": "ios", "host": "vphone:b1" });
    let opened = ok(&execute(&tools.api, &port, Some(&tools.chat()), "open_device", args).await);
    assert_eq!(cards(&port), 0);
    assert!(factory.provisioned.borrow().is_empty());
    assert_eq!(opened["notice"], notice);
    assert!(text_of(&opened, "quick_start").contains(".ipa"));
    assert!(!text_of(&opened, "quick_start").contains("simulator"));
    t.cleanup().await.unwrap();
}

/// A link that listens on every port asked of it, and notes it; nothing answers in the project.
#[derive(Default)]
struct Link(Rc<RefCell<Vec<u16>>>);
#[async_trait(?Send)]
impl DeviceForwardLink for Link {
    fn project_machine(&self, _thread_id: &str) -> DeviceMachine {
        DeviceMachine::Host
    }
    async fn connect(&self, _machine: &DeviceMachine, _port: u16) -> rt::Result<Duplex> {
        Err(rt::Error::new("no Metro"))
    }
    async fn listen(&self, _machine: &DeviceMachine, port: u16, _upstream: DeviceUpstream, _options: DeviceListenOptions) -> rt::Result<Rc<dyn DeviceListener>> {
        self.0.borrow_mut().push(port);
        Ok(Rc::new(Listening(port)))
    }
}
struct Listening(u16);
#[async_trait(?Send)]
impl DeviceListener for Listening {
    fn port(&self) -> u16 {
        self.0
    }
    async fn alive(&self) -> rt::Result<bool> {
        Ok(true)
    }
    async fn close(&self) -> rt::Result<()> {
        Ok(())
    }
}

/// list_devices names each host's machine, owner, capacity basis and problems; open_device runs on a named host; device_forward_port adds, lists and removes
#[rt::test]
async fn hosts_name_their_machine_owner_and_problems_and_a_named_hosts_device_forwards_ports() {
    let (label, message, fix) =
        ("jasper (your Linux machine)", "jasper stops orq-agent when jasper logs out.", "sudo loginctl enable-linger jasper");
    let jasper = FakeDeviceHost::new("box:jasper", DeviceHostKind::Byo, &[DevicePlatform::Android], label);
    jasper.box_info.replace(Some(DeviceHostBoxInfo {
        box_id: "jasper".into(),
        provider: "byo".into(),
        hourly_usd: Some(0.0),
        started_at: "2026-11-22T00:00:00.000Z".into(),
        deadline_at: None,
    }));
    let problem = MachineProblem { code: MachineProblemCode::LingerOff, machine_id: None, message: message.into(), fix: Some(fix.into()) };
    jasper.problem_list.replace(vec![problem]);
    jasper.capacity_basis.replace(Some(DeviceCapacityBasis {
        cpus: 24,
        free_mem_bytes: 61 << 30,
        free_disk_bytes: Some(410 << 30),
        accel: Some(DeviceHostAccel::Kvm),
        probed_at: "2026-11-22T00:00:00.000Z".into(),
    }));
    jasper.run_impl.replace(Rc::new(|_, _| {
        Box::pin(async { Ok(DeviceCommandResult { exit_code: 0, stdout: String::new(), stderr: String::new() }) })
    }));
    let local = FakeDeviceHost::local();
    let link = Rc::new(Link::default());
    let root = project();
    let (own, forwards) = (root.join(PROJECT), link.clone());
    let android = [DevicePlatform::Android];
    let options = TestDeviceServiceOptions::new(vec![
        FakeHostFactory::new(DeviceHostKind::Local, &android, vec![local.clone()]),
        FakeHostFactory::new(DeviceHostKind::Byo, &android, vec![jasper]),
    ])
    .settings(json!({ "android": { "enabled": true } }))
    .deps(move |deps| {
        deps.thread_project = Some(Rc::new(move |_| Some(own.clone())));
        deps.forward_link = Some(forwards);
    });
    let t = start_test_device_service(options).await.unwrap();
    let tools = Tools::over(root, &t);
    let listed = tools.value("list_devices", json!({})).await;
    let host = |id: &str| list(&listed["hosts"]).iter().find(|host| host["id"] == id).expect("the host");
    let jaspers = host("box:jasper");
    assert_eq!(jaspers["machine"], label);
    assert_eq!(jaspers["machine_id"], "box:jasper");
    assert_eq!(jaspers["owner"], "own machine");
    assert_eq!(jaspers["capacity"], "0/2");
    assert_eq!(jaspers["capacity_from"], "24 CPUs, 61 GB free memory, 410 GB free disk, KVM");
    assert_eq!(jaspers["problems"], json!([{ "problem": message, "fix": fix }]));
    assert_eq!(host("local")["owner"], "this host");

    let opened = tools.value("open_device", json!({ "platform": "android", "host": "box:jasper" })).await;
    assert!(local.booted.borrow().is_empty(), "the named host, not this one (placement's first choice)");
    let device = text_of(&opened, "device");
    assert_matches_re!(device, r"^box:jasper\/");

    let forward = |args: Value| with(json!({ "device": device }), args);
    let forwarded = json!([{ "device_port": 3000, "project_port": 3000 }]);
    let added = tools.value("device_forward_port", forward(json!({ "action": "add", "device_port": 3000 }))).await;
    assert_eq!(added["forwards"], forwarded);
    assert_eq!(*link.0.borrow(), [3000]);
    assert_eq!(tools.value("device_forward_port", forward(json!({ "action": "list" }))).await["forwards"], forwarded);
    let removed = tools.value("device_forward_port", forward(json!({ "action": "remove", "device_port": 3000 }))).await;
    assert_eq!(removed["forwards"], json!([]));
    tools.refused("device_forward_port", forward(json!({ "action": "add" })), "INVALID_ARGUMENT").await;
    t.cleanup().await.unwrap();
}
