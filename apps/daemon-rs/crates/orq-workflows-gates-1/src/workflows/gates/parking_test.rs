//! TS has no test file for this module (the engine's parked-run tests cover it): these pin the parking on its own.
use super::super::test_support::{MINUTE, Quiet, START, run};
use super::*;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async};
use serde_json::{Value, json};

struct Run {
    run: RefCell<PersistedRun>,
    in_flight: RefCell<Vec<String>>,
    held: Cell<bool>,
    lifetime: AbortController,
}
impl ParkingRun for Run {
    fn run(&self) -> &RefCell<PersistedRun> {
        &self.run
    }
    fn in_flight(&self) -> Vec<String> {
        self.in_flight.borrow().clone()
    }
    fn held(&self) -> bool {
        self.held.get()
    }
    fn set_held(&self, held: bool) {
        self.held.set(held);
    }
}

struct Engine {
    clock: Rc<FakeClock>,
    runs: RefCell<Vec<Rc<Run>>>,
    log: RefCell<Vec<String>>,
}
impl Engine {
    fn add(&self, id: &str, in_flight: &[&str], fields: Value) -> Rc<Run> {
        let added = Rc::new(Run {
            run: RefCell::new(run(id, fields)),
            in_flight: RefCell::new(in_flight.iter().map(|id| (*id).to_owned()).collect()),
            held: Cell::new(false),
            lifetime: AbortController::new(),
        });
        self.runs.borrow_mut().push(added.clone());
        added
    }
    fn say(&self, line: String) {
        self.log.borrow_mut().push(line);
    }
}
impl ParkingDeps<Run> for Engine {
    fn clock(&self) -> Rc<dyn Clock> {
        self.clock.clone()
    }
    fn logger(&self) -> Rc<dyn WorkflowLogger> {
        Rc::new(Quiet)
    }
    fn max_concurrent_runs(&self) -> i64 {
        1
    }
    fn get(&self, run_id: &str) -> Option<Rc<Run>> {
        self.all().into_iter().find(|r| id_of(r) == run_id)
    }
    fn all(&self) -> Vec<Rc<Run>> {
        self.runs.borrow().clone()
    }
    /// "g" is a gate; every other block works.
    fn node_type(&self, _: &Rc<Run>, node_id: &str) -> Option<WorkflowNodeType> {
        Some(if node_id == "g" { WorkflowNodeType::Gate } else { WorkflowNodeType::Agent })
    }
    fn walking(&self, _: &Rc<Run>) -> bool {
        true
    }
    fn counts(&self, r: &Rc<Run>) -> bool {
        let run = r.run.borrow();
        run.depth == 0 && run.parked != Some(true)
    }
    fn timeout_minutes(&self, _: &Rc<Run>) -> Option<f64> {
        Some(10.0)
    }
    fn lifetime(&self, r: &Rc<Run>) -> AbortSignal {
        r.lifetime.signal()
    }
    fn changed(&self, r: &Rc<Run>) {
        self.say(format!("changed {}", id_of(r)));
    }
    fn on_timeout(&self, r: &Rc<Run>, minutes: f64) {
        self.say(format!("timeout {} {minutes}", id_of(r)));
    }
    fn resume(&self, r: &Rc<Run>) {
        self.say(format!("resume {}", id_of(r)));
    }
    fn wake(&self) {
        self.say("wake".into());
    }
}

fn setup() -> (Rc<Engine>, Rc<Parking<Run>>) {
    let engine = Rc::new(Engine { clock: FakeClock::starting_at(START), runs: RefCell::default(), log: RefCell::default() });
    let parking = create_parking(engine.clone() as Rc<dyn ParkingDeps<Run>>);
    (engine, parking)
}

/// Parked time is excluded from the run timeout, and the timeout does not fire while the run is parked.
#[rt::test]
async fn parked_time_is_excluded_from_the_run_timeout() {
    let (engine, parking) = setup();
    let r = engine.add("r", &["work"], json!({}));
    parking.start(&r);
    engine.clock.advance(4 * MINUTE).await;
    *r.in_flight.borrow_mut() = vec!["g".into()];
    parking.refresh(&r);
    assert_eq!(r.run.borrow().parked_since.as_deref(), Some("2026-11-10T10:04:00.000Z"));
    engine.clock.advance(60 * MINUTE).await;
    *r.in_flight.borrow_mut() = vec!["g".into(), "work".into()];
    parking.refresh(&r);
    {
        let run = r.run.borrow();
        assert_eq!((run.parked, run.parked_since.as_ref(), run.parked_ms), (None, None, Some(60 * MINUTE)));
    }
    engine.clock.advance(6 * MINUTE - 1).await;
    assert_eq!(*engine.log.borrow(), ["changed r", "wake", "changed r", "wake"]);
    engine.clock.advance(1).await;
    assert_eq!(engine.log.borrow().last().unwrap(), "timeout r 10");
    assert!(parking.timers.borrow().is_empty());
}

