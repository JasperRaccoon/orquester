//! Port of apps/daemon/src/agent-chat/busy-switch.test.ts
use super::support::{FakeApi, FakeClock, chat_input, chat_with, idle_fields, iso, refusal, turn_of};
use orq_agent_chat_3::agent_chat::busy_switch::{
    BUSY_SWITCH_FENCE_MESSAGE, BusySwitchAccountInput, BusySwitchNotice, BusySwitchOptions, BusySwitchRequest, ChatBusySwitch, SwitchPart,
    SwitchState, busy_switch_command_id, busy_switch_command_refusal,
};
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionManager;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatCommandName, AgentChatErrorCode, AgentChatGoalSummary, AgentChatSessionSummaryFields, AgentGoalStatus,
    BUSY_SWITCH_CONTINUE_MESSAGE, BUSY_SWITCH_CONTINUE_MESSAGE_PLAIN, BackgroundLiveness, ChatBusySwitchState, ChatBusySwitchStep,
    CommandReceiptResponse, ThreadSessionStatus, TurnState,
};
use orq_config_3::config_pkg::AgentChatHome;
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::flush_async;
use rt::{Error, Result, json, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 2026-11-14T06:00:00.000Z
const T0: i64 = 1_794_636_000_000;
const SETTLE_MS: i64 = 10_000;

fn running_fields() -> AgentChatSessionSummaryFields {
    AgentChatSessionSummaryFields {
        latest_turn: turn_of("turn-1", TurnState::Running),
        chat_session_status: Some(ThreadSessionStatus::Running),
        ..idle_fields()
    }
}
fn with_goal(fields: AgentChatSessionSummaryFields, status: AgentGoalStatus, continuing: bool) -> AgentChatSessionSummaryFields {
    let goal = AgentChatGoalSummary { objective: "ship it".into(), status, continuing };
    AgentChatSessionSummaryFields { goal: Some(Some(goal)), ..fields }
}
fn running_goal() -> AgentChatSessionSummaryFields {
    with_goal(running_fields(), AgentGoalStatus::Active, true)
}
fn paused_goal() -> AgentChatSessionSummaryFields {
    with_goal(idle_fields(), AgentGoalStatus::Paused, false)
}

struct Harness {
    clock: Rc<FakeClock>,
    chat: Rc<ChatSessionManager>,
    api: Rc<FakeApi>,
    busy: Rc<ChatBusySwitch>,
    /// What happened, in order: each persisted step, each side effect.
    log: Rc<RefCell<Vec<String>>>,
    switches: Rc<RefCell<Vec<BusySwitchAccountInput>>>,
    notices: Rc<RefCell<Vec<BusySwitchNotice>>>,
    /// The next switch fails with this.
    refuse_switch: Rc<RefCell<Option<Error>>>,
    /// The switch's private nonce, as last seen on the tab record.
    nonce: Rc<RefCell<Option<String>>>,
}

/// A chat of `ref_id` reading `fields`.
fn harness(ref_id: &str, fields: AgentChatSessionSummaryFields) -> Harness {
    harness_of(chat_with(chat_input(ref_id, "acc1")), Some(fields))
}

fn harness_of(chat: Rc<ChatSessionManager>, fields: Option<AgentChatSessionSummaryFields>) -> Harness {
    let clock = FakeClock::at(T0);
    let api = FakeApi::new();
    let log: Rc<RefCell<Vec<String>>> = Rc::default();
    let nonce = Rc::new(RefCell::new(chat.account_switch_nonce_of("s1")));
    // The broadcaster's part: a tab record's change reaches the bus.
    let last_step = Cell::new(chat.get("s1").unwrap().account_switch.map(|switch| switch.map(|switch| switch.step)));
    let (tabs, bus, steps, seen) = (Rc::downgrade(&chat), api.clone(), log.clone(), nonce.clone());
    let _updated = chat.lifecycle.updated.on(move |summary| {
        let step = summary.account_switch.as_ref().map(|switch| switch.as_ref().map(|switch| switch.step));
        if let Some(now) = step
            && step != last_step.get()
        {
            steps.borrow_mut().push(format!("persist:{}", now.map_or("null", ChatBusySwitchStep::as_str)));
        }
        last_step.set(step);
        if let Some(nonce) = tabs.upgrade().and_then(|tabs| tabs.account_switch_nonce_of("s1")) {
            seen.replace(Some(nonce));
        }
        bus.emit(&summary.id);
    });
    let steps = log.clone();
    let turn = move |body: &rt::json::Value| steps.borrow_mut().push(format!("turn {}", str16::slice(body["input"].as_str().unwrap(), 0, 24)));
    api.on_turn.replace(Some(Rc::new(turn)));
    let steps = log.clone();
    let interrupt = move |body: &rt::json::Value| steps.borrow_mut().push(format!("interrupt cascade={}", body["cascade"]));
    api.on_interrupt.replace(Some(Rc::new(interrupt)));

    let switches: Rc<RefCell<Vec<BusySwitchAccountInput>>> = Rc::default();
    let notices: Rc<RefCell<Vec<BusySwitchNotice>>> = Rc::default();
    let refuse_switch: Rc<RefCell<Option<Error>>> = Rc::default();
    let (tabs, steps, asked, refuse) = (chat.clone(), log.clone(), switches.clone(), refuse_switch.clone());
    let (steps_of_notice, rows) = (log.clone(), notices.clone());
    let busy = ChatBusySwitch::new(BusySwitchOptions {
        chat: chat.clone(),
        switch_account: Rc::new(move |id, input| {
            asked.borrow_mut().push(input.clone());
            steps.borrow_mut().push(format!("switch busySwitch={}", input.busy_switch));
            let failure = refuse.borrow_mut().take();
            let tabs = tabs.clone();
            Box::pin(async move {
                if let Some(failure) = failure {
                    return Err(failure);
                }
                let account_id = if input.account_id == "system" { "" } else { &input.account_id };
                tabs.set_account(&id, account_id, AgentChatHome::Account);
                Ok(CommandReceiptResponse { seq: 8 })
            })
        }),
        append_notice: Rc::new(move |_, notice| {
            rows.borrow_mut().push(notice);
            steps_of_notice.borrow_mut().push("notice".into());
            Box::pin(async {})
        }),
        adapter_of: Rc::new(|ref_id| {
            Some(match ref_id {
                "codex" => AgentAdapterId::Codex,
                "grok" => AgentAdapterId::Grok,
                _ => AgentAdapterId::Claude,
            })
        }),
        clock: clock.clone(),
        logger: None,
        settle_timeout_ms: Some(SETTLE_MS),
        retry_ms: Some(5_000),
    });
    if let Some(fields) = fields {
        chat.apply_fields("s1", &fields);
    }
    busy.start();
    busy.attach_api(api.api.clone());
    Harness { clock, chat, api, busy, log, switches, notices, refuse_switch, nonce }
}

impl Harness {
    /// Move the chat to `acc2` as command `command_id`.
    fn switch(&self, command_id: &str) -> rt::Promise<Result<CommandReceiptResponse>> {
        self.switch_to(command_id, "acc2")
    }
    fn switch_to(&self, command_id: &str, account_id: &str) -> rt::Promise<Result<CommandReceiptResponse>> {
        self.busy.run("s1", BusySwitchRequest { command_id: command_id.into(), account_id: account_id.into() })
    }
    /// The command id of a side effect of the switch `sw-1` (with the nonce the daemon gave it).
    fn sw1(&self, part: SwitchPart) -> String {
        busy_switch_command_id("s1", "sw-1", self.nonce.borrow().as_deref(), part)
    }
    /// Runs `then` after each interrupt is logged.
    fn also_on_interrupt(&self, then: impl Fn() + 'static) {
        let previous = self.api.on_interrupt.take();
        self.api.on_interrupt.replace(Some(Rc::new(move |body| {
            if let Some(previous) = &previous {
                previous(body);
            }
            then();
        })));
    }
    /// The stopped work settles a macrotask after the interrupt, while the switch waits on the bus.
    fn settles_after_interrupt(&self, after: AgentChatSessionSummaryFields) {
        let chat = self.chat.clone();
        self.also_on_interrupt(move || later(&chat, after.clone()));
    }
    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
    /// The tab's `accountSwitch`, as published.
    fn fence(&self) -> Option<Option<ChatBusySwitchState>> {
        self.chat.get("s1").unwrap().account_switch
    }
    fn account(&self) -> Option<String> {
        self.chat.get("s1").unwrap().account_id
    }
    fn turn_inputs(&self) -> Vec<String> {
        self.api.turns().iter().map(|turn| turn["input"].as_str().unwrap().to_owned()).collect()
    }
}

/// `setImmediate(() => h.fields(fields))`.
fn later(chat: &Rc<ChatSessionManager>, fields: AgentChatSessionSummaryFields) {
    let chat = chat.clone();
    rt::spawn(async move {
        flush_async().await;
        chat.apply_fields("s1", &fields);
    })
    .detach();
}

const SEQ_8: CommandReceiptResponse = CommandReceiptResponse { seq: 8 };
fn plain(command_id: &str, account_id: &str) -> BusySwitchAccountInput {
    BusySwitchAccountInput { command_id: command_id.into(), account_id: account_id.into(), busy_switch: false }
}

/// a busy switch stops with cascade off, waits for idle on the bus, switches, then continues — each step persisted first
#[rt::test]
async fn a_busy_switch_stops_waits_switches_and_continues() {
    let h = harness("claude", running_fields());
    h.settles_after_interrupt(idle_fields());
    assert_eq!(h.switch("sw-1").await.unwrap(), SEQ_8);

    let turn = format!("turn {}", str16::slice(BUSY_SWITCH_CONTINUE_MESSAGE, 0, 24));
    let steps = [
        "persist:stopping",
        "interrupt cascade=false",
        "persist:settling",
        "persist:switching",
        "switch busySwitch=true",
        "persist:continuing",
        &turn,
        "persist:null",
    ];
    assert_eq!(h.log(), steps);
    assert!(h.api.interrupts()[0].get("turnId").is_none(), "session-scoped: no turn named");
    assert_eq!(h.api.interrupts()[0]["commandId"], h.sw1(SwitchPart::Interrupt));
    assert_eq!(h.switches.borrow()[0].account_id, "acc2");
    let continued = json!({
        "input": BUSY_SWITCH_CONTINUE_MESSAGE,
        "interactionMode": "default",
        "ifIdle": true,
        "commandId": h.sw1(SwitchPart::Continue)
    });
    assert_eq!(h.api.turns()[0], continued);
    assert_eq!(h.fence(), Some(None));
    assert_eq!(h.account().as_deref(), Some("acc2"));
    assert!(h.notices.borrow().is_empty());
}

/// a repeat of the same command joins the switch in flight and answers the same after it; another command is refused meanwhile
#[rt::test]
async fn a_repeat_joins_the_switch_in_flight() {
    let h = harness("claude", running_fields());
    h.settles_after_interrupt(idle_fields());
    let first = h.switch("sw-1");
    let repeat = h.switch("sw-1");
    let other = h.switch("sw-2").await.unwrap_err();
    assert!(other.message().contains("already in progress"), "{other}");
    assert_eq!(first.await.unwrap(), SEQ_8);
    assert_eq!(repeat.await.unwrap(), SEQ_8);
    assert_eq!(h.switch("sw-1").await.unwrap(), SEQ_8);
    assert_eq!(h.api.interrupts().len(), 1);
    assert_eq!(h.switches.borrow().len(), 1);
    assert_eq!(h.api.turns().len(), 1);
}

/// an idle chat, or the account it runs on, switches as without whileBusy: nothing stopped, nothing sent
#[rt::test]
async fn an_idle_chat_or_the_same_account_switches_plainly() {
    let idle = harness("claude", idle_fields());
    assert_eq!(idle.switch("sw-1").await.unwrap(), SEQ_8);
    let busy = harness("claude", running_fields());
    assert_eq!(busy.switch_to("sw-2", "acc1").await.unwrap(), SEQ_8);
    for (h, asked) in [(&idle, plain("sw-1", "acc2")), (&busy, plain("sw-2", "acc1"))] {
        assert_eq!(*h.switches.borrow(), [asked], "the ordinary switch, the host's refusals all standing");
        assert!(h.api.interrupts().is_empty());
        assert!(h.api.turns().is_empty());
        assert!(!h.log().iter().any(|line| line.starts_with("persist")));
    }
}

/// a continuing Codex goal is paused by the stop and resumed with /goal resume; work left after the turn gets a second session-scoped stop
#[rt::test]
async fn a_continuing_goal_is_paused_and_resumed() {
    let h = harness("codex", running_goal());
    // The turn's interrupt settles the turn and pauses the goal; a subagent still reports until the second, session-scoped stop with nothing
    // running ends it.
    let (interrupts, chat) = (Cell::new(0), h.chat.clone());
    h.also_on_interrupt(move || {
        interrupts.set(interrupts.get() + 1);
        let working = (interrupts.get() == 1).then_some(BackgroundLiveness::Working);
        later(&chat, AgentChatSessionSummaryFields { background_liveness: Some(working), ..paused_goal() });
    });
    h.switch("sw-1").await.unwrap();

    let steps = [
        "persist:stopping",
        "interrupt cascade=false",
        "persist:settling",
        "interrupt cascade=false",
        "persist:switching",
        "switch busySwitch=true",
        "persist:continuing",
        "turn /goal resume",
        "persist:null",
    ];
    assert_eq!(h.log(), steps);
    assert_eq!(h.api.interrupts()[1]["commandId"], h.sw1(SwitchPart::InterruptBackground));
    assert_eq!(h.turn_inputs(), ["/goal resume"]);
}

/// The live head of a thread whose goal the adapter continues across turns.
fn goal_head(status: &str, head: rt::json::Value) -> rt::json::Value {
    let goal = json!({ "objective": "ship it", "status": status, "updatedAt": iso(T0) });
    json!({ "head": head, "goal": goal, "goalContinuesAcrossTurns": true })
}

/// an active Codex goal past the summary's grace is still resumed: the stop pauses it whatever the grace says
#[rt::test]
async fn an_active_goal_past_the_grace_is_still_resumed() {
    let h = harness("codex", with_goal(running_fields(), AgentGoalStatus::Active, false));
    h.api.head.replace(goal_head("active", json!({})));
    h.settles_after_interrupt(paused_goal());
    h.switch("sw-1").await.unwrap();
    assert_eq!(h.turn_inputs(), ["/goal resume"]);
}

/// The switch was refused with `message`, and nothing was stopped or persisted.
async fn refused_before_anything(h: &Harness, message: &str) {
    let error = h.switch("sw-1").await.unwrap_err();
    assert_eq!((error.message(), error.code()), (message, Some("COMMAND_REJECTED")));
    assert!(h.api.interrupts().is_empty());
    assert!(h.switches.borrow().is_empty());
    assert_eq!(h.fence(), None, "no fence was ever set");
    assert!(h.notices.borrow().is_empty());
}

/// a running compaction refuses the switch before anything is stopped or persisted
#[rt::test]
async fn a_running_compaction_refuses_the_switch() {
    let h = harness("claude", running_fields());
    h.api.head.replace(json!({ "compacting": true }));
    refused_before_anything(&h, "Wait for the context compaction to finish before switching accounts.").await;
}

/// a goal an Orquester restart still owes its resume refuses the switch before anything is stopped
#[rt::test]
async fn a_goal_owed_its_resume_refuses_the_switch() {
    let h = harness("codex", running_fields());
    h.api.head.replace(goal_head("active", json!({ "resumeGoalAfterRestart": true })));
    refused_before_anything(&h, "The goal is resuming after an Orquester update. Switch accounts once it is running again.").await;
}

/// a goal held for an update is not stopped: the switch applies at once and nothing is sent
#[rt::test]
async fn a_held_goal_is_not_stopped() {
    let h = harness("codex", with_goal(idle_fields(), AgentGoalStatus::Paused, true));
    h.api.head.replace(goal_head("paused", json!({ "goalHeldForHandover": true })));
    h.switch("sw-1").await.unwrap();
    assert_eq!(h.log(), ["persist:settling", "persist:switching", "switch busySwitch=true", "persist:continuing", "persist:null"]);
    assert!(h.api.interrupts().is_empty());
    assert!(h.api.turns().is_empty());
    assert_eq!(h.account().as_deref(), Some("acc2"));
}

/// the fence refuses turns, answers, compactions and reverts while the switch stands, but lets its own continue turn through — not one
/// forged from the summary
#[rt::test]
async fn the_fence_refuses_everything_but_its_own_turn() {
    use AgentChatCommandName::{Answer, Compact, Interrupt, Revert, Turn};
    let h = harness("claude", running_fields());
    let fenced: Rc<RefCell<Vec<Option<AgentChatErrorCode>>>> = Rc::default();
    let (chat, seen) = (h.chat.clone(), fenced.clone());
    h.also_on_interrupt(move || {
        let published = chat.account_switch_of("s1").unwrap();
        let command_id = published.command_id.clone();
        let nonce = chat.account_switch_nonce_of("s1").unwrap();
        let state = SwitchState { state: published, nonce: Some(nonce.clone()) };
        let refusal = |name, command_id: &str| busy_switch_command_refusal("s1", Some(&state), name, &json!({ "commandId": command_id }));
        let own = busy_switch_command_id("s1", &command_id, Some(&nonce), SwitchPart::Continue);
        // What a client can derive from the published summary alone: refused, no nonce.
        let forged = busy_switch_command_id("s1", &command_id, None, SwitchPart::Continue);
        let commands = [(Turn, "user-turn"), (Answer, "a-1"), (Compact, "c-1"), (Revert, "r-1"), (Interrupt, "i-1"), (Turn, &own), (Turn, &forged)];
        seen.replace(commands.into_iter().map(|(name, command_id)| refusal(name, command_id).map(|refusal| refusal.code)).collect());
        assert_eq!(refusal(Turn, "x").unwrap().message, BUSY_SWITCH_FENCE_MESSAGE);
        later(&chat, idle_fields());
    });
    h.switch("sw-1").await.unwrap();
    let (busy, rejected) = (Some(AgentChatErrorCode::TurnNotIdle), Some(AgentChatErrorCode::CommandRejected));
    assert_eq!(*fenced.borrow(), [busy, busy, busy, rejected, None, None, busy]);
    let published = json::to_value(&h.chat.get("s1").unwrap());
    assert!(published["accountSwitch"].get("nonce").is_none(), "never published");
    let lifted = busy_switch_command_refusal("s1", None, Turn, &json!({ "commandId": "user-turn" }));
    assert_eq!(lifted, None, "lifted once done");
}

/// work that never settles fails the switch: the fence lifts, the chat stays put, nothing is sent and the timeline says so
#[rt::test]
async fn work_that_never_settles_fails_the_switch() {
    let h = harness("codex", running_goal());
    let answer = h.switch("sw-1");
    flush_async().await;
    h.clock.advance(SETTLE_MS);
    let error = answer.await.unwrap_err();
    assert!(error.message().contains("not switched after stopping the work: The stopped work did not settle"), "{error}");
    assert_eq!(h.fence(), Some(None));
    assert_eq!(h.account().as_deref(), Some("acc1"));
    assert!(h.switches.borrow().is_empty());
    assert!(h.api.turns().is_empty());
    let notices = h.notices.borrow();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].summary, "Account switch failed after stopping the work");
    let detail = rt::re!(
        r"did not settle.*Switch accounts again, or tell the agent to continue\. The goal stays paused; send \/goal resume"
    );
    assert!(detail.test(&notices[0].detail), "{}", notices[0].detail);
}

