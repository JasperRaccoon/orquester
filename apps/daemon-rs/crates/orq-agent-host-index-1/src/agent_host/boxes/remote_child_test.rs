//! Port of apps/daemon/src/agent-host/boxes/remote-child.test.ts
use super::testing::{BoxAttachCall, ReattachableBoxConnection, RestartAgentMode, reattachable_box_connection};
use orq_agent_host_orchestration_1::agent_host::boxes::remote_child::{SpawnBoxChildOptions, spawn_box_child};
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_api_5::api_pkg::BoxDetachSpec;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxRequestOptions};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use rt::Deferred;
use rt::events::Emitter;
use rt::process::{SIGKILL, SIGTERM, node_path};
use rt::stream::{Readable, text};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;

/// Collect a readable's text until a predicate holds (event-driven, never a sleep).
struct Collected {
    text: Rc<RefCell<String>>,
    grew: Emitter<()>,
}
fn collect(stream: &Readable) -> Collected {
    let collected = Collected { text: Rc::default(), grew: Emitter::new() };
    let (to, grew) = (collected.text.clone(), collected.grew.clone());
    stream.on_data(move |chunk| {
        to.borrow_mut().push_str(&text(chunk));
        grew.emit(&());
    });
    collected
}
impl Collected {
    fn text(&self) -> String {
        self.text.borrow().clone()
    }
    async fn until(&self, seen: &str) {
        while !self.text.borrow().contains(seen) {
            let more = Deferred::new();
            let promise = more.promise();
            self.grew.once(move |()| {
                more.resolve(());
            });
            promise.await;
        }
    }
}

const ECHO: &str = r#"
process.stdout.write("ready\n");
process.stdin.setEncoding("utf8");
let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let index;
  while ((index = buffer.indexOf("\n")) !== -1) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (line === "quit") process.exit(7);
    process.stdout.write("echo:" + line + "\n");
  }
});
process.on("SIGUSR2", () => process.stdout.write("during-drop\n"));
process.stdin.on("end", () => process.exit(0));
"#;

/// `node -e script` in the box, here.
fn node(connection: Rc<dyn BoxConnection>, script: &str) -> SpawnBoxChildOptions {
    SpawnBoxChildOptions::new(connection, node_path(), vec!["-e".into(), script.into()], rt::process::cwd().unwrap())
}
fn detached(connection: Rc<dyn BoxConnection>, proc_id: &str) -> SpawnBoxChildOptions {
    SpawnBoxChildOptions { detach: Some(BoxDetachSpec { proc_id: proc_id.into(), buffer_bytes: None }), ..node(connection, ECHO) }
}

/// `{ kind, code, signal }`.
fn told(reason: &ChildExitReason) -> (&'static str, Option<i64>, Option<&'static str>) {
    let signal = match reason {
        ChildExitReason::Signal { signal } => Some(signal.name()),
        _ => None,
    };
    (reason.kind(), reason.code(), signal)
}

/// Every notice a child gives.
fn notices() -> (Rc<RefCell<Vec<String>>>, Option<Rc<dyn Fn(&str)>>) {
    let notices: Rc<RefCell<Vec<String>>> = Rc::default();
    let to = notices.clone();
    (notices, Some(Rc::new(move |message| to.borrow_mut().push(message.to_owned()))))
}

/// a box child has the ProviderChild shape: stdio, exit code, no local pid
#[rt::test]
async fn a_box_child_has_the_provider_child_shape_stdio_exit_code_no_local_pid() {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let child = spawn_box_child(node(connection.clone(), ECHO));
    assert_eq!(child.child.pid, None);
    assert!(child.child.process.is_none());
    assert_eq!(child.box_.box_id, connection.box_id());
    let out = collect(&child.child.stdout);
    out.until("ready\n").await;
    child.child.stdin.write("hello\n");
    out.until("echo:hello\n").await;
    child.child.stdin.write("quit\n");
    let reason = child.child.exited.clone().await;
    assert_eq!(told(&reason), ("exit", Some(7), None));
    assert!(child.child.has_exited());
    child.child.kill_with(SIGKILL).await;
}

/// kill() is SIGTERM, then SIGKILL in the box once the grace runs out
#[rt::test(paused)]
async fn kill_is_sigterm_then_sigkill_in_the_box_once_the_grace_runs_out() {
    // The grace runs out only once the child has had its SIGTERM: a paused clock does not run ahead while a blocking task does.
    let (hold, held) = mpsc::channel::<()>();
    rt::spawn(async move { _ = rt::runtime::blocking(move || Ok(held.recv().is_err())).await }).detach();
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let stubborn =
        r#"process.on("SIGTERM", () => process.stdout.write("ignored\n")); process.stdout.write("up\n"); setInterval(() => {}, 1000);"#;
    let child = spawn_box_child(SpawnBoxChildOptions { kill_grace_ms: Some(200), ..node(connection, stubborn) });
    let out = collect(&child.child.stdout);
    out.until("up\n").await;
    let killed = child.child.kill();
    out.until("ignored\n").await;
    drop(hold);
    let reason = killed.await;
    assert_eq!(told(&reason), ("signal", None, Some("SIGKILL")));
    assert!(out.text().contains("ignored"));
    // Idempotent after the end.
    assert_eq!(told(&child.child.kill().await), told(&reason));
    assert!(!child.signal(SIGTERM));
}

/// a command the box cannot start is a spawn-error outcome, never a throw
#[rt::test]
async fn a_command_the_box_cannot_start_is_a_spawn_error_outcome_never_a_throw() {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let cwd = rt::process::cwd().unwrap();
    let child = spawn_box_child(SpawnBoxChildOptions::new(connection, "/nonexistent/orq-box-cli", Vec::new(), cwd));
    assert_eq!(child.child.exited.clone().await.kind(), "spawn-error");
}

