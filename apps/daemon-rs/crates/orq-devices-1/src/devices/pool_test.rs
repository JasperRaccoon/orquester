//! Port of apps/daemon/src/devices/pool.test.ts
use super::*;
use orq_config_3::config_pkg::create_default_devices_settings_file;

fn settings(patch: impl FnOnce(&mut DevicesSettings)) -> DevicesSettings {
    let mut settings = create_default_devices_settings_file().settings;
    settings.android.enabled = true;
    settings.ios.enabled = true;
    patch(&mut settings);
    settings
}
fn no_patch(_: &mut DevicesSettings) {}

fn host(id: &str, change: impl FnOnce(&mut PlacementHost)) -> PlacementHost {
    let local = id == "local";
    let mut host = PlacementHost {
        id: id.into(),
        kind: if local { DeviceHostKind::Local } else { DeviceHostKind::Box },
        platforms: vec![if local { DevicePlatform::Android } else { DevicePlatform::Ios }],
        status: DeviceHostStatus::Ready,
        checks: Vec::new(),
        used: 0,
        total: 2,
        draining: false,
        research: false,
    };
    change(&mut host);
    host
}
fn check(id: &str, label: &str, state: DeviceReadinessState, fix: Option<&str>) -> DeviceReadinessCheck {
    DeviceReadinessCheck { id: id.into(), label: label.into(), state, detail: None, fix_action_id: fix.map(str::to_owned) }
}
fn choose(platform: DevicePlatform, hosts: &[PlacementHost], settings: &DevicesSettings, can_provision: bool, host_id: Option<&str>) -> Placement {
    choose_placement(PlacementInput { platform, hosts, settings, can_provision, host_id })
}
fn on(host_id: &str) -> Placement {
    Placement::Host { host_id: host_id.into() }
}
const IOS: DevicePlatform = DevicePlatform::Ios;
const ANDROID: DevicePlatform = DevicePlatform::Android;

/// "a platform that is off is disabled"
#[test]
fn a_platform_that_is_off_is_disabled() {
    assert_eq!(choose(ANDROID, &[host("local", |_| {})], &settings(|s| s.android.enabled = false), false, None), Placement::Disabled);
}

/// "no room: wait for a starting host, set up a fixable one, rent one, or report full / not ready"
#[test]
fn no_room_waits_sets_up_rents_or_reports() {
    let s = settings(no_patch);
    let starting = host("box:a", |host| host.status = DeviceHostStatus::Starting);
    assert_eq!(choose(IOS, &[starting], &s, true, None), Placement::Wait { host_id: "box:a".into() });
    let fixable = host("local", |host| {
        host.status = DeviceHostStatus::NeedsSetup;
        host.checks = vec![
            check("kvm", "KVM", DeviceReadinessState::Ok, None),
            check("android-sdk", "SDK", DeviceReadinessState::Missing, Some("install-android-sdk")),
        ];
    });
    assert_eq!(choose(ANDROID, &[fixable], &s, false, None), Placement::Setup { host_id: "local".into(), actions: vec!["install-android-sdk".into()] });
    let missing = vec![check("kvm", "KVM", DeviceReadinessState::Missing, None)];
    let unfixable = host("local", |host| {
        host.status = DeviceHostStatus::NeedsSetup;
        host.checks = missing.clone();
    });
    assert_eq!(choose(ANDROID, &[unfixable], &s, false, None), Placement::NotReady { host_id: Some("local".into()), missing });
    let full = [host("box:a", |host| host.used = 2)];
    assert_eq!(choose(IOS, &full, &s, true, None), Placement::Provision { platform: IOS });
    assert_eq!(choose(IOS, &full, &s, false, None), Placement::Full { host_ids: vec!["box:a".into()] });
    assert_eq!(choose(IOS, &[], &s, false, None), Placement::NotReady { host_id: None, missing: vec![] });
}

