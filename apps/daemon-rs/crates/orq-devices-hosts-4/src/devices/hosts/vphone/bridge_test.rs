//! Port of apps/daemon/src/devices/hosts/vphone/bridge.test.ts (each test has its own bridge and vphoned; TS shares one pair)
use super::super::guest_client::VphoneGuestEndpoint;
use super::super::testing::{
    AvccChunkType, FIXTURE_AVCC, FIXTURE_DELTA_AU, FIXTURE_JPEG, FIXTURE_KEY_AU, FakeRpc, FakeVphoned, FakeVphonedOptions, FakeVphonedVia, avcc_demux,
    start_fake_vphoned,
};
use super::*;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DeviceStreamKind;
use orq_devices_3::devices::thumbnails::{DeviceThumbnails, DeviceThumbnailsDeps, ThumbnailSource};
use rt::fetch::{RequestInit, fetch};
use rt::http::{RequestOptions, request};
use ws::{ClientOptions, SendOptions};

const GUEST_TOKEN: &str = "guest-token-0123456789abcdef";
const BRIDGE_TOKEN: &str = "bridge-token-0123456789abcdef";
// serve-sim input protocol bytes, independent of the bridge implementation.
const TOUCH: u8 = 0x03;
const BUTTON: u8 = 0x04;
const KEY: u8 = 0x06;
const ORIENTATION: u8 = 0x07;
const SCREEN_CONFIG: u8 = 0x82;
const INPUT_ADMITTED: u8 = 0x83;

struct World {
    vphoned: Rc<FakeVphoned>,
    bridge: Rc<VphoneBridge>,
    origin: String,
}
struct Streamed {
    status: u16,
    type_: Option<String>,
    bytes: Bytes,
}
fn bearer(token: &str) -> Vec<(&'static str, String)> {
    vec![("authorization", format!("Bearer {token}"))]
}
impl World {
    async fn start() -> Self {
        Self::start_with(rt::console::silent(), None).await
    }
    async fn start_with(logger: Rc<dyn Logger>, answers_after: Option<Deferred<()>>) -> Self {
        let rpc: IndexMap<String, FakeRpc> = IndexMap::from([
            (
                "screen.screenshot".to_owned(),
                json!({ "mime_type": "image/jpeg", "width": 1290, "height": 2796, "data": rt::base64::encode(FIXTURE_JPEG) }).into(),
            ),
            ("input.touch".to_owned(), FakeRpc::Call(Rc::new(|params| json!({ "phase": params["phase"] })))),
            ("input.button".to_owned(), json!({}).into()),
            ("input.hid".to_owned(), json!({}).into()),
            ("input.type".to_owned(), json!({}).into()),
        ]);
        let vphoned = start_fake_vphoned(FakeVphonedOptions { token: GUEST_TOKEN.into(), rpc, answers_after, ..Default::default() }).await.unwrap();
        let client = Rc::new(VphoneGuestClient::new(VphoneGuestEndpoint { port: vphoned.port, token: GUEST_TOKEN.into() }));
        let device = VphoneBridgeDevice { client, screen: Some(VphoneScreenSize { width: 402.0, height: 874.0 }) };
        let bridge = VphoneBridge::new(VphoneBridgeOptions {
            token: BRIDGE_TOKEN.into(),
            device: Rc::new(move |id| (id == "orq-lease1").then(|| device.clone())),
            logger,
        });
        let origin = bridge.start().await.unwrap();
        World { vphoned, bridge, origin }
    }
    async fn close(self) {
        self.bridge.close().await;
        self.vphoned.close().await;
    }
    fn socket_url(&self) -> String {
        format!("{}/vendor/serve-sim/helper/ws?device=orq-lease1", self.origin.replacen("http", "ws", 1))
    }
    /// GET a bridge stream and read until `enough(bytes)`; then hang up.
    async fn read_stream(&self, path: &str, enough: impl Fn(&[u8]) -> bool + 'static) -> Streamed {
        self.read_stream_as(path, enough, bearer(BRIDGE_TOKEN)).await
    }
    async fn read_stream_as(&self, path: &str, enough: impl Fn(&[u8]) -> bool + 'static, headers: Vec<(&'static str, String)>) -> Streamed {
        let url = Url::parse(&format!("{}{path}", self.origin)).unwrap();
        let req = request(RequestOptions { headers: headers.into(), ..RequestOptions::from_url(&url) }).unwrap();
        let answer = req.response();
        req.end();
        let response = answer.await.unwrap();
        let (chunks, read) = (Rc::new(RefCell::new(Vec::new())), Deferred::<()>::new());
        let (into, done) = (chunks.clone(), read.clone());
        response.on_data(move |chunk| {
            into.borrow_mut().extend_from_slice(chunk);
            if enough(&into.borrow()) {
                done.resolve(());
            }
        });
        let done = read.clone();
        response.on_end(move || {
            done.resolve(());
        });
        read.promise().await;
        response.destroy();
        let bytes = chunks.borrow().clone().into();
        Streamed { status: response.status_code(), type_: response.header("content-type").map(|value| value.to_string()), bytes }
    }
}

