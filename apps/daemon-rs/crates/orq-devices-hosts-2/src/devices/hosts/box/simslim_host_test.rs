//! Port of apps/daemon/src/devices/hosts/box/simslim-host.test.ts: `BoxDeviceHost` with simslim: slim boots, the pre-slimmed pool,
//! capacity from `simslim top`.
use super::super::testing::{FakeMacBoxOptions, FakeSim, FakeSimState};
use super::host_test::{RUNTIME, Setup, boot_request, lease, signal, steps, until};
use super::*;

const PROFILE: &str = "/var/lib/orquester/devices/simslim-profile.json";

fn setup() -> Setup {
    Setup::new(FakeMacBoxOptions { simslim: true, ..Default::default() })
}

fn sims_named(setup: &Setup, prefix: &str) -> Vec<FakeSim> {
    setup.mac.sims.borrow().values().filter(|sim| sim.name.starts_with(prefix)).cloned().collect()
}

fn pool_sims(setup: &Setup) -> Vec<FakeSim> {
    sims_named(setup, "orq-pool-")
}

/// Prepared, warmed, and the pool's first fill done: how many pool simulators there are.
async fn prepared(setup: &Setup, host: &BoxDeviceHost) -> usize {
    host.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap();
    setup.warmed().await;
    let slim = setup.mac.files.borrow().contains_key(PROFILE);
    let expected = if host.kind() == DeviceHostKind::Box && slim { 2 } else { 0 };
    until(|| pool_sims(setup).len() == expected, "the ready pool simulators").await;
    expected
}

fn simslim_check(host: &BoxDeviceHost) -> DeviceReadinessState {
    host.readiness().checks.iter().find(|check| check.id == "tool:simslim").unwrap().state
}

/// installs simslim and its profile, then fills the pool for the default profile one at a time
#[rt::test(paused)]
async fn installs_simslim_and_its_profile_then_fills_the_pool_for_the_default_profile_one_at_a_time() {
    let setup = setup();
    let host = setup.host();
    assert_eq!(prepared(&setup, &host).await, 2);
    let profile = json::parse(&setup.mac.files.borrow()[PROFILE]).unwrap();
    assert_eq!(profile["keep"], json!(["com.apple.apsd", "com.apple.swcd", "com.apple.assetsd"]));
    assert_eq!(simslim_check(&host), DeviceReadinessState::Ok);
    for sim in pool_sims(&setup) {
        assert!(rt::re!(r"^orq-pool-iphone-17-pro\.[0-9a-f]{8}$").test(&sim.name), "{}", sim.name);
        assert_eq!((sim.state, sim.slim, sim.runtime_id.as_str()), (FakeSimState::Shutdown, true, RUNTIME));
    }
    // Pool simulators are not devices.
    assert_eq!(host.list_devices(None).await.unwrap(), []);
}

/// boots a lease from the pool (rename, boot; no create, no slimming), verifies it, then refills
#[rt::test(paused)]
async fn boots_a_lease_from_the_pool_rename_boot_no_create_no_slimming_verifies_it_then_refills() {
    let setup = setup();
    let host = setup.host();
    prepared(&setup, &host).await;
    let pooled: Vec<String> = pool_sims(&setup).into_iter().map(|sim| sim.udid).collect();
    setup.clear_log();
    let udid = host.boot(boot_request("L1", "iphone-17-pro"), &signal(), None).await.unwrap().device_id;
    assert!(pooled.contains(&udid), "a pool simulator");
    let sim = setup.sim(&udid);
    assert_eq!((sim.name.as_str(), sim.state, sim.slim), ("orq-L1", FakeSimState::Booted, true));
    until(|| pool_sims(&setup).len() == 2, "refill after the boot").await;
    until(|| setup.logged(&format!("simslim verify {udid} --json")), "the slim check").await;
    assert!(!setup.log_has(|line| line.starts_with(&format!("simslim on {udid}"))), "it was slimmed when the pool made it");

    // Capacity: one slim simulator booted (0.9 GB) on 24 GB: the settings cap of 8 holds.
    *setup.leases.borrow_mut() = vec![lease("L1", &udid)];
    host.refresh_readiness(None).await.unwrap();
    assert!(setup.logged("simslim top --json"));
    assert_eq!(host.capacity(), DeviceCapacity { used: 1, total: 8, basis: None });
    setup.settings.borrow_mut().ios.max_simulators_per_host = 3;
    assert_eq!(host.capacity(), DeviceCapacity { used: 1, total: 3, basis: None });
}