/// "placement modes and a named host"
#[test]
fn placement_modes_and_a_named_host() {
    let hosts = [host("local", |_| {}), host("box:l", |host| host.platforms = vec![ANDROID])];
    let pool_only = settings(|s| s.pool.placement = DevicePlacementMode::PoolOnly);
    let local_only = settings(|s| s.pool.placement = DevicePlacementMode::LocalOnly);
    assert_eq!(choose(ANDROID, &hosts, &pool_only, false, None), on("box:l"));
    assert_eq!(choose(ANDROID, &[host("local", |host| host.used = 2)], &local_only, true, None), Placement::Full { host_ids: vec!["local".into()] });
    assert_eq!(choose(ANDROID, &hosts, &settings(no_patch), true, Some("box:l")), on("box:l"));
    let draining = host("local", |host| host.draining = true);
    assert_eq!(choose(ANDROID, &[draining], &settings(no_patch), false, None), Placement::NotReady { host_id: Some("local".into()), missing: vec![] });
}

/// "the owner's own machines are placed on before rented hosts, however full"
#[test]
fn own_machines_are_placed_on_before_rented_hosts() {
    let own = |used| {
        host("box:jasper", |host| {
            host.kind = DeviceHostKind::Byo;
            host.platforms = vec![ANDROID];
            (host.used, host.total) = (used, 6);
        })
    };
    let rented = host("box:rented", |host| {
        host.platforms = vec![ANDROID];
        (host.used, host.total) = (7, 8);
    });
    let pool_only = settings(|s| s.pool.placement = DevicePlacementMode::PoolOnly);
    assert_eq!(choose(ANDROID, &[rented.clone(), own(4)], &pool_only, true, None), on("box:jasper"));
    assert_eq!(choose(ANDROID, &[rented, own(6)], &pool_only, true, None), on("box:rented"));
}

/// "a research host (vphone) takes only a request that names it"
#[test]
fn a_research_host_takes_only_a_request_that_names_it() {
    let s = settings(no_patch);
    let research = host("vphone:mac1", |host| {
        host.kind = DeviceHostKind::Byo;
        host.research = true;
    });
    assert_eq!(choose(IOS, std::slice::from_ref(&research), &s, false, None), Placement::NotReady { host_id: None, missing: vec![] });
    assert_eq!(choose(IOS, &[research.clone(), host("box:a", |host| host.used = 1)], &s, false, None), on("box:a"));
    assert_eq!(choose(IOS, &[research], &s, false, Some("vphone:mac1")), on("vphone:mac1"));
}

// decide_pool

/// 2026-10-27T12:00:00.000Z
const NOW: i64 = 1_793_102_400_000;
const MIN: i64 = 60_000;

fn pool_host(id: &str, change: impl FnOnce(&mut PoolHost)) -> PoolHost {
    let local = id == "local";
    let mut host = PoolHost {
        id: id.into(),
        kind: if local { DeviceHostKind::Local } else { DeviceHostKind::Box },
        platforms: vec![ANDROID],
        status: DeviceHostStatus::Ready,
        used: 0,
        total: 8,
        draining: false,
        hourly_usd: Some(if local { 0.0 } else { 1.92 }),
        started_at: Some(NOW - 30 * MIN),
        idle_since: None,
        destroyable: !local,
        provider: None,
        size: None,
        pending: false,
        research: false,
    };
    change(&mut host);
    host
}
fn busy(id: &str, used: i64, total: i64) -> PoolHost {
    pool_host(id, |host| (host.used, host.total) = (used, total))
}

fn req(id: &str) -> PoolRequest {
    PoolRequest { id: id.into(), platform: ANDROID, profile: "pixel-9".into(), thread_id: format!("t-{id}"), requested_at: NOW, rental_approved: false }
}
fn made_at(id: &str, requested_at: i64) -> PoolRequest {
    PoolRequest { requested_at, ..req(id) }
}
fn approved(id: &str) -> PoolRequest {
    PoolRequest { rental_approved: true, ..req(id) }
}
fn numbered(count: usize) -> Vec<PoolRequest> {
    (0..count).map(|index| req(&format!("r{index}"))).collect()
}

fn offer() -> PoolRentalOffer {
    PoolRentalOffer { provider: "blacksmith".into(), size: "16vcpu".into(), hourly_usd: Some(1.92), lifetime_minutes: 240, pre_approved: false }
}
fn android(offer: PoolRentalOffer) -> PoolOffers {
    PoolOffers { android: Some(offer), ios: None }
}
fn learned(size: &str, capacity: i64) -> Vec<PoolLearnedCapacity> {
    vec![PoolLearnedCapacity { platform: "android".into(), provider: "blacksmith".into(), size: size.into(), capacity }]
}

