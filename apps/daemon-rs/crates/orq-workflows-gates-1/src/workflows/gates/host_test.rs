//! Port of apps/daemon/src/workflows/gates/host.test.ts, and what the engine's gate tests cover in TS: the host on its own.
use super::super::test_support::{START, run};
use super::*;
use orq_config_3::config_pkg::WorkflowGateCommentMode;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async};
use serde_json::json;

/// Blanks "hunter2".
struct Blank;
impl Redactor for Blank {
    fn text(&self, value: &str) -> String {
        value.replace("hunter2", "«secret:PW»")
    }
    fn value(&self, value: Value) -> Value {
        rt::json::parse(&self.text(&rt::json::stringify(&value))).unwrap()
    }
}

struct Access {
    run: RefCell<PersistedRun>,
    engine: Rc<Engine>,
}
impl GateRunAccess for Access {
    fn run(&self) -> &RefCell<PersistedRun> {
        &self.run
    }
    fn workflow(&self) -> Rc<Workflow> {
        self.run.borrow().definition.clone()
    }
    fn alive(&self) -> bool {
        self.engine.alive.get()
    }
    fn redactor(&self) -> Rc<dyn Redactor> {
        Rc::new(Blank)
    }
    fn save(&self) -> Promise<Option<String>> {
        self.engine.saves.set(self.engine.saves.get() + 1);
        let done = self.engine.save.borrow().clone();
        done.map_or_else(|| Promise::resolved(None), |done| done.promise())
    }
    fn touched(&self, _: Option<&str>, _: bool) {}
    fn parent(&self) -> Option<Rc<dyn GateRunAccess>> {
        let parent = self.run.borrow().parent_run_id.clone()?;
        self.engine.access(&parent)
    }
    fn children(&self) -> Vec<Rc<dyn GateRunAccess>> {
        let id = self.run.borrow().id.clone();
        let runs = self.engine.runs.borrow().clone();
        let own = runs.into_iter().filter(|child| child.run.borrow().parent_run_id.as_ref() == Some(&id));
        own.map(|child| child as Rc<dyn GateRunAccess>).collect()
    }
}

struct Engine {
    clock: Rc<FakeClock>,
    runs: RefCell<Vec<Rc<Access>>>,
    finished: RefCell<Vec<PersistedRun>>,
    alive: Cell<bool>,
    stopped: Cell<bool>,
    saves: Cell<usize>,
    /// What a save waits for, and answers.
    save: RefCell<Option<Deferred<Option<String>>>>,
    pushed: RefCell<Vec<String>>,
}
impl Engine {
    fn add(self: &Rc<Self>, run: PersistedRun) -> Rc<Access> {
        let access = Rc::new(Access { run: RefCell::new(run), engine: self.clone() });
        self.runs.borrow_mut().push(access.clone());
        access
    }
}
struct Pushes(Rc<Engine>);
impl WorkflowNotifier for Pushes {
    fn run_finished(&self, _: &orq_api_5::api_pkg::WorkflowRunSummary, _: &Workflow) {}
    fn gate_waiting(&self, gate: &WorkflowGateState, _: &Workflow) {
        self.0.pushed.borrow_mut().push(gate.gate_id.clone());
    }
}
struct Deps(Rc<Engine>);
impl Engine {
    fn access(self: &Rc<Self>, run_id: &str) -> Option<Rc<dyn GateRunAccess>> {
        let found = self.runs.borrow().iter().find(|access| access.run.borrow().id == run_id).cloned();
        found.map(|access| access as Rc<dyn GateRunAccess>)
    }
}
#[async_trait(?Send)]
impl GateHostDeps for Deps {
    fn clock(&self) -> Rc<dyn Clock> {
        self.0.clock.clone()
    }
    fn mint_id(&self) -> String {
        "minted".into()
    }
    fn access(&self, run_id: &str) -> Option<Rc<dyn GateRunAccess>> {
        self.0.access(run_id)
    }
    fn active_runs(&self) -> Vec<Rc<dyn GateRunAccess>> {
        self.0.runs.borrow().iter().map(|access| access.clone() as Rc<dyn GateRunAccess>).collect()
    }
    async fn load_run(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        Ok(self.0.finished.borrow().iter().find(|run| run.id == run_id).cloned())
    }
    async fn retained_runs(&self) -> Result<Vec<PersistedRun>> {
        Ok(self.0.finished.borrow().clone())
    }
    fn notifier(&self) -> Option<Rc<dyn WorkflowNotifier>> {
        Some(Rc::new(Pushes(self.0.clone())))
    }
    fn stopped(&self) -> bool {
        self.0.stopped.get()
    }
}

