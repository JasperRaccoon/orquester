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