/// A run resumed after its timeout passed is timed out after the caller's own work (it re-arms its blocks first), never within `start`.
#[rt::test]
async fn a_past_deadline_times_out_after_start_returns() {
    let (engine, parking) = setup();
    let r = engine.add("r", &["work"], json!({ "startedAt": "2026-11-10T09:00:00.000Z" }));
    let open = json!({ "startedAt": "2026-11-10T09:00:00.000Z", "parked": true, "parkedSince": "2026-11-10T09:01:00.000Z", "parkedMs": 1 });
    let parked = engine.add("parked", &["g"], open);
    parking.start(&r);
    parking.start(&parked);
    assert!(engine.log.borrow().is_empty());
    flush_async().await;
    assert_eq!(*engine.log.borrow(), ["timeout r 10"]);
    // The stretch open at the restart carries on: 59 minutes and 1 ms parked, so 9 minutes are left.
    parked.in_flight.borrow_mut().push("work".into());
    parking.refresh(&parked);
    assert_eq!(parked.run.borrow().parked_ms, Some(59 * MINUTE + 1));
    engine.clock.advance(9 * MINUTE).await;
    assert_eq!(engine.log.borrow().last().unwrap(), "wake");
    engine.clock.advance(1).await;
    assert_eq!(engine.log.borrow().last().unwrap(), "timeout parked 10");
}

/// A run whose child is parked is parked too; ending closes the open stretch and stops the timer.
#[rt::test]
async fn parking_propagates_to_the_parent_run() {
    let (engine, parking) = setup();
    let wait = json!({ "kind": "child-run", "runId": "child" });
    let block = json!({ "nodeId": "sub", "name": "Sub", "type": "workflow", "status": "running", "attempt": 1, "waitingOn": wait });
    let parent = engine.add("parent", &["sub"], json!({ "blocks": { "sub": block } }));
    let child = engine.add("child", &["g"], json!({ "parentRunId": "parent", "depth": 1 }));
    parking.start(&parent);
    parking.refresh(&parent);
    assert_eq!(parent.run.borrow().parked, None);
    parking.refresh(&child);
    assert_eq!((child.run.borrow().parked, parent.run.borrow().parked), (Some(true), Some(true)));
    assert_eq!(*engine.log.borrow(), ["changed child", "changed parent", "wake"]);
    flush_async().await;
    assert_eq!(engine.clock.next_timer_at(), None);
    engine.clock.advance(MINUTE).await;
    parking.finish(&parent);
    let run = parent.run.borrow();
    assert_eq!((run.parked, run.parked_since.as_ref(), run.parked_ms), (None, None, Some(MINUTE)));
}

/// With the cap full, work that would un-park a run waits until the queue admits it, oldest first; an abort ends that wait.
#[rt::test]
async fn a_parked_run_is_held_while_the_cap_is_full() {
    let (engine, parking) = setup();
    let first = engine.add("first", &["g"], json!({}));
    let second = engine.add("second", &["g"], json!({}));
    let busy = engine.add("busy", &["work"], json!({}));
    parking.refresh(&first);
    parking.refresh(&second);
    assert!(!parking.must_hold(&first, Some(&[Some(WorkflowNodeType::Wait), Some(WorkflowNodeType::Gate)])));
    assert!(parking.must_hold(&first, Some(&[Some(WorkflowNodeType::Gate), None])));
    assert!(!parking.must_hold(&busy, None));

    let stop = AbortController::new();
    let (one, two) = (parking.admission(&first, &AbortSignal::never()), parking.admission(&second, &stop.signal()));
    first.in_flight.borrow_mut().push("work".into());
    parking.release_held();
    flush_async().await;
    assert!(first.held.get() && !one.is_settled() && !two.is_settled());
    stop.abort();
    assert!(!two.await);

    busy.in_flight.borrow_mut().clear();
    busy.run.borrow_mut().depth = 1;
    engine.log.borrow_mut().clear();
    parking.release_held();
    assert!(one.await);
    assert_eq!(first.run.borrow().parked, None);
    assert_eq!(*engine.log.borrow(), ["resume first", "changed first", "wake"]);
    assert!(second.held.get(), "the released run fills the cap");
}