/// slims a new simulator while shut down when the pool is empty, and boots it stock if slimming fails
#[rt::test(paused)]
async fn slims_a_new_simulator_while_shut_down_when_the_pool_is_empty_and_boots_it_stock_if_slimming_fails() {
    let setup = setup();
    let host = setup.own();
    assert_eq!(prepared(&setup, &host).await, 0);
    setup.clear_log();
    let slim = host.boot(boot_request("L1", "iphone-17-pro"), &signal(), None).await.unwrap().device_id;
    assert!(setup.sim(&slim).slim);

    *setup.mac.fail_next.borrow_mut() = Some("simslim on".to_owned());
    setup.clear_log();
    let stock = host.boot(boot_request("L2", "iphone-17-pro"), &signal(), None).await.unwrap().device_id;
    assert!(setup.logged(&format!("simslim on {stock}")));
    assert!(setup.logged(&format!("simctl boot {stock}")));
    assert_eq!(setup.sim(&stock).state, FakeSimState::Booted);
    // The background check finds it not slim and slims it live.
    until(|| setup.logged(&format!("simslim on {stock} --no-reboot")), "the live repair").await;
}

/// a lease boot preempts a refill in progress, whose half-made simulator is deleted
#[rt::test(paused)]
async fn a_lease_boot_preempts_a_refill_in_progress_whose_half_made_simulator_is_deleted() {
    let setup = setup();
    let release = Deferred::new();
    *setup.mac.hold_slim.borrow_mut() = Some(release.promise());
    let host = setup.host();
    host.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap();
    setup.warmed().await;
    until(|| setup.log_has(|line| line.ends_with("--preserve-boot-state")), "a refill").await;
    let preparing = sims_named(&setup, "orq-poolprep-").remove(0).udid;

    *setup.mac.hold_slim.borrow_mut() = None;
    let (steps, on_progress) = steps();
    let booting = {
        let host = host.clone();
        rt::spawn(async move { host.boot(boot_request("L1", "iphone-17-pro"), &signal(), on_progress).await })
    };
    host.list_devices(None).await.unwrap(); // receipt after the foreground boot's catalog command
    release.resolve(());
    let udid = booting.await.unwrap().device_id;
    assert!(!setup.mac.sims.borrow().contains_key(&preparing), "the preempted simulator is gone");
    assert_eq!((setup.sim(&udid).name.as_str(), setup.sim(&udid).slim), ("orq-L1", true));
    until(|| pool_sims(&setup).len() == 2, "refill after preemption").await;
    assert_eq!(sims_named(&setup, "orq-poolprep-"), []);
    assert!(steps.borrow().iter().any(|step| step == "boot"));
}

/// after a restart adopts ready pool simulators and deletes half-made or booted ones
#[rt::test(paused)]
async fn after_a_restart_adopts_ready_pool_simulators_and_deletes_half_made_or_booted_ones() {
    let setup = setup();
    setup.add_sim("READY", "orq-pool-iphone-17-pro.aaaaaaaa", FakeSimState::Shutdown, true);
    setup.add_sim("HALF", "orq-poolprep-bbbbbbbb", FakeSimState::Booted, false);
    setup.add_sim("USED", "orq-pool-iphone-17-pro.cccccccc", FakeSimState::Booted, true);
    let host = setup.host();
    assert_eq!(prepared(&setup, &host).await, 2);
    let there = |udid: &str| setup.mac.sims.borrow().contains_key(udid);
    assert!(there("READY"));
    assert!(!there("HALF") && !there("USED"));
    let result = host.boot(boot_request("L1", "iphone-17-pro"), &signal(), None).await.unwrap();
    assert_eq!(result.device_id, "READY", "the adopted one is used");
}

/// keeps no pool on the owner's own Mac, and boots stock where simslim cannot run
#[rt::test(paused)]
async fn keeps_no_pool_on_the_owners_own_mac_and_boots_stock_where_simslim_cannot_run() {
    let slim = setup();
    let own = slim.own();
    assert_eq!(prepared(&slim, &own).await, 0);
    slim.mac.drain().await;
    assert_eq!(sims_named(&slim, "orq-pool"), []);
    own.dispose().await.unwrap();

    let setup = Setup::new(FakeMacBoxOptions::default());
    let intel = setup.host();
    assert_eq!(prepared(&setup, &intel).await, 0);
    assert_eq!(simslim_check(&intel), DeviceReadinessState::Ok);
    setup.clear_log();
    let result = intel.boot(boot_request("L1", "iphone-17-pro"), &signal(), None).await.unwrap();
    assert!(setup.logged(&format!("simctl boot {}", result.device_id)));
    assert!(!setup.log_has(|line| line.starts_with("simslim")));
    // Stock simulators: 24 GB fits 3.
    assert_eq!(intel.capacity(), DeviceCapacity { used: 0, total: 3, basis: None });
}
