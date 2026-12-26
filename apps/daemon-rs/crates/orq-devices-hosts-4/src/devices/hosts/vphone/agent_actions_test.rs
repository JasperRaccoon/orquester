//! Port of apps/daemon/src/devices/hosts/vphone/agent-actions.test.ts
use super::super::guest_client::{VphoneGuestClient, VphoneGuestEndpoint, VphoneRpcError};
use super::super::testing::FIXTURE_JPEG;
use super::*;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::DeviceImageMimeType;
use rt::abort::AbortController;
use rt::json::from_value;
use serde_json::json;
use std::cell::RefCell;

/// A `ui.tree` result in the shape vphoned returns (Settings → General on an iOS 26 guest).
fn ui_tree() -> Value {
    json!({
        "count": 4,
        "pid": 312,
        "source": "ax",
        "truncated": false,
        "elements": [
            { "clickable": false, "enabled": true, "frame": { "height": 26.333333333333314, "width": 80, "x": 40, "y": 238 }, "identifier": "", "label": "General", "role": "text", "traits": 8590000192i64, "value": "", "visible": 1, "x": 80, "y": 251.16666666666666 },
            {
                "clickable": true,
                "enabled": true,
                "frame": { "height": 52, "width": 390, "x": 20, "y": 382.66666666666669 },
                "identifier": "com.apple.settings.general.about",
                "label": "About",
                "role": "button",
                "traits": 8589934657i64,
                "value": "",
                "visible": 1,
                "x": 215,
                "y": 408.66666666666669
            },
            { "clickable": true, "enabled": false, "frame": { "height": 52, "width": 390, "x": 20, "y": 434.6 }, "identifier": "", "label": "Software Update", "role": "button", "value": "1", "visible": 1 },
            { "clickable": true, "enabled": true, "frame": { "height": 44, "width": 0, "x": 20, "y": 500 }, "identifier": "", "label": "zero width", "role": "button" }
        ]
    })
}

/// A VM that answers `results`, `{}` for the rest.
#[derive(Default)]
struct Target {
    results: Map<String, Value>,
    calls: RefCell<Vec<(String, Value)>>,
    current: RefCell<Option<Rc<VphoneSnapshot>>>,
}
impl Target {
    fn new(results: Value) -> Self {
        Self { results: results.as_object().unwrap().clone(), ..Default::default() }
    }
    /// The calls from `from` on, as they went out in JSON.
    fn calls(&self, from: usize) -> Vec<(String, Value)> {
        self.calls.borrow()[from..].to_vec()
    }
}
#[async_trait(?Send)]
impl VphoneActionTarget for Target {
    async fn call(&self, method: &str, params: Map<String, Value>, _: VphoneCallOptions) -> rt::Result<Map<String, Value>> {
        let sent = rt::json::parse(&rt::json::stringify(&params)).unwrap();
        self.calls.borrow_mut().push((method.to_owned(), sent));
        Ok(self.results.get(method).and_then(Value::as_object).cloned().unwrap_or_default())
    }
    fn screen(&self) -> Option<VphoneScreenSize> {
        Some(VphoneScreenSize { width: 402.0, height: 874.0 })
    }
    fn snapshot(&self) -> Option<Rc<VphoneSnapshot>> {
        self.current.borrow().clone()
    }
    fn set_snapshot(&self, snapshot: Rc<VphoneSnapshot>) {
        *self.current.borrow_mut() = Some(snapshot);
    }
}

async fn run(target: &Target, input: Value) -> rt::Result<DeviceActionOutcome> {
    perform_vphone_action(target, &from_value(input).unwrap(), &AbortController::new().signal()).await
}
fn call(method: &str, params: Value) -> (String, Value) {
    (method.to_owned(), params)
}