fn setup() -> (Rc<Engine>, Rc<GateHost>) {
    let engine = Rc::new(Engine {
        clock: FakeClock::starting_at(START),
        runs: RefCell::default(),
        finished: RefCell::default(),
        alive: Cell::new(true),
        stopped: Cell::new(false),
        saves: Cell::new(0),
        save: RefCell::default(),
        pushed: RefCell::default(),
    });
    let host = create_gate_host(Rc::new(Deps(engine.clone())));
    (engine, host)
}

fn choices() -> Vec<WorkflowGateChoiceView> {
    let choice = |id: &str| WorkflowGateChoiceView { id: id.into(), label: id.into(), color: None, comment: WorkflowGateCommentMode::Optional, ..Default::default() };
    vec![choice("yes"), choice("no")]
}

/// A gate its reviewer chat "chat" is asked first.
fn reviewed(run_id: &str, gate_id: &str) -> WorkflowGateState {
    WorkflowGateState {
        gate_id: gate_id.into(),
        run_id: run_id.into(),
        workflow_id: "w".into(),
        node_id: "g".into(),
        question: "Is hunter2 safe?".into(),
        choices: choices(),
        decider: WorkflowGateDeciderView {
            kind: WorkflowGateDeciderKind::Agent,
            label: "Reviewer (claude)".into(),
            session_id: Some("chat".into()),
            ..Default::default()
        },
        phase: WorkflowGatePhase::Agent,
        opened_at: START.into(),
        ..Default::default()
    }
}

fn choose(choice: &str) -> DecideWorkflowGateRequest {
    DecideWorkflowGateRequest { choice: Some(choice.into()), ..Default::default() }
}

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>) -> (i64, WorkflowErrorCode) {
    let error = result.unwrap_err();
    let refusal = error.downcast_ref::<GateRefusal>().unwrap();
    (refusal.status_code, refusal.code)
}

/// The first decision wins, and wakes the waiter and answers the second only once it is on disk.
#[rt::test]
async fn first_decision_wins_and_is_saved_before_the_waiter_wakes() {
    let (engine, host) = setup();
    engine.add(run("r", json!({})));
    let spec = OpenPersonGateSpec { node_id: "g".into(), question: "Go?".into(), choices: choices(), ..Default::default() };
    let gate = host.open_person_gate("r", spec).await.unwrap();
    assert_eq!((gate.gate_id.as_str(), gate.node_name.as_str()), ("minted", "Deploy?"));
    let waiter = host.clone();
    let ended = rt::spawn(async move { waiter.await_gate("r", "minted", &AbortSignal::never()).await });
    flush_async().await;
    assert_eq!(*engine.pushed.borrow(), ["minted"]);

    let on_disk = Deferred::new();
    *engine.save.borrow_mut() = Some(on_disk.clone());
    let decide = |choice: &'static str| {
        let host = host.clone();
        rt::spawn(async move { host.decide_request("r", "minted", choose(choice), &CallerPrincipal::User).await })
    };
    let first = decide("yes");
    let second = decide("no");
    flush_async().await;
    assert!(!first.is_settled() && !second.is_settled() && !ended.is_settled());
    assert_eq!(host.get("r", "minted").unwrap().decision, None);
    on_disk.resolve(None);
    assert!(!first.await.unwrap().already_decided);
    let second = second.await.unwrap();
    assert!(second.already_decided);
    assert_eq!(second.decision.unwrap().choice, "yes");
    let PersonGateResult::Decided { decision, .. } = ended.await.unwrap() else { panic!("not decided") };
    assert_eq!((decision.choice.as_str(), decision.decided_by.label.as_str()), ("yes", "you"));
    assert_eq!(engine.runs.borrow()[0].run.borrow().pending_gates, None);
}

