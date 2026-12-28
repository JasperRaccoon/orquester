//! No TypeScript counterpart: there the catalog is only types. The recorded frames read as the types name them.
use super::schema::*;
use super::xai::XaiSessionUpdate;
use rt::testing::fixture_path;
use serde_json::{Value, json};

/// every recorded session frame reads into a known variant, and what is handed on is kept as it came
#[test]
fn recorded_frames_read_into_known_variants() {
    let (mut acp, mut xai) = (0, 0);
    for file in rt::fs::sync::readdir(&fixture_path("grok")).unwrap() {
        if !file.ends_with(".ndjson") {
            continue;
        }
        for line in rt::testing::fixture(&format!("grok/{file}")).lines() {
            let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
            let frame = ["frame", "message", "msg", "raw"].iter().find_map(|key| row.get(key)).unwrap_or(&row);
            let (Some(method), Some(params)) = (frame["method"].as_str(), frame.get("params")) else { continue };
            if method == "session/update" {
                let read: SessionNotification = serde_json::from_value(params.clone()).unwrap();
                assert!(!matches!(read.update, SessionUpdate::Unrecognized(_)), "{file}: {line}");
                assert_eq!(read.update.session_update(), params["update"]["sessionUpdate"]);
                if let SessionUpdate::ToolCall(call) | SessionUpdate::ToolCallUpdate(call) = &read.update {
                    assert_eq!(call.content.as_ref(), params["update"].get("content"));
                    assert_eq!(call.meta.as_ref(), params["update"].get("_meta"));
                }
                acp += 1;
            } else if method.ends_with("x.ai/session_notification") {
                let update: XaiSessionUpdate = serde_json::from_value(params["update"].clone()).unwrap();
                assert!(!matches!(update, XaiSessionUpdate::Unrecognized(_)), "{file}: {line}");
                xai += 1;
            }
        }
    }
    assert!(acp > 100 && xai > 100, "{acp} {xai}");
}

/// a field of the wrong shape is its default, an unknown variant is the object as it came, and `null` is not absent
#[test]
fn odd_frames_are_tolerated() {
    let update = |body: Value| serde_json::from_value::<SessionUpdate>(body).unwrap();
    let odd = json!({ "sessionUpdate": "brand_new", "a": 1 });
    assert_eq!(update(odd.clone()), SessionUpdate::Unrecognized(odd));
    let SessionUpdate::ToolCallUpdate(call) = update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": 7, "status": "later", "title": null, "rawInput": null })) else {
        panic!("a tool_call_update");
    };
    assert_eq!((call.tool_call_id.as_str(), call.status, call.title, call.raw_input, call.kind), ("", Some(Some(ToolCallStatus::Other("later".into()))), Some(None), Some(Value::Null), None));
    let server: McpServer = serde_json::from_value(json!({ "name": "a", "command": "b", "args": [], "env": [] })).unwrap();
    assert!(matches!(&server, McpServer::Stdio(stdio) if stdio.command == "b"));
    let http = McpServer::Http(McpServerHttp { name: "a".into(), url: "u".into(), ..Default::default() });
    assert_eq!(serde_json::to_value(http).unwrap(), json!({ "type": "http", "name": "a", "url": "u", "headers": [] }));
    let resource: EmbeddedResourceResource = serde_json::from_value(json!({ "uri": "u", "blob": "b" })).unwrap();
    assert!(matches!(resource, EmbeddedResourceResource::Blob(_)));
}

/// an odd entry of an optional list costs only itself
#[test]
fn an_odd_entry_of_an_optional_list_costs_only_itself() {
    let methods = |list: Value| serde_json::from_value::<InitializeResponse>(json!({ "protocolVersion": 1, "authMethods": list })).unwrap().auth_methods;
    let kept = methods(json!(["odd", { "id": "cached_token", "name": 7 }])).unwrap();
    assert!(matches!(kept.as_slice(), [AuthMethod::Agent(method)] if method.id == "cached_token"));
    assert_eq!(methods(json!([])), Some(Vec::new()));
    assert_eq!(methods(json!("none")), None);
}

/// a capability announced as `true` is there, as one announced as an object
#[test]
fn a_capability_may_be_true() {
    let session = json!({ "resume": true, "close": {}, "fork": false, "list": null });
    let read: SessionCapabilities = serde_json::from_value(session).unwrap();
    assert_eq!((read.resume, read.close, read.fork, read.list), (Some(Some(Default::default())), Some(Some(Default::default())), None, Some(None)));
}
