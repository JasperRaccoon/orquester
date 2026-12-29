//! Port of apps/daemon/src/boxes/client/mux.test.ts
use super::*;
use crate::boxes::client::connection::{LinkInfo, LinkedBoxConnection, LinkedBoxConnectionOptions};
use crate::boxes::client::relay_codec::{RELAY_FRAME_BINARY, RELAY_FRAME_TEXT, RelayFrame, RelayFrameDecoder, encode_relay_frame, encode_relay_text};
use crate::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use orq_api_5::api_pkg::{BoxNoParams, BoxPathMap, BoxPathParams, box_methods, parse_control_message};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxRequestOptions};
use serde_json::json;

type Sent = Rc<RefCell<Vec<BoxControlMessage>>>;
/// `(channel, stream, bytes)`.
type Data = Rc<RefCell<Vec<(i64, BoxStream, i64)>>>;

struct Capture {
    sent: Sent,
    data: Data,
}
impl MuxTransport for Capture {
    fn send_text(&self, text: String) {
        self.sent.borrow_mut().push(parse_control_message(&text).unwrap());
    }
    fn send_binary(&self, frame: Vec<u8>) {
        let decoded = decode_data_frame(&frame).unwrap();
        self.data.borrow_mut().push((decoded.channel, decoded.stream, decoded.payload.len() as i64));
    }
}

/// A mux whose outgoing frames are captured.
fn capture() -> (Rc<BoxMux>, Sent, Data) {
    let (sent, data): (Sent, Data) = Default::default();
    let on_request: MuxRequestHandler = Rc::new(|method, params, _| {
        let result = if method == "echo" { Ok(params) } else { Err(Error::new("nope").with_code("UNKNOWN_METHOD")) };
        Box::pin(async move { result })
    });
    let mux = BoxMux::new(Rc::new(Capture { sent: sent.clone(), data: data.clone() }), MuxHandlers { on_request: Some(on_request), ..Default::default() });
    (mux, sent, data)
}

/// `await new Promise((resolve) => setImmediate(resolve))`.
async fn immediate() {
    rt::promise::after_microtasks(4).await;
}

fn within(timeout_ms: i64) -> MuxRequestOptions {
    MuxRequestOptions { timeout_ms, signal: None }
}

fn frame(channel: i64, bytes: usize) -> Bytes {
    encode_data_frame(channel, BoxStream::FromBox, &vec![0; bytes]).unwrap().into()
}

