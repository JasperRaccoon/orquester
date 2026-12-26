//! The generated types against the recorded app-server frames: what is read is written back, key for key.
use crate::agent_host::adapters::codex::generated::protocol::v2::*;
use crate::agent_host::adapters::codex::generated::protocol::{InitializeParams, RequestId, ServerRequest};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const CAPTURES: [&str; 16] = [
    "01-initialize-thread-start-text-turn",
    "02-command-approval-accept",
    "03-command-approval-decline-cancel-session",
    "04-file-change-approval",
    "05-tool-request-user-input",
    "06-interrupt-with-pending-approval",
    "07-thread-resume-new-process",
    "08-compaction",
    "09-plan-mode-and-per-turn-overrides",
    "10-probe-no-turn",
    "11-turn-diff-workspace-write",
    "12-rollback-and-revert",
    "13-error-envelopes",
    "14-sigterm-mid-turn",
    "15-mcp-elicitation-approval",
    "16-mcp-app-live",
];

/// Keys of the CLI that recorded 16-mcp-app-live, which is newer than the bindings.
const NEWER: [&str; 1] = ["mcpAppUi"];

fn frames() -> Vec<Value> {
    let read = |name: &&str| rt::testing::fixture(&format!("codex/{name}.ndjson"));
    let text: String = CAPTURES.iter().map(read).collect();
    text.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()["frame"].take()).filter(|f| f.is_object()).collect()
}

/// Everything in `was` is in `now`; what `now` adds is a `null`, or the default of a key an older CLI leaves out.
fn kept(was: &Value, now: &Value, at: &str) {
    match (was, now) {
        (Value::Object(was), Value::Object(now)) => {
            for (key, value) in was.iter().filter(|(key, _)| !NEWER.contains(&key.as_str())) {
                kept(value, now.get(key).unwrap_or_else(|| panic!("{at}.{key} is lost")), &format!("{at}.{key}"));
            }
        }
        (Value::Array(was), Value::Array(now)) if was.len() == now.len() => {
            was.iter().zip(now).enumerate().for_each(|(i, (was, now))| kept(was, now, &format!("{at}[{i}]")));
        }
        (Value::Number(was), Value::Number(now)) => assert_eq!(was.as_f64(), now.as_f64(), "{at}"),
        _ => assert_eq!(was, now, "{at}"),
    }
}

fn read<T: DeserializeOwned + Serialize>(value: &Value, at: &str) -> T {
    let read: T = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{at}: {e}: {value}"));
    kept(value, &serde_json::to_value(&read).unwrap(), at);
    read
}

/// Recorded requests, items, turns and threads read as a known member and come back whole.
#[test]
fn recorded_frames_survive_the_types() {
    let (mut items, mut requests, mut turns) = (0, 0, 0);
    for frame in frames() {
        let Some(method) = frame["method"].as_str() else { continue };
        let params = &frame["params"];
        if params["cwd"].is_number() {
            continue; // 13-error-envelopes sends one the server refuses
        }
        match method {
            "item/started" | "item/completed" => {
                let item: ThreadItem = read(&params["item"], method);
                assert!(!matches!(item, ThreadItem::Unrecognized(_)), "{params}");
                items += 1;
            }
            "turn/started" | "turn/completed" => {
                let turn: Turn = read(&params["turn"], method);
                assert!(!matches!(turn.status, TurnStatus::Unrecognized(_)));
                turns += 1;
            }
            "thread/started" => drop(read::<Thread>(&params["thread"], method)),
            "thread/start" => drop(read::<ThreadStartParams>(params, method)),
            "turn/start" => drop(read::<TurnStartParams>(params, method)),
            "thread/resume" => drop(read::<ThreadResumeParams>(params, method)),
            "initialize" => drop(read::<InitializeParams>(params, method)),
            "account/rateLimits/updated" => drop(read::<RateLimitSnapshot>(&params["rateLimits"], method)),
            "hook/started" | "hook/completed" => drop(read::<HookRunSummary>(&params["run"], method)),
            "mcpServer/startupStatus/updated" => drop(read::<McpServerStatusUpdatedNotification>(params, method)),
            _ if frame.get("id").is_some() && (method.contains("/request")) => {
                let request: ServerRequest = read(&frame, method);
                assert!(!matches!(request, ServerRequest::Unrecognized(_)), "{frame}");
                if let ServerRequest::McpServerElicitationRequest { params, .. } = request {
                    assert!(!matches!(params.mode, McpServerElicitationRequestParamsMode::Unrecognized(_)));
                }
                requests += 1;
            }
            _ => {}
        }
    }
    assert!(items > 100 && turns > 50 && requests > 15, "{items} {turns} {requests}");
}

