//! Port of apps/daemon/src/agent-host/adapters/grok/lifecycle.test.ts
//!
//! Lifecycle tests: the REAL adapter driven against a scripted mock peer launched through the REAL spawn path.
//!
//! Spawn failure, a bad binary, a version below the gate, a handshake timeout, an exit mid-turn, interrupt ordering with a pending approval,
//! settle-as-cancel, steering, resume, rollback and compaction's refusal all go through `create_grok_adapter`, `support/spawn.rs` and
//! the ACP peer: no stubs below the adapter's own seam.
//!
//! Nothing here sleeps: every wait is on an emitted event.
use crate::assert_matches_re;
use crate::support::{
    LoggedMessages, Recorded, absent, index_of, is, model, of, path_env, runtime_event, system_home, text, turn_input,
};
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions};
use orq_agent_host_2::agent_host::session_tools::testing::{RecordingSessionTools, RecordingSessionToolsOptions, recording_session_tools};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AgentAdapter, ApprovalResponseOptions, RefreshSnapshotInput, RollbackTarget, SendTurnInput, SendTurnResult, StartSessionInput,
    StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_boxes_1::agent_host::adapter_testing::adapter_context;
use orq_agent_host_index_1::agent_host::boxes::testing::write_executable;
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, RecordingSink, counter_id_gen, settle};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::with_fork_handoff;
use orq_agent_host_session_tools_2::agent_host::session_tools::SessionToolsHost;
use orq_agent_host_store_1::agent_host::orchestration::resume::resume_cursor_for;
use orq_agent_host_support_1::agent_host::support::lifeline::is_lifeline_watcher;
use orq_agent_host_support_2::agent_host::support::leftover_processes_testing::{
    GrokMockLeftovers, grok_mock_leftovers, is_running, kill_processes_with, observe_signals, processes_with,
};
use orq_agent_host_support_2::agent_host::support::leftover_work::read_leftover_work;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, AgentGoal, ApprovalDecision, MAX_TURN_INPUT_CHARS, ProviderSession, RuntimeMode};
use orq_html_preview_1::agent_host::adapters::grok::create_grok_adapter;
use rt::abort::AbortController;
use rt::crypto::random_uuid;
use rt::fs::{MkdirOptions, sync as fs};
use rt::path::{dirname, join};
use rt::process::{SIGKILL, SIGTERM, kill, node_path};
use rt::testing::{TempDir, fixture_path, temp_dir};
use rt::{Env, Error, Promise, Result, json, time};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

const MOCK_SESSION: &str = "01a0c19e-de22-78c0-a72a-7e230ccfbec0";
fn mock() -> String {
    fixture_path("agent-host/adapters/grok/testing/mock-grok.mjs")
}

