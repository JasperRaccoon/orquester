//! Port of apps/daemon/src/agent-host/adapters/codex/session.test.ts
//!
//! The Codex session's life against a SCRIPTED MOCK PEER: a real child process launched through the same `support/spawn` path as the real
//! CLI and speaking the same NDJSON framing, so the transport, the deadlines and the exit handling are under test. Every wait is on an event.
use crate::support::{assert_matches_re, cwd, model, payload};
use async_trait::async_trait;
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::CodexTransportClosedError;
use orq_adapter_codex_5::agent_host::adapters::codex::session::{
    CodexBoxHost, CodexBoxLaunch, CodexInterruptOptions, CodexSendTurnInput, CodexSessionOptions,
};
use orq_adapter_codex_6::agent_host::adapters::codex::create_codex_adapter;
use orq_adapter_codex_7::agent_host::adapters::codex::session_testing::{CodexSessionRig, codex_session_rig};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{
    EventCollector, MockChildApprovalTurn, MockChildAskStep, MockChildItem, MockCodexServer, MockCommandApprovalTurn, MockConfig,
    MockElicitationTurn, MockExitMidTurn, MockFileChangeApprovalTurn, MockGoal, MockHistoryMode, MockMcpAppContents, MockMcpApps, MockMcpFormTurn, MockParentAskEnd,
    MockParentAskStep, MockParentSettles, MockReceived, MockRpcError, MockSpawnChildTurn, MockTurnScript, MockUserInputOption, MockUserInputTurn,
    MockAsyncQuestionsTurn, create_fake_context, write_mock_codex_server,
};
use orq_agent_host_boxes_1::agent_host::adapter::{
    GoalCommandOptions, GoalCommandResult, HostGoalCommand, McpAppReadResourceInput, RefreshSnapshotInput, RollbackTarget, SendTurnInput, SendTurnResult, StartSessionInput,
};
use orq_agent_host_boxes_1::agent_host::boxes::BoxSpawnInput;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpBridgePlan, McpServerSpec};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentGoal, AgentGoalStatus, ApprovalDecision, AttachmentRef, InteractionMode, ModelSelection, ProviderSession,
    ProviderSessionStatus, RuntimeEvent, RuntimeEventType as T, RuntimeMode,
};
use orq_boxes_1::boxes::contracts::AgentTokenGrant;
use rt::fs::{RmOptions, sync};
use rt::json::to_value;
use rt::process::SIGTERM;
use rt::stream::PassThrough;
use rt::{Deferred, Env, Promise, Result, json, str16};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

type Event = Rc<RuntimeEvent>;

/// Removes the mock's temp dir.
struct ServerDir(MockCodexServer);
impl Drop for ServerDir {
    fn drop(&mut self) {
        let _ = sync::rm(&self.0.dir, RmOptions { recursive: true, force: true, ..Default::default() });
    }
}

struct Rig {
    rig: CodexSessionRig,
    /// `None`: the rig was given a bin of its own.
    server: Option<ServerDir>,
}
impl Deref for Rig {
    type Target = CodexSessionRig;
    fn deref(&self) -> &CodexSessionRig {
        &self.rig
    }
}

fn rig(mock: MockConfig) -> Rig {
    rig_with(mock, |_| {})
}

fn rig_with(mock: MockConfig, overrides: impl FnOnce(&mut CodexSessionOptions)) -> Rig {
    let server = ServerDir(write_mock_codex_server(mock).unwrap());
    Rig { rig: codex_session_rig(&server.0.bin, None, overrides), server: Some(server) }
}

/// A rig over a bin of the test's own.
fn rig_on(bin: &str, overrides: impl FnOnce(&mut CodexSessionOptions)) -> Rig {
    Rig { rig: codex_session_rig(bin, None, overrides), server: None }
}

