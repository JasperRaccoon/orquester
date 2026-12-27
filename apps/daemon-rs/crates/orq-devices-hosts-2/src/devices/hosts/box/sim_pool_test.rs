//! Port of apps/daemon/src/devices/hosts/box/sim-pool.test.ts.
use super::super::simctl::{SimDevice, is_pool_simulator, lease_id_of_simulator, sim_device_summary};
use super::*;
use rt::Deferred;
use rt::promise::after_microtasks;

const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-0";
const IPHONE: &str = "iphone-17-pro";

#[derive(Clone)]
struct Pending {
    udid: String,
    finish: Deferred<()>,
}

/// Scripted ops: `make` resolves when the test says, and every step is logged.
struct Script {
    log: RefCell<Vec<String>>,
    idle: Cell<bool>,
    next: Cell<i64>,
    holding: Cell<i64>,
    max_holding: Cell<i64>,
    pending: RefCell<Vec<Pending>>,
    fail: Option<&'static str>,
}
#[async_trait(?Send)]
impl SimPoolOps for Script {
    async fn make(&self, profile_id: &str, signal: &AbortSignal) -> rt::Result<PoolSim> {
        let udid = format!("P{}", self.next.replace(self.next.get() + 1));
        self.log.borrow_mut().push(format!("make {profile_id} {udid}"));
        let finish = Deferred::new();
        self.pending.borrow_mut().push(Pending { udid: udid.clone(), finish: finish.clone() });
        let (waiting, finished) = (signal.clone(), finish.promise());
        let aborted: LocalBoxFuture<'static, Option<Error>> = Box::pin(async move { Some(waiting.wait().await) });
        let finished: LocalBoxFuture<'static, Option<Error>> = Box::pin(async move {
            finished.await;
            None
        });
        if let Some(reason) = rt::promise::race([aborted, finished]).await {
            self.log.borrow_mut().push(format!("abort {udid}"));
            self.pending.borrow_mut().retain(|entry| entry.udid != udid);
            return Err(reason);
        }
        if self.fail == Some(profile_id) {
            return Err(Error::new("simslim on failed"));
        }
        Ok(PoolSim { udid, profile_id: profile_id.to_owned(), runtime_id: RUNTIME.to_owned() })
    }
}
impl Logger for Script {
    fn warn(&self, text: &str) {
        self.log.borrow_mut().push(format!("warn {text}"));
    }
}

struct Harness {
    pool: Rc<SimPool>,
    script: Rc<Script>,
}

fn harness(size: usize, targets: &[&str], fail: Option<&'static str>) -> Harness {
    let script = Rc::new(Script {
        log: RefCell::default(),
        idle: Cell::new(true),
        next: Cell::new(1),
        holding: Cell::new(0),
        max_holding: Cell::new(0),
        pending: RefCell::default(),
        fail,
    });
    let targets: Vec<String> = targets.iter().map(|target| (*target).to_owned()).collect();
    let (idle, slot) = (script.clone(), script.clone());
    let pool = SimPool::new(SimPoolDeps {
        ops: script.clone(),
        size,
        targets: Rc::new(move || targets.clone()),
        idle: Rc::new(move || idle.idle.get()),
        // Observe concurrent work; this fixture must not enforce the serialization it tests.
        exclusive: Rc::new(move |signal, work| {
            let slot = slot.clone();
            Box::pin(async move {
                signal.throw_if_aborted()?;
                slot.holding.set(slot.holding.get() + 1);
                slot.max_holding.set(slot.max_holding.get().max(slot.holding.get()));
                let done = work.await;
                slot.holding.set(slot.holding.get() - 1);
                done
            })
        }),
        logger: script.clone(),
    });
    Harness { pool, script }
}
impl Harness {
    /// Let the next `make` finish, then let the loop run on.
    async fn finish_next(&self) {
        let work = self.script.pending.borrow_mut().remove(0);
        work.finish.resolve(());
        after_microtasks(20).await;
    }

    /// The harness's work completes from explicit receipts; drain their microtasks.
    async fn settled(&self) {
        after_microtasks(20).await;
        assert!(!self.pool.busy(), "the simulator work finished");
    }

    fn log(&self) -> Vec<String> {
        self.script.log.borrow().clone()
    }

    fn counts(&self) -> Vec<(String, usize)> {
        self.pool.counts().into_iter().collect()
    }
}

fn counts_of(counts: &[(&str, usize)]) -> Vec<(String, usize)> {
    counts.iter().map(|(profile, count)| ((*profile).to_owned(), *count)).collect()
}

fn pool_sim(udid: &str, runtime_id: &str) -> PoolSim {
    PoolSim { udid: udid.to_owned(), profile_id: IPHONE.to_owned(), runtime_id: runtime_id.to_owned() }
}

