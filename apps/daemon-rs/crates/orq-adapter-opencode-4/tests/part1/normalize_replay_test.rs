//! Port of apps/daemon/src/agent-host/adapters/opencode/normalize.replay.test.ts
//!
//! Replay tests: every committed OpenCode capture, folded through the real normaliser, asserting the emitted `RuntimeEvent` sequence.
//!
//! The fixtures in `apps/daemon/test/fixtures/opencode/` are verbatim frames from **opencode 1.18.5**; nothing here is hand-written. The harness
//! below models only what the runtime would do around the normaliser (set an active turn when `prompt_async` is submitted, clear it on the idle
//! signal), so the assertions are about the decode, not about a timer.
//!
//! One assertion is structural rather than about any single frame: **every event type present in every capture maps to a defined
//! disposition**, and an unrecognised type takes the defined fallback (surface + `runtime.warning`) rather than being swallowed by a catch-all.
use crate::{FixtureRecord, column, of_type, read, read_fixture, rows, types};
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::{OpenCodeRawEvent, as_raw_event};
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{
    CreateSessionStateInput, OpenCodeSessionState, claim_prompt, create_session_state, make_turn_token_usage_accumulator, take_turn_token_usage,
};
use orq_adapter_codex_3::agent_host::adapters::opencode::testing::woken::{ChildLaunchInput, child_launch};
use orq_adapter_opencode_1::agent_host::adapters::opencode::normalize::{
    CloseChildAgentsScope, NormalizeContext, NormalizeResult, NormalizerSignal, close_live_child_agents, has_live_child_agents,
    normalize_open_code_event, settle_child_survival,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::ProviderListResponse;
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::model_context_limits;
use orq_adapter_opencode_4::agent_host::adapters::opencode::testing::host::create_host_ingestion;
use orq_agent_host_store_1::agent_host::store::tool_output::join_tool_output;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, RuntimeEvent, RuntimeMode};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

const NOW: &str = "2026-09-21T00:00:00.000Z";

fn fixture_names() -> Vec<String> {
    let mut names = rt::fs::sync::readdir(&rt::testing::fixture_path("opencode")).unwrap();
    names.retain(|name| name.ends_with(".ndjson"));
    names.sort();
    assert!(!names.is_empty());
    names
}

fn session_ids(records: &[FixtureRecord]) -> Vec<String> {
    let created = records.iter().filter(|record| record.is_http("POST", |path| path == "/session" || path.starts_with("/session?")));
    created.filter_map(|record| Some(record.data["responseBody"]["id"].as_str()?.to_owned())).collect()
}

/// A thread, and what the capture folded through it emitted.
struct Replay {
    events: Vec<RuntimeEvent>,
    signals: Vec<NormalizerSignal>,
    /// What the capture left behind, so a test can feed frames that follow it.
    state: OpenCodeSessionState,
    ctx: NormalizeContext,
}

#[derive(Default)]
struct ReplayOptions<'a> {
    session_id: Option<&'a str>,
    /// What the server's `limit.context` resolved to for the thread's model.
    context_max_tokens: Option<i64>,
}

fn session_state(thread_id: &str, session_id: &str, context_max_tokens: Option<i64>) -> OpenCodeSessionState {
    create_session_state(CreateSessionStateInput {
        thread_id: thread_id.to_owned(),
        open_code_session_id: session_id.to_owned(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        context_max_tokens,
    })
}

fn counting_context() -> NormalizeContext {
    let counter = Cell::new(0);
    NormalizeContext {
        event_id: Rc::new(move || {
            counter.set(counter.get() + 1);
            format!("evt-{}", counter.get())
        }),
        now_iso: Rc::new(|| NOW.to_owned()),
    }
}

/// Fold one capture as the parent session `session_id`: the runtime opens a turn on `prompt_async` and settles it on the first idle signal.
fn replay_with(name: &str, options: ReplayOptions<'_>) -> Replay {
    let records = read_fixture(name);
    let first = session_ids(&records).into_iter().next();
    let parent = options.session_id.map(str::to_owned).or(first).unwrap_or_else(|| "ses_unknown".to_owned());
    let mut state = session_state("thread-1", &parent, options.context_max_tokens);
    let ctx = counting_context();
    let (mut events, mut signals, mut turn_seq) = (vec![], vec![], 0);

    // The runtime's half, again: `send_turn` claims the prompt it mints before it submits it, so no reply to it is ever taken for one the server
    // wrote itself; and a blocking `/command` is recorded only when it returns, after the frames of its reply (fixture 11).
    let prompts = |record: &FixtureRecord| {
        record.is_http("POST", |path| (path.contains("/prompt_async") || path.contains("/command")) && path.contains(&parent))
    };
    let message_id = |record: &FixtureRecord| record.data["requestBody"]["messageID"].as_str().map(str::to_owned);
    for record in records.iter().filter(|record| prompts(record)) {
        if let Some(id) = message_id(record) {
            claim_prompt(&mut state, &id);
        }
    }

    // And `compact()` holds `host_compacting` up while its `summarize` runs. That request too is recorded only when it returns (fixture 09), so the
    // flag goes up at its own first frame (its prompt's manual `compaction` part) and down at its record.
    let summarizes = |record: &FixtureRecord| record.is_http("POST", |path| path.contains("/summarize") && path.contains(&parent));
    let mut summarizing = records.iter().filter(|record| summarizes(record)).count();

    for record in &records {
        if summarizes(record) {
            state.host_compacting = false;
            summarizing -= 1;
        }
        // The runtime's half: a submitted prompt opens a turn.
        if prompts(record) {
            turn_seq += 1;
            state.active_turn_id = Some(format!("turn-{turn_seq}"));
            state.prompt_generation += 1;
            let mut usage = make_turn_token_usage_accumulator();
            usage.prompt_message_ids.extend(message_id(record));
            state.turn_token_usage = Some(usage);
        }
        if record.kind != "sse" {
            continue;
        }
        let Some(raw) = as_raw_event(&record.data) else { continue };
        let part = &record.data["properties"]["part"];
        if summarizing > 0 && part["type"] == "compaction" && part["auto"] == false && part["sessionID"] == *parent {
            state.host_compacting = true;
        }
        let result = normalize_open_code_event(&mut state, &raw, &ctx);
        events.extend(result.events);
        // Machine (2)/(3) live in `session.rs`; here the turn simply settles.
        if result.signals.iter().any(|signal| matches!(signal, NormalizerSignal::StatusIdle { .. } | NormalizerSignal::SessionIdle { .. })) {
            state.active_turn_id = None;
            state.turn_token_usage = None;
        }
        signals.extend(result.signals);
    }
    Replay { events, signals, state, ctx }
}

fn replay(name: &str) -> Replay {
    replay_with(name, ReplayOptions::default())
}

fn replay_as(name: &str, session_id: &str) -> Replay {
    replay_with(name, ReplayOptions { session_id: Some(session_id), ..Default::default() })
}

/// A fresh thread on the upstream session `session_id`, with a turn running.
fn live_session(session_id: &str) -> Replay {
    let mut state = session_state("thread-1", session_id, None);
    state.active_turn_id = Some("turn-1".to_owned());
    Replay { events: vec![], signals: vec![], state, ctx: counting_context() }
}

impl Replay {
    fn normalize(&mut self, frame: &OpenCodeRawEvent) -> NormalizeResult {
        normalize_open_code_event(&mut self.state, frame, &self.ctx)
    }

    /// Feed frames on after a replay, on its state and its id counter. One list per frame, so a test can say WHICH frame emitted an event.
    fn feed_each(&mut self, frames: &[OpenCodeRawEvent]) -> Vec<Vec<RuntimeEvent>> {
        frames.iter().map(|frame| self.normalize(frame).events).collect()
    }

    /// `feed(…).flat()`.
    fn feed(&mut self, frames: &[OpenCodeRawEvent]) -> Vec<RuntimeEvent> {
        self.feed_each(frames).concat()
    }

    fn turn(&mut self, turn_id: &str) {
        self.state.active_turn_id = Some(turn_id.to_owned());
    }

    /// `closeLiveChildAgents(state, ctx, "interrupted")`.
    fn interrupt_children(&mut self) -> Vec<RuntimeEvent> {
        close_live_child_agents(&mut self.state, &self.ctx, Some("interrupted"), CloseChildAgentsScope::All)
    }

    /// The check of the `child-reports-run` signal `frame` raises.
    fn reported_run(&mut self, frame: &OpenCodeRawEvent) -> i64 {
        let signals = self.normalize(frame).signals;
        let check = signals.iter().find_map(|signal| match signal {
            NormalizerSignal::ChildReportsRun { check_id, .. } => Some(*check_id),
            _ => None,
        });
        check.unwrap_or_else(|| panic!("no child-reports-run in {signals:?}"))
    }

    /// The server says the child whose run check `check_id` asks about runs on.
    fn runs_on(&mut self, child_id: &str, check_id: i64) -> Vec<RuntimeEvent> {
        settle_child_survival(&mut self.state, child_id, check_id, true, &self.ctx)
    }
}

/// Frames in a list literal: one of them, or several to be spread.
trait Frames {
    fn add_to(&self, frames: &mut Vec<OpenCodeRawEvent>);
}
impl Frames for OpenCodeRawEvent {
    fn add_to(&self, frames: &mut Vec<OpenCodeRawEvent>) {
        frames.push(self.clone());
    }
}
impl Frames for [OpenCodeRawEvent] {
    fn add_to(&self, frames: &mut Vec<OpenCodeRawEvent>) {
        frames.extend_from_slice(self);
    }
}
macro_rules! frames {
    ($($frame:expr),* $(,)?) => {{
        let mut frames: Vec<OpenCodeRawEvent> = vec![];
        $($frame.add_to(&mut frames);)*
        frames
    }};
}

fn frame(value: Value) -> OpenCodeRawEvent {
    as_raw_event(&value).unwrap()
}

/// `payload` has no such key: `"key" in payload` is false.
fn lacks(event: &Value, key: &str) -> bool {
    event["payload"].as_object().unwrap().get(key).is_none()
}

/// Run runtime events through the host's REAL ingestion and fold what it writes with the real thread fold: the log's events, and the roster the
/// user reads.
async fn through_host(events: &[RuntimeEvent]) -> (Vec<Rc<DomainEvent>>, Vec<Value>) {
    let host = create_host_ingestion();
    host.ingest(events).await.unwrap();
    let roster = host.fold().roster.iter().map(|row| rt::json::to_value(&**row)).collect();
    (host.log().into_iter().map(Rc::new).collect(), roster)
}

/// A roster row, by its id.
fn agent<'a>(roster: &'a [Value], id: &str) -> &'a Value {
    roster.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("no {id} in the roster"))
}

/// The session reads live: what the roster needs to take a row for running.
fn session_ready() -> RuntimeEvent {
    rt::json::from_value(json!({
        "eventId": "evt-live",
        "threadId": "thread-1",
        "createdAt": NOW,
        "providerRefs": { "providerTurnId": "ses_parent" },
        "type": "session.state.changed",
        "payload": { "state": "ready" }
    }))
    .unwrap()
}

// --- Captured frame compatibility ---

/// no capture produces a runtime.warning for a known-ignored frame
#[test]
fn no_capture_warns_for_a_known_ignored_frame() {
    for name in fixture_names() {
        let warnings = of_type(&replay(&name).events, "runtime.warning");
        assert_eq!(column(&warnings, "payload.message"), json!([]), "{name} warned about a known frame");
    }
}

/// an unrecognised frame takes the fallback rather than a catch-all drop
#[test]
fn unrecognised_frame_takes_the_fallback() {
    let mut run = live_session("ses_1");
    run.state.active_turn_id = None;
    let raw = frame(json!({ "type": "session.next.text.delta.v9", "properties": { "sessionID": "ses_1", "delta": "x" } }));
    let result = run.normalize(&raw);
    assert_eq!(types(&result.events), ["runtime.warning"]);
    let message = &of_type(&result.events, "runtime.warning")[0]["payload"]["message"];
    assert!(message.as_str().unwrap().contains("unknown event 'session.next.text.delta.v9'"));
}