#[derive(Default)]
struct RigOptions {
    /// `GROK_MOCK_SCENARIO`; `happy` when empty.
    scenario: &'static str,
    version: Option<&'static str>,
    /// What the registry resolves; the mock when absent.
    bin: Option<Option<String>>,
    env: Vec<(&'static str, String)>,
    /// Share another rig's `leftover-work.json`: a later host of the same thread.
    leftover_work: Option<String>,
    /// The host's session-tool service; absent: none registered.
    session_tools: Option<Rc<dyn SessionToolsHost>>,
}

struct Rig {
    adapter: Rc<dyn AgentAdapter>,
    events: Rc<Recorded>,
    /// Every raw frame, `{ direction, frame }`, as the adapter logs it (already redacted).
    frames: Rc<Recorded>,
    logs: Rc<LoggedMessages>,
    controller: AbortController,
    cwd: String,
    /// `GROK_RIG_MARK` in this rig's launch env: finds its own processes in `/proc`.
    mark: String,
    /// The thread `t1`'s `leftover-work.json`: what its launches left running for a later user end.
    leftover_work: String,
    /// Its HOME, TMPDIR and thread directory: nothing of a test outlives it.
    _dir: TempDir,
}

async fn rig(scenario: &'static str) -> Rig {
    rig_with(RigOptions { scenario, ..Default::default() }).await
}
async fn rig_with(options: RigOptions) -> Rig {
    let dir = temp_dir("grok-lifecycle-");
    let (cwd, mark) = (dir.path().to_owned(), random_uuid());
    let leftover_work = options.leftover_work.unwrap_or_else(|| join(&[&cwd, "threads", "t1", "leftover-work.json"]));
    // The thread's directory, as the store creates it with the thread: the adapter never creates it (a late record must not raise a deleted thread).
    fs::mkdir(&dirname(&leftover_work), MkdirOptions::RECURSIVE).unwrap();
    let mut env = Env::from([
        ("PATH".to_owned(), path_env()),
        ("HOME".to_owned(), cwd.clone()),
        ("TMPDIR".to_owned(), cwd.clone()),
        ("GROK_MOCK_SCENARIO".to_owned(), if options.scenario.is_empty() { "happy" } else { options.scenario }.to_owned()),
        ("GROK_RIG_MARK".to_owned(), mark.clone()),
        // The thread's `leftover-work.json`: `leftover-exit` exits once its work is recorded there.
        ("GROK_MOCK_LEFTOVER_WORK".to_owned(), leftover_work.clone()),
    ]);
    env.extend(options.version.map(|version| ("GROK_MOCK_VERSION".to_owned(), version.to_owned())));
    env.extend(options.env.into_iter().map(|(name, value)| (name.to_owned(), value)));
    let (events, frames, logs) = (Rc::<Recorded>::default(), Rc::<Recorded>::default(), Rc::<LoggedMessages>::default());
    let controller = AbortController::new();
    let (raw, work, threads) = (frames.clone(), leftover_work.clone(), cwd.clone());
    let context = AdapterContext {
        logger: logs.clone(),
        log_raw_frame: Rc::new(move |_, frame| raw.push(frame.clone())),
        leftover_work_path: Some(Rc::new(move |thread_id| {
            if thread_id == "t1" { work.clone() } else { join(&[&threads, "threads", thread_id, "leftover-work.json"]) }
        })),
        session_tools: options.session_tools,
        ..adapter_context(&cwd, options.bin.unwrap_or_else(|| Some(mock())), env, controller.signal())
    };
    let adapter = create_grok_adapter(context).await.unwrap();
    events.consume(&adapter).detach();
    Rig { adapter, events, frames, logs, controller, cwd, mark, leftover_work, _dir: dir }
}

impl Rig {
    /// A system home on purpose: a managed one would have the adapter rewrite a config.toml, which belongs to the launch tests rather than here.
    fn input(&self) -> StartSessionInput {
        StartSessionInput::new("t1", &self.cwd, system_home(&self.cwd), model("grok-4.6"), RuntimeMode::ApprovalRequired)
    }
    fn open(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        self.adapter.start_session(input)
    }
    async fn start(&self) {
        self.start_as(RuntimeMode::ApprovalRequired).await;
    }
    async fn start_as(&self, runtime_mode: RuntimeMode) {
        self.open(StartSessionInput { runtime_mode, ..self.input() }).await.unwrap();
    }
    fn send(&self, input: &str) -> Promise<Result<SendTurnResult>> {
        self.adapter.send_turn(turn_input("t1", input))
    }
    /// The turn's id, once its prompt was dispatched.
    async fn turn(&self, input: &str) -> String {
        self.send(input).await.unwrap().turn_id
    }
    /// The thread's next `turn.completed`.
    async fn turn_end(&self) -> Value {
        self.events.first("turn.completed").await
    }
    async fn end_of(&self, turn_id: &str) -> Value {
        self.events.wait_for(|event| is("turn.completed")(event) && event["turnId"] == turn_id, "our turn's end").await
    }
    /// The end of the first turn that is not `turn_id`: one the CLI opened itself.
    async fn end_of_other(&self, turn_id: &str) -> Value {
        self.events.wait_for(|event| is("turn.completed")(event) && event["turnId"] != turn_id, "the wake's own turn's end").await
    }
    /// The card, or a turn that ended without one.
    async fn outcome(&self) -> Value {
        self.events.wait_for(|event| is("turn.completed")(event) || is("request.opened")(event), "turn end or approval card").await
    }
    async fn exited(&self) -> Value {
        self.events.first("session.exited").await
    }
    /// The thread `t1` running a prompt, its first `r#type` event seen.
    async fn prompted(&self, input: &str, r#type: &'static str) -> Value {
        self.send(input).detach();
        self.events.first(r#type).await
    }
    async fn decide(&self, card: &Value, decision: ApprovalDecision, options: ApprovalResponseOptions) {
        self.adapter.respond_to_approval("t1", text(&card["requestId"]), decision, options).await.unwrap();
    }
    async fn answer(&self, asked: &Value, answers: Value, options: UserInputResponseOptions) {
        let answers = answers.as_object().cloned().unwrap();
        self.adapter.respond_to_user_input("t1", text(&asked["requestId"]), answers, options).await.unwrap();
    }
    async fn cancel(&self, asked: &Value) {
        self.answer(asked, json!({}), UserInputResponseOptions { cancel: Some(true), ..Default::default() }).await;
    }
    async fn interrupt(&self) {
        self.adapter.interrupt_turn("t1", None).await.unwrap();
    }
    /// The host's own stop: the thread goes on.
    async fn stop(&self) {
        self.adapter.stop_session("t1", StopSessionOptions::default()).await.unwrap();
    }
    async fn end_by_user(&self) {
        self.adapter.stop_session("t1", StopSessionOptions { ended_by_user: Some(true) }).await.unwrap();
    }
    /// Everything emitted, the consumer caught up.
    async fn drained(&self) -> Vec<Value> {
        self.events.drain().await;
        self.events.all()
    }
    /// The params of the first frame of `method` the adapter sent, from the `from`th frame on.
    fn sent(&self, from: usize, method: &str) -> Value {
        let frames = self.frames.all();
        let sent = frames[from..].iter().find(|entry| entry["direction"] == "send" && entry["frame"]["method"] == method);
        sent.unwrap_or_else(|| panic!("{method} was sent"))["frame"]["params"].clone()
    }
    /// The host's teardown (its abort, then its own `stop_all()`), the rig's files kept.
    async fn teardown(&self) {
        self.controller.abort();
        self.adapter.stop_all().await.unwrap();
    }
    async fn dispose(self) {
        self.teardown().await;
    }
}
/// Kill what a test left alive, so nothing outlives the suite, a failed one's included.
impl Drop for Rig {
    fn drop(&mut self) {
        kill_processes_with(&format!("GROK_RIG_MARK={}", self.mark));
    }
}

// What the assertions read off the events

/// The rows a session reports of its own life. A session that never announced `session.started` has none: the start's rejection is its whole report, and
/// the host writes that; an exit row besides it read as a crash of a session that never ran.
fn lifecycle_rows(events: &[Value]) -> Vec<String> {
    let kinds = events.iter().map(|event| text(&event["type"]));
    let own = kinds.filter(|kind| {
        kind.starts_with("session.") || kind.starts_with("thread.") || *kind == "turn.completed" || *kind == "runtime.error"
    });
    own.map(str::to_owned).collect()
}
const NO_ROWS: [&str; 0] = [];

fn position(events: &[Value], r#type: &str) -> Option<usize> {
    events.iter().position(|event| event["type"] == r#type)
}
fn has(events: &[Value], r#type: &str) -> bool {
    position(events, r#type).is_some()
}
/// Each turn's assistant deltas: `(item, delta)`, in order; `None` takes every turn's.
fn assistant_deltas(events: &[Value], turn_id: Option<&str>) -> Vec<(String, String)> {
    let deltas = of(events, "content.delta");
    let deltas = deltas.iter().filter(|event| event["payload"]["streamKind"] == "assistant_text" && turn_id.is_none_or(|id| event["turnId"] == id));
    deltas.map(|event| (text(&event["itemId"]).to_owned(), text(&event["payload"]["delta"]).to_owned())).collect()
}
/// The assistant text a turn streamed, in order.
fn turn_text(events: &[Value], turn_id: &str) -> String {
    assistant_deltas(events, Some(turn_id)).into_iter().map(|(_, delta)| delta).collect()
}
/// The assistant bubbles a turn streamed (one per item, its text) in the order they opened: a prompt's chunks share one, and a chunk naming another
/// prompt opens the next (`segments.rs`).
fn turn_bubbles(events: &[Value], turn_id: Option<&str>) -> Vec<String> {
    let mut bubbles = IndexMap::<String, String>::new();
    for (item, delta) in assistant_deltas(events, turn_id) {
        bubbles.entry(item).or_default().push_str(&delta);
    }
    bubbles.into_values().collect()
}
/// `turn.started` / `turn.completed` in order, each marked ours or another turn's.
fn turn_marks(events: &[Value], ours: &str) -> Vec<String> {
    let marks = events.iter().filter(|event| is("turn.started")(event) || is("turn.completed")(event));
    marks.map(|event| format!("{}:{}", text(&event["type"]), if event["turnId"] == ours { "ours" } else { "other" })).collect()
}
const OURS_ALONE: [&str; 2] = ["turn.started:ours", "turn.completed:ours"];
const OURS_THEN_ANOTHER: [&str; 4] = ["turn.started:ours", "turn.completed:ours", "turn.started:other", "turn.completed:other"];

/// `[type, id]` of the item and task ends, in emission order.
fn ends(events: &[Value]) -> Value {
    let ends = events.iter().filter(|event| is("item.completed")(event) || is("task.completed")(event));
    ends.map(|event| json!([event["type"], event.get("itemId").unwrap_or(&event["payload"]["taskId"])])).collect()
}
/// Every adapter's teardown closes calls before tasks (`apps/daemon/src/agent-host/README.md`, "A running state never outlives its process"): a background
/// shell's call closes before its task.
fn open_work_ends() -> Value {
    json!([["item.completed", "call-open-1"], ["task.completed", "task-bg-1"]])
}
fn advisories(events: &[Value]) -> usize {
    of(events, "runtime.warning").iter().filter(|event| text(&event["payload"]["message"]).contains("support_permission")).count()
}
/// Every resolution the adapter emitted for `card`.
fn resolutions_of(events: &[Value], card: &Value) -> Vec<Value> {
    let resolved = |event: &&Value| is("request.resolved")(event) || is("user-input.resolved")(event);
    events.iter().filter(resolved).filter(|event| event["requestId"] == card["requestId"]).cloned().collect()
}
fn payloads(events: &[Value]) -> Value {
    events.iter().map(|event| event["payload"].clone()).collect()
}
/// The mock's marker once the adapter read the frames before it.
fn read_marker(event: &Value) -> bool {
    event["type"] == "runtime.warning" && event["payload"]["detail"]["name"] == "read-marker"
}
/// The mock's wake text: `w1;w2;…`
fn wake_chunks(count: usize) -> String {
    (1..=count).map(|index| format!("w{index};")).collect()
}

// Starts

/// a missing binary is refused with a message, not a hang
#[rt::test]
async fn a_missing_binary_is_refused() {
    let r = rig_with(RigOptions { bin: Some(None), ..Default::default() }).await;
    assert_matches_re!(r.open(r.input()).await.unwrap_err().message(), "not installed or not on PATH");
    r.dispose().await;
}

/// a binary that cannot be spawned settles rather than hanging
#[rt::test]
async fn a_binary_that_cannot_be_spawned_settles() {
    let r = rig_with(RigOptions { bin: Some(Some(join(&[&dirname(&mock()), "definitely-not-here"]))), ..Default::default() }).await;
    assert_matches_re!(r.open(r.input()).await.unwrap_err().message(), "ENOENT");
    r.dispose().await;
}

/// a handshake that never answers times out and kills the child
#[rt::test]
async fn a_handshake_that_never_answers_times_out() {
    let r = rig("no-handshake").await;
    let opening = r.open(r.input());
    r.frames.wait_for(|entry| entry["direction"] == "send" && entry["frame"]["method"] == "initialize", "initialize").await;
    rt::promise::tick().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(30_000)).await;
    // The real process teardown uses real timers and real exit notifications.
    tokio::time::resume();
    assert_matches_re!(opening.await.unwrap_err().message(), "initialize: timed out after 30000ms");
    // The timed-out real CLI is gone before start rejects.
    let cli = processes_with(&format!("GROK_RIG_MARK={}", r.mark)).into_iter().map(|(_, cmdline)| cmdline);
    let cli: Vec<String> = cli.filter(|command| command.contains("mock-grok.mjs") && !is_lifeline_watcher(command)).collect();
    assert_eq!(cli, NO_ROWS);
    assert_eq!(lifecycle_rows(&r.drained().await), NO_ROWS, "the timeout is the report, never a crash");
    assert!(!r.adapter.has_session("t1"));
    r.dispose().await;
}

/// a CLI that dies after its session opened but before it was announced fails the open — never announced ready
#[rt::test]
async fn a_cli_that_dies_before_it_was_announced_fails_the_open() {
    let r = rig("exit-on-set-model").await;
    // Not the CLI's current model: the open's last step, `session/set_model`, is what the CLI dies on.
    let error = r.open(StartSessionInput { model_selection: model("grok-4.7"), ..r.input() }).await.unwrap_err();
    assert_matches_re!(error.message(), "exited with code 3 before its session opened");
    let events = r.drained().await;
    assert!(!r.adapter.has_session("t1"));
    assert_eq!(lifecycle_rows(&events), NO_ROWS, "no session.started, no ready — and no crash row beside the rejection");
    assert_eq!(payloads(&of(&events, "runtime.warning")), json!([]), "and no model-switch warning from a CLI that is gone");
    r.dispose().await;
}

/// a session that fails to open reports nothing of its own: its start's rejection is the report
#[rt::test]
async fn a_session_that_fails_to_open_reports_nothing_of_its_own() {
    let unknown = json!({ "schemaVersion": 1, "sessionId": "01a0c19e-0000-7000-8000-000000000000" });
    let cases = [
        ("the version gate", Some("0.9.0"), None, rt::re!(r"0\.9\.0 is too old")),
        ("a cursor the CLI no longer knows", None, Some(unknown), rt::re!("Path not found")),
    ];
    for (label, version, resume_cursor, error) in cases {
        let r = rig_with(RigOptions { version, ..Default::default() }).await;
        let refused = r.open(StartSessionInput { resume_cursor, ..r.input() }).await.unwrap_err();
        assert!(error.test(refused.message()), "{label}: {refused:?}");
        assert_eq!(lifecycle_rows(&r.drained().await), NO_ROWS, "{label}: no exit row, no state, no crash");
        assert!(!r.adapter.has_session("t1"));
        r.dispose().await;
    }
}

/// the happy path: session, turn, usage, and a settled turn
#[rt::test]
async fn the_happy_path() {
    let r = rig("happy").await;
    r.start().await;
    assert!(r.adapter.has_session("t1"));
    let sessions: Vec<_> = r.adapter.list_sessions().into_iter().map(|session| (session.thread_id, session.runtime_mode)).collect();
    assert_eq!(sessions, [("t1".to_owned(), RuntimeMode::ApprovalRequired)]);
    let thread_started = r.events.first("thread.started").await;
    assert_eq!(r.events.of("session.started").len(), 1);
    assert_eq!(thread_started["payload"]["providerThreadId"], MOCK_SESSION);

    let result = r.send("hello").await.unwrap();
    assert!(!result.turn_id.is_empty());
    assert_eq!(result.resume_cursor, Some(json!({ "schemaVersion": 1, "sessionId": MOCK_SESSION })));

    let completed = r.turn_end().await;
    let payload = &completed["payload"];
    assert_eq!(payload["state"], "completed");
    assert_eq!(payload["stopReason"], "end_turn");
    assert_eq!(payload["tokenUsage"]["usageStatus"], "complete");
    assert_eq!(payload["tokenUsage"]["inputTokens"], 22_423);
    assert_eq!(format!("{:.6}", payload["totalCostUsd"].as_f64().unwrap()), "0.121754");
    assert_eq!(turn_text(&r.events.all(), &result.turn_id), "echo:hello");
    r.dispose().await;
}

/// an autocompact limit is the process's threshold, in percent of the model's window, and the meter shows it
#[cfg(target_os = "linux")]
#[rt::test]
async fn an_autocompact_limit_is_the_processs_threshold() {
    // A `grok` that answers the probe's one-shot commands and hands the rest to the mock ACP peer.
    let dir = temp_dir("grok-limit-");
    let answers = "  --version) echo \"grok 1.0.77 (abc) [stable]\"; exit 0 ;;\n  models*|*inspect*) exit 1 ;;";
    let bin = dir.join("grok");
    write_executable(&bin, &format!("#!/bin/sh\ncase \"$*\" in\n{answers}\nesac\nexec \"{}\" \"$@\"\n", mock()));
    let r = rig_with(RigOptions { bin: Some(Some(bin)), ..Default::default() }).await;
    let limits = IndexMap::from([("grok-4.6".to_owned(), 300_000)]);
    r.open(StartSessionInput { auto_compact_limits: Some(limits), ..r.input() }).await.unwrap();
    let own = processes_with(&format!("GROK_RIG_MARK={}", r.mark));
    let limited = processes_with("GROK_AUTO_COMPACT_THRESHOLD_PERCENT=60");
    assert!(limited.iter().any(|(pid, _)| own.iter().any(|(own, _)| own == pid)), "300k of the catalogue's 500k, before any probe ran");
    r.turn("hi").await;
    let metered = r.events.first("thread.token-usage.updated").await;
    assert_eq!(metered["payload"]["usage"]["maxTokens"], 500_000);
    assert_eq!(metered["payload"]["usage"]["autoCompactAtTokens"], 300_000);
    r.dispose().await;
}

/// A `grok` that answers `inspect` itself (skills under the env's GROK_HOME, so a test sees the session's own env was used) and hands everything
/// else to the mock ACP peer.
fn inspecting_grok(dir: &TempDir) -> String {
    let skills = r#"{"skills":[{"name":"profile-skill","description":"Mine","source":{"type":"user","path":"%s/skills/s1/SKILL.md"}}]}"#;
    let lines = [
        "#!/bin/sh".to_owned(),
        r#"if [ "$1" = --version ]; then printf "%s\n" "grok 1.0.34"; exit 0; fi"#.to_owned(),
        r#"if [ "$1" = models ]; then printf "%s\n" "You are not authenticated."; exit 0; fi"#.to_owned(),
        r#"if [ "$1" = inspect ]; then"#.to_owned(),
        format!(r#"  printf '{skills}' "$GROK_HOME""#),
        "  exit 0".to_owned(),
        "fi".to_owned(),
        format!(r#"exec "{}" "{}" "$@""#, node_path(), mock()),
        String::new(),
    ];
    let bin = dir.join("grok");
    write_executable(&bin, &lines.join("\n"));
    bin
}

/// the session's own catalog: its live commands and the skills `grok inspect` lists under its env (Agent Profiles composer)
#[rt::test]
async fn the_sessions_own_catalog() {
    let dir = temp_dir("grok-catalog-");
    let bin = inspecting_grok(&dir);
    let r = rig_with(RigOptions { bin: Some(Some(bin)), env: vec![("GROK_HOME", dir.join("home"))], ..Default::default() }).await;
    assert_eq!(r.adapter.session_catalog("t1").await.unwrap(), None, "no session");
    r.start().await;
    r.events.first("session.state.changed").await;
    let names = |commands: &Value| -> Vec<String> { commands.as_array().unwrap().iter().map(|it| text(&it["name"]).to_owned()).collect() };
    let live = |names: &[String]| ["compact", "loop"].iter().all(|name| names.iter().any(|other| other == name));
    let refused = |names: &[String]| names.iter().any(|name| name == "always-approve" || name == "context");
    let snapshot = json::to_value(&r.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap());
    let snapshot_names = names(&snapshot["slashCommands"]);
    assert!(live(&snapshot_names), "{snapshot_names:?}");
    assert!(!refused(&snapshot_names), "{snapshot_names:?}");
    // A project's overlay wins over the machine list in the composer: it names the same commands.
    let in_project = RefreshSnapshotInput { cwd: Some(r.cwd.clone()), ..Default::default() };
    let in_project = json::to_value(&r.adapter.refresh_snapshot(in_project).await.unwrap());
    let overlays = in_project["workspaceSnapshots"].as_array().unwrap();
    assert_eq!(overlays.len(), 1);
    assert_eq!((&overlays[0]["cwd"], &overlays[0]["slashCommands"]), (&json!(r.cwd), &snapshot["slashCommands"]));
    let catalog = json::to_value(&r.adapter.session_catalog("t1").await.unwrap().expect("a catalog"));
    let catalog_names = names(&catalog["slashCommands"]);
    assert!(live(&catalog_names), "{catalog_names:?}");
    assert!(!refused(&catalog_names), "the refused names stay out");
    let path = dir.join("home/skills/s1/SKILL.md");
    assert_eq!(catalog["skills"], json!([{ "name": "profile-skill", "path": path, "enabled": true, "scope": "user", "description": "Mine" }]));
    r.dispose().await;
}

/// a project's menu offers the commands of its own chat, not of another project's
#[rt::test]
async fn a_projects_menu_offers_the_commands_of_its_own_chat() {
    let dir = temp_dir("grok-projects-");
    let r = rig_with(RigOptions { bin: Some(Some(inspecting_grok(&dir))), ..Default::default() }).await;
    for (thread_id, command) in [("t1", "deploy-a"), ("t2", "deploy-b")] {
        let cwd = join(&[&r.cwd, thread_id]);
        let commands = join(&[&cwd, ".grok", "commands"]);
        fs::mkdir(&commands, MkdirOptions::RECURSIVE).unwrap();
        fs::write_file(&join(&[&commands, &format!("{command}.md")]), "Deploy.").unwrap();
        r.open(StartSessionInput { thread_id: thread_id.to_owned(), cwd: cwd.clone(), ..r.input() }).await.unwrap();
        r.events.wait_for(|event| is("session.state.changed")(event) && event["threadId"] == thread_id, "ready").await;
        r.adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd), ..Default::default() }).await.unwrap();
    }
    let snapshot = r.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    let mut offered: Vec<(String, Vec<String>)> = Vec::new();
    for overlay in snapshot.workspace_snapshots.unwrap() {
        let names = overlay.slash_commands.into_iter().map(|command| command.name);
        offered.push((overlay.cwd, names.filter(|name| name.starts_with("deploy-")).collect()));
    }
    offered.sort();
    let expected = [("t1", "deploy-a"), ("t2", "deploy-b")].map(|(thread, command)| (join(&[&r.cwd, thread]), vec![command.to_owned()]));
    assert_eq!(offered, expected);
    r.dispose().await;
}

// Approvals, Stop and exits

/// an approval opens a request, and the decision reaches the agent
#[rt::test]
async fn an_approval_opens_a_request_and_its_decision_reaches_the_agent() {
    let r = rig("permission").await;
    r.start().await;
    let opened = r.prompted("write", "request.opened").await;
    assert_eq!(opened["payload"]["requestType"], "file_change_approval");
    assert_eq!(opened["payload"]["dismissible"], false, "a native callback is never dismissible");
    assert!(absent(&opened["payload"], "options"), "the UI shows the canonical four buttons");

    r.decide(&opened, ApprovalDecision::Accept, ApprovalResponseOptions::default()).await;
    assert_eq!(r.events.first("request.resolved").await["payload"]["decision"], "accept");
    assert_eq!(r.turn_end().await["payload"]["state"], "completed");
    let events = r.drained().await;
    assert_eq!(advisories(&events), 0);
    assert_eq!(payloads(&resolutions_of(&events, &opened)), json!([{ "requestType": "file_change_approval", "decision": "accept" }]));
    r.dispose().await;
}

/// a declined tool settles as cancelled, not as an interrupt
#[rt::test]
async fn a_declined_tool_settles_as_cancelled() {
    let r = rig("permission").await;
    r.start().await;
    let opened = r.prompted("write", "request.opened").await;
    r.decide(&opened, ApprovalDecision::Decline, ApprovalResponseOptions::default()).await;
    let completed = r.turn_end().await;
    // `stopReason: "cancelled"` is ambiguous on this CLI; the `cancellationCategory` is what distinguishes a decline from a Stop.
    assert_eq!(completed["payload"]["stopReason"], "cancelled");
    assert_eq!(completed["payload"]["state"], "cancelled");
    r.dispose().await;
}

/// a redirecting decline is Grok's own reject_once: the card resolves declined, the steer carries the message
#[rt::test]
async fn a_redirecting_decline_is_groks_own_reject_once() {
    let r = rig("permission").await;
    r.start().await;
    let opened = r.prompted("write", "request.opened").await;
    // ACP's `session/request_permission` takes no reason: the redirect flag changes nothing on the wire, and the host's steer that follows is the
    // user's message.
    r.decide(&opened, ApprovalDecision::Decline, ApprovalResponseOptions { redirect: Some(true), ..Default::default() }).await;
    assert_eq!(r.turn_end().await["payload"]["state"], "cancelled");
    let resolutions = resolutions_of(&r.drained().await, &opened);
    assert_eq!(payloads(&resolutions), json!([{ "requestType": "file_change_approval", "decision": "decline" }]));
    r.dispose().await;
}

/// full-access answers the approval itself with no card at all
#[rt::test]
async fn full_access_answers_the_approval_itself() {
    let r = rig("permission").await;
    r.start_as(RuntimeMode::FullAccess).await;
    r.send("write").detach();
    assert_eq!(r.outcome().await["payload"]["state"], "completed");
    assert!(!has(&r.events.all(), "request.opened"));
    r.dispose().await;
}

/// auto-accept-edits answers an edit itself, because the CLI flag is a no-op
#[rt::test]
async fn auto_accept_edits_answers_an_edit_itself() {
    let r = rig("permission").await;
    r.start_as(RuntimeMode::AutoAcceptEdits).await;
    r.send("write").detach();
    assert_eq!(r.outcome().await["payload"]["state"], "completed");
    let events = r.drained().await;
    assert!(!has(&events, "request.opened"), "`--permission-mode acceptEdits` still asks; the adapter is what honours the mode");
    assert_eq!(advisories(&events), 0, "a request answered without a card is still the CLI asking");
    r.dispose().await;
}

/// interrupt settles the pending approval BEFORE the cancel, then settles the turn
#[rt::test]
async fn interrupt_settles_the_pending_approval_before_the_cancel() {
    let r = rig("cancel").await;
    r.start().await;
    let opened = r.prompted("write", "request.opened").await;
    r.interrupt().await;
    let events = r.drained().await;
    let resolved_at = position(&events, "request.resolved").expect("the parked approval was settled");
    let completed_at = events.iter().rposition(is("turn.completed")).expect("the turn settled");
    assert!(completed_at > resolved_at, "settle-before-interrupt ordering");
    assert_eq!(events[resolved_at]["payload"]["decision"], "cancel");
    assert_eq!(events[resolved_at]["requestId"], opened["requestId"]);
    assert_eq!(events[completed_at]["payload"]["state"], "interrupted");
    r.dispose().await;
}

/// A card the host settled before its Stop is answered before `session/cancel`; one only the session's own Stop settles (the host does not know it yet)
/// is answered behind it. Both as the TypeScript's adapter writes them.
#[rt::test]
async fn the_answer_of_a_settled_card_and_the_cancel_go_out_in_the_order_of_the_typescript() {
    for (scenario, card) in [("cancel", "request.opened"), ("question", "user-input.requested")] {
        for (settled_by_the_host, want) in [(true, ["answer", "session/cancel"]), (false, ["session/cancel", "answer"])] {
            let r = rig(scenario).await;
            r.start().await;
            let opened = text(&r.prompted("write", card).await["requestId"]).to_owned();
            let adapter = r.adapter.clone();
            // The host's `settle_pending_requests`, then its interrupt.
            let stopped = rt::spawn(async move {
                if settled_by_the_host {
                    let answered = if scenario == "cancel" {
                        adapter.respond_to_approval("t1", &opened, ApprovalDecision::Cancel, Default::default())
                    } else {
                        let cancel = UserInputResponseOptions { cancel: Some(true), ..Default::default() };
                        adapter.respond_to_user_input("t1", &opened, Default::default(), cancel)
                    };
                    answered.await.unwrap();
                    rt::promise::after_microtasks(2).await;
                }
                adapter.interrupt_turn("t1", None).await.unwrap();
            });
            stopped.await;
            r.turn_end().await;
            r.drained().await;
            let frames = r.frames.all();
            let sent = frames.iter().filter(|entry| entry["direction"] == "send").map(|entry| &entry["frame"]);
            let order: Vec<&str> = sent
                .filter_map(|frame| match frame["method"].as_str() {
                    Some("session/cancel") => Some("session/cancel"),
                    None if frame.get("result").is_some() => Some("answer"),
                    _ => None,
                })
                .collect();
            assert_eq!(order, want, "{scenario}, settled by the host: {settled_by_the_host}");
            r.dispose().await;
        }
    }
}

/// interrupt is turn-scoped: a Stop naming another turn is a no-op
#[rt::test]
async fn interrupt_is_turn_scoped() {
    let r = rig("cancel").await;
    r.start().await;
    r.prompted("write", "request.opened").await;
    r.adapter.interrupt_turn("t1", Some("some-other-turn")).await.unwrap();
    assert!(!has(&r.drained().await, "turn.completed"), "a Stop that races a settling turn must not kill the next one");
    r.interrupt().await;
    r.turn_end().await;
    r.dispose().await;
}

/// a child that exits mid-turn settles the turn, closes items and then exits
#[rt::test]
async fn a_child_that_exits_mid_turn_settles_the_turn_first() {
    let r = rig("exit-mid-turn").await;
    r.start().await;
    let exited = r.prompted("count", "session.exited").await;
    let events = r.drained().await;
    let completed_at = position(&events, "turn.completed").expect("the turn settled");
    assert!(completed_at < position(&events, "session.exited").unwrap(), "a running state never outlives its process");
    assert_eq!(events[completed_at]["payload"]["state"], "failed");
    assert_matches_re!(text(&events[completed_at]["payload"]["errorMessage"]), "exited");
    assert_eq!(exited["payload"]["exitKind"], "error");
    assert_eq!(exited["payload"]["recoverable"], true);
    // The CLI exits 143 with signal null, so a supervisor keying on the signal would misread this.
    assert_matches_re!(text(&exited["payload"]["reason"]), "code 143");
    assert!(!r.adapter.has_session("t1"));
    assert!(r.adapter.list_sessions().is_empty());
    r.dispose().await;
}

/// a cursor with the wrong shape means 'no resume', never an error
#[rt::test]
async fn a_cursor_with_the_wrong_shape_means_no_resume() {
    let r = rig("happy").await;
    r.open(StartSessionInput { resume_cursor: Some(json!({ "schemaVersion": 99, "sessionId": "x" })), ..r.input() }).await.unwrap();
    assert!(absent(&r.events.first("session.started").await["payload"], "resume"));
    r.dispose().await;
}

/// compaction is a /compact turn, and is refused while a turn runs
#[rt::test]
async fn compaction_is_refused_while_a_turn_runs() {
    let r = rig("slow").await;
    r.start().await;
    r.prompted("long", "turn.started").await;
    assert_matches_re!(r.adapter.compact("t1").await.unwrap_err().message(), "cannot compact while a turn is running");
    r.dispose().await;
}

/// rollback validates first and then always refuses
#[rt::test]
async fn rollback_validates_first_and_then_refuses() {
    let r = rig("happy").await;
    r.start().await;
    let target = RollbackTarget { first_removed_turn_id: "t".to_owned(), dropped_turn_ids: vec!["t".to_owned()], retained_turn_ids: vec![] };
    assert_matches_re!(r.adapter.rollback_thread("t1", 0, target.clone()).await.unwrap_err().message(), "integer >= 1");
    let refused = r.adapter.rollback_thread("t1", 2, target).await.unwrap_err();
    assert_matches_re!(refused.message(), "do not support provider-side conversation rollback");
    r.dispose().await;
}

/// stopSession settles everything and emits a graceful exit
#[rt::test]
async fn stop_session_settles_everything_and_exits_gracefully() {
    let r = rig("slow").await;
    r.start().await;
    r.prompted("long", "turn.started").await;
    r.stop().await;
    let exited = r.exited().await;
    assert_eq!(exited["payload"]["exitKind"], "graceful");
    assert_eq!(r.events.of("turn.completed")[0]["payload"]["state"], "interrupted");
    assert!(!r.adapter.has_session("t1"));
    let events = r.drained().await;
    assert!(!has(&events[index_of(&events, &exited)..], "runtime.error"));
    r.dispose().await;
}

/// attachments reach the agent as PATHS, because promptCapabilities.image is false
#[rt::test]
async fn attachments_reach_the_agent_as_paths() {
    let r = rig("happy").await;
    r.start().await;
    let image = json!([{ "type": "image", "id": "a1", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 10 }]);
    let input = SendTurnInput { attachments: serde_json::from_value(image).unwrap(), ..turn_input("t1", "look at this") };
    let turn_id = r.adapter.send_turn(input).await.unwrap().turn_id;
    assert_eq!(r.turn_end().await["payload"]["state"], "completed");
    // The mock echoes the prompt text back, so the path line is observable.
    let echoed = turn_text(&r.events.all(), &turn_id);
    assert!(echoed.contains(&r.cwd), "the resolved attachment path reaches the provider");
    assert_matches_re!(echoed, r"shot\.png");
    r.dispose().await;
}

/// the input guard bounds the typed text, never the Attached files block after it
#[rt::test]
async fn the_input_guard_bounds_the_typed_text() {
    let r = rig("happy").await;
    r.start().await;
    let attachments = json!([{ "type": "file", "id": "a1", "name": "q3.xlsx", "sizeBytes": 10 }]);
    let send = |length: usize| {
        let attachments = serde_json::from_value(attachments.clone()).unwrap();
        r.adapter.send_turn(SendTurnInput { attachments, ..turn_input("t1", &"x".repeat(length)) })
    };
    assert_matches_re!(send(MAX_TURN_INPUT_CHARS + 1).await.unwrap_err().message(), "exceeds");
    // A full-length message still takes its block on top.
    send(MAX_TURN_INPUT_CHARS).await.unwrap();
    assert_eq!(r.turn_end().await["payload"]["state"], "completed");
    r.dispose().await;
}

/// readThread returns the turns session/load replayed, never one this process ran
#[rt::test]
async fn read_thread_returns_the_replayed_turns() {
    let r = rig("happy").await;
    let cursor = resume_cursor_for(AgentAdapterId::Grok, "t1", MOCK_SESSION);
    r.open(StartSessionInput { resume_cursor: Some(cursor), ..r.input() }).await.unwrap();
    r.turn("one").await;
    r.turn_end().await;
    let snapshot = r.adapter.read_thread("t1").await.unwrap();
    assert_eq!(snapshot.thread_id, "t1");
    let items: Vec<_> = snapshot.turns.iter().map(|turn| json::to_value(&turn.items)).collect();
    assert_eq!(items, [json!([{ "kind": "user_message", "text": "earlier" }])]);
    r.dispose().await;
}

/// stopAll stops sessions without ending the event stream
#[rt::test]
async fn stop_all_does_not_end_the_event_stream() {
    let r = rig("happy").await;
    r.start().await;
    r.adapter.stop_all().await.unwrap();
    assert!(r.adapter.list_sessions().is_empty());
    // A host that stopped every session and then started a new one must still have a live consumer.
    r.open(StartSessionInput { thread_id: "t2".to_owned(), ..r.input() }).await.unwrap();
    r.events.wait_for(|event| is("thread.started")(event) && event["threadId"] == "t2", "thread.started for t2").await;
    r.dispose().await;
}

/// a session starts from the host's minimal cursor, not just our own
#[rt::test]
async fn a_session_starts_from_the_hosts_minimal_cursor() {
    let r = rig("happy").await;
    let cursor = resume_cursor_for(AgentAdapterId::Grok, "t1", MOCK_SESSION);
    r.open(StartSessionInput { resume_cursor: Some(cursor), ..r.input() }).await.unwrap();
    let started = r.events.first("session.started").await;
    assert_eq!(started["payload"]["resume"], json!({ "schemaVersion": 1, "sessionId": MOCK_SESSION }));
    // It really loaded rather than creating: the mock only answers `session/load` for that id, and the replayed rows stay out of the stream.
    assert!(!r.events.has(|event| is("content.delta")(event) && event["payload"]["delta"] == "earlier"));
    r.dispose().await;
}

// Steers

/// a steer closes the call its cancel cut, on the turn it steers — the CLI never answers it
#[rt::test]
async fn a_steer_closes_the_call_its_cancel_cut() {
    const CUT: &str = "call-steer-cut-0";
    let r = rig("steer-call").await;
    r.start().await;
    let first = r.turn("run it").await;
    r.events.wait_for(|event| is("item.started")(event) && event["itemId"] == CUT, "the call in flight").await;
    r.turn("no, say DONE").await;
    let done = r.turn_end().await;
    let events = r.events.all();
    let mut ends = of(&events, "item.completed");
    ends.retain(|event| event["itemId"] == CUT);
    assert_eq!(ends.len(), 1);
    let end = json!([ends[0]["turnId"], ends[0]["payload"]["status"], ends[0]["payload"]["detail"]]);
    assert_eq!(end, json!([first, "failed", "Cancelled: a new message was sent."]));
    assert!(index_of(&events, &ends[0]) < index_of(&events, &done), "closed before the turn settles");
    r.dispose().await;
}

/// a steer closes the cancelled prompt's bubble: the steered reply is a new assistant item
#[rt::test]
async fn a_steer_closes_the_cancelled_prompts_bubble() {
    // ACP's `agent_message_chunk` names no message, so the normaliser's segment alone separates two prompts' text: unclosed, the steered reply joins the
    // cancelled prompt's bubble ("oneDONE"), above the user's steer.
    let r = rig("steer").await;
    r.start().await;
    let first = r.turn("count to twenty").await;
    let delta = |wanted: &'static str| move |event: &Value| is("content.delta")(event) && event["payload"]["delta"] == wanted;
    let before = r.events.wait_for(delta("one"), "the first prompt streaming").await;
    let second = r.turn("stop and say DONE").await;
    let after = r.events.wait_for(delta("DONE"), "the steered prompt streaming").await;
    let completed = r.turn_end().await;
    let events = r.drained().await;
    assert_eq!(second, first);
    assert_eq!(completed["turnId"], first);
    assert_eq!(completed["payload"]["state"], "completed");
    assert_eq!(completed["payload"]["stopReason"], "end_turn");
    assert_eq!(completed["payload"]["tokenUsage"]["usageStatus"], "complete");
    assert_eq!(turn_marks(&events, &first), OURS_ALONE);

    assert!(!absent(&before, "itemId") && !absent(&after, "itemId"), "both deltas name their item");
    assert_ne!(after["itemId"], before["itemId"], "the steered reply opens a new assistant segment");
    let closed = |event: &Value| {
        is("item.completed")(event) && event["payload"]["itemType"] == "assistant_message" && event["itemId"] == before["itemId"]
    };
    let closed_at = events.iter().position(closed).expect("the cancelled prompt's bubble is completed");
    assert!(closed_at < index_of(&events, &after), "the cancelled prompt's bubble is completed BEFORE the steered reply streams");

    // Through ingestion: two messages in arrival order, never one "oneDONE".
    let (clock, sink) = (FakeClock::new(Some("2026-09-24T12:00:00.000Z")), RecordingSink::new());
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(counter_id_gen(Some("d"))),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    for event in events {
        clock.advance(30);
        ingestion.ingest(Rc::new(runtime_event(event))).await.unwrap();
    }
    ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
    settle().await;
    let mut texts = IndexMap::<String, String>::new();
    for payload in sink.messages().iter().map(|event| json::to_value(&event.payload)).filter(|payload| payload["role"] == "assistant") {
        texts.entry(text(&payload["messageId"]).to_owned()).or_default().push_str(text(&payload["text"]));
    }
    let texts: Vec<String> = texts.into_values().collect();
    assert_eq!(texts, ["one", "DONE"], "the steered reply is its own message, after the cancelled prompt's");
    r.dispose().await;
}

/// a chunk the cancelled prompt sends after the steer stays in ITS bubble, never the steered reply's
#[rt::test]
async fn a_late_chunk_of_the_cancelled_prompt_stays_in_its_bubble() {
    // The cancelled prompt may flush a last chunk after `session/cancel`, and on an unchanged model and mode nothing waits between the cancel and the
    // steered prompt's dispatch, so no dispatch-time boundary can keep it out of the next bubble. Its `_meta.promptId` can: every chunk carries the
    // prompt that produced it (fixtures README 19; 08 shows two distinct ids).
    let r = rig("steer-tail").await;
    r.start().await;
    r.turn("count to twenty").await;
    r.events.wait_for(|event| is("content.delta")(event) && event["payload"]["delta"] == "one", "the first prompt streaming").await;
    r.turn("stop and say DONE").await;
    r.turn_end().await;
    let bubbles = turn_bubbles(&r.drained().await, None);
    assert_eq!(bubbles, ["one two", "DONE"], "the tail joins the cancelled prompt's bubble; the steered reply is its own");
    r.dispose().await;
}

/// Stop with NO active turn is session-scoped: live background work is closed
#[rt::test]
async fn stop_with_no_active_turn_closes_background_work() {
    // The turn settles while a background shell keeps running, so the client still shows Stop and the client posts an interrupt with no turnId.
    // An early return here leaves the work running and the client's `stopping` flag stuck, because `backgroundLiveness` never drops to null.
    let r = rig("background").await;
    r.start().await;
    r.turn("start a background job").await;
    r.events.first("task.started").await;
    r.turn_end().await;
    assert!(!has(&r.events.all(), "task.completed"), "nothing reported the background task's end: no snapshot or poll said so");
    r.interrupt().await;
    let stopped = of(&r.drained().await, "task.completed");
    assert_eq!(stopped.first().expect("Stop closes the session's background work")["payload"]["status"], "stopped");
    assert_eq!(stopped[0]["payload"]["taskId"], "task-bg-1");
    // The session itself stays up: the user pressed Stop, not Close.
    assert!(r.adapter.has_session("t1"));
    r.dispose().await;
}

/// A turn that settled with a call and a background task still open; where its end is in the events.
async fn turn_with_open_work(scenario: &'static str) -> (Rig, usize) {
    let r = rig(scenario).await;
    r.start().await;
    r.turn("work").await;
    let end = r.turn_end().await;
    let after = index_of(&r.events.all(), &end) + 1;
    (r, after)
}

/// Stop with no turn closes the open call BEFORE the background task
#[rt::test]
async fn stop_with_no_turn_closes_the_call_before_the_task() {
    let (r, after) = turn_with_open_work("open-work").await;
    r.interrupt().await;
    r.events.first("task.completed").await;
    assert_eq!(ends(&r.drained().await[after..]), open_work_ends());
    r.dispose().await;
}

/// stopSession closes the open call BEFORE the background task
#[rt::test]
async fn stop_session_closes_the_call_before_the_task() {
    let (r, after) = turn_with_open_work("open-work").await;
    r.stop().await;
    r.exited().await;
    assert_eq!(ends(&r.drained().await[after..]), open_work_ends());
    r.dispose().await;
}

/// an exit closes the open call BEFORE the background task, both before session.exited
#[rt::test]
async fn an_exit_closes_the_call_before_the_task() {
    let (r, after) = turn_with_open_work("open-work-exit").await;
    r.exited().await;
    let events = r.drained().await;
    assert_eq!(ends(&events[after..]), open_work_ends());
    assert_eq!(events.last().unwrap()["type"], "session.exited");
    r.dispose().await;
}

// The turns the CLI starts on its own

/// the CLI's own prompt after a turn is a turn of its own; a message during it steers it
#[rt::test]
async fn the_clis_own_prompt_is_a_turn_and_a_message_steers_it() {
    let r = rig("wake-steer").await;
    r.start().await;
    r.turn("hello").await;
    r.turn_end().await;
    let wake = r.events.nth(2, is("turn.started"), "the woken turn").await;
    let wake_id = text(&wake["turnId"]);
    r.events.wait_for(|event| is("content.delta")(event) && event["turnId"] == wake_id, "the woken reply").await;
    assert_eq!(r.turn("go on").await, wake_id, "a steer of the woken turn, not a turn of its own");
    let done = r.end_of(wake_id).await;
    assert_eq!(done["payload"]["state"], "completed", "settled by the steered prompt, never by the cancelled wake");
    assert_eq!(done["payload"]["tokenUsage"]["inputTokens"], 40);
    let events = r.drained().await;
    assert_eq!(turn_text(&events, wake_id), "The subagent finishedsteered");
    assert_eq!(of(&events, "turn.completed").len(), 2, "one end per turn");
    r.dispose().await;
}

/// a Stop while the CLI's own prompt waits for its turn opens no turn for it — what it streamed joins ours
#[rt::test]
async fn a_stop_while_the_clis_prompt_waits_opens_no_turn() {
    let r = rig("wake-pending-stop").await;
    r.start().await;
    let turn_id = r.turn("watch").await;
    r.events.wait_for(read_marker, "the CLI's own prompt announced, and its hook read").await;
    r.adapter.interrupt_turn("t1", Some(&turn_id)).await.unwrap();
    r.turn_end().await;
    r.events.wait_for(|event| is("session.state.changed")(event) && event["payload"]["state"] == "ready", "ready after the Stop").await;
    let events = r.drained().await;
    assert_eq!(turn_marks(&events, &turn_id), OURS_ALONE, "no empty turn for the prompt the Stop ended");
    let hooks = of(&events, "hook.started");
    assert_eq!(hooks.len(), 1, "what that prompt streamed before the cancel is kept");
    assert_eq!(hooks[0]["turnId"], turn_id, "on the turn the Stop settled");
    r.dispose().await;
}

/// A started session of a `wake-…` scenario whose wake streams `chunks` chunks, and the id of its first turn.
async fn wake_rig(scenario: &'static str, chunks: usize) -> (Rig, String) {
    let r = rig_with(RigOptions { scenario, env: vec![("GROK_MOCK_WAKE_CHUNKS", chunks.to_string())], ..Default::default() }).await;
    r.start().await;
    let turn_id = r.turn("go").await;
    (r, turn_id)
}

/// a waiting wake that outgrows the hold loses nothing: all 300 chunks join the open turn, in order
#[rt::test]
async fn a_waiting_wake_that_outgrows_the_hold_loses_nothing() {
    let (r, turn_id) = wake_rig("wake-held", 300).await;
    r.end_of(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), format!("ours;{}", wake_chunks(300)), "every chunk, in the order the CLI streamed it");
    // A bubble per prompt: the wake's chunks name its prompt, so the first closes ours and opens its own.
    assert_eq!(turn_bubbles(&events, Some(&turn_id)), ["ours;".to_owned(), wake_chunks(300)]);
    assert_eq!(turn_marks(&events, &turn_id), OURS_ALONE, "no turn for a wake that ended merged");
    r.dispose().await;
}

/// a waiting wake within the hold gets its own turn with every chunk
#[rt::test]
async fn a_waiting_wake_within_the_hold_gets_its_own_turn() {
    let (r, turn_id) = wake_rig("wake-held", 100).await;
    let woken = r.end_of_other(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), "ours;");
    assert_eq!(turn_text(&events, text(&woken["turnId"])), wake_chunks(100));
    assert_eq!(turn_marks(&events, &turn_id), OURS_THEN_ANOTHER);
    r.dispose().await;
}

