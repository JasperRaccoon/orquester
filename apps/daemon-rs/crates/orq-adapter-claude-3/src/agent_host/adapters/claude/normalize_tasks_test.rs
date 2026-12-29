//! Port of apps/daemon/src/agent-host/adapters/claude/normalize.test.ts, the describes on tasks, background shells, subagents and the to-do
//! list; the others are in `normalize_test.rs`.
use super::super::{ClaudeTurnStart, NormalizerOptions};
use super::*;
use crate::agent_host::adapters::claude::fixtures::{counting_ids, fixed_clock, replay_claude_fixture};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimePlanStep, RuntimePlanStepStatus, RuntimeTurnState, ToolProgressPayload};
use std::cell::RefCell;
use std::rc::Rc;
use rt::json::with;

fn normalizer() -> ClaudeNormalizer {
    ClaudeNormalizer::new(NormalizerOptions::new("t", fixed_clock(None), counting_ids()))
}
fn feed(normalizer: &ClaudeNormalizer, frame: Value) -> Vec<RuntimeEvent> {
    normalizer.handle_message(&SDKMessage::new(frame))
}
fn begin(normalizer: &ClaudeNormalizer, turn_id: &str) -> Vec<RuntimeEvent> {
    normalizer.begin_turn(ClaudeTurnStart { turn_id: turn_id.to_owned(), ..Default::default() })
}
fn begin_synthetic(normalizer: &ClaudeNormalizer, turn_id: &str) -> Vec<RuntimeEvent> {
    normalizer.begin_turn(ClaudeTurnStart { turn_id: turn_id.to_owned(), synthetic: true, ..Default::default() })
}
/// One of the parent's own stream events.
fn stream(normalizer: &ClaudeNormalizer, event: Value) -> Vec<RuntimeEvent> {
    stream_of(normalizer, event, None)
}
fn stream_of(normalizer: &ClaudeNormalizer, event: Value, parent: Option<&str>) -> Vec<RuntimeEvent> {
    let frame = json!({ "type": "stream_event", "event": event, "uuid": "u-s", "session_id": "s", "parent_tool_use_id": parent });
    feed(normalizer, frame)
}
fn message_start(id: &str) -> Value {
    json!({ "type": "message_start", "message": { "id": id, "role": "assistant", "content": [], "usage": {} } })
}
fn tool_start(id: &str, name: &str, input: Value) -> Value {
    let block = json!({ "type": "tool_use", "id": id, "name": name, "input": input });
    json!({ "type": "content_block_start", "index": 0, "content_block": block })
}
fn block_delta(delta: Value) -> Value {
    json!({ "type": "content_block_delta", "index": 0, "delta": delta })
}

fn types(events: &[RuntimeEvent]) -> Vec<&'static str> {
    events.iter().map(|event| event.event_type().as_str()).collect()
}
fn of_type<'e>(events: &'e [RuntimeEvent], kind: &str) -> Vec<&'e RuntimeEvent> {
    events.iter().filter(|event| event.event_type().as_str() == kind).collect()
}
fn first_of<'e>(events: &'e [RuntimeEvent], kind: &str) -> &'e RuntimeEvent {
    of_type(events, kind).first().copied().unwrap_or_else(|| panic!("no {kind} in {:?}", types(events)))
}
/// The event's `payload` as JSON.
fn payload_of(event: &RuntimeEvent) -> Value {
    json::to_value(event)["payload"].clone()
}
/// `type`, `itemId`, `turnId`, `agentId` and the payload's `status` of the events about `item_id`.
type Row<'e> = (&'static str, Option<&'e str>, Option<&'e str>, Option<&'e str>, Option<String>);
fn row(event: &RuntimeEvent) -> Row<'_> {
    (
        event.event_type().as_str(),
        event.item_id.as_deref(),
        event.turn_id.as_deref(),
        event.agent_id.as_deref(),
        payload_of(event)["status"].as_str().map(str::to_owned),
    )
}
fn rows_of<'e>(events: &'e [RuntimeEvent], item_id: &str) -> Vec<Row<'e>> {
    events.iter().filter(|event| event.item_id.as_deref() == Some(item_id)).map(row).collect()
}
fn completions_of<'e>(events: &'e [RuntimeEvent], item_id: &str) -> Vec<Row<'e>> {
    rows_of(events, item_id).into_iter().filter(|row| row.0 == "item.completed").collect()
}
fn status(text: &str) -> Option<String> {
    Some(text.to_owned())
}
/// The three rows a finished call writes, on one turn, of one owner.
fn settled<'e>(item_id: &'e str, turn_id: Option<&'e str>, agent_id: Option<&'e str>) -> Vec<Row<'e>> {
    vec![
        ("item.updated", Some(item_id), turn_id, agent_id, status("inProgress")),
        ("content.delta", Some(item_id), turn_id, agent_id, None),
        ("item.completed", Some(item_id), turn_id, agent_id, status("completed")),
    ]
}
/// The chunks a call's `tool_result` becomes, command and file-change output: `(streamKind, itemId, turnId, agentId)`.
fn output_deltas(events: &[RuntimeEvent]) -> Vec<(&str, Option<&str>, Option<&str>, Option<&str>)> {
    let mut found = Vec::new();
    for event in events {
        if let RuntimeEventBody::ContentDelta(payload) = &event.body
            && matches!(payload.stream_kind, RuntimeContentStreamKind::CommandOutput | RuntimeContentStreamKind::FileChangeOutput)
        {
            found.push((payload.stream_kind.as_str(), event.item_id.as_deref(), event.turn_id.as_deref(), event.agent_id.as_deref()));
        }
    }
    found
}

/// The `on_background_shell` calls.
fn with_shell_changes() -> (ClaudeNormalizer, Rc<RefCell<Vec<BackgroundShellChange>>>) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let log = changes.clone();
    let mut options = NormalizerOptions::new("t", fixed_clock(None), counting_ids());
    options.on_background_shell = Some(Rc::new(move |change| log.borrow_mut().push(change)));
    (ClaudeNormalizer::new(options), changes)
}
/// The `on_live_tasks_changed` calls.
fn with_live_sets() -> (ClaudeNormalizer, Rc<RefCell<Vec<Vec<String>>>>) {
    let live = Rc::new(RefCell::new(Vec::new()));
    let log = live.clone();
    let mut options = NormalizerOptions::new("t", fixed_clock(None), counting_ids());
    options.on_live_tasks_changed = Some(Rc::new(move |ids: &IndexSet<String>| log.borrow_mut().push(ids.iter().cloned().collect())));
    (ClaudeNormalizer::new(options), live)
}

// --- subagent activity arrives as complete nested messages ---

/// "turns a subagent's tool_use/tool_result and text into items owned by its task"
#[test]
fn a_subagents_frames_become_items_owned_by_its_task() {
    let normalizer = normalizer();
    feed(
        &normalizer,
        json!({
            "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": "toolu_parent",
            "task_type": "local_agent", "description": "Audit the workflows", "uuid": "u0", "session_id": "s"
        }),
    );
    let nested = |content: Value, uuid: &str| {
        json!({
            "type": "assistant", "parent_tool_use_id": "toolu_parent", "uuid": uuid, "session_id": "s",
            "message": { "role": "assistant", "model": "claude-opus-5", "content": content }
        })
    };
    let tool_use = json!([{ "type": "tool_use", "id": "toolu_child", "name": "Bash", "input": { "command": "ls" } }]);
    let started = feed(&normalizer, nested(tool_use, "u1"));
    let started = first_of(&started, "item.started");
    assert_eq!(started.item_id.as_deref(), Some("toolu_child"));
    assert_eq!(started.agent_id.as_deref(), Some("task-1"), "attributed to the owning task, never the parent");
    assert_eq!(payload_of(started)["itemType"], "command_execution");

    let completed = feed(&normalizer, nested_result("toolu_child", "a.txt", false, "toolu_parent"));
    assert_eq!(
        completions_of(&completed, "toolu_child"),
        [("item.completed", Some("toolu_child"), None, Some("task-1"), status("completed"))]
    );

    let prose = feed(&normalizer, nested(json!([{ "type": "text", "text": "Done: 3 issues." }]), "u3"));
    assert_eq!(first_of(&prose, "content.delta").as_content_delta().unwrap().payload.delta, "Done: 3 issues.");
    assert!(prose.iter().all(|event| event.agent_id.as_deref() == Some("task-1")), "the subagent's prose stays in its drill-in");
}

// --- a RESUMED subagent keeps its old parent_tool_use_id ---

/// `task_started` of a resumed agent: a NEW tool_use and no description.
fn resumed_started() -> Value {
    json!({
        "type": "system", "subtype": "task_started", "task_id": "task-r", "tool_use_id": "toolu_new", "task_type": "local_agent",
        "uuid": "u0", "session_id": "s"
    })
}
/// Its first progress, which names it.
fn resumed_progress(description: &str) -> Value {
    json!({
        "type": "system", "subtype": "task_progress", "task_id": "task-r", "tool_use_id": "toolu_new", "description": description,
        "subagent_type": "general-purpose", "usage": { "total_tokens": 10, "tool_uses": 1, "duration_ms": 5 },
        "last_tool_name": "Bash", "uuid": "u2", "session_id": "s"
    })
}