/// a warning about an unknown event never carries the secrets the event holds
#[test]
fn a_warning_never_carries_the_events_secrets() {
    let mut run = live_session("ses_1");
    let retry = json!({ "type": "retry", "attempt": 2, "message": "busy", "headers": { "plain": "orq-secret-3" } });
    let error = |cookie: &str| json!({ "name": "APIError", "data": { "message": "down", "responseHeaders": { "set-cookie": cookie } } });
    let frames = [
        json!({ "type": "session.next.future.v9", "properties": { "sessionID": "ses_1", "env": { "PLAIN": "orq-secret-1" } } }),
        json!({ "type": "session.updated", "properties": { "sessionID": "ses_1", "apiKey": "orq-secret-2" } }),
        json!({ "type": "session.status", "properties": { "sessionID": "ses_1", "status": retry } }),
        json!({ "type": "session.error", "properties": { "sessionID": "ses_1", "error": error("orq-secret-4") } }),
    ];
    let events: Vec<_> = frames.into_iter().flat_map(|raw| run.normalize(&frame(raw)).events).collect();
    let expected = json!([
        { "sessionID": "ses_1", "env": { "PLAIN": "[redacted]" } },
        { "sessionID": "ses_1", "apiKey": "[redacted]" },
        { "type": "retry", "attempt": 2, "message": "busy", "headers": { "plain": "[redacted]" } },
    ]);
    assert_eq!(column(&of_type(&events, "runtime.warning"), "payload.detail"), expected);
    assert_eq!(column(&of_type(&events, "runtime.error"), "payload.detail"), json!([error("[redacted]")]));
}

/// a re-stated title is mirrored once, not on every session.updated
#[test]
fn restated_title_is_mirrored_once() {
    let mut run = live_session("ses_1");
    run.state.active_turn_id = None;
    let titled = |title: &str| {
        frame(json!({ "type": "session.updated", "properties": { "sessionID": "ses_1", "info": { "id": "ses_1", "title": title } } }))
    };
    let smoke = titled("orquester smoke");
    let [first, second, third] = [0, 1, 2].map(|_| run.normalize(&smoke).events);
    assert_eq!(types(&first), ["thread.metadata.updated"]);
    assert_eq!(second, []);
    assert_eq!(third, []);
    assert_eq!(types(&run.normalize(&titled("renamed")).events), ["thread.metadata.updated"]);
}

/// server.heartbeat is known and silent
#[test]
fn server_heartbeat_is_known_and_silent() {
    let mut run = live_session("ses_1");
    run.state.active_turn_id = None;
    let result = run.normalize(&frame(json!({ "type": "server.heartbeat", "properties": {} })));
    assert_eq!(result.events, []);
    assert_eq!(result.signals, []);
}

// --- Per-fixture behaviour ---

/// 02: text arrives as deltas and the closing snapshot emits nothing extra
#[test]
fn f02_text_arrives_as_deltas() {
    let events = replay("02-session-create-and-plain-text-turn.ndjson").events;
    let deltas = of_type(&events, "content.delta");
    assert_eq!(
        rows(&deltas, &["payload.delta", "payload.streamKind"]),
        json!([["hello", "assistant_text"], [" world", "assistant_text"]])
    );
    let mut completed = of_type(&events, "item.completed");
    completed.retain(|event| event["payload"]["itemType"] == "assistant_message");
    assert_eq!(column(&completed, "payload.detail"), json!(["hello world"]));
}

/// 03: a permission ask opens a card whose workspace option names the widened pattern
#[test]
fn f03_permission_ask_opens_a_card() {
    let events = replay("03-permission-ask-reply-once.ndjson").events;
    let opened = of_type(&events, "request.opened");
    assert_eq!(opened.len(), 1);
    let payload = &opened[0]["payload"];
    assert_eq!(payload["requestType"], "command_execution_approval");
    assert_eq!(payload["dismissible"], false);
    assert_eq!(payload["detail"], "echo hi");
    let options = payload["options"].as_array().unwrap();
    let workspace = options.iter().find(|option| option["decision"] == "acceptForSession").unwrap();
    assert_eq!(workspace["label"], "Allow for workspace");
    let warning = workspace["warning"].as_str().unwrap();
    assert!(warning.contains("echo *"), "{warning}");
    assert!(warning.contains("every OpenCode session in this workspace"), "{warning}");
    assert_eq!(column(options, "decision"), json!(["accept", "acceptForSession", "decline", "cancel"]));

    assert_eq!(column(&of_type(&events, "request.resolved"), "payload.decision"), json!(["accept"]));
}

/// 03: the bash tool part runs its whole pending -> running -> completed lifecycle
#[test]
fn f03_bash_tool_part_runs_its_whole_lifecycle() {
    let events = replay("03-permission-ask-reply-once.ndjson").events;
    let tool_events: Vec<Value> = item_rows(&events).into_iter().filter(|event| event["payload"]["itemType"] == "command_execution").collect();
    assert!(tool_events.len() >= 3, "expected the full tool lifecycle");
    assert_eq!(tool_events[0]["type"], "item.started");
    let last = tool_events.last().unwrap();
    assert_eq!(last["type"], "item.completed");
    assert_eq!(last["payload"]["status"], "completed");
    assert_eq!(last["payload"]["detail"], "hi\n");
    assert_eq!(last["payload"]["data"]["command"], "echo hi");
    assert_eq!(last["payload"]["data"]["toolUseId"], "tool_bash_hUFbWmc0v5dvHJZ6lgfR");
}

/// The `item.started`, `item.updated` and `item.completed` events, as they were emitted.
fn item_rows(events: &[RuntimeEvent]) -> Vec<Value> {
    let kinds = ["item.started", "item.updated", "item.completed"];
    events.iter().map(rt::json::to_value).filter(|event| kinds.iter().any(|kind| event["type"] == *kind)).collect()
}

/// 04: reject maps to decline and always maps to acceptForSession
#[test]
fn f04_reject_and_always_map_to_their_decisions() {
    let events = replay(BASH_FIXTURE).events;
    let decisions = column(&of_type(&events, "request.resolved"), "payload.decision");
    let decisions = decisions.as_array().unwrap();
    assert!(decisions.contains(&json!("decline")), "saw {decisions:?}");
    assert!(decisions.contains(&json!("acceptForSession")), "saw {decisions:?}");
}