/// a host that refuses the switch after the stop fails it the same way
#[rt::test]
async fn a_host_that_refuses_after_the_stop_fails_the_switch() {
    let h = harness("grok", running_fields());
    h.settles_after_interrupt(idle_fields());
    h.refuse_switch.replace(Some(Error::new("Wait for the context compaction to finish before switching accounts.")));
    let error = h.switch("sw-1").await.unwrap_err();
    assert!(error.message().contains("compaction"), "{error}");
    assert_eq!(h.fence(), Some(None));
    assert!(h.api.turns().is_empty());
    let detail = &h.notices.borrow()[0].detail;
    assert!(detail.contains("refused the switch: Wait for the context compaction"), "{detail}");
}

/// a host that refuses the stop fails the switch as not switched, never as after stopping the work
#[rt::test]
async fn a_host_that_refuses_the_stop_fails_the_switch() {
    let h = harness("codex", running_goal());
    h.api.api.on_fn(DaemonMethod::Post, "/api/sessions/s1/interrupt", |_| Ok(refusal(409, "COMMAND_REJECTED", "Nothing can be stopped.")));
    let error = h.switch("sw-1").await.unwrap_err();
    assert!(error.message().starts_with("The account was not switched: The running work could not be stopped: "), "{error}");
    assert_eq!(h.fence(), Some(None));
    let notice = &h.notices.borrow()[0];
    assert_eq!(notice.summary, "Account switch failed while stopping the work");
    let detail = &notice.detail;
    assert!(detail.contains("tell the agent to continue. If the goal is paused, send /goal resume"), "{detail}");
}