/// "holds its frames until a task carries the same description, then attributes them"
#[test]
fn a_resumed_agents_frames_wait_for_a_description() {
    let normalizer = normalizer();
    feed(&normalizer, resumed_started());
    let resumed = json!({ "task_description": "Audit PM sheet Vas Raquel", "subagent_type": "general-purpose" });
    // The resumed agent's frames name the ORIGINAL session's tool_use.
    let call = nested_tool_use_of("toolu_child", "Bash", json!({ "command": "ls" }), "toolu_old");
    assert_eq!(feed(&normalizer, with(call, &resumed)), [], "unattributable frames are held, never shown as the parent's work");
    let flushed = feed(&normalizer, resumed_progress("Audit PM sheet Vas Raquel"));
    assert_eq!(
        rows_of(&flushed, "toolu_child"),
        [("item.started", Some("toolu_child"), None, Some("task-r"), status("inProgress"))],
        "the held frame is replayed once the description names the task"
    );
    let done = feed(&normalizer, with(nested_result("toolu_child", "ok", false, "toolu_old"), &resumed));
    assert_eq!(completions_of(&done, "toolu_child")[0].3, Some("task-r"), "later frames resolve through the remembered alias");
}

/// "replays its held frames when the background level is the first to describe it"
#[test]
fn the_background_level_replays_the_frames_of_an_agent_it_describes_first() {
    let normalizer = normalizer();
    feed(&normalizer, resumed_started());
    let resumed = json!({ "task_description": "Audit PM sheet" });
    let call = |id: &str| with(nested_tool_use_of(id, "Bash", json!({ "command": "ls" }), "toolu_old"), &resumed);
    let level = json!({
        "type": "system", "subtype": "background_tasks_changed", "uuid": "u1", "session_id": "s",
        "tasks": [{ "task_id": "task-r", "task_type": "local_agent", "description": "Audit PM sheet" }]
    });
    let events: Vec<_> = [call("toolu_1"), level, call("toolu_2")].into_iter().flat_map(|frame| feed(&normalizer, frame)).collect();
    let started: Vec<_> =
        of_type(&events, "item.started").iter().map(|event| (event.item_id.as_deref(), event.agent_id.as_deref())).collect();
    assert_eq!(started, [(Some("toolu_1"), Some("task-r")), (Some("toolu_2"), Some("task-r"))]);
}

// --- an agent's start carries the prompt its launch was given ---

fn task_started(extra: Value) -> Value {
    let frame = json!({
        "type": "system", "subtype": "task_started", "task_id": "task-r", "task_type": "local_agent", "description": "Audit the store",
        "uuid": "u-start", "session_id": "s"
    });
    with(frame, &extra)
}
/// The one `task.started` of the events.
fn start_of(events: &[RuntimeEvent]) -> TaskStartedPayload {
    first_of(events, "task.started").as_task_started().unwrap().payload.clone()
}

/// "a resumed agent's start — same task, a new launching call — carries the resume's own prompt"
#[test]
fn a_resumed_agents_start_carries_the_resumes_own_prompt() {
    let normalizer = normalizer();
    let first = start_of(&feed(&normalizer, task_started(json!({ "tool_use_id": "toolu_first", "prompt": "Audit the store." }))));
    assert_eq!(first.prompt.as_deref(), Some("Audit the store."));
    feed(
        &normalizer,
        json!({
            "type": "system", "subtype": "task_notification", "task_id": "task-r", "tool_use_id": "toolu_first", "status": "completed",
            "summary": "Done.", "uuid": "u-note", "session_id": "s"
        }),
    );
    // The resume: the SAME task id under a NEW call (fixtures README obs. 4), with a message of its own.
    let resume = json!({ "tool_use_id": "toolu_second", "is_backgrounded": true, "prompt": "Now check the tests too." });
    let resumed = start_of(&feed(&normalizer, task_started(resume)));
    assert_eq!(resumed.linkage.tool_use_id.as_deref(), Some("toolu_second"));
    assert_eq!(resumed.prompt.as_deref(), Some("Now check the tests too."));
    // A resume that names no prompt carries none, never the earlier launch's.
    let silent = start_of(&feed(&normalizer, task_started(json!({ "tool_use_id": "toolu_third", "is_backgrounded": true }))));
    assert_eq!(silent.linkage.tool_use_id.as_deref(), Some("toolu_third"));
    assert_eq!(silent.prompt, None);
}

/// "a start whose frame names no prompt takes the one its own launching Agent call carried"
#[test]
fn a_start_without_a_prompt_takes_its_launching_calls() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    let input = json!({ "description": "Audit the store", "prompt": "From the call's input." });
    stream(&normalizer, tool_start("toolu_call", "Agent", input));
    let start = start_of(&feed(&normalizer, task_started(json!({ "tool_use_id": "toolu_call" }))));
    assert_eq!(start.prompt.as_deref(), Some("From the call's input."));
}

/// "a shell's start never carries a prompt, whatever its frame or its call named"
#[test]
fn a_shells_start_never_carries_a_prompt() {
    let shell = json!({
        "task_id": "bsh", "tool_use_id": "toolu_bash", "task_type": "local_bash", "is_backgrounded": true,
        "description": "Start the dev server", "prompt": "pnpm dev"
    });
    assert_eq!(start_of(&feed(&normalizer(), task_started(shell))).prompt, None);
}

// --- Background shells ---

const BASH_TOOL_USE_ID: &str = "toolu_bg1";
const SHELL_TASK_ID: &str = "bvf4wz8g5";

/// The `content_block_start` that registers the launching Bash call.
fn launch_bash(normalizer: &ClaudeNormalizer, input: Value) {
    stream(normalizer, tool_start(BASH_TOOL_USE_ID, "Bash", input));
}
fn shell_started(extra: Value) -> Value {
    let frame = json!({
        "type": "system", "subtype": "task_started", "task_id": SHELL_TASK_ID, "tool_use_id": BASH_TOOL_USE_ID,
        "description": "Run the daemon and api suites", "task_type": "local_bash", "uuid": "u", "session_id": "s"
    });
    with(frame, &extra)
}
fn launch_result(text: &str) -> Value {
    json!({
        "type": "user", "uuid": "u", "session_id": "s", "parent_tool_use_id": null,
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": BASH_TOOL_USE_ID, "content": text, "is_error": false }]
        }
    })
}
fn notification(extra: Value) -> Value {
    let frame = json!({
        "type": "system", "subtype": "task_notification", "task_id": SHELL_TASK_ID, "tool_use_id": BASH_TOOL_USE_ID, "status": "completed",
        "output_file": "/var/lib/orquester/tmp/claude-999/x/tasks/bvf4wz8g5.output",
        "summary": "Background command \"Run the daemon and api suites\" completed (exit code 0)", "uuid": "u", "session_id": "s"
    });
    with(frame, &extra)
}
fn task_updated(task_id: &str, patch: Value) -> Value {
    json!({ "type": "system", "subtype": "task_updated", "task_id": task_id, "patch": patch, "uuid": "u", "session_id": "s" })
}
fn background_tasks(tasks: Value) -> Value {
    json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks, "uuid": "u", "session_id": "s" })
}
/// A turn with a background shell on the roster.
fn start_shell(normalizer: &ClaudeNormalizer) {
    begin(normalizer, "turn-1");
    launch_bash(normalizer, json!({ "command": "pnpm test", "run_in_background": true }));
    feed(normalizer, shell_started(json!({ "is_backgrounded": true })));
}
fn stop() -> BackgroundShellChange {
    BackgroundShellChange::Stop { task_id: SHELL_TASK_ID.to_owned() }
}

// --- a FOREGROUND Bash is a tool row, never a roster row ---

/// "is not surfaced at all: no task rows, no liveness, no shell item"
#[test]
fn a_foreground_bash_is_not_surfaced_at_all() {
    let (normalizer, live) = with_live_sets();
    begin(&normalizer, "turn-1");
    launch_bash(&normalizer, json!({ "command": "pnpm check", "description": "Typecheck" }));

    let started = feed(&normalizer, shell_started(json!({ "is_backgrounded": false })));
    assert!(of_type(&started, "task.started").is_empty(), "a blocking Bash call is already its own tool row");
    assert!(of_type(&started, "item.started").is_empty());
    assert!(normalizer.live_tasks().is_empty(), "and it is not background work");
    assert!(live.borrow().is_empty(), "so the liveness set never moved");

    // Its bookend is just as invisible: the roster must not learn about it on the way out either.
    let done = feed(&normalizer, notification(json!({ "output_file": "", "summary": "Typecheck" })));
    assert!(of_type(&done, "task.completed").is_empty());
}

/// "a later move to the background PROMOTES it: task.started, its shell item, then the update"
#[test]
fn a_later_move_to_the_background_promotes_it() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    launch_bash(&normalizer, json!({ "command": "pnpm test", "description": "Run the suites" }));
    feed(&normalizer, shell_started(json!({ "is_backgrounded": false })));

    let promoted = feed(&normalizer, task_updated(SHELL_TASK_ID, json!({ "is_backgrounded": true })));
    assert_eq!(types(&promoted), ["task.started", "item.started", "task.updated"]);
    let start = payload_of(&promoted[0]);
    assert_eq!(start["taskId"], SHELL_TASK_ID);
    assert_eq!(start["isBackgrounded"], true);
    assert_eq!(start["description"], "Run the daemon and api suites");
    assert_eq!(start["taskType"], "local_bash", "the linkage rides the row, as on every task row");
    assert_eq!(start["toolUseId"], BASH_TOOL_USE_ID);
    assert!(normalizer.live_tasks().contains(SHELL_TASK_ID));
    assert_eq!(payload_of(&promoted[2])["isBackgrounded"], true);
}