/// 05: a question opens with normalised ids and resolves with the chosen label
#[test]
fn f05_question_opens_and_resolves() {
    let events = replay("05-question-asked-reply-and-reject.ndjson").events;
    let asked = of_type(&events, "user-input.requested");
    assert!(!asked.is_empty());
    let questions = asked[0]["payload"]["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["id"], "question-0-colour-preference");
    assert_eq!(questions[0]["question"], "Which colour do you prefer?");
    assert_eq!(column(questions[0]["options"].as_array().unwrap(), "label"), json!(["Red", "Blue"]));
    assert_eq!(asked[0]["payload"]["dismissible"], false);

    let resolved = of_type(&events, "user-input.resolved");
    assert!(!resolved.is_empty());
    assert_eq!(resolved[0]["payload"]["answers"], json!({ "question-0-colour-preference": "red" }));
}

/// 05: a rejected question resolves with no answers
#[test]
fn f05_rejected_question_resolves_with_no_answers() {
    let name = "05-question-asked-reply-and-reject.ndjson";
    let ids = session_ids(&read_fixture(name));
    let run = replay_with(name, ReplayOptions { session_id: ids.get(1).map(String::as_str), ..Default::default() });
    let resolved = of_type(&run.events, "user-input.resolved");
    assert!(!resolved.is_empty());
    assert_eq!(resolved.last().unwrap()["payload"]["answers"], json!({}));
}

/// 07: todos become a plan, and `field:"text"` deltas on a reasoning part stream as reasoning
#[test]
fn f07_todos_become_a_plan_and_reasoning_streams_as_reasoning() {
    let events = replay("07-todo-updated.ndjson").events;
    let plans = of_type(&events, "turn.plan.updated");
    assert!(!plans.is_empty(), "expected turn.plan.updated");
    let steps = plans.last().unwrap()["payload"]["plan"].as_array().unwrap();
    assert!(!steps.is_empty());
    for step in steps {
        assert!(["pending", "inProgress", "completed"].contains(&step["status"].as_str().unwrap()));
        assert!(!step["step"].as_str().unwrap().is_empty());
    }
    let deltas = of_type(&events, "content.delta");
    assert!(
        deltas.iter().any(|event| event["payload"]["streamKind"] == "reasoning_text"),
        "a `field:\"text\"` delta on a reasoning part must stream as reasoning_text"
    );
}

/// 08: an `agent: "plan"` turn emits no proposal event of any kind
#[test]
fn f08_plan_agent_turn_emits_no_proposal() {
    let types = types(&replay("08-agent-plan-turn.ndjson").events);
    assert!(!types.iter().any(|kind| kind == "turn.proposed.delta" || kind == "turn.proposed.completed"));
    // It is an ordinary turn: text still streams.
    assert!(types.iter().any(|kind| kind == "content.delta"));
}

/// 09: session.compacted becomes thread.state.changed {compacted}
#[test]
fn f09_session_compacted_becomes_a_thread_state() {
    let events = replay("09-summarize-idle-and-while-busy.ndjson").events;
    let mut compacted = of_type(&events, "thread.state.changed");
    compacted.retain(|event| event["payload"]["state"] == "compacted");
    assert!(!compacted.is_empty());
    // The event carries only `{sessionID}`: no before/after token counts exist.
    assert!(lacks(&compacted[0], "beforeTokens"));
    assert!(lacks(&compacted[0], "afterTokens"));
}

/// 11: command.executed becomes a completed activity row
#[test]
fn f11_command_executed_becomes_a_completed_row() {
    let events = replay("11-slash-command-via-session-command.ndjson").events;
    let mut rows = of_type(&events, "item.completed");
    rows.retain(|event| event["payload"]["title"] == "/fixture");
    assert_eq!(column(&rows, "payload.detail"), json!(["hello there"]));
}

/// 12: a co-tenant session's frames are dropped, not mixed into this thread
#[test]
fn f12_co_tenant_frames_are_dropped() {
    let ids = session_ids(&read_fixture(CHILD_FIXTURE));
    let (session_a, session_b) = (&ids[0], &ids[1]);
    let (a, b) = (replay_as(CHILD_FIXTURE, session_a), replay_as(CHILD_FIXTURE, session_b));
    assert!(!a.events.is_empty() && !b.events.is_empty());
    // Each fold only ever saw its own session: no emitted event carries the other session's id anywhere in the raw frame it was decoded from.
    for (events, other) in [(&a.events, session_b), (&b.events, session_a)] {
        for event in events {
            assert!(!rt::json::stringify(&event.raw).contains(other.as_str()), "a fold leaked a frame of {other}");
        }
    }
}

const CHILD_FIXTURE: &str = "12-two-sessions-one-server-and-a-child-session.ndjson";
const CHILD_SESSION_ID: &str = "ses_f3dfd3d8fffeHrM6kT1FcC9I6q";
/// What the child answered: the parent `task` part's output (line 180) inside the `<task id="…" state="completed"><task_result>` envelope the tool
/// wraps it in for the parent's model.
const CHILD_RESULT: &str = "The files in the current directory are:\n\n- README.md\n- a.ts";

/// Fixture 12's third session: the one with a child.
fn child_parent() -> String {
    session_ids(&read_fixture(CHILD_FIXTURE)).remove(2)
}

fn replay_child_parent() -> Replay {
    replay_as(CHILD_FIXTURE, &child_parent())
}

/// Ids (or any text) of a capture's frames, and what stands in for each.
type Renames<'a> = &'a [(&'a str, &'a str)];

/// A capture's frames by their 1-based line, with every id in `renames` swapped: the shapes stay verbatim 1.18.5, only the correlation handles are
/// new.
fn fixture_frames<const N: usize>(name: &str, lines: [usize; N], renames: Renames<'_>) -> [OpenCodeRawEvent; N] {
    let records = read_fixture(name);
    lines.map(|line| {
        let record = &records[line - 1];
        assert_eq!(record.kind, "sse", "line {line} is an SSE frame");
        let text = renames.iter().fold(rt::json::stringify(&record.data), |text, (from, to)| text.replace(from, to));
        as_raw_event(&rt::json::parse(&text).unwrap()).unwrap_or_else(|| panic!("line {line} decodes"))
    })
}

fn child_fixture_frames<const N: usize>(lines: [usize; N], renames: Renames<'_>) -> [OpenCodeRawEvent; N] {
    fixture_frames(CHILD_FIXTURE, lines, renames)
}

/// The capture's launching call: the parent's `task` part for the child.
const CHILD_LAUNCH_CALL: &str = "call_107260";

struct ResumeFrames {
    pending: OpenCodeRawEvent,
    running: OpenCodeRawEvent,
    /// Busy, then a `bash` call's pending → running → completed.
    work: [OpenCodeRawEvent; 6],
    /// Busy → idle, then `session.idle`: the child's own settle.
    settle: [OpenCodeRawEvent; 3],
    completed: OpenCodeRawEvent,
}

/// A `task_id` resume of fixture 12's child, as opencode's `TaskTool` runs one (read from 1.18.32's source, not captured; fixtures README
/// observation 26): **no** `session.created`, because the tool re-prompts the session `task_id` names rather than creating one, and a new `task`
/// part whose `running` frame names that child before the child's own frames begin. Cloned from the capture's lines 140/142/180 (the part), 148 and
/// 156-160 (busy, then one `bash` call) and 177-179 (the settle), with every call, part and message id new, and any text in `edits` swapped too (the
/// answer, say).
fn resume_frames(call_id: &str, edits: Renames<'_>) -> ResumeFrames {
    let ids = ["prt_", "msg_parent_", "call_bash_", "prt_bash_", "msg_child_"].map(|prefix| format!("{prefix}{call_id}"));
    let mut renames = vec![
        (CHILD_LAUNCH_CALL, call_id),
        ("prt_0c202c25e001GFB7AW0OKeLoLz", &ids[0]),
        ("msg_0c202b215001elzGd6pT1U41EE", &ids[1]),
        ("call_174911", &ids[2]),
        ("prt_0c202c732001AGeN2DzE72amve", &ids[3]),
        ("msg_0c202c2b2001xGlEiTF0IJjyd6", &ids[4]),
    ];
    renames.extend_from_slice(edits);
    let [pending, running, completed] = child_fixture_frames([140, 142, 180], &renames);
    let work = child_fixture_frames([148, 156, 157, 158, 159, 160], &renames);
    ResumeFrames { pending, running, work, settle: child_fixture_frames([177, 178, 179], &renames), completed }
}

/// `frame` with its part changed by `edit`.
fn with_part(frame: &OpenCodeRawEvent, edit: impl FnOnce(&mut Value)) -> OpenCodeRawEvent {
    let mut copy = frame.clone();
    let part = copy.properties.as_mut().and_then(|properties| properties.get_mut("part"));
    edit(part.expect("the frame has a part"));
    copy
}

/// `frame` with the state of its part changed by `edit`.
fn with_state(frame: &OpenCodeRawEvent, edit: impl FnOnce(&mut Value)) -> OpenCodeRawEvent {
    with_part(frame, |part| edit(&mut part["state"]))
}

/// A `task` part frame as 1.18.32 reports a call it runs in the BACKGROUND (read from its `TaskTool` source): `metadata.background: true`, and on
/// the `completed` frame (which arrives at once, while the child works on) a `jobId` and an output whose `state` is still `running`.
fn in_background_saying(frame: &OpenCodeRawEvent, summary: &str) -> OpenCodeRawEvent {
    with_state(frame, |state| {
        let child_id = state["metadata"]["sessionId"].as_str().unwrap().to_owned();
        state["metadata"]["background"] = true.into();
        if state["status"] == "completed" {
            state["metadata"]["jobId"] = child_id.clone().into();
            let lines = [
                &format!("<task id=\"{child_id}\" state=\"running\">"),
                &format!("<summary>{summary}</summary>"),
                "<task_result>",
                "The task is still working in the background.",
                "</task_result>",
                "</task>",
            ];
            state["output"] = lines.join("\n").into();
        }
    })
}

fn in_background(frame: &OpenCodeRawEvent) -> OpenCodeRawEvent {
    in_background_saying(frame, "Background task started")
}

/// The events whose `type` begins with `task.`, as JSON.
fn task_events(events: &[RuntimeEvent]) -> Vec<Value> {
    events.iter().map(rt::json::to_value).filter(|event| event["type"].as_str().unwrap().starts_with("task.")).collect()
}

/// The task rows among `events`, as `type:status` (status only where set).
fn task_rows(events: &[RuntimeEvent]) -> Vec<String> {
    let row = |event: &Value| {
        let kind = event["type"].as_str().unwrap();
        event["payload"].get("status").map_or_else(|| kind.to_owned(), |status| format!("{kind}:{}", status.as_str().unwrap()))
    };
    task_events(events).iter().map(row).collect()
}

const NO_ROWS: [&str; 0] = [];

/// 12: a child session is a roster task: one start, one end, then the run's result
#[test]
fn f12_child_session_is_a_roster_task() {
    let events = replay_child_parent().events;
    let started = of_type(&events, "task.started");
    assert_eq!(started.len(), 1, "exactly one subagent ran in this capture");
    let start = &started[0];
    assert_eq!(start["payload"]["taskId"], CHILD_SESSION_ID, "the task id IS the child session id");
    assert_eq!(start["payload"]["agentId"], CHILD_SESSION_ID);
    assert_eq!(start["agentId"], CHILD_SESSION_ID, "and it is stamped on the envelope too");
    assert_eq!(start["payload"]["taskType"], "subagent");
    assert_eq!(start["payload"]["toolUseId"], CHILD_LAUNCH_CALL);
    // The child's own `session.idle` (line 179) ends the run; the parent's part that follows it (line 180) adds the result to that end, and ends
    // nothing.
    let completed = of_type(&events, "task.completed");
    assert_eq!(rows(&completed, &["payload.status", "payload.summary"]), json!([["completed", null], ["completed", CHILD_RESULT]]));
    for event in &completed {
        assert_eq!(event["payload"]["taskId"], CHILD_SESSION_ID);
        assert_eq!(event["payload"]["toolUseId"], CHILD_LAUNCH_CALL, "one run, the capture's own");
    }
}

/// 12: every task row repeats the whole linkage, and never stamps agentKind
#[test]
fn f12_every_task_row_repeats_the_whole_linkage() {
    let mut rows = task_events(&replay_child_parent().events);
    let kinds = ["task.started", "task.progress", "task.updated", "task.completed"];
    rows.retain(|row| kinds.iter().any(|kind| row["type"] == *kind));
    assert!(rows.len() >= 4, "expected a full task lifecycle, saw {} rows", rows.len());
    for row in &rows {
        // linkage on EVERY row, so a fold can rebuild an agent whose start row aged out of activity retention.
        let (kind, payload) = (&row["type"], &row["payload"]);
        assert_eq!(payload["taskId"], CHILD_SESSION_ID, "{kind}");
        assert_eq!(payload["agentId"], CHILD_SESSION_ID, "{kind}");
        assert_eq!(payload["taskType"], "subagent", "{kind}");
        assert!(payload["title"].as_str().is_some_and(|title| !title.is_empty()), "{kind}");
        // The host stamps `agentKind` at ingestion and does not trust the provider.
        assert!(lacks(row, "agentKind"), "{kind}");
    }
}

/// 12: the parent's `task` tool part supplies the role, the model and the tool call
#[test]
fn f12_task_part_supplies_role_model_and_call() {
    let events = replay_child_parent().events;
    let rows = [of_type(&events, "task.progress"), of_type(&events, "task.completed")].concat();
    let enriched = rows.iter().find(|row| !lacks(row, "role")).expect("the running task part carries metadata.sessionId");
    assert_eq!(enriched["payload"]["role"], "explore");
    assert_eq!(enriched["payload"]["model"], "openrouter/google/gemini-3.1-flash-lite");
    assert_eq!(enriched["payload"]["toolUseId"], "call_107260");
    // The session's title, less the "(@explore subagent)" the role already says.
    assert_eq!(enriched["payload"]["title"], "list files");
}

/// 12: the child's own tool work reaches the roster as progress
#[test]
fn f12_child_tool_work_reaches_the_roster() {
    let events = replay_child_parent().events;
    let mut with_tool = of_type(&events, "task.progress");
    with_tool.retain(|event| !lacks(event, "lastToolName"));
    assert!(!with_tool.is_empty(), "the child ran `bash`; the roster must say so");
    assert_eq!(with_tool[0]["payload"]["lastToolName"], "bash");
    assert_eq!(with_tool[0]["payload"]["status"], "running");

    // Its status transitions land as non-terminal patches.
    let updated = of_type(&events, "task.updated");
    assert!(updated.iter().any(|event| event["payload"]["status"] == "running"), "saw {updated:?}");
}

/// 12: the child's own steps are its roster usage, and never the parent's meter
#[test]
fn f12_child_steps_are_its_roster_usage() {
    let mut usages = of_type(&replay_child_parent().events, "task.progress");
    usages.retain(|event| !lacks(event, "usage"));
    // The child's two `step-finish` parts (lines 161 and 174), summed once each however often a part is restated.
    assert_eq!(
        usages.last().unwrap()["payload"]["usage"],
        json!({
            "totalTokens": 3538 + 3585,
            "inputTokens": 3454 + 3544,
            "cachedInputTokens": 0,
            "outputTokens": 16 + 68 + 18 + 23,
            "reasoningOutputTokens": 68 + 23,
            "toolUses": 1
        })
    );
}

/// 12: a child's items and text are stamped with agentId; the parent's are not
#[test]
fn f12_child_items_and_text_are_stamped() {
    let events = replay_child_parent().events;
    let items = item_rows(&events);
    let child_items: Vec<&Value> = items.iter().filter(|event| event["agentId"] == CHILD_SESSION_ID).collect();
    assert!(!child_items.is_empty(), "the child's `ls -F` must be attributable");
    assert!(items.iter().any(|event| event.get("agentId").is_none()), "the parent's own `task` row stays on the timeline");
    for event in child_items {
        // Both places: the envelope for the re-homing, the payload for the fold.
        assert_eq!(event["payload"]["agentId"], CHILD_SESSION_ID);
    }

    let mut child_text = of_type(&events, "content.delta");
    child_text.retain(|event| event["agentId"] == CHILD_SESSION_ID && event["payload"]["streamKind"] == "assistant_text");
    assert!(!child_text.is_empty(), "the child's answer must not land in the parent timeline");
    assert!(
        child_text.iter().any(|event| event["payload"]["delta"].as_str().unwrap().contains("README.md")),
        "the subagent's reply is what it found"
    );
}

/// 12: the parent's own `task` row still renders as a collab-agent call
#[test]
fn f12_parent_task_row_is_a_collab_agent_call() {
    let items = item_rows(&replay_child_parent().events);
    assert!(items.iter().any(|event| event["payload"]["itemType"] == "collab_agent_tool_call" && event.get("agentId").is_none()));
}

/// 12: a child's step-finish tokens never reach the parent turn's usage summary
#[test]
fn f12_child_tokens_never_reach_the_parent_turn_usage() {
    let mut run = fresh_child_parent();
    run.state.turn_token_usage = Some(make_turn_token_usage_accumulator());
    run.feed(&child_fixture_frames([141, 142, 148, 161, 174], &[]));
    assert_eq!(
        rt::json::to_value(&take_turn_token_usage(&mut run.state, true)),
        json!({ "usageStatus": "unavailable", "usageScope": "main_agent", "hasSubagents": true })
    );
}

// --- A child resumed with `task_id` launches again (fixtures README obs. 26) ---

/// a `task_id` resume of a settled child launches it again, and its own idle settles it
#[test]
fn task_id_resume_launches_the_child_again() {
    let mut run = replay_child_parent();
    // The runtime opens the parent's next turn on its prompt.
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    let frames = frames![resume.pending, resume.running, resume.work, resume.settle, resume.completed];
    let per_frame = run.feed_each(&frames);
    let events = per_frame.concat();
    let of = |frame: &OpenCodeRawEvent| &per_frame[frames.iter().position(|other| other == frame).unwrap()];

    let started = of_type(&events, "task.started");
    assert_eq!(started.len(), 1, "exactly one new start");
    let start = &started[0];
    assert_eq!(start["payload"]["taskId"], CHILD_SESSION_ID);
    assert_eq!(start["payload"]["toolUseId"], "call_resume", "naming the new call");
    let first_of_child = events.iter().find(|event| event.agent_id.as_deref() == Some(CHILD_SESSION_ID)).unwrap();
    assert_eq!(rt::json::to_value(first_of_child), *start, "before any row of the run the child owns");
    assert_eq!(of_type(of(&resume.running), "task.started"), started, "emitted by the part that names the child");

    let rows_seen = task_rows(&events);
    assert_eq!(rows_seen[0], "task.started");
    let updates: Vec<&String> = rows_seen.iter().filter(|row| row.starts_with("task.updated")).collect();
    assert_eq!(updates, ["task.updated:running", "task.updated:idle"]);
    assert_eq!(rows_seen.last().unwrap(), "task.completed:completed");
    let ended = |events: &[RuntimeEvent]| rows(&of_type(events, "task.completed"), &["payload.status", "payload.summary"]);
    assert_eq!(ended(of(&resume.settle[2])), json!([["completed", null]]), "settled by the child's own session.idle");
    // The part's own end ends nothing: it gives the run its result.
    assert_eq!(ended(per_frame.last().unwrap()), json!([["completed", CHILD_RESULT]]));
    for event in task_events(&events) {
        assert_eq!(event["payload"]["toolUseId"], "call_resume", "{}", event["type"]);
    }
}

/// after a relaunch, a stale part of the previous call is neither a run nor its end
#[test]
fn stale_part_of_the_previous_call_is_nothing() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work]);

    // The capture's own frames of the call that launched the FIRST run.
    let stale = run.feed(&child_fixture_frames([147, 180], &[]));
    assert_eq!(task_rows(&stale), NO_ROWS);

    // The relaunched run is still live: its own idle settles it, under the call that launched it.
    let ends = of_type(&run.feed(&resume.settle), "task.completed");
    assert_eq!(column(&ends, "payload.toolUseId"), json!(["call_resume"]));
}

