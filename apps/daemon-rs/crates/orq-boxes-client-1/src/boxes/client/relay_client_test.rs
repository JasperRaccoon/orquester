//! `connect_box_relay` against a small box over a real socket (the TS client is covered by the hub's tests).
use super::*;
use crate::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use orq_api_5::api_pkg::{
    BoxChannelOpenedInfo, BoxControlMessage, BoxFsWatchParams, BoxResponseMessage, BoxStream, box_methods, decode_data_frame, encode_data_frame,
};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxProcessExt};
use rt::net::{Server, ServerOptions, create_server};
use serde_json::json;
use std::collections::HashMap;

/// What the daemon's side of the relay saw.
#[derive(Default)]
struct Seen {
    requests: RefCell<Vec<(String, Value)>>,
    cancelled: RefCell<Vec<i64>>,
    files: RefCell<HashMap<String, Vec<u8>>>,
    sockets: RefCell<Vec<Socket>>,
    /// The welcome says the box is away; a status right after it says it is back.
    away_at_welcome: Cell<bool>,
}

fn state(connected: bool) -> RelayBoxState {
    let sys = local_sys_info(BoxSysInfoOverrides::default());
    RelayBoxState { box_id: "b1".into(), connected, sys, paths: BoxPathMap::Identity, agent_version: "v1".into(), procs: Vec::new() }
}
fn send(socket: &Socket, message: &impl serde::Serialize) {
    socket.write(encode_relay_text(&rt::json::stringify(message)));
}
fn send_data(socket: &Socket, ch: i64, payload: &[u8]) {
    socket.write(encode_relay_frame(RELAY_FRAME_BINARY, &encode_data_frame(ch, BoxStream::FromBox, payload).unwrap()));
}

/// Answers requests, echoes tcp and exec channels, keeps written files.
fn relay(seen: &Rc<Seen>) -> Server {
    let seen = seen.clone();
    create_server(ServerOptions::default(), move |socket| {
        seen.sockets.borrow_mut().push(socket.clone());
        let (seen, decoder, socket) = (seen.clone(), RelayFrameDecoder::new(), socket.clone());
        let channels: RefCell<HashMap<i64, BoxChannelSpec>> = RefCell::default();
        let this = socket.clone();
        this.on_error(|_| {});
        this.on_data(move |chunk| {
            for frame in decoder.push(chunk).unwrap() {
                let text = match frame {
                    RelayFrame::Text { text } => text,
                    RelayFrame::Binary { data } => {
                        let frame = decode_data_frame(&data).unwrap();
                        match channels.borrow().get(&frame.channel) {
                            Some(BoxChannelSpec::FileWrite { path, .. }) => seen.files.borrow_mut().entry(path.clone()).or_default().extend_from_slice(frame.payload),
                            Some(_) => send_data(&socket, frame.channel, frame.payload),
                            None => {}
                        }
                        send(&socket, &BoxControlMessage::Credit { ch: frame.channel, bytes: frame.payload.len() as i64 });
                        continue;
                    }
                };
                match rt::json::parse_as::<RelayLocalMessage>(&text) {
                    Ok(RelayLocalMessage::Hello(hello)) if hello.box_id == "b1" => {
                        let away = seen.away_at_welcome.get();
                        send(&socket, &RelayLocalMessage::Welcome(state(!away)));
                        if away {
                            send(&socket, &RelayLocalMessage::Status(state(true)));
                        }
                    }
                    Ok(RelayLocalMessage::Hello(_)) => send(&socket, &json!({ "t": "relay-reject", "message": "Unknown box" })),
                    Ok(RelayLocalMessage::Cancel(cancel)) => seen.cancelled.borrow_mut().push(cancel.id),
                    _ => match parse_control_message(&text).unwrap() {
                        BoxControlMessage::Req(request) => {
                            seen.requests.borrow_mut().push((request.method.clone(), request.params.clone()));
                            if request.method != "never" {
                                send(&socket, &BoxControlMessage::Res(BoxResponseMessage::Ok { id: request.id, result: request.params }));
                            }
                        }
                        BoxControlMessage::Open { ch, spec } => {
                            let pid = matches!(spec, BoxChannelSpec::Exec(_)).then_some(7);
                            channels.borrow_mut().insert(ch, spec);
                            send(&socket, &BoxControlMessage::Opened { ch, info: Some(BoxChannelOpenedInfo { pid, ..Default::default() }) });
                        }
                        BoxControlMessage::Eof { ch, .. } => {
                            send(&socket, &BoxControlMessage::Eof { ch, stream: BoxStream::FromBox });
                            if matches!(channels.borrow().get(&ch), Some(BoxChannelSpec::Exec(_))) {
                                send(&socket, &BoxControlMessage::Exit { ch, code: Some(3), signal: None });
                            }
                            send(&socket, &BoxControlMessage::Close { ch, error: None });
                        }
                        _ => {}
                    },
                }
            }
        });
    })
}