/// Settings with Android on, the pool renting without asking within roomy caps (each test narrows).
fn pool_settings(patch: impl FnOnce(&mut DevicesSettings)) -> DevicesSettings {
    settings(|s| {
        s.pool.rent_without_asking = true;
        s.pool.max_hosts = 10;
        s.pool.max_hourly_usd = 100.0;
        s.pool.monthly_cap_usd = 1000.0;
        patch(s);
    })
}

/// `Partial<PoolInput>`, with the test's defaults.
struct Case {
    settings: DevicesSettings,
    hosts: Vec<PoolHost>,
    requests: Vec<PoolRequest>,
    offers: PoolOffers,
    learned: Vec<PoolLearnedCapacity>,
    month_spent_usd: f64,
}
impl Default for Case {
    fn default() -> Self {
        Self { settings: pool_settings(no_patch), hosts: vec![], requests: vec![], offers: android(offer()), learned: vec![], month_spent_usd: 0.0 }
    }
}
fn decide(case: Case) -> PoolDecision {
    decide_pool(PoolInput {
        settings: &case.settings,
        hosts: &case.hosts,
        requests: &case.requests,
        now: NOW,
        offers: case.offers,
        learned: &case.learned,
        month_spent_usd: case.month_spent_usd,
    })
}

type Pairs = Vec<(String, String)>;
/// As an object compares: whatever the order.
fn pairs(entries: impl Iterator<Item = (String, String)>) -> Pairs {
    let mut entries: Pairs = entries.collect();
    entries.sort();
    entries
}
fn placed(decision: &PoolDecision) -> Pairs {
    pairs(decision.placements.iter().map(|entry| (entry.request_id.clone(), entry.host_id.clone())))
}
fn failed(decision: &PoolDecision) -> Pairs {
    pairs(decision.failures.iter().map(|entry| (entry.request_id.clone(), entry.code.to_string())))
}
fn queued(decision: &PoolDecision) -> Pairs {
    pairs(decision.queue.iter().map(|entry| (entry.request_id.clone(), format!("{}:{}", entry.reason, entry.host_id.as_deref().unwrap_or("-")))))
}
fn expect(entries: &[(&str, &str)]) -> Pairs {
    entries.iter().map(|(id, value)| (id.to_string(), value.to_string())).collect()
}
/// `reason:count:approvedBy` of each scale-up.
fn ups(decision: &PoolDecision) -> Vec<String> {
    decision.scale_up.iter().map(|entry| format!("{}:{}:{}", entry.reason, entry.count, entry.approved_by)).collect()
}
/// `[reason, requestIds]` of each scale-up.
fn up_requests(decision: &PoolDecision) -> Vec<String> {
    decision.scale_up.iter().map(|entry| format!("{}:{}", entry.reason, entry.request_ids.join(","))).collect()
}
fn downs(decision: &PoolDecision) -> Vec<String> {
    decision.scale_down.iter().map(|entry| format!("{}:{}", entry.host_id, entry.reason)).collect()
}
fn assert_waits_for_capacity(decision: &PoolDecision) {
    assert_eq!(placed(decision), expect(&[]));
    assert_eq!(queued(decision), expect(&[("r1", "capacity:-")]));
    assert_eq!(failed(decision), expect(&[]));
    assert_eq!(ups(decision), [""; 0]);
}

/// "decidePool placement: local first up to its capacity, then best fit (the most loaded pool host with room)"
#[test]
fn decide_pool_places_local_first_then_best_fit() {
    let hosts = vec![busy("local", 1, 2), busy("box:a", 2, 8), busy("box:b", 6, 8), busy("box:c", 8, 8)];
    let decision = decide(Case { hosts, requests: vec![req("r1"), req("r2"), req("r3"), req("r4")], ..Default::default() });
    assert_eq!(placed(&decision), expect(&[("r1", "local"), ("r2", "box:b"), ("r3", "box:b"), ("r4", "box:a")]));
    assert!(decision.scale_up.iter().all(|entry| entry.reason != PoolScaleUpReason::Demand));
}

