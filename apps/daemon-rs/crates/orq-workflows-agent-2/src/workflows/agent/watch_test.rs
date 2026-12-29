//! Port of apps/daemon/src/workflows/agent/watch.test.ts
use super::super::classify::take_baseline;
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::{EventMessage, HtmlRenderReference, RegistryKind, SessionStatus};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatGoalSummary, AgentChatSessionSummaryFields, ChatBusySwitchState, ChatBusySwitchStep, LatestTurnSummary,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, DaemonRefusal, DaemonResponse, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest,
    UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::abort::AbortController;
use rt::events::Emitter;
use rt::stream::Readable;

const T0: &str = "2026-11-14T06:00:00.000Z";

/// One chat, idle on every other count: settled turn, no requests, no background work.
fn idle() -> SessionSummary {
    SessionSummary {
        id: "s1".into(),
        kind: RegistryKind::AgentChat,
        ref_id: "claude".into(),
        title: "chat".into(),
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        status: SessionStatus::Running,
        created_at: T0.into(),
        chat: AgentChatSessionSummaryFields {
            chat_session_status: Some(ThreadSessionStatus::Ready),
            latest_turn: Some(Some(latest_turn("t1", TurnState::Completed))),
            background_liveness: Some(None),
            ..Default::default()
        },
        ..Default::default()
    }
}
fn latest_turn(id: &str, state: TurnState) -> LatestTurnSummary {
    let completed_at = (state != TurnState::Running).then(|| T0.into());
    LatestTurnSummary { turn_id: Some(id.into()), state, started_at: None, completed_at, origin: rt::Origin::new() }
}
fn with_latest_turn(summary: SessionSummary, turn: LatestTurnSummary) -> SessionSummary {
    SessionSummary { chat: AgentChatSessionSummaryFields { latest_turn: Some(Some(turn)), ..summary.chat.clone() }, ..summary }
}
fn with_goal(summary: &SessionSummary, status: AgentGoalStatus, continuing: bool) -> SessionSummary {
    let goal = AgentChatGoalSummary { objective: "ship".into(), status, continuing };
    SessionSummary { chat: AgentChatSessionSummaryFields { goal: Some(Some(goal)), ..summary.chat.clone() }, ..summary.clone() }
}
fn switching() -> ChatBusySwitchState {
    ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc1".into(),
        to_account_id: "acc2".into(),
        started_at: T0.into(),
        step: ChatBusySwitchStep::Settling,
        goal: None,
    }
}

/// a chat a busy account switch fences is not idle: a gate's message waits instead of re-posting into the fence
#[rt::test]
async fn a_chat_a_busy_account_switch_fences_is_not_idle() {
    let wait = async |account_switch| {
        let api = Rc::<LiveApi>::default();
        api.summary.replace(Some(SessionSummary { account_switch: Some(account_switch), ..idle() }));
        wait_for_idle(WaitForIdleInput {
            api,
            session_id: "s1".into(),
            clock: FakeClock::starting_at(T0),
            signal: AbortSignal::never(),
            until: Date::parse(T0),
            logger: None,
        })
        .await
    };
    assert_eq!(wait(Some(switching())).await, IdleWaitResult::Timeout);
    assert_eq!(wait(None).await, IdleWaitResult::Idle);
}