// --- a background shell carries its command and its output ---

/// "surfaces the task and opens a command_execution item attributed to it"
#[test]
fn a_background_shell_opens_a_command_item() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    let input = json!({ "command": "pnpm -r test\n# second line never reaches the row", "description": "Run the daemon and api suites" });
    launch_bash(&normalizer, with(input.clone(), &json!({ "run_in_background": true })));
    let started = feed(&normalizer, shell_started(json!({ "is_backgrounded": true })));
    assert_eq!(payload_of(first_of(&started, "task.started"))["isBackgrounded"], true);

    let item = first_of(&started, "item.started");
    assert_eq!(item.item_id.as_deref(), Some("bgshell:bvf4wz8g5"));
    assert_eq!(item.agent_id.as_deref(), Some(SHELL_TASK_ID));
    assert_eq!(item.turn_id.as_deref(), Some("turn-1"));
    let expected = json!({
        "itemType": "command_execution",
        "status": "inProgress",
        "title": "Background shell",
        "detail": "pnpm -r test",
        "data": { "toolName": "Bash", "input": input, "background": true },
        "agentId": SHELL_TASK_ID
    });
    assert_eq!(payload_of(item), expected, "the first line of the command, never the whole script");
}

/// "parses the output file out of the launch tool_result and asks the session to tail it"
#[test]
fn the_launch_tool_result_names_the_file_to_tail() {
    let (normalizer, changes) = with_shell_changes();
    start_shell(&normalizer);
    let output_file = format!("/var/lib/orquester/tmp/claude-999/-var-lib-orquester/1ea82399/tasks/{SHELL_TASK_ID}.output");
    let text = format!(
        "Command running in background with ID: {SHELL_TASK_ID}. Output is being written to: {output_file}. You will be notified when it \
         completes. To check interim output, use Read on that file path."
    );
    feed(&normalizer, launch_result(&text));
    let tail = BackgroundShellChange::Tail { task_id: SHELL_TASK_ID.to_owned(), output_file: output_file.clone() };
    assert_eq!(*changes.borrow(), [tail]);

    // And the path rides the linkage from then on.
    let progressed = feed(&normalizer, task_updated(SHELL_TASK_ID, json!({ "status": "running" })));
    assert_eq!(payload_of(first_of(&progressed, "task.updated"))["outputFile"], output_file);
}

/// "never tails a file that a result only quotes the launch sentence for"
#[test]
fn a_quoted_launch_sentence_is_not_a_launch() {
    let quoted = "Command running in background with ID: x1. Output is being written to: /home/u/private.txt. You will be notified when it \
                  completes.";
    for (name, input) in [
        ("Read", json!({ "file_path": "/w/notes.md" })),
        ("Bash", json!({ "command": "cat notes.md" })),
        ("Agent", json!({ "prompt": "read the notes", "run_in_background": true })),
    ] {
        let (normalizer, changes) = with_shell_changes();
        begin(&normalizer, "turn-1");
        stream(&normalizer, tool_start(BASH_TOOL_USE_ID, name, input));
        feed(&normalizer, launch_result(quoted));
        assert!(changes.borrow().is_empty(), "{name}");
    }
}

/// "a launch tool_result that beats the task's start keeps its file on the start row"
#[test]
fn an_early_launch_result_keeps_its_file_on_the_start_row() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    launch_bash(&normalizer, json!({ "command": "pnpm test", "run_in_background": true }));
    let output_file = format!("/tmp/{SHELL_TASK_ID}.output");
    let text = format!(
        "Command running in background with ID: {SHELL_TASK_ID}. Output is being written to: {output_file}. You will be notified when it \
         completes."
    );
    feed(&normalizer, launch_result(&text));
    let started = feed(&normalizer, shell_started(json!({ "is_backgrounded": true })));
    assert_eq!(start_of(&started).linkage.output_file, Some(output_file));
}

/// "tails a command the CLI itself moved to the background"
#[test]
fn a_command_the_cli_moved_to_the_background_is_tailed() {
    let (normalizer, changes) = with_shell_changes();
    begin(&normalizer, "turn-1");
    launch_bash(&normalizer, json!({ "command": "pnpm test" }));
    let output_file = format!("/tmp/{SHELL_TASK_ID}.output");
    let text = format!(
        "Command running in background with ID: {SHELL_TASK_ID}. Output is being written to: {output_file}. You will be notified when it \
         completes."
    );
    let result = json!({ "stdout": "", "stderr": "", "interrupted": false, "backgroundTaskId": SHELL_TASK_ID });
    feed(&normalizer, with(launch_result(&text), &json!({ "tool_use_result": result })));
    assert_eq!(*changes.borrow(), [BackgroundShellChange::Tail { task_id: SHELL_TASK_ID.to_owned(), output_file }]);
}

/// "keeps a ~-abbreviated path verbatim — resolving it is the session's job"
#[test]
fn a_home_abbreviated_path_is_kept_verbatim() {
    let (normalizer, changes) = with_shell_changes();
    start_shell(&normalizer);
    let output_file = format!("~/tmp/claude-999/x/tasks/{SHELL_TASK_ID}.output");
    let text = format!(
        "Command running in background with ID: {SHELL_TASK_ID}. Output is being written to: {output_file}. You will be notified when it \
         completes."
    );
    feed(&normalizer, launch_result(&text));
    assert_eq!(*changes.borrow(), [BackgroundShellChange::Tail { task_id: SHELL_TASK_ID.to_owned(), output_file }]);
}

/// "closes the item BEFORE the task row and carries the exit code on both"
#[test]
fn the_shell_item_closes_before_the_task_row() {
    let (normalizer, changes) = with_shell_changes();
    start_shell(&normalizer);
    let done = feed(&normalizer, notification(json!({})));
    let order: Vec<_> = types(&done).into_iter().filter(|kind| matches!(*kind, "item.completed" | "task.completed")).collect();
    // Ingestion closes the output buffer on item.completed, so the item settles first.
    assert_eq!(order, ["item.completed", "task.completed"]);
    let item = payload_of(first_of(&done, "item.completed"));
    assert_eq!(item["status"], "completed");
    assert_eq!(item["data"]["exitCode"], 0);
    let task = payload_of(first_of(&done, "task.completed"));
    assert_eq!(task["status"], "completed");
    assert_eq!(task["exitCode"], 0);
    assert_eq!(*changes.borrow(), [stop()]);
}

/// "a non-zero exit fails the item even when the notification says completed"
#[test]
fn a_non_zero_exit_fails_the_item() {
    let normalizer = normalizer();
    start_shell(&normalizer);
    let summary = "Background command \"Run the daemon and api suites\" completed (exit code 2)";
    let done = feed(&normalizer, notification(json!({ "summary": summary })));
    let item = payload_of(first_of(&done, "item.completed"));
    assert_eq!(item["status"], "failed");
    assert_eq!(item["data"]["exitCode"], 2);
    assert_eq!(payload_of(first_of(&done, "task.completed"))["exitCode"], 2);
}

/// "an unknown exit code leaves the item's verdict to the notification"
#[test]
fn an_unknown_exit_code_leaves_the_verdict_to_the_notification() {
    let normalizer = normalizer();
    start_shell(&normalizer);
    let done = feed(&normalizer, notification(json!({ "status": "failed", "summary": "Background command died" })));
    let item = payload_of(first_of(&done, "item.completed"));
    assert_eq!(item["status"], "failed");
    assert_eq!(item["data"].get("exitCode"), None);
    assert_eq!(payload_of(first_of(&done, "task.completed")).get("exitCode"), None);
}

/// "an ambient or skip_transcript task is never surfaced"
#[test]
fn a_housekeeping_task_is_never_surfaced() {
    for flag in ["ambient", "skip_transcript"] {
        let normalizer = normalizer();
        begin(&normalizer, "turn-1");
        let mut extra = json!({ "is_backgrounded": true, "task_type": "local_agent" });
        extra[flag] = json!(true);
        let started = feed(&normalizer, shell_started(extra));
        assert!(of_type(&started, "task.started").is_empty(), "{flag} is housekeeping, not activity");
        assert!(normalizer.live_tasks().is_empty(), "{flag}");
    }
}

/// "closeLiveTasks fails the open shell item and stops its tail"
#[test]
fn close_live_tasks_fails_the_open_shell_item() {
    let (normalizer, changes) = with_shell_changes();
    start_shell(&normalizer);
    changes.borrow_mut().clear();

    let closed = normalizer.close_live_tasks();
    assert_eq!(types(&closed), ["item.completed", "task.completed"]);
    let item = payload_of(&closed[0]);
    assert_eq!(item["status"], "failed");
    assert_eq!(item["detail"], "stopped with the session");
    assert_eq!(payload_of(&closed[1])["status"], "stopped");
    assert_eq!(*changes.borrow(), [stop()]);
}

// --- background_tasks_changed is a LEVEL, not an edge ---