/// "stream.avcc: vphone frames arrive as serve-sim envelopes the panel decodes"
#[rt::test]
async fn stream_avcc_vphone_frames_arrive_as_serve_sim_envelopes_the_panel_decodes() {
    let w = World::start().await;
    let got = w.read_stream("/vendor/serve-sim/helper/orq-lease1/stream.avcc", |data| avcc_demux(data).len() >= 3).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.type_.as_deref(), Some("application/octet-stream"));
    let chunks: Vec<_> = avcc_demux(&got.bytes).into_iter().map(|chunk| (chunk.type_, chunk.payload.to_vec())).collect();
    let expected = [
        (AvccChunkType::Description, FIXTURE_AVCC.to_vec()),
        (AvccChunkType::Keyframe, FIXTURE_KEY_AU.to_vec()),
        (AvccChunkType::Delta, FIXTURE_DELTA_AU.to_vec()),
    ];
    assert_eq!(chunks, expected, "the guest stream must deliver its frame envelopes");
    {
        let requests = w.vphoned.screen_requests.borrow();
        assert_eq!((&requests[0]["codec"], &requests[0]["box"], &requests[0]["key"]), (&json!("h264"), &json!([1600, 1600]), &json!(true)));
        assert!(requests[0]["bitrate"].as_f64().unwrap() > 0.0);
        assert_eq!(requests[1]["key"], false);
    }
    assert!(w.vphoned.origin_refusals.borrow().is_empty(), "never an Origin header to vphoned");
    assert!(w.vphoned.heads.borrow().iter().all(|head| head.get("origin").is_none()));
    w.close().await;
}

/// "stream.mjpeg: screenshots as multipart parts"
#[rt::test]
async fn stream_mjpeg_screenshots_as_multipart_parts() {
    let w = World::start().await;
    let head = format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", FIXTURE_JPEG.len());
    let part = [head.as_bytes(), FIXTURE_JPEG, b"\r\n"].concat();
    let length = part.len();
    let got = w.read_stream("/vendor/serve-sim/helper/orq-lease1/stream.mjpeg", move |data| data.len() >= length).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.type_.as_deref(), Some("multipart/x-mixed-replace; boundary=frame"));
    assert_eq!(got.bytes[..length], part);
    w.close().await;
}

/// "POST /vendor/serve-sim/api/screenshot?device=: one JPEG of that device (the fleet thumbnail)"
#[rt::test]
async fn post_screenshot_one_jpeg_of_that_device_the_fleet_thumbnail() {
    let w = World::start().await;
    let send = async |method: &str, query: &str, headers: Vec<(&'static str, String)>| {
        let body = if method == "POST" { "{}".into() } else { Default::default() };
        let init = RequestInit { method: Some(method.into()), headers: headers.into(), body, ..Default::default() };
        fetch(&format!("{}/vendor/serve-sim/api/screenshot{query}", w.origin), init).await.unwrap()
    };
    let shot = send("POST", "?device=orq-lease1", bearer(BRIDGE_TOKEN)).await;
    assert_eq!(shot.status(), 200);
    assert_eq!(shot.header("content-type").as_deref(), Some("image/jpeg"));
    assert_eq!(shot.bytes().await.unwrap(), FIXTURE_JPEG);
    assert_eq!(send("POST", "", bearer(BRIDGE_TOKEN)).await.status(), 400, "serve-sim's first-booted fallback is never taken");
    assert_eq!(send("POST", "?device=orq-other", bearer(BRIDGE_TOKEN)).await.status(), 404);
    assert_eq!(send("POST", "?device=orq-lease1", Vec::new()).await.status(), 401);
    assert_eq!(send("GET", "?device=orq-lease1", bearer(BRIDGE_TOKEN)).await.status(), 405);

    // The daemon's lease thumbnail route captures a research iPhone the same way (its hub is this bridge).
    let thumbnails = DeviceThumbnails::new(DeviceThumbnailsDeps { now: Rc::new(|| 0), fetch: None });
    let source = ThumbnailSource {
        origin: w.origin.clone(),
        token: Some(BRIDGE_TOKEN.into()),
        stream_kind: DeviceStreamKind::ServeSim,
        device_param: "orq-lease1".into(),
    };
    assert_eq!(thumbnails.get("lease1", source, 320).await.unwrap(), FIXTURE_JPEG);
    w.close().await;
}

