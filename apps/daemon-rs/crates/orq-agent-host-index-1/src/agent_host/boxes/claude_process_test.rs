//! Port of apps/daemon/src/agent-host/boxes/claude-process.test.ts
use super::testing::{RestartAgentMode, reattachable_box_connection};
use claude_sdk::{Options, Prompt, QueryParams, SDKMessage, SpawnClaudeCodeProcess, SpawnOptions, SpawnedProcess, query};
use futures::StreamExt;
use orq_agent_host_boxes_1::agent_host::boxes::claude_process::{BoxClaudeSpawnOptions, box_claude_spawner};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use rt::abort::{AbortController, AbortSignal};
use rt::fs::sync;
use rt::process::{SIGKILL, SIGTERM, Signal, node_path};
use rt::testing::{TempDir, fixture, temp_dir};
use rt::{Deferred, Error, Promise, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `env: { PATH }`, with this test's Node first.
fn path_env() -> rt::env::Env {
    let path = rt::env::get("PATH").unwrap_or_default();
    [("PATH".to_owned(), format!("{}:{path}", rt::path::dirname(&node_path())))].into_iter().collect()
}

fn spawn_options(command: &str, args: &[&str], signal: AbortSignal) -> SpawnOptions {
    SpawnOptions {
        command: command.into(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: Some(rt::process::cwd().unwrap()),
        env: path_env(),
        signal,
    }
}
/// `node -e script`.
fn node(script: &str) -> SpawnOptions {
    spawn_options(&node_path(), &["-e", script], AbortSignal::never())
}

fn local() -> Rc<dyn BoxConnection> {
    local_box_connection(LocalBoxConnectionOptions::default())
}

/// A spawner over `connection`, and what its processes wrote to stderr.
fn spawner(connection: Rc<dyn BoxConnection>) -> (SpawnClaudeCodeProcess, Rc<RefCell<String>>) {
    let (seq, stderr) = (Cell::new(0), Rc::<RefCell<String>>::default());
    let proc_id = move || {
        seq.set(seq.get() + 1);
        format!("claude-test-{}", seq.get())
    };
    let to = stderr.clone();
    let options = BoxClaudeSpawnOptions {
        stderr: Some(Rc::new(move |data| to.borrow_mut().push_str(data))),
        ..BoxClaudeSpawnOptions::new(connection, Rc::new(proc_id))
    };
    (box_claude_spawner(options), stderr)
}

/// The child's `exit`, listened for from the call on: what it says, and what `seen` reads at that moment.
fn exit_of<T: Clone + 'static>(child: &Rc<dyn SpawnedProcess>, seen: impl Fn() -> T + 'static) -> Promise<(Option<i64>, Option<Signal>, T)> {
    let exited = Deferred::new();
    let promise = exited.promise();
    child.on_exit(Box::new(move |code, signal| {
        exited.resolve((code, signal, seen()));
    }));
    promise
}

const UP: &str = r#"process.stdout.write("up\n"); setInterval(() => {}, 1000)"#;

/// the SDK's SpawnedProcess: exit fields set before 'exit', stderr to the session's capture
#[rt::test]
async fn the_sdks_spawned_process_exit_fields_set_before_exit_stderr_to_the_sessions_capture() {
    let (spawn, stderr) = spawner(local());
    let child = spawn(node(r#"process.stderr.write("warn line\n"); process.stdout.write("{}\n"); process.exit(3)"#)).unwrap();
    assert_eq!(child.exit_code(), None);
    assert!(!child.killed());
    let at_emit = child.clone();
    let (code, signal, at_emit) = exit_of(&child, move || at_emit.exit_code()).await;
    assert_eq!((code, signal, at_emit), (Some(3), None, Some(3)));
    assert_eq!(child.signal_code(), None);
    // Once ended, a late SIGKILL from the SDK's close() is a harmless false.
    assert!(!child.kill(SIGKILL));
    assert!(stderr.borrow().contains("warn line"));
}

/// why the box lost the process reaches the session's capture before 'exit'
#[rt::test]
async fn why_the_box_lost_the_process_reaches_the_sessions_capture_before_exit() {
    let connection = reattachable_box_connection(LocalBoxConnectionOptions::default());
    let (spawn, stderr) = spawner(connection.clone());
    let child = spawn(node(r#"process.stdout.write("up\n"); process.stdin.resume()"#)).unwrap();
    child.stdout().once_data().await.unwrap();
    let at_exit = exit_of(&child, move || stderr.borrow().clone());
    connection.drop_link();
    connection.restart_agent(RestartAgentMode::Lose, Some("orq-agent restarted in the box; it was stopped")).await;
    connection.restore_link();
    let (_, signal, stderr) = at_exit.await;
    assert_eq!(signal, Some(SIGTERM));
    assert_eq!(stderr, "[orquester] orq-agent restarted in the box; it was stopped\n");
    connection.kill_all().await;
}

/// kill() sends one signal now and marks the process killed; a signal death reads as such
#[rt::test]
async fn kill_sends_one_signal_now_and_marks_the_process_killed_a_signal_death_reads_as_such() {
    let (spawn, _) = spawner(local());
    let child = spawn(node(UP)).unwrap();
    child.stdout().once_data().await.unwrap();
    assert!(child.kill(SIGTERM));
    assert!(child.killed());
    let (code, signal, ()) = exit_of(&child, || ()).await;
    assert_eq!((code, signal), (None, Some(SIGTERM)));
    assert_eq!(child.exit_code(), None);
    assert_eq!(child.signal_code(), Some(SIGTERM));
}

/// a spawn failure is an 'error' with a spawn syscall and no 'exit', as Node's own child
#[rt::test]
async fn a_spawn_failure_is_an_error_with_a_spawn_syscall_and_no_exit_as_nodes_own_child() {
    let (spawn, _) = spawner(local());
    let child = spawn(spawn_options("/nonexistent/claude", &[], AbortSignal::never())).unwrap();
    let exited = Rc::new(Cell::new(false));
    let told = exited.clone();
    child.on_exit(Box::new(move |_, _| told.set(true)));
    let failed: Deferred<Error> = Deferred::new();
    let failure = failed.promise();
    child.on_error(Box::new(move |error| {
        failed.resolve(error.clone());
    }));
    let error = failure.await;
    let syscall = error.prop("syscall").and_then(Value::as_str).unwrap_or_default();
    assert!(syscall.starts_with("spawn"), "{syscall}");
    assert!(!exited.get());
}

/// the forwarded abort signal ends the box process
#[rt::test]
async fn the_forwarded_abort_signal_ends_the_box_process() {
    let (spawn, _) = spawner(local());
    let abort = AbortController::new();
    let child = spawn(spawn_options(&node_path(), &["-e", UP], abort.signal())).unwrap();
    child.stdout().once_data().await.unwrap();
    abort.abort();
    let (_, signal, ()) = exit_of(&child, || ()).await;
    assert_eq!(signal, Some(SIGTERM));
}

/// A stand-in `claude` that speaks the CLI side of the SDK's stream-json transport and answers with the frames recorded in fixture 01: the
/// `initialize` control request gets the fixture's `initializationResult`, and the first user message the fixture's own SDK messages, in
/// order.
fn write_replay_claude() -> (TempDir, String) {
    let dir = temp_dir("box-claude-replay-");
    let recorded = fixture("claude/01-init-plain-text.ndjson");
    let lines: Vec<Value> = recorded.lines().filter(|line| !line.trim().is_empty()).map(|line| json::parse(line).unwrap()).collect();
    let init = lines
        .iter()
        .find(|line| line["kind"] == "control" && line["data"]["op"] == "initializationResult")
        .map_or(json!({}), |line| line["data"]["result"].clone());
    // `command_lifecycle` rows are the SDK's own bookkeeping, not CLI output.
    let replies: Vec<&Value> =
        lines.iter().filter(|line| line["kind"] == "sdk-message" && line["data"]["type"] != "command_lifecycle").map(|line| &line["data"]).collect();
    dir.write("replay.json", json::stringify(&json!({ "init": init, "replies": replies })));
    let bin = dir.write(
        "claude",
        r#"#!/usr/bin/env node
import { readFileSync } from "node:fs";
const { init, replies } = JSON.parse(readFileSync(new URL("./replay.json", import.meta.url), "utf8"));
const send = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk.toString("utf8");
  let index;
  while ((index = buffer.indexOf("\n")) !== -1) {
    const line = buffer.slice(0, index).trim();
    buffer = buffer.slice(index + 1);
    if (line.length === 0) continue;
    const frame = JSON.parse(line);
    if (frame.type === "control_request") {
      const response = frame.request && frame.request.subtype === "initialize" ? init : {};
      send({ type: "control_response", response: { subtype: "success", request_id: frame.request_id, response } });
    } else if (frame.type === "user") {
      for (const reply of replies) send(reply);
    }
  }
});
process.stdin.on("end", () => process.exit(0));
"#,
    );
    sync::chmod(&bin, 0o755).unwrap();
    (dir, bin)
}

/// the Agent SDK drives a CLI in the box through spawnClaudeCodeProcess (fixture 01 replayed)
#[rt::test]
async fn the_agent_sdk_drives_a_cli_in_the_box_through_spawn_claude_code_process() {
    let (spawn, _) = spawner(local());
    let (_dir, bin) = write_replay_claude();
    let spawned: Rc<RefCell<Vec<String>>> = Rc::default();
    let release = Deferred::new();
    let released = release.promise();
    // The one message, and then nothing until the end of the test.
    let held = futures::stream::once(released).filter_map(|()| async { None });
    let prompt = futures::stream::iter([SDKMessage::user("Say hi.")]).chain(held);
    let commands = spawned.clone();
    let options = Options {
        cwd: Some(rt::process::cwd().unwrap()),
        path_to_claude_code_executable: Some(bin.clone()),
        env: Some(path_env()),
        include_partial_messages: Some(true),
        spawn_claude_code_process: Some(Rc::new(move |options| {
            commands.borrow_mut().push(options.command.clone());
            spawn(options)
        })),
        ..Options::default()
    };
    let q = query(QueryParams { prompt: Prompt::stream(prompt), options }).unwrap();
    let mut seen = Vec::new();
    while let Some(message) = q.next().await.unwrap() {
        let kind = message.type_().to_owned();
        seen.push(if kind == "system" { format!("system/{}", message.str("subtype").unwrap_or_default()) } else { kind.clone() });
        if kind == "result" {
            break;
        }
    }
    let returned = q.return_();
    release.resolve(());
    returned.await.unwrap();
    q.close();
    assert_eq!(*spawned.borrow(), [bin]);
    assert!(seen.iter().any(|kind| kind == "system/init"), "{seen:?}");
    assert!(seen.iter().any(|kind| kind == "assistant"), "{seen:?}");
    assert_eq!(seen.last().map(String::as_str), Some("result"));
}