/// "never invents a terminal status for a task missing from the snapshot"
#[test]
fn the_level_never_invents_a_terminal_status() {
    let (normalizer, live) = with_live_sets();
    start_shell(&normalizer);
    assert_eq!(live.borrow().last().unwrap(), &[SHELL_TASK_ID]);

    // In the live capture this empty level arrives BEFORE the completion bookends. Closing the task here wrote a "Task stopped" row that the
    // roster fold then kept forever.
    assert_eq!(feed(&normalizer, background_tasks(json!([]))), [], "it is not a roster event at all");
    assert!(normalizer.live_tasks().is_empty(), "but liveness clears, so Monitoring goes away");
    assert!(live.borrow().last().unwrap().is_empty());

    // The real bookend still lands, with the real status.
    let done = feed(&normalizer, notification(json!({})));
    assert_eq!(payload_of(first_of(&done, "task.completed"))["status"], "completed");
}

/// "a frame whose shape drifted is an error row, and drops no live task"
#[test]
fn a_frame_whose_shape_drifted_is_an_error_row() {
    let normalizer = normalizer();
    feed(&normalizer, shell_started(json!({ "is_backgrounded": true })));
    let system = |rest: Value| with(json!({ "type": "system", "uuid": "u", "session_id": "s" }), &rest);
    let undefined = |key: &str| format!("Cannot read properties of undefined (reading '{key}')");
    for (frame, reason) in [
        (system(json!({ "subtype": "background_tasks_changed" })), "message.tasks is not iterable".to_owned()),
        (
            system(json!({ "subtype": "background_tasks_changed", "tasks": [null] })),
            undefined("task_id"),
        ),
        (system(json!({ "subtype": "task_updated", "task_id": SHELL_TASK_ID })), undefined("is_backgrounded")),
        (json!({ "type": "stream_event", "uuid": "u", "session_id": "s", "parent_tool_use_id": null }), undefined("type")),
    ] {
        let events = feed(&normalizer, frame.clone());
        let expected = json!({ "message": format!("Failed to process a Claude frame: {reason}"), "class": "unknown", "detail": frame });
        assert_eq!(payload_of(first_of(&events, "runtime.error")), expected);
    }
    assert!(normalizer.live_tasks().contains(SHELL_TASK_ID));
}

/// "a field of another type than the CLI declares is left out of its row, and the row keeps the frame as it came"
#[test]
fn a_field_of_another_type_is_left_out_of_its_row() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    let system = |rest: Value| with(json!({ "type": "system", "uuid": "u", "session_id": "s" }), &rest);
    let started = system(json!({ "subtype": "task_started", "task_id": "t1", "task_type": ["x"], "description": { "a": 1 }, "workflow_name": 3 }));
    let events = feed(&normalizer, started.clone());
    let start = first_of(&events, "task.started");
    assert_eq!(payload_of(start), json!({ "taskId": "t1" }));
    assert_eq!(start.raw.as_ref().unwrap().payload, started);
    let ended = system(json!({ "subtype": "task_notification", "task_id": "t1", "status": "requesting", "summary": [[]] }));
    assert_eq!(payload_of(first_of(&feed(&normalizer, ended), "task.completed")), json!({ "taskId": "t1", "status": "stopped" }));
    let denied = system(json!({ "subtype": "permission_denied", "tool_name": "Bash", "tool_use_id": "toolu_1", "decision_reason": 5, "message": "Denied" }));
    let expected = json!({ "toolName": "Bash", "toolUseId": "toolu_1", "reason": "Denied" });
    assert_eq!(payload_of(first_of(&feed(&normalizer, denied), "tool.denied")), expected);
    let unknown = system(json!({ "type": ["tool_progress"], "tool_name": 5 }));
    let expected = "Claude SDK message 'tool_progress' is not handled: {\"tool_name\":5}";
    assert_eq!(payload_of(first_of(&feed(&normalizer, unknown), "runtime.warning"))["message"], expected);
    feed(&normalizer, system(json!({ "subtype": "task_started", "task_id": "t2", "tool_use_id": "toolu_p" })));
    let message = json!({ "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_c", "name": "Bash", "input": {} }] });
    assert!(feed(&normalizer, system(json!({ "type": "assistant", "parent_tool_use_id": ["toolu_p"], "message": message }))).is_empty());
}

/// "a stream block that is no block, or whose text is no text, is an error row"
#[test]
fn a_stream_block_that_is_no_block_is_an_error_row() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    for (event, key) in [
        (json!({ "type": "content_block_start", "index": 0, "content_block": "x" }), "type"),
        (json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "toolu_1", "name": 3 } }), "trim"),
        (json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": 3 } }), "length"),
    ] {
        let events = stream(&normalizer, event);
        let expected = format!("Failed to process a Claude frame: Cannot read properties of undefined (reading '{key}')");
        assert_eq!(payload_of(first_of(&events, "runtime.error"))["message"], expected);
    }
}

/// "a malformed frame of a held message is an error row, and the turn that replays it opens"
#[test]
fn a_malformed_held_frame_is_an_error_row_of_the_turn_that_replays_it() {
    let normalizer = normalizer();
    stream(&normalizer, message_start("m1"));
    stream(&normalizer, json!({ "type": "content_block_delta", "index": 0 }));
    stream(&normalizer, block_delta(json!({ "type": "text_delta", "text": "Hi" })));
    let events = begin(&normalizer, "turn-1");
    assert_eq!(of_type(&events, "runtime.error").len(), 1);
    let error = payload_of(first_of(&events, "runtime.error"));
    assert_eq!(error["message"], "Failed to process a Claude frame: Cannot read properties of undefined (reading 'type')");
    assert_eq!(payload_of(first_of(&events, "content.delta"))["delta"], "Hi");
}

/// "answers the host's liveness check by the CLI's own accounting, never by silence"
#[test]
fn liveness_follows_the_clis_own_accounting() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    assert_eq!(normalizer.background_task_live(SHELL_TASK_ID), None, "a task it never named");
    launch_bash(&normalizer, json!({ "command": "pnpm test > /tmp/suite.log 2>&1", "run_in_background": true }));
    feed(&normalizer, shell_started(json!({ "is_backgrounded": true })));
    normalizer.complete_turn(RuntimeTurnState::Completed, None, None);
    // However long the shell says nothing, the CLI still lists it as live.
    let listed = json!([{ "task_id": SHELL_TASK_ID, "task_type": "local_bash", "description": "pnpm test" }]);
    feed(&normalizer, background_tasks(listed));
    assert_eq!(normalizer.background_task_live(SHELL_TASK_ID), Some(true));
    // Its process ended: the CLI drops it from its live set before the bookends.
    feed(&normalizer, background_tasks(json!([])));
    assert_eq!(normalizer.background_task_live(SHELL_TASK_ID), Some(false));
}

/// "still registers a task it names first, and leaves orphan notifications alone"
#[test]
fn the_level_names_a_task_an_orphan_notification_closes() {
    let normalizer = normalizer();
    feed(&normalizer, background_tasks(json!([{ "task_id": "orphan-1", "task_type": "local_bash", "description": "Sleep then print" }])));
    // A resumed CLI reports the work it adopted, with no `task_started` of ours behind it. That row must still reach the roster.
    let done = feed(
        &normalizer,
        json!({
            "type": "system", "subtype": "task_notification", "task_id": "orphan-1", "status": "stopped", "output_file": "",
            "summary": "Orphaned by a previous Claude Code process exit", "uuid": "u", "session_id": "s"
        }),
    );
    let completed = payload_of(first_of(&done, "task.completed"));
    assert_eq!(completed["status"], "stopped");
    assert_eq!(completed["title"], "Sleep then print", "with what the level knew of it");
}

// --- a task keeps its own description through progress frames ---

/// "does not retitle a task from its progress frames' live-activity description"
#[test]
fn progress_never_retitles_a_task() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    feed(
        &normalizer,
        json!({
            "type": "system", "uuid": "u", "session_id": "s", "subtype": "task_started", "task_id": "a1", "tool_use_id": "toolu_1",
            "description": "Audit the workflows", "subagent_type": "Explore", "task_type": "local_agent", "is_backgrounded": false
        }),
    );
    let progress = feed(
        &normalizer,
        json!({
            "type": "system", "uuid": "u", "session_id": "s", "subtype": "task_progress", "task_id": "a1", "tool_use_id": "toolu_1",
            "description": "Reading b.txt", "usage": { "total_tokens": 10, "tool_uses": 1, "duration_ms": 5 }
        }),
    );
    let payload = payload_of(first_of(&progress, "task.progress"));
    assert_eq!(payload["title"], "Audit the workflows", "the linkage title is the task's own description");
    assert_eq!(payload["description"], "Reading b.txt", "the live activity still rides `description`");
}

// --- a subagent's thinking is its own, not the parent's ---

const THINKER_CALL: &str = "toolu_01Qxuz9M5tRG9F866QNUQNuP";

