//! What `query()` makes of its options, against the SDK.
use crate::golden_test::{golden, list, problem};
use crate::query_test::{Callbacks, real};
use crate::testing::FakeCli;
use crate::*;
use rt::json::{self, Value};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// Answers every callback with `{}`.
struct Quiet;
impl Callbacks for Quiet {
    fn call(&self, _: &str, _: Vec<Value>, _: rt::abort::AbortSignal) -> rt::LocalBoxFuture<'static, rt::Result<Value>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn connect(&self, _: &str, _: Rc<dyn mcp_sdk::shared::transport::Transport>) -> rt::LocalBoxFuture<'static, rt::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[rt::test(paused)]
async fn the_command_line_the_environment_and_the_first_lines() {
    let warnings: Rc<RefCell<Vec<String>>> = Rc::default();
    let heard = warnings.clone();
    rt::process::on_warning(move |w| heard.borrow_mut().push(format!("{} [{}]: {}", w.name(), w.code().unwrap_or("undefined"), w.message())));
    for name in rt::env::all().keys() {
        rt::env::delete(name);
    }
    for (name, value) in [("HOME", "/home/x"), ("NODE_OPTIONS", "--foo"), ("Z", "")] {
        rt::env::set(name, value);
    }
    let mut wrong = vec![];
    for case in list(&golden("options")["cases"]) {
        let cli: Rc<RefCell<Option<Rc<FakeCli>>>> = Rc::default();
        let started = cli.clone();
        let mut options = real(&case["options"], Rc::new(Quiet));
        options.spawn_claude_code_process = Some(FakeCli::spawner(move |cli| *started.borrow_mut() = Some(cli.clone()), |_, _| {}));
        let prompt = case.get("prompt").and_then(Value::as_str).map_or_else(Prompt::never, Prompt::from);
        let mut got = match query(QueryParams { prompt, options }) {
            Err(e) => problem(&e),
            Ok(q) => {
                q.close();
                let cli = cli.take().unwrap();
                let lines: Vec<Value> = cli.frames().into_iter().map(|mut frame| {
                    json::delete(frame.as_object_mut().unwrap(), "request_id");
                    frame
                }).collect();
                let mut got = json!({ "command": cli.options.command, "args": cli.options.args, "env": cli.options.env, "lines": lines });
                if let Some(cwd) = &cli.options.cwd {
                    got["cwd"] = cwd.as_str().into();
                }
                got
            }
        };
        if !warnings.borrow().is_empty() {
            got["warnings"] = json!(warnings.take());
        }
        // The order of the keys counts on the wire.
        let text = |of: &Value| json::stringify(&of["lines"]);
        if got != case["got"] || text(&got) != text(&case["got"]) {
            wrong.push(format!("{}\n  got  {}\n  want {}", case["options"], got, case["got"]));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn options_are_the_objects_of_the_typescript() {
    for given in list(&golden("options")["cases"]).iter().map(|c| &c["options"]) {
        let mut plain = given.clone();
        for callback in ["canUseTool", "onUserDialog", "onElicitation", "hooks", "stderr"] {
            plain.as_object_mut().unwrap().shift_remove(callback);
        }
        let options: Options = json::from_ref(&plain).unwrap();
        assert_eq!(json::to_value(&options), plain);
    }
}

#[rt::test(paused)]
async fn without_a_path_it_is_the_packages_own_program() {
    let cli = crate::testing::launched(Options::default()).unwrap();
    assert!(cli.options.command.contains("/claude-agent-sdk-") && cli.options.command.ends_with("/claude"), "{}", cli.options.command);
}