/// a second call on a LIVE child is not a relaunch, and its end does not settle it
#[test]
fn second_call_on_a_live_child_is_not_a_relaunch() {
    // 1.18.32's `TaskTool` hands a call naming a child that is still working to the child's running job ("Background task updated") and answers at
    // once.
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work]);

    let extend = resume_frames("call_extend", &[]);
    let extra = run.feed(&frames![extend.pending, extend.running, in_background_saying(&extend.completed, "Background task updated")]);
    assert_eq!(task_rows(&extra), NO_ROWS);

    let ends = of_type(&run.feed(&resume.settle), "task.completed");
    assert_eq!(column(&ends, "payload.toolUseId"), json!(["call_resume"]), "the run keeps its launching call");
}

/// once a relaunched run settled, a late frame of ANY earlier call is stale
#[test]
fn late_frame_of_any_earlier_call_is_stale() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work]);
    // A second call while the child works: handed to its running job.
    let extend = resume_frames("call_extend", &[]);
    run.feed(&frames![extend.pending, extend.running]);
    run.feed(&frames![resume.settle, resume.completed]);

    // Late live frames of the capture's own launching call (line 147), and of the call handed over while the child worked: a settled child and a
    // live part, but neither call is new.
    let late = run.feed(&frames![child_fixture_frames([147], &[]), extend.running]);
    assert_eq!(task_rows(&late), NO_ROWS);
}

/// a child's title change is a progress row; a re-stated title is not (observation 19)
#[test]
fn child_title_change_is_a_progress_row() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work]);

    // The capture's `session.updated` for the child (line 143), retitled.
    let retitled = child_fixture_frames([143], &[("list files (@explore subagent)", "list hidden files (@explore subagent)")]);
    let changed = of_type(&run.feed(&retitled), "task.progress");
    assert_eq!(rows(&changed, &["payload.summary", "payload.title"]), json!([["list hidden files (@explore subagent)", "list hidden files"]]));
    assert_eq!(task_rows(&run.feed(&retitled)), NO_ROWS, "re-stated, it is not a change");
}

/// a task part answered in the background does not settle the child it launched
#[test]
fn background_part_does_not_settle_its_child() {
    // `background: true` (OPENCODE_EXPERIMENTAL_BACKGROUND_SUBAGENTS) ends the part at once, while the child works on: the child's own idle settles
    // it.
    let mut run = replay_child_parent();
    run.turn("turn-background");
    let [pending, created, running, completed] = child_fixture_frames([140, 141, 142, 180], BACKGROUND_RENAMES);
    let launch = run.feed(&[pending, created, in_background(&running), in_background(&completed)]);
    assert_eq!(task_rows(&launch), ["task.started", "task.progress:running"]);
    assert_eq!(of_type(&launch, "task.started")[0]["payload"]["toolUseId"], "call_background");

    let idle = run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    assert_eq!(task_rows(&idle), ["task.completed:completed"]);
    // Its part's answer said the child was still working: never the run's result.
    assert_eq!(task_rows(&run.feed(&[in_background(&completed)])), NO_ROWS);
}

// --- A run's result: the parent part that settles after the child's own idle ---

/// A parent `task` part frame turned into its `error` state, as the tool fails.
fn errored_part(frame: &OpenCodeRawEvent, error: &str) -> OpenCodeRawEvent {
    with_state(frame, |state| {
        let state = state.as_object_mut().unwrap();
        state.shift_remove("output");
        state.shift_remove("title");
        state.insert("status".to_owned(), "error".into());
        state.insert("error".to_owned(), error.into());
    })
}

/// a run gets its result once: the same part again adds nothing
#[test]
fn run_gets_its_result_once() {
    let mut run = replay_child_parent();
    assert_eq!(task_rows(&run.feed(&child_fixture_frames([180], &[]))), NO_ROWS);
}

/// a resumed run's result is its own; a late part of the first call adds nothing
#[rt::test]
async fn resumed_run_result_is_its_own() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[("The files in the current directory are:", "On a second look, the files are:")]);
    let second = "On a second look, the files are:\n\n- README.md\n- a.ts";
    let per_frame = run.feed_each(&frames![resume.pending, resume.running, resume.work, resume.settle, resume.completed]);
    assert_eq!(
        rows(&of_type(per_frame.last().unwrap(), "task.completed"), &["payload.toolUseId", "payload.summary"]),
        json!([["call_resume", second]])
    );
    let late = run.feed(&child_fixture_frames([180], &[]));
    assert_eq!(task_rows(&late), NO_ROWS, "the first run's part is stale");

    let (_, roster) = through_host(&[run.events, per_frame.concat(), late].concat()).await;
    let child = agent(&roster, CHILD_SESSION_ID);
    assert_eq!(child["status"], "completed");
    assert_eq!(child["activationCount"], 2, "the resumed run");
    assert_eq!(child["result"], second);
}

/// a part that errors after the child's idle gives the run its error, ending nothing
#[test]
fn part_that_errors_after_the_idle_gives_the_run_its_error() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work, resume.settle]);
    let failure = format!("Subagent failed (task_id: {CHILD_SESSION_ID}): the last tool call failed");
    let ends = of_type(&run.feed(&[errored_part(&resume.completed, &failure)]), "task.completed");
    // The run's end is the child's own; the parent's verdict rides it as text.
    assert_eq!(rows(&ends, &["payload.status", "payload.summary", "payload.toolUseId"]), json!([["completed", failure, "call_resume"]]));
}

/// a result is the text inside the task tool's envelope; other output stands as it is
#[test]
fn result_is_the_text_inside_the_envelope() {
    let wrapped = [
        "<task id=\"ses_x\" state=\"completed\">",
        "<summary>Background task completed: list files</summary>",
        "<task_result>",
        "two lines\n</task_result> quoted inside",
        "</task_result>",
        "</task>",
    ]
    .join("\n");
    let unclosed = "<task id=\"ses_x\" state=\"completed\">\nno result";
    for (output, expected) in [
        (Some(wrapped.as_str()), Some("two lines\n</task_result> quoted inside")),
        (Some("plain words"), Some("plain words")),
        (Some(unclosed), Some(unclosed)),
        (None, None),
    ] {
        let mut run = replay_child_parent();
        let resume = resume_frames("call_resume", &[]);
        let completed = with_state(&resume.completed, |state| {
            state.as_object_mut().unwrap().shift_remove("output");
            if let Some(output) = output {
                state["output"] = output.into();
            }
        });
        let events = run.feed(&[resume.pending, resume.running, completed]);
        assert_eq!(column(&of_type(&events, "task.completed"), "payload.summary"), json!([expected]));
    }
}

/// a part that settles BEFORE the child's idle ends the run itself, with its result
#[test]
fn part_that_settles_before_the_idle_ends_the_run() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    let events = run.feed(&frames![resume.pending, resume.running, resume.work, resume.completed, resume.settle]);
    assert_eq!(
        rows(&of_type(&events, "task.completed"), &["payload.status", "payload.summary"]),
        json!([["completed", CHILD_RESULT]]),
        "one end, the part's, and the idle after it adds nothing"
    );
}

/// A session's own `session.error`, as fixture 13 shapes one.
fn session_error(session_id: &str, name: &str, message: &str) -> OpenCodeRawEvent {
    frame(json!({ "type": "session.error", "properties": { "sessionID": session_id, "error": { "name": name, "data": { "message": message } } } }))
}

/// no result after a run the child's own session.error ended
#[test]
fn no_result_after_a_run_a_session_error_ended() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work]);
    let failed = run.feed(&[session_error(CHILD_SESSION_ID, "UnknownError", "Model not found: x")]);
    assert_eq!(task_rows(&failed), ["task.completed:failed"]);
    // Its error already fills the row; whatever the part then answers adds nothing.
    assert_eq!(task_rows(&run.feed(&frames![resume.settle, resume.completed])), NO_ROWS);
}

fn status_of(session_id: &str, status: &str) -> OpenCodeRawEvent {
    frame(json!({ "type": "session.status", "properties": { "sessionID": session_id, "status": { "type": status } } }))
}

/// A session's `busy`, as its runner says it at the top of a step.
fn busy_of(session_id: &str) -> OpenCodeRawEvent {
    status_of(session_id, "busy")
}

/// A launch's `task` part as 1.18.32's processor closes it when an abort cuts the call: `error` "Tool execution aborted", `metadata.interrupted:
/// true` (fixtures README observation 29, read from the source).
fn aborted_call(frame: &OpenCodeRawEvent) -> OpenCodeRawEvent {
    with_state(frame, |state| {
        state["status"] = "error".into();
        state["error"] = "Tool execution aborted".into();
        state["metadata"]["interrupted"] = true.into();
    })
}

/// The two frames of a foreground `task` launch of `child_id` by `session_id`.
fn launch(session_id: &str, child_id: &str, call_id: &str, description: &str) -> [OpenCodeRawEvent; 2] {
    let input = ChildLaunchInput { session_id, child_id, call_id, description, prompt: None, background: false };
    child_launch(input).try_into().unwrap()
}

/// a child an abort cancels ends stopped, never failed, when its own abort error or its call's cleanup beats the adapter's close — a grandchild too
#[rt::test]
async fn aborted_child_ends_stopped_never_failed() {
    let live = [session_ready()];
    let child = || launch("ses_parent", "ses_child", "call_child", "list files");

    // Its own `MessageAbortedError`.
    {
        let mut run = live_session("ses_parent");
        let launched = run.feed(&frames![child(), busy_of("ses_child")]);
        let ended = run.feed(&[session_error("ses_child", "MessageAbortedError", "Aborted")]);
        assert_eq!(column(&of_type(&ended, "task.completed"), "payload.status"), json!(["stopped"]));
        assert_eq!(run.interrupt_children(), [], "ended already");
        let (_, roster) = through_host(&[&live[..], &launched, &ended].concat()).await;
        assert_eq!(agent(&roster, "ses_child")["status"], "interrupted");
    }

    // Its launching call's cleanup: the child's in the parent's session, and a grandchild's in the child's own.
    {
        let mut run = live_session("ses_parent");
        let [created, running] = child();
        let [gc_created, gc_running] = launch("ses_child", "ses_gc", "call_gc", "dig deeper");
        let launched = run.feed(&frames![created, running, busy_of("ses_child"), gc_created, gc_running, busy_of("ses_gc")]);
        assert_eq!(column(&of_type(&launched, "task.started"), "payload.taskId"), json!(["ses_child", "ses_gc"]));
        let ended = run.feed(&[aborted_call(&gc_running), aborted_call(&running)]);
        assert_eq!(
            rows(&of_type(&ended, "task.completed"), &["payload.taskId", "payload.status", "payload.summary"]),
            json!([["ses_gc", "stopped", "Tool execution aborted"], ["ses_child", "stopped", "Tool execution aborted"]])
        );
        let (_, roster) = through_host(&[&live[..], &launched, &ended].concat()).await;
        assert_eq!(agent(&roster, "ses_child")["status"], "interrupted");
        assert_eq!(agent(&roster, "ses_gc")["status"], "interrupted");
        // The cleanup is the parent's word on its call, not the child's on its run (a job the abort did not reach runs on): a report that it runs
        // is judged, as after the adapter's own close.
        let reported = run.normalize(&busy_of("ses_child")).signals;
        assert!(matches!(reported[..], [NormalizerSignal::ChildReportsRun { .. }]), "{reported:?}");
    }

    // A call that fails on its own (no abort's mark) still fails the run, on the provider's word: nothing for a later report to undo.
    {
        let mut run = live_session("ses_parent");
        let [created, running] = child();
        run.feed(&frames![created, running, busy_of("ses_child")]);
        let ended = run.feed(&[errored_part(&running, "the subagent crashed")]);
        assert_eq!(
            rows(&of_type(&ended, "task.completed"), &["payload.status", "payload.summary"]),
            json!([["failed", "the subagent crashed"]])
        );
        assert_eq!(run.normalize(&busy_of("ses_child")).signals, []);
    }
}

/// a child whose session is deleted while it works ends stopped, and its later frames are foreign
#[test]
fn deleted_child_ends_stopped() {
    let mut run = live_session("ses_parent");
    let input = ChildLaunchInput {
        session_id: "ses_parent",
        child_id: "ses_child",
        call_id: "call_child",
        description: "list files",
        prompt: None,
        background: true,
    };
    run.feed(&frames![child_launch(input), busy_of("ses_child")]);
    assert!(has_live_child_agents(&run.state));
    let info = json!({ "id": "ses_child", "parentID": "ses_parent" });
    let deleted = run.feed(&[frame(json!({ "type": "session.deleted", "properties": { "sessionID": "ses_child", "info": info } }))]);
    assert_eq!(task_rows(&deleted), ["task.completed:stopped"]);
    assert!(!has_live_child_agents(&run.state));
    assert_eq!(run.feed(&[busy_of("ses_child")]), []);
}

