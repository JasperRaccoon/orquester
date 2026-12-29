//! Port of apps/daemon/src/agent-chat/scheduled-prompts.test.ts
use orq_agent_chat_3::agent_chat::chat_sessions::{ChatSessionCreateInput, ChatSessionManager, ChatSessionManagerOptions};
use orq_agent_chat_6::agent_chat::scheduled_prompts::{ChatScheduledPrompts, ScheduledPromptError, ScheduledPromptsOptions};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, AgentChatSessionSummaryFields, ScheduledPrompt, ScheduledPromptState, ScheduledPromptView,
};
use orq_config_3::config_pkg::{AgentChatHome, parse_sessions_config};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use rt::date::Date;
use rt::{Result, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

fn t0() -> i64 {
    rt::date::parse_ms("2026-10-31T00:00:00.000Z").unwrap()
}
const HOUR: i64 = 60 * 60_000;
fn iso(ms: i64) -> String {
    rt::date::iso(ms)
}

/// A manual clock that ends every timer after 2^31-1 ms at the latest, as the platform's timers do.
struct PlatformClock {
    clock: Rc<ManualClock>,
    /// How far the wall clock was set; timers do not follow it.
    step: Rc<Cell<i64>>,
}
impl Clock for PlatformClock {
    fn now(&self) -> Date {
        Date::from_ms(self.clock.now().ms().unwrap() + self.step.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        self.clock.set_timeout(f, ms.min(i64::from(i32::MAX)))
    }
}

/// The daemon's own routes, faked: the head read and the `/turn` command with the host's receipts and `ifIdle`.
#[derive(Default)]
struct FakeApi {
    turns: RefCell<Vec<Value>>,
    /// Commands the host already took, by id.
    receipts: RefCell<HashSet<String>>,
    /// The thread has a turn in flight (the head and `ifIdle` both see it).
    active_turn: Cell<bool>,
    turn_answer: RefCell<Option<DaemonResponse>>,
}
impl FakeApi {
    fn daemon(self: &Rc<Self>) -> Rc<FakeDaemonApi> {
        let (daemon, api) = (FakeDaemonApi::new(), self.clone());
        daemon.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
            let answer = api.answer(method, &path, opts);
            Box::pin(async { Ok(answer) })
        }));
        daemon
    }
    fn answer(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> DaemonResponse {
        let active = self.active_turn.get();
        if method == DaemonMethod::Get && path.ends_with("/head") {
            let session = json!({ "status": if active { "running" } else { "ready" }, "activeTurnId": active.then_some("t") });
            let body = json!({ "head": { "session": session }, "pending": { "approvals": [], "userInputs": [] }, "recentTurns": [] });
            return DaemonResponse { status: 200, body };
        }
        let body = opts.body.unwrap_or_else(|| json!({}));
        let command_id = body["commandId"].as_str().unwrap().to_owned();
        let taken = DaemonResponse { status: 200, body: json!({ "seq": 1 }) };
        if self.receipts.borrow().contains(&command_id) {
            return taken;
        }
        if let Some(answer) = self.turn_answer.borrow().clone() {
            return answer;
        }
        if body["ifIdle"] == true && active {
            return DaemonResponse { status: 409, body: json!({ "error": { "code": "TURN_NOT_IDLE", "message": "busy" } }) };
        }
        self.receipts.borrow_mut().insert(command_id);
        self.turns.borrow_mut().push(body);
        taken
    }
}

fn new_chat() -> Rc<ChatSessionManager> {
    let chat = ChatSessionManager::new(ChatSessionManagerOptions::default());
    let [id, ref_id, title, project_path, cwd, account_id] = ["s1", "claude", "chat", "/w/p", "/w/p", "acc1"].map(str::to_owned);
    let home = AgentChatHome::Account;
    chat.create(ChatSessionCreateInput { id, ref_id, title, project_path, cwd, order: 0, account_id, home, ..Default::default() }).unwrap();
    chat
}