/// A gate nobody decides expires at its persisted deadline; an abort ends the wait at once.
#[rt::test]
async fn await_gate_expires_at_the_deadline_and_stops_on_abort() {
    let (engine, host) = setup();
    engine.add(run("r", json!({})));
    let open = |gate_id: &str| {
        let spec = OpenPersonGateSpec {
            gate_id: Some(gate_id.into()),
            node_id: "g".into(),
            source: WorkflowGateSource::LoopLimit,
            choices: choices(),
            ..Default::default()
        };
        host.open_person_gate("r", spec)
    };
    open("a").await.unwrap();
    let stop = AbortController::new();
    let (waiter, signal) = (host.clone(), stop.signal());
    let ended = rt::spawn(async move { waiter.await_gate("r", "a", &signal).await });
    flush_async().await;
    stop.abort();
    assert_eq!(ended.await.unwrap(), PersonGateResult::Cancelled);
    assert_eq!(engine.clock.next_timer_at(), None);
    assert!(host.waiters.borrow().is_empty());

    // A person gate the engine opens may wait a week; the wait follows the record.
    let deadline = |at: &str| Some(at.to_owned());
    assert_eq!(host.get("r", "a").unwrap().phase_deadline_at, deadline("2026-11-17T10:00:00.000Z"));
    change(&*engine.access("r").unwrap(), "a", |gate| gate.phase_deadline_at = deadline("2026-11-10T10:05:00.000Z"));
    let waiter = host.clone();
    let ended = engine.clock.drive(async move { waiter.await_gate("r", "a", &AbortSignal::never()).await }).await.unwrap();
    assert!(matches!(ended, PersonGateResult::Expired { gate } if gate.expired == Some(true)));
    assert_eq!(engine.clock.now().to_iso_string().ok(), deadline("2026-11-10T10:05:00.000Z"));
    assert_eq!(*engine.pushed.borrow(), ["a"], "one push per person phase");
    assert_eq!(refused(host.decide_request("r", "a", choose("yes"), &CallerPrincipal::User).await), (409, WorkflowErrorCode::RunNotActive));
}

/// An escalated reviewer gate goes to the person with the block's own timeout, its wait follows, and texts are redacted.
#[rt::test]
async fn escalation_moves_the_gate_to_the_person() {
    let (engine, host) = setup();
    let decider = json!({ "kind": "agent", "label": "x" });
    let wait = json!({ "kind": "gate", "gateId": "a", "openedAt": START, "phase": "agent", "decider": decider, "reminders": 1 });
    let block = json!({ "g": { "nodeId": "g", "name": "Deploy?", "type": "gate", "status": "waiting", "attempt": 1, "waitingOn": wait } });
    engine.add(run("root", json!({})));
    engine.add(run("r", json!({ "blocks": block, "parentRunId": "root", "depth": 1 })));
    host.put("r", reviewed("r", "a"));
    assert_eq!(engine.saves.get(), 0, "put is memory only");
    assert_eq!(host.get("r", "a").unwrap().question, "Is «secret:PW» safe?");
    let counts = |at: usize| {
        let run = engine.runs.borrow()[at].run.borrow().clone();
        (run.pending_gates, run.pending_person_gates)
    };
    assert_eq!((counts(0), counts(1)), ((Some(1), None), (Some(1), None)));

    let next = host.next_change("r", "a", &AbortSignal::never());
    let gate = host.escalate("r", "a", "hunter2 leaked", true).await.unwrap().unwrap();
    assert_eq!(next.await, Some(GateChange { kind: GateChangeKind::Escalated, by_decider: true }));
    assert_eq!(gate.escalation_reason.as_deref(), Some("«secret:PW» leaked"));
    assert_eq!(gate.phase_deadline_at.as_deref(), Some("2026-11-10T10:30:00.000Z"));
    assert_eq!((counts(0), counts(1)), ((Some(1), Some(1)), (Some(1), Some(1))));
    let run = engine.runs.borrow()[1].run.borrow().clone();
    let wait = run.blocks["g"].waiting_on.as_ref().and_then(WaitingOn::as_gate).unwrap().clone();
    assert_eq!((wait.phase, wait.phase_deadline_at, wait.reminders), (WorkflowGatePhase::Person, gate.phase_deadline_at.unwrap(), Some(1)));
    assert_eq!(host.waiting_gate_of("root").unwrap().gate_id, "a");
    assert_eq!((host.root_run_id("r"), host.root_run_id("gone")), ("root".to_owned(), "gone".to_owned()));

    host.cancel_all("r");
    assert_eq!((counts(0), counts(1)), ((None, None), (None, None)));
    assert_eq!(host.get("r", "a").unwrap().cancelled, Some(true));
}