/// the child of a thread that has launched 600 before it still ends with its idle
#[test]
fn child_after_600_others_ends_with_its_idle() {
    let mut run = live_session("ses_parent");
    let launch = |child_id: &str| {
        child_launch(ChildLaunchInput {
            session_id: "ses_parent",
            child_id,
            call_id: &format!("call_{child_id}"),
            description: "list files",
            prompt: None,
            background: true,
        })
    };
    let idle_of = |session_id: &str| frame(json!({ "type": "session.idle", "properties": { "sessionID": session_id } }));
    for index in 0..600 {
        let child_id = format!("ses_{index}");
        run.feed(&frames![launch(&child_id), idle_of(&child_id)]);
    }
    run.feed(&frames![launch("ses_last"), busy_of("ses_last")]);
    assert!(has_live_child_agents(&run.state));
    assert_eq!(task_rows(&run.feed(&[idle_of("ses_last")])), ["task.completed:completed"]);
    assert!(!has_live_child_agents(&run.state));
}

/// no result after a run the host stopped
#[test]
fn no_result_after_a_run_the_host_stopped() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    run.feed(&frames![resume.pending, resume.running, resume.work]);
    assert_eq!(task_rows(&run.interrupt_children()), ["task.completed:stopped"]);
    assert_eq!(task_rows(&run.feed(&frames![resume.settle, resume.completed])), NO_ROWS);
}

// --- A background run's answer arrives in the parent (fixtures README obs. 27) ---

/// Fixture 12's child and its launching call, renamed for a run in the background.
const BACKGROUND_RENAMES: Renames<'static> = &[
    (CHILD_SESSION_ID, "ses_background_child"),
    (CHILD_LAUNCH_CALL, "call_background"),
    ("prt_0c202c25e001GFB7AW0OKeLoLz", "prt_background"),
    ("msg_0c202b215001elzGd6pT1U41EE", "msg_background"),
];

/// A `task` call run in the background: its part runs and completes at once (fixture 12, lines 140-142 and 180, with `in_background`), and the child
/// works on after it.
fn launch_in_background(run: &mut Replay) {
    let [pending, created, running, completed] = child_fixture_frames([140, 141, 142, 180], BACKGROUND_RENAMES);
    run.feed(&[pending, created, in_background(&running), in_background(&completed)]);
}

/// 1.18.32's `TaskTool.injectBackgroundResult` (read from the source, not captured): a background run's answer reaches the PARENT as a new prompt, a
/// user message whose one text part is `synthetic` and wraps the answer in the tool's envelope, naming the child. Cloned from fixture 12's own prompt
/// (lines 122-123) under new ids.
fn injected_result_of(child_id: &str, answer: &str, description: &str) -> [OpenCodeRawEvent; 2] {
    let renames = [("msg_01a0c202b1b56tqi5gdjmgr8y9", "msg_injected"), ("prt_0c202b1d8001Ef7fckL6t7C4aG", "prt_msg_injected")];
    let [message, part] = child_fixture_frames([122, 123], &renames);
    let part = with_part(&part, |part| {
        part["synthetic"] = true.into();
        let lines = [
            &format!("<task id=\"{child_id}\" state=\"completed\">"),
            &format!("<summary>Background task completed: {description}</summary>"),
            "<task_result>",
            answer,
            "</task_result>",
            "</task>",
        ];
        part["text"] = lines.join("\n").into();
    });
    [message, part]
}

fn injected_result(child_id: &str, answer: &str) -> [OpenCodeRawEvent; 2] {
    injected_result_of(child_id, answer, "list files")
}

/// a background run's answer, injected into the parent, becomes its result, once
#[test]
fn injected_answer_becomes_the_result_once() {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    launch_in_background(&mut run);
    run.state.active_turn_id = None;
    let idle = run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    assert_eq!(
        column(&of_type(&idle, "task.completed"), "payload.summary"),
        json!([null]),
        "the child's own idle ends the run with no answer yet"
    );

    let injected = injected_result("ses_background_child", "Found README.md and a.ts.");
    let result = run.feed(&injected);
    assert_eq!(
        rows(&of_type(&result, "task.completed"), &["payload.status", "payload.summary", "payload.toolUseId", "payload.taskId"]),
        json!([["completed", "Found README.md and a.ts.", "call_background", "ses_background_child"]])
    );
    // The injected prompt is no message of the user's, nor the agent's.
    assert_eq!(types(&result), ["task.completed"]);
    assert_eq!(task_rows(&run.feed(&injected)), NO_ROWS, "once");
}

/// a child relaunched on the server's word still takes its own call's answer: the parent's part ends the reopened run, naming its new launch
#[test]
fn relaunched_child_still_takes_its_own_calls_answer() {
    let mut run = live_session("ses_parent");
    run.feed(&launch("ses_parent", "ses_fg", "call_fg", "read the code"));
    run.interrupt_children();
    let check = run.reported_run(&busy_of("ses_fg"));
    let revived = of_type(&run.runs_on("ses_fg", check), "task.started");
    assert_eq!(revived.len(), 1);
    let revived = revived[0]["payload"]["toolUseId"].as_str().unwrap();
    assert!(!revived.is_empty());
    assert_ne!(revived, "call_fg", "a revival has its own activation");
    // Its answer rides the call it was launched by, which the provider still names.
    let answered = run.feed(&[frame(json!({
        "type": "message.part.updated",
        "properties": {
            "sessionID": "ses_parent",
            "part": {
                "id": "prt_call_fg",
                "messageID": "msg_launch_call_fg",
                "sessionID": "ses_parent",
                "type": "tool",
                "tool": "task",
                "callID": "call_fg",
                "state": {
                    "status": "completed",
                    "title": "read the code",
                    "input": { "subagent_type": "explore", "description": "read the code", "prompt": "read the code" },
                    "metadata": { "parentSessionId": "ses_parent", "sessionId": "ses_fg" },
                    "output": "<task id=\"ses_fg\" state=\"completed\">\n<task_result>\nIt is fine.\n</task_result>\n</task>",
                    "time": { "start": 1, "end": 2 }
                }
            }
        }
    }))]);
    assert_eq!(
        rows(&of_type(&answered, "task.completed"), &["payload.status", "payload.summary", "payload.toolUseId"]),
        json!([["completed", "It is fine.", revived]])
    );
}

/// after an adapter relaunch, a provider relaunch names its own new call
#[test]
fn provider_relaunch_names_its_own_new_call() {
    let mut run = live_session("ses_parent");
    let launched = |call_id| {
        child_launch(ChildLaunchInput {
            session_id: "ses_parent",
            child_id: "ses_bg",
            call_id,
            description: "list files",
            prompt: None,
            background: true,
        })
    };
    run.feed(&launched("call_bg"));
    run.interrupt_children();
    let check = run.reported_run(&busy_of("ses_bg"));
    run.runs_on("ses_bg", check);
    // The relaunched run ends by its own idle; then the model resumes the child with `task_id`, under a call of its own.
    run.feed(&[status_of("ses_bg", "idle"), frame(json!({ "type": "session.idle", "properties": { "sessionID": "ses_bg" } }))]);
    let resumed = run.feed(&launched("call_resume")[1..]);
    assert_eq!(
        column(&of_type(&resumed, "task.started"), "payload.toolUseId"),
        json!(["call_resume"]),
        "its own call: a changed id the roster reopens for, not the adapter's last relaunch id"
    );
}

/// a child whose own frames beat its launching part names the provider's call on every row once the part is read, and a relaunch still reopens it
#[rt::test]
async fn child_frames_that_beat_the_part_name_its_call_once_read() {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    // Fixture 12's launch in the background, its `running` frame lost in a reconnect gap: the child's `session.created`, then its own `busy` (no part
    // has named it yet), then the part's `completed` frame, which does.
    let [pending, created, completed] = child_fixture_frames([140, 141, 180], BACKGROUND_RENAMES);
    let [busy] = child_fixture_frames([148], BACKGROUND_RENAMES);
    let before = run.feed(&frames![pending, created, busy]);
    let starts = of_type(&before, "task.started");
    assert_eq!(starts.len(), 1);
    assert!(starts[0]["payload"]["toolUseId"].as_str().is_some_and(|id| !id.is_empty()), "its first start names a launch of its own");
    let named = run.feed(&[in_background(&completed)]);
    assert_eq!(task_rows(&named), NO_ROWS, "a call answered in the background ends nothing");
    // Its work, its idle, and its answer, injected into the parent.
    let after = run.feed(&frames![
        child_fixture_frames([156, 157, 158, 159, 160], BACKGROUND_RENAMES),
        child_fixture_frames([177, 178, 179], BACKGROUND_RENAMES),
        injected_result("ses_background_child", "Found README.md."),
    ]);
    let rows_after = task_events(&after);
    assert!(!rows_after.is_empty());
    for row in &rows_after {
        // Once the call is known, every row names it: the timeline hides the launching call behind the agent.
        assert_eq!(row["payload"]["toolUseId"], "call_background");
    }

    // The start's own launch is what a relaunch changes: a Stop closes the run, and the server's word that it runs reopens it under a new launch id.
    let mut run = replay_child_parent();
    run.turn("turn-background");
    let launched = run.feed(&frames![pending, created, busy, in_background(&completed)]);
    let stopped = run.interrupt_children();
    let check = run.reported_run(&busy);
    let relaunched = run.runs_on("ses_background_child", check);
    let revived = of_type(&relaunched, "task.started");
    assert_eq!(revived.len(), 1);
    let revived = revived[0]["payload"]["toolUseId"].as_str().unwrap();
    assert!(!revived.is_empty());
    assert_ne!(revived, "call_background", "the revival is a new activation");
    let (_, roster) = through_host(&[vec![session_ready()], launched, stopped, relaunched].concat()).await;
    assert_eq!(agent(&roster, "ses_background_child")["status"], "running", "reopened");
}

/// Fixture 12's parent session, fresh: no frame of the capture replayed yet.
fn fresh_child_parent() -> Replay {
    live_session(&child_parent())
}

/// A `task` part frame whose call names `child_id` as the task to resume (`task_id`).
fn resuming_task(frame: &OpenCodeRawEvent, child_id: &str) -> OpenCodeRawEvent {
    with_state(frame, |state| state["input"]["task_id"] = child_id.into())
}

/// a child no part ever named, resumed by a `task_id` call once settled, is relaunched: a start naming the call, running, then completed with its
/// answer
#[rt::test]
async fn unnamed_child_resumed_once_settled_is_relaunched() {
    let mut run = fresh_child_parent();
    // Fixture 12's child with its launching part never read: its own frames start it under its own launch id, and its idle settles it.
    let first = run.feed(&child_fixture_frames([141, 148, 177, 178, 179], &[]));
    assert_eq!(task_rows(&first), ["task.started", "task.updated:running", "task.updated:idle", "task.completed:completed"]);
    let start = &of_type(&first, "task.started")[0];
    assert!(start["payload"]["toolUseId"].as_str().is_some_and(|id| !id.is_empty()), "an unnamed child still has an activation identity");

    // A `task` call resuming it (`task_id`): a new run, which the roster reopens for.
    let resume = resume_frames("call_resume", &[]);
    let relaunch = run.feed(&frames![resume.pending, resuming_task(&resume.running, CHILD_SESSION_ID)]);
    assert_eq!(
        column(&of_type(&relaunch, "task.started"), "payload.toolUseId"),
        json!(["call_resume"]),
        "a relaunch, not the first launch's late part"
    );
    let rest = run.feed(&frames![resume.work, resume.settle, resume.completed]);
    let running = [vec![session_ready()], first, relaunch].concat();
    let (_, roster) = through_host(&running).await;
    let reopened = agent(&roster, CHILD_SESSION_ID);
    assert_eq!((&reopened["status"], &reopened["activationCount"]), (&json!("running"), &json!(2)), "reopened");
    let (_, roster) = through_host(&[running, rest].concat()).await;
    let ended = agent(&roster, CHILD_SESSION_ID);
    assert_eq!((&ended["status"], &ended["result"]), (&json!("completed"), &json!(CHILD_RESULT)));
}

/// a `task_id` call on a child no part named is no launch of its run: while it works, and never adopted as its call
#[test]
fn task_id_call_on_an_unnamed_child_is_no_launch() {
    let mut run = fresh_child_parent();
    run.feed(&child_fixture_frames([141, 148], &[]));
    // A call handed to the working child: no start, and its rows never name it.
    let resume = resume_frames("call_handed_over", &[]);
    let handed = run.feed(&frames![resume.pending, resuming_task(&resume.running, CHILD_SESSION_ID)]);
    assert_eq!(of_type(&handed, "task.started"), [] as [Value; 0]);
    let later = task_events(&run.feed(&frames![resume.work, child_fixture_frames([177, 178, 179], &[])]));
    assert!(later.iter().any(|event| event["type"] == "task.completed"));
    assert!(!later.iter().any(|event| event["payload"]["toolUseId"] == "call_handed_over"), "the call is not the run's launch");
}