/// a busy account switch does not end a watch: the turn it stops is no failure, the turn that continues is watched
#[rt::test]
async fn a_busy_account_switch_does_not_end_a_watch() {
    let turns = |turns: &[(&str, TurnState)]| {
        let turn = |(id, state): &(&str, TurnState)| json!({ "turnId": id, "state": state, "requestedAt": T0, "completedAt": (*state != TurnState::Running).then_some(T0) });
        turns.iter().map(turn).collect::<Value>()
    };
    let watch = |goal| {
        let (api, clock) = (Rc::<LiveApi>::default(), FakeClock::starting_at(T0));
        let stopped = with_latest_turn(idle(), latest_turn("t2", TurnState::Interrupted));
        api.summary.replace(Some(SessionSummary { account_switch: Some(Some(ChatBusySwitchState { goal, ..switching() })), ..stopped.clone() }));
        api.turns.replace(turns(&[("t2", TurnState::Interrupted)]));
        let mut input = WatchInput {
            api: api.clone(),
            session_id: "s1".into(),
            baseline: take_baseline(Some(&idle()), None, Date::parse(T0)),
            clock: clock.clone(),
            signal: AbortSignal::never(),
            deadline_at: Date::new(clock.now().get_time() + 3_600_000.0),
            when_only_watch_loops_remain: AgentWatchLoopsPolicy::Finish,
            handled: IndexSet::new(),
            account_id: None,
            goal_resume: None,
            on_activity: None,
            logger: None,
        };
        let outcome = rt::spawn(async move {
            loop {
                match watch_agent(input.clone()).await {
                    WatchOutcome::GoalResume { wait } => input.goal_resume = wait,
                    outcome => return outcome,
                }
            }
        });
        (api, clock, stopped, outcome)
    };

    let (api, clock, stopped, outcome) = watch(None);
    clock.advance(0).await;
    assert_eq!(outcome.peek(), None, "the switch stopped the turn");
    // The fence lifts with the continue turn posted; the summary still names the stopped one.
    api.summary.replace(Some(stopped));
    api.turns.replace(turns(&[("t2", TurnState::Interrupted), ("t3", TurnState::Running)]));
    clock.advance(10_000).await;
    assert_eq!(outcome.peek(), None, "the thread already has the turn that continues");
    api.summary.replace(Some(with_latest_turn(idle(), latest_turn("t3", TurnState::Completed))));
    api.turns.replace(turns(&[("t2", TurnState::Interrupted), ("t3", TurnState::Completed)]));
    clock.advance(15_000).await;
    assert_eq!(outcome.peek(), Some(WatchOutcome::Done));

    // A goal the switch paused goes on after `/goal resume`, which opens no turn by itself.
    let (api, clock, stopped, outcome) = watch(Some(ChatBusySwitchGoal::Continuing));
    clock.advance(0).await;
    api.summary.replace(Some(with_goal(&stopped, AgentGoalStatus::Paused, false)));
    clock.advance(30_000).await;
    assert_eq!(outcome.peek(), None, "the goal is still to go on");
    api.summary.replace(Some(with_goal(&stopped, AgentGoalStatus::Active, true)));
    clock.advance(60_000).await;
    assert_eq!(outcome.peek(), None);
    api.summary.replace(Some(with_goal(&stopped, AgentGoalStatus::Paused, false)));
    clock.advance(10_000).await;
    assert!(matches!(outcome.peek(), Some(WatchOutcome::Failed { .. })), "a goal paused again is not waited for");

    // A switch that ends with nothing continuing leaves the stopped turn as the answer.
    let (api, clock, stopped, outcome) = watch(None);
    clock.advance(0).await;
    api.summary.replace(Some(stopped));
    clock.advance(10_000).await;
    assert_eq!(outcome.peek(), Some(WatchOutcome::Failed { message: "The agent's turn was interrupted.".into() }));
}

// Not in the TypeScript suite.

/// Session `s1` (`summary`, else just busy or idle), its turns and one thread item; counts its listeners and its session reads.
#[derive(Default)]
struct LiveApi {
    summary: RefCell<Option<SessionSummary>>,
    /// `Null`: none.
    turns: RefCell<Value>,
    busy: Cell<bool>,
    item: RefCell<Option<DaemonResponse>>,
    reads: Cell<usize>,
    bus: Rc<Emitter<EventMessage>>,
}
impl LiveApi {
    fn event(&self, channel: &str, payload: Value) {
        self.bus.emit(&EventMessage { channel: channel.into(), payload, ..Default::default() });
    }
}