/// The switch `sw-1` as a restarted daemon finds it.
fn persisted(started_at: i64, step: ChatBusySwitchStep) -> ChatBusySwitchState {
    ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc1".into(),
        to_account_id: "acc2".into(),
        started_at: iso(started_at),
        step,
        goal: None,
    }
}

/// a restart finishes a persisted switch from its step under the same command ids
#[rt::test]
async fn a_restart_finishes_a_persisted_switch() {
    let chat = chat_with(chat_input("grok", "acc1"));
    let state = persisted(T0 - 2_000, ChatBusySwitchStep::Switching);
    chat.set_account_switch("s1", Some(SwitchState { state, nonce: Some("n-1".into()) }));
    chat.apply_fields("s1", &idle_fields());
    let h = harness_of(chat, None);
    h.busy.idle().await;
    let turn = format!("turn {}", str16::slice(BUSY_SWITCH_CONTINUE_MESSAGE_PLAIN, 0, 24));
    assert_eq!(h.log(), ["switch busySwitch=true", "persist:continuing", &turn, "persist:null"]);
    let id_of = |part| busy_switch_command_id("s1", "sw-1", Some("n-1"), part);
    assert_eq!(h.switches.borrow()[0].command_id, id_of(SwitchPart::Account));
    assert_eq!(h.api.turns()[0]["commandId"], id_of(SwitchPart::Continue));
    assert!(h.api.interrupts().is_empty(), "the stop it had already made is not made again");
}