struct Harness {
    clock: Rc<ManualClock>,
    /// The step of its [`PlatformClock`].
    step: Rc<Cell<i64>>,
    chat: Rc<ChatSessionManager>,
    api: Rc<FakeApi>,
    scheduler: Rc<ChatScheduledPrompts>,
}
struct HarnessOptions {
    chat: Rc<ChatSessionManager>,
    clock: Rc<ManualClock>,
    api: Rc<FakeApi>,
    attach: bool,
}
impl Default for HarnessOptions {
    fn default() -> Self {
        Self { chat: new_chat(), clock: ManualClock::starting_at(&iso(t0())), api: Rc::default(), attach: true }
    }
}
fn harness(HarnessOptions { chat, clock, api, attach }: HarnessOptions) -> Harness {
    let step: Rc<Cell<i64>> = Rc::default();
    let platform = Rc::new(PlatformClock { clock: clock.clone(), step: step.clone() });
    let options = ScheduledPromptsOptions { retry_ms: Some(30_000), ..ScheduledPromptsOptions::new(chat.clone(), platform) };
    let scheduler = ChatScheduledPrompts::new(options);
    scheduler.start();
    if attach {
        scheduler.attach_api(api.daemon());
    }
    Harness { clock, step, chat, api, scheduler }
}
impl Harness {
    async fn advance(&self, ms: i64) {
        self.clock.advance_sync(ms);
        self.scheduler.idle().await;
    }
    async fn create(&self, body: Value) -> Result<()> {
        self.scheduler.create("s1", &body).await.map(drop)
    }
    /// The tab's `scheduledPrompts`.
    fn published(&self) -> Option<Vec<ScheduledPromptView>> {
        self.chat.get("s1").unwrap().scheduled_prompts
    }
    fn first(&self) -> ScheduledPromptView {
        self.published().unwrap().remove(0)
    }
    fn turns(&self) -> Vec<Value> {
        self.api.turns.borrow().clone()
    }
}

fn host_unavailable() -> DaemonResponse {
    DaemonResponse { status: 503, body: json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "restarting" } }) }
}

/// The tab records written to `sessions.json` and read back by the next boot.
fn restart_records(chat: &ChatSessionManager) -> Rc<ChatSessionManager> {
    let written = json::parse(&json::stringify(&json!({ "version": 1, "sessions": json::to_value(&chat.records()) }))).unwrap();
    let next = ChatSessionManager::new(ChatSessionManagerOptions::default());
    next.adopt(&parse_sessions_config(&written).unwrap().sessions);
    next
}

fn fields(state: &str, status: &str) -> AgentChatSessionSummaryFields {
    let fields = json!({
        "hasPendingApprovals": false, "hasPendingUserInput": false, "hasActionableProposedPlan": false, "backgroundLiveness": null,
        "latestTurn": { "turnId": "t", "state": state }, "chatSessionStatus": status, "goal": null
    });
    json::from_value(fields).unwrap()
}
fn idle_fields() -> AgentChatSessionSummaryFields {
    fields("completed", "ready")
}
#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: AgentChatErrorCode) {
    let error = result.unwrap_err();
    assert_eq!(error.downcast_ref::<ScheduledPromptError>().map(|error| error.code), Some(code), "{error}");
}

/// a scheduled prompt goes out at its time with the turn it was scheduled with, then leaves the list
#[rt::test]
async fn a_scheduled_prompt_goes_out_at_its_time_then_leaves_the_list() {
    let h = harness(HarnessOptions::default());
    h.create(json!({
        "id": "p1", "sendAt": iso(t0() + 4 * HOUR), "input": "  run the migration  ", "interactionMode": "plan",
        "modelSelection": { "model": "claude-opus" },
        "attachments": [{ "type": "image", "id": "att1", "name": "a.png", "mimeType": "image/png", "sizeBytes": 3 }]
    }))
    .await
    .unwrap();
    assert_eq!(h.published().unwrap().len(), 1);
    let prompt = h.first();
    assert_eq!((&*prompt.id, prompt.state, &*prompt.preview, prompt.attachment_count), ("p1", ScheduledPromptState::Scheduled, "run the migration", 1));

    h.advance(4 * HOUR - 1_000).await;
    assert_eq!(h.turns().len(), 0, "not before its time");

    h.advance(1_000).await;
    assert_eq!(h.turns().len(), 1);
    let turn = &h.turns()[0];
    assert_eq!(turn["input"], "run the migration");
    assert_eq!(turn["interactionMode"], "plan");
    assert_eq!(turn["modelSelection"], json!({ "model": "claude-opus" }));
    assert_eq!(turn["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(turn["ifIdle"], true);
    assert_eq!(h.published(), Some(vec![]), "published empty, not dropped");
}

/// a cancelled prompt never goes out, and comes back whole for the composer
#[rt::test]
async fn a_cancelled_prompt_never_goes_out_and_comes_back_whole() {
    let h = harness(HarnessOptions::default());
    let context = json!([{ "kind": "file", "label": "a.ts" }]);
    h.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "hello", "context": context })).await.unwrap();
    let result = h.scheduler.cancel("s1", "p1").await.unwrap();
    assert_eq!(result.cancelled.input, "hello");
    assert_eq!(json::to_value(&result.cancelled)["context"], context);
    assert_eq!(result.scheduled_prompts, []);
    h.advance(2 * HOUR).await;
    assert_eq!(h.turns().len(), 0);
    refused(h.scheduler.cancel("s1", "p1").await, AgentChatErrorCode::ItemNotFound);
}