/// "ui.tree renders as compact @eN lines and keeps each ref's frame"
#[test]
fn ui_tree_renders_as_compact_en_lines_and_keeps_each_refs_frame() {
    let snapshot = render_snapshot(&parse_ui_tree(ui_tree().as_object().unwrap()), false);
    assert!(rt::re!(r"@e1 \[text\].*General").test(&snapshot.text));
    assert!(rt::re!(r"@e2 \[button\].*About.*com\.apple\.settings\.general\.about").test(&snapshot.text));
    assert!(!snapshot.elements["e3"].enabled);
    assert_eq!(snapshot.refs.keys().collect::<Vec<_>>(), ["e1", "e2", "e3"]);
    let about = snapshot.refs["e2"];
    assert_eq!((about.x, about.y, about.width, about.height), (20.0, 382.66666666666669, 390.0, 52.0));
}

/// "snapshot, then ref taps: a unique identifier taps the element, else the frame's center"
#[rt::test]
async fn snapshot_then_ref_taps_a_unique_identifier_taps_the_element_else_the_frames_center() {
    let t = Target::new(json!({ "ui.tree": ui_tree() }));
    let snap = run(&t, json!({ "action": "snapshot" })).await.unwrap();
    assert_eq!(t.calls(0)[0].0, "ui.tree");
    assert_eq!(snap.refs.unwrap().len(), 3);

    let about = run(&t, json!({ "action": "tap", "ref": "@e2" })).await.unwrap();
    assert_eq!(t.calls(1), [call("ui.tap_element", json!({ "identifier": "com.apple.settings.general.about" }))]);
    assert_eq!(about.point, Some(DevicePoint { x: 215.0, y: 408.67 }));

    run(&t, json!({ "action": "tap", "ref": "e1" })).await.unwrap();
    assert_eq!(t.calls(2), [call("input.tap", json!({ "x": 80, "y": 251.17 }))]);

    run(&t, json!({ "action": "fill", "ref": "@e1", "text": "hi" })).await.unwrap();
    assert_eq!(t.calls(3), [call("input.tap", json!({ "x": 80, "y": 251.17 })), call("input.type", json!({ "text": "hi" }))]);

    let error = run(&t, json!({ "action": "tap", "ref": "@e9" })).await.unwrap_err();
    assert!(error.downcast_ref::<DeviceError>().unwrap().message.contains("new snapshot"));
}