/// a background answer that arrives before the child's idle rides the run's own end
#[test]
fn early_background_answer_rides_the_runs_end() {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    launch_in_background(&mut run);
    assert_eq!(task_rows(&run.feed(&injected_result("ses_background_child", "Found it."))), NO_ROWS);
    let idle = run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    assert_eq!(rows(&of_type(&idle, "task.completed"), &["payload.status", "payload.summary"]), json!([["completed", "Found it."]]));
}

/// an injected envelope naming no child of this thread, or not synthetic, is no result
#[test]
fn foreign_or_unmarked_envelope_is_no_result() {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    launch_in_background(&mut run);
    run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    assert_eq!(task_rows(&run.feed(&injected_result("ses_somebody_else", "x"))), NO_ROWS);
    let [message, part] = injected_result("ses_background_child", "typed by hand");
    let unmarked = with_part(&part, |part| {
        part.as_object_mut().unwrap().shift_remove("synthetic");
    });
    assert_eq!(task_rows(&run.feed(&[message, unmarked])), NO_ROWS);
}

/// a previous background run's late answer never becomes a relaunched run's result
#[test]
fn late_background_answer_is_not_the_relaunched_runs() {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    launch_in_background(&mut run);
    run.state.active_turn_id = None;
    run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    // A FOREGROUND relaunch of the child, and the first run's answer after it.
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[(CHILD_SESSION_ID, "ses_background_child")]);
    let answer = injected_result("ses_background_child", "RUN 1 ANSWER");
    let events = run.feed(&frames![resume.pending, resume.running, answer, resume.work, resume.settle, resume.completed]);
    assert_eq!(
        rows(&of_type(&events, "task.completed"), &["payload.toolUseId", "payload.summary"]),
        json!([["call_resume", null], ["call_resume", CHILD_RESULT]]),
        "the relaunched run ends by its own idle and takes its own part's answer"
    );
}

/// a background run takes no answer written for another run's task
#[test]
fn background_run_takes_no_answer_for_another_task() {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    launch_in_background(&mut run);
    run.state.active_turn_id = None;
    run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    // Relaunched in the background too, under another description.
    run.turn("turn-resume");
    let edits = [(CHILD_SESSION_ID, "ses_background_child"), ("list files", "list hidden files")];
    let resume = resume_frames("call_resume", &edits);
    let events = run.feed(&frames![
        resume.pending,
        in_background(&resume.running),
        in_background(&resume.completed),
        injected_result("ses_background_child", "RUN 1 ANSWER"),
        resume.work,
        resume.settle,
        injected_result_of("ses_background_child", "RUN 2 ANSWER", "list hidden files"),
    ]);
    assert_eq!(
        rows(&of_type(&events, "task.completed"), &["payload.toolUseId", "payload.summary"]),
        json!([["call_resume", null], ["call_resume", "RUN 2 ANSWER"]])
    );
}

// --- A background answer wakes the parent: its reply is a turn (obs. 27) ---

/// Fixture 12's session C (the one with a child), whose own reply the frames below clone.
const CHILD_PARENT_ID: &str = "ses_f3dfd4e50ffe7r6H3Rf8jBDXUl";
const PARENT_FOR_CHILD: Renames<'static> = &[(CHILD_SESSION_ID, CHILD_PARENT_ID)];

/// The parent's reply to a prompt the server wrote itself. 1.18.32's `injectBackgroundResult` prompts the calling session through
/// `SessionPrompt.prompt`, the path `prompt_async` takes (read from the source, not captured): the prompt's user message, then the run (`busy`, the
/// reply's assistant message naming the prompt as its parent, its parts, its completion), then `busy` → `idle` → `session.idle`. These frames begin
/// fixture 12's own reply to its prompt (lines 186-187, 197-199), answering `prompt_id` under new ids: what begins it, then what streams.
fn woken_reply_frames(prompt_id: &str, reply_id: &str) -> ([OpenCodeRawEvent; 2], [OpenCodeRawEvent; 3]) {
    let renames: Renames<'_> = &[
        ("msg_0c202cdef001WhUEivs8Y0ozoo", reply_id),
        ("msg_01a0c202b1b56tqi5gdjmgr8y9", prompt_id),
        ("prt_0c202d300001iPUUe8kF98xzzI", &format!("prt_start_{reply_id}")),
        ("prt_0c202d308001SGe0qwNz3du3Ri", &format!("prt_text_{reply_id}")),
    ];
    (child_fixture_frames([186, 187], renames), child_fixture_frames([197, 198, 199], renames))
}

/// Fixture 12's parent at rest after a background launch, its child settled: what a wake finds. The capture ends mid-run (line 202), so the parent's
/// own run is settled here too: `busy` → `idle` → `session.idle`, lines 177-179 as the parent's.
fn parent_at_rest() -> Replay {
    let mut run = replay_child_parent();
    run.turn("turn-background");
    launch_in_background(&mut run);
    run.state.active_turn_id = None;
    run.state.turn_token_usage = None;
    run.feed(&child_fixture_frames([179], BACKGROUND_RENAMES));
    run.feed(&child_fixture_frames([177, 178, 179], PARENT_FOR_CHILD));
    run
}

/// a reply to a prompt the host already claimed opens no new turn
#[test]
fn reply_to_a_claimed_prompt_opens_no_turn() {
    let mut run = parent_at_rest();
    let (begins, _) = woken_reply_frames("msg_01a0c202b1b56tqi5gdjmgr8y9", "msg_late");
    assert_eq!(column(&of_type(&run.feed(&begins), "turn.started"), "turnId"), json!([]));
}

/// a reply with no `busy` since the parent's last idle — no run behind it — opens no turn
#[test]
fn reply_with_no_busy_behind_it_opens_no_turn() {
    let turns = |events: &[RuntimeEvent]| column(&of_type(events, "turn.started"), "turnId");
    let mut run = parent_at_rest();
    run.feed(&injected_result("ses_background_child", "Found README.md and a.ts."));
    let ([busy, begins], streams) = woken_reply_frames("msg_injected", "msg_woken");
    // The assistant frame alone: every loop iteration of 1.18.32's `SessionPrompt.run` sets `busy` before it writes the reply, so a reply with none
    // before it has no run to end it. A turn opened on it would never settle, and hold a deploy's drain until the user acted.
    assert_eq!(turns(&run.feed(&frames![begins, streams])), json!([]));
    assert_eq!(run.state.active_turn_id, None);

    // The run's own `busy`, then its next reply: that one opens the turn.
    let (next, _) = woken_reply_frames("msg_injected", "msg_woken_2");
    assert_eq!(turns(&run.feed(&next)), json!(["msg_injected"]));

    // A run that ended (`idle`) is no evidence for the next reply.
    let mut ended = parent_at_rest();
    let answer = injected_result("ses_background_child", "Found it.");
    ended.feed(&frames![answer, busy, child_fixture_frames([178, 179], PARENT_FOR_CHILD)]);
    assert_eq!(turns(&ended.feed(&[begins])), json!([]));
}

// --- A running command's output streams as it grows (fixtures README obs. 28) ---

/// Fixture 04's first session, and the `bash` call it answered `always` for.
const BASH_FIXTURE: &str = "04-permission-reply-reject-and-always.ndjson";
const BASH_SESSION_ID: &str = "ses_f3e6186f8ffenPAB8S3kFkEG5C";
const BASH_CALL: &str = "tool_bash_ScHQURJqKbvpqpPqfcWJ";

struct BashFrames {
    pending: OpenCodeRawEvent,
    running: OpenCodeRawEvent,
    empty: OpenCodeRawEvent,
    grown: OpenCodeRawEvent,
    completed: OpenCodeRawEvent,
}

/// That call's frames, verbatim: `pending` (line 103), `running` with no metadata yet (105), `running` with `metadata.output: ""` (110) and with
/// `"two\n"` (111), then `completed` (114).
fn bash_frames_as(renames: Renames<'_>) -> BashFrames {
    let [pending, running, empty, grown, completed] = fixture_frames(BASH_FIXTURE, [103, 105, 110, 111, 114], renames);
    BashFrames { pending, running, empty, grown, completed }
}

fn bash_frames() -> BashFrames {
    bash_frames_as(&[])
}

/// A tool part frame whose `metadata.output` (and a completion's output) read `output`.
fn with_output(frame: &OpenCodeRawEvent, output: &str) -> OpenCodeRawEvent {
    with_state(frame, |state| {
        state["metadata"]["output"] = output.into();
        if state["status"] == "completed" {
            state["output"] = output.into();
        }
    })
}

/// The `command_output` chunks among `events`, in order.
fn output_chunks(events: &[RuntimeEvent]) -> Vec<Value> {
    let mut chunks = of_type(events, "content.delta");
    chunks.retain(|event| event["payload"]["streamKind"] == "command_output");
    chunks
}

/// The text of each chunk.
fn deltas(events: &[RuntimeEvent]) -> Vec<String> {
    output_chunks(events).iter().map(|chunk| chunk["payload"]["delta"].as_str().unwrap().to_owned()).collect()
}

/// What 1.18.32's `ShellTool` puts in `metadata.output` for the ASCII text `printed` (`Ze`, read from the source): all of it up to 30 000 characters,
/// then `"...\n\n"` and the last 30 000.
fn output_window(printed: &str) -> String {
    if printed.len() <= 30_000 { printed.to_owned() } else { format!("...\n\n{}", &printed[printed.len() - 30_000..]) }
}

/// `count` numbered lines from `from`, 11 characters each.
fn numbered_lines(from: usize, count: usize) -> String {
    (from..from + count).map(|line| format!("line {line:05}\n")).collect()
}

/// The last lines of `printed` within the tool's limits.
fn last_lines(printed: &str) -> String {
    let lines: Vec<&str> = printed.split('\n').collect();
    lines[lines.len().saturating_sub(2_001)..].join("\n")
}

/// running bash parts yield chunks whose concatenation is the final output
#[test]
fn running_bash_parts_yield_the_final_output() {
    let mut session = live_session(BASH_SESSION_ID);
    let bash = bash_frames();
    let last = "one\ntwo\nthree\n";
    let per_frame = session.feed_each(&frames![
        bash.pending,
        bash.running,
        bash.empty,
        with_output(&bash.grown, "one\n"),
        with_output(&bash.grown, "one\n"),
        with_output(&bash.grown, "one\ntwo\n"),
        with_output(&bash.grown, last),
        with_output(&bash.completed, last),
    ]);
    let events = per_frame.concat();
    assert_eq!(deltas(&events), ["one\n", "two\n", "three\n"], "only what each frame appended; a re-stated value adds nothing");
    assert_eq!(deltas(&events).concat(), last);
    for chunk in output_chunks(&events) {
        assert_eq!(chunk["itemId"], BASH_CALL);
        assert_eq!(chunk["turnId"], "turn-1");
        assert!(chunk.get("agentId").is_none());
    }
    // The completion is what it was: its own output, and no chunk.
    let closing = per_frame.last().unwrap();
    assert_eq!(deltas(closing), NO_ROWS);
    let done = &of_type(closing, "item.completed")[0];
    assert_eq!(done["payload"]["detail"], last);
    assert_eq!(done["payload"]["data"]["result"], last);
}

/// a resumed subagent's growing bash output streams under it, every chunk once
#[test]
fn resumed_subagents_bash_output_streams_under_it() {
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[]);
    let [busy, pending, running, empty, grown, completed] = &resume.work;
    let last = "README.md\na.ts\nsrc/\n";
    let events = run.feed(&frames![
        resume.pending,
        resume.running,
        busy,
        pending,
        running,
        empty,
        with_output(grown, "README.md\n"),
        with_output(grown, "README.md\na.ts\n"),
        with_output(grown, last),
        with_output(completed, last),
    ]);
    assert_eq!(deltas(&events), ["README.md\n", "a.ts\n", "src/\n"]);
    assert_eq!(deltas(&events).concat(), last);
    for chunk in output_chunks(&events) {
        assert_eq!(chunk["agentId"], CHILD_SESSION_ID);
        assert_eq!(chunk["itemId"], "call_bash_call_resume");
        assert_eq!(chunk["turnId"], "turn-resume");
    }
}

/// a tool that is not a command streams nothing from its metadata
#[test]
fn tool_that_is_not_a_command_streams_nothing() {
    let read = bash_frames_as(&[("\"tool\":\"bash\"", "\"tool\":\"read\"")]);
    let events = live_session(BASH_SESSION_ID).feed(&frames![read.pending, read.running, with_output(&read.grown, "file contents\n")]);
    assert_eq!(deltas(&events), NO_ROWS);
}

