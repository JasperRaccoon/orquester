//! Port of apps/daemon/src/devices/actions.test.ts (`actions.rs` is in orq-devices-2; its fake host is here).
use super::test_support::{lease, matches, of, refusal, refused, with};
use super::testing::{FakeDeviceHost, solid_png_rgba};
use async_trait::async_trait;
use bytes::Bytes;
use orq_api_5::api_pkg::{DeviceHostKind, DevicePlatform, DevicePoint};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::host::{DeviceActionOutcome, DeviceCommandResult, DeviceInstalledApp, DeviceRect};
use orq_devices_2::devices::actions::{DeviceActionContext, DeviceActionExecutor, DeviceActionExecutorDeps, DeviceActionResult, create_device_action_executor};
use orq_devices_2::devices::agent_device::{AgentDeviceClient, AgentDeviceResult, AgentDeviceRunOptions, AgentDeviceTarget};
use orq_devices_1::devices::host::DeviceImageMimeType;
use rt::abort::AbortSignal;
use rt::json::Value;
use rt::testing::{fixture, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn result(name: &str) -> AgentDeviceResult {
    let stdout = fixture(&format!("devices/fixtures/agent-device/{name}.json"));
    let json = rt::json::parse(&stdout).unwrap();
    AgentDeviceResult { exit_code: if json["success"] == true { 0 } else { 1 }, stdout, json: Some(json), ..Default::default() }
}

fn ok(data: Value) -> AgentDeviceResult {
    AgentDeviceResult { json: Some(json!({ "success": true, "data": data })), ..Default::default() }
}

fn failed(error: Value) -> AgentDeviceResult {
    AgentDeviceResult { exit_code: 1, json: Some(json!({ "success": false, "error": error })), ..Default::default() }
}

/// One run a [`ScriptedAgentDevice`] got.
#[derive(Clone, Debug, PartialEq)]
struct Call {
    command: String,
    args: Vec<String>,
    stdin: Option<String>,
    session: Option<String>,
}
fn call(command: &str, args: &[&str], stdin: Option<&str>) -> Call {
    Call { command: command.into(), args: args.iter().map(|&arg| arg.into()).collect(), stdin: stdin.map(str::to_owned), session: None }
}

/// An agent-device client that answers per command from a script and records the calls (this one included when it answers).
struct ScriptedAgentDevice<F> {
    calls: RefCell<Vec<Call>>,
    answer: F,
}
#[async_trait(?Send)]
impl<F: Fn(&[Call]) -> AgentDeviceResult> AgentDeviceClient for ScriptedAgentDevice<F> {
    async fn run(&self, _target: &AgentDeviceTarget, command: &str, args: &[String], options: AgentDeviceRunOptions) -> rt::Result<AgentDeviceResult> {
        self.calls.borrow_mut().push(Call { command: command.to_owned(), args: args.to_vec(), stdin: options.stdin, session: options.session });
        let calls = self.calls.borrow().clone();
        Ok((self.answer)(&calls))
    }
}
impl<F> ScriptedAgentDevice<F> {
    fn last(&self) -> Call {
        self.calls.borrow().last().cloned().unwrap()
    }
    /// The calls from the `from`th on, one line each.
    fn lines(&self, from: usize) -> Vec<String> {
        self.calls.borrow()[from..].iter().map(|call| [std::slice::from_ref(&call.command), &call.args].concat().join(" ")).collect()
    }
}

/// An executor over a client that answers each call with `answer(calls so far, the last being this one)`.
fn scripted<F: Fn(&[Call]) -> AgentDeviceResult + 'static>(answer: F) -> (Rc<ScriptedAgentDevice<F>>, Rc<dyn DeviceActionExecutor>) {
    let agent = Rc::new(ScriptedAgentDevice { calls: RefCell::default(), answer });
    let executor = create_device_action_executor(DeviceActionExecutorDeps { agent_device: agent.clone(), logger: rt::console::silent() });
    (agent, executor)
}
fn command(calls: &[Call]) -> &str {
    &calls[calls.len() - 1].command
}