/// A gate cancelled while its decision is being written is cancelled when that write fails, never waiting again.
#[rt::test]
async fn a_cancel_during_a_decision_that_is_not_saved() {
    let (engine, host) = setup();
    engine.add(run("r", json!({})));
    host.put("r", reviewed("r", "a"));
    let write = Deferred::new();
    *engine.save.borrow_mut() = Some(write.clone());
    let decider = host.clone();
    let decided = rt::spawn(async move { decider.decide_request("r", "a", choose("yes"), &CallerPrincipal::User).await });
    flush_async().await;
    host.cancel("r", "a");
    write.resolve(Some("ENOSPC".into()));
    assert_eq!(refused(decided.await), (503, WorkflowErrorCode::WorkflowsUnavailable));
    let gate = host.get("r", "a").unwrap();
    assert_eq!((gate.decision, gate.cancelled), (None, Some(true)));
    assert_eq!(engine.runs.borrow()[0].run.borrow().pending_gates, None);
}

/// What a decide call is refused with, by the state of the run, the gate and the engine.
#[rt::test]
async fn decide_refusals() {
    let (engine, host) = setup();
    engine.add(run("r", json!({})));
    host.put("r", reviewed("r", "a"));
    let you = CallerPrincipal::User;
    let escalate = DecideWorkflowGateRequest { escalate: Some(true), comment: Some("no idea".into()), ..Default::default() };
    assert_eq!(refused(host.decide_request("gone", "a", choose("yes"), &you).await), (404, WorkflowErrorCode::GateNotFound));
    assert_eq!(refused(host.decide_request("r", "b", choose("yes"), &you).await), (404, WorkflowErrorCode::GateNotFound));
    assert_eq!(refused(host.decide_request("r", "a", choose("maybe"), &you).await), (400, WorkflowErrorCode::InvalidRequest));
    assert_eq!(refused(host.decide_request("r", "a", escalate, &you).await), (400, WorkflowErrorCode::InvalidRequest));
    engine.stopped.set(true);
    assert_eq!(refused(host.decide_request("r", "a", choose("yes"), &you).await), (503, WorkflowErrorCode::EngineUnavailable));
    engine.stopped.set(false);
    engine.alive.set(false);
    assert_eq!(refused(host.decide_request("r", "a", choose("yes"), &you).await), (409, WorkflowErrorCode::RunNotActive));
    let stopped = host.escalate("r", "a", "late", false).await.unwrap_err();
    assert!(stopped.downcast_ref::<EngineStoppedError>().is_some());
}

/// A wait resumed after its deadline passed expires after the caller's own work, never within the call that started it.
#[rt::test]
async fn a_past_deadline_expires_after_the_caller() {
    let (engine, host) = setup();
    let access = engine.add(run("r", json!({})));
    let past = Some("2026-11-10T09:00:00.000Z".to_owned());
    host.put("r", WorkflowGateState { phase: WorkflowGatePhase::Person, phase_deadline_at: past, test: Some(true), ..reviewed("r", "a") });
    let waiter = host.clone();
    let ended = rt::spawn(async move { waiter.await_gate("r", "a", &AbortSignal::never()).await });
    assert_eq!(host.get("r", "a").unwrap().expired, None);
    assert!(matches!(ended.await.unwrap(), PersonGateResult::Expired { .. }));
    assert!(engine.pushed.borrow().is_empty(), "a test run's gate pushes nothing");
    assert_eq!(access.run.borrow().pending_gates, None);
}