/// a Stop after the waiting wake finished keeps its reply, on a turn of its own
#[rt::test]
async fn a_stop_after_the_waiting_wake_finished_keeps_its_reply() {
    let (r, turn_id) = wake_rig("wake-finished-stop", 50).await;
    r.events.wait_for(read_marker, "every frame of the finished wake read").await;
    r.adapter.interrupt_turn("t1", Some(&turn_id)).await.unwrap();
    let woken = r.end_of_other(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), "ours;");
    assert_eq!(turn_text(&events, text(&woken["turnId"])), wake_chunks(50), "the cancel ended nothing: the wake had finished");
    assert_eq!(woken["payload"]["state"], "completed");
    r.dispose().await;
}

/// a steer after the waiting wake finished keeps its reply: it joins the turn the steer continues, before ours
#[rt::test]
async fn a_steer_after_the_waiting_wake_finished_keeps_its_reply() {
    let (r, turn_id) = wake_rig("wake-finished-steer", 50).await;
    r.events.wait_for(read_marker, "every frame of the finished wake read").await;
    assert_eq!(r.turn("go on").await, turn_id);
    r.end_of(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), format!("ours;{}steered;", wake_chunks(50)), "nothing the wake said is lost");
    // A bubble per prompt: ours, the wake's that joined the turn, the steered prompt's.
    assert_eq!(turn_bubbles(&events, Some(&turn_id)), ["ours;".to_owned(), wake_chunks(50), "steered;".to_owned()]);
    assert_eq!(turn_marks(&events, &turn_id), OURS_ALONE);
    r.dispose().await;
}