impl Rig {
    async fn start(&self) -> ProviderSession {
        self.session.start().await.unwrap()
    }
    async fn turn(&self, input: &str, interaction_mode: InteractionMode) -> SendTurnResult {
        self.session.send_turn(CodexSendTurnInput { interaction_mode, ..CodexSendTurnInput::text(input) }).await.unwrap()
    }
    /// A turn in the default mode.
    async fn send(&self, input: &str) -> SendTurnResult {
        self.turn(input, InteractionMode::Default).await
    }
    /// A turn in plan mode.
    async fn plan(&self, input: &str) -> SendTurnResult {
        self.turn(input, InteractionMode::Plan).await
    }
    async fn wait_type(&self, r#type: T) -> Event {
        self.events.wait_for_type(r#type).await.unwrap()
    }
    async fn wait(&self, matches: impl Fn(&RuntimeEvent) -> bool + 'static, label: &str) -> Event {
        self.events.wait_for(matches, label).await.unwrap()
    }
    /// Waits for `count` events of a type.
    async fn wait_count(&self, r#type: T, count: usize) {
        self.wait_for_wire(|| self.of_type(r#type).len() >= count).await;
    }
    fn of_type(&self, r#type: T) -> Vec<Event> {
        self.events.events().into_iter().filter(|event| event.event_type() == r#type).collect()
    }
    fn has(&self, r#type: T) -> bool {
        self.events.types().contains(&r#type)
    }
    fn received(&self) -> Vec<MockReceived> {
        self.server.as_ref().map(|server| server.0.received().unwrap()).unwrap_or_default()
    }
    /// The params of each request of this method the mock received.
    fn sent(&self, method: &str) -> Vec<Value> {
        sent_frames(&self.received(), method)
    }
    /// The result of the last response the mock received.
    fn last_result(&self) -> Option<Value> {
        self.received().into_iter().filter_map(|frame| frame.result).next_back()
    }
    async fn notify(&self, method: &str, params: Value) {
        self.server.as_ref().unwrap().0.notify(method, params).unwrap();
        self.barrier().await;
    }
    /// A barrier on the wire: the mock logs every frame in the order it reads them, so once it has answered a request of ours, everything the adapter
    /// wrote before it is in the log, and every earlier provider frame has been read and its events emitted.
    async fn barrier(&self) {
        self.session.read_thread().await.unwrap();
    }
    /// Whether the session logged a sent frame `matches` accepts.
    fn logged_send(&self, matches: impl Fn(&Value) -> bool) -> bool {
        self.raw_frames.borrow().iter().any(|raw| raw.frame["direction"] == "send" && matches(&raw.frame["frame"]))
    }
    async fn wait_for_sent(&self, method: &str) {
        self.wait_for_wire(|| self.logged_send(|frame| frame["method"] == method)).await;
    }
    fn approve(&self, opened: &RuntimeEvent, decision: ApprovalDecision) {
        self.session.respond_to_approval(opened.request_id.as_deref().unwrap(), decision);
    }
    fn answer(&self, asked: &RuntimeEvent, answers: Value) {
        let Value::Object(answers) = answers else { panic!("not answers: {answers}") };
        self.session.respond_to_user_input(asked.request_id.as_deref().unwrap(), answers);
    }
    async fn interrupt(&self, turn_id: Option<&str>) {
        self.session.interrupt_turn(turn_id, CodexInterruptOptions::default()).await.unwrap();
    }
    /// A Stop through the adapter: it pauses an active goal first.
    async fn interrupt_pausing(&self, turn_id: Option<&str>) {
        self.session.interrupt_turn(turn_id, CodexInterruptOptions { pause_goal: true }).await.unwrap();
    }
    async fn goal(&self, command: HostGoalCommand) -> GoalCommandResult {
        self.goal_with(command, GoalCommandOptions::default()).await
    }
    async fn goal_with(&self, command: HostGoalCommand, options: GoalCommandOptions) -> GoalCommandResult {
        self.session.goal_command(command, options).await.unwrap()
    }
    /// The session's own provider thread id.
    fn provider_thread_id(&self) -> String {
        self.session.summary().resume_cursor.unwrap()["threadId"].as_str().unwrap().to_owned()
    }
    fn index_of(&self, event: &Event) -> usize {
        self.events.events().iter().position(|seen| Rc::ptr_eq(seen, event)).unwrap()
    }
    /// Every resolution the session emitted for one request, answered or not.
    fn resolutions_of(&self, opened: &RuntimeEvent) -> Vec<Event> {
        let request_id = opened.request_id.clone();
        self.events.events().into_iter().filter(|event| is_resolution(event) && event.request_id == request_id).collect()
    }
    /// What the adapter wrote to the wire for one server→client request: a response carries no method.
    fn answers_to(&self, opened: &RuntimeEvent) -> Vec<Value> {
        let request_id = opened.provider_refs.as_ref().and_then(|refs| refs.provider_request_id.clone());
        let frames = self.received().into_iter().filter(|frame| frame.method.is_none() && frame.id.as_ref().map(js_string) == request_id);
        frames.filter_map(|frame| frame.result.or(frame.error)).collect()
    }
    /// The parent's or a child's card, whichever kind the turn asks.
    async fn card(&self) -> Event {
        self.wait(|event| matches!(event.event_type(), T::RequestOpened | T::UserInputRequested), "the card").await
    }
    /// The card's resolution.
    async fn settled(&self, opened: &RuntimeEvent) -> Event {
        let request_id = opened.request_id.clone();
        self.wait(move |event| is_resolution(event) && event.request_id == request_id, "the card settled").await
    }
    /// The turn's end.
    async fn turn_over(&self, turn: &SendTurnResult) -> Event {
        let turn_id = turn.turn_id.clone();
        self.wait(move |event| event.event_type() == T::TurnCompleted && event.turn_id.as_ref() == Some(&turn_id), "the turn's end").await
    }
    /// The child's task row of this type.
    async fn child_task(&self, r#type: T) -> Event {
        self.wait(move |event| of_task(event, r#type, "child-1"), "the child's task row").await
    }
    /// The `task.completed { status: "stopped" }` of the child.
    async fn child_stopped(&self) -> Event {
        self.wait(|event| of_task(event, T::TaskCompleted, "child-1") && payload(event)["status"] == "stopped", "the child's task stopped").await
    }

    // Goals

    fn goal_rows(&self) -> Vec<Value> {
        self.of_type(T::ThreadGoalUpdated).iter().map(|event| payload(event)).collect()
    }
    fn goal_changes(&self) -> Vec<Value> {
        self.goal_rows().iter().map(|row| row["change"].clone()).collect()
    }
    fn goal_requests(&self) -> Vec<Value> {
        let goals = self.received().into_iter().filter(|frame| frame.method.as_deref().is_some_and(|method| method.starts_with("thread/goal/")));
        goals.map(|frame| json!({ "method": frame.method, "params": frame.params.unwrap_or_else(|| json!({})) })).collect()
    }
    fn goal_methods(&self) -> Vec<Value> {
        self.goal_requests().iter().map(|request| request["method"].clone()).collect()
    }
    async fn wait_for_goal_row(&self, change: &'static str) -> Event {
        let label = format!("thread.goal.updated {{{change}}}");
        self.wait(move |event| event.event_type() == T::ThreadGoalUpdated && payload(event)["change"] == change, &label).await
    }
    /// How many `thread/goal/updated` frames the session has read off the wire.
    fn read_goal_updates(&self) -> usize {
        let frames = self.raw_frames.borrow();
        frames.iter().filter(|raw| raw.frame["direction"] == "recv" && raw.frame["frame"]["method"] == "thread/goal/updated").count()
    }
}

fn js_string(value: &Value) -> String {
    value.as_str().map_or_else(|| json::stringify(value), str::to_owned)
}

fn sent_frames(received: &[MockReceived], method: &str) -> Vec<Value> {
    let frames = received.iter().filter(|frame| frame.method.as_deref() == Some(method));
    frames.map(|frame| frame.params.clone().unwrap_or_else(|| json!({}))).collect()
}

/// Where the first frame of this method is among those the mock received.
fn first_of(received: &[MockReceived], method: &str) -> Option<usize> {
    received.iter().position(|frame| frame.method.as_deref() == Some(method))
}

fn is_resolution(event: &RuntimeEvent) -> bool {
    matches!(event.event_type(), T::RequestResolved | T::UserInputResolved)
}

fn of_task(event: &RuntimeEvent, r#type: T, task_id: &str) -> bool {
    event.event_type() == r#type && payload(event)["taskId"] == task_id
}

fn provider_item_id(event: &RuntimeEvent) -> Option<&str> {
    event.provider_refs.as_ref()?.provider_item_id.as_deref()
}

fn list_of(value: &Value, key: &str) -> Vec<Value> {
    value.as_array().unwrap().iter().map(|row| row[key].clone()).collect()
}

fn turn_of(id: &str, status: &str) -> Value {
    json!({ "id": id, "items": [], "itemsView": "notLoaded", "status": status, "error": null, "startedAt": 0, "completedAt": null, "durationMs": null })
}

// What the mock's turns do

fn text(text: &str) -> MockTurnScript {
    MockTurnScript::text(text)
}
fn silent() -> MockConfig {
    MockConfig::turns([MockTurnScript::Silent])
}
fn command_approval(command: &str) -> MockTurnScript {
    command_then(command, None)
}
fn command_then(command: &str, after_asking: Option<MockParentAskEnd>) -> MockTurnScript {
    MockTurnScript::CommandApproval(MockCommandApprovalTurn { command: command.to_owned(), reason: None, after_asking })
}
fn file_change(path: &str, diff: &str) -> MockFileChangeApprovalTurn {
    MockFileChangeApprovalTurn { path: path.to_owned(), diff: diff.to_owned(), ..Default::default() }
}
fn user_input(id: &str, header: &str, question: &str, options: &[(&str, &str)]) -> MockUserInputTurn {
    let option = |(label, description): &(&str, &str)| MockUserInputOption { label: (*label).to_owned(), description: (*description).to_owned() };
    MockUserInputTurn {
        question_id: id.to_owned(),
        header: header.to_owned(),
        question: question.to_owned(),
        options: Some(options.iter().map(option).collect()),
        ..Default::default()
    }
}
fn spawn_child(keep_parent_running: bool) -> MockTurnScript {
    MockTurnScript::SpawnChild(MockSpawnChildTurn {
        child_thread_id: "child-1".to_owned(),
        keep_parent_running: keep_parent_running.then_some(true),
    })
}
fn child_approval(item: MockChildItem) -> MockChildApprovalTurn {
    MockChildApprovalTurn::new("child-1", item)
}
fn child_ends(item: MockChildItem, steps: &[MockChildAskStep]) -> MockConfig {
    MockConfig::turns([MockTurnScript::ChildApproval(MockChildApprovalTurn { after_asking: Some(steps.to_vec()), ..child_approval(item) })])
}
fn child_settles(item: MockChildItem, parent_settles: MockParentSettles) -> MockConfig {
    MockConfig::turns([MockTurnScript::ChildApproval(MockChildApprovalTurn { parent_settles: Some(parent_settles), ..child_approval(item) })])
}

// `t.mock.timers`: the clock only jumps in `tick`; in between it runs, as the mock is a real process.

fn mock_timers() {
    rt::time::mock_now(rt::time::now_ms());
}
async fn tick(ms: u64) {
    tokio::time::pause();
    rt::time::advance(ms).await;
    tokio::time::resume();
}

// codex session — start, turn, stop

/// handshakes and emits one thread start before any turn
#[rt::test]
async fn handshakes_and_emits_one_thread_start_before_any_turn() {
    let r = rig(MockConfig::turns([]));
    let summary = r.start().await;
    r.barrier().await;
    assert_eq!(summary.status, ProviderSessionStatus::Ready);

    // `session.started` is emitted before anything else on the stream.
    assert_eq!(r.events.types()[0], T::SessionStarted);
    assert_eq!(r.of_type(T::ThreadStarted).len(), 1, "thread/start answers the id AND fires thread/started; only one event may result");
    r.stop().await;
}

/// sends approvalsReviewer and a collaborationMode on EVERY turn
#[rt::test]
async fn sends_approvals_reviewer_and_a_collaboration_mode_on_every_turn() {
    let r = rig(MockConfig::turns([text("a"), text("b")]));
    r.start().await;
    r.plan("one").await;
    r.wait_type(T::TurnCompleted).await;
    r.send("two").await;
    r.wait_count(T::TurnCompleted, 2).await;

    let turns = r.sent("turn/start");
    assert_eq!(turns.len(), 2);
    for turn in &turns {
        assert_eq!(turn["approvalsReviewer"], "user", "always explicit, so auto_review never sticks");
        assert!(turn.get("collaborationMode").is_some(), "plan mode is sticky; always send it");
        assert!(turn.get("additionalContext").is_none(), "no app or toolkit context, no field");
    }
    assert_eq!(turns[0]["collaborationMode"]["mode"], "plan");
    // Sending `default` explicitly is the ONLY way out of plan mode.
    assert_eq!(turns[1]["collaborationMode"]["mode"], "default");
    r.stop().await;
}

/// attaches an image by PATH, never base64, and a file as a path line in the text item
#[rt::test]
async fn attaches_an_image_by_path_and_a_file_as_a_path_line() {
    let r = rig(MockConfig::turns([text("ok")]));
    r.start().await;
    let attachments = vec![AttachmentRef::image("att-1", "a.png", "image/png", 10), AttachmentRef::file("att-2", "a.txt", None, 10)];
    r.session.send_turn(CodexSendTurnInput { attachments, ..CodexSendTurnInput::text("look") }).await.unwrap();
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(
        r.sent("turn/start")[0]["input"],
        json!([
            { "type": "text", "text": "look\n\nAttached files:\n- a.txt: /attachments/thread-1/att-2", "text_elements": [] },
            { "type": "localImage", "path": "/attachments/thread-1/att-1" }
        ])
    );
    r.stop().await;
}

/// keeps image numbers and resolves overflow images as paths in a mixed batch
#[rt::test]
async fn keeps_image_numbers_and_resolves_overflow_images_as_paths() {
    let r = rig(MockConfig::turns([text("ok")]));
    r.start().await;
    let images = (1..=22).map(|i| AttachmentRef::image(format!("img-{i}"), "shot.png", "image/png", 10));
    let attachments = std::iter::once(AttachmentRef::file("doc", "notes.txt", None, 10)).chain(images).collect();
    let input = CodexSendTurnInput { attachments, ..CodexSendTurnInput::text("compare [Image #1] to [Image #22]") };
    r.session.send_turn(input).await.unwrap();
    r.wait_type(T::TurnCompleted).await;
    let parts = r.sent("turn/start")[0]["input"].as_array().unwrap().clone();
    let paths: Vec<_> = parts[1..].iter().map(|part| part["path"].as_str().unwrap().to_owned()).collect();
    assert_eq!(paths, (1..=20).map(|i| format!("/attachments/thread-1/img-{i}")).collect::<Vec<_>>());
    let first = parts[0]["text"].as_str().unwrap();
    assert_matches_re!(first, r"notes.txt: \/attachments\/thread-1\/doc");
    for n in [21, 22] {
        assert!(first.contains(&format!("[Image #{n}] shot.png: /attachments/thread-1/img-{n}")), "{first}");
    }
    r.stop().await;
}

/// only reloads MCP config before a turn once a server has announced itself
#[rt::test]
async fn only_reloads_mcp_config_before_a_turn_once_a_server_has_announced_itself() {
    // An MCP server added to `config.toml` mid-session is not picked up until the thread restarts, so the turn is preceded by a
    // `config/mcpServer/reload`, gated on the one live signal that MCP is configured at all.
    let r = rig(MockConfig::turns([text("a")]));
    r.start().await;

    r.send("one").await;
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.sent("config/mcpServer/reload").len(), 0, "no MCP server has ever reported: the reload must not be sent");

    r.notify("mcpServer/startupStatus/updated", json!({ "server": "demo", "status": { "type": "ready" } })).await;
    r.send("two").await;
    r.wait_type(T::TurnCompleted).await;

    assert_eq!(r.sent("config/mcpServer/reload").len(), 1);
    // And it really precedes the turn it belongs to: a reload that lands after `turn/start` configures the NEXT turn, not this one.
    let methods: Vec<String> = r.received().into_iter().filter_map(|frame| frame.method).collect();
    let reload = methods.iter().position(|method| method == "config/mcpServer/reload").unwrap();
    let second_turn = methods.iter().rposition(|method| method == "turn/start").unwrap();
    assert!(reload < second_turn);
    r.stop().await;
}

// codex session — steering

/// steering does not reset the turn's usage baseline
#[rt::test]
async fn steering_does_not_reset_the_turn_s_usage_baseline() {
    let r = rig(silent());
    r.start().await;
    let first = r.send("one").await;
    let thread_id = r.sent("turn/start")[0]["threadId"].clone();
    let usage = json!({
        "totalTokens": 100, "inputTokens": 80, "cachedInputTokens": 0, "cacheWriteInputTokens": 0, "outputTokens": 20, "reasoningOutputTokens": 0
    });
    let token_usage = json!({ "total": usage, "last": usage, "modelContextWindow": 258_400 });
    r.notify("thread/tokenUsage/updated", json!({ "threadId": thread_id, "turnId": first.turn_id, "tokenUsage": token_usage })).await;
    let steered = r.send("two").await;
    assert_eq!(steered.turn_id, first.turn_id, "the second prompt joined the still-running turn");
    r.notify("turn/completed", json!({ "threadId": thread_id, "turn": turn_of(&first.turn_id, "completed") })).await;
    let usage = payload(&*r.wait_type(T::TurnCompleted).await)["tokenUsage"].take();
    assert_eq!(usage["usageStatus"], "complete", "a steered turn still reports its usage");
    assert!(usage["inputTokens"].as_i64().unwrap_or(0) > 0, "the baseline was not reset to the mid-turn total by the steer");
    r.stop().await;
}

// codex session — approvals

/// carries the provider's reason onto the card, and omits a null one
#[rt::test]
async fn carries_the_provider_s_reason_onto_the_card_and_omits_a_null_one() {
    // The shape `05-tool-request-user-input.ndjson` captured: a command approval whose `reason` says why the model wants to run it.
    let reason = "Read repository metadata only so the LICENSE plan can use the right existing project context without changing files.";
    let explained = MockCommandApprovalTurn { command: "ls -1".to_owned(), reason: Some(reason.to_owned()), after_asking: None };
    let r = rig(MockConfig::turns([MockTurnScript::CommandApproval(explained)]));
    r.start().await;
    r.send("list").await;
    let opened = r.wait_type(T::RequestOpened).await;
    assert_eq!(payload(&opened)["reason"], reason);
    r.approve(&opened, ApprovalDecision::Accept);
    r.wait_type(T::TurnCompleted).await;
    r.stop().await;

    let bare = rig(MockConfig::turns([command_approval("ls -1")]));
    bare.start().await;
    bare.send("list").await;
    let unexplained = bare.wait_type(T::RequestOpened).await;
    assert!(payload(&unexplained).get("reason").is_none());
    bare.approve(&unexplained, ApprovalDecision::Accept);
    bare.wait_type(T::TurnCompleted).await;
    bare.stop().await;
}

/// opens a request with the provider's advertised options and answers it
#[rt::test]
async fn opens_a_request_with_the_provider_s_advertised_options_and_answers_it() {
    let r = rig(MockConfig::turns([command_approval("ls -1")]));
    r.start().await;
    r.send("list").await;

    let opened = r.wait_type(T::RequestOpened).await;
    let card = payload(&opened);
    assert_eq!(card["requestType"], "command_execution_approval");
    assert_eq!(card["dismissible"], false, "a native-callback approval is never dismissible");
    assert_eq!(card["detail"], "ls -1");
    assert_eq!(list_of(&card["options"], "decision"), ["accept", "acceptAlways", "cancel"], "rendered from availableDecisions");

    r.approve(&opened, ApprovalDecision::Accept);
    assert_eq!(payload(&*r.wait_type(T::RequestResolved).await)["decision"], "accept");
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.last_result(), Some(json!({ "decision": "accept" })));
    r.stop().await;
}

/// acceptAlways rides the execpolicy amendment the server proposed
#[rt::test]
async fn accept_always_rides_the_execpolicy_amendment_the_server_proposed() {
    let r = rig(MockConfig::turns([command_approval("ls -1")]));
    r.start().await;
    r.send("list").await;
    let opened = r.wait_type(T::RequestOpened).await;
    r.approve(&opened, ApprovalDecision::AcceptAlways);
    r.wait_type(T::TurnCompleted).await;
    let answer = json!({ "decision": { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": ["ls", "-1"] } } });
    assert_eq!(r.last_result(), Some(answer));
    r.stop().await;
}

/// the file-change card carries the PATH and the diff, joined on itemId
#[rt::test]
async fn the_file_change_card_carries_the_path_and_the_diff_joined_on_item_id() {
    // Fixture `04-…`: the approval request carries no path and no diff at all; they live on the `item/started` `fileChange` that precedes it. The card
    // cannot do that join (it never sees the item), so the adapter must, or the user approves a write they cannot see.
    let r = rig(MockConfig::turns([MockTurnScript::FileChangeApproval(file_change("/tmp/repo/fixture.txt", "+banana\n"))]));
    r.start().await;
    r.send("write").await;
    let opened = r.wait_type(T::RequestOpened).await;
    let changes = payload(&opened)["args"]["changes"].take();
    assert_eq!(list_of(&changes, "path"), ["/tmp/repo/fixture.txt"], "the full diff rides args.changes for the card to render");
    assert_matches_re!(changes[0]["diff"].as_str().unwrap(), "banana");

    r.approve(&opened, ApprovalDecision::Accept);
    r.wait_type(T::TurnCompleted).await;
    r.stop().await;
}

/// the file-change card counts the lines of a new, a deleted and a changed file, whatever they start with
#[rt::test]
async fn the_file_change_card_counts_the_lines_of_a_new_a_deleted_and_a_changed_file_whatever_they_start_with() {
    for (change, diff, detail) in [
        (None, "- one\n- two\nthree\n", "a.sql +3 −0"),
        (Some("delete"), "+ one\ntwo\n", "a.sql +0 −2"),
        (Some("update"), "@@ -1,2 +1 @@\n--- a comment\n-one\n+two\n", "a.sql +1 −2"),
    ] {
        let turn = MockFileChangeApprovalTurn { change, ..file_change("a.sql", diff) };
        let r = rig(MockConfig::turns([MockTurnScript::FileChangeApproval(turn)]));
        r.start().await;
        r.send("write").await;
        assert_eq!(payload(&*r.wait_type(T::RequestOpened).await)["detail"], detail);
        r.stop().await;
    }
}

/// a file-change approval falls back to the default four options
#[rt::test]
async fn a_file_change_approval_falls_back_to_the_default_four_options() {
    let r = rig(MockConfig::turns([MockTurnScript::FileChangeApproval(file_change("/tmp/a.txt", "banana\n"))]));
    r.start().await;
    r.send("write").await;
    let opened = r.wait_type(T::RequestOpened).await;
    let card = payload(&opened);
    assert_eq!(card["requestType"], "file_change_approval");
    assert_eq!(list_of(&card["options"], "decision"), ["cancel", "decline", "acceptForSession", "accept"]);
    r.approve(&opened, ApprovalDecision::Decline);
    r.wait_type(T::TurnCompleted).await;
    assert!(!r.has(T::ToolDenied), "the USER declined this one; it is not a policy deny");
    r.stop().await;
}

/// an item declined with no request behind it is a CLI policy deny
#[rt::test]
async fn an_item_declined_with_no_request_behind_it_is_a_cli_policy_deny() {
    let r = rig(MockConfig::turns([text("a")]));
    r.start().await;
    r.send("x").await;
    r.wait_type(T::TurnCompleted).await;
    // Feed an item that completes `declined` without any preceding request: exactly what a CLI-side refusal looks like on the wire. The session's OWN
    // provider thread id: a notification for any other thread is routed as collab-child traffic.
    let item = json!({
        "type": "commandExecution", "id": "policy-denied-1", "pluginId": null, "scriptPath": null, "command": "rm -rf /", "cwd": cwd(),
        "processId": null, "source": "agent", "status": "declined", "commandActions": [], "aggregatedOutput": null, "exitCode": null, "durationMs": null
    });
    r.notify("item/completed", json!({ "item": item, "threadId": r.provider_thread_id(), "turnId": "turn-x", "completedAtMs": 1 })).await;
    let denied = payload(&*r.wait_type(T::ToolDenied).await);
    assert_eq!(denied["toolName"], "rm -rf /");
    assert_eq!(denied["toolUseId"], "policy-denied-1");
    r.stop().await;
}

/// an MCP elicitation answers {action, content, _meta}, not {decision}
#[rt::test]
async fn an_mcp_elicitation_answers_action_content_and_meta() {
    let ask = MockElicitationTurn { server_name: "serena".to_owned(), message: "Allow \"replace_in_files\"?".to_owned(), ..Default::default() };
    let r = rig(MockConfig::turns([MockTurnScript::Elicitation(ask)]));
    r.start().await;
    r.send("edit").await;
    let opened = r.wait_type(T::RequestOpened).await;
    let card = payload(&opened);
    assert_eq!(card["requestType"], "mcp_elicitation_approval");
    assert_eq!(card["appName"], "serena");
    assert_eq!(card["detail"], "Allow \"replace_in_files\"?");
    r.approve(&opened, ApprovalDecision::Decline);
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.last_result(), Some(json!({ "action": "decline", "content": null, "_meta": null })));
    r.stop().await;
}

/// 'Always allow this session' on an MCP tool names the scope in its answer
#[rt::test]
async fn always_allow_this_session_on_an_mcp_tool_names_the_scope_in_its_answer() {
    let ask = MockElicitationTurn { server_name: "serena".to_owned(), message: "Allow it?".to_owned(), ..Default::default() };
    let r = rig(MockConfig::turns([MockTurnScript::Elicitation(ask)]));
    r.start().await;
    r.send("edit").await;
    let opened = r.wait_type(T::RequestOpened).await;
    r.approve(&opened, ApprovalDecision::AcceptForSession);
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.last_result(), Some(json!({ "action": "accept", "content": null, "_meta": { "persist": "session" } })));
    r.stop().await;
}

/// an MCP tool approval offers the session only when Codex would remember it
#[rt::test]
async fn an_mcp_tool_approval_offers_the_session_only_when_codex_would_remember_it() {
    for (persist, offered) in [(json!("session"), true), (json!(["always"]), false), (Value::Null, false)] {
        let ask =
            MockElicitationTurn { server_name: "serena".to_owned(), message: "Allow it?".to_owned(), persist: Some(persist), ..Default::default() };
        let r = rig(MockConfig::turns([MockTurnScript::Elicitation(ask)]));
        r.start().await;
        r.send("edit").await;
        let card = payload(&*r.wait_type(T::RequestOpened).await);
        let expected: &[&str] = if offered { &["cancel", "decline", "acceptForSession", "accept"] } else { &["cancel", "decline", "accept"] };
        assert_eq!(list_of(&card["options"], "decision"), expected);
        r.stop().await;
    }
}

/// declines a GENUINE MCP form rather than accepting it with no fields
#[rt::test]
async fn declines_a_genuine_mcp_form_rather_than_accepting_it_with_no_fields() {
    // `mode:"form"` is used for both an approval and a real form; `_meta.codex_approval_kind` tells them apart. Answering a real form
    // Approve/Decline sends `content: null`: the MCP server gets an accepted elicitation with none of the fields it asked for.
    let form = MockMcpFormTurn { server_name: "serena".to_owned(), message: "Which branch?".to_owned() };
    let r = rig(MockConfig::turns([MockTurnScript::McpForm(form)]));
    r.start().await;
    let before_request = r.events.events().len();
    r.send("x").await;
    r.wait_for_wire(|| r.has(T::TurnCompleted) || r.has(T::RequestOpened)).await;

    assert!(!r.has(T::RequestOpened), "a form is not an approval card");
    assert_eq!(r.last_result(), Some(json!({ "action": "decline", "content": null, "_meta": null })));
    let since = r.events.types().split_off(before_request);
    assert!(since.contains(&T::RuntimeWarning), "surfaced, not silent");
    r.stop().await;
}

/// The refusal of a question set, once the mock has it; no card was shown.
async fn refused_question(r: &Rig) -> Option<Value> {
    r.wait_for_wire(|| r.has(T::UserInputRequested) || r.logged_send(|frame| frame.get("error").is_some())).await;
    r.barrier().await;
    assert!(!r.has(T::UserInputRequested), "no half-populated card is shown");
    r.received().into_iter().find_map(|frame| frame.error)
}

/// refuses a PARTIALLY renderable question set rather than answering half of it
#[rt::test]
async fn refuses_a_partially_renderable_question_set_rather_than_answering_half_of_it() {
    // A per-question validation failure maps to `invalidParams`; answering only the survivors tells the model the dropped question never existed
    // and it proceeds on an answer it never got.
    let ask = MockUserInputTurn { with_unrenderable: Some(true), ..user_input("q", "H", "Q?", &[("a", "b")]) };
    let r = rig(MockConfig::turns([MockTurnScript::UserInput(ask)]));
    r.start().await;
    r.plan("x").await;
    assert_eq!(refused_question(&r).await.unwrap()["code"], -32602, "invalidParams");
    r.stop().await;
}

/// a request that lacks its questions is refused, and one with odd fields still gets its card
#[rt::test]
async fn a_request_that_lacks_its_questions_is_refused_and_one_with_odd_fields_gets_its_card() {
    let odd = json!({ "command": 5, "reason": " why ", "availableDecisions": [3, "accept"] });
    let request = |method: &str, params: Value| MockTurnScript::ServerRequest { method: method.to_owned(), params };
    let r = rig(MockConfig::turns([
        request("item/tool/requestUserInput", json!({})),
        request("item/commandExecution/requestApproval", odd),
    ]));
    r.start().await;
    r.send("x").await;
    r.wait_type(T::TurnCompleted).await;
    let refusal = r.received().into_iter().find_map(|frame| frame.error);
    assert_eq!(refusal, Some(json!({ "code": -32602, "message": "no answerable questions in the request" })));
    r.send("x").await;
    let card = payload(&*r.wait_type(T::RequestOpened).await);
    assert_eq!((card.get("detail"), &card["reason"]), (None, &json!("why")));
    assert_eq!(list_of(&card["options"], "decision"), ["accept"]);
    assert_eq!(card["args"], json!({ "command": 5, "reason": " why " }));
    let warned: Vec<Value> = r.of_type(T::RuntimeWarning).iter().map(|event| payload(&**event)["message"].clone()).collect();
    assert_eq!(warned, ["codex advertised unknown approval decisions: 3"]);
    r.stop().await;
}

/// asks the reply-less async questions as a dismissible message-mode card
#[rt::test]
async fn asks_the_reply_less_async_questions_as_a_dismissible_message_mode_card() {
    // The second question path: the answer is an ordinary turn, not a JSON-RPC reply, so there is no pending request.
    let ask = MockAsyncQuestionsTurn { title: "Which branch?".to_owned(), options: vec!["main".to_owned(), "dev".to_owned()] };
    let r = rig(MockConfig::turns([MockTurnScript::AsyncQuestions(ask)]));
    r.start().await;
    r.send("x").await;
    let card = payload(&*r.wait_type(T::UserInputRequested).await);
    assert_eq!(card["responseMode"], "message");
    assert_eq!(card["dismissible"], true);
    assert_eq!(card["questions"][0]["question"], "Which branch?");
    assert_eq!(list_of(&card["questions"][0]["options"], "label"), ["main", "dev"]);
    assert_eq!(card["questions"][0]["allowCustomAnswer"], true, "answered in prose");
    r.stop().await;
}

/// asks a blocking question and answers with the LABEL
#[rt::test]
async fn asks_a_blocking_question_and_answers_with_the_label() {
    let options = [("MIT (Recommended)", "Short and permissive."), ("Apache-2.0", "Permissive with a patent grant.")];
    let ask = MockUserInputTurn { is_other: Some(true), ..user_input("license_choice", "License", "Which license?", &options) };
    let r = rig(MockConfig::turns([MockTurnScript::UserInput(ask)]));
    r.start().await;
    r.plan("license").await;
    let asked = r.wait_type(T::UserInputRequested).await;
    let card = payload(&asked);
    assert_eq!(card["dismissible"], false, "isBlocking:true is not dismissible");
    let question = &card["questions"][0];
    assert_eq!(question["question"], "Which license?");
    assert_eq!(question["allowCustomAnswer"], true, "isOther → allowCustomAnswer");
    assert_eq!(question["isOther"], true, "the provider's own spelling too (W13)");
    assert_eq!(question["multiSelect"], false);
    assert_eq!(card["isBlocking"], true, "the provider's own blocking signal, beside our `dismissible` derivation");

    r.answer(&asked, json!({ "license_choice": "MIT (Recommended)" }));
    let resolved = r.wait_type(T::UserInputResolved).await;
    assert_eq!(payload(&resolved), json!({ "answers": { "license_choice": "MIT (Recommended)" } }));
    assert_eq!(resolved.turn_id, asked.turn_id);
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.resolutions_of(&asked).len(), 1);
    assert_eq!(r.last_result(), Some(json!({ "answers": { "license_choice": { "answers": ["MIT (Recommended)"] } } })));
    r.stop().await;
}

/// refuses malformed questions and optionless questions without custom input
#[rt::test]
async fn refuses_malformed_questions_and_optionless_questions_without_custom_input() {
    let valid = || user_input("q", "Choice", "Which?", &[("A", "First")]);
    for invalid in [
        MockUserInputTurn { question_id: String::new(), ..valid() },
        MockUserInputTurn { header: " ".to_owned(), ..valid() },
        MockUserInputTurn { question: "  ".to_owned(), ..valid() },
        MockUserInputTurn { options: None, ..valid() },
    ] {
        let r = rig(MockConfig::turns([MockTurnScript::UserInput(invalid)]));
        r.start().await;
        r.plan("choose").await;
        assert_eq!(refused_question(&r).await.unwrap()["code"], -32602);
        r.stop().await;
    }
}

/// filters unusable options, preserves secret input, and sends selected labels
#[rt::test]
async fn filters_unusable_options_preserves_secret_input_and_sends_selected_labels() {
    let options = [("A", "First"), ("B", "Second"), ("", "Missing label"), ("Missing description", "")];
    let ask = MockUserInputTurn { is_secret: Some(true), ..user_input("q", "Choice", "Which?", &options) };
    let r = rig(MockConfig::turns([MockTurnScript::UserInput(ask)]));
    r.start().await;
    r.plan("choose").await;
    let asked = r.wait_type(T::UserInputRequested).await;
    let question = payload(&asked)["questions"][0].take();
    assert_eq!(question["options"], json!([{ "label": "A", "description": "First" }, { "label": "B", "description": "Second" }]));
    assert_eq!(question["isSecret"], true);
    assert!(question.get("isOther").is_none());
    r.answer(&asked, json!({ "q": ["A", "B"] }));
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.last_result(), Some(json!({ "answers": { "q": { "answers": ["A", "B"] } } })));
    r.stop().await;
}

/// accepts nullable options for custom input and omits unanswered values on the wire
#[rt::test]
async fn accepts_nullable_options_for_custom_input_and_omits_unanswered_values() {
    for answers in [json!({ "q": "" }), json!({})] {
        let ask = MockUserInputTurn { options: None, is_other: Some(true), ..user_input("q", "Choice", "Which?", &[]) };
        let r = rig(MockConfig::turns([MockTurnScript::UserInput(ask)]));
        r.start().await;
        r.plan("choose").await;
        let asked = r.wait_type(T::UserInputRequested).await;
        let question = payload(&asked)["questions"][0].take();
        assert_eq!(question["options"], json!([]));
        assert_eq!(question["allowCustomAnswer"], true);
        assert_eq!(question["isOther"], true);
        assert!(question.get("isSecret").is_none());
        r.answer(&asked, answers);
        r.wait_type(T::TurnCompleted).await;
        assert_eq!(r.last_result(), Some(json!({ "answers": {} })));
        r.stop().await;
    }
}

/// a non-blocking question is dismissible
#[rt::test]
async fn a_non_blocking_question_is_dismissible() {
    let ask = MockUserInputTurn { is_blocking: Some(false), ..user_input("q", "H", "Q?", &[("a", "b")]) };
    let r = rig(MockConfig::turns([MockTurnScript::UserInput(ask)]));
    r.start().await;
    r.plan("x").await;
    let asked = r.wait_type(T::UserInputRequested).await;
    assert_eq!(payload(&asked)["dismissible"], true);
    r.answer(&asked, json!({ "q": "a" }));
    r.wait_type(T::TurnCompleted).await;
    r.stop().await;
}

// codex session — interrupt ordering

/// settles a pending approval as cancel BEFORE turn/interrupt reaches the provider
#[rt::test]
async fn settles_a_pending_approval_as_cancel_before_turn_interrupt_reaches_the_provider() {
    let r = rig(MockConfig::turns([command_approval("sleep 30")]));
    r.start().await;
    r.send("sleep").await;
    let opened = r.wait_type(T::RequestOpened).await;

    r.interrupt(None).await;

    let resolved = r.wait_type(T::RequestResolved).await;
    assert_eq!(resolved.request_id, opened.request_id);
    assert_eq!(payload(&resolved)["decision"], "cancel");

    // The approval's answer reached the wire before the interrupt request did.
    let received = r.received();
    let answer = received.iter().position(|frame| frame.result.is_some()).unwrap();
    assert!(answer < first_of(&received, "turn/interrupt").unwrap(), "settle, THEN interrupt: the server must still hold the request");
    r.stop().await;
}

/// a turn/interrupt failure that is NOT the benign race REJECTS
#[rt::test]
async fn a_turn_interrupt_failure_that_is_not_the_benign_race_rejects() {
    // `-32600` is this server's catch-all (a malformed `turn/interrupt` of OURS lands on it too, `13-error-envelopes.ndjson` case (c)), so only the
    // message separates "already settled" from "the interrupt did not happen".
    let interrupt_error = Some(MockRpcError::new(-32600, "Invalid request: missing field `turnId`"));
    let r = rig(MockConfig { interrupt_error, ..silent() });
    r.start().await;
    r.send("x").await;
    r.wait_type(T::TurnStarted).await;

    let refused = r.session.interrupt_turn(None, CodexInterruptOptions::default()).await.unwrap_err();
    assert_matches_re!(refused.message(), "missing field");

    // And the turn is still the active one: the model never stopped, so clearing it would strand a running turn the UI can no longer Stop.
    let summary = r.session.summary();
    assert_eq!(summary.status, ProviderSessionStatus::Running);
    assert!(summary.active_turn_id.is_some());
    r.stop().await;
}

/// still swallows the benign "no active turn" race and clears the stale turn
#[rt::test]
async fn still_swallows_the_benign_no_active_turn_race_and_clears_the_stale_turn() {
    // The other half of the same branch: the turn settled underneath us, the user's Stop got what they asked for, and the session must
    // not stay `running` for ever.
    let r = rig(MockConfig { interrupt_error: Some(MockRpcError::new(-32600, "no active turn to interrupt")), ..silent() });
    r.start().await;
    r.send("x").await;
    r.wait_type(T::TurnStarted).await;

    r.interrupt(None).await;

    let summary = r.session.summary();
    assert_eq!(summary.status, ProviderSessionStatus::Ready);
    assert_eq!(summary.active_turn_id, None);
    r.stop().await;
}

// codex session — a live turn's children are interrupted first

/// interrupts every child BEFORE the parent's own turn/interrupt
#[rt::test]
async fn interrupts_every_child_before_the_parent_s_own_turn_interrupt() {
    // Collab children are full threads on the same connection, so interrupting only the parent leaves the fleet running and spending tokens. Order is
    // load-bearing: the parent's interrupt can settle the turn and tear down the bookkeeping that names the children.
    let r = rig(MockConfig::turns([spawn_child(true)]));
    r.start().await;
    let turn = r.send("spawn").await;
    r.wait_type(T::TaskStarted).await;
    r.barrier().await;
    assert_eq!(r.session.summary().active_turn_id.as_ref(), Some(&turn.turn_id), "the parent turn is still live");

    r.interrupt(Some(&turn.turn_id)).await;

    let interrupts = r.sent("turn/interrupt");
    let child = interrupts.iter().position(|params| params["threadId"] == "child-1").expect("the child turn was never interrupted on the wire");
    let parent = interrupts.iter().position(|params| params["turnId"] == turn.turn_id.as_str()).expect("the parent turn was never interrupted");
    assert!(child < parent, "children first, then the parent");
    r.stop().await;
}

// codex session — hasSubagents is per TURN

/// reports true for the turn that had subagents and false for the next
#[rt::test]
async fn reports_true_for_the_turn_that_had_subagents_and_false_for_the_next() {
    // The known agent paths are pruned only by a terminal `subAgentActivity`, which a turn whose fleet is still running never sends. Left alone they
    // make every later turn claim subagents; cleared at interrupt time instead they report false for the very turn that HAD them. They are cleared after
    // the turn's usage reads them.
    let r = rig(MockConfig::turns([spawn_child(false), text("plain")]));
    r.start().await;

    r.send("spawn").await;
    let with_agents = r.wait_type(T::TurnCompleted).await;
    assert_eq!(payload(&with_agents)["tokenUsage"]["hasSubagents"], true);

    r.barrier().await;
    r.send("plain").await;
    r.wait_count(T::TurnCompleted, 2).await;
    let plain = &r.of_type(T::TurnCompleted)[1];
    assert_eq!(payload(plain)["tokenUsage"]["hasSubagents"], false, "the next turn must start from an empty set");
    r.stop().await;
}

// codex session — session-scoped Stop with no running turn

/// stops the background fleet instead of returning a no-op
#[rt::test]
async fn stops_the_background_fleet_instead_of_returning_a_no_op() {
    let r = rig(MockConfig::turns([spawn_child(false)]));
    r.start().await;
    r.send("spawn").await;
    // The parent turn finishes while the child keeps working: "background work outlives the turn".
    r.wait_type(T::TurnCompleted).await;
    r.barrier().await;
    r.wait_type(T::TaskStarted).await;

    // Session-scoped Stop: no turn id.
    r.interrupt(None).await;

    // (a) the child was interrupted ON THE WIRE, not just locally
    let child_interrupts = r.sent("turn/interrupt").into_iter().filter(|params| params["threadId"] == "child-1").count();
    assert_eq!(child_interrupts, 1, "the fleet is reached, not only the root thread");

    // (b) the live task is closed so the liveness registry can clear
    let task_rows = r.of_type(T::TaskCompleted);
    assert!(task_rows.iter().any(|event| payload(event)["status"] == "stopped"), "task.completed {{stopped}} is what clears backgroundLiveness");
    r.interrupt(None).await;
    assert_eq!(r.of_type(T::TaskCompleted).len(), task_rows.len(), "a second Stop has no work left to close");
    r.stop().await;
}

// codex session — Stop closes a child re-engaged after it completed

/// the relaunch registers the new run, so a session-scoped Stop closes it `stopped`
#[rt::test]
async fn the_relaunch_registers_the_new_run_so_a_session_scoped_stop_closes_it_stopped() {
    // The child's first run ends (its own turn completes, and the parent's `subAgentActivity completed` closes the task, which drops it from the
    // live-task registry), then the child's next turn relaunches it. Without a relaunch start nothing put it back, and Stop left the new run open.
    let r = rig(MockConfig::turns([spawn_child(false)]));
    r.start().await;
    r.send("spawn").await;
    r.wait_type(T::TurnCompleted).await;
    r.barrier().await;
    r.barrier().await;

    r.notify("turn/completed", json!({ "threadId": "child-1", "turn": turn_of("child-1-turn", "completed") })).await;
    let done = json!({ "type": "subAgentActivity", "id": "sub-child-1-done", "kind": "completed", "agentThreadId": "child-1", "agentPath": "/root/child-1" });
    r.notify("item/completed", json!({ "item": done, "threadId": r.provider_thread_id(), "turnId": "turn-x", "completedAtMs": 1 })).await;
    let first_launch = r.of_type(T::TaskStarted)[0].event_id.clone();
    r.notify("turn/started", json!({ "threadId": "child-1", "turn": turn_of("child-1-turn-2", "inProgress") })).await;
    let relaunched = move |event: &RuntimeEvent| event.event_type() == T::TaskStarted && event.event_id != first_launch;
    let relaunch = r.wait(relaunched, "the relaunch start").await;

    r.interrupt(None).await;

    let stopped = r.child_stopped().await;
    assert!(r.index_of(&stopped) > r.index_of(&relaunch));
    r.stop().await;
}

// codex session — a collab child's own calls

/// A child's item as its own thread reports it: the child's call, under the child's namespace.
fn child_command(id: &str, status: &str) -> Value {
    json!({
        "type": "commandExecution", "id": id, "pluginId": null, "scriptPath": null, "command": "make -j8", "cwd": cwd(), "processId": null,
        "source": "agent", "status": status, "commandActions": [], "aggregatedOutput": null, "exitCode": null, "durationMs": null
    })
}

/// a child's item declined with no request behind it is a policy deny — owned by the child
#[rt::test]
async fn a_child_s_item_declined_with_no_request_behind_it_is_a_policy_deny_owned_by_the_child() {
    let r = rig(MockConfig::turns([spawn_child(false)]));
    r.start().await;
    r.send("spawn").await;
    r.wait_type(T::TaskStarted).await;
    let item = child_command("policy-denied-1", "declined");
    r.notify("item/completed", json!({ "item": item, "threadId": "child-1", "turnId": "child-1-turn", "completedAtMs": 1 })).await;
    let denied = r.wait_type(T::ToolDenied).await;
    assert_eq!(provider_item_id(&denied), Some("policy-denied-1"));
    assert_eq!(payload(&denied)["agentId"], "child-1");
    assert_eq!(denied.agent_id.as_deref(), Some("child-1"), "the deny is a row of the child's drill-in");
    r.stop().await;
}

/// a session-scoped Stop closes a child's running command, as the child's, before its task
#[rt::test]
async fn a_session_scoped_stop_closes_a_child_s_running_command_as_the_child_s_before_its_task() {
    let r = rig(MockConfig::turns([spawn_child(false)]));
    r.start().await;
    r.send("spawn").await;
    r.wait_type(T::TurnCompleted).await;
    r.barrier().await;
    let item = child_command("call_long", "inProgress");
    r.notify("item/started", json!({ "item": item, "threadId": "child-1", "turnId": "child-1-turn", "startedAtMs": 0 })).await;
    let is_call = |event: &RuntimeEvent| {
        event.event_type() == T::ItemStarted && event.agent_id.as_deref() == Some("child-1") && provider_item_id(event) == Some("call_long")
    };
    let item_id = r.wait(is_call, "the child's call is a row").await.item_id.clone();

    r.interrupt(None).await;

    let is_end = move |event: &RuntimeEvent| event.event_type() == T::ItemCompleted && event.item_id == item_id;
    let closed = r.wait(is_end, "the child's running call closed").await;
    assert_eq!(closed.agent_id.as_deref(), Some("child-1"));
    assert_eq!(payload(&closed)["status"], "failed");
    assert_eq!(payload(&closed)["agentId"], "child-1");
    // Calls before tasks, as every other close-out orders them (the exit, the host's leftover closers): a call never outlives the agent that ran it.
    let stopped = r.child_stopped().await;
    assert!(r.index_of(&closed) < r.index_of(&stopped), "the call closes before its task's stopped row");
    r.stop().await;
}

/// a child's card declined after the PARENT's turn settled is still the user's decline
#[rt::test]
async fn a_child_s_card_declined_after_the_parent_s_turn_settled_is_still_the_user_s_decline() {
    // A parent whose `wait` returned settles its turn while the child's card is still open: the session's per-item bookkeeping for the child must not go
    // with the parent's turn, or the decline reads "you were not asked".
    let r = rig(child_settles(MockChildItem::Command, MockParentSettles::WhileAsking));
    r.start().await;
    r.send("spawn").await;
    let opened = r.wait_type(T::RequestOpened).await;
    r.wait_type(T::TurnCompleted).await;
    r.barrier().await;

    r.approve(&opened, ApprovalDecision::Decline);
    let declined = |event: &RuntimeEvent| {
        event.event_type() == T::ItemCompleted && event.agent_id.as_deref() == Some("child-1") && payload(event)["status"] == "declined"
    };
    r.wait(declined, "the child's call ends declined").await;
    r.child_task(T::TaskUpdated).await;
    assert!(!r.has(T::ToolDenied), "the USER declined this one, after the parent's turn ended; it is not a policy deny");
    r.stop().await;
}

/// a child's remembered diff survives the parent's settle
#[rt::test]
async fn a_child_s_remembered_diff_survives_the_parent_s_settle() {
    let r = rig(child_settles(MockChildItem::FileChange, MockParentSettles::BeforeAsking));
    r.start().await;
    r.send("spawn").await;
    let opened = r.wait_type(T::RequestOpened).await;
    let card = payload(&opened);
    assert_matches_re!(card["detail"].as_str().unwrap(), r"child\.txt");
    assert_eq!(list_of(&card["args"]["changes"], "path"), ["/tmp/child.txt"], "the child's item was remembered past the parent's turn");
    r.approve(&opened, ApprovalDecision::Accept);
    r.child_task(T::TaskUpdated).await;
    r.stop().await;
}

/// a child's approval rows ride the parent turn live when the request arrives, as its call does
#[rt::test]
async fn a_child_s_approval_rows_ride_the_parent_turn_live_when_the_request_arrives() {
    let live = rig(MockConfig::turns([MockTurnScript::ChildApproval(child_approval(MockChildItem::Command))]));
    live.start().await;
    let turn = live.send("spawn").await;
    let opened = live.wait_type(T::RequestOpened).await;
    assert_eq!(opened.turn_id.as_ref(), Some(&turn.turn_id), "the parent's turn, not the child's own");
    assert_eq!(opened.agent_id, None, "still the parent's card");
    let refs = opened.provider_refs.clone().unwrap();
    assert_eq!(refs.provider_turn_id.as_deref(), Some("child-1-turn"), "the child's turn stays the provider's ref");
    live.approve(&opened, ApprovalDecision::Accept);
    let resolved = live.wait_type(T::RequestResolved).await;
    assert_eq!(resolved.turn_id.as_ref(), Some(&turn.turn_id));
    live.wait_type(T::TurnCompleted).await;
    live.stop().await;

    // A child asking between parent turns: no parent turn is live, so none.
    let idle = rig(child_settles(MockChildItem::Command, MockParentSettles::BeforeAsking));
    idle.start().await;
    idle.send("spawn").await;
    let asked = idle.wait_type(T::RequestOpened).await;
    assert_eq!(asked.turn_id, None);
    idle.approve(&asked, ApprovalDecision::Accept);
    idle.child_task(T::TaskUpdated).await;
    idle.stop().await;
}

// codex session — a collab child's open cards end with the child
//
// Nothing waits on an answer once the child's turn or thread ended (fixtures README observation 20). The card is settled as a Stop settles one: once, on
// its opening turn stamp, nothing answered on the wire.

async fn an_approval_open_as_the_child_s_turn_ends(step: MockChildAskStep) {
    let r = rig(child_ends(MockChildItem::Command, &[step, MockChildAskStep::Resolved]));
    r.start().await;
    let turn = r.send("spawn").await;
    let opened = r.wait_type(T::RequestOpened).await;
    assert_eq!(opened.turn_id.as_ref(), Some(&turn.turn_id));

    let resolved = r.wait_type(T::RequestResolved).await;
    assert_eq!(resolved.request_id, opened.request_id);
    assert_eq!(payload(&resolved), json!({ "requestType": "command_execution_approval", "decision": "cancel", "withdrawn": true }));
    assert_eq!(resolved.turn_id.as_ref(), Some(&turn.turn_id), "the parent turn the card rode, as it was opened");
    assert_eq!(resolved.agent_id, None, "still the parent's card");

    // The card first, as a Stop settles it: before the child's abandoned call closes and before the child's own task row.
    let ended = |event: &RuntimeEvent| event.event_type() == T::ItemCompleted && event.agent_id.as_deref() == Some("child-1");
    let call_closed = r.wait(ended, "the child's abandoned call closed").await;
    let task_row = r.child_task(T::TaskUpdated).await;
    assert!(r.index_of(&resolved) < r.index_of(&call_closed));
    assert!(r.index_of(&call_closed) < r.index_of(&task_row));

    // The handler is finished, not dangling, and wrote nothing: the server resolved the request itself.
    r.barrier().await;
    r.barrier().await;
    assert_eq!(r.resolutions_of(&opened).len(), 1);
    assert!(r.answers_to(&opened).is_empty());

    // An answer that comes after it changes nothing.
    r.approve(&opened, ApprovalDecision::Accept);
    r.barrier().await;
    assert_eq!(r.resolutions_of(&opened).len(), 1);
    assert!(r.answers_to(&opened).is_empty());
    r.stop().await;
}

/// an approval open as the child's turn ends interrupted: cancelled once, on its parent turn, never answered
#[rt::test]
async fn an_approval_open_as_the_child_s_turn_ends_interrupted_is_cancelled_once_never_answered() {
    an_approval_open_as_the_child_s_turn_ends(MockChildAskStep::TurnInterrupted).await;
}

/// an approval open as the child's turn ends completed: cancelled once, on its parent turn, never answered
#[rt::test]
async fn an_approval_open_as_the_child_s_turn_ends_completed_is_cancelled_once_never_answered() {
    an_approval_open_as_the_child_s_turn_ends(MockChildAskStep::TurnCompleted).await;
}

/// a question open when the child's turn is interrupted is cancelled once, turnless, and never answered
#[rt::test]
async fn a_question_open_when_the_child_s_turn_is_interrupted_is_cancelled_once_turnless_and_never_answered() {
    let r = rig(child_ends(MockChildItem::Question, &[MockChildAskStep::TurnInterrupted, MockChildAskStep::Resolved]));
    r.start().await;
    r.send("spawn").await;
    let asked = r.wait_type(T::UserInputRequested).await;
    assert_eq!(asked.turn_id, None);

    let resolved = r.wait_type(T::UserInputResolved).await;
    assert_eq!(resolved.request_id, asked.request_id);
    assert_eq!(payload(&resolved), json!({ "answers": {}, "withdrawn": true }));
    assert_eq!(resolved.turn_id, None, "turnless, as it was asked");
    assert_eq!(resolved.agent_id, None);
    let task_row = r.child_task(T::TaskUpdated).await;
    assert!(r.index_of(&resolved) < r.index_of(&task_row));

    r.barrier().await;
    r.barrier().await;
    assert_eq!(r.resolutions_of(&asked).len(), 1);
    assert!(r.answers_to(&asked).is_empty());

    r.answer(&asked, json!({ "branch": "main" }));
    r.barrier().await;
    assert_eq!(r.resolutions_of(&asked).len(), 1);
    assert!(r.answers_to(&asked).is_empty());
    r.stop().await;
}

/// the child's thread closing with no turn end cancels its open {command, question} card the same way
#[rt::test]
async fn the_child_s_thread_closing_with_no_turn_end_cancels_its_open_card_the_same_way() {
    for item in [MockChildItem::Command, MockChildItem::Question] {
        let r = rig(child_ends(item, &[MockChildAskStep::ThreadClosed]));
        r.start().await;
        let turn = r.send("spawn").await;
        let opened = r.card().await;
        let resolved = r.settled(&opened).await;
        assert_eq!(payload(&resolved)["withdrawn"], true);
        assert_eq!(resolved.turn_id, (item == MockChildItem::Command).then_some(turn.turn_id));
        let task_closed = r.child_task(T::TaskCompleted).await;
        assert!(r.index_of(&resolved) < r.index_of(&task_closed), "the card before the child's task row");

        r.barrier().await;
        r.barrier().await;
        assert_eq!(r.resolutions_of(&opened).len(), 1);
        assert!(r.answers_to(&opened).is_empty());
        r.stop().await;
    }
}

/// serverRequest/resolved alone cancels the child's open {command, question} card while the child's turn runs on
#[rt::test]
async fn server_request_resolved_alone_cancels_the_child_s_open_card_while_the_child_s_turn_runs_on() {
    for item in [MockChildItem::Command, MockChildItem::Question] {
        // The resolution with no turn end behind it: whatever settles the card here is the resolved branch, not the child's turn end.
        let r = rig(child_ends(item, &[MockChildAskStep::Resolved]));
        r.start().await;
        let turn = r.send("spawn").await;
        let opened = r.card().await;
        let resolved = r.settled(&opened).await;
        assert_eq!(payload(&resolved)["withdrawn"], true);
        assert_eq!(resolved.turn_id, (item == MockChildItem::Command).then_some(turn.turn_id));

        r.barrier().await;
        r.barrier().await;

        assert!(!r.events.events().iter().any(|event| of_task(event, T::TaskUpdated, "child-1")));
        assert_eq!(r.resolutions_of(&opened).len(), 1);
        assert!(r.answers_to(&opened).is_empty());
        r.notify("turn/completed", json!({ "threadId": "child-1", "turn": turn_of("child-1-turn", "interrupted") })).await;
        r.barrier().await;
        assert_eq!(r.resolutions_of(&opened).len(), 1, "a later turn end adds no resolution");
        assert!(r.answers_to(&opened).is_empty());
        r.stop().await;
    }
}

/// an answer before the child's turn end remains its only resolution
#[rt::test]
async fn an_answer_before_the_child_s_turn_end_remains_its_only_resolution() {
    // The user's answer first: it is the card's one resolution, and it goes on the wire; the child's turn end after it finds nothing parked.
    let r = rig(MockConfig::turns([MockTurnScript::ChildApproval(child_approval(MockChildItem::Command))]));
    r.start().await;
    r.send("spawn").await;
    let first = r.wait_type(T::RequestOpened).await;
    r.approve(&first, ApprovalDecision::Accept);
    r.notify("turn/completed", json!({ "threadId": "child-1", "turn": turn_of("child-1-turn", "interrupted") })).await;
    r.wait(|event| event.event_type() == T::ItemCompleted && event.agent_id.as_deref() == Some("child-1"), "the child's call").await;
    r.barrier().await;
    let resolutions = r.resolutions_of(&first);
    assert_eq!(resolutions.len(), 1);
    assert_eq!(payload(&resolutions[0]), json!({ "requestType": "command_execution_approval", "decision": "accept" }));
    assert_eq!(r.answers_to(&first), [json!({ "decision": "accept" })]);
    r.stop().await;
}

/// another child's end leaves this child's card open for its answer
#[rt::test]
async fn another_child_s_end_leaves_this_child_s_card_open_for_its_answer() {
    let r = rig(MockConfig::turns([MockTurnScript::ChildApproval(child_approval(MockChildItem::Command))]));
    r.start().await;
    r.send("spawn").await;
    let opened = r.wait_type(T::RequestOpened).await;
    r.notify("turn/started", json!({ "threadId": "child-2", "turn": turn_of("child-2-turn", "inProgress") })).await;
    r.notify("turn/completed", json!({ "threadId": "child-2", "turn": turn_of("child-2-turn", "interrupted") })).await;
    r.notify("thread/closed", json!({ "threadId": "child-2" })).await;
    r.barrier().await;
    assert_eq!(r.resolutions_of(&opened).len(), 0);

    r.approve(&opened, ApprovalDecision::Accept);
    r.child_task(T::TaskUpdated).await;
    assert_eq!(r.resolutions_of(&opened).len(), 1);
    assert_eq!(r.answers_to(&opened), [json!({ "decision": "accept" })]);
    r.stop().await;
}

/// the parent's own cards are untouched by a child's turn end, its thread's close, or another request's resolution
#[rt::test]
async fn the_parent_s_own_cards_are_untouched_by_a_child_s_end_or_another_request_s_resolution() {
    // A child's end reaches the child's cards only, and a resolution only the card it names. A message-mode question is never a parked request, so
    // nothing here can reach it either.
    let r = rig(MockConfig::turns([command_approval("ls -1")]));
    r.start().await;
    let turn = r.send("ls").await;
    let opened = r.wait_type(T::RequestOpened).await;
    let parent = r.provider_thread_id();
    let item = json!({
        "type": "agentMessage", "id": "msg-async", "text": "Which branch?", "phase": "final_answer", "memoryCitation": null, "delivery": "async",
        "questions": [{ "title": "Branch", "options": ["main", "dev"] }]
    });
    r.notify("item/completed", json!({ "item": item, "threadId": parent, "turnId": turn.turn_id, "completedAtMs": 1 })).await;
    let asked = r.wait_type(T::UserInputRequested).await;
    assert_eq!(payload(&asked)["responseMode"], "message");

    // A child this session never saw launched: its turn, its end, its close.
    r.notify("turn/started", json!({ "threadId": "child-9", "turn": turn_of("child-9-turn", "inProgress") })).await;
    r.notify("turn/completed", json!({ "threadId": "child-9", "turn": turn_of("child-9-turn", "interrupted") })).await;
    r.notify("thread/closed", json!({ "threadId": "child-9" })).await;
    // …and a resolution naming a request that is not this card.
    let request_id: i64 = opened.provider_refs.as_ref().unwrap().provider_request_id.as_ref().unwrap().parse().unwrap();
    r.notify("serverRequest/resolved", json!({ "threadId": parent, "requestId": request_id + 1 })).await;
    r.barrier().await;
    assert!(!r.events.events().iter().any(|event| is_resolution(event)), "nothing settled");

    r.approve(&opened, ApprovalDecision::Accept);
    let resolved = r.wait_type(T::RequestResolved).await;
    assert_eq!(payload(&resolved), json!({ "requestType": "command_execution_approval", "decision": "accept" }));
    r.turn_over(&turn).await;
    assert_eq!(r.answers_to(&opened), [json!({ "decision": "accept" })]);
    r.stop().await;
}

// codex session — the parent's own card nobody answered
//
// Its turn's end, its thread's close, or a `serverRequest/resolved` naming it ends the wait on it (a card still parked is never the ack of our own answer:
// every path that answers takes the card out before it writes). Left parked, the card paused the session's watchdog for every later turn, held one of the
// 32 in-flight slots, kept an approval blocking the composer, and a later Stop answered a request nothing waited on and wrote a second row for it.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Card {
    Approval,
    Question,
}

fn ask(card: Card, after_asking: MockParentAskEnd) -> MockTurnScript {
    match card {
        Card::Approval => command_then("ls -1", Some(after_asking)),
        Card::Question => MockTurnScript::UserInput(MockUserInputTurn {
            after_asking: Some(after_asking),
            ..user_input("branch", "Branch", "Which branch?", &[("main", "The default branch")])
        }),
    }
}

/// What a card nobody answered closes with.
fn withdrawn(card: Card) -> Value {
    match card {
        Card::Approval => json!({ "requestType": "command_execution_approval", "decision": "cancel", "withdrawn": true }),
        Card::Question => json!({ "answers": {}, "withdrawn": true }),
    }
}

/// a parent {command, question} card resolved mid-turn is cancelled once, frees its slot and wakes the watchdog
#[rt::test]
async fn a_parent_card_resolved_mid_turn_is_cancelled_once_frees_its_slot_and_wakes_the_watchdog() {
    for card in [Card::Approval, Card::Question] {
        let r = rig(MockConfig::turns([ask(card, vec![MockParentAskStep::Resolved])]));
        r.start().await;
        mock_timers();
        let turn = r.plan("go").await;
        let opened = r.card().await;
        let resolved = r.settled(&opened).await;
        assert_eq!(payload(&resolved), withdrawn(card));
        assert_eq!(resolved.turn_id.as_ref(), Some(&turn.turn_id), "the card's own turn, as it was opened");

        r.barrier().await;
        assert_eq!(r.session.summary().active_turn_id.as_ref(), Some(&turn.turn_id), "the turn runs on");

        // The provider stays silent for a whole window, the longer one while the command's item is open. The watchdog's Stop writes nothing more for the
        // card, and never answers it.
        let minutes = if card == Card::Approval { 30 } else { 10 };
        tick(minutes * 60_000).await;
        r.turn_over(&turn).await;
        assert_eq!(r.sent("turn/interrupt").len(), 1, "the watchdog fired");
        assert_eq!(r.resolutions_of(&opened).len(), 1);
        assert!(r.answers_to(&opened).is_empty());
        r.stop().await;
    }
}

/// a parent {command, question} card open as its turn ends (…) is cancelled once after the end; the next turn is watched
#[rt::test]
async fn a_parent_card_open_as_its_turn_ends_is_cancelled_once_after_the_end_and_the_next_turn_is_watched() {
    use MockParentAskStep::{Resolved, TurnInterrupted};
    for card in [Card::Approval, Card::Question] {
        for steps in [vec![TurnInterrupted], vec![TurnInterrupted, Resolved]] {
            let r = rig(MockConfig::turns([ask(card, steps.clone()), MockTurnScript::Silent]));
            r.start().await;
            mock_timers();
            let turn = r.plan("go").await;
            let opened = r.card().await;
            let turn_ended = r.turn_over(&turn).await;
            let resolved = r.settled(&opened).await;
            assert_eq!(payload(&resolved)["withdrawn"], true, "{card:?} {steps:?}");
            assert_eq!(resolved.turn_id.as_ref(), Some(&turn.turn_id), "the card's own turn, ended as it was");
            assert!(r.index_of(&turn_ended) < r.index_of(&resolved), "after the turn's end, so the host's own dismissal of a question comes first");
            r.barrier().await;
            assert_eq!(r.session.summary().active_turn_id, None);

            // The next turn is watched again: no stale card pauses it.
            let next = r.plan("again").await;
            assert_eq!(r.session.summary().active_turn_id.as_ref(), Some(&next.turn_id));

            r.barrier().await;
            tick(10 * 60_000).await;
            r.turn_over(&next).await;
            assert_eq!(r.sent("turn/interrupt").len(), 1, "the watchdog fired");
            assert_eq!(r.resolutions_of(&opened).len(), 1, "a later Stop writes nothing more");
            assert!(r.answers_to(&opened).is_empty(), "and sends nothing");
            r.stop().await;
        }
    }
}

/// the parent's own thread closing with a card open cancels it once, never answered
#[rt::test]
async fn the_parent_s_own_thread_closing_with_a_card_open_cancels_it_once_never_answered() {
    let r = rig(MockConfig::turns([command_approval("ls -1")]));
    r.start().await;
    let turn = r.send("ls").await;
    let opened = r.wait_type(T::RequestOpened).await;
    r.notify("thread/closed", json!({ "threadId": r.provider_thread_id() })).await;
    let resolved = r.wait_type(T::RequestResolved).await;
    assert_eq!(resolved.request_id, opened.request_id);
    assert_eq!(payload(&resolved)["withdrawn"], true);
    assert_eq!(resolved.turn_id.as_ref(), Some(&turn.turn_id));
    r.barrier().await;
    r.barrier().await;
    assert!(r.answers_to(&opened).is_empty());
    r.stop().await;
}

/// a card no turn raised outlives a turn's end; its thread's close ends it
#[rt::test]
async fn a_card_no_turn_raised_outlives_a_turn_s_end_and_its_thread_s_close_ends_it() {
    // An MCP server may ask outside any turn (`turnId: null`): a turn's end says nothing about whether anything still waits on it.
    let ask = MockElicitationTurn { server_name: "serena".to_owned(), message: "Allow it?".to_owned(), turnless: Some(true), ..Default::default() };
    let r = rig(MockConfig::turns([MockTurnScript::Elicitation(ask)]));
    r.start().await;
    let turn = r.send("go").await;
    let opened = r.wait_type(T::RequestOpened).await;
    assert_eq!(opened.provider_refs.as_ref().and_then(|refs| refs.provider_turn_id.clone()), None, "asked outside any turn");
    let parent = r.provider_thread_id();
    r.notify("turn/completed", json!({ "threadId": parent, "turn": turn_of(&turn.turn_id, "interrupted") })).await;
    r.barrier().await;
    assert_eq!(r.resolutions_of(&opened).len(), 0, "the turn's end is not its end");

    r.notify("thread/closed", json!({ "threadId": parent })).await;
    let resolved = r.wait_type(T::RequestResolved).await;
    assert_eq!(resolved.request_id, opened.request_id);
    assert_eq!(payload(&resolved)["withdrawn"], true);
    r.barrier().await;
    r.stop().await;
}

// codex session — the liveness watchdog really pauses

/// answering a card that outlived the window does not kill the turn
#[rt::test]
async fn answering_a_card_that_outlived_the_window_does_not_kill_the_turn() {
    let held = MockFileChangeApprovalTurn { hold_after_approval: Some(true), ..file_change("/tmp/a.txt", "x\n") };
    let r = rig(MockConfig::turns([MockTurnScript::FileChangeApproval(held)]));
    r.start().await;
    mock_timers();
    r.send("write").await;
    let opened = r.wait_type(T::RequestOpened).await;

    tick(2 * 30 * 60_000).await;
    r.barrier().await;
    assert_eq!(r.sent("turn/interrupt").len(), 0, "the card pauses the watchdog");
    r.approve(&opened, ApprovalDecision::Accept);
    r.barrier().await;
    tick(100).await;
    r.barrier().await;
    assert_eq!(r.sent("turn/interrupt").len(), 0, "answering resets the window");
    r.stop().await;
}

// codex session — a dead child never leaves a running state

/// settles the turn, fails parked requests and only THEN emits session.exited
#[rt::test]
async fn settles_the_turn_fails_parked_requests_and_only_then_emits_session_exited() {
    let r = rig(MockConfig::turns([MockTurnScript::ExitMidTurn(MockExitMidTurn { exit_code: 1 })]));
    r.start().await;
    r.send("x").await;
    r.wait_type(T::SessionExited).await;

    let events = r.events.events();
    let last = |r#type: T| events.iter().rposition(|event| event.event_type() == r#type);
    let turn = last(T::TurnCompleted).expect("the in-flight turn is settled");
    let exit = last(T::SessionExited).unwrap();
    assert!(turn < exit, "the turn settles BEFORE session.exited");
    assert_eq!(payload(&events[turn])["state"], "failed", "a non-zero exit settles the turn failed");

    // A SIGTERM'd child writes not one further byte (fixtures README obs. 16), so the exit is the ONLY thing that can close its in-progress item: the
    // `14-…` capture's dangling `command_execution`.
    let (closed, opened) = (r.of_type(T::ItemCompleted), r.of_type(T::ItemStarted));
    assert!(!opened.is_empty(), "the turn really opened a tool item");
    for open in &opened {
        assert!(closed.iter().any(|done| done.item_id == open.item_id), "item {:?} was left spinning after the child died", open.item_id);
    }
    assert!(last(T::ItemCompleted).unwrap() < exit, "items close BEFORE session.exited");

    assert_eq!(exit, events.len() - 1, "session.exited is last");
    let exited = payload(&events[exit]);
    assert_eq!(exited["exitKind"], "error");
    assert_eq!(exited["recoverable"], true, "recovery is thread/resume against the rollout file");
    assert!(!r.session.is_live());
    assert!(r.closed.get());
    let refused = r.session.send_turn(CodexSendTurnInput::text("y")).await.unwrap_err();
    assert_matches_re!(refused.message(), "not connected");
    r.stop().await;
}

/// a crash is reported as itself, not as an earlier turn's error
#[rt::test]
async fn a_crash_is_reported_as_itself_not_as_an_earlier_turn_s_error() {
    let turns = MockConfig::turns([MockTurnScript::Silent, MockTurnScript::ExitMidTurn(MockExitMidTurn { exit_code: 1 })]);
    let r = rig(MockConfig { thread_id: Some("own".to_owned()), ..turns });
    r.start().await;
    let turn_id = r.send("x").await.turn_id;
    let error = json!({ "message": "You've hit your usage limit.", "codexErrorInfo": null, "additionalDetails": null });
    r.notify("error", json!({ "error": error, "willRetry": false, "threadId": "own", "turnId": turn_id })).await;
    assert_eq!(r.session.summary().last_error.as_deref(), Some("You've hit your usage limit."));
    r.interrupt(Some(&turn_id)).await;
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.session.summary().last_error, None, "the turn that failed is over");

    r.send("y").await;
    r.wait_type(T::SessionExited).await;
    let settled = r.of_type(T::TurnCompleted);
    assert_matches_re!(payload(settled.last().unwrap())["errorMessage"].as_str().unwrap(), "code 1");
    r.stop().await;
}

/// a crash's exit says what the child wrote to stderr
#[rt::test]
async fn a_crash_s_exit_says_what_the_child_wrote_to_stderr() {
    let turns = MockConfig::turns([MockTurnScript::ExitMidTurn(MockExitMidTurn { exit_code: 1 })]);
    let r = rig(MockConfig { stderr: Some("ERROR codex: the state store is corrupt\n".to_owned()), ..turns });
    r.start().await;
    let is_row = |event: &RuntimeEvent| payload(event)["message"].as_str().is_some_and(|message| message.contains("state store"));
    r.events.wait_for(is_row, "the stderr row").await.unwrap();
    r.send("x").await;
    let exited = payload(&*r.wait_type(T::SessionExited).await);
    assert_matches_re!(exited["reason"].as_str().unwrap(), "code 1\n.*the state store is corrupt$");
    r.stop().await;
}

/// a slow MCP App request fails alone, without the turn that is running
#[rt::test]
async fn a_slow_mcp_app_request_fails_alone_without_the_turn_that_is_running() {
    let mcp_apps = MockMcpApps { contents: Some(MockMcpAppContents::Hang), tools: None };
    let r = rig(MockConfig { mcp_apps: Some(mcp_apps), ..silent() });
    r.start().await;
    r.send("x").await;
    mock_timers();
    let read = r.session.mcp_read_resource(McpAppReadResourceInput { server: "apps".to_owned(), uri: "ui://apps/data.json".to_owned() });
    r.wait_for_sent("mcpServer/resource/read").await;
    tick(120_000).await;
    assert_matches_re!(read.await.unwrap_err().message(), "mcpServer/resource/read timed out after 120000ms");
    r.barrier().await;
    assert!(r.session.is_live());
    assert!(!r.has(T::TurnCompleted), "the turn runs on");
    r.stop().await;
}

/// a zero exit settles the turn interrupted and reports a graceful exit
#[rt::test]
async fn a_zero_exit_settles_the_turn_interrupted_and_reports_a_graceful_exit() {
    let r = rig(MockConfig::turns([MockTurnScript::ExitMidTurn(MockExitMidTurn { exit_code: 0 })]));
    r.start().await;
    r.send("x").await;
    assert_eq!(payload(&*r.wait_type(T::SessionExited).await)["exitKind"], "graceful");
    assert_eq!(payload(r.of_type(T::TurnCompleted).last().unwrap())["state"], "interrupted");
    r.stop().await;
}

// codex session — a card nobody answered, closed by the session's own teardown
//
// An interrupt, a Stop, the process dying under it: one row marked `withdrawn` ("Request cancelled" / "Question cancelled"), on the stamps the card was
// opened with, as Claude's, Grok's and OpenCode's are. The user's own answers, a `cancel` among them, keep their normal row.

/// A session whose one turn has parked the card.
async fn parked(card: Card, after_asking: Option<MockParentAskEnd>) -> (Rig, Event) {
    let script = match card {
        Card::Approval => command_then("sleep 30", after_asking),
        Card::Question => MockTurnScript::UserInput(MockUserInputTurn { after_asking, ..user_input("q", "H", "Q?", &[("a", "b")]) }),
    };
    let r = rig(MockConfig::turns([script]));
    r.start().await;
    r.turn("x", if card == Card::Approval { InteractionMode::Default } else { InteractionMode::Plan }).await;
    let opened = r.wait_type(if card == Card::Approval { T::RequestOpened } else { T::UserInputRequested }).await;
    (r, opened)
}

/// an interrupt withdraws a parked {approval, question}: one row, on its own stamps — and still cancels it on the wire
#[rt::test]
async fn an_interrupt_withdraws_a_parked_card_one_row_on_its_own_stamps_and_still_cancels_it_on_the_wire() {
    for card in [Card::Approval, Card::Question] {
        let (r, opened) = parked(card, None).await;
        r.interrupt(None).await;
        r.settled(&opened).await;
        let rows = r.resolutions_of(&opened);
        assert_eq!(rows.len(), 1, "one closing row");
        assert_eq!(payload(&rows[0]), withdrawn(card), "nobody answered it");
        assert_eq!(rows[0].turn_id, opened.turn_id, "on the turn the card was opened with");
        let answer = if card == Card::Approval { json!({ "decision": "cancel" }) } else { json!({ "answers": {} }) };
        assert_eq!(r.last_result(), Some(answer), "the server's request is still answered before the interrupt");
        r.stop().await;
        assert_eq!(r.resolutions_of(&opened).len(), 1, "a later Stop writes nothing more");
    }
}

/// a crash withdraws a parked {approval, question}: one row, on its own stamps, before session.exited
#[rt::test]
async fn a_crash_withdraws_a_parked_card_one_row_on_its_own_stamps_before_session_exited() {
    for card in [Card::Approval, Card::Question] {
        let (r, opened) = parked(card, Some(vec![MockParentAskStep::Exit])).await;
        r.wait_type(T::SessionExited).await;
        let rows = r.resolutions_of(&opened);
        assert_eq!(rows.len(), 1, "one closing row");
        assert_eq!(payload(&rows[0]), withdrawn(card), "nobody answered it");
        assert_eq!(rows[0].turn_id, opened.turn_id, "on the turn the card was opened with");
        if card == Card::Approval {
            assert_eq!(rows[0].item_id, opened.item_id, "and on its item");
        }
        let types = r.events.types();
        let closed_at = r.index_of(&rows[0]);
        let first = |r#type: T| types.iter().position(|seen| *seen == r#type).unwrap();
        assert!(closed_at < first(T::TurnCompleted), "the card closes before its turn settles, as every adapter's does");
        assert!(closed_at < first(T::SessionExited));
        r.stop().await;
    }
}

/// the user's own cancel is an answer: its normal row, never withdrawn
#[rt::test]
async fn the_user_s_own_cancel_is_an_answer_its_normal_row_never_withdrawn() {
    let (r, opened) = parked(Card::Approval, None).await;
    r.approve(&opened, ApprovalDecision::Cancel);
    r.wait_type(T::TurnCompleted).await;
    let rows = r.resolutions_of(&opened);
    assert_eq!(rows.len(), 1);
    assert_eq!(payload(&rows[0]), json!({ "requestType": "command_execution_approval", "decision": "cancel" }));
    assert_eq!(rows[0].turn_id, opened.turn_id);
    r.stop().await;
}

// codex session — spawn and handshake failures

/// a missing binary is an outcome, not an exception that hides the cause
#[rt::test]
async fn a_missing_binary_is_an_outcome_not_an_exception_that_hides_the_cause() {
    let r = rig_on("/nonexistent/codex-binary", |_| {});
    r.session.start().await.unwrap_err();
    let exited = payload(&*r.wait_type(T::SessionExited).await);
    assert_eq!(exited["exitKind"], "error");
    assert_matches_re!(exited["reason"].as_str().unwrap(), "failed to spawn");
    r.stop().await;
}

/// A box launch whose child is the test's own.
struct ScriptedBox(Rc<ProviderChild>);
#[async_trait(?Send)]
impl CodexBoxHost for ScriptedBox {
    fn spawn(&self, _input: BoxSpawnInput) -> Rc<ProviderChild> {
        self.0.clone()
    }
    async fn token(&self, _rejected_access_token: Option<&str>) -> Result<AgentTokenGrant> {
        panic!("this launch has no login")
    }
    async fn bridge_mcp_servers(&self, _servers: &[McpServerSpec]) -> Result<McpBridgePlan> {
        panic!("this launch has no servers")
    }
}

/// a child that never answers initialize is KILLED by the deadline, not left starting forever
#[rt::test]
async fn a_child_that_never_answers_initialize_is_killed_by_the_deadline() {
    let ended: Rc<RefCell<Option<ChildExitReason>>> = Rc::default();
    let exited: Deferred<ChildExitReason> = Deferred::new();
    let (stdout, stderr) = (PassThrough::new(), PassThrough::new());
    let child = Rc::new(ProviderChild {
        pid: None,
        box_: None,
        stdin: PassThrough::new().into(),
        stdout: stdout.clone().into(),
        stderr: stderr.clone().into(),
        exited: exited.promise(),
        has_exited: Rc::new({
            let ended = ended.clone();
            move || ended.borrow().is_some()
        }),
        exit_reason: Rc::new({
            let ended = ended.clone();
            move || ended.borrow().clone()
        }),
        kill: Rc::new(move |_| {
            let reason = ended.borrow_mut().get_or_insert(ChildExitReason::Signal { signal: SIGTERM }).clone();
            exited.resolve(reason.clone());
            stdout.end();
            stderr.end();
            Promise::resolved(reason)
        }),
    });
    let launch = CodexBoxLaunch { launch: Rc::new(ScriptedBox(child.clone())), env_unset: vec![], host_env: Env::new(), host_codex_home: None };
    let r = rig_on("/mock/codex", |options| options.box_ = Some(launch));
    mock_timers();
    let outcome = r.session.start();
    r.wait_for_sent("initialize").await;
    tick(30_000).await;
    assert_matches_re!(outcome.await.unwrap_err().message(), "timed out after 30000ms");
    assert!(child.has_exited(), "the provider process has ended, before waiting on its exit row");
    r.wait_type(T::SessionExited).await;
    assert!(!r.session.is_live(), "the thread does not stay starting forever");
    r.stop().await;
}

/// a child that exits before the handshake settles the session
#[rt::test]
async fn a_child_that_exits_before_the_handshake_settles_the_session() {
    let r = rig(MockConfig { exit_after_ms: Some(0), exit_code: Some(0), hang_on_initialize: Some(true), ..Default::default() });
    let error = r.session.start().await.unwrap_err();
    assert!(error.is::<CodexTransportClosedError>(), "{error:?}");
    let exited = payload(&*r.wait_type(T::SessionExited).await);
    assert!(!r.session.is_live());
    assert_matches_re!(exited["reason"].as_str().unwrap(), "code 0");
    r.stop().await;
}

// codex session — request ids are unique across a thread's SESSIONS

/// a second session of the same thread never reuses the first's request ids
#[rt::test]
async fn a_second_session_of_the_same_thread_never_reuses_the_first_s_request_ids() {
    // A thread outlives its provider sessions (host restart → `thread/resume`), but the request counter restarts at 1 with each one. Spelled
    // `codex-<threadId>-<n>`, the first approval of session two was identical to the first approval of session one, which the host had already resolved
    // and TOMBSTONED, so the new card was swallowed and the turn hung on a prompt the user never saw.
    //
    // One shared context across both sessions, exactly as the host has one adapter context for every session it opens.
    let context = create_fake_context(|_| {}).context;
    let open_approval = async |script: MockTurnScript| {
        let r = rig_with(MockConfig::turns([script]), |options| options.context = context.clone());
        r.start().await;
        r.send("go").await;
        let opened = r.wait_type(T::RequestOpened).await;
        r.stop().await;
        opened.request_id.clone().unwrap()
    };
    let first = open_approval(command_approval("rm -rf /tmp/x")).await;
    let second = open_approval(MockTurnScript::FileChangeApproval(file_change("/tmp/a.ts", "+x\n"))).await;
    assert_ne!(second, first, "a resolved id from a dead session must never come back");
}

/// ids stay unique WITHIN a session too
#[rt::test]
async fn ids_stay_unique_within_a_session_too() {
    let r = rig(MockConfig::turns([command_approval("one"), command_approval("two")]));
    r.start().await;
    r.send("a").await;
    let one = r.wait_type(T::RequestOpened).await;
    r.approve(&one, ApprovalDecision::Accept);
    r.wait_type(T::TurnCompleted).await;

    r.send("b").await;
    r.wait_count(T::RequestOpened, 2).await;
    let opened = r.of_type(T::RequestOpened);
    assert_ne!(opened[1].request_id, opened[0].request_id);
    r.stop().await;
}

// codex session — resume

/// resumes with excludeTurns:true and every launch param
#[rt::test]
async fn resumes_with_exclude_turns_and_every_launch_param() {
    let mock = MockConfig { thread_id: Some("codex-thread-9".to_owned()), ..MockConfig::turns([]) };
    let r = rig_with(mock, |options| options.resume_cursor = Some(json!({ "threadId": "prior-thread" })));
    let summary = r.start().await;
    assert_eq!(summary.resume_cursor, Some(json!({ "threadId": "codex-thread-9" })));
    assert_eq!(r.of_type(T::ThreadStarted).len(), 1, "a resume announces the thread even without a provider notification");
    let resume = &r.sent("thread/resume")[0];
    assert_eq!(resume["threadId"], "prior-thread");
    assert_eq!(resume["excludeTurns"], true, "full-history hydration is deprecated");
    assert_eq!(resume["approvalsReviewer"], "user", "explicit, including on resume");
    assert_eq!(resume["sandbox"], "read-only");
    assert_eq!(r.sent("thread/start").len(), 0);
    r.stop().await;
}

/// a failed resume falls back to a fresh thread and TELLS the user
#[rt::test]
async fn a_failed_resume_falls_back_to_a_fresh_thread_and_tells_the_user() {
    let mock = MockConfig { fail_resume: Some(true), ..MockConfig::turns([text("fresh")]) };
    let r = rig_with(mock, |options| options.resume_cursor = Some(json!({ "threadId": "gone" })));
    r.start().await;
    assert_eq!(r.sent("thread/start").len(), 1, "fell back to a fresh thread");
    // A `runtime.warning` renders tone `info` and got buried among the host's bubblewrap notices, so the user believed they had reopened their
    // conversation. Losing a conversation is an ERROR row.
    let errors = r.of_type(T::RuntimeError);
    let surfaced = errors.first().expect("never a silent degrade");
    assert_eq!(payload(surfaced)["class"], "provider_error");
    r.stop().await;
}

/// an app-server that dies while resuming fails the start and claims no new conversation
#[rt::test]
async fn an_app_server_that_dies_while_resuming_fails_the_start_and_claims_no_new_conversation() {
    let mock = MockConfig { exit_on_resume: Some(true), ..Default::default() };
    let r = rig_with(mock, |options| options.resume_cursor = Some(json!({ "threadId": "prior-thread" })));
    r.session.start().await.unwrap_err();
    r.wait_type(T::SessionExited).await;
    assert!(r.of_type(T::RuntimeError).is_empty());
    r.stop().await;
}

/// a malformed cursor means 'no resume', never an error
#[rt::test]
async fn a_malformed_cursor_means_no_resume_never_an_error() {
    for cursor in [json!("01a0c19d-e1f9-7e73-8dc5-a0d355d3d232"), json!({ "threadId": "../../etc/passwd" })] {
        let r = rig_with(MockConfig::turns([]), |options| options.resume_cursor = Some(cursor));
        r.start().await;
        assert_eq!(r.sent("thread/resume").len(), 0);
        assert_eq!(r.sent("thread/start").len(), 1);
        r.stop().await;
    }
}

// codex session — compaction

/// sends native compaction to the provider thread
#[rt::test]
async fn sends_native_compaction_to_the_provider_thread() {
    let r = rig(MockConfig { thread_id: Some("provider-compact".to_owned()), ..MockConfig::turns([]) });
    r.start().await;
    r.session.compact().await.unwrap();
    assert_eq!(r.sent("thread/compact/start"), [json!({ "threadId": "provider-compact" })]);
    r.stop().await;
}

/// a Stop before the compaction's turn has started interrupts it when it does
#[rt::test]
async fn a_stop_before_the_compactions_turn_interrupts_it() {
    let r = rig(MockConfig { thread_id: Some("provider-compact".to_owned()), ..MockConfig::turns([]) });
    r.start().await;
    r.session.compact().await.unwrap();
    r.session.interrupt_turn(None, CodexInterruptOptions::default()).await.unwrap();
    assert_eq!(r.sent("turn/interrupt").len(), 0, "no turn to name yet");

    let started = |id: &str| json!({ "threadId": "provider-compact", "turn": turn_of(id, "inProgress") });
    r.notify("turn/started", started("compact-1")).await;
    r.wait_for_sent("turn/interrupt").await;
    r.session.read_thread().await.unwrap();
    assert_eq!(r.sent("turn/interrupt"), [json!({ "threadId": "provider-compact", "turnId": "compact-1" })]);

    // The Stop was that compaction's: the next turn runs.
    r.notify("turn/started", started("later")).await;
    assert_eq!(r.sent("turn/interrupt").len(), 1);
    r.stop().await;
}

/// a message sent after that Stop is not interrupted in the compaction's place
#[rt::test]
async fn a_message_after_that_stop_is_not_interrupted() {
    let r = rig(MockConfig::turns([MockTurnScript::Silent]));
    r.start().await;
    r.session.compact().await.unwrap();
    r.session.interrupt_turn(None, CodexInterruptOptions::default()).await.unwrap();
    r.send("go on").await;
    r.wait_type(T::TurnStarted).await;
    r.session.read_thread().await.unwrap();
    assert_eq!(r.sent("turn/interrupt").len(), 0);
    r.stop().await;
}

// codex session — rollback

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}
fn target(first_removed: &str, dropped: &[&str], retained: &[&str]) -> RollbackTarget {
    RollbackTarget { first_removed_turn_id: first_removed.to_owned(), dropped_turn_ids: ids(dropped), retained_turn_ids: ids(retained) }
}
/// A thread with this history, newest first.
fn history(turn_ids: &[&str]) -> MockConfig {
    MockConfig { history_turn_ids: Some(ids(turn_ids)), ..MockConfig::turns([text("a")]) }
}

/// does not replace a conversation with a fresh one if a rewind cannot resume it
#[rt::test]
async fn does_not_replace_a_conversation_with_a_fresh_one_if_a_rewind_cannot_resume_it() {
    let r = rig_with(MockConfig { fail_resume: Some(true), ..Default::default() }, |options| {
        options.resume_cursor = Some(json!({ "threadId": "gone" }));
        options.require_resume = true;
    });
    assert_matches_re!(r.session.start().await.unwrap_err().message(), "thread not found");
    assert_eq!(r.sent("thread/start").len(), 0);
    r.stop().await;
}

/// rewinds a legacy thread through a verified fork and continues on its new cursor
#[rt::test]
async fn rewinds_a_legacy_thread_through_a_verified_fork_and_continues_on_its_new_cursor() {
    let mock = MockConfig {
        thread_id: Some("old".to_owned()),
        history_mode: Some(MockHistoryMode::Legacy),
        history_turn_ids: Some(ids(&["t3", "t2", "t1"])),
        turns_page_size: Some(2),
        fork_thread_id: Some("cut".to_owned()),
        fork_history_turn_ids: Some(ids(&["t1"])),
        ..Default::default()
    };
    let r = rig_with(mock, |options| options.resume_cursor = Some(json!({ "threadId": "old" })));
    r.start().await;
    let replacement = r.session.rollback_thread(target("t2", &["t2", "t3"], &["t1"])).await.unwrap();
    assert_eq!(replacement.unwrap().resume_cursor, Some(json!({ "threadId": "cut" })));
    let turns = r.session.read_thread().await.unwrap().turns;
    assert_eq!(turns.iter().map(|turn| turn.id.as_str()).collect::<Vec<_>>(), ["t1"]);
    assert_eq!(r.sent("thread/revert").len(), 0);
    let fork = &r.sent("thread/fork")[0];
    assert_eq!(fork["beforeTurnId"], "t2");
    assert_eq!(fork["deferGoalContinuation"], true);
    assert_eq!(r.sent("thread/unsubscribe"), [json!({ "threadId": "old" })]);
    r.stop().await;
}

/// keeps the original legacy thread when a fork ignored the cut
#[rt::test]
async fn keeps_the_original_legacy_thread_when_a_fork_ignored_the_cut() {
    let r = rig(MockConfig {
        thread_id: Some("old".to_owned()),
        history_mode: Some(MockHistoryMode::Legacy),
        history_turn_ids: Some(ids(&["t2", "t1"])),
        fork_thread_id: Some("uncut".to_owned()),
        ..Default::default()
    });
    r.start().await;
    assert_matches_re!(r.session.rollback_thread(target("t2", &["t2"], &["t1"])).await.unwrap_err().message(), "did not preserve");
    assert_eq!(r.session.summary().resume_cursor, Some(json!({ "threadId": "old" })));
    r.barrier().await;
    assert_eq!(r.sent("thread/unsubscribe"), [json!({ "threadId": "uncut" })]);
    r.stop().await;
}

/// never calls the dead thread/rollback; it lists turns then reverts
#[rt::test]
async fn never_calls_the_dead_thread_rollback_it_lists_turns_then_reverts() {
    let r = rig(history(&["turn-newest", "turn-older", "turn-oldest"]));
    r.start().await;
    r.session.rollback_thread(target("turn-newest", &["turn-newest"], &["turn-oldest", "turn-older"])).await.unwrap();

    assert_eq!(r.sent("thread/rollback").len(), 0, "that endpoint is dead");
    assert!(!r.sent("thread/turns/list").is_empty());
    assert_eq!(r.sent("thread/revert")[0]["beforeTurnId"], "turn-newest");
    // History is still available to an explicit reader.
    let snapshot = r.session.read_thread().await.unwrap();
    assert_eq!(snapshot.thread_id, "thread-1");
    assert_eq!(snapshot.turns.len(), 3);
    assert_eq!(snapshot.turns[0].id, "turn-oldest", "the snapshot reads oldest-first");
    r.stop().await;
}

/// reverts before the turn the host NAMED, even where a count would point elsewhere
#[rt::test]
async fn reverts_before_the_turn_the_host_named_even_where_a_count_would_point_elsewhere() {
    // Compaction runs as a whole extra turn (fixtures README observation 8): the provider's list holds a turn the host's fold did not count, so the
    // 2nd-newest turn is not the one the user rewound to.
    let r = rig(history(&["turn-3", "turn-compact", "turn-2", "turn-1"]));
    r.start().await;
    r.session.rollback_thread(target("turn-2", &["turn-2", "turn-3"], &["turn-1"])).await.unwrap();

    let reverts = r.sent("thread/revert");
    assert_eq!(reverts.len(), 1);
    assert_eq!(reverts[0]["beforeTurnId"], "turn-2", "the id wins; a count of 2 would have reverted before turn-compact");
    // Nothing after the acknowledgement can turn a committed revert into a failure.
    let received = r.received();
    let last_list = received.iter().rposition(|frame| frame.method.as_deref() == Some("thread/turns/list"));
    assert!(last_list < first_of(&received, "thread/revert"));
    r.stop().await;
}

/// refuses a turn the thread no longer holds, and reverts nothing
#[rt::test]
async fn refuses_a_turn_the_thread_no_longer_holds_and_reverts_nothing() {
    let r = rig(history(&["turn-2", "turn-1"]));
    r.start().await;
    let refused = r.session.rollback_thread(target("turn-gone", &["turn-gone"], &["turn-1", "turn-2"])).await.unwrap_err();
    assert_matches_re!(refused.message(), "codex: the turn to rewind to is no longer in this thread");
    assert_eq!(r.sent("thread/revert").len(), 0, "an unresolvable id is a refusal, never a count-based guess");
    r.stop().await;
}

/// pages back only as far as the named turn, and reads ids without items
#[rt::test]
async fn pages_back_only_as_far_as_the_named_turn_and_reads_ids_without_items() {
    let r = rig(MockConfig { turns_page_size: Some(2), ..history(&["t7", "t6", "t5", "t4", "t3", "t2", "t1"]) });
    r.start().await;
    r.session.rollback_thread(target("t3", &["t3", "t4", "t5", "t6", "t7"], &["t1", "t2"])).await.unwrap();

    let frames = r.received();
    let revert_at = first_of(&frames, "thread/revert").expect("the revert was sent");
    let before = frames[revert_at].params.as_ref().unwrap();
    assert_eq!(before["beforeTurnId"], "t3", "found on the third page, well past a count-sized first page");
    let lookup = sent_frames(&frames[..revert_at], "thread/turns/list");
    let cursors: Vec<Value> = lookup.iter().map(|params| params["cursor"].clone()).collect();
    assert_eq!(cursors, [Value::Null, json!("2"), json!("4")], "each page resumes from the last one's cursor, and the fourth is never read");
    assert!(lookup.iter().all(|params| params.get("itemsView").is_none()), "the lookup takes the server's default summary view");
    r.stop().await;
}

// codex session — stderr is home-path redacted

/// collapses the account home and HOME to ~ before the line leaves the host
#[rt::test]
async fn collapses_the_account_home_and_home_to_a_tilde_before_the_line_leaves_the_host() {
    // The excerpt is "redacted before it leaves the host, home paths collapsed to `~`". The redaction only collapses the dirs it is HANDED, so this is
    // a call-site test: its own tests cannot catch a `StderrCapture` built with no options.
    let account_home = "/var/lib/orquester/daemon/agent-accounts/codex/acc-secret/home";
    let stderr = Some(format!("ERROR codex: cannot read {account_home}/auth.json (HOME=/var/lib/orquester)\n"));
    let r = rig_with(MockConfig { stderr, ..MockConfig::turns([text("a")]) }, |options| {
        options.thread_id = "thread-redact".to_owned();
        options.codex_home = Some(account_home.to_owned());
        options.env.insert("HOME".to_owned(), "/var/lib/orquester".to_owned());
    });
    r.start().await;

    let is_row = |event: &RuntimeEvent| {
        matches!(event.event_type(), T::RuntimeError | T::RuntimeWarning)
            && payload(event)["message"].as_str().is_some_and(|message| message.contains("cannot read"))
    };
    let surfaced = r.wait(is_row, "the stderr row (not the unrelated CODEX_HOME warning)").await;
    let message = payload(&surfaced)["message"].as_str().unwrap().to_owned();
    assert!(!message.contains("/var/lib/orquester"), "absolute host path leaked: {message}");
    assert!(!message.contains("acc-secret"), "the account id leaked with the path");
    assert_matches_re!(message, "~");
    r.stop().await;
}

// codex session — raw frame logging

/// logs sent and received frames under their owning thread
#[rt::test]
async fn logs_sent_and_received_frames_under_their_owning_thread() {
    let r = rig_with(MockConfig::turns([text("a")]), |options| options.thread_id = "thread-raw".to_owned());
    r.start().await;
    r.send("x").await;
    r.wait_type(T::TurnCompleted).await;

    let frames = r.raw_frames.borrow().clone();
    for direction in ["recv", "send"] {
        assert!(frames.iter().any(|raw| raw.frame["direction"] == direction), "{direction}");
    }
    assert!(frames.iter().all(|raw| raw.frame["direction"] == "recv" || raw.frame["direction"] == "send"));
    assert!(frames.iter().all(|raw| raw.thread_id == "thread-raw"));
    r.stop().await;
}

// Goals

/// The mock's default stored goal, normalised: what the fold would hold.
fn known_goal(status: AgentGoalStatus) -> AgentGoal {
    AgentGoal {
        tokens_used: Some(0.0),
        token_budget: Some(None),
        elapsed_ms: Some(0.0),
        set_at: Some("2026-09-21T00:20:00.000Z".to_owned()),
        ..AgentGoal::new("Make the build green", status)
    }
}

/// The same goal as the mock's goal store holds it.
fn stored_goal(status: &str) -> Option<MockGoal> {
    Some(MockGoal { objective: "Make the build green".to_owned(), status: status.to_owned(), ..Default::default() })
}
/// A silent server whose goal store holds the active goal.
fn with_goal() -> MockConfig {
    MockConfig { goal: stored_goal("active"), ..silent() }
}

/// Resumed onto a thread whose fold already holds the goal with this status.
fn resumed_with(status: AgentGoalStatus) -> impl FnOnce(&mut CodexSessionOptions) {
    move |options| {
        options.resume_cursor = Some(json!({ "threadId": "prior-thread" }));
        options.known_goal = Some(known_goal(status));
    }
}
/// [`resumed_with`] the active goal.
fn resumed_with_goal() -> impl FnOnce(&mut CodexSessionOptions) {
    resumed_with(AgentGoalStatus::Active)
}

fn cleared() -> Value {
    json!({ "goal": null, "change": "cleared", "previous": to_value(&known_goal(AgentGoalStatus::Active)) })
}

fn set(objective: &str) -> HostGoalCommand {
    HostGoalCommand::Set { objective: objective.to_owned() }
}
fn edit(objective: &str) -> HostGoalCommand {
    HostGoalCommand::Edit { objective: objective.to_owned() }
}
fn said(summary: &str) -> GoalCommandResult {
    GoalCommandResult { summary: summary.to_owned(), not_paused: false }
}

fn is_pause(frame: &MockReceived) -> bool {
    frame.method.as_deref() == Some("thread/goal/set") && frame.params.as_ref().is_some_and(|params| params["status"] == "paused")
}

fn goal_get() -> Value {
    json!({ "method": "thread/goal/get", "params": { "threadId": "thread-mock-1" } })
}
fn goal_set(params: Value) -> Value {
    let mut request = json!({ "method": "thread/goal/set", "params": { "threadId": "thread-mock-1" } });
    let Value::Object(params) = params else { panic!("not params: {params}") };
    request["params"].as_object_mut().unwrap().extend(params);
    request
}

fn goals_disabled() -> Option<MockRpcError> {
    Some(MockRpcError::new(-32600, "goals feature is disabled"))
}

// codex session — /goal is mapped onto thread/goal/*

/// status with no goal says so, and asks only thread/goal/get
#[rt::test]
async fn status_with_no_goal_says_so_and_asks_only_thread_goal_get() {
    let r = rig(silent());
    r.start().await;
    assert_eq!(r.goal(HostGoalCommand::Status).await, said("No goal is set."));
    assert_eq!(r.goal_requests(), [goal_get()]);
    r.stop().await;
}

/// set with no goal: get, then set it active — and the reply and its notification are ONE `set` row
#[rt::test]
async fn set_with_no_goal_gets_then_sets_it_active_and_the_reply_and_its_notification_are_one_row() {
    let r = rig(silent());
    r.start().await;
    assert_eq!(r.goal(set("Make the build green")).await, said(""), "the provider's own update tells the story");
    assert_eq!(r.goal_requests(), [goal_get(), goal_set(json!({ "objective": "Make the build green", "status": "active" }))]);
    let row = r.wait_for_goal_row("set").await;
    assert_eq!(
        payload(&row)["goal"],
        json!({
            "objective": "Make the build green", "status": "active", "tokensUsed": 0, "tokenBudget": null, "elapsedMs": 0,
            "setAt": "2026-09-21T00:20:01.000Z"
        })
    );
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["set"]);
    r.stop().await;
}