#[async_trait(?Send)]
impl DaemonApi for LiveApi {
    async fn request(&self, _method: DaemonMethod, path: &str, _opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        if path == "/api/sessions" {
            self.reads.set(self.reads.get() + 1);
            if let Some(summary) = &*self.summary.borrow() {
                return Ok(DaemonResponse { status: 200, body: json!([json::to_value(summary)]) });
            }
            let status = if self.busy.get() { "running" } else { "ready" };
            return Ok(DaemonResponse { status: 200, body: json!([{ "id": "s1", "kind": "agent-chat", "chatSessionStatus": status }]) });
        }
        if path == agent_chat_routes::thread("s1") {
            let mut thread = thread_with(json!([]));
            if !self.turns.borrow().is_null() {
                thread["turns"] = self.turns.borrow().clone();
            }
            return Ok(DaemonResponse { status: 200, body: json!({ "kind": "snapshot", "thread": thread }) });
        }
        assert_eq!(path, agent_chat_routes::item("s1", "p1"));
        self.item.borrow().clone().ok_or_else(|| Error::new("the host is gone"))
    }
    async fn upload_attachment(&self, _session_id: &str, _meta: UploadAttachmentMeta, _bytes: Readable) -> Result<UploadAttachmentResponse> {
        Err(Error::new("no uploads in tests"))
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        self.bus.on(move |event| listener(event).unwrap())
    }
    async fn publish_html_render(&self, _request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    async fn preview_html_render(&self, _request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    fn fs_root(&self) -> String {
        "/w".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

fn thread_with(items: Value) -> Value {
    let head = json!({ "adapter": "claude", "runtimeMode": "full-access", "session": { "status": "ready", "activeTurnId": null } });
    json!({ "head": head, "turns": [], "pending": { "approvals": [], "userInputs": [] }, "items": items })
}

/// The wait re-reads on an event about its own session only, or after 10 s; it ends on an abort at once; it leaves no listener and no timer.
#[rt::test]
async fn an_idle_wait_wakes_on_its_sessions_events_the_reread_and_the_abort() {
    let start = |api: &Rc<LiveApi>, clock: &Rc<FakeClock>, controller: &AbortController| {
        api.busy.set(true);
        let until = Date::new(clock.now().get_time() + 60_000.0);
        let input = WaitForIdleInput { api: api.clone(), session_id: "s1".into(), clock: clock.clone(), signal: controller.signal(), until, logger: None };
        rt::spawn(wait_for_idle(input))
    };
    let left_nothing = |api: &LiveApi, clock: &FakeClock| assert_eq!((api.bus.listener_count(), clock.next_timer_at()), (0, None));
    let (api, clock, controller) = (Rc::<LiveApi>::default(), FakeClock::new(), AbortController::new());

    let by_event = start(&api, &clock, &controller);
    clock.advance(0).await;
    assert_eq!(api.reads.get(), 1);
    api.busy.set(false);
    api.event("sessions", json!({ "id": "s2" }));
    api.event("sessions", Value::Null);
    api.event("workflows", json!({ "id": "s1" }));
    clock.advance(0).await;
    assert_eq!(api.reads.get(), 1, "none of these is about the session");
    api.event("sessions", json!({ "id": "s1" }));
    clock.advance(0).await;
    assert_eq!(by_event.peek(), Some(IdleWaitResult::Idle));
    left_nothing(&api, &clock);

    let by_reread = start(&api, &clock, &controller);
    clock.advance(0).await;
    api.busy.set(false);
    clock.advance(9_999).await;
    assert_eq!(by_reread.peek(), None);
    clock.advance(1).await;
    assert_eq!(by_reread.peek(), Some(IdleWaitResult::Idle));
    left_nothing(&api, &clock);

    let by_deadline = start(&api, &clock, &controller);
    clock.advance(59_999).await;
    assert_eq!(by_deadline.peek(), None);
    clock.advance(1).await;
    assert_eq!(by_deadline.peek(), Some(IdleWaitResult::Timeout));
    left_nothing(&api, &clock);

    let by_abort = start(&api, &clock, &controller);
    clock.advance(0).await;
    controller.abort();
    clock.advance(0).await;
    assert_eq!(by_abort.peek(), Some(IdleWaitResult::Cancelled));
    left_nothing(&api, &clock);
}

/// A cut plan is read whole; a read that fails leaves the cut text, one that names no plan leaves none.
#[rt::test]
async fn a_cut_plan_is_read_past_the_wire_cap() {
    let plan = json!({ "kind": "activity", "id": "p1", "activityKind": "turn.proposed.completed", "payload": { "planMarkdown": "cut…", "truncated": true } });
    let user = |id: &str, text: &str| json!({ "kind": "message", "id": id, "role": "user", "text": text });
    let snap = |items: Value| json::from_value::<ThreadSnapshotPayload>(thread_with(items)).unwrap();
    let api = LiveApi::default();
    let cut = snap(json!([plan, user("m1", "and now?")]));
    let whole = |item: Value| Some(DaemonResponse { status: 200, body: json!({ "item": item }) });
    for (item, expected) in [
        (whole(json!({ "kind": "activity", "payload": { "planMarkdown": " the whole plan " } })), Some(" the whole plan ")),
        (whole(json!({ "kind": "activity", "payload": null })), None),
        (whole(json!({ "kind": "message", "payload": { "planMarkdown": "no" } })), None),
        (whole(Value::Null), None),
        (Some(DaemonResponse { status: 200, body: Value::Null }), Some("cut…")),
        (Some(DaemonResponse { status: 503, body: Value::Null }), Some("cut…")),
        (None, Some("cut…")),
    ] {
        api.item.replace(item.clone());
        assert_eq!(actionable_plan_markdown(&api, "s1", &cut, None).await.as_deref(), expected, "{item:?}");
    }

    let implemented = snap(json!([plan, user("m1", "PLEASE IMPLEMENT THIS PLAN:\ncut…")]));
    assert_eq!(actionable_plan_markdown(&api, "s1", &implemented, None).await, None);
    let after = AgentBaseline { last_item_id: Some("p1".into()), at: T0.into(), ..Default::default() };
    assert_eq!(actionable_plan_markdown(&api, "s1", &cut, Some(&after)).await, None, "an earlier block's plan");
}

#[test]
fn an_unattended_block_answers_and_accepts() {
    let request: PendingUserInput = json::from_value(json!({ "requestId": "r1", "questions": [
        { "id": "custom", "options": [{ "label": "A" }], "allowCustomAnswer": true },
        { "id": "none", "options": [] },
        { "id": "recommended", "options": [{ "label": "A" }, { "label": "B (RECOMMENDED)", "value": "" }] },
        { "id": "first", "options": [{ "label": "A" }, { "label": "B" }], "multiSelect": true },
    ] }))
    .unwrap();
    let expected = json!({ "custom": AUTONOMOUS_ANSWER, "none": AUTONOMOUS_ANSWER, "recommended": "", "first": ["A"] });
    assert_eq!(Value::from(autonomous_answers(&request)), expected);

    for (options, expected) in [
        (Value::Null, "accept"),
        (json!([]), "accept"),
        (json!([{ "decision": "decline" }, { "decision": "accept" }]), "accept"),
        (json!([{ "decision": "decline" }, { "decision": "acceptForSession" }]), "acceptForSession"),
        (json!([{ "decision": "acceptAlways" }, { "decision": "decline" }]), "acceptAlways"),
    ] {
        let request: PendingApproval = json::from_value(json!({ "requestId": "r1", "options": options })).unwrap();
        assert_eq!(autonomous_decision(&request), expected, "{options}");
    }
}