/// a steer while the CLI has its own prompt queued keeps that prompt's reply, in the order the CLI ran it
#[rt::test]
async fn a_steer_keeps_the_reply_of_the_clis_queued_prompt() {
    let r = rig("wake-queued-steer").await;
    r.start().await;
    let turn_id = r.turn("hi").await;
    r.events.wait_for(|event| is("content.delta")(event) && event["turnId"] == turn_id, "the first prompt's words").await;
    assert_eq!(r.turn("go on").await, turn_id);
    r.end_of(&turn_id).await;
    let events = r.drained().await;
    // The wake ran between the cancelled prompt and ours, so its reply sits between them, in the turn ours continues.
    assert_eq!(turn_text(&events, &turn_id), "one;woke;steered;");
    assert_eq!(turn_marks(&events, &turn_id), OURS_ALONE);
    r.dispose().await;
}

/// stopSession with frames waiting for a wake's turn keeps them: they join the open turn
#[rt::test]
async fn stop_session_keeps_the_frames_waiting_for_a_wakes_turn() {
    let r = rig("wake-pending-hold").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    r.events.wait_for(read_marker, "the wake's frames read").await;
    r.stop().await;
    r.exited().await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), "ours;w1;w2;");
    assert_eq!(turn_marks(&events, &turn_id), OURS_ALONE);
    r.dispose().await;
}