/// "every bridge request needs the bridge token; unknown devices and paths are 404"
#[rt::test]
async fn every_bridge_request_needs_the_bridge_token_unknown_devices_and_paths_are_404() {
    let w = World::start().await;
    const AVCC: &str = "/vendor/serve-sim/helper/orq-lease1/stream.avcc";
    assert_eq!(w.read_stream_as(AVCC, |_| true, Vec::new()).await.status, 401);
    assert_eq!(w.read_stream_as(AVCC, |_| true, bearer(GUEST_TOKEN)).await.status, 401);
    assert_eq!(w.read_stream("/vendor/serve-sim/helper/orq-other/stream.avcc", |_| true).await.status, 404);
    assert_eq!(w.read_stream("/api/devices", |_| true).await.status, 404);
    let ws = WebSocket::new(&w.socket_url(), ClientOptions::default()).unwrap();
    let status = Deferred::<Result<u16, &str>>::new();
    let (answered, admitted) = (status.clone(), status.clone());
    ws.on_unexpected_response(move |_, response| {
        response.resume();
        answered.resolve(Ok(response.status_code()));
    });
    ws.on_open(move || {
        admitted.resolve(Err("An unauthenticated socket was admitted"));
    });
    assert_eq!(status.promise().await, Ok(401));
    ws.on_error(|_| {});
    ws.terminate();
    w.close().await;
}

/// "the input socket admits, sends the screen config, and relays touches, buttons, keys and text in order"
#[rt::test]
async fn the_input_socket_admits_sends_the_screen_config_and_relays_touches_buttons_keys_and_text_in_order() {
    let w = World::start().await;
    let mut headers = bearer(BRIDGE_TOKEN);
    headers.push(("origin", w.origin.clone()));
    let options = ClientOptions { headers: headers.into(), per_message_deflate: PerMessageDeflate::Off, ..Default::default() };
    let ws = WebSocket::new(&w.socket_url(), options).unwrap();
    let (received, both) = (Rc::new(RefCell::new(Vec::<Bytes>::new())), Deferred::<rt::Result<()>>::new());
    let (into, done, failed) = (received.clone(), both.clone(), both.clone());
    ws.on_message(move |data, _| {
        into.borrow_mut().push(data.clone());
        if into.borrow().len() == 2 {
            done.resolve(Ok(()));
        }
    });
    ws.on_error(move |error| {
        failed.resolve(Err(error.clone()));
    });
    both.promise().await.unwrap();
    let first_two = received.borrow().clone();
    assert_eq!(first_two[0], [INPUT_ADMITTED][..]);
    assert_eq!(first_two[1][0], SCREEN_CONFIG);
    assert_eq!(rt::json::parse(std::str::from_utf8(&first_two[1][1..]).unwrap()).unwrap(), json!({ "width": 402, "height": 874, "orientation": "portrait", "acceptsText": true }));

    let send = |tag: u8, payload: Value| {
        ws.send_with([&[tag], rt::json::stringify(&payload).as_bytes()].concat(), SendOptions::binary(true)).unwrap();
    };
    send(TOUCH, json!({ "type": "begin", "x": 0.5, "y": 0.25 }));
    for i in 1..=5 {
        send(TOUCH, json!({ "type": "move", "x": 0.5, "y": 0.25 + f64::from(i) * 0.05 }));
    }
    send(TOUCH, json!({ "type": "end", "x": 0.5, "y": 0.5 }));
    send(TOUCH, json!({ "type": "end", "x": 1.4, "y": -1 }));
    send(TOUCH, json!({ "type": "tap", "x": 0, "y": 0 }));
    send(BUTTON, json!({ "button": "siri" }));
    send(KEY, json!({ "type": "down", "usage": 70000 }));
    send(ORIENTATION, json!({ "orientation": "landscape_left" }));
    send(BUTTON, json!({ "button": "home" }));
    send(BUTTON, json!({ "button": "app_switcher" }));
    send(BUTTON, json!({ "button": "lock" }));
    send(KEY, json!({ "type": "down", "usage": 4 }));
    send(KEY, json!({ "type": "up", "usage": 4 }));
    ws.send(rt::json::stringify(&json!({ "type": "text", "text": "hello" }))).unwrap();

    w.vphoned.wait_for_call("input.type", 0).await;
    ws.close();
    let calls = w.vphoned.calls.borrow().clone();
    assert!(calls.iter().all(|call| call.via == FakeVphonedVia::Ws));
    let (touches, others): (Vec<_>, Vec<_>) = calls.iter().map(|call| (call.method.as_str(), Value::Object(call.params.clone()))).partition(|(method, _)| *method == "input.touch");
    assert_eq!(touches[0].1, json!({ "phase": "down", "x": 0.5, "y": 0.25, "normalized": true }));
    assert_eq!(touches.last().unwrap().1, json!({ "phase": "up", "x": 1, "y": 0, "normalized": true }));
    assert!(touches.iter().any(|(_, params)| params["phase"] == "move"));
    assert!(touches.iter().any(|(_, params)| params["phase"] == "up" && params["x"] == 0.5 && params["y"] == 0.5));
    assert_eq!(
        others,
        [
            ("input.button", json!({ "name": "home" })),
            ("input.button", json!({ "name": "home" })),
            ("input.button", json!({ "name": "home" })),
            ("input.button", json!({ "name": "power" })),
            ("input.hid", json!({ "page": 7, "usage": 4, "down": true })),
            ("input.hid", json!({ "page": 7, "usage": 4, "down": false })),
            ("input.type", json!({ "text": "hello" })),
        ]
    );
    // Strictly in order: every touch before the button.
    let first_button = calls.iter().position(|call| call.method == "input.button");
    assert!(first_button > calls.iter().rposition(|call| call.method == "input.touch"));
    assert!(w.vphoned.origin_refusals.borrow().is_empty());
    w.close().await;
}

