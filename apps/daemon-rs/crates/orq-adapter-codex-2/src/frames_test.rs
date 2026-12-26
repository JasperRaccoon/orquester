//! The method catalogue and its types against the recorded app-server frames.
use crate::agent_host::adapters::codex::generated::meta::*;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

/// Keys of the CLI that recorded 16-mcp-app-live, which is newer than the bindings.
const NEWER: [&str; 2] = ["mcpAppUi", "disabledPluginIds"];

/// Everything in `was` is in `now`; what `now` adds is a `null`, or the default of a key an older CLI leaves out.
/// A `null` where TS declares `x?: T` reads as an absent key.
fn kept(was: &Value, now: &Value, at: &str) {
    match (was, now) {
        (Value::Object(was), Value::Object(now)) => {
            for (key, value) in was.iter().filter(|(key, value)| !NEWER.contains(&key.as_str()) && (!value.is_null() || now.contains_key(*key))) {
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

fn read<T: DeserializeOwned + Serialize>(value: &Value, at: &str) {
    let read: T = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{at}: {e}: {value}"));
    kept(value, &serde_json::to_value(&read).unwrap(), at);
}

/// `read` for the listed methods of one direction: (method, params, result).
macro_rules! readers {
    ($mod:ident, $of:ident: $($name:ident)+) => {
        |method: &str, params: Option<&Value>| -> bool {
            $(if method == <$mod::$name as $of>::METHOD.as_str() {
                read::<<$mod::$name as $of>::Params>(params.unwrap_or(&Value::Null), method);
                return true;
            })+
            false
        }
    };
}

/// Every recorded request, answer and notification reads as the type the catalogue gives its method, and comes back whole.
#[test]
fn recorded_frames_survive_the_catalogue() {
    let notification = readers!(server_notification, ServerNotificationOf: Error ConfigWarning RemoteControlStatusChanged ThreadStarted
        McpServerStartupStatusUpdated ThreadSettingsUpdated ThreadStatusChanged TurnStarted HookStarted HookCompleted ItemStarted
        ItemCompleted ItemAgentMessageDelta ThreadTokenUsageUpdated AccountRateLimitsUpdated TurnCompleted ServerRequestResolved
        ItemPlanDelta ThreadGoalCleared TurnDiffUpdated DeprecationNotice ThreadReverted Warning AccountUpdated);
    let asked = readers!(server_request, ServerRequestOf: ItemCommandExecutionRequestApproval ItemFileChangeRequestApproval
        ItemToolRequestUserInput McpServerElicitationRequest);
    let request = readers!(client_request, ClientRequestOf: Initialize ThreadStart TurnStart TurnInterrupt ThreadResume ThreadTurnsList
        ThreadCompactStart AccountRead ModelList SkillsList AccountRateLimitsRead AccountUsageRead ConfigRead ConfigRequirementsRead
        GetAuthStatus ExperimentalFeatureList PermissionProfileList CollaborationModeList ThreadList McpServerStatusList
        ThreadRollback ThreadRevert McpServerResourceRead McpServerToolCall ThreadRead);
    macro_rules! result {
        ($method:expr, $value:expr, $($name:ident)+) => {
            match $method { $(m if m == client_request::$name::METHOD.as_str() => read::<ClientRequestResultsByMethod<client_request::$name>>($value, m),)+ m => panic!("{m}: no reader") }
        };
    }
    let mut seen = BTreeSet::new();
    let mut answers = 0;
    let files = std::fs::read_dir(rt::testing::fixture_path("codex")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    for file in files.filter(|f| f.ends_with(".ndjson")) {
        let mut sent: HashMap<i64, String> = HashMap::new();
        for line in rt::testing::fixture(&format!("codex/{file}")).lines() {
            let frame = serde_json::from_str::<Value>(line).unwrap()["frame"].take();
            let (id, params) = (frame.get("id"), frame.get("params"));
            match frame["method"].as_str() {
                Some("initialized") => assert_eq!(CLIENT_NOTIFICATION_METHODS, ["initialized"]),
                Some("thread/definitelyNotAMethod") => {}
                Some(method) if id.is_none() => {
                    assert!(SERVER_NOTIFICATION_METHODS.contains(&method) && notification(method, params), "{method}");
                    seen.insert(method.to_string());
                }
                Some(method) if SERVER_REQUEST_METHODS.contains(&method) => {
                    assert!(asked(method, params), "{method}");
                    seen.insert(method.to_string());
                }
                Some(method) => {
                    assert!(CLIENT_REQUEST_METHODS.contains(&method), "{method}");
                    // 13-error-envelopes sends params the server refuses, and the probe a `cwd` that hooks/list does not have.
                    assert!(file.starts_with("13-") || method == "hooks/list" || request(method, params), "{method}");
                    sent.insert(id.unwrap().as_i64().unwrap(), method.to_string());
                }
                None => {
                    let Some(method) = id.and_then(Value::as_i64).filter(|_| frame.get("result").is_some()).and_then(|id| sent.remove(&id)) else { continue };
                    result!(method.as_str(), &frame["result"], Initialize ThreadStart TurnStart TurnInterrupt ThreadResume ThreadTurnsList
                        ThreadCompactStart AccountRead ModelList SkillsList AccountRateLimitsRead AccountUsageRead ConfigRead
                        ConfigRequirementsRead GetAuthStatus HooksList ExperimentalFeatureList PermissionProfileList CollaborationModeList
                        ThreadList McpServerStatusList ThreadRollback ThreadRevert McpServerResourceRead McpServerToolCall ThreadRead);
                    answers += 1;
                }
            }
        }
    }
    assert!(seen.len() > 25 && answers > 50, "{seen:?} {answers}");
}

/// The tables, the enums and the method types name the same methods in the same order.
#[test]
fn the_catalogue_agrees_with_itself() {
    let keys = |table: &[(&'static str, &'static str)]| table.iter().map(|(method, _)| *method).collect::<Vec<_>>();
    assert_eq!(ClientRequestMethod::ALL.iter().map(|m| m.as_str()).collect::<Vec<_>>(), CLIENT_REQUEST_METHODS);
    assert_eq!(ServerRequestMethod::ALL.iter().map(|m| m.as_str()).collect::<Vec<_>>(), SERVER_REQUEST_METHODS);
    assert_eq!(ServerNotificationMethod::ALL.iter().map(|m| m.as_str()).collect::<Vec<_>>(), SERVER_NOTIFICATION_METHODS);
    assert_eq!(CLIENT_REQUEST_PARAM_TYPES.iter().map(|(method, _)| *method).collect::<Vec<_>>(), CLIENT_REQUEST_METHODS);
    assert_eq!(keys(CLIENT_REQUEST_RESULT_TYPES), CLIENT_REQUEST_METHODS);
    assert_eq!([keys(SERVER_REQUEST_PARAM_TYPES), keys(SERVER_REQUEST_RESULT_TYPES)], [SERVER_REQUEST_METHODS, SERVER_REQUEST_METHODS]);
    assert_eq!(keys(SERVER_NOTIFICATION_PARAM_TYPES), SERVER_NOTIFICATION_METHODS);
    assert!(EXPERIMENTAL_ONLY_CLIENT_REQUEST_METHODS.iter().all(|m| CLIENT_REQUEST_METHODS.contains(m)));
    assert_eq!(ServerNotificationMethod::from("thread/later"), ServerNotificationMethod::Unrecognized("thread/later".into()));
    // A method without params is told apart by what its params serialise as.
    assert_eq!(serde_json::to_value(ClientRequestParamsByMethod::<client_request::AccountLogout>::default()).unwrap(), Value::Null);
    assert_eq!(serde_json::to_value(ClientRequestParamsByMethod::<client_request::ServerDiagnostics>::default()).unwrap(), json!({}));
}

/// An MCP app is given a server's resources and tools as the CLI sent them: no key and no odd item is lost.
#[test]
fn what_an_mcp_app_reads_is_passed_on_whole() {
    let read = json!({ "contents": [
        { "uri": "ui://a", "mimeType": "text/html", "text": "<p>", "_meta": { "ui": {} }, "size": 3 },
        { "uri": "ui://b", "blob": "AA==", "annotations": { "priority": 1 } },
        { "uri": "ui://c" },
    ], "originCallId": null });
    let typed: ClientRequestResultsByMethod<client_request::McpServerResourceRead> = serde_json::from_value(read.clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), read);
    let tool = json!({ "name": "t", "inputSchema": {}, "execution": { "taskSupport": "optional" } });
    let typed: crate::agent_host::adapters::codex::generated::protocol::Tool = serde_json::from_value(tool.clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), tool);
}

/// TS only casts an answer: a missing or odd member costs that member, never the models, the skills or the account beside it.
#[test]
fn an_odd_member_costs_only_itself() {
    fn answer<M: ClientRequestOf>(_: M, value: Value) -> M::Result {
        serde_json::from_value(value).unwrap()
    }
    let models = answer(client_request::ModelList, json!({ "nextCursor": 5, "data": [
        { "model": "a", "displayName": null, "supportedReasoningEfforts": [{ "reasoningEffort": "high", "description": 1 }], "isDefault": true },
        { "model": "b", "serviceTiers": null },
    ] }));
    assert_eq!(models.data.iter().map(|m| (m.model.as_str(), m.is_default)).collect::<Vec<_>>(), [("a", true), ("b", false)]);
    assert_eq!((models.data[0].supported_reasoning_efforts[0].reasoning_effort.as_str(), models.next_cursor), ("high", None));
    let skills = answer(client_request::SkillsList, json!({ "data": [{ "cwd": "/x", "errors": null, "skills": [
        { "name": "s", "description": null, "path": "/x/s", "scope": 3, "enabled": true, "interface": "odd" },
    ] }] }));
    let skill = &skills.data[0].skills[0];
    assert_eq!((skill.name.as_str(), skill.path.as_str(), skill.enabled, skill.interface.is_none()), ("s", "/x/s", true, true));
    let account = answer(client_request::AccountRead, json!({ "account": { "type": "apiKey", "later": 1 }, "requiresOpenaiAuth": null }));
    assert!(account.account.is_some() && !account.requires_openai_auth);
    let limits = answer(client_request::AccountRateLimitsRead, json!({
        "rateLimits": { "primary": { "usedPercent": 12.5, "resetsAt": 1.0 }, "secondary": "odd" }, "rateLimitsByLimitId": [], "accountId": "a",
    }));
    assert_eq!(limits.rate_limits.primary.map(|w| (w.used_percent, w.resets_at)), Some((12.5, Some(1))));
    assert_eq!((limits.rate_limits.secondary, limits.account_id), (None, Some("a".into())));
    assert_eq!(answer(client_request::Initialize, json!({ "userAgent": "codex/1", "platformOs": null })).user_agent, "codex/1");
}