/// "decidePool placement: an own machine takes requests before a rented host with more load"
#[test]
fn decide_pool_places_on_an_own_machine_before_a_rented_host() {
    let own = pool_host("box:jasper", |host| {
        host.kind = DeviceHostKind::Byo;
        host.total = 2;
        host.hourly_usd = Some(0.0);
        host.destroyable = false;
    });
    let decision = decide(Case { hosts: vec![busy("box:rented", 7, 8), own], requests: vec![req("r1"), req("r2"), req("r3")], ..Default::default() });
    assert_eq!(placed(&decision), expect(&[("r1", "box:jasper"), ("r2", "box:jasper"), ("r3", "box:rented")]));
}

/// "decidePool placement modes: pool-only skips this host, local-only never rents"
#[test]
fn decide_pool_placement_modes() {
    let mode = |placement| pool_settings(|s| s.pool.placement = placement);
    let requests = || vec![req("r1")];
    let hosts = vec![busy("local", 0, 4), busy("box:a", 1, 8)];
    let pool_only = decide(Case { hosts, requests: requests(), settings: mode(DevicePlacementMode::PoolOnly), ..Default::default() });
    assert_eq!(placed(&pool_only), expect(&[("r1", "box:a")]));
    let local_only =
        decide(Case { hosts: vec![busy("local", 1, 1)], requests: requests(), settings: mode(DevicePlacementMode::LocalOnly), ..Default::default() });
    assert_waits_for_capacity(&local_only);
    // A host in local-only mode that is not local takes nothing.
    let only_box =
        decide(Case { hosts: vec![pool_host("box:a", |_| {})], requests: requests(), settings: mode(DevicePlacementMode::LocalOnly), ..Default::default() });
    assert_eq!(failed(&only_box), expect(&[("r1", "DEVICE_CAPACITY")]));
}

/// "decidePool: draining, research and not-ready hosts take no new lease"
#[test]
fn decide_pool_skips_draining_research_and_not_ready_hosts() {
    let hosts = vec![
        pool_host("box:a", |host| host.draining = true),
        pool_host("vphone:m", |host| {
            host.kind = DeviceHostKind::Byo;
            host.research = true;
        }),
        pool_host("box:b", |host| host.status = DeviceHostStatus::Unreachable),
        pool_host("box:c", |host| host.status = DeviceHostStatus::Failed),
    ];
    let decision = decide(Case { hosts, requests: vec![req("r1")], ..Default::default() });
    assert_eq!(placed(&decision), expect(&[]));
    assert_eq!(queued(&decision), expect(&[("r1", "host-starting:-")]));
    assert_eq!(ups(&decision), ["demand:1:standing"]);
    assert_eq!(up_requests(&decision), ["demand:r1"]);
}

/// "decidePool: Android never above 16 per host, whatever the host reports"
#[test]
fn decide_pool_never_puts_more_than_16_androids_on_a_host() {
    let settings = pool_settings(|s| s.pool.max_hosts = 1);
    let decision = decide(Case { hosts: vec![busy("box:big", 15, 32)], requests: vec![req("r1"), req("r2")], settings, ..Default::default() });
    assert_eq!(placed(&decision), expect(&[("r1", "box:big")]));
    assert_eq!(queued(&decision), expect(&[("r2", "capacity:-")]));
    // Learned capacities are clamped too.
    assert_eq!(planned_capacity(ANDROID, &pool_settings(no_patch), &learned("32vcpu", 30), Some("blacksmith"), Some("32vcpu")), 16);
    assert_eq!(host_cap(IOS, 30), 30);
}