/// a repeated create with the same id schedules it once
#[rt::test]
async fn a_repeated_create_with_the_same_id_schedules_it_once() {
    let h = harness(HarnessOptions::default());
    for _ in 0..2 {
        h.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "hello" })).await.unwrap();
    }
    assert_eq!(h.published().unwrap().len(), 1);
    h.advance(HOUR).await;
    assert_eq!(h.turns().len(), 1);
}

/// a prompt that comes due while the chat works waits, and goes out once the chat is idle
#[rt::test]
async fn a_prompt_due_while_the_chat_works_waits_until_it_is_idle() {
    let h = harness(HarnessOptions::default());
    h.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "later" })).await.unwrap();
    h.api.active_turn.set(true);
    h.chat.apply_fields("s1", &fields("running", "running"));
    h.advance(HOUR).await;
    assert_eq!(h.turns().len(), 0, "never steers the running turn");
    assert_eq!(h.first().state, ScheduledPromptState::Waiting);

    h.api.active_turn.set(false);
    h.chat.apply_fields("s1", &idle_fields());
    h.scheduler.idle().await;
    assert_eq!(h.turns().len(), 1);
    assert_eq!(h.published(), Some(vec![]));
}

/// a refused prompt is kept as failed with the reason, and a retry posts under a new command id
#[rt::test]
async fn a_refused_prompt_is_kept_as_failed_and_a_retry_posts_under_a_new_command_id() {
    let h = harness(HarnessOptions::default());
    h.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "x" })).await.unwrap();
    let body = json!({ "error": { "code": "INVALID_COMMAND", "message": "That model is gone." } });
    h.api.turn_answer.replace(Some(DaemonResponse { status: 400, body }));
    h.advance(HOUR).await;
    let failed = h.first();
    assert_eq!(failed.state, ScheduledPromptState::Failed);
    assert_eq!(failed.error.as_deref(), Some("That model is gone."));

    h.api.turn_answer.replace(None);
    h.scheduler.send_now("s1", "p1").await.unwrap();
    assert_eq!(h.turns().len(), 1);
    assert_eq!(h.turns()[0]["commandId"], "scheduled:p1:1");
    assert_eq!(h.published(), Some(vec![]));
}

/// a prompt further ahead than the platform's longest timer goes out at its time
#[rt::test]
async fn a_prompt_further_ahead_than_the_platforms_longest_timer_goes_out_at_its_time() {
    let h = harness(HarnessOptions::default());
    h.create(json!({ "id": "p1", "sendAt": iso(t0() + 28 * 24 * HOUR), "input": "later" })).await.unwrap();
    h.advance(28 * 24 * HOUR - 1).await;
    assert_eq!(h.turns().len(), 0, "not before its time");
    h.advance(1).await;
    assert_eq!(h.turns().len(), 1);
}

/// a prompt sent ahead of its time while the host is unavailable goes out at the retry
#[rt::test]
async fn a_prompt_sent_ahead_of_its_time_while_the_host_is_unavailable_goes_out_at_the_retry() {
    let h = harness(HarnessOptions::default());
    h.create(json!({ "id": "p1", "sendAt": iso(t0() + 24 * HOUR), "input": "now" })).await.unwrap();
    h.api.turn_answer.replace(Some(host_unavailable()));
    h.scheduler.send_now("s1", "p1").await.unwrap();
    assert_eq!(h.first().state, ScheduledPromptState::Waiting);

    h.api.turn_answer.replace(None);
    h.advance(30_000).await;
    assert_eq!(h.turns().len(), 1);
    assert_eq!(h.published(), Some(vec![]));
}