/// The `metadata.output` of a command that prints `pieces` one after the other, frame by frame, and all it printed.
fn printing(bash: &BashFrames, pieces: &[String]) -> (Vec<OpenCodeRawEvent>, String) {
    let mut printed = String::new();
    let mut frames = frames![bash.pending, bash.running, bash.empty];
    for piece in pieces {
        printed.push_str(piece);
        frames.push(with_output(&bash.grown, &output_window(&printed)));
    }
    (frames, printed)
}

/// a tail window re-bases on what it keeps, and never repeats a character
#[test]
fn tail_window_rebases_on_what_it_keeps() {
    // 29 700 characters, then past the 30 000 the tool keeps: 330, 11, 1 859.
    let pieces = [numbered_lines(0, 2_700), numbered_lines(2_700, 30), numbered_lines(2_730, 1), numbered_lines(2_731, 169)];
    let (frames, printed) = printing(&bash_frames(), &pieces);
    assert!(printed.len() > 30_000);
    let chunks = deltas(&live_session(BASH_SESSION_ID).feed(&frames));
    assert_eq!(chunks, pieces);
    assert_eq!(chunks.concat(), printed, "every character printed, once");
}

/// a window that keeps nothing already shown is shown whole, its head marking the gap
#[test]
fn window_that_keeps_nothing_shown_is_shown_whole() {
    let bash = bash_frames();
    let first = numbered_lines(0, 100);
    // A burst longer than the window between two frames.
    let windowed = output_window(&format!("{first}{}", numbered_lines(100, 3_000)));
    let frames = frames![bash.pending, bash.running, with_output(&bash.grown, &first), with_output(&bash.grown, &windowed)];
    assert_eq!(deltas(&live_session(BASH_SESSION_ID).feed(&frames)), [first, windowed.clone()]);
    assert!(windowed.starts_with("...\n\n"));
}

/// a value that rewinds adds nothing, and the output goes on from the most shown
#[test]
fn value_that_rewinds_adds_nothing() {
    let bash = bash_frames();
    let events = live_session(BASH_SESSION_ID).feed(&frames![
        bash.pending,
        bash.running,
        with_output(&bash.grown, "one\ntwo\n"),
        with_output(&bash.grown, ""),
        with_output(&bash.grown, "one\n"),
        with_output(&bash.grown, "one\ntwo\nthree\n"),
    ]);
    assert_eq!(deltas(&events), ["one\ntwo\n", "three\n"]);
}

/// a value of no known shape shares nothing provable: it re-bases and adds nothing
#[test]
fn value_of_no_known_shape_rebases() {
    let bash = bash_frames();
    let events = live_session(BASH_SESSION_ID).feed(&frames![
        bash.pending,
        bash.running,
        with_output(&bash.grown, "one\ntwo\n"),
        with_output(&bash.grown, "[redrawn] 40%"),
        with_output(&bash.grown, "[redrawn] 40%\ndone\n"),
    ]);
    assert_eq!(deltas(&events), ["one\ntwo\n", "\ndone\n"]);
}

/// a repeating output that slides into itself loses the repeat, never shows it twice
#[test]
fn repeating_output_loses_the_repeat() {
    let bar = "=".repeat(30_000);
    let window = output_window(&format!("{bar}=="));
    let bash = bash_frames();
    let frames = frames![bash.pending, bash.running, with_output(&bash.grown, &bar), with_output(&bash.grown, &window)];
    assert_eq!(deltas(&live_session(BASH_SESSION_ID).feed(&frames)), [bar]);
}

// --- A settled command's stream ends as its completion does (fixtures README obs. 28): 1.18.32's final `output` is not always the last running value ---

/// What 1.18.32's `ShellTool.run` appends to a command's final `output` when it stopped the command at its timeout (read from the source, not
/// captured).
const TIMEOUT_NOTE: &str = "\n\n<shell_metadata>\nshell tool terminated command after exceeding timeout 120000 ms. If this command is \
    expected to take longer and is not waiting for interactive input, retry with a larger timeout value in milliseconds.\n</shell_metadata>";

/// A completed `bash` part as 1.18.32 ends one: `output` the final text, `metadata.output` the last running value (`w || Ze(B)`, read from the
/// source).
fn settled_as(frame: &OpenCodeRawEvent, output: &str, last: &str) -> OpenCodeRawEvent {
    with_state(frame, |state| {
        state["output"] = output.into();
        state["metadata"] = json!({ "output": last, "exit": null, "truncated": false });
    })
}

/// [`settled_as`], of an output the tool cut and saved whole.
fn settled_cut(frame: &OpenCodeRawEvent, output: &str, last: &str, saved: &str) -> OpenCodeRawEvent {
    with_state(frame, |state| {
        state["output"] = output.into();
        state["metadata"] = json!({ "output": last, "exit": null, "truncated": true, "outputPath": saved });
    })
}

/// a timeout's note reaches the stream, before the completion closes it
#[test]
fn timeout_note_reaches_the_stream() {
    let bash = bash_frames();
    let printed = "starting\nready\n";
    let last = format!("{printed}{TIMEOUT_NOTE}");
    let per_frame = live_session(BASH_SESSION_ID).feed_each(&frames![
        bash.pending,
        bash.running,
        bash.empty,
        with_output(&bash.grown, "starting\n"),
        with_output(&bash.grown, printed),
        settled_as(&bash.completed, &last, printed),
    ]);
    let chunks = deltas(&per_frame.concat());
    assert_eq!(chunks, ["starting\n", "ready\n", TIMEOUT_NOTE]);
    assert_eq!(chunks.concat(), last, "the settled row reads what the completion says");
    assert_eq!(
        types(per_frame.last().unwrap()),
        ["content.delta", "item.completed"],
        "the remainder goes out before the completion that closes the call's buffer"
    );
}

/// The note 1.18.32's `ShellTool.run` opens a final output it cut with (read from the source).
fn cut_note(saved: &str) -> String {
    format!("...output truncated...\n\nFull output saved to: {saved}\n\n")
}

/// a windowed output killed at the timeout: its note reaches the joined output
#[rt::test]
async fn windowed_output_killed_at_the_timeout() {
    let bash = bash_frames();
    let pieces = [numbered_lines(0, 2_700), numbered_lines(2_700, 400)];
    let (mut frames, printed) = printing(&bash, &pieces);
    // The final output is its own cut: a note naming the saved file, the last lines within the tool's limits, then the timeout's note.
    let saved = "/tmp/opencode/tool_output_1";
    let last = format!("{}{}{TIMEOUT_NOTE}", cut_note(saved), last_lines(&printed));
    frames.push(settled_cut(&bash.completed, &last, &output_window(&printed), saved));
    let events = live_session(BASH_SESSION_ID).feed(&frames);
    // The cut's own note opens the final output, before the stream's end: it could never be in the remainder, so its pointer closes the stream.
    let pointer = format!("\n\nFull output saved to: {saved}");
    let [first, second] = pieces;
    assert_eq!(deltas(&events), [first, second, format!("{TIMEOUT_NOTE}{pointer}")]);

    let (log, _) = through_host(&events).await;
    let appended = log.iter().map(|event| rt::json::to_value(&**event)).filter(|event| event["type"] == "thread.activity-appended");
    let completion = appended
        .map(|event| event["payload"]["activity"].clone())
        .find(|row| row["activityKind"] == "tool.completed" && row["payload"]["toolUseId"] == BASH_CALL)
        .expect("the call's completion");
    assert_eq!(
        rt::json::to_value(&join_tool_output(&log, completion["id"].as_str().unwrap())),
        json!({ "toolUseId": BASH_CALL, "output": format!("{printed}{TIMEOUT_NOTE}{pointer}"), "complete": true, "truncated": false })
    );
}

/// a cut final output closes the stream with where the whole output was saved
#[test]
fn cut_final_output_closes_with_where_it_was_saved() {
    let bash = bash_frames();
    let saved = "/tmp/opencode/tool_output_2";
    let printed = numbered_lines(0, 3_000);
    let cut = format!("{}{}", cut_note(saved), last_lines(&printed));
    let pointer = format!("\n\nFull output saved to: {saved}");
    let chunks = |shown: &str, last: &str| {
        let frames = frames![bash.pending, bash.running, with_output(&bash.grown, shown), settled_as(&bash.completed, last, shown)];
        deltas(&live_session(BASH_SESSION_ID).feed(&frames))
    };
    // Nothing past the stream's end but the pointer.
    let window = output_window(&printed);
    assert_eq!(chunks(&window, &cut), [window.clone(), pointer.clone()]);
    // Where the stream's end cannot be placed, the pointer alone: it repeats nothing.
    let elsewhere = numbered_lines(9_000, 10);
    assert_eq!(chunks(&elsewhere, &cut), [elsewhere.clone(), pointer.clone()]);
    // A final output that extends the stream was never cut: no pointer.
    assert_eq!(chunks("one\n", "one\ntwo\n"), ["one\n", "two\n"]);
}

/// a completion whose final output the tool cut is stored marked cut; any other is not
#[test]
fn completion_the_tool_cut_is_stored_marked_cut() {
    let bash = bash_frames();
    let saved = "/tmp/opencode/tool_output_3";
    let printed = numbered_lines(0, 3_000);
    let window = output_window(&printed);
    // What 1.18.32's `ShellTool.run` keeps of an output past its limits: its END (`es` walks the lines from the last one), behind the note.
    let kept = format!("{}{}", cut_note(saved), last_lines(&printed));
    let completion_of = |events: &[RuntimeEvent]| {
        let done = of_type(events, "item.completed").into_iter().find(|event| event["itemId"] == BASH_CALL);
        done.expect("the call's completion")
    };

    let settled = settled_cut(&bash.completed, &kept, &window, saved);
    let cut = live_session(BASH_SESSION_ID).feed(&frames![bash.pending, bash.running, with_output(&bash.grown, &window), settled]);
    let stored = completion_of(&cut);
    assert_eq!(stored["payload"]["truncated"], true, "its data keeps only the part the tool kept");
    assert_eq!(stored["payload"]["data"]["result"], kept, "that part, as the tool wrote it");
    for row in item_rows(&cut).iter().filter(|row| row["type"] != "item.completed") {
        assert!(lacks(row, "truncated"), "only the completion is marked");
    }

    // Nothing streamed before it: the completion is marked all the same.
    let unseen = live_session(BASH_SESSION_ID).feed(&frames![bash.pending, settled]);
    assert_eq!(completion_of(&unseen)["payload"]["truncated"], true);

    // Whole: a final output the tool never cut, even one that quotes the note somewhere other than at its start, is stored whole and says nothing.
    for last in ["one\ntwo\n".to_owned(), format!("grep found:\n{}done\n", cut_note(saved))] {
        let frames = frames![bash.pending, bash.running, with_output(&bash.grown, "one\n"), settled_as(&bash.completed, &last, "one\n")];
        assert!(lacks(&completion_of(&live_session(BASH_SESSION_ID).feed(&frames)), "truncated"), "{last:?}");
    }

    // A tool that is not a command keeps its output as it is: no reader takes its data for a command's output.
    let read = as_tool(&settled_as(&bash.completed, &kept, ""), "read");
    let read_done = &of_type(&live_session(BASH_SESSION_ID).feed(&[read]), "item.completed")[0];
    assert_eq!(read_done["payload"]["itemType"], "dynamic_tool_call");
    assert!(lacks(read_done, "truncated"));
}

/// The frame, of a call to `tool`.
fn as_tool(frame: &OpenCodeRawEvent, tool: &str) -> OpenCodeRawEvent {
    with_part(frame, |part| part["tool"] = tool.into())
}

/// What 1.18.32's generic `Truncate.output` makes of a tool's output past its limits (read from the source, not captured): the HEAD (its default
/// direction, the only one any tool uses), then its note at the END, whose last line depends on whether the agent may delegate to the Task tool.
/// Every tool but the shell goes through it (`Tool.define`, and every MCP tool), with `metadata.truncated` and `outputPath` set beside it.
fn generic_cut(head: &str, cut: &str, saved: &str, task_hint: bool) -> String {
    let hint = if task_hint {
        "Use the Task tool to have explore agent process this file with Grep and Read (with offset/limit). Do NOT read the full file yourself - delegate to save context."
    } else {
        "Use Grep to search the full content or Read with offset/limit to view specific sections."
    };
    format!("{head}\n\n...{cut} truncated...\n\nThe tool call succeeded but the output was truncated. Full output saved to: {saved}\n{hint}")
}

