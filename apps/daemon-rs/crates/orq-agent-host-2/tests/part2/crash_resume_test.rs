//! Port of apps/daemon/src/agent-host/orchestration/crash-resume.test.ts
//!
//! Crash-safe resume, headlessly. A "crash" is a host stopped with no teardown (`TestHost::stop`: the adapters close, nothing settles the
//! turn), what an OOM kill, an uncaught error or a killed tmux session leaves: a head that still reads running. The next host resumes such a turn
//! exactly as it continues a deploy's handover (the same opt-in, cursor and closed-tab rules), says so in the chat, and counts: a turn that keeps
//! taking the host down is resumed at most twice in a row, never in a loop.
use crate::support::{activities, adapter_from, command, domain_event, head_of, ingest, runtime_event, sends_of, text};
use indexmap::IndexMap;
use orq_agent_host_2::agent_host::orchestration::testing::{
    FakeThreadStore, ScriptedAdapterOptions, TestHost, TestHostOptions, TestThreadInput, create_test_host,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::continuation_prompt::is_continuation_prompt;
use orq_agent_host_support_1::agent_host::host_protocol::{
    CONTINUATION_FAILED_MESSAGE, CRASH_RESUME_LIMIT_MESSAGE, CRASH_RESUME_SUMMARY, HostThreadBox,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, AgentChatCommandName, CrashResumedTurn, ThreadSessionStatus};
use orq_api_5::api_pkg::BoxSysInfo;
use rt::Error;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn cmd() -> String {
    thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
    SEQ.set(SEQ.get() + 1);
    format!("cr-{}", SEQ.get())
}

/// A host on `store` whose turn ids start at `first_turn`.
fn host_from(first_turn: usize, store: &Rc<FakeThreadStore>, options: TestHostOptions) -> TestHost {
    let adapter = adapter_from(first_turn, ScriptedAdapterOptions::default());
    let adapters = IndexMap::from([(AgentAdapterId::Claude, adapter)]);
    create_test_host(TestHostOptions { store: Some(store.clone()), adapters, ..options })
}
fn opted(opt_in: bool) -> TestHostOptions {
    TestHostOptions { continuation_enabled: Some(Rc::new(move |_| opt_in)), ..Default::default() }
}
/// The next host's boot, for a project that opted in.
async fn boot(first_turn: usize, store: &Rc<FakeThreadStore>) -> TestHost {
    let host = host_from(first_turn, store, opted(true));
    reconcile(&host).await;
    host
}
async fn reconcile(host: &TestHost) {
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
}
async fn turn(host: &TestHost, thread_id: &str, input: &str) {
    command(host, thread_id, AgentChatCommandName::Turn, json!({ "commandId": cmd(), "input": input })).await;
    host.settle().await.unwrap();
}

/// A thread mid-turn on a host that then crashed.
async fn crashed_mid_turn() -> (TestHost, Rc<FakeThreadStore>, String) {
    let first = create_test_host(TestHostOptions::default());
    let thread_id = first.create_thread(TestThreadInput::default()).await.unwrap();
    turn(&first, &thread_id, "long job").await;
    assert_eq!(head_of(&first.store, &thread_id).session.status, ThreadSessionStatus::Running);
    first.stop().await.unwrap();
    let store = first.store.clone();
    (first, store, thread_id)
}

fn resumes_of(host: &TestHost, thread_id: &str) -> usize {
    sends_of(&host.adapter, thread_id).iter().filter(|send| is_continuation_prompt(text(&send["input"]))).count()
}
fn crash_notes(store: &FakeThreadStore, thread_id: &str) -> Vec<Value> {
    activities(store, thread_id).into_iter().filter(|activity| activity["summary"] == CRASH_RESUME_SUMMARY).collect()
}
fn resumed(turn_id: &str, attempt: i64) -> Option<CrashResumedTurn> {
    Some(CrashResumedTurn { turn_id: turn_id.to_owned(), attempt, origin: rt::Origin::new() })
}

/// a crash mid-turn: the next host resumes it once, and says the host stopped unexpectedly
#[rt::test]
async fn a_crash_mid_turn_is_resumed_once_and_said() {
    let (_, store, thread_id) = crashed_mid_turn().await;
    let next = boot(2, &store).await;

    assert_eq!(resumes_of(&next, &thread_id), 1);
    assert_eq!(next.adapter.last_start().unwrap().resume_cursor, Some(json!({ "cursor": "turn-1" })), "from the crashed turn's cursor");
    let notes = crash_notes(&store, &thread_id);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["activityKind"], "runtime.warning");
    assert_eq!(notes[0]["turnId"], "turn-1", "on the turn that was running");
    assert!(text(&notes[0]["payload"]["detail"]).contains("attempt 1 of 2"));
    let head = head_of(&store, &thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Running);
    assert_eq!(head.continue_after_restart, None, "the marker is cleared on success");
    assert_eq!(head.crash_resumed_turn, resumed("turn-2", 1), "the count rides the resumed turn");

    // Once: the same host never resumes it again.
    reconcile(&next).await;
    assert_eq!(resumes_of(&next, &thread_id), 1);
    next.stop().await.unwrap();
}