#[rt::test]
async fn requests_channels_and_forwards_work_over_the_relay() {
    let dir = rt::testing::temp_dir("relay-");
    let path = format!("{}/box.sock", dir.path());
    let seen: Rc<Seen> = Rc::default();
    let server = relay(&seen);
    server.listen(path.as_str()).await.unwrap();

    let refused = connect_box_relay(&path, ConnectBoxRelayOptions { box_id: "other".into(), ..Default::default() }).await.err().unwrap();
    assert_eq!((refused.code(), refused.message()), (Some("BOX_RELAY_REJECTED"), "Unknown box"));

    let connection = connect_box_relay(&path, ConnectBoxRelayOptions { box_id: "b1".into(), ..Default::default() }).await.unwrap();
    assert!(connection.connected());
    assert_eq!(connection.request_raw("x.echo", json!({ "a": [1, "é"] }), BoxRequestOptions::default()).await.unwrap(), json!({ "a": [1, "é"] }));
    let late = connection.request_raw("never", json!({}), BoxRequestOptions { timeout_ms: Some(5), signal: None }).await.unwrap_err();
    assert_eq!(late.code(), Some("TIMEOUT"));

    // Past the credit window, both ways.
    let big: Vec<u8> = (0..3_000_000u32).map(|n| n as u8).collect();
    connection.write_file("/big", big.clone().into(), BoxWriteFileOptions::default()).await.unwrap();
    assert!(seen.files.borrow()["/big"] == big);
    assert_eq!(seen.cancelled.borrow().len(), 1);
    connection.write_file("/empty", "".into(), BoxWriteFileOptions::default()).await.unwrap();

    let tcp = connection.open_tcp(80, None).await.unwrap();
    let writing = big.clone();
    tcp.end_with(writing);
    assert!(tcp.collect_bytes().await.unwrap() == big);

    let process = connection.exec(BoxExecOptions { command: "cat".into(), ..Default::default() }).unwrap();
    let exited: Deferred<Option<i64>> = Deferred::new();
    let exit = exited.clone();
    process.once_exit(move |code, _| {
        exit.resolve(code);
    });
    process.stdin().end_with("hello");
    assert_eq!(process.stdout().collect_text().await.unwrap(), "hello");
    assert_eq!((exited.promise().await, process.pid(), process.output_offset()), (Some(3), Some(7), Some(5)));

    let forward = connection.forward_to_host(8080, BoxForwardToHostOptions::default()).await.unwrap();
    let client = rt::net::connected((forward.host_port(), "127.0.0.1")).await.unwrap();
    client.end_with("through");
    assert_eq!(client.collect_text().await.unwrap(), "through");
    forward.close().await.unwrap();
    connection.close();
    server.close().await.unwrap();
}