/// set over an existing goal clears it first — get, clear, set — and the rows say so
#[rt::test]
async fn set_over_an_existing_goal_clears_it_first_and_the_rows_say_so() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    r.goal(set("Ship the release")).await;
    assert_eq!(r.goal_methods(), ["thread/goal/get", "thread/goal/clear", "thread/goal/set"]);
    r.wait_for_goal_row("set").await;
    r.barrier().await;
    let rows: Vec<Value> = r.goal_rows().iter().map(|row| {
        let objective = if row["goal"]["objective"].is_null() { &row["previous"]["objective"] } else { &row["goal"]["objective"] };
        json!([row["change"], objective])
    }).collect();
    assert_eq!(rows, [json!(["cleared", "Make the build green"]), json!(["set", "Ship the release"])]);
    r.stop().await;
}

/// edit changes the objective in place — `replaced`, status kept
#[rt::test]
async fn edit_changes_the_objective_in_place_replaced_status_kept() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    assert_eq!(r.goal(edit("Make the build green, fast")).await, said(""));
    assert_eq!(r.goal_requests(), [goal_get(), goal_set(json!({ "objective": "Make the build green, fast" }))]);
    let row = r.wait_for_goal_row("replaced").await;
    assert_eq!(payload(&row)["goal"]["status"], "active");
    r.stop().await;
}