/// follows the same opt-in as a deploy's handover: an opted-out project is settled, not resumed
#[rt::test]
async fn an_opted_out_project_is_settled_not_resumed() {
    let (_, store, thread_id) = crashed_mid_turn().await;
    let next = host_from(2, &store, opted(false));
    reconcile(&next).await;
    assert_eq!(resumes_of(&next, &thread_id), 0);
    let head = head_of(&store, &thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Error);
    assert_eq!(head.session.active_turn_id, None);
    assert_eq!(head.continue_after_restart, None);
    assert_eq!(head.session.last_error.as_deref(), Some(CONTINUATION_FAILED_MESSAGE));
    assert_eq!(crash_notes(&store, &thread_id), Vec::<Value>::new());
    next.stop().await.unwrap();
}

/// a crash after the turn settled resumes nothing — even when meta.json lagged behind the log
#[rt::test]
async fn a_crash_after_the_turn_settled_resumes_nothing() {
    let first = create_test_host(opted(true));
    let store = first.store.clone();
    let thread_id = first.create_thread(TestThreadInput::default()).await.unwrap();
    turn(&first, &thread_id, "short job").await;
    let running_head = head_of(&store, &thread_id);
    // The settle ingestion writes when the turn ends on its own.
    let settled = json!({ "session": { "status": "ready", "activeTurnId": null }, "turn": { "turnId": "turn-1" } });
    ingest(&first, &thread_id, "done", "thread.session-set", settled).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    assert_ne!(head_of(&store, &thread_id).session.status, ThreadSessionStatus::Running, "the turn settled before the crash");
    let log_length = store.logs.borrow()[&thread_id].len();

    let next = boot(2, &store).await;
    assert_eq!(resumes_of(&next, &thread_id), 0);
    assert_eq!(crash_notes(&store, &thread_id), Vec::<Value>::new());
    next.stop().await.unwrap();

    // The log is the record: a head written before the settle reached it still resumes nothing.
    store.heads.borrow_mut().insert(thread_id.clone(), running_head);
    let third = boot(3, &store).await;
    assert_eq!(resumes_of(&third, &thread_id), 0);
    assert_eq!(crash_notes(&store, &thread_id), Vec::<Value>::new());
    assert!(store.logs.borrow()[&thread_id].len() >= log_length);
    third.stop().await.unwrap();
}

/// a host that keeps dying during the resumed turn: resumed twice, then settled — no loop
#[rt::test]
async fn a_host_that_keeps_dying_resumes_twice_then_settles() {
    let (_, store, thread_id) = crashed_mid_turn().await;
    let second = boot(2, &store).await;
    assert_eq!(resumes_of(&second, &thread_id), 1);
    second.stop().await.unwrap(); // crash during the first resume's turn

    let third = boot(3, &store).await;
    assert_eq!(resumes_of(&third, &thread_id), 1, "the second attempt");
    assert_eq!(head_of(&store, &thread_id).crash_resumed_turn, resumed("turn-3", 2));
    let last_note = crash_notes(&store, &thread_id).pop().unwrap();
    assert!(text(&last_note["payload"]["detail"]).contains("attempt 2 of 2"));
    third.stop().await.unwrap(); // and again

    let fourth = boot(4, &store).await;
    assert_eq!(resumes_of(&fourth, &thread_id), 0, "not a third time");
    let head = head_of(&store, &thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Error);
    assert_eq!(head.session.last_error.as_deref(), Some(CRASH_RESUME_LIMIT_MESSAGE));
    assert_eq!(head.crash_resumed_turn, None);
    assert_eq!(head.continue_after_restart, None);
    assert_eq!(crash_notes(&store, &thread_id).len(), 2);
    fourth.stop().await.unwrap();

    // Settled for good: a later host does nothing.
    let fifth = boot(5, &store).await;
    assert_eq!(resumes_of(&fifth, &thread_id), 0);
    fifth.stop().await.unwrap();
}