/// an exit with frames waiting for a wake's turn keeps them: they join the open turn
#[rt::test]
async fn an_exit_keeps_the_frames_waiting_for_a_wakes_turn() {
    let r = rig("wake-pending-exit").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    r.exited().await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), "ours;w1;w2;");
    assert_eq!(turn_marks(&events, &turn_id), OURS_ALONE);
    r.dispose().await;
}

// Questions

/// a question the CLI's own prompt asks while our turn settles rides no turn — our turn's end cannot sweep it
#[rt::test]
async fn a_wakes_question_rides_no_turn() {
    let r = rig("wake-question").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    let asked = r.events.first("user-input.requested").await;
    r.end_of(&turn_id).await;
    assert!(absent(&asked, "turnId"), "never our turn: the host dismisses a turn's questions when it ends, and the CLI would wait on");
    r.answer(&asked, json!({ "alpha or beta?": ["alpha"] }), UserInputResponseOptions::default()).await;
    let woken = r.end_of_other(&turn_id).await;
    let events = r.drained().await;
    let resolved = of(&events, "user-input.resolved");
    assert!(absent(resolved.first().expect("resolved"), "turnId"), "its resolution rides no turn either");
    // The answer reached the CLI, and the wake went on in its own turn.
    assert_eq!(turn_text(&events, text(&woken["turnId"])), r#"answered:{"alpha or beta?":["alpha"]};"#);
    r.dispose().await;
}

/// a question without questions is refused, and an approval without its params still gets a card
#[rt::test]
async fn a_question_without_questions_is_refused_and_a_bare_approval_gets_a_card() {
    let r = rig("bare-requests").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    let opened = r.events.first("request.opened").await;
    assert_eq!(opened["payload"]["args"], json!({}));
    r.decide(&opened, ApprovalDecision::Accept, ApprovalResponseOptions::default()).await;
    r.end_of(&turn_id).await;
    let answers = json!([{ "code": -32602, "message": "no answerable questions in the request" }, { "outcome": { "outcome": "cancelled" } }]);
    assert_eq!(json::parse(&turn_text(&r.events.all(), &turn_id)).unwrap(), answers);
    assert!(!r.events.has(is("user-input.requested")));
    r.dispose().await;
}

/// a subagent's child session's question rides no turn, as Codex's does
#[rt::test]
async fn a_child_sessions_question_rides_no_turn() {
    let r = rig("child-question").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    let asked = r.events.first("user-input.requested").await;
    assert!(absent(&asked, "turnId"));
    r.answer(&asked, json!({ "alpha or beta?": ["beta"] }), UserInputResponseOptions::default()).await;
    r.end_of(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), "one;two;");
    assert!(absent(of(&events, "user-input.resolved").first().expect("resolved"), "turnId"));
    r.dispose().await;
}

/// the host's cancel of a question reaches the CLI as `cancelled`, never as an empty answer
#[rt::test]
async fn the_hosts_cancel_of_a_question_reaches_the_cli_as_cancelled() {
    // A Stop, the session's stop and a closed tab settle a pending question with the host's cancel (`settle_pending_requests`): `answers` is then `{}`,
    // and sent as `{outcome: "accepted", answers: {}}` it told the CLI the user had answered: nothing at all.
    let r = rig("question").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    let asked = r.events.first("user-input.requested").await;
    r.cancel(&asked).await;
    r.end_of(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), r#"one;reply:{"outcome":"cancelled"};"#);
    let resolved = of(&events, "user-input.resolved");
    assert_eq!(resolved.len(), 1, "one resolution row");
    assert_eq!(resolved[0]["payload"]["withdrawn"], true, "nobody answered: the host's own cancelled row, which repeats the Stop's");
    r.dispose().await;
}

/// a user's empty answer to a question stays an answer
#[rt::test]
async fn a_users_empty_answer_stays_an_answer() {
    // A skip is the user's word, not a cancel: only the host's cancel flag reads as `cancelled`, whatever the answers hold.
    let r = rig("question").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    let asked = r.events.first("user-input.requested").await;
    r.answer(&asked, json!({}), UserInputResponseOptions::default()).await;
    r.end_of(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), r#"one;reply:{"outcome":"accepted","answers":{}};"#);
    let resolved = of(&events, "user-input.resolved");
    assert_eq!(resolved.len(), 1);
    assert!(absent(&resolved[0]["payload"], "withdrawn"));
    r.dispose().await;
}

/// a request answered without a card leaves a waiting wake's frames waiting for its own turn
#[rt::test]
async fn a_request_answered_without_a_card_leaves_the_wake_waiting() {
    let r = rig("wake-auto-permission").await;
    r.start_as(RuntimeMode::FullAccess).await;
    let turn_id = r.turn("go").await;
    let another = |event: &Value| (is("turn.completed")(event) && event["turnId"] != turn_id) || is("request.opened")(event);
    let woken = r.events.wait_for(another, "the wake's own turn's end").await;
    let events = r.drained().await;
    assert_eq!(turn_text(&events, &turn_id), "ours;");
    assert_eq!(turn_text(&events, text(&woken["turnId"])), "w1;w2;", "no card, so nothing to put the wake's frames in order before");
    assert!(!has(&events, "request.opened"));
    r.dispose().await;
}

/// a woken parent's spawn is one agent, launched by its call: its subagent_spawned waits behind it
#[rt::test]
async fn a_woken_parents_spawn_is_one_agent() {
    let r = rig("wake-spawn-reorder").await;
    r.start().await;
    let turn_id = r.turn("go").await;
    let woken = r.end_of_other(&turn_id).await;
    let started = of(&r.drained().await, "task.started");
    let agents = started.iter().filter(|event| event["payload"]["taskType"] == "subagent");
    assert_eq!(
        agents.map(|event| json!([event["payload"]["taskId"], event["turnId"]])).collect::<Value>(),
        json!([["call-a00d2553-adc5-48f4-9181-4a66616fc94f-0", woken["turnId"]]]),
        "one agent, under its launching call, on the wake's turn — no phantom under the subagent's id"
    );
    r.dispose().await;
}

// Warnings said once

/// a model the CLI refuses warns once per session, not at every turn
#[rt::test]
async fn a_model_the_cli_refuses_warns_once() {
    // An outdated CLI and a chat created on the pending catalogue: the thread's selection names a model this CLI does not know, and every turn carries
    // it.
    let r = rig("happy").await;
    r.open(StartSessionInput { model_selection: model("nope"), ..r.input() }).await.unwrap();
    for (n, input) in [(1, "one"), (2, "two")] {
        r.adapter.send_turn(SendTurnInput { model_selection: Some(model("nope")), ..turn_input("t1", input) }).await.unwrap();
        r.events.nth(n, is("turn.completed"), input).await;
    }
    let warnings = of(&r.drained().await, "runtime.warning");
    let refusals = warnings.iter().filter(|event| event["payload"]["message"] == "grok: could not switch model to nope").count();
    assert_eq!(refusals, 1, "the CLI's refusal is remembered for the session");
    r.dispose().await;
}

/// The `support_permission` advisories two turns of a CLI that resolves its own interactions raise.
async fn self_resolve_advisories(runtime_mode: RuntimeMode) -> usize {
    let r = rig("self-resolve").await;
    r.start_as(runtime_mode).await;
    r.turn("one").await;
    r.turn_end().await;
    r.turn("two").await;
    r.events.nth(2, is("turn.completed"), "turn 2").await;
    let told = advisories(&r.drained().await);
    r.dispose().await;
    told
}

/// full-access: a CLI resolving its own interactions is what was asked for — no advisory
#[rt::test]
async fn full_access_a_self_resolving_cli_raises_no_advisory() {
    assert_eq!(self_resolve_advisories(RuntimeMode::FullAccess).await, 0);
}

/// supervised: a CLI resolving its own interactions is told ONCE, not at every turn end
#[rt::test]
async fn supervised_a_self_resolving_cli_is_told_once() {
    assert_eq!(self_resolve_advisories(RuntimeMode::ApprovalRequired).await, 1);
}

/// sendTurn refuses /always-approve with INVALID_COMMAND / 400
#[rt::test]
async fn send_turn_refuses_always_approve() {
    let r = rig("happy").await;
    r.start().await;
    let error = r.send("/always-approve off").await.unwrap_err();
    assert_eq!(error.code(), Some("INVALID_COMMAND"));
    assert_eq!(error.prop("status"), Some(&json!(400)));
    r.turn("/always-approve-ish").await;
    r.dispose().await;
}

// What the CLI leaves behind (Grok fixtures README observations 48 and 55)
//
// The real CLI starts its MCP servers and background shells in sessions of their own, so a stop's group signal reaches the CLI alone and they outlive it,
// reparented to init. The mock's `leftover` scenarios do the same: a helper (`sleep 301`, an MCP server's stand-in) before `session/new` answers, and
// during the turn a shell (`sh -c 'sleep 302 & …'`) whose member `sleep 302` stays in its session while `sleep 303` daemonizes into one of its own. They
// are found by the launch marker they inherited and the sessions recorded while the CLI lived, never by the parent chain they lost.