/// a restart abandons a switch still stopping past the settle bound, with the warning row
#[rt::test]
async fn a_restart_abandons_a_switch_past_the_settle_bound() {
    let chat = chat_with(chat_input("claude", "acc1"));
    chat.set_account_switch("s1", Some(persisted(T0 - SETTLE_MS - 1, ChatBusySwitchStep::Settling).into()));
    let h = harness_of(chat, None);
    h.busy.idle().await;
    assert_eq!(h.fence(), Some(None));
    assert!(h.switches.borrow().is_empty());
    assert!(h.api.interrupts().is_empty());
    assert!(h.api.turns().is_empty());
    let notice = &h.notices.borrow()[0];
    assert_eq!(notice.command_id, h.sw1(SwitchPart::Notice(ChatBusySwitchStep::Settling)));
    assert!(notice.detail.contains("Orquester restarted while it was switching the account"), "{}", notice.detail);
}

/// a host that is away at the switch ends the switch for good: a retry of its command gets the same failure, never a plain switch; a new
/// switch gets its own row
#[rt::test]
async fn a_host_that_is_away_at_the_switch_ends_it() {
    let away = || Some(Error::new("The agent host is restarting.").with_code("HOST_UNAVAILABLE"));
    let h = harness("codex", running_goal());
    h.settles_after_interrupt(paused_goal());
    h.refuse_switch.replace(away());
    // The chat reads idle after the first; the client retries the same command.
    for _ in 0..2 {
        let error = h.switch("sw-1").await.unwrap_err();
        assert_eq!(error.code(), Some("COMMAND_REJECTED"));
        let reason = "not switched after stopping the work: The agent host refused the switch: The agent host is restarting";
        assert!(error.message().contains(reason), "{error}");
    }
    assert_eq!(h.switches.borrow().len(), 1, "no plain switch under the user's command");
    assert!(h.api.turns().is_empty());
    assert_eq!(h.notices.borrow().len(), 1);

    // A new switch of the busy chat fails again: its own warning row.
    h.chat.apply_fields("s1", &running_goal());
    h.refuse_switch.replace(away());
    assert_eq!(h.switch("sw-2").await.unwrap_err().code(), Some("COMMAND_REJECTED"));
    let notices = h.notices.borrow();
    assert_eq!(notices.len(), 2);
    assert_ne!(notices[0].command_id, notices[1].command_id);
}