/// a wall clock set back during the retry step does not delay the retry
#[rt::test]
async fn a_wall_clock_set_back_during_the_retry_step_does_not_delay_the_retry() {
    let h = harness(HarnessOptions::default());
    h.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "later" })).await.unwrap();
    h.api.turn_answer.replace(Some(host_unavailable()));
    h.advance(HOUR).await;
    h.api.turn_answer.replace(None);
    h.step.set(-HOUR);
    h.advance(30_000).await;
    assert_eq!(h.turns().len(), 1);
}

/// a due prompt held behind another goes out once that one is cancelled or sent by the user
#[rt::test]
async fn a_due_prompt_held_behind_another_goes_out_once_that_one_is_cancelled_or_sent() {
    for cancelled in [true, false] {
        let h = harness(HarnessOptions::default());
        for id in ["p1", "p2"] {
            h.create(json!({ "id": id, "sendAt": iso(t0() + HOUR), "input": id })).await.unwrap();
        }
        h.api.turn_answer.replace(Some(host_unavailable()));
        h.advance(HOUR).await;
        h.api.turn_answer.replace(None);
        if cancelled {
            h.scheduler.cancel("s1", "p1").await.unwrap();
        } else {
            h.scheduler.send_now("s1", "p1").await.unwrap();
        }
        h.advance(0).await;
        assert_eq!(h.turns().last().unwrap()["input"], "p2", "cancelled: {cancelled}");
    }
}

/// restart: a prompt survives in the tab records, and one that came due while the daemon was down goes out on boot
#[rt::test]
async fn restart_a_prompt_that_came_due_while_the_daemon_was_down_goes_out_on_boot() {
    let first = harness(HarnessOptions::default());
    first.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "while you sleep" })).await.unwrap();
    first.scheduler.stop();

    // Down past its time; the next boot reads `sessions.json` back.
    let clock = ManualClock::starting_at(&iso(t0() + 3 * HOUR));
    let second = harness(HarnessOptions { chat: restart_records(&first.chat), clock, attach: false, ..Default::default() });
    assert_eq!(second.first().state, ScheduledPromptState::Scheduled);
    second.advance(0).await;
    assert_eq!(second.turns().len(), 0, "nothing goes out before the daemon's API is bound");
    assert_eq!(second.first().state, ScheduledPromptState::Waiting);

    second.scheduler.attach_api(second.api.daemon());
    second.scheduler.idle().await;
    assert_eq!(second.turns().len(), 1);
    assert_eq!(second.turns()[0]["input"], "while you sleep");
}

/// restart mid-post: the prompt is re-posted under the same command id, so the host's receipt keeps it from sending twice
#[rt::test]
async fn restart_mid_post_the_prompt_is_reposted_under_the_same_command_id() {
    let api: Rc<FakeApi> = Rc::default();
    let first = harness(HarnessOptions { api: api.clone(), ..Default::default() });
    first.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "once" })).await.unwrap();
    // The host took the turn, but the daemon died before it could take the prompt off the list.
    api.receipts.borrow_mut().insert("scheduled:p1:0".to_owned());
    let prompts = first.chat.scheduled_prompts_of("s1").into_iter();
    let prompts: Vec<_> = prompts.map(|prompt| ScheduledPrompt { state: ScheduledPromptState::Sending, ..prompt }).collect();
    first.chat.set_scheduled_prompts("s1", &prompts);
    first.scheduler.stop();

    let second = harness(HarnessOptions { chat: restart_records(&first.chat), api: api.clone(), ..Default::default() });
    second.scheduler.idle().await;
    assert_eq!(api.turns.borrow().len(), 0, "the receipt answered; no second turn");
    assert_eq!(second.published(), Some(vec![]));
}

/// create refuses a prompt that is empty or too far ahead
#[rt::test]
async fn create_refuses_a_prompt_that_is_empty_or_too_far_ahead() {
    let h = harness(HarnessOptions::default());
    refused(h.create(json!({ "id": "p1", "sendAt": iso(t0() + HOUR), "input": "   " })).await, AgentChatErrorCode::InvalidCommand);
    refused(h.create(json!({ "id": "p2", "sendAt": iso(t0() + 31 * 24 * HOUR), "input": "x" })).await, AgentChatErrorCode::InvalidCommand);
    assert_eq!(h.published(), None);
}