#[cfg(target_os = "linux")]
mod leftover_work {
    use super::*;

    /// Resolves once `pid` no longer runs. It is no child of ours (reparented when its CLI went), so there is no exit event to wait on: re-checked once
    /// per macrotask.
    async fn gone(pid: i64) {
        while is_running(pid) {
            rt::promise::tick().await;
        }
    }

    /// What the rig's launch left running, by role.
    fn leftovers(r: &Rig) -> GrokMockLeftovers {
        grok_mock_leftovers(&r.mark)
    }
    const NOTHING: [i64; 0] = [];

    /// The launch marker the mock saw, off its `launch:<id>;` chunk.
    fn launch_of(r: &Rig, turn_id: &str) -> String {
        let said = turn_text(&r.events.all(), turn_id);
        let launch = rt::re!("launch:([^;]+);").exec(&said).and_then(|found| found.get(1).map(str::to_owned));
        launch.expect("the mock names its launch")
    }
    /// The leftover shell's completion state and whether its work was left running.
    fn shell_ends(r: &Rig) -> Value {
        let ends = r.events.of("task.completed");
        let ends = ends.iter().filter(|event| event["payload"]["taskId"] == "task-bg-1");
        ends.map(|event| json!([event["payload"]["status"], event["payload"]["leftRunning"] == true])).collect()
    }

    /// A started session of `scenario`, its turn over: its leftovers run.
    async fn rig_with_leftovers(options: RigOptions) -> (Rig, String) {
        let r = rig_with(options).await;
        r.start().await;
        let turn_id = r.turn("go").await;
        r.end_of(&turn_id).await;
        r.events.drain().await;
        (r, turn_id)
    }
    async fn leftover_rig() -> (Rig, String) {
        rig_with_leftovers(RigOptions { scenario: "leftover", ..Default::default() }).await
    }

    /// a session's end stops its helpers — and never what daemonized into a session of its own
    #[rt::test]
    async fn a_sessions_end_stops_its_helpers() {
        let (r, turn_id) = leftover_rig().await;
        assert_ne!(launch_of(&r, &turn_id), "none", "the launch env carries the marker");
        let before = leftovers(&r);
        assert_eq!((before.helper.len(), before.daemon.len()), (1, 1));
        r.stop().await;
        let after = leftovers(&r);
        assert_eq!(after.helper, NOTHING, "no group signal reached it; its recorded session did");
        assert_eq!(after.daemon, before.daemon, "it left the shell's session: a host-wide helper, never ours to stop");
        r.dispose().await;
    }

    /// the host's teardown and a restart stop a Grok session's helpers — never its running work
    #[rt::test]
    async fn a_teardown_and_a_restart_never_stop_running_work() {
        // A drain-restart, and an account, permission-mode or cwd restart of a thread that goes on: the drain rule (a deploy must not kill running
        // work) holds for the dev server a Grok chat started.
        for end in ["teardown", "restart"] {
            let (r, _) = leftover_rig().await;
            let before = leftovers(&r);
            assert_eq!((before.shell.len(), before.member.len()), (1, 1));
            if end == "teardown" {
                r.adapter.stop_all().await.unwrap();
            } else {
                r.stop().await;
            }
            let after = leftovers(&r);
            assert_eq!(after.helper, NOTHING, "{end}: its MCP servers are per-session helpers, swept at every end");
            assert_eq!(after.shell, before.shell, "{end}: the shell runs on, a marked orphan");
            assert_eq!(after.member, before.member, "{end}: and so does what it started");
            assert_eq!(after.daemon, before.daemon);
            // Its row says so, never a silent "stopped" for work that runs on.
            r.events.drain().await;
            assert_eq!(shell_ends(&r), json!([["stopped", true]]));
            let remembered = read_leftover_work(&r.leftover_work).await;
            assert_eq!(remembered.len(), 1, "{end}: the launch's work is remembered for a later user end");
            assert!(!remembered[0].sessions.is_empty());
            r.dispose().await;
        }
    }

    /// the host's teardown resolves only once every session's stop is done: the second stopAll() waits for the first's
    #[rt::test]
    async fn the_second_stop_all_waits_for_the_firsts() {
        // The host calls `stop_all()` twice: its abort fires this adapter's own listener, which takes the sessions and starts their stops, and then the
        // host awaits `stop_all()` itself. The second call used to find no session and return at once, the helper sweep not begun and the rows not
        // written.
        let (r, _) = leftover_rig().await;
        assert_eq!(leftovers(&r).helper.len(), 1);
        r.teardown().await;
        // The moment it resolves, before anything else is awaited:
        assert_eq!(leftovers(&r).helper, NOTHING, "the helper is swept before the host's own call resolves");
        r.events.drain().await;
        assert_eq!(shell_ends(&r), json!([["stopped", true]]));
        assert!(has(&r.events.all(), "session.exited"), "and the session's exit row");
        r.dispose().await;
    }

    /// at the host's teardown a helper that ignores SIGTERM is killed after a 1 s grace, not spawn.ts's 2 s
    #[rt::test]
    async fn a_helper_that_ignores_sigterm_is_killed_after_one_second() {
        let env = vec![("GROK_MOCK_HELPER_IGNORES_TERM", "1".to_owned())];
        let (r, _) = rig_with_leftovers(RigOptions { scenario: "leftover", env, ..Default::default() }).await;
        let helpers = leftovers(&r).helper;
        assert_eq!(helpers.len(), 1);
        let helper = helpers[0];
        // The clock stands from the moment the helper is told to go, and moves only when nothing but a timer is left to wait for.
        let (term_at, kill_at) = (Rc::new(Cell::new(None)), Rc::new(Cell::new(None)));
        let (termed, killed) = (term_at.clone(), kill_at.clone());
        let observed = observe_signals(move |pid, signal| {
            if pid == helper && signal == SIGTERM {
                tokio::time::pause();
                time::mock_now(0);
                termed.set(Some(time::now_ms()));
            } else if pid == helper && signal == SIGKILL {
                killed.set(Some(time::now_ms()));
                // A SIGKILL takes effect in real time, not on the mocked clock: that must not pass the sweep's post-kill window, and let the teardown
                // resolve, before a loaded kernel had finished the helper.
                while is_running(helper) {
                    std::thread::yield_now();
                }
            }
        });
        r.teardown().await;
        drop(observed);
        tokio::time::resume();
        let term_at = term_at.get().expect("the real helper received SIGTERM first");
        assert_eq!(kill_at.get().expect("then SIGKILL") - term_at, 1_000, "SIGKILL follows the documented teardown grace");
        assert_eq!(leftovers(&r).helper, NOTHING, "the actual helper is gone before teardown resolves");
        r.dispose().await;
    }

    /// the user ending the session stops its running work too — never what daemonized away
    #[rt::test]
    async fn the_user_ending_the_session_stops_its_running_work() {
        let (r, _) = leftover_rig().await;
        let before = leftovers(&r);
        r.end_by_user().await;
        let after = leftovers(&r);
        r.events.drain().await;
        assert_eq!(shell_ends(&r), json!([["stopped", false]]), "a user end leaves no running-work marker");
        assert_eq!(after.helper, NOTHING);
        assert_eq!(after.shell, NOTHING, "the session stop command or a closed tab: the agent's work goes with it");
        assert_eq!(after.member, NOTHING);
        assert_eq!(after.daemon, before.daemon, "a host-wide helper it started is never the session's");
        r.dispose().await;
    }

    /// A card open while the shell's task runs, in a CLI that exits once the card is answered.
    async fn rig_that_exits_on_its_answer() -> (Rig, Value, GrokMockLeftovers) {
        let r = rig("leftover-question-exit").await;
        r.start().await;
        r.turn("go").await;
        let asked = r.events.first("user-input.requested").await;
        r.events.first("task.started").await;
        let before = leftovers(&r);
        assert_eq!((before.shell.len(), before.member.len()), (1, 1));
        (r, asked, before)
    }

    /// the user's stop sweeps the running work even when the CLI exits in the middle of it
    #[rt::test]
    async fn the_users_stop_sweeps_the_work_of_a_cli_that_exits_during_it() {
        // The stop answers the open card first (the host's cancel), and this CLI exits on that answer: its exit lands inside the stop. A sweep it started
        // must not be the one the stop reuses, without the user's work in it.
        let (r, _, before) = rig_that_exits_on_its_answer().await;
        r.end_by_user().await;
        let after = leftovers(&r);
        assert_eq!(after.helper, NOTHING);
        assert_eq!(after.shell, NOTHING, "the user ended the session: its work goes with it");
        assert_eq!(after.member, NOTHING);
        assert_eq!(after.daemon, before.daemon, "never what daemonized away");
        r.dispose().await;
    }

    /// the user's end is prepared before its card is answered: a CLI that exits on the cancel before any stop still has its work stopped, and says so
    #[rt::test]
    async fn a_prepared_user_end_stops_the_work_of_a_cli_that_exits_on_the_cancel() {
        // The orchestrator's order (`stop_session_internal`): `prepare_user_end`, then the cards' cancels (which this CLI exits on) and, its session gone
        // before `stop_session` could run, no stop at all: only the thread's `sweep_ended_session`. Unprepared, the exit read as a crash ("Left running
        // when the agent process exited") although the user was ending the session.
        let (r, asked, before) = rig_that_exits_on_its_answer().await;
        r.adapter.prepare_user_end("t1").await.unwrap();
        r.cancel(&asked).await;
        r.exited().await;
        r.events.drain().await;
        assert!(!r.adapter.has_session("t1"), "gone before any stop could reach it");
        assert_eq!(shell_ends(&r), json!([["stopped", false]]), "a prepared user end leaves no running-work marker");
        r.adapter.sweep_ended_session("t1").await.unwrap();
        let after = leftovers(&r);
        assert_eq!(after.shell, NOTHING, "the user ended the session: its work goes with it");
        assert_eq!(after.member, NOTHING);
        assert_eq!(after.daemon, before.daemon, "never what daemonized away");
        r.dispose().await;
    }

    /// a deploy leaves the dev server running and says so; closing the tab under the next host stops it
    #[rt::test]
    async fn closing_the_tab_under_the_next_host_stops_the_dev_server() {
        let (r, _) = leftover_rig().await;
        let before = leftovers(&r);
        r.adapter.stop_all().await.unwrap();
        assert_eq!(leftovers(&r).shell, before.shell, "the deploy never kills running work");
        assert_eq!(leftovers(&r).member, before.member);
        // The next host: no session of the thread is live when its tab closes.
        let next = rig_with(RigOptions { leftover_work: Some(r.leftover_work.clone()), ..Default::default() }).await;
        assert!(!next.adapter.has_session("t1"));
        next.adapter.sweep_ended_session("t1").await.unwrap();
        let after = leftovers(&r);
        assert_eq!(after.shell, NOTHING, "the user's end reaches what the earlier host's launch left");
        assert_eq!(after.member, NOTHING);
        assert_eq!(after.daemon, before.daemon, "never what daemonized away");
        assert!(!fs::exists(&r.leftover_work), "and the thread remembers none of it any more");
        r.dispose().await;
        next.dispose().await;
    }

    /// a CLI that exits on its own takes its helpers with it
    #[rt::test]
    async fn a_cli_that_exits_on_its_own_takes_its_helpers_with_it() {
        let r = rig("leftover-exit").await;
        r.start().await;
        let turn_id = r.turn("go").await;
        // The mock exits only once `leftover-work.json` records its task's session, so a host that stops recording times out HERE, not at the assertion
        // below.
        r.exited().await;
        r.events.drain().await;
        assert_ne!(launch_of(&r, &turn_id), "none");
        // `stop_all` is the host's teardown: it waits for a sweep still in flight.
        r.adapter.stop_all().await.unwrap();
        let after = leftovers(&r);
        assert_eq!(after.helper, NOTHING);
        assert_eq!(after.shell.len(), 1, "a crash is no user's end: the running work stays, a marked orphan");
        assert_eq!((after.member.len(), after.daemon.len()), (1, 1));
        assert_eq!(shell_ends(&r), json!([["stopped", true]]));
        // Recorded when the CLI reported it, while it lived: nothing can be read off a CLI that is gone. The user ending the session later sweeps it.
        assert_eq!(read_leftover_work(&r.leftover_work).await.len(), 1);
        r.adapter.sweep_ended_session("t1").await.unwrap();
        let swept = leftovers(&r);
        assert_eq!(swept.shell, NOTHING, "the user's end reaches what the crashed launch left");
        assert_eq!(swept.member, NOTHING);
        assert_eq!(swept.daemon, after.daemon, "never what daemonized away");
        r.dispose().await;
    }