/// The lease of these tests: a screen of 360×640 points at scale 2.
fn screened(over: Value) -> StoredDeviceLease {
    lease(with(json!({ "screen": { "width": 360, "height": 640, "scale": 2 } }), over))
}
fn android(host: &Rc<FakeDeviceHost>) -> DeviceActionContext {
    DeviceActionContext { host: host.clone(), lease: screened(json!({})) }
}
fn mac_host() -> Rc<FakeDeviceHost> {
    FakeDeviceHost::new("box:mac", DeviceHostKind::Box, &[DevicePlatform::Ios], "This machine")
}
fn ios(host: &Rc<FakeDeviceHost>, over: Value) -> DeviceActionContext {
    DeviceActionContext { host: host.clone(), lease: screened(with(json!({ "platform": "ios", "deviceId": "UDID-1" }), over)) }
}

async fn execute(executor: &Rc<dyn DeviceActionExecutor>, ctx: &DeviceActionContext, input: Value) -> rt::Result<DeviceActionResult> {
    executor.execute(ctx, &of(input), &AbortSignal::never()).await
}

/// actions reach the pinned agent-device protocol with platform coordinates and private text on stdin
#[rt::test]
async fn actions_reach_the_agent_device_protocol() {
    let steps = |step: Value| rt::json::stringify(&json!([step]));
    let cases = [
        (json!({ "action": "long_press", "x": 100, "y": 200, "durationMs": 800 }), "longpress", vec!["200", "400", "800", "--settle"], None),
        (
            json!({ "action": "type", "text": "--abc" }),
            "batch",
            vec!["--steps-file", "/dev/stdin"],
            Some(steps(json!({ "command": "type", "input": { "text": "--abc" } }))),
        ),
        (json!({ "action": "press", "key": "enter" }), "keyboard", vec!["enter"], None),
        (json!({ "action": "press", "key": "app_switch" }), "app-switcher", vec![], None),
        (json!({ "action": "press", "key": "volume_down" }), "hardware-button", vec!["volume-down"], None),
        (json!({ "action": "press", "key": "lock" }), "hardware-button", vec!["sleep"], None),
        (json!({ "action": "swipe", "from": { "x": 10, "y": 20 }, "to": { "x": 30, "y": 40 } }), "swipe", vec!["20", "40", "60", "80"], None),
        (json!({ "action": "scroll", "direction": "down" }), "scroll", vec!["down", "--settle"], None),
        (json!({ "action": "open_app", "app": "com.example" }), "open", vec!["com.example"], None),
        (json!({ "action": "appearance", "appearance": "dark" }), "settings", vec!["appearance", "dark"], None),
        (json!({ "action": "location", "lat": 37.77, "lon": -122.42 }), "settings", vec!["location", "set", "37.77", "-122.42"], None),
        (
            json!({ "action": "permissions", "app": "com.example", "permission": "Camera", "grant": "revoke" }),
            "settings",
            vec!["permission", "deny", "camera", "--app", "com.example"],
            None,
        ),
        (
            json!({ "action": "wait", "text": "Done", "timeoutMs": 3000 }),
            "batch",
            vec!["--steps-file", "/dev/stdin"],
            Some(steps(json!({ "command": "wait", "input": { "text": "Done", "timeoutMs": 3000 } }))),
        ),
        (json!({ "action": "wait", "ref": "@e9" }), "wait", vec!["@e9", "10000"], None),
    ];
    let (agent, executor) = scripted(|_| ok(json!({})));
    let ctx = android(&FakeDeviceHost::local());
    for (input, command, args, stdin) in cases {
        let what = input["action"].to_string();
        execute(&executor, &ctx, input).await.unwrap();
        assert_eq!(agent.last(), call(command, &args, stdin.as_deref()), "{what}");
    }
    let ios = ios(&mac_host(), json!({ "id": "ios", "screen": { "width": 402, "height": 874, "scale": 3 } }));
    execute(&executor, &ios, json!({ "action": "long_press", "x": 100, "y": 200, "durationMs": 800 })).await.unwrap();
    assert_eq!(agent.last(), call("longpress", &["100", "200", "800", "--settle"], None));
    execute(&executor, &ios, json!({ "action": "rotate", "orientation": "landscape" })).await.unwrap();
    assert_eq!(agent.last(), call("orientation", &["landscape-left"], None));
    refused(execute(&executor, &ios, json!({ "action": "press", "key": "lock" })).await, "INVALID_ARGUMENT", "");
}

