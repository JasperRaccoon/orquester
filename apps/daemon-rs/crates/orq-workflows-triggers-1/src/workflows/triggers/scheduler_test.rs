//! Port of apps/daemon/src/workflows/triggers/scheduler.test.ts
use super::*;
use crate::workflows::triggers::test_support::{FakeHost, MemoryState, advance, fake_host, memory_state, node, silent_logger, workflow};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{Workflow, WorkflowNode};
use orq_workflows_2::workflows::state_store::WorkflowStateStoreOptions;
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use rt::fs::sync as fs_sync;
use rt::json::{self, Value};
use rt::testing::temp_dir;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

fn schedule(id: &str, cron: &str, preset: Value) -> WorkflowNode {
    node(id, WorkflowNodeType::TriggerSchedule, json!({ "preset": preset, "cron": cron }), None)
}

fn every_15() -> Vec<Rc<Workflow>> {
    vec![workflow("wf", vec![schedule("s1", "*/15 * * * *", json!({ "kind": "minutes", "every": 15 }))], None)]
}

struct Setup {
    clock: Rc<ManualClock>,
    host: Rc<FakeHost>,
    state: MemoryState,
    scheduler: Rc<Scheduler>,
}
impl Setup {
    async fn run(&self, ms: i64) {
        advance(&self.clock, async || self.scheduler.idle().await, ms).await;
    }
    fn next_run_at(&self) -> Option<String> {
        self.scheduler.trigger_state("wf", "s1").unwrap().next_run_at
    }
}

fn setup(start: &str, workflows: Vec<Rc<Workflow>>) -> Setup {
    let (clock, host, state) = (ManualClock::starting_at(start), fake_host(workflows), memory_state());
    let scheduler =
        create_scheduler(SchedulerDeps { host: host.clone(), state: state.clone(), clock: clock.clone(), logger: silent_logger() });
    Setup { clock, host, state, scheduler }
}

fn state_of(next_run_at: Option<&str>, last_fired_at: Option<&str>) -> Option<ScheduleTriggerState> {
    Some(ScheduleTriggerState { next_run_at: next_run_at.map(str::to_owned), last_fired_at: last_fired_at.map(str::to_owned) })
}

fn cursor(next_run_at: &str, last_fired_at: Option<&str>) -> ScheduleCursor {
    ScheduleCursor {
        cron: "*/15 * * * *".into(),
        timezone: "UTC".into(),
        next_run_at: Some(next_run_at.into()),
        last_fired_at: last_fired_at.map(str::to_owned),
        extra: Default::default(),
    }
}

fn scheduled_for(request: &FireRequest) -> &str {
    let WorkflowTriggerPayload::Schedule(payload) = &request.payload else { panic!("not a schedule") };
    &payload.scheduled_for
}

/// a new trigger is scheduled from now and fires at its time, once, with the schedule payload
#[rt::test]
async fn a_new_trigger_fires_at_its_time_once() {
    let s = setup("2026-09-28T10:07:30.000Z", every_15());
    s.scheduler.start().await;
    assert_eq!(s.scheduler.trigger_state("wf", "s1"), state_of(Some("2026-09-28T10:15:00.000Z"), None));
    assert_eq!(s.host.fired().len(), 0);

    s.run(7 * MIN + 29_000).await;
    assert_eq!(s.host.fired().len(), 0, "not before its time");
    s.run(1_000).await;
    assert_eq!(s.host.fired().len(), 1);
    let fire = s.host.fired().remove(0);
    assert_eq!((fire.workflow_id.as_str(), fire.trigger_node_id.as_deref()), ("wf", Some("s1")));
    assert_eq!(fire.kind, WorkflowTriggerKind::Schedule);
    assert_eq!(
        json::to_value(&fire.payload),
        json!({ "kind": "schedule", "firedAt": "2026-09-28T10:15:00.000Z", "scheduledFor": "2026-09-28T10:15:00.000Z" })
    );
    assert_eq!(s.state.get().schedules["wf:s1"], cursor("2026-09-28T10:30:00.000Z", Some("2026-09-28T10:15:00.000Z")));
    s.run(15 * MIN).await;
    assert_eq!(s.host.fired().len(), 2);
    s.scheduler.stop();
}