    /// a session's end sweeps its own launch's sessions — another launch's processes are never touched
    #[rt::test]
    async fn a_sessions_end_never_touches_another_launch() {
        let ((one, first), (two, second)) = (leftover_rig().await, leftover_rig().await);
        assert_ne!(launch_of(&one, &first), launch_of(&two, &second), "one marker value per launch");
        one.stop().await;
        assert_eq!(leftovers(&one).helper, NOTHING);
        assert_eq!(leftovers(&two).helper.len(), 1, "another launch's helper is not this session's to stop");
        two.stop().await;
        assert_eq!(leftovers(&two).helper, NOTHING);
        one.dispose().await;
        two.dispose().await;
    }

    /// a session that fails to open stops everything its CLI started
    #[rt::test]
    async fn a_session_that_fails_to_open_stops_everything() {
        let r = rig("leftover").await;
        // `session/load` of a session the CLI does not know answers an error (fixture 13), after the mock started its helper, as the real CLI's MCP
        // servers start with the session.
        let unknown = json!({ "schemaVersion": 1, "sessionId": "01a0c19e-0000-7000-8000-000000000000" });
        let error = r.open(StartSessionInput { resume_cursor: Some(unknown), ..r.input() }).await.unwrap_err();
        assert_matches_re!(error.message(), "Path not found");
        assert_eq!(processes_with(&format!("GROK_RIG_MARK={}", r.mark)), [], "nothing of the launch is left running");
        r.dispose().await;
    }

    /// a host teardown while the session opens sweeps the CLI's helpers — never remembered as the user's work
    #[rt::test]
    async fn a_teardown_while_the_session_opens_sweeps_its_helpers() {
        // `session/new` never answers: its MCP servers are up, the session is not announced, and nothing of the user's can have run: every child is a
        // helper, the failed-open rule. Recorded as work, a deploy during the open left the helper running and remembered it for the user's next end.
        let r = rig("leftover-open-hang").await;
        let opening = r.open(r.input());
        let started = |event: &Value| is("runtime.warning")(event) && text(&event["payload"]["message"]).contains("helper started");
        r.events.wait_for(started, "the helper's start").await;
        assert_eq!(leftovers(&r).helper.len(), 1, "the helper runs");
        r.teardown().await;
        opening.await.unwrap_err();
        assert_eq!(leftovers(&r).helper, NOTHING, "swept as the helper it is");
        assert_eq!(read_leftover_work(&r.leftover_work).await, [], "and never remembered as the user's work");
        assert_eq!(lifecycle_rows(&r.events.all()), NO_ROWS, "a session that never opened reports no life of its own");
        r.dispose().await;
    }

    /// a CLI that dies while its session opens takes the helpers it booted with it
    #[rt::test]
    async fn a_cli_that_dies_while_its_session_opens_takes_its_helpers() {
        // The CLI reports its MCP servers booting before `session/new` answers (fixture 31), and dies before it answers: only a recording made off that
        // report, while it lived, ties the helper to it.
        let r = rig("leftover-open-crash").await;
        let opening = r.open(r.input());
        // The recording's own receipt, never a clock.
        r.logs.logged(rt::re!("recorded the agent's helpers")).await;
        assert_eq!(leftovers(&r).helper.len(), 1, "the helper runs");
        // The marked processes running the mock: the CLI itself, and the host-death lifeline's watcher (`support/lifeline.rs`), a child of the CLI that
        // keeps the wrapper's argv.
        let mock = processes_with(&format!("GROK_RIG_MARK={}", r.mark)).into_iter().filter(|(_, cmdline)| cmdline.contains("mock-grok.mjs"));
        let (watchers, cli): (Vec<_>, Vec<_>) = mock.partition(|(_, cmdline)| is_lifeline_watcher(cmdline));
        assert_eq!(cli.len(), 1, "the CLI runs");
        assert_eq!(watchers.len(), 1, "with its lifeline watcher");
        kill(cli[0].0, SIGKILL).unwrap();
        opening.await.unwrap_err();
        assert_eq!(leftovers(&r).helper, NOTHING, "its exit swept the helper it booted");
        // The host lives: the CLI's exit released the watcher, which goes by itself.
        gone(watchers[0].0).await;
        assert_eq!(lifecycle_rows(&r.events.all()), NO_ROWS, "the open's rejection is its whole report");
        r.dispose().await;
    }
}

// Goals

/// The goal the mock's `session/load` replays last (see `testing/mock-grok.mjs`).
fn mock_replayed_goal() -> Value {
    json!({
        "objective": "Audit every request handler for cross-clinic data access and fix each hole", "status": "active",
        "goalId": "3f6b2c1e-8a4d-4f0b-9c2e-7d5a1b9e0c44", "phase": "executing", "rounds": 1, "lastCheck": "Round one: the handlers were inventoried."
    })
}

/// goals: live goal frames on every private-channel spelling become goal rows, never warnings
#[rt::test]
async fn goals_live_goal_frames_become_goal_rows() {
    // through the real peer: the mock sends the goal's frames on `_x.ai/session_notification`, bare `x.ai/session_notification` and
    // (live, not a replay) `_x.ai/session/update`.
    let r = rig("goal").await;
    r.start().await;
    let turn_id = r.turn("/goal Audit every request handler for cross-clinic data access and fix each hole").await;
    r.turn_end().await;
    let events = r.events.all();
    let rows = of(&events, "thread.goal.updated");
    let changes: Value = rows
        .iter()
        .map(|event| json!([event["payload"]["change"], event["payload"]["goal"]["status"], event["payload"]["goal"]["rounds"]]))
        .collect();
    assert_eq!(changes, json!([["set", "active", 0], ["progress", "active", 1], ["achieved", "complete", 1]]));
    assert!(rows.iter().all(|event| event["turnId"] == turn_id), "the goal runs inside the turn that set it");
    let mut warned = of(&events, "runtime.warning");
    warned.retain(|event| rt::re!("unmapped|goal", "i").test(text(&event["payload"]["message"])));
    // `goal_updated`, and the rest of a goal run's private traffic, is recognised, never a warning.
    assert_eq!(warned, Vec::<Value>::new());
    // The goal engine's planner is an agent on the roster (fixtures README observation 58), and the retry is a heartbeat, not a row.
    let tasks = events.iter().filter(|event| is("task.started")(event) || is("task.completed")(event));
    let tasks: Value =
        tasks.map(|event| json!([event["type"], event["payload"]["taskId"], event["payload"]["taskType"], event["payload"]["title"]])).collect();
    let planner = "01a05789-0cc0-7563-9e4f-4b4b576928cc";
    assert_eq!(
        tasks,
        json!([["task.started", planner, "subagent", "goal plan writer"], ["task.completed", planner, "subagent", "goal plan writer"]])
    );
    let retries = of(&events, "session.state.changed").iter().filter(|event| event["payload"]["reason"] == "retry_state:1/15").count();
    assert_eq!(retries, 1);
    r.dispose().await;
}

/// goals: a load replays the goal silently, then restores it once, after the session is up
#[rt::test]
async fn goals_a_load_restores_the_goal_once() {
    let r = rig("goal").await;
    let cursor = json!({ "schemaVersion": 1, "sessionId": MOCK_SESSION });
    r.open(StartSessionInput { resume_cursor: Some(cursor), known_goal: Some(None), ..r.input() }).await.unwrap();
    r.events.first("thread.goal.updated").await;
    let events = r.drained().await;
    let updates = of(&events, "thread.goal.updated");
    assert_eq!(updates.len(), 1, "at most one update after a load");
    assert_eq!(updates[0]["payload"]["change"], "restored");
    let mut goal = updates[0]["payload"]["goal"].clone();
    for metric in ["tokensUsed", "elapsedMs", "setAt"] {
        goal.as_object_mut().unwrap().shift_remove(metric);
    }
    assert_eq!(goal, mock_replayed_goal());
    // Compared once the load has completed, never while it replays.
    assert!(position(&events, "thread.goal.updated") > Some(position(&events, "thread.started").expect("the session is up")));
    // The replayed goal reminder never reaches the live stream.
    assert!(!json::stringify(&events).contains("A goal has been set"));
    r.dispose().await;
}

/// a loaded session writes no meter reading of its own: the thread's last one stands
#[rt::test]
async fn a_loaded_session_writes_no_meter_reading() {
    let r = rig("goal").await;
    let cursor = json!({ "schemaVersion": 1, "sessionId": MOCK_SESSION });
    r.open(StartSessionInput { resume_cursor: Some(cursor), ..r.input() }).await.unwrap();
    assert_eq!(of(&r.drained().await, "thread.token-usage.updated"), Vec::<Value>::new());
    r.dispose().await;
}

/// goals: a fresh session (session/new) clears the unfinished goal the thread still shows
#[rt::test]
async fn goals_a_fresh_session_clears_the_unfinished_goal() {
    // A brand-new Grok session has no goal by definition, unlike a load, whose replay may simply not carry goal rows.
    let r = rig("happy").await;
    let known: AgentGoal = serde_json::from_value(mock_replayed_goal()).unwrap();
    r.open(StartSessionInput { known_goal: Some(Some(known)), ..r.input() }).await.unwrap();
    r.events.first("thread.goal.updated").await;
    let events = r.drained().await;
    let updates = payloads(&of(&events, "thread.goal.updated"));
    assert_eq!(updates, json!([{ "goal": null, "change": "cleared", "previous": mock_replayed_goal() }]));
    assert!(position(&events, "thread.goal.updated") > Some(position(&events, "thread.started").expect("the session is up")));
    r.dispose().await;
}

// A card nobody answered is settled ONCE
//
// One emitter per card, at the moment it is settled, before `session.exited`. A card nobody answered is marked `withdrawn`, which ingestion writes as the
// host's own "Request cancelled" / "Question cancelled".

/// stopSession with a parked approval settles it once, as nobody's answer
#[rt::test]
async fn stop_session_settles_a_parked_approval_once() {
    let r = rig("permission").await;
    r.start().await;
    let opened = r.prompted("write", "request.opened").await;
    r.stop().await;
    r.exited().await;
    let resolutions = resolutions_of(&r.drained().await, &opened);
    let withdrawn = json!([{ "requestType": "file_change_approval", "decision": "cancel", "withdrawn": true }]);
    assert_eq!(payloads(&resolutions), withdrawn, "one closing row");
    r.dispose().await;
}

/// stopSession with a parked question settles it once, as nobody's answer, on the stamp it was asked with
#[rt::test]
async fn stop_session_settles_a_parked_question_once() {
    let r = rig("child-question").await;
    r.start().await;
    let asked = r.prompted("go", "user-input.requested").await;
    r.stop().await;
    r.exited().await;
    let resolutions = resolutions_of(&r.drained().await, &asked);
    assert_eq!(payloads(&resolutions), json!([{ "answers": {}, "withdrawn": true }]), "one closing row");
    assert!(absent(&resolutions[0], "turnId"), "turnless, as the child's question was asked");
    r.dispose().await;
}

/// an exit with a parked approval settles it once, before session.exited
#[rt::test]
async fn an_exit_settles_a_parked_approval_once() {
    let r = rig("permission-exit").await;
    r.start().await;
    let opened = r.prompted("write", "request.opened").await;
    let exited = r.exited().await;
    let events = r.drained().await;
    let resolutions = resolutions_of(&events, &opened);
    assert_eq!(resolutions.len(), 1, "one closing row, none after the exit");
    assert_eq!(resolutions[0]["payload"]["withdrawn"], true);
    assert!(index_of(&events, &resolutions[0]) < index_of(&events, &exited), "a running state never outlives its process");
    r.dispose().await;
}

/// an exit with a parked question settles it once, before session.exited
#[rt::test]
async fn an_exit_settles_a_parked_question_once() {
    let r = rig("child-question-exit").await;
    r.start().await;
    let asked = r.prompted("go", "user-input.requested").await;
    let exited = r.exited().await;
    let events = r.drained().await;
    let resolutions = resolutions_of(&events, &asked);
    assert_eq!(payloads(&resolutions), json!([{ "answers": {}, "withdrawn": true }]), "one closing row, none after the exit");
    assert!(index_of(&events, &resolutions[0]) < index_of(&events, &exited));
    r.dispose().await;
}

// Account failures carry a structured reason

/// The one `runtime.error` a prompt ends with.
async fn failure_of(scenario: &'static str, env: Vec<(&'static str, String)>, until: &'static str) -> Value {
    let r = rig_with(RigOptions { scenario, env, ..Default::default() }).await;
    r.start().await;
    r.prompted("go", until).await;
    let errors = of(&r.drained().await, "runtime.error");
    assert_eq!(errors.len(), 1, "reported once");
    r.dispose().await;
    errors[0]["payload"].clone()
}