/// a host that dies between preparing the resume and sending it counts that attempt too
#[rt::test]
async fn a_host_that_dies_before_sending_the_resume_counts_that_attempt() {
    let (_, store, thread_id) = crashed_mid_turn().await;
    for attempt in 1..=2 {
        let dying = host_from(attempt + 1, &store, opted(true));
        // The host dies the moment the provider is asked: what is on disk then is all the next host finds, restored after this host's own failure
        // handling ran.
        let on_disk = Rc::new(RefCell::new(None));
        let (disk, taken, id) = (store.clone(), on_disk.clone(), thread_id.clone());
        dying.adapter.overrides.start_session.set(Rc::new(move |_| {
            *taken.borrow_mut() = Some((
                disk.heads.borrow().get(&id).cloned(),
                disk.logs.borrow()[&id].clone(),
                disk.bindings.borrow().get(&id).cloned(),
                disk.snapshots.borrow().get(&id).cloned(),
            ));
            rt::Promise::resolved(Err(Error::new("the host died here")))
        }));
        reconcile(&dying).await;
        dying.stop().await.unwrap();
        let (head, log, binding, snapshot) = on_disk.take().expect("the provider was asked");
        match snapshot {
            None => store.snapshots.borrow_mut().shift_remove(&thread_id),
            Some(snapshot) => store.snapshots.borrow_mut().insert(thread_id.clone(), snapshot),
        };
        store.heads.borrow_mut().insert(thread_id.clone(), head.unwrap());
        store.logs.borrow_mut().insert(thread_id.clone(), log);
        store.bindings.borrow_mut().insert(thread_id.clone(), binding.unwrap());
        let marker = head_of(&store, &thread_id).continue_after_restart.expect("a prepared marker");
        assert_eq!((marker.prepared, marker.crash_attempt), (Some(true), Some(attempt as i64)), "the prepared marker carries its attempt");
    }
    let last = boot(4, &store).await;
    assert_eq!(resumes_of(&last, &thread_id), 0);
    assert_eq!(head_of(&store, &thread_id).session.last_error.as_deref(), Some(CRASH_RESUME_LIMIT_MESSAGE));
    last.stop().await.unwrap();
}

/// the count starts over once a resumed turn ends on its own
#[rt::test]
async fn the_count_starts_over_once_a_resumed_turn_ends() {
    let (_, store, thread_id) = crashed_mid_turn().await;
    let second = host_from(2, &store, opted(true));
    let consumed = second.orchestrator.consume(second.adapter.clone());
    reconcile(&second).await;
    assert_eq!(head_of(&store, &thread_id).crash_resumed_turn, resumed("turn-2", 1));
    second.adapter.emit(runtime_event(json!({
        "eventId": "done-2", "threadId": thread_id, "turnId": "turn-2", "createdAt": second.clock.now_iso(),
        "type": "turn.completed", "payload": { "state": "completed" }
    })));
    second.settle().await.unwrap();
    assert_eq!(head_of(&store, &thread_id).crash_resumed_turn, None, "cleared when the resumed turn ends");
    second.adapter.close();
    consumed.await;
    second.stop().await.unwrap();
}

/// a thread closed or deleted while the host was down is settled, never resumed
#[rt::test]
async fn a_thread_closed_while_the_host_was_down_is_settled() {
    let (_, store, thread_id) = crashed_mid_turn().await;
    let closed = thread_id.clone();
    let next = host_from(2, &store, TestHostOptions { is_thread_closed: Some(Rc::new(move |id| id == closed)), ..opted(true) });
    reconcile(&next).await;
    assert_eq!(resumes_of(&next, &thread_id), 0);
    assert_eq!(head_of(&store, &thread_id).session.status, ThreadSessionStatus::Error);
    assert_eq!(crash_notes(&store, &thread_id), Vec::<Value>::new());
    next.stop().await.unwrap();
}