/// the cursor is persisted before the fire
#[rt::test]
async fn the_cursor_is_persisted_before_the_fire() {
    let root = temp_dir("orq-scheduler-durable-");
    let file = root.join("workflow-state.json");
    let state = WorkflowStateStore::new(WorkflowStateStoreOptions { path: file.clone(), logger: None });
    let clock = ManualClock::starting_at("2026-09-28T10:14:00.000Z");
    let host = fake_host(every_15());
    let seen: Rc<RefCell<Vec<Value>>> = Rc::default();
    let kept = seen.clone();
    host.on_fire.replace(Some(Rc::new(move |_| {
        let written = json::parse(&fs_sync::read_file_to_string(&file).unwrap()).unwrap();
        kept.borrow_mut().push(written["schedules"]["wf:s1"]["nextRunAt"].clone());
    })));
    let scheduler = create_scheduler(SchedulerDeps { host, state, clock: clock.clone(), logger: silent_logger() });
    scheduler.start().await;
    advance(&clock, async || scheduler.idle().await, MIN).await;
    assert_eq!(*seen.borrow(), [json!("2026-09-28T10:30:00.000Z")]);
    scheduler.stop();
}

/// the timer never sleeps more than 60 s, and a clock jump is noticed within a minute
#[rt::test]
async fn a_clock_jump_is_noticed_within_a_minute() {
    let daily = workflow("wf", vec![schedule("s1", "0 9 * * *", json!({ "kind": "daily", "time": "09:00" }))], None);
    let s = setup("2026-09-28T10:00:00.000Z", vec![daily]);
    s.scheduler.start().await;
    s.run(10 * MIN).await;
    // The machine sleeps through tomorrow's 09:00 by 5 minutes; the next tick fires it (within grace).
    s.clock.jump_to("2026-09-29T09:05:00.000Z");
    s.run(60_000).await;
    assert_eq!(s.host.fired().len(), 1);
    assert_eq!(scheduled_for(&s.host.fired()[0]), "2026-09-29T09:00:00.000Z");
    assert_eq!(s.next_run_at().as_deref(), Some("2026-09-30T09:00:00.000Z"));
    s.scheduler.stop();
    s.run(48 * HOUR).await;
    assert_eq!(s.host.fired().len(), 1);
}

async fn with_cursor(start: &str, cursor: ScheduleCursor) -> Setup {
    let s = setup(start, every_15());
    let written = s.state.update(|draft| {
        draft.schedules.insert("wf:s1".into(), cursor);
        Ok(())
    });
    written.await.unwrap();
    s.scheduler.start().await;
    s
}

/// boot: a run missed by less than the grace fires once; beyond it one missed stub, never a burst
#[rt::test]
async fn boot_catch_up() {
    // Within grace: the daemon was down 10 minutes past the scheduled time.
    let within = with_cursor("2026-09-28T10:25:00.000Z", cursor("2026-09-28T10:15:00.000Z", None)).await;
    assert_eq!(within.host.fired().len(), 1);
    assert_eq!(within.host.skipped().len(), 0);
    assert_eq!(scheduled_for(&within.host.fired()[0]), "2026-09-28T10:15:00.000Z");
    assert_eq!(within.next_run_at().as_deref(), Some("2026-09-28T10:30:00.000Z"));
    within.scheduler.stop();

    // Three days down: ~288 slots passed. ONE skipped stub, zero runs, next slot from now.
    let long = with_cursor("2026-10-01T10:20:00.000Z", cursor("2026-09-28T10:15:00.000Z", Some("2026-09-28T10:00:00.000Z"))).await;
    assert_eq!(long.host.fired().len(), 0);
    let skipped = long.host.skipped();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, WorkflowRunSkipReason::Missed);
    assert_eq!(scheduled_for(&skipped[0].request), "2026-09-28T10:15:00.000Z");
    let expected = state_of(Some("2026-10-01T10:30:00.000Z"), Some("2026-09-28T10:00:00.000Z"));
    assert_eq!(long.scheduler.trigger_state("wf", "s1"), expected);
    long.run(10 * MIN).await;
    assert_eq!(long.host.fired().len(), 1, "then the schedule simply resumes");
    assert_eq!(long.host.skipped().len(), 1);
    long.scheduler.stop();
}