/// TS checks only the box, `connected`, and that `sys` and `paths` are there.
#[test]
fn an_odd_box_state_is_still_one() {
    let read = |value: Value| box_state(value.as_object().unwrap().clone(), "b1");
    let odd = json!({ "t": "relay-welcome", "boxId": "b1", "connected": true, "sys": { "hostname": "h", "cpus": "4" }, "paths": null, "procs": [{ "procId": "p" }, 3] });
    let state = read(odd).unwrap();
    assert_eq!((state.sys.hostname.as_str(), state.sys.cpus, state.agent_version.as_str(), state.paths), ("h", 0, "", BoxPathMap::Identity));
    assert_eq!(state.procs.iter().map(|proc| proc.proc_id.as_str()).collect::<Vec<_>>(), ["p"]);
    assert!(read(json!({ "boxId": "b2", "connected": true, "sys": {}, "paths": {} })).is_none());
    assert!(read(json!({ "boxId": "b1", "connected": 1, "sys": {}, "paths": {} })).is_none());
    assert!(read(json!({ "boxId": "b1", "connected": true, "sys": null, "paths": {} })).is_none());
    assert!(read(json!({ "boxId": "b1", "connected": true, "sys": {} })).is_none());
}

/// Also box hub relay across a dropped link › a relay that reconnects while the box is away asks for its watches once the box is back
#[rt::test]
async fn it_reconnects_replays_watches_and_stops_on_close() {
    let dir = rt::testing::temp_dir("relay-");
    let path = format!("{}/box.sock", dir.path());
    let gone = connect_box_relay(&path, ConnectBoxRelayOptions { box_id: "b1".into(), timeout_ms: Some(20), signal: None }).await.err().unwrap();
    assert_eq!(gone.message(), format!("No relay for box b1 at {path}"));

    let seen: Rc<Seen> = Rc::default();
    let server = relay(&seen);
    server.listen(path.as_str()).await.unwrap();
    let connection = connect_box_relay(&path, ConnectBoxRelayOptions { box_id: "b1".into(), ..Default::default() }).await.unwrap();
    let up: Rc<RefCell<Vec<bool>>> = Rc::default();
    let statuses = up.clone();
    connection.on_status(Rc::new(move |connected| statuses.borrow_mut().push(connected)));
    let next_status = || {
        let next: Deferred<()> = Deferred::new();
        let promise = next.promise();
        connection.on_status(Rc::new(move |_| {
            next.resolve(());
        }));
        promise
    };
    let watch = BoxFsWatchParams { watch_id: "w".into(), path: "/d".into(), recursive: true, ignore: None };
    connection.request(box_methods::FsWatch, watch, BoxRequestOptions::default()).await.unwrap();

    // The daemon goes away and comes back: a request made meanwhile waits.
    let socket = seen.sockets.borrow().last().cloned().unwrap();
    let down = next_status();
    socket.destroy();
    down.await;
    assert_eq!(connection.request_raw("x.echo", json!(1), BoxRequestOptions::default()).await.unwrap(), json!(1));
    let methods: Vec<_> = seen.requests.borrow().iter().map(|(method, _)| method.clone()).collect();
    assert_eq!(methods, ["fs.watch", "fs.watch", "x.echo"]);
    assert_eq!(*up.borrow(), [false, true]);

    // The same, with the box connected only after the relay.
    seen.requests.borrow_mut().clear();
    seen.away_at_welcome.set(true);
    let socket = seen.sockets.borrow().last().cloned().unwrap();
    let down = next_status();
    socket.destroy();
    down.await;
    connection.request_raw("x.echo", json!(1), BoxRequestOptions::default()).await.unwrap();
    let methods: Vec<_> = seen.requests.borrow().iter().map(|(method, _)| method.clone()).collect();
    assert_eq!(methods, ["fs.watch", "x.echo"]);

    // The box itself drops: the relay says so.
    let socket = seen.sockets.borrow().last().cloned().unwrap();
    let down = next_status();
    send(&socket, &RelayLocalMessage::Status(state(false)));
    down.await;
    assert!(!connection.connected());
    let waiting = rt::spawn({
        let connection = connection.clone();
        async move { connection.request_raw("x.echo", json!(2), BoxRequestOptions::default()).await }
    });
    connection.close();
    assert_eq!(waiting.await.unwrap_err().code(), Some("BOX_RELAY_CLOSED"));
    server.close().await.unwrap();
}