/// "decidePool: starting hosts' future slots are used before renting; queued with an ETA"
#[test]
fn decide_pool_uses_starting_hosts_future_slots_before_renting() {
    let starting = pool_host("box:s", |host| {
        host.status = DeviceHostStatus::Starting;
        host.total = 0;
        host.started_at = Some(NOW - 10_000);
    });
    let two = || vec![req("r1"), req("r2")];
    let decision = decide(Case { hosts: vec![starting.clone()], requests: two(), learned: learned("16vcpu", 1), ..Default::default() });
    // A starting host with no reported total plans with the default (8): both wait on it.
    assert_eq!(queued(&decision), expect(&[("r1", "host-starting:box:s"), ("r2", "host-starting:box:s")]));
    assert_eq!(decision.queue[0].eta_seconds, Some(30));
    // Its learned capacity (1, for what it was rented as) leaves the second request to a new host.
    let learned_host = PoolHost { provider: Some("blacksmith".into()), size: Some("16vcpu".into()), ..starting.clone() };
    let decision = decide(Case { hosts: vec![learned_host], requests: two(), learned: learned("16vcpu", 1), ..Default::default() });
    assert_eq!(queued(&decision), expect(&[("r1", "host-starting:box:s"), ("r2", "host-starting:-")]));
    // (and, with 1 device per host, one more ahead of demand.)
    assert_eq!(up_requests(&decision), ["demand:r2", "headroom:"]);
    // A pending rental (no host yet) is a starting host too.
    let pending = pool_host("pending:1", |host| {
        host.status = DeviceHostStatus::Starting;
        host.total = 0;
        host.pending = true;
        host.started_at = Some(NOW);
    });
    assert_eq!(queued(&decide(Case { hosts: vec![pending], requests: vec![req("r1")], ..Default::default() })), expect(&[("r1", "host-starting:-")]));
    // Waiting on a starting host is cut at HOST_WAIT_SECONDS.
    let late = decide(Case { hosts: vec![starting], requests: vec![made_at("r1", NOW - 11 * MIN)], ..Default::default() });
    assert_eq!(failed(&late), expect(&[("r1", "DEVICE_CAPACITY")]));
}

/// "decidePool scale up: one host per perHostCapacity unmet requests, learned capacity first"
#[test]
fn decide_pool_scales_up_one_host_per_planned_capacity() {
    let decision = decide(Case { requests: numbered(10), ..Default::default() });
    assert_eq!(ups(&decision), ["demand:2:standing"]);
    assert_eq!(decision.scale_up[0].request_ids.len(), 10);
    assert_eq!(decision.per_host_capacity.android, 8);
    let with_learned = decide(Case { requests: numbered(10), learned: learned("16vcpu", 12), ..Default::default() });
    assert_eq!(with_learned.per_host_capacity.android, 12);
    assert_eq!(with_learned.scale_up[0].count, 1);
    // Headroom: the new host has too few slots left → one more ahead of demand.
    assert_eq!(ups(&decide(Case { requests: numbered(7), ..Default::default() })), ["demand:1:standing", "headroom:1:standing"]);
}

/// "decidePool caps: maxHosts waits then fails DEVICE_CAPACITY; maxHourlyUsd fails budget"
#[test]
fn decide_pool_caps() {
    let full = || vec![busy("box:a", 8, 8)];
    let local_full = || vec![busy("local", 1, 1)];
    let hosts_cap = |max| pool_settings(|s| s.pool.max_hosts = max);
    let hourly_cap = |max| pool_settings(|s| s.pool.max_hourly_usd = max);
    let now = || vec![req("r1")];
    let late = || vec![made_at("r1", NOW - 121_000)];
    let capped = decide(Case { hosts: full(), requests: now(), settings: hosts_cap(1), ..Default::default() });
    assert_waits_for_capacity(&capped);
    assert_eq!(capped.queue[0].deadline_at, NOW + 120_000);
    let fails = |case: Case| failed(&decide(case));
    let capacity = expect(&[("r1", "DEVICE_CAPACITY")]);
    let budget = expect(&[("r1", "budget")]);
    assert_eq!(fails(Case { hosts: full(), requests: late(), settings: hosts_cap(1), ..Default::default() }), capacity);
    let over_budget = decide(Case { hosts: full(), requests: now(), settings: hourly_cap(3.0), ..Default::default() });
    assert_eq!(queued(&over_budget), expect(&[("r1", "budget:-")]));
    assert_eq!(fails(Case { hosts: full(), requests: late(), settings: hourly_cap(3.0), ..Default::default() }), budget);
    // Nothing could ever free a slot: fail at once.
    assert_eq!(fails(Case { requests: now(), settings: hosts_cap(0), ..Default::default() }), capacity);
    assert_eq!(fails(Case { requests: now(), settings: hourly_cap(1.0), ..Default::default() }), budget);
    // No factory can rent: wait for a release.
    let none = decide(Case { hosts: local_full(), requests: now(), offers: PoolOffers::default(), ..Default::default() });
    assert_eq!(queued(&none), expect(&[("r1", "capacity:-")]));
    // capacityWaitSeconds 0: no wait.
    let no_wait = pool_settings(|s| s.pool.capacity_wait_seconds = 0);
    assert_eq!(fails(Case { hosts: local_full(), requests: now(), offers: PoolOffers::default(), settings: no_wait, ..Default::default() }), capacity);
}