/// a command's completion the generic truncation cut — the head kept, its note at the end — is stored marked cut too
#[test]
fn completion_the_generic_truncation_cut_is_marked_cut() {
    let bash = bash_frames();
    let saved = "/home/u/.local/share/opencode/tool-output/tool_1";
    // A command-named tool that is not the shell: an MCP server's, say.
    let completion_for = |tool: &str, output: &str| {
        let settled = as_tool(&settled_cut(&bash.completed, output, "", saved), tool);
        of_type(&live_session(BASH_SESSION_ID).feed(&[settled]), "item.completed").remove(0)
    };

    let head = numbered_lines(0, 2_000);
    for output in [
        generic_cut(&head, "1200 lines", saved, false),
        generic_cut(&head, "1200 lines", saved, true),
        // A first line past the byte limit: nothing of it kept, the note alone.
        generic_cut("", "80000 bytes", saved, false),
    ] {
        let stored = completion_for("shell_run_command", &output);
        assert_eq!(stored["payload"]["itemType"], "command_execution");
        assert_eq!(stored["payload"]["truncated"], true, "{:?}", &output[output.len() - 120..]);
    }
    // The note anywhere but at the end is output, not the tool's cut.
    let quoted = completion_for("shell_run_command", &format!("{}\nmore output\n", generic_cut(&head, "5 lines", saved, false)));
    assert!(lacks(&quoted, "truncated"));
    // A tool that is not a command keeps its output as it is.
    let read = completion_for("read", &generic_cut(&head, "1200 lines", saved, false));
    assert_eq!(read["payload"]["itemType"], "dynamic_tool_call");
    assert!(lacks(&read, "truncated"));
}

/// a final output that neither extends the stream nor holds its end adds nothing
#[test]
fn unplaceable_final_output_adds_nothing() {
    let bash = bash_frames();
    let chunks = |shown: &str, last: &str| {
        let frames = frames![bash.pending, bash.running, with_output(&bash.grown, shown), settled_as(&bash.completed, last, shown)];
        deltas(&live_session(BASH_SESSION_ID).feed(&frames))
    };
    // A stream too short to anchor on: its end proves nothing where it recurs.
    assert_eq!(chunks("ok\n", &format!("...output truncated...\n\nok\nok\n{TIMEOUT_NOTE}")), ["ok\n"]);
    // A long stream whose end the final output does not hold.
    let printed = numbered_lines(0, 100);
    assert_eq!(chunks(&printed, &format!("...output truncated...\n\n{}", numbered_lines(500, 10))), [printed.as_str()]);
}

/// a command that printed nothing, or failed, adds nothing at its end
#[test]
fn silent_or_failed_command_adds_nothing_at_its_end() {
    let bash = bash_frames();
    // Nothing streamed, so nothing replaces its completion's own "(no output)".
    let settled = settled_as(&bash.completed, "(no output)", "(no output)");
    let silent = live_session(BASH_SESSION_ID).feed(&frames![bash.pending, bash.running, bash.empty, settled]);
    assert_eq!(deltas(&silent), NO_ROWS);

    // An errored part has no final output: its error stays the completion's.
    let grown = with_output(&bash.grown, "one\n");
    let failed = live_session(BASH_SESSION_ID).feed(&frames![bash.pending, bash.running, grown, errored_part(&grown, "Tool execution aborted")]);
    assert_eq!(deltas(&failed), ["one\n"]);
}

/// 13: three session.error frames for one bad model collapse to one runtime.error
#[test]
fn f13_session_errors_collapse_to_one() {
    let errors = of_type(&replay("13-error-shapes.ndjson").events, "runtime.error");
    // The capture submits TWO bad models; each one produced three frames.
    assert_eq!(errors.len(), 2, "saw {} runtime.error events", errors.len());
    for error in &errors {
        assert_eq!(error["payload"]["class"], "provider_error");
        assert!(lacks(error, "reason"));
        let message = error["payload"]["message"].as_str().unwrap();
        assert!(message.contains("Model not found"), "{message}");
        // Neither the bun stack trace nor the re-emitted class prefix reaches the user.
        assert!(!message.contains("$bunfs"));
        assert!(!message.starts_with("ProviderModelNotFoundError"));
    }
}

/// an account failure on session.error carries a structured reason
#[test]
fn account_failure_carries_a_structured_reason() {
    // No capture holds a limit or a refused login: the frames follow the recorded session.error envelope of 13, with the SDK's typed errors in it.
    let mut run = replay("13-error-shapes.ndjson");
    let mut reasons = |error: Value| {
        run.turn("turn-limit");
        run.state.last_session_error_message = None;
        let session_id = run.state.open_code_session_id.clone();
        let result = run.normalize(&frame(json!({ "type": "session.error", "properties": { "sessionID": session_id, "error": error } })));
        rows(&of_type(&result.events, "runtime.error"), &["payload.reason", "payload.resetsAt"])
    };
    let api_error = |status: u16, response_headers: Option<Value>| {
        let mut data = json!({ "message": format!("status {status}"), "statusCode": status, "isRetryable": false });
        if let Some(headers) = response_headers {
            data["responseHeaders"] = headers;
        }
        json!({ "name": "APIError", "data": data })
    };
    // The context's clock reads 2026-09-21T00:00:00.000Z.
    for (error, expected) in [
        (api_error(429, None), json!([["usage_limit", null]])),
        (api_error(429, Some(json!({ "Retry-After": "120" }))), json!([["usage_limit", "2026-09-21T00:02:00.000Z"]])),
        (api_error(429, Some(json!({ "retry-after-ms": "1500" }))), json!([["usage_limit", "2026-09-21T00:00:01.500Z"]])),
        // A wait past what a date can hold names no reset time; the limit still shows.
        (api_error(429, Some(json!({ "retry-after-ms": "99999999999999999" }))), json!([["usage_limit", null]])),
        (api_error(429, Some(json!({ "Retry-After": "99999999999999999" }))), json!([["usage_limit", null]])),
        (api_error(401, None), json!([["auth", null]])),
        (api_error(403, None), json!([["auth", null]])),
        (json!({ "name": "ProviderAuthError", "data": { "providerID": "anthropic", "message": "no key" } }), json!([["auth", null]])),
        (api_error(500, None), json!([[null, null]])),
        (json!({ "name": "UnknownError", "data": { "message": "429 Too Many Requests" } }), json!([[null, null]])),
    ] {
        assert_eq!(reasons(error.clone()), expected, "{error}");
    }
}

// --- The context meter ---

/// 03: every owned step-finish reports the window it carried
#[test]
fn f03_every_owned_step_reports_its_window() {
    let options = ReplayOptions { context_max_tokens: Some(1_000_000), ..Default::default() };
    let meter = of_type(&replay_with("03-permission-ask-reply-once.ndjson", options).events, "thread.token-usage.updated");
    // The capture's two owned steps: tokens.total 38 543 then 38 490. The numerator is the step's own total, not a running sum.
    assert_eq!(
        rows(&meter, &["payload.usage.usedTokens", "payload.usage.maxTokens", "payload.usage.compactsAutomatically"]),
        json!([[38_543, 1_000_000, true], [38_490, 1_000_000, true]])
    );
    assert_eq!(
        meter[1]["payload"]["usage"]["totalProcessedTokens"],
        38_543 + 38_490,
        "the thread's running sum is what 'total processed' means"
    );
}

/// 03: a model the catalogue never described degrades to a bare count
#[test]
fn f03_undescribed_model_degrades_to_a_bare_count() {
    let meter = of_type(&replay("03-permission-ask-reply-once.ndjson").events, "thread.token-usage.updated");
    assert!(!meter.is_empty(), "the count is still reported");
    for row in &meter {
        assert_eq!(read(row, "payload.usage.maxTokens"), Value::Null, "never a ring against a guess");
    }
}

/// 01: the committed /provider capture yields the meter's denominators
#[test]
fn f01_provider_capture_yields_the_denominators() {
    // The catalogue read lives in `snapshot.rs`, but its input is this capture, so the assertion belongs beside the other fixture-driven ones.
    let records = read_fixture("01-server-start-and-snapshot.ndjson");
    let providers = records.iter().find(|record| record.is_http("GET", |path| path == "/provider"));
    let providers = providers.expect("fixture 01 captures GET /provider").data["responseBody"].clone();
    let providers: ProviderListResponse = rt::json::from_value(providers).unwrap();

    let limits = model_context_limits(&providers);
    assert_eq!(limits.get("anthropic/claude-sonnet-4-6"), Some(&1_000_000));
    assert_eq!(limits.get("anthropic/not-a-model"), None, "an unknown model has no window, and the meter degrades rather than guessing");
}

/// 12: a child session's step-finish tokens never reach the parent's meter
#[test]
fn f12_child_tokens_never_reach_the_parents_meter() {
    let options = ReplayOptions { session_id: Some(CHILD_PARENT_ID), context_max_tokens: Some(400_000) };
    let meter = of_type(&replay_with(CHILD_FIXTURE, options).events, "thread.token-usage.updated");
    // Only the parent's own two steps. The child `ses_f3dfd3d8…` spent 3 538 and 3 585 on the same server; those are a different session's spend
    // (fixtures README observation 19).
    assert_eq!(column(&meter, "payload.usage.usedTokens"), json!([43_803, 43_950]));
}

// --- An agent's start carries the prompt its launching part gave it ---

/// Fixture 12's launching `task` part, as the capture holds it: its `running` frame (line 142).
fn launch_prompt_of_fixture_12() -> String {
    let [running] = child_fixture_frames([142], &[]);
    let prompt = running.properties.unwrap()["part"]["state"]["input"]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.starts_with("List the files"));
    prompt
}

/// 12: the child's start carries the prompt its launching `task` part gave it; no other task row does
#[test]
fn f12_only_the_childs_start_carries_its_prompt() {
    let events = task_events(&replay_child_parent().events);
    let (starts, others): (Vec<Value>, Vec<Value>) = events.into_iter().partition(|event| event["type"] == "task.started");
    assert_eq!(column(&starts, "payload.prompt"), json!([launch_prompt_of_fixture_12()]), "the part's `input.prompt`, verbatim");
    for row in &others {
        assert!(lacks(row, "prompt"), "{} repeats no prompt", row["type"]);
    }
}

/// a `task_id` resume's start carries the resume's own prompt, never the first launch's
#[test]
fn resume_start_carries_its_own_prompt() {
    let first = launch_prompt_of_fixture_12();
    let mut run = replay_child_parent();
    run.turn("turn-resume");
    let resume = resume_frames("call_resume", &[(&first, "Now list the hidden files too.")]);
    let started = of_type(&run.feed(&[resume.pending, resume.running]), "task.started");
    assert_eq!(started[0]["payload"]["toolUseId"], "call_resume");
    assert_eq!(started[0]["payload"]["prompt"], "Now list the hidden files too.");
}

/// a grandchild's start carries the prompt its parent child's `task` part gave it
#[test]
fn grandchild_start_carries_its_prompt() {
    // Prompts unlike their descriptions: the start carries `input.prompt`, and the description stays the task's name.
    let child = child_launch(ChildLaunchInput {
        session_id: "ses_parent",
        child_id: "ses_child",
        call_id: "call_child",
        description: "list files",
        prompt: Some("List every file under src/ and name the largest."),
        background: false,
    });
    let grandchild = child_launch(ChildLaunchInput {
        session_id: "ses_child",
        child_id: "ses_gc",
        call_id: "call_gc",
        description: "dig deeper",
        prompt: Some("Read the largest file and summarise its exports."),
        background: false,
    });
    let launched = live_session("ses_parent").feed(&frames![child, busy_of("ses_child"), grandchild]);
    assert_eq!(
        rows(&of_type(&launched, "task.started"), &["payload.taskId", "payload.description", "payload.prompt"]),
        json!([
            ["ses_child", "list files", "List every file under src/ and name the largest."],
            ["ses_gc", "dig deeper", "Read the largest file and summarise its exports."]
        ])
    );
}

/// a start no part named yet carries no prompt, and neither does a revive of a run that already had one
#[test]
fn unnamed_start_and_revive_carry_no_prompt() {
    // Fixture 12's child in the background, its `running` frame lost: its own `busy` starts it under its own launch id, before any part names it.
    let mut run = replay_child_parent();
    run.turn("turn-background");
    let [pending, created, completed] = child_fixture_frames([140, 141, 180], BACKGROUND_RENAMES);
    let [busy] = child_fixture_frames([148], BACKGROUND_RENAMES);
    let launched = run.feed(&frames![pending, created, busy, in_background(&completed)]);
    let orphan = &of_type(&launched, "task.started")[0];
    assert!(orphan["payload"]["toolUseId"].as_str().is_some_and(|id| !id.is_empty()), "the orphan start has an activation identity");
    assert!(lacks(orphan, "prompt"), "no part had said what it was asked");

    // A Stop closes it; the server says it runs on: the revive continues the run its launch prompted, with no prompt of its own.
    run.interrupt_children();
    let check = run.reported_run(&busy);
    let revived = of_type(&run.runs_on("ses_background_child", check), "task.started");
    assert_eq!(revived.len(), 1);
    assert!(revived[0]["payload"]["toolUseId"].as_str().is_some_and(|id| !id.is_empty()));
    assert_ne!(revived[0]["payload"]["toolUseId"], orphan["payload"]["toolUseId"], "a revival reopens under a new identity");
    assert!(lacks(&revived[0], "prompt"));
}
