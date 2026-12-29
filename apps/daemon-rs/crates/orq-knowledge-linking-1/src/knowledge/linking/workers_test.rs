//! Port of apps/daemon/src/knowledge/linking/workers.test.ts
use super::super::inbox::{InboxBrokerOptions, SessionBudget};
use super::super::testing::{
    FakeAccountBehaviour, FakeCoolDown, FakeWorkerMode, FakeWorkerPort, FakeWorkerPortOptions, FakeWorkerSession, MykgTaskInput, write_mykg_task,
};
use super::*;
use orq_api_5::api_pkg::{KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, KnowledgeWorkerTask};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async, flush_async_rounds};
use rt::testing::{TempDir, temp_dir};

type EventWaiters = Rc<RefCell<Vec<(EventIs, Deferred<WorkerPoolEvent>)>>>;
type EventIs = Rc<dyn Fn(&WorkerPoolEvent) -> bool>;

struct Harness {
    dir: TempDir,
    clock: Rc<FakeClock>,
    broker: Rc<InboxBroker>,
    port: Rc<FakeWorkerPort>,
    pool: Rc<WorkerPool>,
    events: Rc<RefCell<Vec<WorkerPoolEvent>>>,
    waiters: EventWaiters,
    added: Cell<usize>,
}

struct Setup {
    accounts: Vec<&'static str>,
    behaviour: Vec<(&'static str, FakeAccountBehaviour)>,
    concurrency: i64,
    budget: Option<SessionBudget>,
    mode: FakeWorkerMode,
}
impl Default for Setup {
    fn default() -> Self {
        Self { accounts: vec!["a1", "a2"], behaviour: Vec::new(), concurrency: 2, budget: None, mode: FakeWorkerMode::Auto }
    }
}
fn manual(concurrency: i64) -> Setup {
    Setup { mode: FakeWorkerMode::Manual, concurrency, ..Setup::default() }
}

async fn harness(setup: Setup) -> Harness {
    let dir = temp_dir("orq-workers-");
    let clock = FakeClock::starting_at("2026-10-23T10:00:00.000Z");
    let broker = InboxBroker::new(InboxBrokerOptions { watch: Some(None), budget: setup.budget, ..InboxBrokerOptions::new(clock.clone()) });
    broker.attach(dir.path()).await.unwrap();
    let port = FakeWorkerPort::new(
        setup.accounts.into_iter().map(str::to_owned).collect(),
        {
            let clock = clock.clone();
            Rc::new(move || clock.now())
        },
        FakeWorkerPortOptions {
            behaviour: setup.behaviour.into_iter().map(|(account, behaviour)| (account.to_owned(), behaviour)).collect(),
            ..FakeWorkerPortOptions::default()
        },
    );
    port.mode.set(setup.mode);
    port.broker.replace(Some({
        let broker = broker.clone();
        Rc::new(move || Some(broker.clone()))
    }));
    let events: Rc<RefCell<Vec<WorkerPoolEvent>>> = Rc::default();
    let waiters: EventWaiters = Rc::default();
    let on_event = {
        let (events, waiters) = (events.clone(), waiters.clone());
        move |event: WorkerPoolEvent| {
            events.borrow_mut().push(event.clone());
            waiters.borrow_mut().retain(|(is, seen)| !is(&event) || !seen.resolve(event.clone()));
        }
    };
    let pool = WorkerPool::new(WorkerPoolOptions {
        port: port.clone(),
        broker: broker.clone(),
        run_id: "kr_1".to_owned(),
        concurrency: setup.concurrency,
        clock: clock.clone(),
        on_event: Rc::new(on_event),
        logger: None,
    });
    Harness { dir, clock, broker, port, pool, events, waiters, added: Cell::new(0) }
}

impl Harness {
    async fn add_tasks(&self, count: usize) -> Vec<String> {
        let mut ids = Vec::new();
        for _ in 0..count {
            let n = self.added.replace(self.added.get() + 1);
            let task = MykgTaskInput {
                system: "SYSTEM",
                user: &format!("FILE ke_{n}.md\nbody"),
                step: "pass2",
                context: &format!("pass2 {n}"),
                created_at: &format!("2026-10-23T10:00:{n:02}Z"),
            };
            ids.push(write_mykg_task(&self.dir.join("agent_inbox"), task).await.unwrap());
        }
        self.broker.rescan().await.unwrap();
        ids
    }
    /// Resolves once a pool event matches (event-driven).
    async fn until_event(&self, is: impl Fn(&WorkerPoolEvent) -> bool + 'static) -> WorkerPoolEvent {
        let seen = self.events.borrow().iter().find(|event| is(event)).cloned();
        if let Some(seen) = seen {
            return seen;
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push((Rc::new(is), waiter.clone()));
        waiter.promise().await
    }
    /// Once the chat's last record is there: its state.
    async fn until_ended(&self, session_id: &str) -> KnowledgeWorkerRecordState {
        let id = session_id.to_owned();
        let ended = move |event: &WorkerPoolEvent| {
            matches!(event, WorkerPoolEvent::Worker { record } if record.session_id == id && record.state != KnowledgeWorkerRecordState::Running)
        };
        match self.until_event(ended).await {
            WorkerPoolEvent::Worker { record } => record.state,
            other => panic!("{other:?}"),
        }
    }
    /// Lets the fake chats answer `count` tasks, then ends the run so parked calls return.
    async fn drain(&self, count: i64) {
        self.until_answered(count).await;
        self.broker.finish(KnowledgeWorkerDoneReason::RunFinished);
        self.pool.settle(60_000).await;
        flush_async_rounds(10).await;
    }
    /// Resolves once the broker accepted `count` answers (event-driven).
    async fn until_answered(&self, count: i64) {
        if self.broker.counts().answered >= count {
            return;
        }
        let enough = Deferred::new();
        let promise = enough.promise();
        let broker = Rc::downgrade(&self.broker);
        let listening = self.broker.events.answered.on(move |_| {
            if broker.upgrade().is_some_and(|broker| broker.counts().answered >= count) {
                enough.resolve(());
            }
        });
        promise.await;
        listening.off();
    }
    fn sessions(&self) -> Vec<Rc<FakeWorkerSession>> {
        self.port.sessions.borrow().clone()
    }
    async fn next(&self, session_id: &str) -> KnowledgeWorkerTask {
        match self.broker.next(session_id, None).await.unwrap() {
            KnowledgeWorkerNextResponse::Task { task } => task,
            done => panic!("expected a task, got {done:?}"),
        }
    }
    /// `(session, in, out)` of every tokens event.
    fn tokens(&self) -> Vec<(String, i64, i64)> {
        let tokens = |event: &WorkerPoolEvent| match event {
            WorkerPoolEvent::Tokens { session_id, tokens } => Some((session_id.clone(), tokens.r#in, tokens.out)),
            _ => None,
        };
        self.events.borrow().iter().filter_map(tokens).collect()
    }
    fn errors(&self) -> Vec<String> {
        let message = |event: &WorkerPoolEvent| match event {
            WorkerPoolEvent::Error { message } => Some(message.clone()),
            _ => None,
        };
        self.events.borrow().iter().filter_map(message).collect()
    }
    /// The records of one chat's worker events.
    fn records(&self, session_id: Option<&str>) -> Vec<KnowledgeWorkerRecord> {
        let record = |event: &WorkerPoolEvent| match event {
            WorkerPoolEvent::Worker { record } if session_id.is_none_or(|id| record.session_id == id) => Some(record.clone()),
            _ => None,
        };
        self.events.borrow().iter().filter_map(record).collect()
    }
    fn calls_of(&self, session_id: &str) -> Vec<String> {
        let of = format!(":{session_id}");
        self.port.calls.borrow().iter().filter(|call| call.ends_with(&of)).cloned().collect()
    }
}

fn limited_after_one(resets_at: &str) -> FakeAccountBehaviour {
    FakeAccountBehaviour { limit_after: Some(1), resets_at: Some(resets_at.to_owned()), invalid_first: false }
}
fn answered(h: &Harness) -> Vec<usize> {
    h.sessions().iter().map(|session| session.answered.borrow().len()).collect()
}

/// starts chats only for tasks no chat will take, up to the concurrency
#[rt::test]
async fn starts_chats_only_for_tasks_no_chat_will_take() {
    let h = harness(manual(2)).await;
    h.pool.reconcile();
    flush_async().await;
    assert_eq!(h.sessions().len(), 0, "an empty inbox costs nothing");
    h.add_tasks(1).await;
    flush_async().await;
    assert_eq!(h.sessions().len(), 1, "one task, one chat");
    h.add_tasks(4).await;
    flush_async().await;
    assert_eq!(h.sessions().len(), 2, "never more than the concurrency");
    assert!(h.records(None).iter().map(|record| record.state).eq([KnowledgeWorkerRecordState::Running; 2]));
}

/// tells each pick how many chats every account already runs or starts, a burst of starts included
#[rt::test]
async fn tells_each_pick_how_busy_the_accounts_are() {
    let h = harness(manual(3)).await;
    h.add_tasks(3).await;
    flush_async().await;
    assert_eq!(h.sessions().len(), 3);
    let busy = |count: Option<i64>| count.map(|count| ("a1".to_owned(), count)).into_iter().collect::<IndexMap<_, _>>();
    assert_eq!(*h.port.busy_seen.borrow(), [busy(None), busy(Some(1)), busy(Some(2))]);
    let first = h.sessions()[0].clone();
    first.end(WorkerOutcome::Done);
    h.until_ended(&first.id).await;
    h.add_tasks(1).await;
    flush_async().await;
    assert_eq!(h.port.busy_seen.borrow().last(), Some(&busy(Some(2))), "an ended chat no longer counts");
}

/// answers every task, retiring each chat at its budget and starting a fresh one while tasks remain
#[rt::test]
async fn answers_every_task_with_fresh_chats() {
    let h = harness(Setup { concurrency: 1, budget: Some(SessionBudget { tasks: 2, tokens: 1_000_000 }), ..Setup::default() }).await;
    h.add_tasks(5).await;
    h.drain(5).await;
    assert_eq!(h.broker.counts().answered, 5);
    assert_eq!(answered(&h), [2, 2, 1]);
    let sessions = h.sessions();
    assert!(sessions.iter().all(|session| session.stopped.get() == Some(false)), "a chat that ended its turn is closed, not interrupted");
    // Instructions once per chat.
    assert_eq!(*sessions[0].seen_instructions.borrow(), [Some("SYSTEM".to_owned()), None]);
    assert_eq!(*sessions[1].seen_instructions.borrow(), [Some("SYSTEM".to_owned()), None]);
    assert_eq!(h.tokens().len(), 3);
    assert_eq!(h.pool.size(), 0);
}

/// reads each chat's usage BEFORE stopping it (stopping deletes the chat and its usage): tokens are counted
#[rt::test]
async fn reads_usage_before_stopping() {
    let h = harness(Setup { concurrency: 1, budget: Some(SessionBudget { tasks: 2, tokens: 1_000_000 }), ..Setup::default() }).await;
    h.add_tasks(3).await;
    h.drain(3).await;
    assert_eq!(h.tokens(), [("w1".to_owned(), 2000, 200), ("w2".to_owned(), 1000, 100)]);
    for session in h.sessions() {
        let calls = h.port.calls.borrow();
        let at = |call: &str| calls.iter().position(|seen| *seen == format!("{call}:{}", session.id));
        assert!(at("usage").is_some() && at("usage") < at("stop"), "usage read before stop for {}: {}", session.id, calls.join(", "));
    }
}

/// stop() interrupts a working chat's turn and lets it end before reading its usage: the last turn's tokens count
#[rt::test]
async fn stop_lets_the_running_turn_end_before_reading_usage() {
    let h = harness(manual(1)).await;
    h.add_tasks(1).await;
    flush_async().await;
    let chat = h.sessions()[0].clone();
    chat.answered.borrow_mut().push("earlier-task".to_owned());
    chat.running_turn.set(Some(KnowledgeTokenCount { r#in: 500, out: 50 })); // reported only once the turn ends
    h.pool.stop().await;
    assert_eq!(h.tokens(), [(chat.id.clone(), 1500, 150)]);
    assert_eq!(
        h.calls_of(&chat.id),
        [format!("interrupt:{}", chat.id), format!("usage:{}", chat.id), format!("stop:{}", chat.id)],
        "interrupt (and its turn ended), then usage, then close"
    );
}

/// a chat that failed mid-turn is interrupted before its usage is read; one that finished is not interrupted
#[rt::test]
async fn a_failed_chat_is_interrupted_before_its_usage_is_read() {
    let h = harness(manual(1)).await;
    h.add_tasks(2).await;
    flush_async().await;
    let failing = h.sessions()[0].clone();
    failing.running_turn.set(Some(KnowledgeTokenCount { r#in: 300, out: 30 }));
    failing.end(WorkerOutcome::Failed { message: "crashed".to_owned() });
    assert_eq!(h.until_ended(&failing.id).await, KnowledgeWorkerRecordState::Failed);
    assert!(h.tokens().iter().filter(|(id, ..)| *id == failing.id).map(|(_, tokens_in, _)| *tokens_in).eq([300]));
    assert_eq!(h.calls_of(&failing.id), [format!("interrupt:{}", failing.id), format!("usage:{}", failing.id), format!("stop:{}", failing.id)]);
    flush_async().await;
    let done = h.sessions()[1].clone();
    done.end(WorkerOutcome::Done);
    assert_eq!(h.until_ended(&done.id).await, KnowledgeWorkerRecordState::Done);
    assert_eq!(h.calls_of(&done.id), [format!("usage:{}", done.id), format!("stop:{}", done.id)]);
    h.pool.stop().await;
}

/// a usage limit cools the account down and fails over to another account
#[rt::test]
async fn a_usage_limit_fails_over_to_another_account() {
    let resets_at = "2026-10-23T15:00:00.000Z";
    let h = harness(Setup { concurrency: 1, behaviour: vec![("a1", limited_after_one(resets_at))], ..Setup::default() }).await;
    h.add_tasks(3).await;
    h.drain(3).await;
    assert_eq!(*h.port.cool_downs.borrow(), [FakeCoolDown { account_id: "a1".to_owned(), resets_at: Some(resets_at.to_owned()) }]);
    let sessions = h.sessions();
    assert!(sessions.iter().map(|session| session.account_id.as_str()).eq(["a1", "a2"]));
    assert_eq!(answered(&h), [1, 2]);
    assert_eq!(sessions[0].stopped.get(), Some(true), "the limited chat is interrupted and closed");
    assert_eq!(h.broker.counts().answered, 3, "the task it held went to the next chat");
}

fn one_limited_account() -> Setup {
    let behaviour = vec![("a1", limited_after_one("2026-10-23T11:00:00.000Z"))];
    Setup { concurrency: 1, accounts: vec!["a1"], behaviour, ..Setup::default() }
}

/// pauses with resumesAt when every account is limited, and resumes at the reset
#[rt::test]
async fn pauses_when_every_account_is_limited_and_resumes() {
    let h = harness(one_limited_account()).await;
    h.add_tasks(2).await;
    let paused = h.until_event(|event| matches!(event, WorkerPoolEvent::Paused(_))).await;
    let expected = WorkerPause {
        reason: WorkerPauseReason::UsageLimit,
        resumes_at: Some("2026-10-23T11:00:00.000Z".to_owned()),
        message: "Every account is at its limit.".to_owned(),
    };
    assert_eq!(paused, WorkerPoolEvent::Paused(expected));
    assert!(h.pool.is_paused());
    assert_eq!(h.sessions().len(), 1);
    h.port.behaviour.borrow_mut().insert("a1".to_owned(), FakeAccountBehaviour::default());
    h.clock.advance(60 * 60_000).await;
    h.until_event(|event| *event == WorkerPoolEvent::Resumed).await;
    h.drain(2).await;
    assert_eq!(h.sessions().len(), 2);
    assert_eq!(h.broker.counts().answered, 2);
}

/// a run that ends while the pool is paused leaves no timer behind
#[rt::test]
async fn a_run_that_ends_while_paused_leaves_no_timer() {
    let h = harness(one_limited_account()).await;
    h.add_tasks(2).await;
    h.until_event(|event| matches!(event, WorkerPoolEvent::Paused(_))).await;
    flush_async_rounds(10).await;
    h.broker.finish(KnowledgeWorkerDoneReason::RunFinished);
    h.pool.settle(60_000).await;
    let after = h.events.borrow().len();
    h.clock.advance(2 * 60 * 60_000).await;
    flush_async_rounds(10).await;
    assert_eq!(h.events.borrow()[after..], [], "no resume (or anything else) after the run ended");
}

/// says no-account when there is no Claude account at all
#[rt::test]
async fn says_no_account_when_there_is_none() {
    let h = harness(Setup { concurrency: 1, accounts: Vec::new(), ..Setup::default() }).await;
    h.add_tasks(1).await;
    flush_async().await;
    let expected = WorkerPause { reason: WorkerPauseReason::NoAccount, resumes_at: None, message: "No Claude account.".to_owned() };
    assert_eq!(h.events.borrow().last(), Some(&WorkerPoolEvent::Paused(expected)));
}

/// a chat that fails mid-task has its lease reassigned to a new chat
#[rt::test]
async fn a_failed_chats_task_goes_to_a_new_chat() {
    let h = harness(manual(1)).await;
    let ids = h.add_tasks(1).await;
    flush_async().await;
    let first = h.sessions()[0].clone();
    assert_eq!(h.next(&first.id).await.task_id, ids[0]);
    first.end(WorkerOutcome::Failed { message: "the CLI crashed".to_owned() });
    flush_async_rounds(20).await;
    assert_eq!(h.sessions().len(), 2, "a replacement chat starts for the released task");
    assert_eq!(h.next(&h.sessions()[1].id).await.task_id, ids[0]);
}

/// chats that end their turn while holding a task count as failures: no endless restarts on a task nobody answers
#[rt::test]
async fn chats_that_give_up_on_their_task_count_as_failures() {
    let h = harness(manual(1)).await;
    let ids = h.add_tasks(1).await;
    for round in 0..6 {
        flush_async_rounds(20).await;
        let Some(chat) = h.sessions().get(round).cloned() else { break };
        assert_eq!(h.next(&chat.id).await.task_id, ids[0]);
        // The chat gives up on it (it ends its turn without submitting).
        chat.end(WorkerOutcome::Done);
    }
    flush_async_rounds(20).await;
    assert_eq!(h.sessions().len(), 3, "three chats tried it, no fourth is started");
    assert_eq!(h.errors(), ["Worker chats keep ending without answering their task."]);
}

/// an answer restarts the streak, even from a chat that keeps running: give-ups between answers never end the run
#[rt::test]
async fn an_answer_restarts_the_streak() {
    let h = harness(manual(2)).await;
    let ids = h.add_tasks(5).await;
    let hard = &ids[0];
    flush_async_rounds(20).await;
    let mut giver = h.sessions()[0].clone();
    let steady = h.sessions()[1].clone();
    h.next(&giver.id).await;
    let mut held = h.next(&steady.id).await;
    for _ in 0..3 {
        // The steady chat answers and goes on; then the chat on the hard task gives up on it.
        let submitted = h.broker.submit(&steady.id, &held.task_id, "{}", None).await.unwrap();
        let KnowledgeWorkerSubmitResponse::Accepted { next: KnowledgeWorkerNextResponse::Task { task } } = submitted else {
            panic!("expected the next task, got {submitted:?}");
        };
        held = task;
        giver.end(WorkerOutcome::Done);
        flush_async_rounds(20).await;
        giver = h.sessions().last().unwrap().clone();
        assert_eq!(h.next(&giver.id).await.task_id, *hard);
    }
    assert!(h.errors().is_empty(), "three chats gave up, but never three in a row");
    assert_eq!(h.sessions().len(), 5);
}

/// gives up with an error after repeated start failures
#[rt::test]
async fn gives_up_after_repeated_start_failures() {
    let h = harness(Setup { concurrency: 1, ..Setup::default() }).await;
    h.port.fail_starts.set(5);
    h.add_tasks(1).await;
    h.clock.advance(60_000).await;
    assert_eq!(h.errors(), ["Worker chats could not be started: create refused"]);
}

/// a fatal start error (the profile cannot be prepared) stops the pool at once
#[rt::test]
async fn a_fatal_start_error_stops_the_pool() {
    let h = harness(Setup { concurrency: 1, ..Setup::default() }).await;
    let message = "The Knowledge indexer profile could not be prepared: disk full";
    h.port.start_error.replace(Some(WorkerStartError::new(message, true).into()));
    h.add_tasks(1).await;
    flush_async().await;
    assert_eq!(h.events.borrow().last(), Some(&WorkerPoolEvent::Error { message: message.to_owned() }));
}

/// stop() interrupts and closes every chat
#[rt::test]
async fn stop_interrupts_and_closes_every_chat() {
    let h = harness(manual(2)).await;
    h.add_tasks(2).await;
    flush_async().await;
    h.pool.stop().await;
    assert!(h.sessions().iter().map(|session| session.stopped.get()).eq([Some(true); 2]));
    assert_eq!(h.pool.size(), 0);
}

/// settle() ends with a chat whose start finishes after stop(), not at its timeout
#[rt::test]
async fn settle_ends_with_a_chat_that_starts_after_stop() {
    let h = harness(manual(1)).await;
    let created = Deferred::new();
    h.port.start_gate.replace(Some(created.clone()));
    h.add_tasks(1).await;
    flush_async().await;
    h.pool.stop().await;
    let ended = Deferred::new();
    h.port.interrupt_gate.replace(Some(ended.clone()));
    let settled = Rc::new(Cell::new(0));
    let settle = || {
        let (settling, settled) = (h.pool.settle(120_000), settled.clone());
        rt::spawn(async move {
            settling.await;
            settled.set(settled.get() + 1);
        })
        .detach();
    };
    settle();
    created.resolve(());
    flush_async_rounds(20).await;
    settle();
    flush_async_rounds(20).await;
    assert_eq!(settled.get(), 0, "the late chat is still being closed");
    ended.resolve(());
    flush_async_rounds(20).await;
    assert_eq!(h.sessions()[0].stopped.get(), Some(true), "the late chat is closed");
    assert_eq!(settled.get(), 2, "no clock time passed");
}

/// A chat on a1 that a previous daemon left running.
fn record(session_id: &str, run_id: &str, tasks: i64) -> KnowledgeWorkerRecord {
    KnowledgeWorkerRecord {
        session_id: session_id.to_owned(),
        account_id: "a1".to_owned(),
        run_id: run_id.to_owned(),
        state: KnowledgeWorkerRecordState::Running,
        tasks,
        started_at: "t".to_owned(),
        finished_at: None,
        extra: Map::new(),
    }
}

/// adopts a chat from before a restart that still works, and closes one that does not
#[rt::test]
async fn adopts_a_chat_from_before_a_restart() {
    let h = harness(Setup::default()).await;
    h.port.running.borrow_mut().insert("old-1".to_owned());
    h.pool.adopt(&[record("old-1", "kr_1", 0), record("old-2", "kr_1", 3), record("other-run", "kr_0", 0)]).await;
    h.add_tasks(1).await;
    h.drain(1).await;
    let sessions = h.sessions();
    assert_eq!(sessions.len(), 1, "no new chat beside the adopted one");
    assert!(sessions[0].id == "old-1" && answered(&h) == [1], "the adopted chat picked the task up");
    assert!(h.records(Some("old-2")).iter().map(|record| record.state).eq([KnowledgeWorkerRecordState::Done]));
}

/// keeps an adopted chat whose state cannot be read, and cools its account down when it hits its limit
#[rt::test]
async fn keeps_an_adopted_chat_whose_state_cannot_be_read() {
    let h = harness(manual(1)).await;
    h.port.unreadable.set(true);
    h.pool.adopt(&[record("old-1", "kr_1", 0)]).await;
    assert!(h.port.calls.borrow().is_empty(), "neither read nor closed");
    h.add_tasks(1).await;
    flush_async_rounds(20).await;
    let resets_at = Some("2026-10-23T15:00:00.000Z".to_owned());
    let limit = WorkerLimit { reason: AccountCooldownReason::UsageLimit, resets_at: resets_at.clone(), message: "You've hit your limit".to_owned() };
    h.sessions()[0].end(WorkerOutcome::Limit(limit));
    flush_async_rounds(20).await;
    assert_eq!(*h.port.cool_downs.borrow(), [FakeCoolDown { account_id: "a1".to_owned(), resets_at }]);
    assert!(h.sessions()[1..].iter().map(|session| session.account_id.as_str()).eq(["a2"]), "another account takes over");
}