/// edits rearm: a changed cron or zone recomputes from now; disable prunes, re-enable never fires a stale time; delete prunes
#[rt::test]
async fn edits_rearm() {
    let s = setup("2026-09-28T10:07:00.000Z", every_15());
    s.scheduler.start().await;
    assert_eq!(s.next_run_at().as_deref(), Some("2026-09-28T10:15:00.000Z"));
    let hourly = async |overrides: Option<Value>| {
        s.host.put(workflow("wf", vec![schedule("s1", "0 * * * *", json!({ "kind": "hours", "every": 1, "atMinute": 0 }))], overrides));
        s.scheduler.idle().await;
    };

    hourly(None).await;
    assert_eq!(s.next_run_at().as_deref(), Some("2026-09-28T11:00:00.000Z"));

    hourly(Some(json!({ "settings": { "timezone": "Asia/Kolkata" } }))).await;
    // Kolkata is UTC+05:30: the next local top of the hour is 10:30Z.
    assert_eq!(s.next_run_at().as_deref(), Some("2026-09-28T10:30:00.000Z"));
    assert_eq!(s.state.get().schedules["wf:s1"].timezone, "Asia/Kolkata");

    // Disabled: pruned, nothing fires while disabled.
    hourly(Some(json!({ "enabled": false, "settings": { "timezone": "Asia/Kolkata" } }))).await;
    assert_eq!(s.scheduler.trigger_state("wf", "s1"), None);
    assert!(s.state.get().schedules.is_empty());
    s.clock.jump_to("2026-09-28T10:40:00.000Z");

    // Re-enabled after 10:30Z passed: computed from now, the 10:30 slot is not fired.
    hourly(Some(json!({ "settings": { "timezone": "Asia/Kolkata" } }))).await;
    assert_eq!(s.host.fired().len() + s.host.skipped().len(), 0);
    assert_eq!(s.next_run_at().as_deref(), Some("2026-09-28T11:30:00.000Z"));
    s.run(50 * MIN).await;
    assert_eq!(s.host.fired().len(), 1);

    s.host.remove("wf");
    s.scheduler.idle().await;
    assert!(s.state.get().schedules.is_empty());
    s.scheduler.stop();
}

/// an unrelated edit keeps the cursor; a disabled node is not scheduled; an invalid cron warns once and never fires
#[rt::test]
async fn an_unrelated_edit_keeps_the_cursor() {
    let off = json!({ "preset": { "kind": "cron" }, "cron": "* * * * *" });
    let nodes = vec![
        schedule("s1", "*/15 * * * *", json!({ "kind": "minutes", "every": 15 })),
        node("off", WorkflowNodeType::TriggerSchedule, off, json!({ "disabled": true })),
        schedule("bad", "61 * * * *", json!({ "kind": "cron" })),
    ];
    let s = setup("2026-09-28T10:07:00.000Z", vec![workflow("wf", nodes, None)]);
    s.scheduler.start().await;
    assert_eq!(s.scheduler.trigger_state("wf", "off"), None);
    assert_eq!(s.scheduler.trigger_state("wf", "bad"), state_of(None, None));
    s.clock.jump_to("2026-09-28T10:16:00.000Z");
    s.host.changed();
    s.scheduler.idle().await;
    let fired = s.host.fired();
    assert_eq!(scheduled_for(&fired[0]), "2026-09-28T10:15:00.000Z", "the unchanged cursor still fires its overdue slot");
    assert_eq!(s.next_run_at().as_deref(), Some("2026-09-28T10:30:00.000Z"));
    s.run(HOUR).await;
    let nodes: IndexSet<Option<String>> = s.host.fired().into_iter().map(|request| request.trigger_node_id).collect();
    assert_eq!(nodes, IndexSet::from([Some("s1".to_owned())]));
    s.scheduler.stop();
}

struct Mute;
impl rt::console::Logger for Mute {}

/// A store on `path` that keeps quiet about its failed writes.
fn mute_store(path: &str) -> Rc<WorkflowStateStore> {
    WorkflowStateStore::new(WorkflowStateStoreOptions { path: path.into(), logger: Some(Rc::new(Mute)) })
}