/// a newer message the user sent wins: the older running turn is not resumed in its place
#[rt::test]
async fn a_newer_message_wins_over_the_older_running_turn() {
    let (first, store, thread_id) = crashed_mid_turn().await;
    // The log as the crash left it: a turn requested after the running one.
    for (kind, payload) in [
        ("thread.message-sent", json!({ "messageId": "user:newer", "role": "user", "text": "do this instead", "streaming": false, "turnId": null })),
        ("thread.turn-start-requested", json!({ "turnId": null, "messageId": "user:newer", "interactionMode": "default" })),
    ] {
        let mut logs = store.logs.borrow_mut();
        let seq = logs[&thread_id].len() as i64 + 1;
        let mut event = domain_event(&format!("newer-{seq}"), &thread_id, &first.clock.now_iso(), kind, payload);
        event.base.seq = seq;
        logs[&thread_id].push(Rc::new(event));
    }
    let next = boot(2, &store).await;
    assert_eq!(resumes_of(&next, &thread_id), 0, "turn-1 is never continued over the newer message");
    assert_eq!(crash_notes(&store, &thread_id), Vec::<Value>::new());
    next.stop().await.unwrap();
}

/// a box thread resumes in its box
#[rt::test]
async fn a_box_thread_resumes_in_its_box() {
    let box_ = HostThreadBox { box_id: "box-1".to_owned(), socket_path: "/run/box-1.sock".to_owned(), ..Default::default() };
    let first = create_test_host(TestHostOptions::default());
    let thread_id = first.create_thread(TestThreadInput::default()).await.unwrap();
    first.launch_configs.entries.borrow_mut().entry(thread_id.clone()).or_default().box_ = Some(box_.clone());
    turn(&first, &thread_id, "long job").await;
    first.stop().await.unwrap();

    let next = host_from(2, &first.store, TestHostOptions { launch_configs: Some(first.launch_configs.clone()), ..opted(true) });
    reconcile(&next).await;
    assert_eq!(resumes_of(&next, &thread_id), 1);
    assert_eq!(next.adapter.last_start().unwrap().box_, Some(box_), "the session starts in the thread's box");
    next.stop().await.unwrap();
}

/// a box thread whose launch.json is lost is refused, not started or forked on this machine
#[rt::test]
async fn a_box_thread_that_lost_its_box_is_refused() {
    let sys = BoxSysInfo { home: "/root".to_owned(), agent_path: "/usr/local/bin/orq-agent".to_owned(), ..Default::default() };
    let box_ = HostThreadBox { box_id: "box-1".to_owned(), socket_path: "/run/box-1.sock".to_owned(), sys, ..Default::default() };
    let first = create_test_host(TestHostOptions::default());
    let thread_id = first.create_thread(TestThreadInput { box_: Some(box_), ..Default::default() }).await.unwrap();
    assert_eq!(head_of(&first.store, &thread_id).box_id.as_deref(), Some("box-1"), "the log names the box");
    first.stop().await.unwrap();
    first.launch_configs.entries.borrow_mut().shift_remove(&thread_id);

    let options = TestHostOptions { store: Some(first.store.clone()), launch_configs: Some(first.launch_configs.clone()), ..Default::default() };
    let next = create_test_host(options);
    turn(&next, &thread_id, "after the restart").await;
    assert!(next.adapter.last_start().is_none(), "no provider child was started");
    let last_error = head_of(&next.store, &thread_id).session.last_error.unwrap_or_default();
    assert!(last_error.contains("runs in a box"), "{last_error}");
    let fork = json!({
        "threadId": "child", "projectPath": "/work/project", "cwd": "/work/project", "title": "Fork", "refId": "claude", "accountId": "acc1",
        "home": "account", "fork": {},
    });
    let refused = next.orchestrator.fork_thread(&thread_id, serde_json::from_value(fork).unwrap()).await.unwrap_err();
    assert!(refused.to_string().contains("box the parent chat runs in"), "{refused}");
    next.stop().await.unwrap();
}

/// a deploy's handover is not a crash: no note, no count
#[rt::test]
async fn a_deploys_handover_is_not_a_crash() {
    let first = create_test_host(opted(true));
    let store = first.store.clone();
    let thread_id = first.create_thread(TestThreadInput::default()).await.unwrap();
    turn(&first, &thread_id, "long job").await;
    assert_eq!(first.orchestrator.mark_threads_for_continuation().await.unwrap(), [thread_id.clone()]);
    first.stop().await.unwrap(); // the teardown wrote nothing: the marker names the running turn

    let next = host_from(2, &store, opted(false));
    reconcile(&next).await;
    assert_eq!(resumes_of(&next, &thread_id), 1, "the marker alone decides, as before");
    assert_eq!(crash_notes(&store, &thread_id), Vec::<Value>::new());
    assert_eq!(head_of(&store, &thread_id).crash_resumed_turn, None);
    next.stop().await.unwrap();
}
