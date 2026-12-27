//! CLIs that are really started: `tests/oracle/spawn.mjs`'s, and what one leaves behind.
use crate::golden_test::{golden, list, problem};
use crate::*;
use rt::json::{self, Value};
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::rc::Rc;

const CLI: &str = "#!/bin/sh\neval \"$SCRIPT\"\n";
fn write_cli(dir: &Path) {
    std::fs::write(dir.join("cli"), CLI).unwrap();
    std::fs::set_permissions(dir.join("cli"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("plain"), "text").unwrap();
    std::fs::create_dir(dir.join("folder")).unwrap();
}
fn error(e: &rt::Error) -> Value {
    let mut error = problem(e)["error"].take();
    if let Some(code) = e.code() {
        error["code"] = code.into();
    }
    error
}

async fn run(dir: &Path, case: &Value) -> Value {
    let text = |key: &str| json::get_str(case, &[key]);
    let place = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let controller = rt::abort::AbortController::new();
    let stderr: Rc<RefCell<String>> = Rc::default();
    let heard = stderr.clone();
    let options = Options {
        abort_controller: Some(controller.clone()),
        path_to_claude_code_executable: text("path").map(place),
        env: Some([("PATH", "/usr/bin:/bin"), ("SCRIPT", text("script").unwrap_or_default())].map(|(k, v)| (k.into(), v.into())).into_iter().collect()),
        executable: text("executable").map(String::from),
        cwd: text("cwd").map(place),
        stderr: Some(Rc::new(move |text| heard.borrow_mut().push_str(text))),
        ..Options::default()
    };
    let prompt = match case.get("prompt") {
        Some(Value::String(text)) => Prompt::from(text.as_str()),
        Some(message) => Prompt::stream(futures::stream::iter([message.clone().into()])),
        None => Prompt::never(),
    };
    let mut messages = vec![];
    let q = match query(QueryParams { prompt, options }) {
        Ok(q) => q,
        Err(e) => return json!({ "messages": [], "stderr": "", "thrown": error(&e) }),
    };
    let end = loop {
        match q.next().await {
            Ok(Some(message)) => {
                if message.type_() == "up" {
                    if text("then") == Some("close") { q.close() } else { controller.abort() }
                }
                messages.push(message);
            }
            Ok(None) => break "done".into(),
            Err(e) => break error(&e),
        }
    };
    if case.get("then").is_some() {
        rt::time::sleep(2500).await;
    }
    let stderr = stderr.borrow().clone();
    json!({ "messages": messages, "stderr": stderr, "end": end })
}

#[rt::test]
async fn processes_start_speak_and_end_as_the_sdks_do() {
    let dir = temp_dir("claude-sdk-spawn");
    let dir = std::fs::canonicalize(&dir).unwrap();
    write_cli(&dir);
    let vectors = golden("spawn");
    let cases = list(&vectors["cases"]);
    let played = futures::future::join_all(cases.iter().map(|case| run(&dir, case))).await;
    for (case, got) in cases.iter().zip(played) {
        // An aborted CLI's end has one of two texts, by whether its exit or the end of its output is seen first: a race of the SDK too (measured).
        let one = |text: String| text.replace("Operation aborted", "Claude Code process aborted by user");
        let got = json::parse(&one(json::stringify(&got)).replace(&*dir.to_string_lossy(), "$DIR")).unwrap();
        assert_eq!(got, json::parse(&one(json::stringify(&case["got"]))).unwrap(), "{} {}", case["path"], case["script"]);
    }
}

/// The CLIs of a process that exits are told to end. The process is this test again, run by itself.
#[rt::test]
async fn no_cli_outlives_the_process() {
    const HERE: &str = "CLAUDE_SDK_TEST_EXIT_IN";
    if let Ok(dir) = std::env::var(HERE) {
        let script = format!("exec 3> {dir}/end; trap 'echo ended >&3; exit' TERM; echo '{{\"type\":\"up\"}}'; while :; do sleep 0.02; done");
        let options = Options {
            path_to_claude_code_executable: Some(format!("{dir}/cli")),
            env: Some([("PATH", "/usr/bin:/bin"), ("SCRIPT", &script)].map(|(k, v)| (k.into(), v.into())).into_iter().collect()),
            ..Options::default()
        };
        let q = query(QueryParams { prompt: Prompt::never(), options }).unwrap();
        assert_eq!(q.next().await.unwrap().unwrap().type_(), "up");
        rt::process::exit(0);
    }
    let dir = temp_dir("claude-sdk-exit");
    let dir = dir.as_ref() as &Path;
    write_cli(dir);
    // Its reader gets all that is written until the writer, the CLI, is gone.
    let end = dir.join("end");
    assert!(std::process::Command::new("mkfifo").arg(&end).status().unwrap().success());
    let told = rt::spawn(async move { tokio::fs::read_to_string(end).await.unwrap() });
    let exe = std::env::current_exe().unwrap();
    let mut env = rt::env::all();
    env.insert(HERE.into(), dir.to_string_lossy().into_owned());
    let options = rt::process::SpawnOptions { env: Some(env), ..Default::default() };
    let child = rt::process::spawn(&exe.to_string_lossy(), &["--exact", "spawn_test::no_cli_outlives_the_process"], options).unwrap();
    child.close_event().await.unwrap();
    assert_eq!(told.await, "ended\n");
}