/// Frames quoted from a live 2.1.278 thread: the CLI forwards a subagent's narration as COMPLETE `assistant` messages carrying
/// `parent_tool_use_id`, `subagent_type` and `task_description`, text blocks and `thinking` blocks alike.
fn nested_agent() -> ClaudeNormalizer {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    feed(
        &normalizer,
        json!({
            "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": THINKER_CALL, "task_type": "local_agent",
            "subagent_type": "general-purpose", "description": "Persist composer draft across unmount", "uuid": "u0", "session_id": "s"
        }),
    );
    normalizer
}
fn nested_assistant(content: Value) -> Value {
    json!({
        "type": "assistant", "parent_tool_use_id": THINKER_CALL, "subagent_type": "general-purpose",
        "task_description": "Persist composer draft across unmount", "uuid": "u1", "session_id": "s",
        "message": { "id": "msg_011CfJsDz939kZ35rjjx92a8", "role": "assistant", "model": "claude-opus-5", "content": content }
    })
}
/// The item ids of the `kind` events about an item of this type.
fn items<'e>(events: &'e [RuntimeEvent], kind: &str, item_type: &str) -> Vec<&'e str> {
    let of_kind = of_type(events, kind).into_iter().filter(|event| payload_of(event)["itemType"] == item_type);
    of_kind.filter_map(|event| event.item_id.as_deref()).collect()
}

/// "projects a nested thinking block as the agent's own reasoning row"
#[test]
fn a_nested_thinking_block_is_the_agents_reasoning_row() {
    let thinking = "I'll run the typecheck first and read through the relevant files.";
    let block = json!([{ "type": "thinking", "thinking": thinking, "signature": "CAISmwQKpgEIEhgCKkCW" }]);
    let events = feed(&nested_agent(), nested_assistant(block));
    let started = items(&events, "item.started", "reasoning");
    assert_eq!(started.len(), 1, "one reasoning row per nested thinking block");
    let delta = first_of(&events, "content.delta").as_content_delta().unwrap();
    assert_eq!(delta.payload.stream_kind, RuntimeContentStreamKind::ReasoningSummaryText);
    assert_eq!(delta.payload.delta, thinking);
    assert_eq!(items(&events, "item.completed", "reasoning"), started, "the block is one item, start to finish");
    assert!(
        events.iter().all(|event| event.agent_id.as_deref() == Some("task-1")),
        "nothing a subagent thinks is attributed to the parent"
    );
}

/// "keeps the agent's text and its thinking on separate items"
#[test]
fn the_agents_text_and_thinking_are_separate_items() {
    let blocks = json!([
        { "type": "thinking", "thinking": "Check the store first." },
        { "type": "text", "text": "I'll start with the setup, then read the relevant code." }
    ]);
    let events = feed(&nested_agent(), nested_assistant(blocks));
    let reasoning = items(&events, "item.started", "reasoning");
    let prose = items(&events, "item.started", "assistant_message");
    assert_eq!((reasoning.len(), prose.len()), (1, 1));
    assert_ne!(reasoning, prose, "thinking and prose are two rows, never one");
}

/// "a nested stream_event never touches the parent's text block"
#[test]
fn a_nested_stream_event_never_touches_the_parents_text_block() {
    let normalizer = nested_agent();
    let text_start = json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } });
    let text = |text: &str| block_delta(json!({ "type": "text_delta", "text": text }));
    stream(&normalizer, message_start("msg_parent"));
    stream(&normalizer, text_start.clone());
    stream(&normalizer, text("Parent "));
    // The subagent's stream, at the same content index as the parent's open block. Dropped whole: the complete nested frame carries the text.
    for event in [message_start("msg_child"), text_start, text("Child "), json!({ "type": "content_block_stop", "index": 0 })] {
        assert_eq!(stream_of(&normalizer, event, Some(THINKER_CALL)), [], "a nested stream frame produces nothing at all");
    }
    let after = stream(&normalizer, text("again."));
    let deltas = of_type(&after, "content.delta");
    assert_eq!(deltas.len(), 1, "the parent's block is still open and still its own");
    assert_eq!(deltas[0].agent_id, None);
}

// --- A subagent's calls: their owner and their turn ---

/// The parent's Agent call that launched `task-A`.
const AGENT_CALL: &str = "toolu_agent_A";
const AGENT_TASK_ID: &str = "task-A";
const AGENT: Option<&str> = Some(AGENT_TASK_ID);

/// `system/task_started` for the subagent `task-A`, launched by [`AGENT_CALL`].
fn agent_started(extra: Value) -> Value {
    let frame = json!({
        "type": "system", "subtype": "task_started", "task_id": AGENT_TASK_ID, "tool_use_id": AGENT_CALL,
        "description": "Survey the packages", "subagent_type": "Explore", "task_type": "local_agent", "uuid": "u-task", "session_id": "s"
    });
    with(frame, &extra)
}
/// A subagent's `tool_use`: a COMPLETE nested `assistant` frame (fixture 07, line 44).
fn nested_tool_use_of(id: &str, name: &str, input: Value, parent: &str) -> Value {
    json!({
        "type": "assistant", "parent_tool_use_id": parent, "uuid": format!("u-use-{id}"), "session_id": "s",
        "message": {
            "role": "assistant", "model": "claude-sonnet-5",
            "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }]
        }
    })
}
fn nested_tool_use(id: &str, name: &str, input: Value) -> Value {
    nested_tool_use_of(id, name, input, AGENT_CALL)
}
fn nested_bash(id: &str, command: &str) -> Value {
    nested_tool_use(id, "Bash", json!({ "command": command }))
}
/// A subagent's `tool_result`: a nested `user` frame that names only `parent_tool_use_id`, no task id anywhere on it (fixture 07, line 45).
fn nested_result(id: &str, content: &str, is_error: bool, parent: &str) -> Value {
    json!({
        "type": "user", "parent_tool_use_id": parent, "uuid": format!("u-result-{id}"), "session_id": "s",
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error }]
        }
    })
}
fn nested_ok(id: &str, content: &str) -> Value {
    nested_result(id, content, false, AGENT_CALL)
}
/// The parent's own `tool_result`.
fn parent_result(id: &str, content: &str) -> Value {
    json!({
        "type": "user", "uuid": "u-r", "session_id": "s", "parent_tool_use_id": null,
        "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": id, "content": content }] }
    })
}
/// `task-B`, which [`AGENT_TASK_ID`] launched with the call `toolu_B`.
fn inner_started(extra: Value) -> Value {
    let frame = json!({
        "type": "system", "subtype": "task_started", "task_id": "task-B", "tool_use_id": "toolu_B", "description": "Inner",
        "task_type": "local_agent", "uuid": "u-b", "session_id": "s"
    });
    with(frame, &extra)
}
fn inner_call() -> Value {
    nested_tool_use("toolu_B", "Agent", json!({ "description": "Inner", "prompt": "p" }))
}

// --- a subagent's call output carries the call's owner ---

fn subagent_in_turn() -> ClaudeNormalizer {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    feed(&normalizer, agent_started(json!({})));
    normalizer
}

/// "a nested Bash and a nested Write stamp their output with the owning task"
#[test]
fn nested_calls_stamp_their_output_with_the_owner() {
    let normalizer = subagent_in_turn();
    feed(&normalizer, nested_bash("toolu_ls", "ls"));
    let bash = feed(&normalizer, nested_ok("toolu_ls", "a.txt\nb.txt\n"));
    assert_eq!(output_deltas(&bash), [("command_output", Some("toolu_ls"), Some("turn-1"), AGENT)]);

    feed(&normalizer, nested_tool_use("toolu_write", "Write", json!({ "file_path": "/w/c.txt", "content": "c" })));
    let write = feed(&normalizer, nested_ok("toolu_write", "File created successfully at: /w/c.txt"));
    assert_eq!(output_deltas(&write), [("file_change_output", Some("toolu_write"), Some("turn-1"), AGENT)]);
}

/// "a frame held for its owner and a resumed agent's later frames both carry the owner"
#[test]
fn held_and_aliased_frames_both_carry_the_owner() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    feed(&normalizer, resumed_started());
    let resumed = json!({ "task_description": "Audit PM sheet", "subagent_type": "general-purpose" });
    let old = |frame: Value| with(with(frame, &json!({ "parent_tool_use_id": "toolu_old" })), &resumed);
    assert_eq!(feed(&normalizer, old(nested_bash("toolu_1", "ls"))), [], "both frames wait for an owner");
    assert_eq!(feed(&normalizer, old(nested_ok("toolu_1", "one\n"))), []);

    // The first progress names the task: the held frames replay through `flush_pending_nested`.
    let flushed = feed(&normalizer, resumed_progress("Audit PM sheet"));
    assert_eq!(output_deltas(&flushed), [("command_output", Some("toolu_1"), Some("turn-1"), Some("task-r"))]);

    // A later frame resolves through the remembered alias.
    feed(&normalizer, old(nested_bash("toolu_2", "pwd")));
    let aliased = feed(&normalizer, old(nested_ok("toolu_2", "/w\n")));
    assert_eq!(output_deltas(&aliased), [("command_output", Some("toolu_2"), Some("turn-1"), Some("task-r"))]);
}

/// "a resumed agent's call that beats its task's start is replayed by that start, ahead of its result"
#[test]
fn a_call_that_beats_its_tasks_start_is_replayed_by_it() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    let resumed = json!({ "parent_tool_use_id": "toolu_old", "task_description": "Survey the packages" });
    let held = feed(&normalizer, with(nested_bash("toolu_1", "ls"), &resumed));
    assert!(of_type(&held, "item.started").is_empty(), "the call waits for its owner");

    let started = feed(&normalizer, agent_started(json!({})));
    let rows: Vec<_> = started.iter().map(|event| (event.event_type().as_str(), event.agent_id.as_deref())).collect();
    assert_eq!(rows, [("task.started", None), ("item.started", AGENT)]);
    let done = feed(&normalizer, with(nested_ok("toolu_1", "one\n"), &resumed));
    assert_eq!(output_deltas(&done), [("command_output", Some("toolu_1"), Some("turn-1"), AGENT)]);
}