/// "each action kind maps onto its vphoned method; unsupported kinds say so"
#[rt::test]
async fn each_action_kind_maps_onto_its_vphoned_method_unsupported_kinds_say_so() {
    let t = Target::new(json!({
        "screen.screenshot": { "mime_type": "image/jpeg", "width": 1290, "height": 2796, "data": rt::base64::encode(FIXTURE_JPEG) },
        "logs.syslog": { "lines": ["SpringBoard: ready", { "process": "backboardd", "message": "touch" }] },
        "apps.launch": { "pid": 9, "frontmost_verified": false }
    }));
    for input in [
        json!({ "action": "tap", "x": 10, "y": 20 }),
        json!({ "action": "long_press", "x": 10, "y": 20, "durationMs": 1500 }),
        json!({ "action": "type", "text": "abc" }),
        json!({ "action": "press", "key": "home" }),
        json!({ "action": "press", "key": "lock" }),
        json!({ "action": "press", "key": "enter" }),
        json!({ "action": "swipe", "direction": "up" }),
        json!({ "action": "scroll", "direction": "down" }),
        json!({ "action": "swipe", "from": { "x": 1, "y": 2 }, "to": { "x": 3, "y": 4 } }),
    ] {
        run(&t, input).await.unwrap();
    }
    let opened = run(&t, json!({ "action": "open_app", "app": "com.apple.Preferences" })).await.unwrap();
    run(&t, json!({ "action": "close_app", "app": "com.apple.Preferences" })).await.unwrap();
    run(&t, json!({ "action": "open_url", "url": "https://example.test" })).await.unwrap();
    let shot = run(&t, json!({ "action": "screenshot" })).await.unwrap();
    let logs = run(&t, json!({ "action": "logs", "seconds": 500 })).await.unwrap();
    run(&t, json!({ "action": "wait", "text": "About", "timeoutMs": 2000 })).await.unwrap();
    run(&t, json!({ "action": "location", "lat": 1.5, "lon": 2.5 })).await.unwrap();

    let (swipes, others): (Vec<_>, Vec<_>) = t.calls(0).into_iter().partition(|(method, _)| method == "input.swipe");
    assert_eq!(swipes.len(), 3);
    for (_, points) in &swipes[..2] {
        let [x1, y1, x2, y2] = ["x1", "y1", "x2", "y2"].map(|key| points[key].as_f64().unwrap());
        assert_eq!(x1, x2, "upward swipes stay on one vertical axis");
        assert!(y1 > y2);
        assert!((0.0..=402.0).contains(&x1));
        assert!(y2 >= 0.0 && y1 <= 874.0);
    }
    let mut explicit = swipes[2].1.clone();
    explicit.as_object_mut().unwrap().shift_remove("seconds");
    assert_eq!(explicit, json!({ "x1": 1, "y1": 2, "x2": 3, "y2": 4 }));
    let others = others.into_iter().map(|(method, params)| match method.as_str() {
        "logs.syslog" => (method, json!({ "seconds": params["seconds"] })),
        _ => (method, params),
    });
    assert_eq!(
        others.collect::<Vec<_>>(),
        [
            call("input.tap", json!({ "x": 10, "y": 20 })),
            call("input.long_press", json!({ "x": 10, "y": 20, "seconds": 1.5 })),
            call("input.type", json!({ "text": "abc" })),
            call("input.button", json!({ "name": "home" })),
            call("input.button", json!({ "name": "power" })),
            call("input.key", json!({ "name": "return" })),
            call("apps.launch", json!({ "bundle_id": "com.apple.Preferences" })),
            call("apps.terminate", json!({ "bundle_id": "com.apple.Preferences" })),
            call("apps.open_url", json!({ "url": "https://example.test" })),
            call("screen.screenshot", json!({})),
            call("logs.syslog", json!({ "seconds": 60 })),
            call("ui.wait", json!({ "text": "About", "timeout": 2 })),
            call("location.set", json!({ "latitude": 1.5, "longitude": 2.5 })),
        ]
    );
    assert!(opened.text.unwrap().contains("com.apple.Preferences"), "an unverified launch reports which app needs checking");
    let image = shot.image.unwrap();
    assert_eq!(image.mime_type, DeviceImageMimeType::Jpeg);
    assert_eq!(image.data, FIXTURE_JPEG);
    assert_eq!(image.width, 1290);
    assert_eq!(logs.text.as_deref(), Some("SpringBoard: ready\nbackboardd: touch"));
    let alternate = Target::new(json!({ "logs.syslog": { "output": "a\nb" } }));
    assert_eq!(run(&alternate, json!({ "action": "logs" })).await.unwrap().text.as_deref(), Some("a\nb"));

    for input in [
        json!({ "action": "rotate", "orientation": "landscape" }),
        json!({ "action": "appearance", "appearance": "dark" }),
        json!({ "action": "permissions", "app": "x", "permission": "camera", "grant": "grant" }),
        json!({ "action": "press", "key": "back" }),
    ] {
        let error = run(&t, input.clone()).await.unwrap_err();
        assert_eq!(error.downcast_ref::<DeviceError>().map(|error| error.code), Some(DeviceErrorCodeOrGeneric::InvalidArgument), "{input}");
    }
}

/// "force methods are never sent"
#[rt::test]
async fn force_methods_are_never_sent() {
    let client = VphoneGuestClient::new(VphoneGuestEndpoint { port: 1, token: "unused".into() });
    let params = json!({ "bundle_id": "x", "force": true }).as_object().unwrap().clone();
    let error = client.call("apps.uninstall", params, VphoneCallOptions::default()).await.unwrap_err();
    assert_eq!(error.downcast_ref::<VphoneRpcError>().unwrap().code, "refused");
}