/// a goal the host just set going again (paused, continuing, no hold) is stopped and resumed, not kept as held
#[rt::test]
async fn a_goal_just_set_going_again_is_stopped_and_resumed() {
    let h = harness("codex", with_goal(idle_fields(), AgentGoalStatus::Paused, true));
    h.api.head.replace(goal_head("paused", json!({})));
    h.settles_after_interrupt(paused_goal());
    h.switch("sw-1").await.unwrap();
    assert_eq!(h.api.interrupts().len(), 1);
    assert_eq!(h.turn_inputs(), ["/goal resume"]);
}

/// a chat that went idle while the host was asked switches as without whileBusy: nothing stopped, nothing sent
#[rt::test]
async fn a_chat_that_went_idle_meanwhile_switches_plainly() {
    let h = harness("claude", running_fields());
    let chat = h.chat.clone();
    h.api.on_head.replace(Some(Rc::new(move |_| {
        chat.apply_fields("s1", &idle_fields());
    })));
    assert_eq!(h.switch("sw-1").await.unwrap(), SEQ_8);
    assert_eq!(*h.switches.borrow(), [plain("sw-1", "acc2")]);
    assert!(h.api.interrupts().is_empty());
    assert!(h.api.turns().is_empty());
    assert!(!h.log().iter().any(|line| line.starts_with("persist")));
}