/// "a depth-2 agent's output carries the innermost agent, as the call's rows do"
#[test]
fn a_depth_2_agents_output_carries_the_innermost_agent() {
    let normalizer = subagent_in_turn();
    // task-A launches task-B; task-B's frames name task-B's own launching call.
    feed(&normalizer, inner_call());
    feed(&normalizer, inner_started(json!({})));
    let started = feed(&normalizer, nested_tool_use_of("toolu_C", "Bash", json!({ "command": "ls" }), "toolu_B"));
    assert_eq!(rows_of(&started, "toolu_C"), [("item.started", Some("toolu_C"), Some("turn-1"), Some("task-B"), status("inProgress"))]);
    let done = feed(&normalizer, nested_result("toolu_C", "x\n", false, "toolu_B"));
    assert_eq!(output_deltas(&done), [("command_output", Some("toolu_C"), Some("turn-1"), Some("task-B"))]);
}

/// "a subagent's background launch: its placeholder carries the subagent, the shell's chunks the shell"
#[test]
fn a_subagents_background_launch_splits_placeholder_and_chunks() {
    let normalizer = subagent_in_turn();
    feed(&normalizer, nested_tool_use("toolu_S", "Bash", json!({ "command": "pnpm dev", "run_in_background": true })));
    feed(
        &normalizer,
        json!({
            "type": "system", "subtype": "task_started", "task_id": "bsh", "tool_use_id": "toolu_S", "description": "Start the dev server",
            "task_type": "local_bash", "is_backgrounded": true, "uuid": "u-bsh", "session_id": "s"
        }),
    );
    let text = "Command running in background with ID: bsh. Output is being written to: /var/lib/orquester/tmp/claude-999/x/tasks/bsh.output. \
                You will be notified when it completes.";
    let placeholder = feed(&normalizer, nested_ok("toolu_S", text));
    assert_eq!(output_deltas(&placeholder), [("command_output", Some("toolu_S"), Some("turn-1"), AGENT)]);
    let chunks = normalizer.background_shell_output("bsh", "ready on :5173\n");
    assert_eq!(chunks[0].item_id.as_deref(), Some("bgshell:bsh"));
    assert_eq!(chunks[0].agent_id.as_deref(), Some("bsh"), "the shell's own chunks keep the shell's id");
}

/// The `tool.denied` of the events: `(toolName, agentId, payload.agentId)`.
fn denial(events: &[RuntimeEvent]) -> (String, Option<&str>, Option<&str>) {
    let RuntimeEvent { base, body: RuntimeEventBody::ToolDenied(payload) } = first_of(events, "tool.denied") else { unreachable!() };
    (payload.tool_name.clone(), base.agent_id.as_deref(), payload.agent_id.as_deref())
}

/// "a CLI-denied subagent Bash carries its owner on the output and on the denial"
#[test]
fn a_denied_subagent_bash_carries_its_owner() {
    let normalizer = subagent_in_turn();
    feed(&normalizer, nested_bash("toolu_D", "sleep 120 && echo woke"));
    let error = "<tool_use_error>Blocked: sleep 120 followed by: echo woke.</tool_use_error>";
    let denied = feed(&normalizer, nested_result("toolu_D", error, true, AGENT_CALL));
    assert_eq!(output_deltas(&denied), [("command_output", Some("toolu_D"), Some("turn-1"), AGENT)]);
    assert_eq!(denial(&denied), ("Bash".to_owned(), AGENT, AGENT));
}

/// "a denial for a call the adapter never saw still names the subagent that raised it"
#[test]
fn a_denial_of_an_unseen_call_names_the_subagent() {
    let error = "<tool_use_error>Blocked: rm -rf /</tool_use_error>";
    let denied = feed(&subagent_in_turn(), nested_result("toolu_unseen", error, true, AGENT_CALL));
    assert_eq!(denial(&denied), ("unknown".to_owned(), AGENT, AGENT));
}

/// "the parent's own output carries no owner"
#[test]
fn the_parents_own_output_carries_no_owner() {
    for fixture in ["02-tool-read-auto-allowed.ndjson", "16-errors.ndjson"] {
        let events = replay_claude_fixture(fixture).events;
        let output = output_deltas(&events);
        assert!(!output.is_empty(), "{fixture} streams the parent's output");
        assert!(output.iter().all(|(_, _, _, agent_id)| agent_id.is_none()), "{fixture}");
    }
}

// --- a background subagent outlives the parent's turn ---

/// The `result` that ends the parent's turn: the agent is still working.
fn end_parent_turn(normalizer: &ClaudeNormalizer) -> Vec<RuntimeEvent> {
    feed(
        normalizer,
        json!({
            "type": "result", "subtype": "success", "is_error": false, "result": "", "stop_reason": "end_turn", "num_turns": 1,
            "session_id": "s", "uuid": "u-result", "usage": {}, "modelUsage": {}, "total_cost_usd": 0, "duration_ms": 1,
            "duration_api_ms": 1, "permission_denials": []
        }),
    )
}
/// The CLI 2.1.280 default: the parent's Agent call answers at once with an `async_launched` placeholder, and the agent runs on after the
/// parent's turn ends (`AgentInput.run_in_background` defaults to true).
fn launched_as(task_started: Value) -> ClaudeNormalizer {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    let input = json!({ "description": "Survey the packages", "prompt": "p", "run_in_background": true });
    stream(&normalizer, tool_start(AGENT_CALL, "Agent", input));
    feed(&normalizer, agent_started(task_started));
    feed(&normalizer, parent_result(AGENT_CALL, "Async agent launched successfully."));
    normalizer
}
fn launched() -> ClaudeNormalizer {
    launched_as(json!({ "is_backgrounded": true }))
}
/// A call closed `failed` because its owner ended.
fn forced<'e>(item_id: &'e str, turn_id: Option<&'e str>) -> Row<'e> {
    ("item.completed", Some(item_id), turn_id, AGENT, status("failed"))
}

/// "a nested tool_result with no parent turn emits its output, stamped and turnless"
#[test]
fn a_nested_result_between_turns_is_stamped_and_turnless() {
    let normalizer = normalizer();
    feed(&normalizer, agent_started(json!({ "is_backgrounded": true })));
    feed(&normalizer, nested_bash("toolu_Y", "ls"));
    let done = feed(&normalizer, nested_ok("toolu_Y", "a.txt\n"));
    assert_eq!(output_deltas(&done), [("command_output", Some("toolu_Y"), None, AGENT)], "nested frames never open a turn");
}

/// "the parent's result leaves the agent's call open; its own result lands whole, on the call's turn"
#[test]
fn the_parents_result_leaves_the_agents_call_open() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5; echo x"));
    let ended = end_parent_turn(&normalizer);
    assert_eq!(of_type(&ended, "turn.completed").len(), 1, "the parent's turn ends");
    assert_eq!(completions_of(&ended, "toolu_X"), [], "a running call is never reported done");

    let done = feed(&normalizer, nested_ok("toolu_X", "x\n"));
    assert_eq!(rows_of(&done, "toolu_X"), settled("toolu_X", Some("turn-1"), AGENT), "one call, one turn, one owner");
    let completed = payload_of(first_of(&done, "item.completed"));
    assert!(completed["data"].get("result").is_some(), "the real result, not a forced completion");
}

/// "neither does the auto-close of a stale synthetic turn"
#[test]
fn a_stale_synthetic_turn_leaves_the_agents_call_open() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5"));
    end_parent_turn(&normalizer);
    begin_synthetic(&normalizer, "turn-syn");
    // `send_turn` closes a stale synthetic turn exactly like this.
    let closed = normalizer.complete_turn(RuntimeTurnState::Completed, None, None);
    assert_eq!(completions_of(&closed, "toolu_X"), []);
    let done = feed(&normalizer, nested_ok("toolu_X", "x\n"));
    assert_eq!(completions_of(&done, "toolu_X")[0].2, Some("turn-1"));
}

/// "the owner's task_notification first closes its open calls, failed, each on its own turn"
#[test]
fn the_owners_notification_first_closes_its_open_calls() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5"));
    end_parent_turn(&normalizer);
    // Started between parent turns: turnless for its whole life.
    feed(&normalizer, nested_bash("toolu_Y", "sleep 9"));
    let ended = feed(
        &normalizer,
        json!({
            "type": "system", "subtype": "task_notification", "task_id": AGENT_TASK_ID, "tool_use_id": AGENT_CALL, "status": "completed",
            "output_file": "", "summary": "Surveyed.", "uuid": "u-note", "session_id": "s"
        }),
    );
    let rows: Vec<_> = ended.iter().map(row).filter(|row| matches!(row.0, "item.completed" | "task.completed")).collect();
    let task = ("task.completed", None, None, None, status("completed"));
    assert_eq!(
        rows,
        [forced("toolu_X", Some("turn-1")), forced("toolu_Y", None), task],
        "a running state never outlives its owner, and the rows settle before the task's"
    );
    // A result that arrives after all has nothing left to complete.
    assert_eq!(completions_of(&feed(&normalizer, nested_ok("toolu_X", "late\n")), "toolu_X"), []);
}