/// edit with no goal says so and changes nothing — never a set
#[rt::test]
async fn edit_with_no_goal_says_so_and_changes_nothing() {
    // A bare `set {objective}` would CREATE an active goal here, which is not what "edit" asked for.
    let r = rig(silent());
    r.start().await;
    assert_eq!(r.goal(edit("Ship it")).await, said("No goal is set. Use /goal <objective> to set one."));
    assert_eq!(r.goal_methods(), ["thread/goal/get"]);
    r.barrier().await;
    assert!(r.goal_rows().is_empty());
    r.stop().await;
}

/// pause and resume set the status and nothing else — resume reads the goal first
#[rt::test]
async fn pause_and_resume_set_the_status_and_nothing_else_and_resume_reads_the_goal_first() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    assert_eq!(r.goal(HostGoalCommand::Pause).await, said(""));
    r.wait_for_goal_row("paused").await;
    assert_eq!(r.goal(HostGoalCommand::Resume).await, said(""));
    r.wait_for_goal_row("resumed").await;
    assert_eq!(r.goal_requests(), [goal_set(json!({ "status": "paused" })), goal_get(), goal_set(json!({ "status": "active" }))]);
    r.stop().await;
}

/// resume with no goal answers `No goal is set.` and sends no set
#[rt::test]
async fn resume_with_no_goal_answers_no_goal_is_set_and_sends_no_set() {
    let r = rig(silent());
    r.start().await;
    assert_eq!(r.goal(HostGoalCommand::Resume).await, said("No goal is set."));
    assert_eq!(r.goal_methods(), ["thread/goal/get"]);
    r.stop().await;
}