/// What a newer CLI adds is kept where TS passes it on, and never fails the frame around it.
#[test]
fn what_this_build_does_not_know() {
    let unknown = json!({ "type": "somethingNew", "id": "i", "deep": [1] });
    assert_eq!(read::<ThreadItem>(&unknown, "item"), ThreadItem::Unrecognized(unknown));
    assert_eq!(read::<TurnStatus>(&json!("later"), "status"), TurnStatus::Unrecognized("later".into()));
    read::<CodexErrorInfo>(&json!({ "newFailure": { "httpStatusCode": 418 } }), "error");
    read::<CodexErrorInfo>(&json!({ "responseTooManyFailedAttempts": { "httpStatusCode": 429 } }), "error");
    read::<FileUpdateChange>(&json!({ "path": "a", "kind": { "type": "add", "mode": 1 }, "diff": "", "hunks": 2 }), "change");
    read::<McpServerElicitationRequestParams>(&json!({ "threadId": "t", "turnId": null, "serverName": "s", "mode": "later", "x": 1 }), "elicitation");
    assert_eq!(serde_json::from_value::<Turn>(json!({ "id": "t" })).unwrap(), Turn { id: "t".into(), ..Default::default() });
}

/// `x?: T | null` tells an absent key from `null`; unset ones are not written.
#[test]
fn optional_keys() {
    assert_eq!(serde_json::to_value(ThreadStartParams::default()).unwrap(), json!({}));
    let params = ThreadStartParams { cwd: Some(Some("/x".into())), model: Some(None), ..Default::default() };
    assert_eq!(serde_json::to_string(&params).unwrap(), r#"{"model":null,"cwd":"/x"}"#);
    assert_eq!(read::<ThreadStartParams>(&json!({ "model": null, "cwd": "/x" }), "params"), params);
    assert_eq!([RequestId::from(3).to_string(), RequestId::from("a").to_string()], ["3", "a"]);
}

/// Elicitation field schemas are told apart by shape, in the order TS lists them.
#[test]
fn elicitation_schemas() {
    let field = |schema: Value| read::<McpElicitationPrimitiveSchema>(&schema, "schema");
    use McpElicitationPrimitiveSchema as S;
    assert!(matches!(field(json!({ "type": "string", "format": "email" })), S::String(_)));
    assert!(matches!(field(json!({ "type": "integer", "minimum": 1.5 })), S::Number(_)));
    assert!(matches!(field(json!({ "type": "boolean", "default": true })), S::Boolean(_)));
    let one = json!({ "type": "string", "oneOf": [{ "const": "a", "title": "A" }] });
    assert!(matches!(field(one), S::Enum(McpElicitationEnumSchema::SingleSelectEnum(McpElicitationSingleSelectEnumSchema::TitledSingleSelectEnum(_)))));
    let many = json!({ "type": "array", "items": { "type": "string", "enum": ["a"] } });
    assert!(matches!(field(many), S::Enum(McpElicitationEnumSchema::MultiSelectEnum(McpElicitationMultiSelectEnumSchema::UntitledMultiSelectEnum(_)))));
    assert!(matches!(field(json!({ "type": "string", "enum": ["a"], "enumNames": ["A"] })), S::Enum(McpElicitationEnumSchema::LegacyTitledEnum(_))));
    assert!(matches!(field(json!({ "type": "object", "x": 1 })), S::Unrecognized(_)));
}