/// "a terminal task_updated closes them too, before its row"
#[test]
fn a_terminal_task_updated_closes_them_too() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5"));
    end_parent_turn(&normalizer);
    let patch = json!({ "status": "killed", "end_time": 1_789_955_074_758_i64 });
    let ended = feed(&normalizer, task_updated(AGENT_TASK_ID, patch));
    let task = ("task.updated", None, None, None, status("cancelled"));
    assert_eq!(ended.iter().map(row).collect::<Vec<_>>(), [forced("toolu_X", Some("turn-1")), task]);
}

/// "an end time no date can hold is left out, and the row is kept"
#[test]
fn an_end_time_no_date_can_hold_is_left_out() {
    let updated = feed(&normalizer(), task_updated("task-1", json!({ "status": "running", "end_time": 1e20 })));
    assert_eq!(payload_of(first_of(&updated, "task.updated")), json!({ "taskId": "task-1", "status": "running" }));
}

/// "a running status patch closes nothing"
#[test]
fn a_running_status_patch_closes_nothing() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5"));
    let updated = feed(&normalizer, task_updated(AGENT_TASK_ID, json!({ "status": "running" })));
    assert_eq!(completions_of(&updated, "toolu_X"), []);
}

/// "closeLiveTasks closes every call a subagent still has open, before the task rows"
#[test]
fn close_live_tasks_closes_every_open_call_of_a_subagent() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5"));
    end_parent_turn(&normalizer);
    feed(&normalizer, nested_bash("toolu_Y", "sleep 9"));
    let closed = normalizer.close_live_tasks();
    let task = ("task.completed", None, None, None, status("stopped"));
    let rows: Vec<_> = closed.iter().map(row).collect();
    assert_eq!(rows, [forced("toolu_X", Some("turn-1")), forced("toolu_Y", None), task]);
}

/// "a foreground agent's calls are still settled at the parent's turn end"
#[test]
fn a_foreground_agents_calls_settle_at_the_parents_turn_end() {
    // `is_backgrounded: false`, and the field absent: fixture 07 and older CLIs.
    for task_started in [json!({ "is_backgrounded": false }), json!({})] {
        let normalizer = launched_as(task_started);
        feed(&normalizer, nested_bash("toolu_X", "ls"));
        let ended = end_parent_turn(&normalizer);
        let closed = completions_of(&ended, "toolu_X");
        assert_eq!(closed.len(), 1);
        assert_eq!((closed[0].2, closed[0].3), (Some("turn-1"), AGENT));
    }
}

/// "a foreground agent running inside a background one works on with it"
#[test]
fn a_foreground_agent_inside_a_background_one_works_on() {
    let normalizer = launched();
    // task-A (background) waits on task-B: B is foreground to A, not to the parent, whose turn ends while both work on.
    feed(&normalizer, inner_call());
    feed(&normalizer, inner_started(json!({ "is_backgrounded": false })));
    feed(&normalizer, nested_tool_use_of("toolu_C", "Bash", json!({ "command": "sleep 5" }), "toolu_B"));
    let ended = end_parent_turn(&normalizer);
    assert_eq!(completions_of(&ended, "toolu_C"), [], "B's call runs on inside A");
    assert_eq!(completions_of(&ended, "toolu_B"), [], "and so does A's call that launched B");
    let done = feed(&normalizer, nested_result("toolu_C", "x\n", false, "toolu_B"));
    let completed = ("item.completed", Some("toolu_C"), Some("turn-1"), Some("task-B"), status("completed"));
    assert_eq!(completions_of(&done, "toolu_C"), [completed]);
}

/// The complete `assistant` frame of the woken parent's first message.
fn wake_frame() -> Value {
    json!({
        "type": "assistant", "uuid": "u-wake", "session_id": "s", "parent_tool_use_id": null,
        "message": {
            "id": "msg_wake", "role": "assistant", "model": "claude-opus-5",
            "content": [{ "type": "tool_use", "id": "toolu_P", "name": "Bash", "input": { "command": "cat out.txt" } }]
        }
    })
}
/// The payloads' `detail` of the events about an item.
fn details_of(events: &[RuntimeEvent], item_id: &str) -> Vec<Value> {
    events.iter().filter(|event| event.item_id.as_deref() == Some(item_id)).map(|event| payload_of(event)["detail"].clone()).collect()
}

/// "a parent call streamed before its synthetic turn opens is held with its message, and rides that turn from its start"
#[test]
fn a_call_streamed_before_its_synthetic_turn_rides_it_from_its_start() {
    let normalizer = normalizer();
    // A background agent works between prompts, one call of its own in flight.
    feed(&normalizer, agent_started(json!({ "is_backgrounded": true })));
    feed(&normalizer, nested_bash("toolu_sub", "sleep 9"));
    // Its finishing wakes the parent: the parent's stream begins BEFORE the complete assistant frame that opens the synthetic turn. The message
    // is held (`pre_turn_stream`) and replayed into the turn that opens, so the tool_use it streams starts on that turn.
    let input = json!({ "type": "input_json_delta", "partial_json": "{\"command\":\"cat out.txt\"}" });
    for event in [message_start("msg_wake"), tool_start("toolu_P", "Bash", json!({})), block_delta(input)] {
        let early = stream(&normalizer, event);
        assert_eq!(rows_of(&early, "toolu_P"), [], "nothing of the call goes out before its turn opens");
    }
    let opened = feed(&normalizer, wake_frame());
    let turn_id = first_of(&opened, "turn.started").turn_id.as_deref();
    assert!(turn_id.is_some(), "the complete frame opens the synthetic turn");
    assert_eq!(
        rows_of(&opened, "toolu_P"),
        [
            ("item.started", Some("toolu_P"), turn_id, None, status("inProgress")),
            ("item.updated", Some("toolu_P"), turn_id, None, status("inProgress")),
        ],
        "the held message's call starts on the turn, its input after it: no row is turnless, and no adoption row"
    );
    assert_eq!(details_of(&opened, "toolu_P")[1], "Bash: cat out.txt");
    let at = |found: &dyn Fn(&RuntimeEvent) -> bool| opened.iter().position(found).unwrap();
    let first_row = at(&|event| event.item_id.as_deref() == Some("toolu_P"));
    assert!(at(&|event| event.as_turn_started().is_some()) < first_row, "after the turn it rides");

    let done = feed(&normalizer, parent_result("toolu_P", "done\n"));
    assert_eq!(
        rows_of(&done, "toolu_P"),
        settled("toolu_P", turn_id, None),
        "the call rides the turn that opened under it, so a rewind before it removes all of it"
    );
    // The subagent's call is its own: the parent's turn never takes it.
    let sub = feed(&normalizer, nested_ok("toolu_sub", "slept\n"));
    assert_eq!(rows_of(&sub, "toolu_sub"), settled("toolu_sub", None, AGENT));
}

/// "a parent call streamed before a USER turn opens in that window is held, and rides the user turn from its start"
#[test]
fn a_call_streamed_before_a_user_turn_rides_it_from_its_start() {
    let normalizer = normalizer();
    feed(&normalizer, agent_started(json!({ "is_backgrounded": true })));
    feed(&normalizer, nested_bash("toolu_sub", "sleep 9"));
    // The woken parent's stream begins, held, with nothing out yet…
    stream(&normalizer, message_start("msg_wake"));
    let started = stream(&normalizer, tool_start("toolu_P", "Bash", json!({ "command": "cat out.txt" })));
    assert_eq!(rows_of(&started, "toolu_P"), []);
    // …and the user sends a message before its complete frame arrives: `send_turn` opens a USER turn, and the held message replays into it.
    let turn = Some("turn-user");
    let user_turn = begin(&normalizer, "turn-user");
    assert_eq!(
        rows_of(&user_turn, "toolu_P"),
        [("item.started", Some("toolu_P"), turn, None, status("inProgress"))],
        "the user's turn takes the held message's call from its start, never the subagent's"
    );
    assert_eq!(details_of(&user_turn, "toolu_P"), ["Bash: cat out.txt"]);
    let frame = feed(&normalizer, wake_frame());
    assert!(of_type(&frame, "turn.started").is_empty(), "no synthetic turn: one is already open");

    let done = feed(&normalizer, parent_result("toolu_P", "done\n"));
    let expected = settled("toolu_P", turn, None);
    assert_eq!(rows_of(&done, "toolu_P"), expected, "the call rides the turn that opened under it, whoever opened it");
    // The subagent's call is its own: no parent turn takes it.
    let sub = feed(&normalizer, nested_ok("toolu_sub", "slept\n"));
    assert_eq!(rows_of(&sub, "toolu_sub"), settled("toolu_sub", None, AGENT));
}

/// The `result` an interrupt ends a turn with, as capture 10 records it (fixtures README observations 13 and 14): the CLI sends the cut
/// message's complete frame, the "[Request interrupted by user]" row, then this, and no stream frame of that message after it.
fn interrupt(normalizer: &ClaudeNormalizer) -> Vec<RuntimeEvent> {
    feed(
        normalizer,
        json!({
            "type": "result", "subtype": "error_during_execution", "is_error": true, "num_turns": 4, "stop_reason": "tool_use",
            "terminal_reason": "aborted_streaming",
            "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=tool_use"],
            "session_id": "s", "uuid": "u-result", "usage": {}, "modelUsage": {}, "total_cost_usd": 0, "duration_ms": 1,
            "duration_api_ms": 1, "permission_denials": []
        }),
    )
}

