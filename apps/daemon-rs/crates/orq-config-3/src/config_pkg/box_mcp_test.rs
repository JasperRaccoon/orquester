//! Not a port: `box-mcp.ts` has no test of its own.
use super::*;
use serde_json::json;

fn switched(settings: Value, run_in_box: bool) -> String {
    json::stringify(&with_run_in_box(&settings, "claude", "db", run_in_box))
}

#[test]
fn an_unreadable_entry_runs_on_the_host() {
    let settings = json!({ "agents": { "claude": { "b": { "runInBox": true }, "a": { "runInBox": true }, "off": { "runInBox": false }, "odd": { "runInBox": "yes" }, "text": 1 } } });
    assert_eq!(run_in_box_server_names(&settings, "claude").into_iter().collect::<Vec<_>>(), ["b", "a"]);
    assert!(run_in_box_server_names(&settings, "codex").is_empty());
    assert!(run_in_box_server_names(&json!({ "agents": [] }), "claude").is_empty());
}

#[test]
fn a_switch_keeps_every_other_key_in_place() {
    assert_eq!(switched(Value::Null, true), r#"{"version":1,"agents":{"claude":{"db":{"runInBox":true}}}}"#);
    let settings = json!({
        "version": 3,
        "agents": { "codex": { "db": { "runInBox": true } }, "claude": { "x": 7, "db": { "runInBox": true, "note": "n" }, "y": {} } },
        "future": [1]
    });
    assert_eq!(
        switched(settings, false),
        r#"{"version":1,"agents":{"codex":{"db":{"runInBox":true}},"claude":{"x":7,"db":{"runInBox":false,"note":"n"},"y":{}}},"future":[1]}"#
    );
    // A file with no version of its own gains it last.
    assert_eq!(switched(json!({ "future": 1 }), true), r#"{"future":1,"version":1,"agents":{"claude":{"db":{"runInBox":true}}}}"#);
}