/// `timeout.then: choice` decides as "timeout"; a choice the gate does not have expires it. Neither touches a decided gate.
#[rt::test]
async fn expire_takes_the_timeouts_choice() {
    let (engine, host) = setup();
    engine.add(run("r", json!({})));
    let then = |choice: &str| WorkflowGateTimeoutThen::Choice { choice: choice.into(), extra: Map::new() };
    host.put("r", reviewed("r", "a"));
    host.put("r", reviewed("r", "b"));
    let next = host.next_change("r", "a", &AbortSignal::never());
    let gate = host.expire("r", "a", then("no")).await.unwrap().unwrap();
    let decided_by = WorkflowGateDecidedBy { kind: WorkflowGateDecidedByKind::Timeout, label: "timeout".into(), ..Default::default() };
    assert_eq!(gate.decision, Some(WorkflowGateDecision { choice: "no".into(), decided_by, decided_at: START.into(), ..Default::default() }));
    assert_eq!(gate.expired, None);
    assert_eq!(next.await, Some(GateChange { kind: GateChangeKind::Decided, by_decider: false }));
    assert_eq!(host.expire("r", "a", then("yes")).await.unwrap(), Some(gate));
    let gone = host.expire("r", "b", then("maybe")).await.unwrap().unwrap();
    assert_eq!((gone.decision, gone.expired), (None, Some(true)));
    assert_eq!(host.expire("r", "c", then("no")).await.unwrap(), None);
}

/// A run this engine no longer holds: its decision stands; an undecided gate is over; another chat may read neither.
#[rt::test]
async fn decide_on_a_finished_run() {
    let (engine, host) = setup();
    let agent = |thread: &str| -> CallerPrincipal { rt::json::from_value(json!({ "kind": "agent", "threadId": thread, "projectPath": "/w/p" })).unwrap() };
    let decision = WorkflowGateDecision { choice: "no".into(), ..Default::default() };
    let decided = WorkflowGateState { decision: Some(decision.clone()), ..reviewed("old", "a") };
    engine.finished.borrow_mut().push(run("old", json!({ "gates": { "a": decided, "b": reviewed("old", "b") } })));
    for principal in [CallerPrincipal::User, agent("chat")] {
        let answer = host.decide_request("old", "a", choose("yes"), &principal).await.unwrap();
        assert_eq!((answer.already_decided, answer.decision), (true, Some(decision.clone())));
    }
    assert_eq!(refused(host.decide_request("old", "a", choose("yes"), &agent("other")).await), (403, WorkflowErrorCode::GateNotDecider));
    assert_eq!(refused(host.decide_request("old", "b", choose("yes"), &CallerPrincipal::User).await), (409, WorkflowErrorCode::RunNotActive));
    assert_eq!(refused(host.decide_request("old", "c", choose("yes"), &CallerPrincipal::User).await), (404, WorkflowErrorCode::GateNotFound));
}

/// The list: waiting gates of active runs, or every gate of retained ones too; oldest first, in one project.
#[rt::test]
async fn lists_gates_oldest_first() {
    let (engine, host) = setup();
    engine.add(run("r", json!({})));
    host.put("r", reviewed("r", "b"));
    let earlier = WorkflowGateState { opened_at: "2026-11-09T10:00:00.000Z".into(), cancelled: Some(true), ..reviewed("old", "a") };
    engine.finished.borrow_mut().push(run("old", json!({ "gates": { "a": earlier }, "projectPath": "/w/p/" })));
    let list = async |include_decided, project: &str| {
        let query = ListWorkflowGatesQuery { project_path: Some(project.into()), include_decided: Some(include_decided) };
        let gates = host.list(query).await.unwrap().gates;
        gates.into_iter().map(|gate| format!("{} {}", gate.gate_id, gate.workflow_name.unwrap())).collect::<Vec<_>>()
    };
    assert_eq!(list(false, "/w/x/../p").await, ["b Release"]);
    assert_eq!(list(true, "/w/p").await, ["a Release", "b Release"]);
    assert!(list(true, "/w/other").await.is_empty());
}