/// "decidePool approval: standing approval within the monthly cap, else one approved request per host"
#[test]
fn decide_pool_approval() {
    let no_standing = || pool_settings(|s| s.pool.rent_without_asking = false);
    let refused = decide(Case { requests: vec![req("r1"), req("r2")], settings: no_standing(), ..Default::default() });
    assert_eq!(failed(&refused), expect(&[("r1", "approval"), ("r2", "approval")]));
    // An approved request rents one host, which serves the next ones in line too.
    let carded = decide(Case { requests: vec![req("r1"), approved("r2"), req("r3")], settings: no_standing(), ..Default::default() });
    assert_eq!(ups(&carded), ["demand:1:request"]);
    assert_eq!(carded.scale_up[0].request_ids, ["r2", "r1", "r3"]);
    assert_eq!(failed(&carded), expect(&[]));
    // The factory's own standing approval counts (an iOS quote with needsApproval false), on its own rules (its own cap), even
    // past the pool's.
    for month_spent_usd in [0.0, 995.0] {
        let offers = android(PoolRentalOffer { pre_approved: true, ..offer() });
        let decision = decide(Case { requests: vec![req("r1")], settings: no_standing(), month_spent_usd, offers, ..Default::default() });
        assert_eq!(decision.scale_up[0].approved_by, PoolApproval::Standing);
    }
    // Over the pool's monthly cap: a card again (unknown price too).
    let over = decide(Case { requests: vec![req("r1")], month_spent_usd: 995.0, ..Default::default() });
    assert_eq!(failed(&over), expect(&[("r1", "approval")]));
    let unknown_price = decide(Case { requests: vec![req("r1")], offers: android(PoolRentalOffer { hourly_usd: None, ..offer() }), ..Default::default() });
    assert_eq!(failed(&unknown_price), expect(&[("r1", "approval")]));
    let over = decide(Case { requests: vec![approved("r1")], month_spent_usd: 995.0, ..Default::default() });
    assert_eq!(over.scale_up[0].approved_by, PoolApproval::Request);
    // Caps still bind an approved request.
    let capped = decide(Case { requests: vec![approved("r1")], settings: pool_settings(|s| s.pool.max_hosts = 0), ..Default::default() });
    assert_eq!(failed(&capped), expect(&[("r1", "DEVICE_CAPACITY")]));
}

/// "decidePool warm minimum: hosts kept up ahead of demand, only with standing approval and within caps"
#[test]
fn decide_pool_warm_minimum() {
    let warm = |patch: fn(&mut DevicesSettings)| {
        pool_settings(|s| {
            s.pool.min_warm_hosts.android = 2;
            patch(s);
        })
    };
    let up = |settings, hosts| ups(&decide(Case { settings, hosts, ..Default::default() }));
    let none = [""; 0];
    assert_eq!(up(warm(no_patch), vec![]), ["warm:2:standing"]);
    let hosts = vec![pool_host("box:a", |_| {}), pool_host("box:b", |host| host.status = DeviceHostStatus::Starting)];
    assert_eq!(up(warm(no_patch), hosts), none);
    assert_eq!(up(warm(|s| s.pool.rent_without_asking = false), vec![]), none);
    assert_eq!(up(warm(|s| s.pool.max_hosts = 1), vec![]), ["warm:1:standing"]);
    assert_eq!(up(warm(|s| s.pool.placement = DevicePlacementMode::LocalOnly), vec![]), none);
    assert_eq!(up(warm(|s| s.android.enabled = false), vec![]), none);
}