/// resume on a goal that reached its budget says so and sends nothing
#[rt::test]
async fn resume_on_a_goal_that_reached_its_budget_says_so_and_sends_nothing() {
    // Codex would keep a budget-limited goal budget-limited, silently.
    let r = rig_with(MockConfig { goal: stored_goal("budgetLimited"), ..silent() }, resumed_with(AgentGoalStatus::BudgetLimited));
    r.start().await;
    let summary = "This goal reached its token budget and can't be resumed. Set a new goal or clear it.";
    assert_eq!(r.goal(HostGoalCommand::Resume).await, said(summary));
    assert_eq!(r.goal_methods(), ["thread/goal/get"]);
    r.stop().await;
}

/// clear clears — and a second clear finds nothing and says so
#[rt::test]
async fn clear_clears_and_a_second_clear_finds_nothing_and_says_so() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    assert_eq!(r.goal(HostGoalCommand::Clear).await, said(""));
    let row = r.wait_for_goal_row("cleared").await;
    assert_eq!(payload(&row), cleared());
    assert_eq!(r.goal(HostGoalCommand::Clear).await, said("No goal is set."));
    assert_eq!(r.goal_methods(), ["thread/goal/clear", "thread/goal/clear"]);
    r.barrier().await;
    assert_eq!(r.goal_rows().len(), 1, "nothing to clear is no row");
    r.stop().await;
}