/// "a call streamed after its message's run ended rides that message's turn, closed at once — the next turn takes none of it"
#[test]
fn a_call_streamed_after_its_run_ended_is_closed_at_once() {
    // A parent call registered with no turn open outside a held message: the tail of a message whose turn the CLI's `result` ended while it
    // still streamed. The run that message belonged to is over, so the call can never run: it is its message's turn's, and is closed there.
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    stream(&normalizer, message_start("msg_cut"));
    let ended = interrupt(&normalizer);
    assert_eq!(payload_of(first_of(&ended, "turn.completed"))["state"], "interrupted");
    let input = |text: &str| block_delta(json!({ "type": "input_json_delta", "partial_json": text }));
    let mut tail = stream(&normalizer, tool_start("toolu_W", "Write", json!({})));
    tail.extend(stream(&normalizer, input("{\"file_path\":\"/w/a.txt\",\"con")));
    assert_eq!(
        rows_of(&tail, "toolu_W"),
        [
            ("item.started", Some("toolu_W"), Some("turn-1"), None, status("inProgress")),
            ("item.completed", Some("toolu_W"), Some("turn-1"), None, status("failed")),
        ],
        "the call rides the interrupted turn and is closed on it at once"
    );
    let mut next = begin(&normalizer, "turn-user");
    next.extend(stream(&normalizer, input("tent\":\"x\"}")));
    next.extend(end_parent_turn(&normalizer));
    assert_eq!(rows_of(&next, "toolu_W"), [], "the user's next turn neither adopts it nor closes it again");
}

/// "a call a held message streams after that message was dropped with its run goes nowhere"
#[test]
fn a_dropped_held_messages_call_goes_nowhere() {
    // A message that began with no turn open is held (`pre_turn_stream`); a turn-less `result` ends the run it belonged to and drops it. A call
    // its tail streams after that has no turn and can never run.
    let normalizer = normalizer();
    stream(&normalizer, message_start("msg_held"));
    interrupt(&normalizer);
    let tail = stream(&normalizer, tool_start("toolu_H", "Bash", json!({ "command": "ls" })));
    assert_eq!(rows_of(&tail, "toolu_H"), []);
    assert_eq!(rows_of(&begin(&normalizer, "turn-user"), "toolu_H"), []);
}

/// "a call a message streams after the adapter itself settled its turn rides that turn and runs on there"
#[test]
fn a_call_streamed_after_the_adapter_settled_its_turn_runs_on_there() {
    // `send_turn` settles a stale synthetic turn itself, then awaits (model, mode, skills) before the user's turn opens, while the CLI's own
    // message is still streaming. The CLI's run goes on, so a call that message starts in that window runs, on its message's turn.
    let normalizer = normalizer();
    begin_synthetic(&normalizer, "turn-syn");
    stream(&normalizer, message_start("msg_bg"));
    normalizer.complete_turn(RuntimeTurnState::Completed, None, None);
    let turn = Some("turn-syn");
    let started = stream(&normalizer, tool_start("toolu_B", "Bash", json!({ "command": "ls" })));
    assert_eq!(rows_of(&started, "toolu_B"), [("item.started", Some("toolu_B"), turn, None, status("inProgress"))]);
    assert_eq!(rows_of(&begin(&normalizer, "turn-user"), "toolu_B"), [], "the user's turn does not adopt it");
    let done = feed(&normalizer, parent_result("toolu_B", "a.txt\n"));
    assert_eq!(rows_of(&done, "toolu_B"), settled("toolu_B", turn, None));
}

/// The one `tool.progress` a heartbeat makes: `(payload.taskId, agentId, turnId)`.
fn heartbeat(
    normalizer: &ClaudeNormalizer,
    tool_use_id: &str,
    parent: Option<&str>,
    task_id: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut frame = json!({
        "type": "tool_progress", "tool_use_id": tool_use_id, "tool_name": "Bash", "parent_tool_use_id": parent, "elapsed_time_seconds": 3,
        "uuid": "u-progress", "session_id": "s"
    });
    if let Some(task_id) = task_id {
        frame["task_id"] = json!(task_id);
    }
    let events = feed(normalizer, frame);
    let event = first_of(&events, "tool.progress");
    let ToolProgressPayload { task_id, .. } = event.as_tool_progress().unwrap().payload.clone();
    (task_id, event.agent_id.clone(), event.turn_id.clone())
}

/// "a subagent's tool_progress is its owner's heartbeat, on the call's own turn"
#[test]
fn a_subagents_tool_progress_is_its_owners_heartbeat() {
    let normalizer = launched();
    feed(&normalizer, nested_bash("toolu_X", "sleep 5"));
    // CLI 2.1.280: every nested tool_progress, and not one carries `task_id`.
    let progress = |tool_use_id: &str| heartbeat(&normalizer, tool_use_id, Some(AGENT_CALL), None);
    let agent = AGENT.map(str::to_owned);
    let expected = (agent.clone(), agent.clone(), Some("turn-1".to_owned()));
    assert_eq!(progress("toolu_X"), expected);
    end_parent_turn(&normalizer);
    assert_eq!(progress("toolu_X"), expected, "the heartbeat rides the call's turn, not the one active when it arrives");
    // A call this adapter never registered is still its frame's agent's.
    let unseen = progress("toolu_unseen");
    assert_eq!((unseen.0, unseen.1), (agent.clone(), agent));
}

/// "a tool_progress task_id counts only when it names a surfaced local_agent task"
#[test]
fn a_tool_progress_task_id_counts_only_for_a_surfaced_subagent() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    feed(&normalizer, agent_started(json!({ "is_backgrounded": true })));
    let shell = |task_id: &str, tool_use_id: &str, is_backgrounded: bool| {
        json!({
            "type": "system", "subtype": "task_started", "task_id": task_id, "tool_use_id": tool_use_id, "task_type": "local_bash",
            "is_backgrounded": is_backgrounded, "uuid": "u-shell", "session_id": "s"
        })
    };
    // The parent's own foreground Bash, whose `local_bash` task is suppressed.
    stream(&normalizer, tool_start("toolu_P", "Bash", json!({ "command": "ls" })));
    feed(&normalizer, shell("fg-bash", "toolu_P", false));
    let owner = |tool_use_id: &str, task_id: &str| {
        let (payload_task, agent_id, _) = heartbeat(&normalizer, tool_use_id, None, Some(task_id));
        (payload_task, agent_id)
    };
    assert_eq!(owner("toolu_P", "fg-bash"), (None, None), "a parent tool's progress is never persisted");
    let agent = AGENT.map(str::to_owned);
    assert_eq!(owner("toolu_elsewhere", AGENT_TASK_ID), (agent.clone(), agent));

    // With no call in flight and no parent_tool_use_id, `task_id` alone is read, and only a surfaced SUBAGENT's counts: not a suppressed
    // foreground shell's, nor a surfaced background shell's.
    feed(&normalizer, shell("bg-bash", "toolu_Q", true));
    assert!(normalizer.live_tasks().contains("bg-bash"), "the shell is on the roster");
    for task_id in ["fg-bash", "bg-bash"] {
        assert_eq!(owner("toolu_gone", task_id), (None, None), "{task_id}");
    }
}

// --- TodoWrite (CLAUDE_CODE_ENABLE_TODO_TOOLS) ---

/// "is a to-do row, never a file change, and its todos become the turn's plan"
#[test]
fn todo_write_is_a_to_do_row_and_becomes_the_plan() {
    let normalizer = normalizer();
    begin(&normalizer, "turn-1");
    let todos = json!({
        "todos": [
            { "content": "Read the code", "status": "completed", "activeForm": "Reading the code" },
            { "content": "Fix the bug", "status": "in_progress", "activeForm": "Fixing the bug" },
            { "content": "Run the tests", "status": "pending", "activeForm": "Running the tests" }
        ]
    });
    let mut events = stream(&normalizer, tool_start("toolu_todo", "TodoWrite", json!({})));
    let input = json!({ "type": "input_json_delta", "partial_json": json::stringify(&todos) });
    events.extend(stream(&normalizer, block_delta(input)));
    let types: Vec<_> = events.iter().filter_map(|event| Some(event.as_item_lifecycle()?.payload.item_type)).collect();
    assert!(!types.is_empty());
    assert!(types.iter().all(|item_type| *item_type == CanonicalItemType::DynamicToolCall));
    let plan = of_type(&events, "turn.plan.updated").last().unwrap().as_turn_plan_updated().unwrap().payload.plan.clone();
    let step = |step: &str, status| RuntimePlanStep { step: step.to_owned(), status };
    assert_eq!(
        plan,
        [
            step("Read the code", RuntimePlanStepStatus::Completed),
            step("Fix the bug", RuntimePlanStepStatus::InProgress),
            step("Run the tests", RuntimePlanStepStatus::Pending),
        ]
    );

    stream(&normalizer, tool_start("toolu_clear", "TodoWrite", json!({})));
    let cleared = stream(&normalizer, block_delta(json!({ "type": "input_json_delta", "partial_json": r#"{"todos":[]}"# })));
    let plans: Vec<_> = of_type(&cleared, "turn.plan.updated");
    assert_eq!(plans.len(), 1, "an emptied list clears the plan");
    assert!(plans[0].as_turn_plan_updated().unwrap().payload.plan.is_empty());
}