/// a failed cursor write skips that one run but never stops the timer
#[rt::test]
async fn a_failed_cursor_write_skips_one_run_only() {
    let clock = ManualClock::starting_at("2026-09-28T10:14:00.000Z");
    let host = fake_host(every_15());
    let root = temp_dir("orq-scheduler-recovery-");
    let file = root.join("workflow-state.json");
    let scheduler =
        create_scheduler(SchedulerDeps { host: host.clone(), state: mute_store(&file), clock: clock.clone(), logger: silent_logger() });
    let run = async |ms: i64| advance(&clock, async || scheduler.idle().await, ms).await;
    scheduler.start().await;
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    run(MIN).await; // 10:15: the write fails, so no run, but the next time is armed
    assert_eq!(host.fired().len(), 0);
    let state = scheduler.trigger_state("wf", "s1").unwrap();
    assert_eq!(state.next_run_at.as_deref(), Some("2026-09-28T10:30:00.000Z"));
    std::fs::remove_dir_all(&file).unwrap();
    run(15 * MIN).await; // 10:30: writes work again
    assert_eq!(host.fired().len(), 1);
    assert_eq!(scheduled_for(&host.fired()[0]), "2026-09-28T10:30:00.000Z");
    scheduler.stop();
}

/// a failed write while reconciling still arms the timer
#[rt::test]
async fn a_failed_write_while_reconciling_still_arms_the_timer() {
    let clock = ManualClock::starting_at("2026-09-28T10:14:00.000Z");
    let host = fake_host(every_15());
    let root = temp_dir("orq-scheduler-recovery-");
    let file = root.join("workflow-state.json");
    std::fs::create_dir(&file).unwrap();
    let scheduler =
        create_scheduler(SchedulerDeps { host: host.clone(), state: mute_store(&file), clock: clock.clone(), logger: silent_logger() });
    scheduler.start().await;
    std::fs::remove_dir_all(&file).unwrap();
    advance(&clock, async || scheduler.idle().await, MIN).await;
    assert_eq!(host.fired().len(), 1);
    scheduler.stop();
}

#[derive(Default)]
struct Warnings(RefCell<Vec<Value>>);
impl WorkflowLogger for Warnings {
    fn debug(&self, _msg: &str, _meta: Value) {}
    fn info(&self, _msg: &str, _meta: Value) {}
    fn warn(&self, msg: &str, meta: Value) {
        self.0.borrow_mut().push(json!([msg, meta]));
    }
    fn error(&self, _msg: &str, _meta: Value) {}
}

/// Named in a TS title but not asserted there: a cron that cannot be scheduled is logged once per (cron, zone), and again once it was away.
#[rt::test]
async fn an_invalid_cron_warns_once() {
    let bad = |cron: &str| vec![workflow("wf", vec![schedule("bad", cron, json!({ "kind": "cron" }))], None)];
    let host = fake_host(bad("* * *"));
    let (state, logger) = (memory_state(), Rc::new(Warnings::default()));
    let clock = ManualClock::starting_at("2026-09-28T10:07:00.000Z");
    let scheduler = create_scheduler(SchedulerDeps { host: host.clone(), state: state.clone(), clock, logger: logger.clone() });
    let count = async || {
        scheduler.idle().await;
        logger.0.borrow().len()
    };
    scheduler.start().await;
    let problem = "A cron has 5 fields (minute hour day month weekday), or 6 with seconds first — this one has 3";
    let line = json!(["workflow scheduler: a schedule trigger cannot be scheduled", { "trigger": "wf:bad", "problem": problem }]);
    assert_eq!(*logger.0.borrow(), [line]);
    host.changed();
    assert_eq!(count().await, 1);
    // Its cursor lost, the same cron is judged again but not logged again.
    state.update(|draft| Ok(draft.schedules.clear())).await.unwrap();
    host.changed();
    assert_eq!(count().await, 1);
    host.put(bad("* *").remove(0));
    assert_eq!(count().await, 2);
    // A deleted trigger is forgotten.
    host.remove("wf");
    host.changed();
    assert_eq!(count().await, 2);
    host.put(bad("* *").remove(0));
    assert_eq!(count().await, 3);
    scheduler.stop();
}