/// a provider error rejects with the provider's own message
#[rt::test]
async fn a_provider_error_rejects_with_the_provider_s_own_message() {
    let r = rig(MockConfig { goal_error: goals_disabled(), ..silent() });
    r.start().await;
    let refused = r.session.goal_command(HostGoalCommand::Pause, GoalCommandOptions::default()).await.unwrap_err();
    assert_eq!(refused.message(), "goals feature is disabled");
    r.stop().await;
}

/// a get a notification overtook is discarded
#[rt::test]
async fn a_get_a_notification_overtook_is_discarded() {
    // #8615: re-emitting a stale `get` put an older goal back over a newer one.
    let r = rig_with(MockConfig { goal_moves_during_get: Some("paused".to_owned()), ..with_goal() }, resumed_with_goal());
    r.start().await;
    assert_matches_re!(r.goal(HostGoalCommand::Status).await.summary, "^Goal paused: ");
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["paused"], "the stale reply re-emitted nothing");
    r.stop().await;
}

// codex session — Stop pauses an active goal first

/// still interrupts when the pause fails, and logs why
#[rt::test]
async fn still_interrupts_when_the_pause_fails_and_logs_why() {
    let r = rig_with(MockConfig { goal_error: goals_disabled(), ..with_goal() }, resumed_with_goal());
    r.start().await;
    let turn = r.send("go").await;
    r.wait_type(T::TurnStarted).await;

    r.interrupt_pausing(Some(&turn.turn_id)).await;

    let received = r.received();
    assert!(received.iter().any(is_pause), "the pause was tried");
    assert_eq!(sent_frames(&received, "turn/interrupt").len(), 1, "never blocked by the pause");
    r.wait_type(T::TurnCompleted).await;
    let logged = r.logs.borrow().iter().any(|log| log.level == "warn" && rt::re!("pause", "i").test(&log.message));
    assert!(logged, "the failure is logged");
    r.stop().await;
}