/// "relay frames survive arbitrary chunking"
#[test]
fn relay_frames_survive_arbitrary_chunking() {
    let frames = [
        encode_relay_text(r#"{"t":"ping","id":1}"#),
        encode_relay_frame(RELAY_FRAME_BINARY, &encode_data_frame(2, BoxStream::FromBox, b"payload").unwrap()),
        encode_relay_frame(RELAY_FRAME_TEXT, b""),
    ]
    .concat();
    let decoder = RelayFrameDecoder::new();
    let out: Vec<RelayFrame> = frames.chunks(3).flat_map(|chunk| decoder.push(&Bytes::copy_from_slice(chunk)).unwrap()).collect();
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], RelayFrame::Text { text: r#"{"t":"ping","id":1}"#.into() });
    let RelayFrame::Binary { data } = &out[1] else { panic!("not binary") };
    assert_eq!(decode_data_frame(data).unwrap().payload, b"payload");
    assert_eq!(out[2], RelayFrame::Text { text: String::new() });
    let error = RelayFrameDecoder::new().push(&Bytes::from_static(&[0, 0, 0, 1, 7, 0])).unwrap_err();
    assert!(error.message().contains("kind"));
}

/// "requests: ids, results, errors, timeouts; peer requests are served"
#[rt::test]
async fn requests_ids_results_errors_timeouts() {
    let (mux, sent, _) = capture();
    let answer = mux.request("fs.stat", json!({ "path": "/x" }), within(5_000));
    let expected = BoxControlMessage::Req(BoxRequestMessage { id: 1, method: "fs.stat".into(), params: json!({ "path": "/x" }) });
    assert_eq!(sent.borrow().last(), Some(&expected));
    mux.receive_control(BoxControlMessage::Res(BoxResponseMessage::Ok { id: 1, result: json!({ "kind": "dir" }) }));
    assert_eq!(answer.await.unwrap(), json!({ "kind": "dir" }));

    let failing = mux.request("fs.rm", json!({}), within(5_000));
    let error = BoxRpcError { code: "ENOENT".into(), message: "gone".into() };
    mux.receive_control(BoxControlMessage::Res(BoxResponseMessage::Err { id: 2, error: Some(error) }));
    let error = failing.await.unwrap_err();
    assert_eq!((error.code(), error.message()), (Some("ENOENT"), "gone"));

    assert_eq!(mux.request("slow", json!({}), within(5)).await.unwrap_err().code(), Some("TIMEOUT"));

    mux.receive_control(BoxControlMessage::Req(BoxRequestMessage { id: 9, method: "echo".into(), params: json!({ "a": 1 }) }));
    mux.receive_control(BoxControlMessage::Req(BoxRequestMessage { id: 10, method: "other".into(), params: json!({}) }));
    immediate().await;
    let responses: Vec<_> = sent.borrow().iter().filter(|m| matches!(m, BoxControlMessage::Res(_))).cloned().collect();
    let refused = BoxRpcError { code: "UNKNOWN_METHOD".into(), message: "nope".into() };
    assert_eq!(
        responses,
        [
            BoxControlMessage::Res(BoxResponseMessage::Ok { id: 9, result: json!({ "a": 1 }) }),
            BoxControlMessage::Res(BoxResponseMessage::Err { id: 10, error: Some(refused) }),
        ]
    );

    let pending = mux.request("x", json!({}), within(5_000));
    mux.shutdown();
    assert_eq!(pending.await.unwrap_err().code(), Some("BOX_DISCONNECTED"));
    assert_eq!(mux.request("y", json!({}), within(5_000)).await.unwrap_err().code(), Some("BOX_DISCONNECTED"));
}

/// "channels: even ids, credit window, frame size, credit return"
#[rt::test]
async fn channels_even_ids_credit_window_frame_size_credit_return() {
    let (mux, sent, data) = capture();
    let channel = mux.open(BoxChannelSpec::Tcp { host: None, port: 80 });
    assert_eq!(channel.id, 2);
    assert_eq!(mux.open(BoxChannelSpec::Tcp { host: None, port: 81 }).id, 4);
    mux.receive_control(BoxControlMessage::Opened { ch: 2, info: None });
    channel.opened.clone().await.unwrap();

    // Sending more than the window stops at the window until credit arrives.
    let total = BOX_CHANNEL_WINDOW_BYTES + 100_000;
    let sender = channel.clone();
    let sending = rt::spawn(async move { sender.send(BoxStream::ToBox, vec![0; total as usize].into()).await });
    immediate().await;
    let sent_bytes = || data.borrow().iter().filter(|(ch, _, _)| *ch == 2).map(|(_, _, bytes)| bytes).sum::<i64>();
    assert_eq!(sent_bytes(), BOX_CHANNEL_WINDOW_BYTES);
    assert!(data.borrow().iter().all(|(_, _, bytes)| *bytes <= BOX_MAX_FRAME_PAYLOAD as i64));
    mux.receive_control(BoxControlMessage::Credit { ch: 2, bytes: 100_000 });
    sending.await.unwrap();
    assert_eq!(sent_bytes(), total);

    // Inbound bytes are acknowledged once consumed.
    let got: Rc<RefCell<Vec<usize>>> = Rc::default();
    let seen = got.clone();
    channel.on_data.replace(Some(Rc::new(move |_, chunk| seen.borrow_mut().push(chunk.len()))));
    mux.receive_binary(frame(2, 70_000));
    channel.consumed(70_000);
    assert_eq!(*got.borrow(), [70_000]);
    assert_eq!(sent.borrow().last(), Some(&BoxControlMessage::Credit { ch: 2, bytes: 70_000 }));

    let closed_with: Rc<RefCell<Option<BoxError>>> = Rc::default();
    let closed = closed_with.clone();
    channel.on_close.replace(Some(Rc::new(move |error| drop(closed.replace(error.cloned())))));
    mux.receive_control(BoxControlMessage::Close { ch: 2, error: Some(BoxRpcError { code: "ENOSPC".into(), message: "full".into() }) });
    assert_eq!(closed_with.borrow().as_ref().map(|error| error.code.as_str()), Some("ENOSPC"));
    // Data for a closed id is dropped.
    mux.receive_binary(frame(2, 1));
    assert_eq!(*got.borrow(), [70_000]);
}

/// "box-opened channels: refused without a handler, odd ids only"
#[rt::test]
async fn box_opened_channels_refused_without_a_handler_odd_ids_only() {
    let (mux, sent, _) = capture();
    mux.receive_control(BoxControlMessage::Open { ch: 1, spec: BoxChannelSpec::SshAgent });
    let error = BoxRpcError { code: "UNKNOWN_CHANNEL".into(), message: "No handler for ssh-agent channels".into() };
    assert_eq!(sent.borrow().last(), Some(&BoxControlMessage::OpenFailed { ch: 1, error }));
    mux.receive_control(BoxControlMessage::Open { ch: 2, spec: BoxChannelSpec::SshAgent });
    let last = sent.borrow().last().cloned();
    let Some(BoxControlMessage::OpenFailed { error, .. }) = last else { panic!("not refused") };
    assert_eq!(error.code, "BAD_CHANNEL");
}

/// "an open without a spec is refused, and an open-failed without an error fails the open"
#[rt::test]
async fn an_open_without_a_spec_and_an_open_failed_without_an_error() {
    let (mux, sent, _) = capture();
    mux.receive_control(parse_control_message(r#"{"t":"open","ch":1}"#).unwrap());
    let error = BoxRpcError { code: "UNKNOWN_CHANNEL".into(), message: "No handler for undefined channels".into() };
    assert_eq!(sent.borrow().last(), Some(&BoxControlMessage::OpenFailed { ch: 1, error }));
    let channel = mux.open(BoxChannelSpec::Tcp { host: None, port: 80 });
    mux.receive_control(parse_control_message(&format!(r#"{{"t":"open-failed","ch":{}}}"#, channel.id)).unwrap());
    let error = channel.opened.clone().await.unwrap_err();
    assert_eq!((error.code(), error.message()), (Some("INTERNAL"), "The channel could not be opened"));
}

/// "LinkedBoxConnection: requests wait for a link until their timeout"
#[rt::test(paused)]
async fn linked_box_connection_requests_wait_for_a_link_until_their_timeout() {
    rt::time::mock_now(0);
    let info = |agent_version: &str| LinkInfo {
        sys: Rc::new(local_sys_info(BoxSysInfoOverrides::default())),
        paths: BoxPathMap::Identity,
        agent_version: agent_version.into(),
        procs: Vec::new(),
        capabilities: None,
        ssh_host_key: None,
        nics: None,
    };
    let connection = LinkedBoxConnection::new("b1", info("v"), LinkedBoxConnectionOptions::default());
    assert!(!connection.connected());
    let asking = connection.clone();
    let timed_out = rt::spawn(async move {
        asking.request(box_methods::SysInfo, BoxNoParams {}, BoxRequestOptions { timeout_ms: Some(10), signal: None }).await.map(|_| ())
    });
    rt::time::advance(10).await;
    assert_eq!(timed_out.await.unwrap_err().code(), Some("BOX_DISCONNECTED"));

    let (mux, sent, _) = capture();
    let asking = connection.clone();
    let waiting = rt::spawn(async move {
        let options = BoxRequestOptions { timeout_ms: Some(10_000), signal: None };
        asking.request(box_methods::FsRealpath, BoxPathParams { path: "/a".into() }, options).await
    });
    let statuses: Rc<RefCell<Vec<bool>>> = Rc::default();
    let seen = statuses.clone();
    connection.on_status(Rc::new(move |up| seen.borrow_mut().push(up)));
    connection.attach_link(&mux, info("v2"), None);
    immediate().await;
    let id = sent.borrow().iter().find_map(|m| if let BoxControlMessage::Req(req) = m { Some(req.id) } else { None }).unwrap();
    mux.receive_control(BoxControlMessage::Res(BoxResponseMessage::Ok { id, result: json!("/real/a") }));
    assert_eq!(waiting.await.unwrap(), "/real/a");
    assert_eq!(connection.agent_version(), "v2");
    connection.detach_link(Some(&mux));
    assert_eq!(*statuses.borrow(), [true, false]);
}
