//! The serde types against `apps/box-agent/fixtures`, the golden frames the TypeScript and Go sides share.
use super::*;

fn fixture(name: &str) -> Value {
    let path = format!("{}/../../../box-agent/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    rt::json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}
fn entries(value: &Value) -> impl Iterator<Item = (&String, &Vec<Value>)> {
    value.as_object().unwrap().iter().map(|(name, list)| (name, list.as_array().unwrap()))
}

/// Every control frame reads as its own variant and writes back the same.
#[test]
fn control_frames_round_trip() {
    for (t, frames) in entries(&fixture("control.json")) {
        for frame in frames {
            let message: BoxControlMessage = rt::json::from_ref(frame).unwrap();
            assert!(!matches!(message, BoxControlMessage::Other(_)), "{t}: {frame}");
            let mut expected = frame.clone();
            if frame["t"] == "res" && frame["ok"] == true {
                // An absent result is written as the null the daemon always answers.
                expected.as_object_mut().unwrap().entry("result").or_insert(Value::Null);
            }
            assert_eq!(rt::json::to_value(&message), expected);
        }
    }
}

/// Every channel spec reads as its own variant and writes back the same.
#[test]
fn channel_specs_round_trip() {
    for (kind, specs) in entries(&fixture("channels.json")) {
        for raw in specs {
            let spec: BoxChannelSpec = rt::json::from_ref(raw).unwrap();
            assert!(!matches!(spec, BoxChannelSpec::Other(_)), "{kind}: {raw}");
            assert_eq!(spec.kind_str(), Some(kind.as_str()));
            assert_eq!(rt::json::to_value(&spec), *raw);
        }
    }
}

/// Every core method's params and result round-trip under its wire name.
#[test]
fn methods_round_trip() {
    fn check<M, K: BoxMethodName<M>>(table: &Value) -> &'static str {
        for call in table[K::NAME].as_array().unwrap_or_else(|| panic!("no fixture for {}", K::NAME)) {
            let params: K::Params = rt::json::from_ref(&call["params"]).unwrap();
            assert_eq!(rt::json::to_value(&params), call["params"], "{}", K::NAME);
            let result = K::read_result(call["result"].clone()).unwrap();
            assert_eq!(rt::json::to_value(&result), call["result"], "{}", K::NAME);
        }
        K::NAME
    }
    macro_rules! all {
        ($table:ident, $json:expr, $($method:ident),+) => {{
            let names = vec![$(check::<$table, box_methods::$method>($json)),+];
            assert_eq!(names, $json.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>());
        }};
    }
    let fixture = fixture("methods.json");
    all!(
        BoxHostToBoxMethods, &fixture["hostToBox"], FsStat, FsReaddir, FsRealpath, FsMkdir, FsRename, FsRm, FsChmod, FsSymlink, FsWatch, FsUnwatch, SysInfo, SysPorts, SysStats, ProcList, ProcSignal,
        ProcRelease, ForwardListen, ForwardUnlisten, AgentEnsurePaths, AgentUpdate, AgentShutdown, SshKeys, NetWake
    );
    all!(BoxBoxToHostMethods, &fixture["boxToHost"], TokenGet, GitCredential);
}

/// What another build or a broken peer may send is read as TS reads it, not refused.
#[test]
fn foreign_frames_are_tolerated() {
    let read = |text: &str| rt::json::parse_as::<BoxControlMessage>(text).unwrap();
    assert!(matches!(read(r#"{"t":"relay-status","x":1}"#), BoxControlMessage::Other(_)));
    assert!(matches!(read(r#"{"t":"eof","ch":3,"stream":9}"#), BoxControlMessage::Other(_)));
    let BoxControlMessage::Open { ch: 1, spec } = read(r#"{"t":"open","ch":1,"spec":{"kind":"new-kind","a":1}}"#) else { panic!() };
    assert_eq!((spec.kind(), spec.kind_str()), (None, Some("new-kind")));
    let BoxControlMessage::Res(res) = read(r#"{"t":"res","id":4,"ok":false}"#) else { panic!() };
    assert_eq!(res, BoxResponseMessage::Err { id: 4, error: None });
    let BoxControlMessage::Hello(hello) = read(r#"{"t":"hello","protocol":2,"auth":{"kind":"later"},"sys":{},"procs":null,"capabilities":["ssh-server",1,"x"]}"#) else { panic!() };
    assert_eq!((hello.protocol, hello.auth.kind()), (2, Some("later")));
    assert_eq!(hello.capabilities, Some(vec![BoxAgentCapability::SshServer, BoxAgentCapability::Other("x".into())]));
    assert!(matches!(read(r#"{"t":"hello","protocol":1,"sys":null}"#), BoxControlMessage::Other(_)));
}

/// A field of a box's report that is missing, null or odd costs that field only, never the hello or the answer.
#[test]
fn odd_fields_cost_only_themselves() {
    let hello = r#"{"t":"hello","protocol":1,"auth":{"kind":"bootstrap","token":"t"},"sys":{"os":"darwin","arch":"riscv","libc":"bionic","hostname":null,"home":"/Users/x","cpus":8.5,"memBytes":1e9,"gpus":null},"procs":[{"procId":"p1","running":true},{"procId":"p2","pid":"x","exitCode":0}]}"#;
    let Some(BoxControlMessage::Hello(hello)) = parse_control_message(hello) else { panic!() };
    let sys = BoxSysInfo { os: BoxOs::Darwin, home: "/Users/x".into(), mem_bytes: 1_000_000_000, ..Default::default() };
    let written = rt::json::stringify(&hello.sys);
    assert_eq!(written, r#"{"os":"darwin","arch":"riscv","libc":"bionic","hostname":null,"home":"/Users/x","cpus":8.5,"memBytes":1000000000,"gpus":null}"#, "sent on as it came");
    assert_eq!(BoxSysInfo { origin: rt::Origin::new(), ..hello.sys }, sys);
    let procs = [
        BoxDetachedProcInfo { proc_id: "p1".into(), running: true, ..Default::default() },
        BoxDetachedProcInfo { proc_id: "p2".into(), exit_code: Some(0), ..Default::default() },
    ];
    let read = hello.procs.into_iter().map(|proc| BoxDetachedProcInfo { origin: rt::Origin::new(), ..proc });
    assert_eq!(read.collect::<Vec<_>>(), procs);
    let listed = <box_methods::FsReaddir as BoxMethodName<BoxHostToBoxMethods>>::read_result(serde_json::json!([{ "name": "a", "kind": "socket" }, { "name": "b", "kind": "dir", "size": 1 }])).unwrap();
    assert_eq!(listed.iter().map(|entry| (entry.name.as_str(), entry.kind, entry.size)).collect::<Vec<_>>(), [("a", BoxFsKind::Other, 0), ("b", BoxFsKind::Dir, 1)]);
    let stats = <box_methods::SysStats as BoxMethodName<BoxHostToBoxMethods>>::read_result(serde_json::json!({ "cpuPercent": 1.5, "diskUsedBytes": null })).unwrap();
    assert_eq!(stats, BoxStats { cpu_percent: 1.5, ..Default::default() });
    let stat = |value: Value| <box_methods::FsStat as BoxMethodName<BoxHostToBoxMethods>>::read_result(value).unwrap();
    assert_eq!(stat(Value::Null), None);
    assert_eq!(stat(serde_json::json!({ "path": "/a", "kind": "file" })), Some(BoxFsStat { path: "/a".into(), kind: BoxFsKind::File, ..Default::default() }));
}

/// The constants the Go side checks against its own.
#[test]
fn constants_match_the_shared_fixture() {
    let expected = serde_json::json!({
        "protocolVersion": BOX_PROTOCOL_VERSION,
        "channelWindowBytes": BOX_CHANNEL_WINDOW_BYTES,
        "maxFramePayload": BOX_MAX_FRAME_PAYLOAD,
        "heartbeatMs": BOX_HEARTBEAT_MS,
        "detachBufferBytes": BOX_DETACH_BUFFER_BYTES,
        "windowsPathPrefix": BOX_WINDOWS_PATH_PREFIX,
        "platforms": BOX_AGENT_PLATFORMS,
    });
    assert_eq!(fixture("constants.json"), expected);
}

/// Binary frames encode and decode as the fixture's bytes; the bounds refuse with TS's texts.
#[test]
fn data_frames_match_the_shared_fixture() {
    let hex = |text: &str| (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect::<Vec<u8>>();
    for case in fixture("frames.json").as_array().unwrap() {
        let (channel, stream) = (case["channel"].as_i64().unwrap(), BoxStream::try_from(case["stream"].as_u64().unwrap() as u8).unwrap());
        let (payload, frame) = (hex(case["payloadHex"].as_str().unwrap()), hex(case["frameHex"].as_str().unwrap()));
        assert_eq!(encode_data_frame(channel, stream, &payload).unwrap(), frame);
        assert_eq!(decode_data_frame(&frame).unwrap(), BoxDataFrame { channel, stream, payload: &payload });
    }
    let refused = |error: rt::Error| (error.name().to_owned(), error.message().to_owned());
    let range = |message: &str| ("RangeError".to_owned(), message.to_owned());
    assert_eq!(refused(encode_data_frame(-1, BOX_STREAM_TO_BOX, &[]).unwrap_err()), range("Bad channel id -1"));
    assert_eq!(refused(encode_data_frame(1 << 32, BOX_STREAM_TO_BOX, &[]).unwrap_err()), range("Bad channel id 4294967296"));
    assert!(encode_data_frame(2, BOX_STREAM_TO_BOX, &vec![0; BOX_MAX_FRAME_PAYLOAD]).is_ok());
    assert_eq!(refused(encode_data_frame(2, BOX_STREAM_TO_BOX, &vec![0; BOX_MAX_FRAME_PAYLOAD + 1]).unwrap_err()), range("Frame payload of 262145 bytes exceeds 262144"));
    assert_eq!(refused(decode_data_frame(&[0, 0, 0, 2]).unwrap_err()), range("Data frame shorter than its header"));
    assert_eq!(refused(decode_data_frame(&[0, 0, 0, 2, 3]).unwrap_err()), range("Bad stream 3"));
}

/// Host paths map to a Windows box's prefix and back; POSIX boxes use them unchanged.
#[test]
fn paths_map_both_ways() {
    let (posix, windows) = (box_path_map_for(BoxOs::Linux), box_path_map_for(BoxOs::Win32));
    assert_eq!(box_path_map_for(BoxOs::Darwin), BoxPathMap::Identity);
    assert_eq!(host_to_box_path(&posix, "/var//x/").unwrap(), "/var//x/");
    assert_eq!(host_to_box_path(&windows, "/var//lib/x/").unwrap(), r"C:\orq\var\lib\x");
    assert_eq!(host_to_box_path(&windows, "/").unwrap(), r"C:\orq");
    for map in [&posix, &windows] {
        assert_eq!(host_to_box_path(map, "var/x").unwrap_err().message(), "Not an absolute host path: var/x");
    }
    assert_eq!(box_to_host_path(&posix, "/a").as_deref(), Some("/a"));
    assert_eq!(box_to_host_path(&posix, "a"), None);
    for (path, expected) in [(r"C:\orq\var\lib\x", Some("/var/lib/x")), (r"c:/ORQ/Var\\x\", Some("/Var/x")), (r"c:\orq", Some("/")), (r"C:\orq\", Some("/")), (r"C:\orquester\x", None), (r"D:\orq\x", None)] {
        assert_eq!(box_to_host_path(&windows, path).as_deref(), expected, "{path}");
    }
    assert_eq!(box_to_host_path(&BoxPathMap::WindowsPrefix { prefix: r"D:\b\/".into() }, r"d:\B\x").as_deref(), Some("/x"));
}

/// Every platform an `orq-agent` build exists for is one the helper names.
#[test]
fn agent_platforms() {
    assert_eq!(box_agent_platform(BoxOs::Linux, BoxArch::Arm64, Some(BoxLibc::Musl)), "linux-arm64-musl");
    assert_eq!(box_agent_platform(BoxOs::Linux, BoxArch::X64, Some(BoxLibc::Glibc)), "linux-x64");
    assert_eq!(box_agent_platform(BoxOs::Linux, BoxArch::X64, None), "linux-x64");
    assert_eq!(box_agent_platform(BoxOs::Win32, BoxArch::X64, Some(BoxLibc::Musl)), "win32-x64");
}

/// A NIC list is read leniently: malformed entries go, an address without its prefix reads as none.
#[test]
fn nics_are_read_leniently() {
    let read = |value: Value| parse_box_nics(&value).map(|nics| rt::json::to_value(&nics));
    assert_eq!(read(serde_json::json!({ "0": {} })), None);
    let mac = "aa:bb:cc:dd:ee:ff";
    assert_eq!(
        read(serde_json::json!([
            null, 1, [], {}, { "mac": "aa:bb:cc:dd:ee" }, { "mac": "aa-bb-cc-dd-ee-ff" },
            { "name": "é".repeat(70), "mac": "AA:BB:CC:DD:EE:FF", "ipv4": "192.168.1.9", "prefixLength": 24, "broadcast": "192.168.1.255", "wired": true, "wolEnabled": false },
            { "mac": mac, "ipv4": "192.168.1.9", "prefixLength": 33, "broadcast": "192.168.1.255", "wired": 1, "wolEnabled": "yes" },
            { "mac": mac, "ipv4": "192.168.1.256", "prefixLength": 24, "broadcast": "192.168.1.255" },
            { "mac": mac, "ipv4": "10.0.0.1", "prefixLength": 8, "broadcast": "10.255.255" },
            { "mac": mac, "ipv4": "10.0.0.1", "prefixLength": 8.5 }
        ])),
        Some(serde_json::json!([
            { "name": "é".repeat(64), "mac": mac, "ipv4": "192.168.1.9", "prefixLength": 24, "broadcast": "192.168.1.255", "wired": true, "wolEnabled": false },
            { "name": "", "mac": mac, "ipv4": null, "prefixLength": null, "broadcast": null, "wired": false, "wolEnabled": null },
            { "name": "", "mac": mac, "ipv4": null, "prefixLength": null, "broadcast": null, "wired": false, "wolEnabled": null },
            { "name": "", "mac": mac, "ipv4": "10.0.0.1", "prefixLength": 8, "broadcast": null, "wired": false, "wolEnabled": null },
            { "name": "", "mac": mac, "ipv4": null, "prefixLength": null, "broadcast": null, "wired": false, "wolEnabled": null }
        ]))
    );
}

/// Only text that is not JSON, no object, or has no string `t` is refused.
#[test]
fn control_messages_parse() {
    for text in ["", "{", "null", "1", "\"ping\"", "[]", "{}", r#"{"t":1}"#, r#"{"t":null,"id":1}"#] {
        assert_eq!(parse_control_message(text), None, "{text}");
    }
    assert_eq!(parse_control_message(r#"{"t":"ping","id":7}"#), Some(BoxControlMessage::Ping { id: 7 }));
    assert!(matches!(parse_control_message(r#"{"t":"later","ch":3}"#), Some(BoxControlMessage::Other(_))));
    assert!(matches!(parse_control_message(r#"{"t":"ping"}"#), Some(BoxControlMessage::Other(_))));
    let resize = r#"{"t":"resize","ch":3,"cols":9,"rows":3,"pixelWidth":90}"#;
    assert_eq!(rt::json::stringify(&parse_control_message(resize).unwrap()), resize, "a relayed frame loses no field");
    for (_, frames) in entries(&fixture("control.json")) {
        for frame in frames {
            assert_eq!(parse_control_message(&rt::json::stringify(frame)), Some(rt::json::from_ref(frame).unwrap()));
        }
    }
}