/// execute: a swipe by direction fits the screen as it is after a rotation or a fold, not as it was at boot
#[rt::test]
async fn a_directed_swipe_fits_the_current_screen() {
    let (agent, executor) = scripted(|calls| match command(calls) {
        "snapshot" => ok(json!({ "nodes": [], "viewport": { "x": 0, "y": 0, "width": 500, "height": 300 } })),
        _ => ok(json!({})),
    });
    let host = FakeDeviceHost::local();
    let swipe = json!({ "action": "swipe", "direction": "up" });
    // The device does not tell: the boot's size.
    execute(&executor, &android(&host), swipe.clone()).await.unwrap();
    assert_eq!(agent.last(), call("swipe", &["360", "896", "360", "384"], None));
    let displays = "  Display: mDisplayId=0\n    init=720x1280 320dpi cur=1280x720 app=1280x656\n";
    host.run_impl.replace(Rc::new(|_, _| Box::pin(async { Ok(printed(displays)) })));
    execute(&executor, &android(&host), swipe.clone()).await.unwrap();
    assert_eq!(agent.last(), call("swipe", &["640", "504", "640", "216"], None));

    execute(&executor, &ios(&mac_host(), json!({ "id": "ios" })), swipe).await.unwrap();
    assert_eq!(agent.last(), call("swipe", &["250", "210", "250", "90"], None));
}

/// execute: a swipe by direction that took a snapshot for the size says that earlier refs expired, failed or not
#[rt::test]
async fn a_directed_swipe_that_took_a_snapshot_says_that_earlier_refs_expired() {
    let fail = Rc::new(Cell::new(true));
    let failing = fail.clone();
    let (_, executor) = scripted(move |calls| match command(calls) {
        "snapshot" => result("snapshot-noopen"),
        "swipe" if failing.get() => failed(json!({ "code": "COMMAND_FAILED", "message": "The swipe did not land." })),
        _ => ok(json!({})),
    });
    let swipe = json!({ "action": "swipe", "direction": "up" });
    let expired = r"Refs from earlier snapshots expired: take a snapshot\.$";
    let mac = ios(&mac_host(), json!({ "id": "ios" }));
    execute(&executor, &mac, json!({ "action": "snapshot" })).await.unwrap();
    refused(execute(&executor, &mac, swipe.clone()).await, "UNAVAILABLE", &format!(r"^The swipe did not land\. {expired}"));
    let tap = execute(&executor, &mac, json!({ "action": "tap", "ref": "@e10" })).await.unwrap();
    assert_eq!(tap.log.point, None, "an old ref's place is forgotten");
    fail.set(false);
    matches(&execute(&executor, &mac, swipe.clone()).await.unwrap().text.unwrap(), expired);

    // Android takes one only for the density of a screen the lease does not know.
    fail.set(true);
    let host = FakeDeviceHost::local();
    let unsized_ = DeviceActionContext { host: host.clone(), lease: screened(json!({ "id": "unsized", "screen": null })) };
    refused(execute(&executor, &unsized_, swipe.clone()).await, "UNAVAILABLE", expired);
    refused(execute(&executor, &android(&host), swipe).await, "UNAVAILABLE", r"^The swipe did not land\.$");
}