/// "a full input queue drops new presses but still releases what is held, and says so once"
#[rt::test]
async fn a_full_input_queue_drops_new_presses_but_still_releases_what_is_held_and_says_so_once() {
    #[derive(Default)]
    struct Warnings(RefCell<Vec<String>>);
    impl Logger for Warnings {
        fn warn(&self, line: &str) {
            self.0.borrow_mut().push(line.into());
        }
    }
    let answers = Deferred::<()>::new();
    let warnings = Rc::new(Warnings::default());
    let w = World::start_with(warnings.clone(), Some(answers.clone())).await;
    let options = ClientOptions { headers: bearer(BRIDGE_TOKEN).into(), ..Default::default() };
    let ws = WebSocket::new(&w.socket_url(), options).unwrap();
    let (admitted, answered) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (first, pong) = (admitted.clone(), answered.clone());
    ws.on_message(move |_, _| {
        first.resolve(());
    });
    ws.on_pong(move |_| {
        pong.resolve(());
    });
    admitted.promise().await;
    let send = |tag: u8, payload: Value| {
        ws.send_with([&[tag], rt::json::stringify(&payload).as_bytes()].concat(), SendOptions::binary(true)).unwrap();
    };
    send(KEY, json!({ "type": "down", "usage": 4 }));
    w.vphoned.wait_for_call("input.hid", 0).await;

    // The first key waits for its answer; 256 more fill the queue.
    for i in 0..255 {
        send(KEY, json!({ "type": if i % 2 == 0 { "down" } else { "up" }, "usage": 5 }));
    }
    send(BUTTON, json!({ "button": "home" }));
    send(KEY, json!({ "type": "down", "usage": 6 }));
    send(KEY, json!({ "type": "up", "usage": 6 }));
    send(KEY, json!({ "type": "up", "usage": 5 }));
    send(KEY, json!({ "type": "up", "usage": 4 }));
    ws.ping("").unwrap();
    answered.promise().await;

    answers.resolve(());
    w.vphoned.wait_for_call("input.button", 0).await;
    ws.send(rt::json::stringify(&json!({ "type": "text", "text": "end" }))).unwrap();
    w.vphoned.wait_for_call("input.type", 0).await;
    let calls = w.vphoned.calls.borrow().clone();
    assert_eq!(calls.iter().position(|call| call.method == "input.button"), Some(256));
    let last: Vec<_> = calls[257..].iter().map(|call| Value::Object(call.params.clone())).collect();
    assert_eq!(last, [json!({ "page": 7, "usage": 5, "down": false }), json!({ "page": 7, "usage": 4, "down": false }), json!({ "text": "end" })]);
    assert_eq!(*warnings.0.borrow(), ["[devices] vphone input dropped: the research iPhone is not keeping up"]);
    ws.terminate();
    w.close().await;
}