/// a rate_limit stop is a usage limit, named by its reason — with no reset time to give
#[rt::test]
async fn a_rate_limit_stop_is_a_usage_limit() {
    let error = failure_of("rate-limit", vec![], "turn.completed").await;
    assert_eq!(error["reason"], "usage_limit");
    assert!(absent(&error, "resetsAt"), "the frame names no reset");
}

/// an authentication_failed stop is a refused login, named by its reason, also without a `prompt_complete`
#[rt::test]
async fn an_authentication_failed_stop_is_a_refused_login() {
    let stop = ("GROK_MOCK_STOP_REASON", "authentication_failed".to_owned());
    for env in [vec![stop.clone()], vec![stop.clone(), ("GROK_MOCK_NO_PROMPT_COMPLETE", "1".to_owned())]] {
        assert_eq!(failure_of("stop-failure", env.clone(), "turn.completed").await["reason"], "auth", "{env:?}");
    }
}

/// a prompt the CLI answers with "${message}" (-32603) names ${reason ?? "no account failure"}
#[rt::test]
async fn a_failed_prompts_message_names_its_reason() {
    for (message, reason) in [
        ("You are not authenticated.", Some("auth")),
        ("xai: 429 grok-usage-exhausted", Some("usage_limit")),
        ("model returned an empty response", None),
    ] {
        let error = failure_of("prompt-error", vec![("GROK_MOCK_PROMPT_ERROR_MESSAGE", message.to_owned())], "runtime.error").await;
        assert_eq!(error.get("reason").map(text), reason, "{message}");
    }
}

/// a prompt a steer superseded that answers with ${failure} does not fail the steered turn
#[rt::test]
async fn a_superseded_prompts_failure_does_not_fail_the_steered_turn() {
    let failures: [&[(&'static str, &str)]; 3] = [
        &[("GROK_MOCK_PROMPT_ERROR_MESSAGE", "Prompt failed")],
        &[("GROK_MOCK_STOP_REASON", "rate_limit")],
        &[("GROK_MOCK_STOP_REASON", "rate_limit"), ("GROK_MOCK_NO_PROMPT_COMPLETE", "1")],
    ];
    for failure in failures {
        let env = failure.iter().map(|(name, value)| (*name, (*value).to_owned())).collect();
        let r = rig_with(RigOptions { scenario: "steer-tail", env, ..Default::default() }).await;
        r.start().await;
        let turn_id = r.turn("count").await;
        r.events.first("content.delta").await;
        r.turn("no, say DONE").await;
        let completed = r.turn_end().await;
        let events = r.drained().await;
        assert_eq!(completed["turnId"], turn_id);
        assert_eq!(completed["payload"]["state"], "completed");
        assert!(!has(&events, "runtime.error"), "{failure:?}");
        r.dispose().await;
    }
}

/// a prompt ${cut} cut before any frame named it does not fail the open turn with its usage limit
#[rt::test]
async fn a_prompt_cut_before_any_frame_named_it_does_not_fail_the_open_turn() {
    // (Stop instead of steer, a late queue frame names the cut prompt first)
    for (stop, late_queue) in [(false, false), (false, true), (true, false)] {
        let mut env = vec![("GROK_MOCK_STOP_REASON", "rate_limit".to_owned())];
        if late_queue {
            env.push(("GROK_MOCK_LATE_QUEUE", "1".to_owned()));
        }
        let r = rig_with(RigOptions { scenario: "cut-unseen", env, ..Default::default() }).await;
        r.start().await;
        r.turn("count").await;
        if stop {
            r.interrupt().await;
        }
        let open = r.turn("no, say DONE").await;
        let ended = |event: &Value| is("turn.completed")(event) && event["payload"]["state"] != "interrupted";
        let completed = r.events.wait_for(ended, "the open turn's end").await;
        let events = r.drained().await;
        assert_eq!(completed["turnId"], open);
        assert_eq!(completed["payload"]["state"], "completed");
        assert!(!has(&events, "runtime.error"), "stop {stop}, late queue {late_queue}");
        r.dispose().await;
    }
}

/// a failed prompt's error goes out before the turn of the CLI's own waiting prompt opens
#[rt::test]
async fn a_failed_prompts_error_goes_out_before_the_waiting_wakes_turn_opens() {
    let env = vec![("GROK_MOCK_WAKE_CHUNKS", "2".to_owned()), ("GROK_MOCK_PROMPT_ERROR_MESSAGE", "Prompt failed".to_owned())];
    let r = rig_with(RigOptions { scenario: "wake-held", env, ..Default::default() }).await;
    r.start().await;
    let turn_id = r.turn("go").await;
    r.end_of_other(&turn_id).await;
    let events = r.drained().await;
    assert_eq!(turn_marks(&events, &turn_id), OURS_THEN_ANOTHER);
    let errors = of(&events, "runtime.error");
    assert_eq!(errors.len(), 1);
    assert!(absent(&errors[0], "turnId"), "no turn is open any more");
    let wake = events.iter().position(|event| is("turn.started")(event) && event["turnId"] != turn_id).expect("the wake's turn");
    assert!(position(&events, "turn.completed").expect("our end") < index_of(&events, &errors[0]));
    assert!(index_of(&events, &errors[0]) < wake);
    r.dispose().await;
}

/// a prompt that fails after its Stop reports nothing: the turn is already interrupted
#[rt::test]
async fn a_prompt_that_fails_after_its_stop_reports_nothing() {
    let env = vec![("GROK_MOCK_PROMPT_ERROR_MESSAGE", "Prompt failed".to_owned())];
    let r = rig_with(RigOptions { scenario: "slow", env, ..Default::default() }).await;
    r.start().await;
    r.turn("go").await;
    r.interrupt().await;
    r.events.wait_for(read_marker, "the prompt's error read").await;
    let events = r.drained().await;
    assert_eq!(of(&events, "turn.completed")[0]["payload"]["state"], "interrupted");
    assert!(!has(&events, "runtime.error"));
    r.dispose().await;
}

// Session tools

fn session_tools() -> Rc<RecordingSessionTools> {
    recording_session_tools(None, RecordingSessionToolsOptions::default())
}

/// session tools: the server rides session/new with its credential redacted from the log, and its call needs no card
#[rt::test]
async fn session_tools_the_server_rides_session_new() {
    let tools = session_tools();
    let r = rig_with(RigOptions { scenario: "session-tool-permission", session_tools: Some(tools.clone()), ..Default::default() }).await;
    r.start().await;
    assert_eq!(tools.grants.borrow().len(), 1);
    let grant = tools.grants.borrow()[0].clone();

    // The session/new the adapter sent, as the raw log has it.
    let params = r.sent(0, "session/new");
    let servers = params["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(json!([servers[0]["type"], servers[0]["name"], servers[0]["url"]]), json!(["http", "orquester", grant.url]));
    assert_eq!(params["_meta"]["rules"], tools.instructions, "the instruction block is session rules");
    assert!(!json::stringify(&r.frames.all()).contains(&grant.token), "the raw log never holds the credential");

    r.turn("use the tool").await;
    assert_eq!(r.outcome().await["payload"]["state"], "completed", "the agent got its allow without a card");
    let events = r.drained().await;
    assert!(!has(&events, "request.opened"), "no approval card");
    assert_eq!(advisories(&events), 0, "a request answered without a card is still the CLI asking");
    let mut tool_rows = of(&events, "item.completed");
    tool_rows.retain(|event| event["itemId"] == "call-1");
    assert_eq!(tool_rows.first().expect("the tool's row")["payload"]["itemType"], "mcp_tool_call");
    // The prompt the agent got is the user's text alone.
    assert!(!json::stringify(&r.sent(0, "session/prompt")).contains("## Orquester"));

    r.stop().await;
    assert!(grant.revoked(), "the credential dies with its session");
    r.dispose().await;
}

/// session tools × fork: a transcript fork's child opens with its OWN grant; the handoff rides its prompt, the rules only _meta
#[rt::test]
async fn session_tools_a_forks_child_opens_with_its_own_grant() {
    let tools = session_tools();
    let r = rig_with(RigOptions { session_tools: Some(tools.clone()), ..Default::default() }).await;
    r.start().await;
    // Grok has no native fork: the child is a fresh session of its own.
    let before = r.frames.len();
    r.open(StartSessionInput { thread_id: "child".to_owned(), ..r.input() }).await.unwrap();
    let grants = tools.grants.borrow().clone();
    assert_eq!(grants.iter().map(|grant| grant.thread_id.as_str()).collect::<Vec<_>>(), ["t1", "child"]);
    let [parent_grant, child_grant] = &grants[..] else { unreachable!() };
    assert_ne!(child_grant.token, parent_grant.token);
    let opened = r.sent(before, "session/new");
    let servers: Value = opened["mcpServers"].as_array().unwrap().iter().map(|server| server["name"].clone()).collect();
    assert_eq!(servers, json!(["orquester"]));
    assert_eq!(opened["_meta"]["rules"], tools.instructions);
    assert!(!json::stringify(&r.frames.all()).contains(&child_grant.token), "the raw log never holds the child's credential");

    // The orchestrator's first ordinary message of a transcript fork.
    let input = with_fork_handoff("carry on", "[fork transcript]").unwrap();
    r.adapter.send_turn(turn_input("child", &input)).await.unwrap();
    r.events.wait_for(|event| is("turn.completed")(event) && event["threadId"] == "child", "child turn.completed").await;
    let prompt = json::stringify(&r.sent(before, "session/prompt"));
    assert!(prompt.contains("[fork transcript]") && prompt.contains("carry on"), "the handoff is on the wire");
    assert!(!prompt.contains(&tools.instructions), "the instruction block never rides the prompt");

    r.adapter.stop_session("child", StopSessionOptions::default()).await.unwrap();
    assert!(child_grant.revoked());
    assert!(!parent_grant.revoked(), "ending the child never ends the parent's");
    r.dispose().await;
}

/// session tools: a use_tool permission request titled use_tool still needs no card, by its tool_name
#[rt::test]
async fn session_tools_an_untitled_permission_request_needs_no_card() {
    let r = rig_with(RigOptions {
        scenario: "session-tool-permission",
        session_tools: Some(session_tools()),
        env: vec![("GROK_MOCK_PERMISSION_UNTITLED", "1".to_owned())],
        ..Default::default()
    })
    .await;
    r.start().await;
    r.turn("use the tool").await;
    assert_eq!(r.outcome().await["payload"]["state"], "completed");
    assert!(!has(&r.drained().await, "request.opened"), "no approval card");
    r.dispose().await;
}

/// session tools: without a registered toolkit, session/new carries no server and an orquester-named call still asks
#[rt::test]
async fn session_tools_without_a_toolkit_an_orquester_named_call_still_asks() {
    let r = rig("session-tool-permission").await;
    r.start().await;
    let params = r.sent(0, "session/new");
    assert_eq!(params["mcpServers"], json!([]));
    assert!(absent(&params, "_meta"));
    r.send("use the tool").detach();
    let opened = r.outcome().await;
    assert_eq!(opened["type"], "request.opened", "an unregistered tool requires approval");
    r.decide(&opened, ApprovalDecision::Accept, ApprovalResponseOptions::default()).await;
    r.turn_end().await;
    r.dispose().await;
}

/// session tools: denied MCP servers are shadowed on session/new, even when no grant could be issued
///
/// Unified MCP: the thread's denials reach session/new (as same-named inert entries) with or without a grant (and without one, a user's
/// `orquester` is shadowed too).
#[rt::test]
async fn session_tools_denied_mcp_servers_are_shadowed() {
    const DENIED: &str = "http://127.0.0.1:65000/mcp/denied";
    // With a grant, `orquester` is our own server; without one, a user's `orquester` is shadowed.
    for (fail_grant, own) in [(false, "http://127.0.0.1:65000/mcp"), (true, DENIED)] {
        let tools = recording_session_tools(None, RecordingSessionToolsOptions { deny: vec!["orquester_remote".to_owned()], ..Default::default() });
        if fail_grant {
            tools.issue.set(Rc::new(|_, _| Promise::resolved(Err(Error::new("the endpoint could not bind")))));
        }
        let r = rig_with(RigOptions { session_tools: Some(tools), ..Default::default() }).await;
        r.start().await;
        let params = r.sent(0, "session/new");
        let url_of = |name: &str| params["mcpServers"].as_array().unwrap().iter().find(|server| server["name"] == name).map(|it| it["url"].clone());
        assert_eq!(url_of("orquester_remote"), Some(json!(DENIED)));
        assert_eq!(url_of("orquester"), Some(json!(own)));
        r.dispose().await;
    }
}