/// still interrupts when the pause times out — and the child lives
#[rt::test]
async fn still_interrupts_when_the_pause_times_out_and_the_child_lives() {
    let r = rig_with(MockConfig { hang_goal_set: Some(true), ..with_goal() }, resumed_with_goal());
    r.start().await;
    r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    mock_timers();
    let interrupted = r.session.interrupt_turn(None, CodexInterruptOptions { pause_goal: true });
    r.wait_for_sent("thread/goal/set").await;
    tick(1_500).await;
    interrupted.await.unwrap();

    let received = r.received();
    let pause = received.iter().position(is_pause).unwrap();
    assert!(pause < first_of(&received, "turn/interrupt").unwrap());
    r.wait_type(T::TurnCompleted).await;
    assert!(r.session.is_live(), "a slow pause never kills the child");
    r.stop().await;
}

/// asks nothing when the goal is not active
#[rt::test]
async fn asks_nothing_when_the_goal_is_not_active() {
    let r = rig_with(MockConfig { goal: stored_goal("paused"), ..silent() }, resumed_with(AgentGoalStatus::Paused));
    r.start().await;
    let turn = r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    r.interrupt_pausing(Some(&turn.turn_id)).await;
    assert_eq!(r.sent("thread/goal/set").len(), 0);
    assert_eq!(r.sent("turn/interrupt").len(), 1);
    r.stop().await;
}

/// a session-scoped Stop with no turn running pauses the goal too
#[rt::test]
async fn a_session_scoped_stop_with_no_turn_running_pauses_the_goal_too() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    r.interrupt_pausing(None).await;
    assert_eq!(r.sent("thread/goal/set"), [json!({ "threadId": "thread-mock-1", "status": "paused" })]);
    r.stop().await;
}

/// a STALE Stop pauses nothing
#[rt::test]
async fn a_stale_stop_pauses_nothing() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    r.interrupt_pausing(Some("some-other-turn")).await;
    assert_eq!(r.sent("thread/goal/set").len(), 0);
    assert_eq!(r.sent("turn/interrupt").len(), 0);
    r.stop().await;
}

/// stopping the SESSION never pauses — a drain-restart must let Codex continue the goal
#[rt::test]
async fn stopping_the_session_never_pauses() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    r.stop().await;
    assert_eq!(r.sent("thread/goal/set").len(), 0);
    assert_eq!(r.sent("turn/interrupt").len(), 1, "the turn itself still stops");
}

// codex session — the adapter's own watchdog stands down for an active goal

/// with no goal it fires as it always did, and pauses nothing
#[rt::test]
async fn with_no_goal_it_fires_as_it_always_did_and_pauses_nothing() {
    let r = rig(silent());
    r.start().await;
    mock_timers();
    r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    tick(10 * 60_000).await;
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.sent("turn/interrupt").len(), 1, "the watchdog fired");
    assert_eq!(r.sent("thread/goal/set").len(), 0);
    r.stop().await;
}

/// an active goal stands it down, and pausing the goal mid-turn hands the turn back
#[rt::test]
async fn an_active_goal_stands_it_down_and_pausing_the_goal_mid_turn_hands_the_turn_back() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    mock_timers();
    r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    tick(8 * 10 * 60_000).await;
    r.barrier().await;
    assert_eq!(r.sent("turn/interrupt").len(), 0, "eight windows, no interrupt");

    r.goal(HostGoalCommand::Pause).await;
    r.barrier().await;
    tick(10 * 60_000).await;
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.sent("turn/interrupt").len(), 1, "back on its normal window");
    let only_the_user_s = [json!({ "threadId": "thread-mock-1", "status": "paused" })];
    assert_eq!(r.sent("thread/goal/set"), only_the_user_s, "the adapter's watchdog pauses nothing");
    r.stop().await;
}

/// an open tool does not bring it back either
#[rt::test]
async fn an_open_tool_does_not_bring_it_back_either() {
    let r = rig_with(MockConfig { goal: stored_goal("active"), ..MockConfig::turns([MockTurnScript::OpenTool]) }, resumed_with_goal());
    r.start().await;
    mock_timers();
    r.send("go").await;
    r.wait_type(T::ItemStarted).await;
    tick(8 * 30 * 60_000).await;
    r.barrier().await;
    assert_eq!(r.sent("turn/interrupt").len(), 0, "eight tool windows, no interrupt");

    r.goal(HostGoalCommand::Pause).await;
    r.barrier().await;
    tick(30 * 60_000).await;
    r.wait_type(T::TurnCompleted).await;
    assert_eq!(r.sent("turn/interrupt").len(), 1, "the tool window is back");
    r.stop().await;
}

// codex session — the resume snapshot against the fold's goal

/// the goal the fold already has is no news, and nothing is asked on session start
#[rt::test]
async fn the_goal_the_fold_already_has_is_no_news_and_nothing_is_asked_on_session_start() {
    let r = rig_with(with_goal(), resumed_with_goal());
    r.start().await;
    r.barrier().await;
    assert!(r.goal_rows().is_empty());
    assert!(r.goal_requests().is_empty(), "no goal request runs on session start");
    r.stop().await;
}

/// none, on an account switch, re-creates the goal — paused unless it was active, with its budget — as `restored`
#[rt::test]
async fn none_on_an_account_switch_re_creates_the_goal_as_restored() {
    let r = rig_with(silent(), |options| {
        options.resume_cursor = Some(json!({ "threadId": "prior-thread" }));
        options.known_goal =
            Some(AgentGoal { token_budget: Some(Some(50_000.0)), tokens_used: Some(7_000.0), ..known_goal(AgentGoalStatus::Blocked) });
        options.carry_goal = true;
    });
    r.start().await;
    let row = r.wait_for_goal_row("restored").await;
    let carried = json!({ "objective": "Make the build green", "status": "paused", "tokenBudget": 50_000 });
    assert_eq!(r.goal_requests(), [goal_set(carried)]);
    assert_eq!(
        payload(&row)["goal"],
        json!({
            "objective": "Make the build green", "status": "paused", "tokensUsed": 0, "tokenBudget": 50_000, "elapsedMs": 0,
            "setAt": "2026-09-21T00:20:01.000Z"
        })
    );
    let received = r.received();
    assert!(first_of(&received, "thread/resume").unwrap() < first_of(&received, "thread/goal/set").unwrap(), "re-created on the resumed thread");
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["restored"], "never reported cleared, and the reply and its notification are one row");
    r.stop().await;
}

/// a carry that fails reports the goal cleared, and says why
#[rt::test]
async fn a_carry_that_fails_reports_the_goal_cleared_and_says_why() {
    let r = rig_with(MockConfig { goal_error: goals_disabled(), ..silent() }, |options| {
        resumed_with_goal()(options);
        options.carry_goal = true;
    });
    r.start().await;
    let row = r.wait_for_goal_row("cleared").await;
    assert_eq!(payload(&row), cleared());
    let is_why = |event: &RuntimeEvent| {
        event.event_type() == T::RuntimeWarning && json::stringify(&payload(event)).contains("goals feature is disabled")
    };
    let warning = r.wait(is_why, "the carry's warning").await;
    assert_matches_re!(payload(&warning)["message"].as_str().unwrap(), "goal", "i");
    r.stop().await;
}