/// "decidePool scale down: idle hosts after idleTeardownMinutes, keeping minWarmHosts; drained empty hosts at once"
#[test]
fn decide_pool_scale_down() {
    let idle = |id: &str, minutes: i64| pool_host(id, |host| host.idle_since = Some(NOW - minutes * MIN));
    let hosts = || vec![idle("box:a", 30), idle("box:b", 25), idle("box:c", 5), busy("box:d", 3, 8)];
    assert_eq!(downs(&decide(Case { hosts: hosts(), ..Default::default() })), ["box:a:idle", "box:b:idle"]);
    let kept = decide(Case { hosts: hosts(), settings: pool_settings(|s| s.pool.min_warm_hosts.android = 3), ..Default::default() });
    assert_eq!(downs(&kept), ["box:a:idle"]);
    assert_eq!(kept.warm_host_ids, ["box:b", "box:c"]);
    // Not destroyable (an own machine), or this host: never torn down.
    let own = PoolHost { destroyable: false, ..idle("box:own", 60) };
    assert_eq!(downs(&decide(Case { hosts: vec![own, idle("local", 60)], ..Default::default() })), [""; 0]);
    // Drained and empty: destroyed whatever the idle clock says; drained with leases: kept.
    let drained = vec![pool_host("box:x", |host| host.draining = true), PoolHost { draining: true, ..busy("box:y", 1, 8) }];
    assert_eq!(downs(&decide(Case { hosts: drained, ..Default::default() })), ["box:x:drained"]);
    // A host that just got a request is not idle.
    assert_eq!(downs(&decide(Case { hosts: vec![idle("box:a", 60)], requests: vec![req("r1")], ..Default::default() })), [""; 0]);
}

/// "decidePool scale down: the spare host is kept while the pool would rent it again"
#[test]
fn decide_pool_keeps_the_spare_host_it_would_rent_again() {
    let idle = |id: &str, minutes: i64| pool_host(id, |host| host.idle_since = Some(NOW - minutes * MIN));
    let down = |used: i64, settings: DevicesSettings, spares: Vec<PoolHost>| {
        let hosts = std::iter::once(busy("box:a", used, 8)).chain(spares).collect();
        downs(&decide(Case { hosts, settings, ..Default::default() }))
    };
    let spare = || vec![idle("box:b", 30)];
    // box:a alone has 1 of 8 slots free: fewer than the headroom of 2.
    assert_eq!(down(7, pool_settings(no_patch), spare()), [""; 0]);
    assert_eq!(down(6, pool_settings(no_patch), spare()), ["box:b:idle"]);
    // One spare host is enough.
    assert_eq!(down(7, pool_settings(no_patch), vec![idle("box:b", 30), idle("box:c", 25)]), ["box:b:idle"]);
    // No rental would follow: no standing approval, or the caps leave no room for it.
    assert_eq!(down(7, pool_settings(|s| s.pool.rent_without_asking = false), spare()), ["box:b:idle"]);
    assert_eq!(down(7, pool_settings(|s| s.pool.max_hosts = 1), spare()), ["box:b:idle"]);
    assert_eq!(down(7, pool_settings(|s| s.pool.max_hourly_usd = 2.0), spare()), ["box:b:idle"]);
}

/// "decidePool: a platform switched off fails its queued requests; platforms are planned apart"
#[test]
fn decide_pool_platform_off_and_platforms_planned_apart() {
    let off = decide(Case { requests: vec![req("r1")], settings: pool_settings(|s| s.android.enabled = false), ..Default::default() });
    assert_eq!(failed(&off), expect(&[("r1", "disabled")]));
    let mac = pool_host("box:mac", |host| {
        host.platforms = vec![IOS];
        (host.used, host.total) = (3, 3);
        host.hourly_usd = Some(4.8);
    });
    let mixed = decide(Case {
        hosts: vec![mac],
        requests: vec![req("a1"), PoolRequest { platform: IOS, profile: "iphone-17-pro".into(), ..req("i1") }],
        offers: PoolOffers { android: Some(offer()), ios: Some(PoolRentalOffer { size: "6vcpu".into(), hourly_usd: Some(4.8), ..offer() }) },
        ..Default::default()
    });
    assert_eq!(mixed.scale_up.iter().map(|entry| entry.platform).collect::<Vec<_>>(), [IOS, ANDROID]);
    assert_eq!(up_requests(&mixed), ["demand:i1", "demand:a1"]);
    // A new Mac host is planned with `ios.maxSimulatorsPerHost` (nothing learned yet).
    assert_eq!(mixed.per_host_capacity.ios, create_default_devices_settings_file().settings.ios.max_simulators_per_host);
}
