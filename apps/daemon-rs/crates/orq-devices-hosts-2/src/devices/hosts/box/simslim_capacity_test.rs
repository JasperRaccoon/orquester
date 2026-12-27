//! Port of apps/daemon/src/devices/hosts/box/simslim-capacity.test.ts.
use super::super::simslim::{SimslimMeasurement, SimslimTopSim};
use super::*;

const MAC_24: i64 = 24 * GIB as i64;
const BASE: SimCapacityInput<'static> = SimCapacityInput { setting_cap: 16, host_bytes: Some(MAC_24), slim: true, top: None, leased: 0, other_bytes: None };

fn sim(gib: f64, slim: bool, udid: &str) -> SimslimTopSim {
    SimslimTopSim {
        udid: udid.to_owned(),
        name: "orq-x".to_owned(),
        state: "Booted".to_owned(),
        os_version: "27.0".to_owned(),
        managed_disabled: Some(if slim { 173.0 } else { 0.0 }),
        managed_total: 176.0,
        memory: Some(SimslimMeasurement { processes: if slim { 70.0 } else { 258.0 }, bytes: gib * GIB, cpu: 1.0 }),
    }
}

fn top(sims: Vec<SimslimTopSim>) -> SimslimTop {
    let total_bytes = sims.iter().filter_map(|sim| sim.memory).fold(0.0, |total, memory| total + memory.bytes);
    SimslimTop { sims, total_bytes }
}

/// fits 8 slim or 3 stock simulators on a 24 GB Mac
#[test]
fn fits_8_slim_or_3_stock_simulators_on_a_24_gb_mac() {
    assert_eq!(simulator_capacity(&BASE).total, 8);
    assert_eq!(simulator_capacity(&SimCapacityInput { slim: false, ..BASE }).total, 3);
}

/// is capped by Settings, and is the setting alone when the RAM is unknown
#[test]
fn is_capped_by_settings_and_is_the_setting_alone_when_the_ram_is_unknown() {
    assert_eq!(simulator_capacity(&SimCapacityInput { setting_cap: 4, ..BASE }).total, 4);
    let unknown = simulator_capacity(&SimCapacityInput { setting_cap: 5, host_bytes: None, ..BASE });
    assert_eq!(unknown, SimCapacity { total: 5, per_sim_bytes: 2.0 * GIB, by_memory: None, room_now: None });
}

/// admits only while `top` shows headroom: other simulators' memory counts
#[test]
fn admits_only_while_top_shows_headroom_other_simulators_memory_counts() {
    // Two slim leases measured at 0.9 GB each: 16 GB usable − 2 × (0.9 + 1) leaves room for 6 more.
    let leased_two = top(vec![sim(0.9, true, "A"), sim(0.9, true, "B")]);
    let two = simulator_capacity(&SimCapacityInput { top: Some(&leased_two), leased: 2, ..BASE });
    assert_eq!(two, SimCapacity { total: 8, per_sim_bytes: 2.0 * GIB, by_memory: Some(8), room_now: Some(6) });
    // The owner's stock simulator on their Mac (4 GB + 1) takes 2.5 slim budgets.
    let with_owners = top(vec![sim(0.9, true, "A"), sim(0.9, true, "B"), sim(4.0, false, "MINE")]);
    let owners = simulator_capacity(&SimCapacityInput { top: Some(&with_owners), leased: 2, ..BASE });
    assert_eq!(owners.room_now, Some(3));
    assert_eq!(owners.total, 5);
    // Apps that grew to 2.4 GB each: no room now, and the measured budget lowers the ceiling below the 5 running.
    let heavy = top((0..5).map(|i| sim(2.4, true, &format!("H{i}"))).collect());
    let full = simulator_capacity(&SimCapacityInput { top: Some(&heavy), leased: 5, ..BASE });
    assert_eq!((full.room_now, full.by_memory, full.total), (Some(0), Some(4), 4));
}

/// budgets what this host's simulators really measure when it is more than the default
#[test]
fn budgets_what_this_hosts_simulators_really_measure_when_it_is_more_than_the_default() {
    let measured = top(vec![sim(1.6, true, "A"), sim(1.4, true, "B"), sim(5.0, false, "S")]);
    let with = |slim: bool, top: &SimslimTop, leased: i64| simulator_capacity(&SimCapacityInput { slim, top: Some(top), leased, ..BASE });
    assert_eq!(with(true, &measured, 2).per_sim_bytes, 2.5 * GIB);
    assert_eq!(with(false, &measured, 2).per_sim_bytes, 6.0 * GIB);
    assert_eq!(with(true, &top(vec![sim(0.7, true, "U")]), 1).per_sim_bytes, 2.0 * GIB, "never below the default");
    assert_eq!(with(true, &measured, 2).by_memory, Some(6));
}

/// never goes below zero
#[test]
fn never_goes_below_zero() {
    assert_eq!(simulator_capacity(&SimCapacityInput { host_bytes: Some(4 * GIB as i64), ..BASE }).total, 0);
    assert_eq!(simulator_capacity(&SimCapacityInput { setting_cap: 0, ..BASE }).total, 0);
}