/// with no snapshot, the first turn closes the window: a later update is an ordinary one
#[rt::test]
async fn with_no_snapshot_the_first_turn_closes_the_window_and_a_later_update_is_an_ordinary_one() {
    let mock = MockConfig {
        goal: stored_goal("active"),
        no_resume_goal_snapshot: Some(true),
        goal_moves_during_get: Some("paused".to_owned()),
        ..MockConfig::turns([text("a")])
    };
    let r = rig_with(mock, resumed_with_goal());
    r.start().await;
    r.send("go").await;
    r.wait_type(T::TurnCompleted).await;
    // The mock moves the goal and announces it BEFORE the reply: a notification only, so nothing but the window decides what it is.
    r.goal(HostGoalCommand::Status).await;
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["paused"], "`restored` would mean the window outlived the turn");
    r.stop().await;
}

// codex adapter — the goal surface

/// goalCommand needs a live session, exactly as sendTurn does
#[rt::test]
async fn goal_command_needs_a_live_session_exactly_as_send_turn_does() {
    let adapter = create_codex_adapter(create_fake_context(|_| {}).context).await.unwrap();
    let refused = adapter.goal_command("thread-nobody", HostGoalCommand::Status, GoalCommandOptions::default()).await.unwrap_err();
    assert_matches_re!(refused.message(), "no live session");
    adapter.stop_all().await.unwrap();
}

/// hands the fold's goal and the carry to the session, and Stop pauses before interrupting
#[rt::test]
async fn hands_the_fold_s_goal_and_the_carry_to_the_session_and_stop_pauses_before_interrupting() {
    let server = ServerDir(write_mock_codex_server(silent()).unwrap());
    let bin = server.0.bin.clone();
    let context = create_fake_context(move |context| {
        context.resolve_bin = Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(Some(bin)) })
        });
    })
    .context;
    let adapter = create_codex_adapter(context).await.unwrap();
    let events = EventCollector::new(adapter.events(), None);
    // Probe this cwd up front, so `start_session` finds it cached and forks no background probe for the teardown to orphan.
    adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd()), ..Default::default() }).await.unwrap();

    let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: String::new() };
    let start = StartSessionInput {
        resume_cursor: Some(json!({ "threadId": "prior-thread" })),
        known_goal: Some(Some(known_goal(AgentGoalStatus::Active))),
        carry_goal: Some(true),
        ..StartSessionInput::new("thread-1", cwd(), home, model("gpt-5.5"), RuntimeMode::ApprovalRequired)
    };
    adapter.start_session(start).await.unwrap();
    // The resumed thread has no goal on this home, so it is re-created, which only happens when both fields reached the session.
    let restored = |event: &RuntimeEvent| event.event_type() == T::ThreadGoalUpdated && payload(event)["change"] == "restored";
    events.wait_for(restored, "the carried goal").await.unwrap();

    let turn = SendTurnInput {
        thread_id: "thread-1".to_owned(),
        input: "go".to_owned(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    };
    let turn = adapter.send_turn(turn).await.unwrap();
    events.wait_for_type(T::TurnStarted).await.unwrap();
    adapter.interrupt_turn("thread-1", Some(&turn.turn_id)).await.unwrap();

    let received = server.0.received().unwrap();
    let pause = received.iter().position(is_pause).expect("the adapter's Stop paused the goal");
    assert!(pause < first_of(&received, "turn/interrupt").unwrap());

    // `GoalCommandOptions`: the adapter hands the model through.
    let options = GoalCommandOptions { model_selection: Some(model("gpt-5.6-luna")), ..Default::default() };
    adapter.goal_command("thread-1", HostGoalCommand::Status, options).await.unwrap();
    let updates = sent_frames(&server.0.received().unwrap(), "thread/settings/update");
    assert_eq!(updates, [json!({ "threadId": "thread-mock-1", "model": "gpt-5.6-luna" })]);
    adapter.stop_all().await.unwrap();
}

// codex session — a /goal right after an account switch waits for the carry

/// Switched with a paused goal to carry.
fn switched(options: &mut CodexSessionOptions) {
    resumed_with(AgentGoalStatus::Paused)(options);
    options.carry_goal = true;
}

/// /goal resume issued right after the switch succeeds once the carry lands
#[rt::test]
async fn goal_resume_issued_right_after_the_switch_succeeds_once_the_carry_lands() {
    let r = rig_with(MockConfig { no_resume_goal_snapshot: Some(true), ..silent() }, switched);
    r.start().await;
    // The settle bound cannot fire: a paused clock does not jump ahead while a blocking task runs.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holding = tokio::task::spawn_blocking(move || held.recv());
    tokio::time::pause();
    // The snapshot has not come yet: the command waits for it and the carry.
    let command = r.session.goal_command(HostGoalCommand::Resume, GoalCommandOptions::default());
    r.notify("thread/goal/cleared", json!({ "threadId": "thread-mock-1", "turnId": null })).await;
    assert_eq!(command.await.unwrap(), said(""));
    r.wait_for_goal_row("resumed").await;
    tokio::time::resume();
    drop(release);
    assert!(holding.await.unwrap().is_err(), "held until released");
    let carried = goal_set(json!({ "objective": "Make the build green", "status": "paused", "tokenBudget": null }));
    // `resume` reads the goal first: the carried one, by now.
    assert_eq!(r.goal_requests(), [carried, goal_get(), goal_set(json!({ "status": "active" }))]);
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["restored", "resumed"]);
    r.stop().await;
}

/// a reply read before the snapshot is stale: no `cleared`, and the carry still happens
#[rt::test]
async fn a_reply_read_before_the_snapshot_is_stale_and_the_carry_still_happens() {
    let r = rig_with(MockConfig { no_resume_goal_snapshot: Some(true), ..silent() }, switched);
    r.start().await;
    mock_timers();
    let command = r.session.goal_command(HostGoalCommand::Status, GoalCommandOptions::default());
    r.barrier().await;
    tick(2_000).await;
    // Answered from the fold's goal, not a home still settling.
    assert_matches_re!(command.await.unwrap().summary, "^Goal paused: ");
    r.notify("thread/goal/cleared", json!({ "threadId": "thread-mock-1", "turnId": null })).await;
    r.wait_for_goal_row("restored").await;
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["restored"], "never cleared");
    assert_eq!(r.goal_methods(), ["thread/goal/get", "thread/goal/set"]);
    r.stop().await;
}

// codex session — replies are read only where no notification follows

/// a stale update trailing the pause's reply makes no `resumed` flicker
#[rt::test]
async fn a_stale_update_trailing_the_pause_s_reply_makes_no_resumed_flicker() {
    // Notifications can trail replies: a progress flush queued before the pause goes out after its reply, still saying `active`.
    let r = rig_with(MockConfig { stale_goal_update_after_set: Some(true), ..with_goal() }, resumed_with_goal());
    r.start().await;
    let turn = r.send("go").await;
    r.wait_type(T::TurnStarted).await;
    r.interrupt_pausing(Some(&turn.turn_id)).await;
    // The resume's snapshot, then the trailing pair (the stale `active` and the set's own `paused`), all read before anything is asserted.
    r.wait_for_wire(|| r.read_goal_updates() >= 3).await;
    r.barrier().await;
    assert_eq!(r.goal_changes(), ["paused"]);
    r.stop().await;
}

// codex session — the host's conditional resume of a held goal

fn only_if_paused() -> GoalCommandOptions {
    GoalCommandOptions { only_if_paused: true, ..Default::default() }
}

/// resumes a goal Codex holds paused; any other is left alone — only the get, and no text
#[rt::test]
async fn resumes_a_goal_codex_holds_paused_and_any_other_is_left_alone() {
    let paused = rig_with(MockConfig { goal: stored_goal("paused"), ..silent() }, resumed_with(AgentGoalStatus::Paused));
    paused.start().await;
    assert_eq!(paused.goal_with(HostGoalCommand::Resume, only_if_paused()).await, said(""));
    paused.wait_for_goal_row("resumed").await;
    assert_eq!(paused.goal_methods(), ["thread/goal/get", "thread/goal/set"]);
    paused.stop().await;

    // Going already, at its budget (which no resume moves), met, or gone: a user's `/goal resume` would answer or re-activate some of these; the host's
    // own resume leaves every one as it is, and says nothing.
    let others = [
        Some(("active", AgentGoalStatus::Active)),
        Some(("budgetLimited", AgentGoalStatus::BudgetLimited)),
        Some(("complete", AgentGoalStatus::Complete)),
        None,
    ];
    for other in others {
        let goal = other.and_then(|(stored, _)| stored_goal(stored));
        let r = rig_with(MockConfig { goal, ..silent() }, |options| {
            if let Some((_, known)) = other {
                resumed_with(known)(options);
            }
        });
        r.start().await;
        let left_alone = GoalCommandResult { summary: String::new(), not_paused: true };
        assert_eq!(r.goal_with(HostGoalCommand::Resume, only_if_paused()).await, left_alone, "{other:?}");
        assert_eq!(r.goal_methods(), ["thread/goal/get"], "{other:?}: never a set");
        r.stop().await;
    }
}

/// decides on Codex's reply, not on a stale update the get let through first: a held goal is still resumed
#[rt::test]
async fn decides_on_codex_s_reply_not_on_a_stale_update_the_get_let_through_first() {
    // The hold's pause is answered, its notifications still queued behind a progress flush that says `active`. The release's `get` meets that flush first
    // (the tracker reads `active`) while the reply carries `paused`.
    let r = rig_with(MockConfig { set_updates_straddle_next_get: Some(true), ..with_goal() }, resumed_with_goal());
    r.start().await;
    assert_eq!(r.goal(HostGoalCommand::Pause).await, said(""));
    assert_eq!(r.goal_with(HostGoalCommand::Resume, only_if_paused()).await, said(""));
    let sent: Vec<Value> = r.goal_requests().iter().map(|request| json!([request["method"], request["params"]["status"]])).collect();
    assert_eq!(sent, [json!(["thread/goal/set", "paused"]), json!(["thread/goal/get", null]), json!(["thread/goal/set", "active"])]);
    r.stop().await;
}

// codex session — one deadline per /goal command

/// a slow goal store fails the whole command at ONE deadline, and starts nothing after it
#[rt::test]
async fn a_slow_goal_store_fails_the_whole_command_at_one_deadline_and_starts_nothing_after_it() {
    let r = rig_with(MockConfig { goal_reply_delay_ms: Some(150), ..with_goal() }, resumed_with_goal());
    r.start().await;
    mock_timers();
    let outcome = r.session.goal_command(set("Ship the release"), GoalCommandOptions::default());
    r.wait_for_sent("thread/goal/get").await;
    tick(7_000).await;
    r.wait_for_sent("thread/goal/clear").await;
    tick(3_000).await;
    r.wait_for_wire(|| outcome.is_settled() || r.logged_send(|frame| frame["method"] == "thread/goal/set")).await;
    assert!(outcome.is_settled(), "the command expires before a later goal request can start");
    assert_matches_re!(outcome.await.unwrap_err().message(), r"\/goal set timed out after 10000ms");
    r.barrier().await;
    assert_eq!(r.sent("thread/goal/set").len(), 0, "no set starts after the deadline");
    assert!(r.session.is_live());
    r.stop().await;
}

// codex session — a model picked with /goal reaches the goal's turns

fn with_luna() -> GoalCommandOptions {
    let luna: ModelSelection = json::from_value(json!({ "model": "gpt-5.6-luna", "options": [{ "id": "effort", "value": "high" }] })).unwrap();
    GoalCommandOptions { model_selection: Some(luna), ..Default::default() }
}

/// thread/settings/update goes out BEFORE the goal request, and the session keeps the new model
#[rt::test]
async fn thread_settings_update_goes_out_before_the_goal_request_and_the_session_keeps_the_new_model() {
    // Codex starts the goal's turns itself, on the thread's own settings: the next turn the user sends would be too late.
    let r = rig(silent());
    r.start().await;
    r.goal_with(set("Make the build green"), with_luna()).await;
    let methods = r.received().into_iter().filter_map(|frame| frame.method);
    let sent: Vec<String> = methods.filter(|method| method == "thread/settings/update" || method.starts_with("thread/goal/")).collect();
    assert_eq!(sent, ["thread/settings/update", "thread/goal/get", "thread/goal/set"]);
    assert_eq!(r.sent("thread/settings/update"), [json!({ "threadId": "thread-mock-1", "model": "gpt-5.6-luna", "effort": "high" })]);
    assert_eq!(r.session.summary().model.as_deref(), Some("gpt-5.6-luna"));
    r.notify("turn/started", json!({ "threadId": "thread-mock-1", "turn": turn_of("goal-turn-1", "inProgress") })).await;
    let started = r.wait_type(T::TurnStarted).await;
    assert_eq!(payload(&started), json!({ "model": "gpt-5.6-luna", "effort": "high" }));
    r.stop().await;
}

/// the model the session already runs sends nothing
#[rt::test]
async fn the_model_the_session_already_runs_sends_nothing() {
    let r = rig(silent());
    r.start().await;
    r.goal_with(HostGoalCommand::Status, GoalCommandOptions { model_selection: Some(model("gpt-5.5")), ..Default::default() }).await;
    assert_eq!(r.sent("thread/settings/update").len(), 0);
    r.stop().await;
}

/// a refused settings update is logged and the goal command still runs
#[rt::test]
async fn a_refused_settings_update_is_logged_and_the_goal_command_still_runs() {
    let r = rig(MockConfig { settings_error: Some(MockRpcError::new(-32600, "unknown model gpt-5.6-luna")), ..silent() });
    r.start().await;
    assert_eq!(r.goal_with(set("Make the build green"), with_luna()).await, said(""));
    assert_eq!(r.sent("thread/goal/set").len(), 1, "the goal was still set");
    assert_eq!(r.session.summary().model.as_deref(), Some("gpt-5.5"), "the session keeps the model it has");
    let logged = r.logs.borrow().iter().any(|log| log.level == "warn" && rt::re!("model", "i").test(&log.message));
    assert!(logged, "the failure is logged");
    r.stop().await;
}

// codex session — a pause never waits for the goal to settle

/// answers at once while a resume snapshot is still outstanding
#[rt::test]
async fn answers_at_once_while_a_resume_snapshot_is_still_outstanding() {
    // Pausing is idempotent, and a Stop's pause must not stall past the host's own 1.5 s bound behind a snapshot that may never come.
    let r = rig_with(MockConfig { no_resume_goal_snapshot: Some(true), ..with_goal() }, resumed_with_goal());
    r.start().await;
    let paused = r.session.goal_command(HostGoalCommand::Pause, GoalCommandOptions::default());
    // "At once": the set leaves within the call's own microtasks, before any timer or I/O.
    rt::promise::after_microtasks(8).await;
    assert!(r.logged_send(|frame| frame["method"] == "thread/goal/set"), "pause bypasses the pending snapshot");
    // Only now is the barrier written AFTER the set.
    r.barrier().await;
    assert_eq!(r.sent("thread/goal/set").len(), 1, "the mock has the pause");
    assert_eq!(paused.await.unwrap(), said(""));
    assert_eq!(r.sent("thread/goal/set"), [json!({ "threadId": "thread-mock-1", "status": "paused" })]);
    r.stop().await;
}

// codex session — a "no goal" answer reconciles a drifted fold

/// {pause, resume, edit, clear} with no goal on the provider clears the goal the fold still shows
#[rt::test]
async fn a_no_goal_answer_clears_the_goal_the_fold_still_shows() {
    let cases = [
        (HostGoalCommand::Pause, "No goal is set."),
        (HostGoalCommand::Resume, "No goal is set."),
        (edit("Ship it"), "No goal is set. Use /goal <objective> to set one."),
        (HostGoalCommand::Clear, "No goal is set."),
    ];
    for (command, summary) in cases {
        // The tracker holds a goal the provider no longer has: a notification this session saw, while the mock's goal store has none.
        let r = rig(silent());
        r.start().await;
        let goal = json!({
            "threadId": "thread-mock-1", "objective": "Make the build green", "status": "active", "tokenBudget": null, "tokensUsed": 0,
            "timeUsedSeconds": 0, "createdAt": 1_789_950_000, "updatedAt": 1_789_950_000
        });
        r.notify("thread/goal/updated", json!({ "threadId": "thread-mock-1", "turnId": null, "goal": goal })).await;
        r.wait_for_goal_row("set").await;

        assert_eq!(r.goal(command.clone()).await, said(summary), "{command:?}");
        let row = r.wait_for_goal_row("cleared").await;
        assert_eq!(payload(&row), cleared(), "{command:?}");
        // Reconciled once: the next answer has nothing left to clear.
        r.goal(HostGoalCommand::Status).await;
        r.barrier().await;
        assert_eq!(r.goal_changes(), ["set", "cleared"], "{command:?}");
        r.stop().await;
    }
}

// codex session — a typed /goal pause on a goal at its budget

/// says it already stopped there, and sends nothing
#[rt::test]
async fn a_typed_pause_on_a_goal_at_its_budget_says_it_already_stopped_there_and_sends_nothing() {
    // Codex would keep it budget-limited, and the unchanged update is no row.
    let r = rig_with(MockConfig { goal: stored_goal("budgetLimited"), ..silent() }, resumed_with(AgentGoalStatus::BudgetLimited));
    r.start().await;
    assert_eq!(r.goal(HostGoalCommand::Pause).await, said("This goal already stopped at its token budget."));
    assert!(r.goal_requests().is_empty());
    r.stop().await;
}