/// fills each target profile to its size, one simulator at a time
#[rt::test]
async fn fills_each_target_profile_to_its_size_one_simulator_at_a_time() {
    let h = harness(2, &[IPHONE, "ipad-pro"], None);
    h.pool.kick();
    h.pool.kick(); // a second kick joins the running loop
    for _ in 0..4 {
        h.finish_next().await;
    }
    h.settled().await;
    assert_eq!(h.log().iter().filter(|line| line.starts_with("make")).count(), 4);
    assert_eq!(h.counts(), counts_of(&[(IPHONE, 2), ("ipad-pro", 2)]));
    assert_eq!(h.script.max_holding.get(), 1);
    assert_eq!(h.pool.next(), None);
}

/// hands out a ready simulator of the profile and runtime, then refills
#[rt::test]
async fn hands_out_a_ready_simulator_of_the_profile_and_runtime_then_refills() {
    let h = harness(1, &[IPHONE], None);
    h.pool.adopt([pool_sim("OLD", "com.apple.CoreSimulator.SimRuntime.iOS-26-2")]);
    h.pool.adopt([pool_sim("A", RUNTIME)]);
    h.pool.adopt([pool_sim("A", RUNTIME)]);
    assert_eq!(h.counts(), counts_of(&[(IPHONE, 2)]), "adopting twice keeps one");
    assert_eq!(h.pool.take("ipad-pro", RUNTIME), None);
    assert_eq!(h.pool.take(IPHONE, RUNTIME), Some(pool_sim("A", RUNTIME)));
    assert_eq!(h.pool.take(IPHONE, RUNTIME), None, "only the older runtime's is left");
    // The older runtime's simulator still counts toward the size (it is replaced when the box goes).
    assert_eq!(h.pool.next(), None);
}

/// never starts a refill while the host is busy; a lease boot preempts one in progress
#[rt::test]
async fn never_starts_a_refill_while_the_host_is_busy_a_lease_boot_preempts_one_in_progress() {
    let h = harness(2, &[IPHONE], None);
    h.script.idle.set(false);
    h.pool.kick();
    h.settled().await;
    assert!(h.log().is_empty(), "busy: nothing starts");

    h.script.idle.set(true);
    h.pool.kick();
    after_microtasks(20).await;
    assert!(h.pool.busy());
    // A lease boot arrives: the host is no longer idle and the refill is aborted, not counted as a failure.
    h.script.idle.set(false);
    h.pool.preempt();
    h.settled().await;
    assert_eq!(h.log(), ["make iphone-17-pro P1", "abort P1"]);
    assert!(!h.pool.busy());
    assert!(h.counts().is_empty());
    assert_eq!(h.pool.next().as_deref(), Some(IPHONE), "no failure recorded");

    // Once idle again the next kick refills.
    h.script.idle.set(true);
    h.pool.kick();
    h.finish_next().await;
    h.finish_next().await;
    h.settled().await;
    assert_eq!(h.counts(), counts_of(&[(IPHONE, 2)]));
}

/// gives up on a profile after repeated failures until reset
#[rt::test]
async fn gives_up_on_a_profile_after_repeated_failures_until_reset() {
    let h = harness(1, &["broken", IPHONE], Some("broken"));
    h.pool.kick();
    for _ in 0..8 {
        if h.pool.counts().get(IPHONE) == Some(&1) {
            break;
        }
        h.finish_next().await;
    }
    h.settled().await;
    assert!(h.log().iter().any(|line| line.starts_with("make iphone-17-pro")));
    assert_eq!(h.counts(), counts_of(&[(IPHONE, 1)]));
    assert_eq!(h.pool.next(), None);
    h.pool.reset();
    assert_eq!(h.pool.next().as_deref(), Some("broken"));
}

/// stops: no refill starts and one in progress is aborted
#[rt::test]
async fn stops_no_refill_starts_and_one_in_progress_is_aborted() {
    let h = harness(2, &[IPHONE], None);
    h.pool.kick();
    after_microtasks(20).await;
    h.pool.stop();
    h.settled().await;
    h.pool.kick();
    h.settled().await;
    assert_eq!(h.log(), ["make iphone-17-pro P1", "abort P1"]);
}

/// are orq-pool-<profile>.<id>, never a lease's, never listed as devices
#[test]
fn are_orq_pool_profile_id_never_a_leases_never_listed_as_devices() {
    let name = pool_simulator_name(IPHONE, "1a2b3c4d");
    assert_eq!(name, "orq-pool-iphone-17-pro.1a2b3c4d");
    assert_eq!(profile_of_pool_simulator(&name), Some(IPHONE));
    assert_eq!(profile_of_pool_simulator("orq-poolprep-1a2b3c4d"), None);
    assert_eq!(profile_of_pool_simulator("orq-L1"), None);
    for pool in [name.as_str(), "orq-poolprep-1a2b3c4d"] {
        assert!(is_pool_simulator(pool));
        assert_eq!(lease_id_of_simulator(pool), None);
        let device =
            SimDevice { udid: "U".into(), name: pool.into(), state: "Shutdown".into(), runtime_id: RUNTIME.into(), os_version: "27.0".into() };
        assert_eq!(sim_device_summary("box:mac1", &device, |_| None), None);
    }
    assert_eq!(lease_id_of_simulator("orq-L1"), Some("L1"));
}