/// execute: snapshot keeps refs; a ref tap logs its point, target and diff; fill keeps its text out of argv
#[rt::test]
async fn a_ref_tap_logs_its_point_and_fill_keeps_its_text_private() {
    let (agent, executor) = scripted(|calls| match command(calls) {
        "snapshot" => result("snapshot-noopen"),
        "click" => result("click-settle"),
        "fill" => result("fill-settle"),
        _ => ok(json!({})),
    });
    let ctx = android(&FakeDeviceHost::local());
    let snap = execute(&executor, &ctx, json!({ "action": "snapshot" })).await.unwrap().text.unwrap();
    assert!(snap.contains("@e2") && snap.contains("At a glance"));
    matches(&snap, r#"@e10 \[group\] "Google search""#);

    let tap = execute(&executor, &ctx, json!({ "action": "tap", "ref": "@e10" })).await.unwrap();
    assert_eq!(tap.log.point, Some(DevicePoint { x: 180.0, y: 567.0 }));
    assert_eq!(tap.log.target.as_deref(), Some("@e10 Google search"));
    matches(&tap.text.unwrap(), "did not settle");

    let (fallback_agent, fallback) = scripted(|calls| if command(calls) == "snapshot" { result("snapshot-noopen") } else { ok(json!({})) });
    execute(&fallback, &ctx, json!({ "action": "snapshot" })).await.unwrap();
    let tap = execute(&fallback, &ctx, json!({ "action": "tap", "ref": "@e10" })).await.unwrap();
    let recorded = result("snapshot-noopen").json.unwrap();
    let selected = recorded["data"]["nodes"].as_array().unwrap().iter().find(|node| node["ref"] == "e10").unwrap();
    let rect: DeviceRect = of(selected["rect"].clone());
    let point = tap.log.point.expect("a ref tap keeps a point for the selected element even without provider coordinates");
    let scale = 2.0;
    assert!(point.x * scale >= rect.x && point.x * scale <= rect.x + rect.width);
    assert!(point.y * scale >= rect.y && point.y * scale <= rect.y + rect.height);
    assert_eq!(tap.log.target.as_deref(), Some("@e10"));
    assert_eq!(fallback_agent.last(), call("click", &["@e10", "--settle"], None));

    let fill = execute(&executor, &ctx, json!({ "action": "fill", "ref": "@e64", "text": "hello orq" })).await.unwrap();
    assert!(!format!("{:?}", fill.log).contains("hello orq"), "typed text must not enter action history");
    assert_eq!(agent.last(), call("fill", &["@e64", "--text-stdin", "--settle"], Some("hello orq")));
    let text = fill.text.unwrap();
    assert!(text.contains(r#"+ @e2 [group] "orq""#));
    assert!(text.contains(r#"- @e2 [group] "Sticker Keyboard""#));
}

/// execute: a lost session is reopened on the foreground app and the action retried once; iOS opens one first
#[rt::test]
async fn a_lost_session_is_reopened_and_the_action_retried() {
    let homes = Cell::new(0);
    let (agent, executor) = scripted(move |calls| match command(calls) {
        "home" if homes.replace(homes.get() + 1) == 0 => result("home3"),
        "home" => ok(json!({ "action": "home", "message": "Home" })),
        _ => ok(json!({ "message": "Opened" })),
    });
    let pressed = execute(&executor, &android(&FakeDeviceHost::local()), json!({ "action": "press", "key": "home" })).await.unwrap();
    assert!(!pressed.log.summary.is_empty());
    assert_eq!(agent.lines(0), ["home", "open", "home"]);

    let (agent, executor) = scripted(|calls| {
        let call = &calls[calls.len() - 1];
        if call.command == "open" && call.args.first().is_some_and(|arg| arg == "--foreground") { result("err-cmd") } else { ok(json!({ "nodes": [] })) }
    });
    for _ in 0..2 {
        let ctx = ios(&mac_host(), json!({ "screen": { "width": 402, "height": 874, "scale": 3 } }));
        execute(&executor, &ctx, json!({ "action": "snapshot" })).await.unwrap();
    }
    assert_eq!(agent.lines(0), ["open --foreground", "open com.apple.springboard", "snapshot -i", "snapshot -i"]);
}

/// execute: input that leaves the session's app (agent-device's Android guard) succeeded: the session ends and the next action reopens one
#[rt::test]
async fn input_that_leaves_the_app_ends_the_session() {
    let clicks = Cell::new(0);
    let (agent, executor) = scripted(move |calls| match command(calls) {
        "click" if clicks.replace(clicks.get() + 1) == 0 => result("click-escaped"),
        "click" => ok(json!({ "x": 360, "y": 600 })),
        "close" => ok(json!({ "message": "Closed" })),
        // After the close, the first call finds no session (`home3`); `open` starts one.
        "snapshot" if !calls.iter().any(|call| call.command == "open") => result("home3"),
        _ => ok(json!({ "nodes": [] })),
    });
    let ctx = android(&FakeDeviceHost::local());
    let tapped = execute(&executor, &ctx, json!({ "action": "tap", "x": 180, "y": 300 })).await.unwrap();
    assert_eq!(tapped.log.point, Some(DevicePoint { x: 180.0, y: 300.0 }));
    let text = tapped.text.unwrap();
    for context in ["com.google.android.apps.nexuslauncher", "com.android.settings", "snapshot"] {
        assert!(text.contains(context));
    }
    // Not the bare `close <app>`: the app keeps running.
    assert_eq!(agent.lines(0), ["click 360 600 --settle", "close"]);

    execute(&executor, &ctx, json!({ "action": "snapshot" })).await.unwrap();
    assert_eq!(agent.lines(2), ["snapshot -i", "open", "snapshot -i"]);

    // A permission dialog over the app is still an error.
    let (_, blocked) = scripted(|_| {
        let details = json!({ "expectedPackage": "com.example", "foregroundPackage": "com.google.android.permissioncontroller", "permissionDialog": true });
        failed(json!({ "code": "COMMAND_FAILED", "message": "press 1 opened an Android permission dialog", "details": details }))
    });
    let blocked = execute(&blocked, &android(&FakeDeviceHost::local()), json!({ "action": "tap", "x": 1, "y": 2 })).await;
    refused(blocked, "UNAVAILABLE", "");
}

fn printed(stdout: &str) -> DeviceCommandResult {
    DeviceCommandResult { stdout: stdout.to_owned(), ..Default::default() }
}
fn runs(host: &FakeDeviceHost) -> Vec<Vec<String>> {
    host.runs.borrow().iter().map(|run| run.args.clone()).collect()
}

/// execute: host-tool actions (close_app, open_url, logs, emulator rotation) run through DeviceHost.run
#[rt::test]
async fn host_tool_actions_run_through_the_host() {
    let host = FakeDeviceHost::local();
    host.run_impl.replace(Rc::new(|_tool, args| {
        let has = |word: &str| args.iter().any(|arg| arg == word);
        let answer = if has("date") {
            "1000\r\n"
        } else if has("logcat") {
            "--------- beginning of main\n10-27 05:32:22.522 I/A ( 1741): hello\n"
        } else if has("wm") {
            "Physical size: 720x1280\n"
        } else if args.iter().any(|arg| arg.starts_with("am start")) {
            "Starting: Intent {}\nError: Activity not started, unable to resolve Intent\n"
        } else {
            ""
        };
        Box::pin(async move { Ok(printed(answer)) })
    }));
    let (_, executor) = scripted(|_| ok(json!({})));
    let ctx = android(&host);
    execute(&executor, &ctx, json!({ "action": "close_app", "app": "com.example" })).await.unwrap();
    assert_eq!(runs(&host).last().unwrap(), &["-s", "emulator-5554", "shell", "am force-stop 'com.example'"]);
    let logs = execute(&executor, &ctx, json!({ "action": "logs", "seconds": 5 })).await.unwrap();
    assert_eq!(logs.text.as_deref(), Some("10-27 05:32:22.522 I/A ( 1741): hello"));
    let logcat = runs(&host).into_iter().find(|args| args.iter().any(|arg| arg == "logcat")).unwrap();
    assert_eq!(logcat, ["-s", "emulator-5554", "logcat", "-d", "-v", "time", "-t", "995.000"]);
    execute(&executor, &ctx, json!({ "action": "rotate", "orientation": "landscape" })).await.unwrap();
    assert_eq!(runs(&host).last().unwrap(), &["-s", "emulator-5554", "emu", "sensor", "set", "acceleration", "9.81:0:0"]);

    let mac = mac_host();
    mac.run_impl.replace(Rc::new(|_, _| Box::pin(async { Ok(printed("")) })));
    let ios = ios(&mac, json!({}));
    execute(&executor, &ios, json!({ "action": "close_app", "app": "com.example" })).await.unwrap();
    execute(&executor, &ios, json!({ "action": "open_url", "url": "myapp://x" })).await.unwrap();
    assert_eq!(runs(&mac), [["terminate", "UDID-1", "com.example"], ["openurl", "UDID-1", "myapp://x"]]);
    // A log message's second line is printed without a prefix.
    let crash = "2026-10-27 05:32:22.522 E  Demo[1:2] Request failed\nError: 401\n";
    mac.run_impl.replace(Rc::new(|_, _| Box::pin(async { Ok(printed(crash)) })));
    let logs = execute(&executor, &ios, json!({ "action": "logs" })).await.unwrap();
    assert_eq!(logs.text.as_deref(), Some(crash.trim()));
    let failed = refusal(execute(&executor, &ctx, json!({ "action": "open_url", "url": "myapp://x" })).await);
    matches(&failed.message, "Activity not started");
}

/// execute: a cut message or log never holds half a character
#[rt::test]
async fn a_cut_message_or_log_never_holds_half_a_character() {
    let host = FakeDeviceHost::local();
    host.run_impl.replace(Rc::new(|_tool, args| {
        let answer = if args.iter().any(|arg| arg == "logcat") { format!("\u{1F600}{}", "a".repeat(31_999)) } else { "1000\n".to_owned() };
        Box::pin(async move { Ok(printed(&answer)) })
    }));
    let (_, executor) = scripted(|_| ok(json!({ "message": format!("{}\u{1F600}", "a".repeat(499)) })));
    let ctx = android(&host);
    let pressed = execute(&executor, &ctx, json!({ "action": "press", "key": "enter" })).await.unwrap();
    assert_eq!(pressed.text, Some("a".repeat(499)));
    let logs = execute(&executor, &ctx, json!({ "action": "logs" })).await.unwrap();
    assert_eq!(logs.text, Some("a".repeat(31_999)));
}

/// execute: a screenshot comes back as an image; a host that drives devices itself answers first
#[rt::test]
async fn a_screenshot_is_an_image_and_the_host_answers_first() {
    let screenshot = solid_png_rgba(1, 1, [255, 0, 0, 255]);
    let shot = screenshot.clone();
    let (agent, executor) = scripted(move |calls| {
        let call = &calls[calls.len() - 1];
        if call.command != "screenshot" {
            return ok(json!({}));
        }
        rt::fs::sync::write_file(&call.args[0], &shot).unwrap();
        ok(json!({ "path": call.args[0], "width": 1, "height": 1 }))
    });
    let host = FakeDeviceHost::local();
    let image = execute(&executor, &android(&host), json!({ "action": "screenshot" })).await.unwrap().image.unwrap();
    assert_eq!(image.mime_type, DeviceImageMimeType::Png);
    assert_eq!([image.width, image.height], [1, 1]);
    assert_eq!(image.data, screenshot);

    // perform_action: an outcome wins (its refs kept for a later ref tap); `None` falls through to agent-device.
    host.perform_action.replace(Some(Rc::new(|_, action, _| {
        let outcome = match action.action.as_str() {
            "snapshot" => {
                let refs = [("e1".to_owned(), DeviceRect { x: 10.0, y: 10.0, width: 20.0, height: 20.0 })].into();
                Some(DeviceActionOutcome { text: Some("own tree".into()), refs: Some(refs), ..Default::default() })
            }
            "tap" => None,
            _ => Some(DeviceActionOutcome { summary: Some("Did it".into()), ..Default::default() }),
        };
        Box::pin(async move { Ok(outcome) })
    })));
    let own = execute(&executor, &android(&host), json!({ "action": "snapshot" })).await.unwrap();
    assert_eq!(own.text.as_deref(), Some("own tree"));
    let before = agent.calls.borrow().len();
    let tap = execute(&executor, &android(&host), json!({ "action": "tap", "ref": "@e1" })).await.unwrap();
    assert_eq!(agent.calls.borrow().len(), before + 1);
    assert_eq!(tap.log.point, Some(DevicePoint { x: 20.0, y: 20.0 }));
}

/// install: a build streams to the host, then the host's installApp or agent-device install; the wrong kind of build is refused
#[rt::test]
async fn a_build_streams_to_the_host_and_is_installed() {
    let dir = temp_dir("orq-install-");
    let apk = dir.write("app.apk", Bytes::from(vec![1; 1000]));
    dir.write("Demo.app/Info.plist", "<plist/>");
    let app = dir.join("Demo.app");
    let (agent, executor) = scripted(|calls| ok(if command(calls) == "install" { json!({ "appId": "com.example.demo" }) } else { json!({}) }));
    let signal = AbortSignal::never();
    let host = FakeDeviceHost::local();

    let installed = executor.install(&android(&host), &apk, &signal).await.unwrap();
    assert_eq!(installed.app_id.as_deref(), Some("com.example.demo"));
    let uploads = |host: &FakeDeviceHost| host.uploads.borrow().iter().map(|upload| (upload.name.clone(), upload.bytes)).collect::<Vec<_>>();
    assert_eq!(uploads(&host), [("app.apk".to_owned(), 1000)]);
    assert_eq!(agent.last(), call("install", &["/host/app.apk"], None));

    refused(executor.install(&android(&host), &app, &signal).await, "INVALID_ARGUMENT", "");

    let mac = mac_host();
    mac.install_app.replace(Some(Rc::new(|_, path, _| {
        Box::pin(async move { Ok(DeviceInstalledApp { app_id: Some("com.example.ios".into()), summary: format!("installed {path}") }) })
    })));
    let installed = executor.install(&ios(&mac, json!({})), &app, &signal).await.unwrap();
    assert_eq!(installed.app_id.as_deref(), Some("com.example.ios"));
    let (name, bytes) = uploads(&mac).remove(0);
    assert_eq!(name, "Demo.app.tar");
    assert!(bytes >= 1024, "a tar archive");

    dir.write("--version.app/Info.plist", "<plist/>");
    executor.install(&ios(&mac, json!({})), &dir.join("--version.app"), &signal).await.unwrap();
    assert!(uploads(&mac)[1].1 >= 1024, "its name is not a tar option");
}

/// install: an .app that tar cannot read whole is refused
#[rt::test]
async fn an_app_tar_cannot_read_whole_is_refused() {
    if rt::process::getuid() == 0 {
        return; // root ignores file modes
    }
    let dir = temp_dir("orq-install-");
    let secret = dir.write("Demo.app/Secret.dat", "x");
    rt::fs::sync::chmod(&secret, 0).unwrap();
    let (agent, executor) = scripted(|_| ok(json!({})));
    let installed = executor.install(&ios(&mac_host(), json!({})), &dir.join("Demo.app"), &AbortSignal::never()).await;
    matches(&refusal(installed).message, r"^Packing Demo\.app failed: .*Secret\.dat");
    assert!(agent.calls.borrow().is_empty(), "nothing is installed");
}

/// end: the agent-device session of a used lease is closed once; an unused one needs nothing
#[rt::test]
async fn a_used_leases_session_is_closed_once() {
    let (agent, executor) = scripted(|_| ok(json!({ "nodes": [] })));
    let ctx = android(&FakeDeviceHost::local());
    executor.end(&DeviceActionContext { host: ctx.host.clone(), lease: screened(json!({ "id": "unused" })) }).await;
    assert_eq!(agent.calls.borrow().len(), 0);
    execute(&executor, &ctx, json!({ "action": "snapshot" })).await.unwrap();
    executor.end(&ctx).await;
    executor.end(&ctx).await;
    let commands: Vec<String> = agent.calls.borrow().iter().map(|call| call.command.clone()).collect();
    assert_eq!(commands, ["snapshot", "close"]);
}

/// end: a lease its host drove itself has no agent-device session to close
#[rt::test]
async fn a_lease_its_host_drove_has_no_session_to_close() {
    let (agent, executor) = scripted(|_| ok(json!({})));
    let host = FakeDeviceHost::local();
    host.perform_action
        .replace(Some(Rc::new(|_, _, _| Box::pin(async { Ok(Some(DeviceActionOutcome { text: Some("1 nodes".into()), ..Default::default() })) }))));
    execute(&executor, &android(&host), json!({ "action": "snapshot" })).await.unwrap();
    executor.end(&android(&host)).await;
    assert_eq!(agent.calls.borrow().len(), 0);
}

/// a stale Orquester session holding the device is closed and the call retried; anyone else's is left alone
#[rt::test]
async fn a_stale_own_session_is_closed_but_nobody_elses() {
    fn in_use(session: &str) -> AgentDeviceResult {
        let message = format!("Device is already in use by session \"{session}\".");
        failed(json!({ "code": "DEVICE_IN_USE", "message": message, "details": { "session": session, "deviceId": "emulator-5554" } }))
    }
    let first = Cell::new(true);
    let (agent, executor) = scripted(move |calls| {
        if command(calls) == "snapshot" && first.replace(false) { in_use("orq-00000000000000aa") } else { ok(json!({ "nodes": [] })) }
    });
    execute(&executor, &android(&FakeDeviceHost::local()), json!({ "action": "snapshot" })).await.unwrap();
    let sessions: Vec<Option<String>> = agent.calls.borrow().iter().map(|call| call.session.clone()).collect();
    assert_eq!(sessions, [None, Some("orq-00000000000000aa".to_owned()), None]);

    let (foreign, executor) = scripted(|_| in_use("someone-else"));
    refused(execute(&executor, &android(&FakeDeviceHost::local()), json!({ "action": "snapshot" })).await, "DEVICE_BUSY", "");
    let commands: Vec<String> = foreign.calls.borrow().iter().map(|call| call.command.clone()).collect();
    assert_eq!(commands, ["snapshot"], "another caller's session cannot be closed");
}

/// restartApp: the app in front is relaunched; the home screen is refused (Android asks the launcher, iOS knows SpringBoard)
#[rt::test]
async fn restart_app_relaunches_the_app_in_front_but_not_the_home_screen() {
    // Android: appstate (fixture: the Pixel launcher in front) against the resolved HOME package.
    let signal = AbortSignal::never();
    let host = FakeDeviceHost::local();
    host.run_impl.replace(Rc::new(|_, _| Box::pin(async { Ok(printed("priority=0\ncom.google.android.apps.nexuslauncher/.NexusLauncherActivity\n")) })));
    let launcher = Rc::new(Cell::new(true));
    let in_front = launcher.clone();
    let (agent, executor) = scripted(move |calls| match command(calls) {
        "appstate" if in_front.get() => result("appstate"),
        "appstate" => ok(json!({ "platform": "android", "package": "com.example.app", "activity": "com.example.app.Main" })),
        _ => ok(json!({ "message": "Opened" })),
    });
    refused(executor.restart_app(&android(&host), &signal).await, "INVALID_ARGUMENT", "home screen");
    assert!(!agent.calls.borrow().iter().any(|call| call.command == "open"), "nothing relaunched");
    launcher.set(false);
    assert_eq!(executor.restart_app(&android(&host), &signal).await.unwrap().app_id, "com.example.app");
    assert_eq!(agent.last(), call("open", &["com.example.app", "--relaunch"], None));
    let home = "-s emulator-5554 shell cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.HOME";
    assert_eq!(runs(&host).last().unwrap(), &home.split(' ').collect::<Vec<_>>());

    // iOS: the session is bound to the foreground app first (appstate answers per session).
    let front = Rc::new(Cell::new("com.apple.springboard"));
    let in_front = front.clone();
    let (agent, executor) = scripted(move |calls| ok(if command(calls) == "open" { json!({ "appBundleId": in_front.get() }) } else { json!({}) }));
    let ctx = ios(&mac_host(), json!({}));
    refused(executor.restart_app(&ctx, &signal).await, "INVALID_ARGUMENT", "");
    front.set("com.example.ios");
    assert_eq!(executor.restart_app(&ctx, &signal).await.unwrap().app_id, "com.example.ios");
    assert_eq!(agent.lines(0), ["open --foreground", "open --foreground", "open com.example.ios --relaunch"]);
}

/// launch and restartApp go through a host that drives devices itself
#[rt::test]
async fn launch_and_restart_go_through_a_host_that_drives_devices_itself() {
    let signal = AbortSignal::never();
    let (agent, executor) = scripted(|_| ok(json!({})));
    let host = FakeDeviceHost::new("vphone:mac", DeviceHostKind::Byo, &[DevicePlatform::Ios], "This machine");
    let done = Rc::new(RefCell::new(Vec::new()));
    let log = done.clone();
    host.perform_action.replace(Some(Rc::new(move |_, action, _| {
        log.borrow_mut().push(format!("{} {}", action.action.as_str(), action.app.unwrap()));
        Box::pin(async { Ok(Some(DeviceActionOutcome::default())) })
    })));
    host.front_app.replace(Some("com.apple.springboard".into()));
    let ctx = ios(&host, json!({ "deviceId": "orq-lease-1" }));
    executor.launch(&ctx, "com.example.ios", &signal).await.unwrap();
    assert_eq!(done.take(), ["open_app com.example.ios"]);
    refused(executor.restart_app(&ctx, &signal).await, "INVALID_ARGUMENT", "");
    assert!(done.borrow().is_empty());
    host.front_app.replace(Some("com.example.ios".into()));
    assert_eq!(executor.restart_app(&ctx, &signal).await.unwrap().app_id, "com.example.ios");
    assert_eq!(done.take(), ["close_app com.example.ios", "open_app com.example.ios"]);
    assert!(agent.calls.borrow().is_empty());
}