/// a detached child survives a dropped link and reattaches from the bytes it had
#[rt::test]
async fn a_detached_child_survives_a_dropped_link_and_reattaches_from_the_bytes_it_had() {
    let connection = reattachable_box_connection(LocalBoxConnectionOptions::default());
    let buffer_bytes = Rc::new(Cell::new(None));
    let (exec, asked) = (connection.exec.borrow().clone(), buffer_bytes.clone());
    connection.exec.replace(Rc::new(move |options| {
        asked.set(options.detach.as_ref().and_then(|detach| detach.buffer_bytes));
        exec(options)
    }));
    let child = spawn_box_child(detached(connection.clone(), "agent-test-1"));
    assert_eq!(buffer_bytes.get(), Some(128 * 1024 * 1024), "detached agent streams reserve the documented 128 MiB ring");
    let out = collect(&child.child.stdout);
    out.until("ready\n").await;
    child.child.stdin.write("a\n");
    out.until("echo:a\n").await;
    let received = out.text().len() as i64;

    connection.drop_link();
    // Written while the link is down: held, delivered after the reattach.
    child.child.stdin.write("b\n");
    // The process runs on in the box and writes while nobody is attached.
    let signal = json!({ "procId": "agent-test-1", "signal": "SIGUSR2" });
    connection.request_value("proc.signal", signal, BoxRequestOptions::default()).await.unwrap();
    connection.output_seen("agent-test-1", |text| text.contains("during-drop\n")).await;
    assert!(!child.child.has_exited());

    connection.restore_link();
    out.until("echo:b\n").await;
    assert_eq!(connection.attaches(), [BoxAttachCall { proc_id: "agent-test-1".into(), from_offset: received }]);
    // Nothing lost, nothing repeated.
    assert_eq!(out.text(), "ready\necho:a\nduring-drop\necho:b\n");
    child.child.stdin.write("quit\n");
    assert_eq!(told(&child.child.exited.clone().await), ("exit", Some(7), None));
    connection.kill_all().await;
}

/// a detached child whose box never comes back ends as SIGHUP at the reattach deadline
#[rt::test]
async fn a_detached_child_whose_box_never_comes_back_ends_as_sighup_at_the_reattach_deadline() {
    let connection = reattachable_box_connection(LocalBoxConnectionOptions::default());
    let (notices, on_notice) = notices();
    let options = SpawnBoxChildOptions { reattach_timeout_ms: Some(50), on_notice, ..detached(connection.clone(), "agent-test-2") };
    let child = spawn_box_child(options);
    let out = collect(&child.child.stdout);
    out.until("ready\n").await;
    connection.drop_link();
    assert_eq!(told(&child.child.exited.clone().await), ("signal", None, Some("SIGHUP")));
    assert!(notices.borrow().iter().any(|notice| notice.contains("did not come back")));
    connection.restore_link();
    connection.kill_all().await;
}

struct Restarted {
    reason: ChildExitReason,
    err_text: String,
    notices: Vec<String>,
}

const STOPPED: &str = "orq-agent restarted in the box, so this process's output could no longer be followed; it was stopped";

/// A detached child that saw `ready`, its link dropped, and `orq-agent` restarted under it.
async fn child_across_a_restart(mode: RestartAgentMode) -> Restarted {
    let connection: Rc<ReattachableBoxConnection> = reattachable_box_connection(LocalBoxConnectionOptions::default());
    let (notices, on_notice) = notices();
    let child = spawn_box_child(SpawnBoxChildOptions { on_notice, ..detached(connection.clone(), &format!("agent-test-{mode:?}")) });
    let out = collect(&child.child.stdout);
    let err = collect(&child.child.stderr);
    out.until("ready\n").await;
    connection.drop_link();
    connection.restart_agent(mode, Some(STOPPED)).await;
    connection.restore_link();
    let reason = child.child.exited.clone().await;
    connection.kill_all().await;
    Restarted { reason, err_text: err.text(), notices: notices.take() }
}

/// a child orq-agent lost in a restart ends with the box's reason and the signal that stopped it
#[rt::test]
async fn a_child_orq_agent_lost_in_a_restart_ends_with_the_boxs_reason_and_the_signal_that_stopped_it() {
    let Restarted { reason, err_text, notices } = child_across_a_restart(RestartAgentMode::Lose).await;
    assert_eq!(told(&reason), ("signal", None, Some("SIGTERM")));
    assert_eq!(err_text, format!("[orquester] {STOPPED}\n"));
    assert!(notices.iter().any(|notice| notice.contains("could no longer be followed")));
}

/// a child the box lists as ended without an exit code or signal never ends as a clean exit
#[rt::test]
async fn a_child_the_box_lists_as_ended_without_an_exit_code_or_signal_never_ends_as_a_clean_exit() {
    let Restarted { reason, err_text, .. } = child_across_a_restart(RestartAgentMode::Unrecorded).await;
    assert_eq!(told(&reason), ("signal", None, Some("SIGHUP")));
    assert!(err_text.lines().any(|line| line.len() > "[orquester] ".len() && line.starts_with("[orquester] ")), "{err_text}");
}

/// a child the box has no record of ends as SIGHUP, saying the box no longer knows it
#[rt::test]
async fn a_child_the_box_has_no_record_of_ends_as_sighup_saying_the_box_no_longer_knows_it() {
    let Restarted { reason, err_text, .. } = child_across_a_restart(RestartAgentMode::Forget).await;
    assert_eq!(told(&reason), ("signal", None, Some("SIGHUP")));
    assert!(err_text.starts_with("[orquester] the box no longer knows this process (orq-agent restarted there)"), "{err_text}");
}
