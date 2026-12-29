//! Port of apps/daemon/src/devices/pool.ts: where a new lease goes (extends it into the pool
//! scheduler). Pure: the service passes the hosts as they are now and acts on the answer.
//!
//! Phase 1 rules, in order:
//! 1. the platform is off in Settings → Devices → `disabled`;
//! 2. a named host (`host_id`) is used alone; research hosts (phase 3 vphone) are used only so;
//! 3. otherwise local first (unless `pool-only`), then the owner's own machines (`byo`) before rented boxes, and within each the
//!    busiest ready host that still has room (best fit packs hosts, so idle ones can be torn down);
//! 4. no room, but a host is starting or installing → `wait` for it;
//! 5. a host that needs setup the daemon can do itself (every missing check has a fix action) → `setup` (the owner enabling the
//!    platform is the consent);
//! 6. a factory can rent one more host (and the mode allows the pool) → `provision`;
//! 7. hosts exist but are full → `full` (`DEVICE_CAPACITY`); otherwise `not-ready` (`PLATFORM_NOT_READY` with the missing checks).
//!
//! Phase 2 ([`decide_pool`]) adds the wait queue, scale-up ahead of demand, warm minimums, caps and idle teardown; the service
//! still asks [`choose_placement`] first for what the pool does not decide (a platform that is off, a host it can set up, a
//! named host).
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DEVICE_PLATFORMS, DeviceHostKind, DeviceHostStatus, DevicePlacementMode, DevicePlatform, DevicePoolSettings, DevicePoolWaitReason, DeviceReadinessCheck,
    DeviceReadinessState, DevicesSettings,
};
use std::cmp::Ordering;

/// A host as placement sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacementHost {
    pub id: String,
    pub kind: DeviceHostKind,
    pub platforms: Vec<DevicePlatform>,
    pub status: DeviceHostStatus,
    pub checks: Vec<DeviceReadinessCheck>,
    pub used: i64,
    pub total: i64,
    /// Phase 2: draining hosts take no new lease (absent in TS: false).
    pub draining: bool,
    /// Phase 3: a research host (vphone): only a request naming it lands there (absent in TS: false).
    pub research: bool,
}

/// [`choose_placement`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Placement {
    Host { host_id: String },
    Wait { host_id: String },
    /// `actions`: the fix action ids of its missing checks.
    Setup { host_id: String, actions: Vec<String> },
    Provision { platform: DevicePlatform },
    Full { host_ids: Vec<String> },
    NotReady { host_id: Option<String>, missing: Vec<DeviceReadinessCheck> },
    Disabled,
}

#[derive(Clone, Copy, Debug)]
pub struct PlacementInput<'a> {
    pub platform: DevicePlatform,
    pub hosts: &'a [PlacementHost],
    pub settings: &'a DevicesSettings,
    /// A factory can rent one more host for the platform.
    pub can_provision: bool,
    /// Only this host (the panel's picker on an existing device).
    pub host_id: Option<&'a str>,
}

/// Where one lease request goes now.
pub fn choose_placement(input: PlacementInput<'_>) -> Placement {
    let PlacementInput { platform, settings, .. } = input;
    if !platform_enabled(settings, platform) {
        return Placement::Disabled;
    }
    let mode = settings.pool.placement;
    let hosts: Vec<&PlacementHost> = input
        .hosts
        .iter()
        .filter(|host| host.platforms.contains(&platform))
        .filter(|host| match input.host_id {
            Some(host_id) => host.id == host_id,
            None => {
                !host.research
                    && match mode {
                        DevicePlacementMode::PoolOnly => host.kind != DeviceHostKind::Local,
                        DevicePlacementMode::LocalOnly => host.kind == DeviceHostKind::Local,
                        DevicePlacementMode::PreferLocal => true,
                    }
            }
        })
        .collect();

    if let Some(local) = hosts.iter().find(|host| host.kind == DeviceHostKind::Local && has_room(host)) {
        return Placement::Host { host_id: local.id.clone() };
    }
    let mut fits: Vec<&PlacementHost> = hosts.iter().copied().filter(|host| host.kind != DeviceHostKind::Local && has_room(host)).collect();
    rt::sort::sort_by(&mut fits, |a, b| {
        ownership_rank(a.kind)
            .cmp(&ownership_rank(b.kind))
            .then_with(|| (a.total - a.used).cmp(&(b.total - b.used)))
            .then_with(|| rt::intl::locale_compare(&a.id, &b.id))
    });
    if let Some(fit) = fits.first() {
        return Placement::Host { host_id: fit.id.clone() };
    }

    if let Some(coming) = hosts.iter().find(|host| matches!(host.status, DeviceHostStatus::Starting | DeviceHostStatus::Installing)) {
        return Placement::Wait { host_id: coming.id.clone() };
    }
    if let Some(fixable) = hosts.iter().find(|host| host.status == DeviceHostStatus::NeedsSetup && self_fixable(host)) {
        return Placement::Setup { host_id: fixable.id.clone(), actions: missing_checks(fixable).filter_map(|check| check.fix_action_id.clone()).collect() };
    }
    if input.host_id.is_none() && input.can_provision && mode != DevicePlacementMode::LocalOnly {
        return Placement::Provision { platform };
    }

    let full: Vec<String> = hosts.iter().filter(|host| host.status == DeviceHostStatus::Ready && host.used >= host.total).map(|host| host.id.clone()).collect();
    if !full.is_empty() {
        return Placement::Full { host_ids: full };
    }
    let broken = hosts.iter().find(|host| host.status != DeviceHostStatus::Disabled).or_else(|| hosts.first());
    Placement::NotReady { host_id: broken.map(|host| host.id.clone()), missing: broken.map(|host| missing_checks(host).cloned().collect()).unwrap_or_default() }
}

const fn platform_enabled(settings: &DevicesSettings, platform: DevicePlatform) -> bool {
    match platform {
        DevicePlatform::Android => settings.android.enabled,
        DevicePlatform::Ios => settings.ios.enabled,
    }
}

/// Own machines (paired, free to use) are placed on before rented boxes, which bill by the hour.
const fn ownership_rank(kind: DeviceHostKind) -> u8 {
    match kind {
        DeviceHostKind::Local => 0,
        DeviceHostKind::Byo => 1,
        DeviceHostKind::Box => 2,
    }
}

fn has_room(host: &PlacementHost) -> bool {
    host.status == DeviceHostStatus::Ready && !host.draining && host.used < host.total
}
fn missing_checks(host: &PlacementHost) -> impl Iterator<Item = &DeviceReadinessCheck> {
    host.checks.iter().filter(|check| check.state != DeviceReadinessState::Ok)
}
fn self_fixable(host: &PlacementHost) -> bool {
    missing_checks(host).next().is_some() && missing_checks(host).all(|check| check.fix_action_id.is_some() && check.state != DeviceReadinessState::Working)
}

// Phase 2: the pool scheduler
//
// `decide_pool` is pure: the pool actor (`pool_actor.rs`) hands it every queued request, every host (and every rental in flight,
// as a `pending` host) and the clock, and acts on the answer. Rules:
//
// Placement, per request, oldest first (each takes one slot; the next sees what is left). Research hosts are never placed on.
//   1. this host, unless `pool-only` (a slot is free: ready, not draining, used < total);
//   2. best fit: the owner's own machines before rented hosts, and within each the most loaded ready host with a free slot
//      (packs hosts so idle ones go);
//   3. a starting host's future slot (its total, else the learned/default capacity), soonest first;
//   4. otherwise it needs a new host.
// Scale up, per platform: unless `local-only` and only when a factory quotes a rental:
//   - demand: one host per `per_host_capacity` unmet requests, while `maxHosts` and `maxHourlyUsd` allow. Covered by a standing
//     approval, the factory's own (its quote needs no approval) or the pool's ("Rent device hosts without asking", a known
//     price, this month's spend + the host's whole lifetime within `monthlyCapUsd`), or by a request whose rental the owner
//     approved (its spend card; one card per host). Unapproved requests with no standing approval fail `approval` at once (the
//     agent's next call asks).
//   - ahead of demand (standing approval only): while the pool is in use and fewer than a quarter of a host's slots are free, one
//     more host; and `minWarmHosts` hosts kept up per platform.
// Waiting: a request no host can take waits until `capacityWaitSeconds` after it was made, then fails `DEVICE_CAPACITY` (`budget`
//   when `maxHourlyUsd` was what blocked a rental); at once when no host could ever free a slot. One waiting on a starting host
//   waits up to HOST_WAIT_SECONDS.
// Scale down (the only idle teardown of rented hosts): a drained rented host with no lease goes; a ready rented host idle for
//   `idleTeardownMinutes` goes unless it is one of the platform's `minWarmHosts` or, without it, the pool would rent one more
//   ahead of demand; one that is not ready (unreachable, needs setup) and has no lease goes after the same time (it bills
//   either way). Failed hosts are their factory's to clean up.
// Android hosts never run more than ANDROID_HOST_HARD_CAP devices.

/// No host runs more Android emulators than this (the 17th aborts and may take others down).
const ANDROID_HOST_HARD_CAP: i64 = 16;
/// Devices a new Android pool host is planned with before one was measured (16 vCPU Blacksmith Linux: 8).
const DEFAULT_ANDROID_POOL_CAPACITY: i64 = 8;
/// How long a request may wait on a starting host before it fails.
const HOST_WAIT_SECONDS: i64 = 600;

/// Seconds from renting a host to its first device (~30–40 s Linux with caches; a Mac takes minutes).
const fn host_start_seconds(platform: DevicePlatform) -> i64 {
    match platform {
        DevicePlatform::Android => 40,
        DevicePlatform::Ios => 300,
    }
}

/// A host as the pool sees it (a rental in flight is a `pending` one).
#[derive(Clone, Debug, PartialEq)]
pub struct PoolHost {
    pub id: String,
    pub kind: DeviceHostKind,
    pub platforms: Vec<DevicePlatform>,
    pub status: DeviceHostStatus,
    pub used: i64,
    /// Its capacity; 0 while unknown (a starting host plans with the learned/default one).
    pub total: i64,
    pub draining: bool,
    /// Estimated $/h; `None` when unknown (local and own machines: 0).
    pub hourly_usd: Option<f64>,
    /// When it was rented or started (ms); `None` when unknown.
    pub started_at: Option<i64>,
    /// Since when it has had no lease (ms); `None` while it has one.
    pub idle_since: Option<i64>,
    /// The pool may destroy it (a rented box).
    pub destroyable: bool,
    /// What it was rented as (learned capacity).
    pub provider: Option<String>,
    pub size: Option<String>,
    /// A rental in flight that has no host yet (absent in TS: false).
    pub pending: bool,
    /// Phase 3: a research host (vphone): the pool never places on it (absent in TS: false).
    pub research: bool,
}

/// A lease request waiting for a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolRequest {
    pub id: String,
    pub platform: DevicePlatform,
    pub profile: String,
    pub thread_id: String,
    pub requested_at: i64,
    /// The owner approved a rental for it (its spend card, or the panel's own Open).
    pub rental_approved: bool,
}

/// What renting one more host for a platform means (from the factory's quote).
#[derive(Clone, Debug, PartialEq)]
pub struct PoolRentalOffer {
    pub provider: String,
    pub size: String,
    pub hourly_usd: Option<f64>,
    pub lifetime_minutes: i64,
    /// The factory's own standing approval covers it (its quote's `needs_approval` is false).
    pub pre_approved: bool,
}

/// What a rental would be, per platform; `None`: no factory can rent one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoolOffers {
    pub ios: Option<PoolRentalOffer>,
    pub android: Option<PoolRentalOffer>,
}
impl PoolOffers {
    pub const fn get(&self, platform: DevicePlatform) -> Option<&PoolRentalOffer> {
        match platform {
            DevicePlatform::Ios => self.ios.as_ref(),
            DevicePlatform::Android => self.android.as_ref(),
        }
    }
    pub fn set(&mut self, platform: DevicePlatform, offer: Option<PoolRentalOffer>) {
        match platform {
            DevicePlatform::Ios => self.ios = offer,
            DevicePlatform::Android => self.android = offer,
        }
    }
}

/// `Record<DevicePlatform, number>`: devices a new host is planned with, per platform.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolPerHostCapacity {
    pub ios: i64,
    pub android: i64,
}
impl PoolPerHostCapacity {
    pub const fn get(&self, platform: DevicePlatform) -> i64 {
        match platform {
            DevicePlatform::Ios => self.ios,
            DevicePlatform::Android => self.android,
        }
    }
    pub fn set(&mut self, platform: DevicePlatform, capacity: i64) {
        match platform {
            DevicePlatform::Ios => self.ios = capacity,
            DevicePlatform::Android => self.android = capacity,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PoolLearnedCapacity {
    /// As the file spells it: a newer build's platform matches none here.
    pub platform: String,
    pub provider: String,
    pub size: String,
    pub capacity: i64,
}

#[derive(Clone, Debug)]
pub struct PoolInput<'a> {
    pub settings: &'a DevicesSettings,
    pub hosts: &'a [PoolHost],
    pub requests: &'a [PoolRequest],
    pub now: i64,
    pub offers: PoolOffers,
    pub learned: &'a [PoolLearnedCapacity],
    /// Spend on rented device hosts so far this month (USD).
    pub month_spent_usd: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolPlacement {
    pub request_id: String,
    pub host_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolQueued {
    pub request_id: String,
    pub reason: DevicePoolWaitReason,
    /// The starting host it waits for; `None` for a host still to be rented, or for a release.
    pub host_id: Option<String>,
    pub eta_seconds: Option<i64>,
    /// When it fails if still waiting (ms).
    pub deadline_at: i64,
}

rt::string_enum! {
    pub enum PoolScaleUpReason {
        Demand = "demand",
        Headroom = "headroom",
        Warm = "warm",
    }
}

rt::string_enum! {
    /// [`PoolScaleUp::approved_by`].
    pub enum PoolApproval {
        /// The owner's "Rent device hosts without asking".
        Standing = "standing",
        /// `request_ids[0]`'s approved spend card.
        Request = "request",
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PoolScaleUp {
    pub platform: DevicePlatform,
    pub count: i64,
    pub reason: PoolScaleUpReason,
    pub approved_by: PoolApproval,
    /// The requests the new hosts will take (demand), oldest first.
    pub request_ids: Vec<String>,
    /// Each new host's $/h.
    pub hourly_usd: Option<f64>,
}

rt::string_enum! {
    /// [`PoolScaleDown::reason`].
    pub enum PoolScaleDownReason {
        Idle = "idle",
        Drained = "drained",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolScaleDown {
    pub host_id: String,
    pub reason: PoolScaleDownReason,
}

rt::string_enum! {
    pub enum PoolFailureCode {
        DeviceCapacity = "DEVICE_CAPACITY",
        Budget = "budget",
        Approval = "approval",
        Disabled = "disabled",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolFailure {
    pub request_id: String,
    pub code: PoolFailureCode,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoolDecision {
    pub placements: Vec<PoolPlacement>,
    pub queue: Vec<PoolQueued>,
    pub scale_up: Vec<PoolScaleUp>,
    pub scale_down: Vec<PoolScaleDown>,
    pub failures: Vec<PoolFailure>,
    /// Idle rented hosts kept for `minWarmHosts`.
    pub warm_host_ids: Vec<String>,
    pub per_host_capacity: PoolPerHostCapacity,
}

pub const EPSILON: f64 = 1e-9;

/// The capacity a host may use: Android never above the hard cap.
pub fn host_cap(platform: DevicePlatform, total: i64) -> i64 {
    match platform {
        DevicePlatform::Android => total.min(ANDROID_HOST_HARD_CAP),
        DevicePlatform::Ios => total,
    }
}

/// Devices one new host runs: the learned capacity of the provider + size, else the default.
pub fn planned_capacity(platform: DevicePlatform, settings: &DevicesSettings, learned: &[PoolLearnedCapacity], provider: Option<&str>, size: Option<&str>) -> i64 {
    let hit = match (provider.filter(|provider| !provider.is_empty()), size.filter(|size| !size.is_empty())) {
        (Some(provider), Some(size)) => learned.iter().find(|entry| entry.platform == platform.as_str() && entry.provider == provider && entry.size == size),
        _ => None,
    };
    let fallback = match platform {
        DevicePlatform::Android => DEFAULT_ANDROID_POOL_CAPACITY,
        DevicePlatform::Ios => settings.ios.max_simulators_per_host,
    };
    host_cap(platform, hit.map_or(fallback, |entry| entry.capacity)).max(1)
}

const fn min_warm_hosts(pool: &DevicePoolSettings, platform: DevicePlatform) -> i64 {
    match platform {
        DevicePlatform::Android => pool.min_warm_hosts.android,
        DevicePlatform::Ios => pool.min_warm_hosts.ios,
    }
}

fn is_starting(host: &PoolHost) -> bool {
    host.pending || matches!(host.status, DeviceHostStatus::Starting | DeviceHostStatus::Installing)
}

/// Ready for a lease now (a pending rental never is).
fn is_ready(host: &PoolHost) -> bool {
    host.status == DeviceHostStatus::Ready && !host.pending
}

/// The worst case of one rental: its $/h over its whole lifetime.
fn worst_case_usd(offer: &PoolRentalOffer) -> f64 {
    (offer.hourly_usd.unwrap_or(0.0) * offer.lifetime_minutes as f64) / 60.0
}

impl PoolInput<'_> {
    fn in_scope(&self, host: &PoolHost, platform: DevicePlatform) -> bool {
        host.platforms.contains(&platform)
            && !host.research
            && match self.settings.pool.placement {
                DevicePlacementMode::PoolOnly => host.kind != DeviceHostKind::Local,
                DevicePlacementMode::LocalOnly => host.kind == DeviceHostKind::Local,
                DevicePlacementMode::PreferLocal => true,
            }
    }
    fn slots_of(&self, host: &PoolHost, platform: DevicePlatform) -> i64 {
        let total = if host.total > 0 {
            host.total
        } else if is_starting(host) {
            planned_capacity(platform, self.settings, self.learned, host.provider.as_deref(), host.size.as_deref())
        } else {
            0
        };
        (host_cap(platform, total) - host.used).max(0)
    }
    fn eta(&self, host: &PoolHost, platform: DevicePlatform) -> i64 {
        rt::num::round_i64((host.started_at.unwrap_or(self.now) + host_start_seconds(platform) * 1000 - self.now) as f64 / 1000.0).max(0)
    }
    /// Since when the host has been idle, as far as known.
    fn idle_from(&self, host: &PoolHost) -> i64 {
        host.idle_since.or(host.started_at).unwrap_or(self.now)
    }
    fn offer_of(&self, platform: DevicePlatform) -> Option<&PoolRentalOffer> {
        if self.settings.pool.placement == DevicePlacementMode::LocalOnly { None } else { self.offers.get(platform) }
    }
}

/// Slots left per host this round.
struct Slots<'a> {
    input: &'a PoolInput<'a>,
    /// Ready hosts, now.
    free: IndexMap<&'a str, i64>,
    /// Starting ones, later.
    future: IndexMap<&'a str, i64>,
    /// Hosts this decision gave a request to (not idle).
    busy: IndexSet<&'a str>,
}
impl<'a> Slots<'a> {
    fn room(&mut self, host: &'a PoolHost, platform: DevicePlatform) -> i64 {
        let input = self.input;
        *self.free.entry(&host.id).or_insert_with(|| if is_ready(host) { input.slots_of(host, platform) } else { 0 })
    }
    /// What a pool host has left, whether or not a request was tried on it.
    fn left(&self, host: &PoolHost, platform: DevicePlatform) -> i64 {
        let seen = if is_ready(host) { &self.free } else { &self.future };
        seen.get(host.id.as_str()).copied().unwrap_or_else(|| self.input.slots_of(host, platform))
    }
    fn future_room(&mut self, host: &'a PoolHost, platform: DevicePlatform) -> i64 {
        let input = self.input;
        *self.future.entry(&host.id).or_insert_with(|| input.slots_of(host, platform))
    }
}

/// New hosts planned for a platform, and their slots left after the demand they take.
#[derive(Clone, Copy, Default)]
struct Planned {
    hosts: i64,
    spare: i64,
}

/// The rentals decided so far, against the caps.
struct Rentals<'a> {
    pool: &'a DevicePoolSettings,
    month_spent_usd: f64,
    host_count: i64,
    hourly: f64,
    planned_worst_usd: f64,
    planned: IndexMap<DevicePlatform, Planned>,
    per_host_capacity: PoolPerHostCapacity,
    scale_up: Vec<PoolScaleUp>,
}
impl Rentals<'_> {
    /// The factory's own standing approval (its spend rules: e.g. "Rent Mac hosts without asking" within `ios.monthlyCapUsd`), or
    /// the pool's ("Rent device hosts without asking" within `pool.monthlyCapUsd`).
    fn standing(&self, offer: &PoolRentalOffer) -> bool {
        offer.pre_approved
            || (offer.hourly_usd.is_some()
                && self.pool.rent_without_asking
                && self.month_spent_usd + self.planned_worst_usd + worst_case_usd(offer) <= self.pool.monthly_cap_usd + EPSILON)
    }
    /// What blocks one more rental (a hard cap), or `None`.
    fn cap_block(&self, offer: &PoolRentalOffer) -> Option<Blocked> {
        if self.host_count + 1 > self.pool.max_hosts {
            return Some(Blocked::Capacity);
        }
        if self.hourly + offer.hourly_usd.unwrap_or(0.0) > self.pool.max_hourly_usd + EPSILON {
            return Some(Blocked::Budget);
        }
        None
    }
    fn planned(&self, platform: DevicePlatform) -> Planned {
        self.planned.get(&platform).copied().unwrap_or_default()
    }
    fn rent(&mut self, platform: DevicePlatform, offer: &PoolRentalOffer, reason: PoolScaleUpReason, approved_by: PoolApproval, request_ids: Vec<String>) {
        self.host_count += 1;
        self.hourly += offer.hourly_usd.unwrap_or(0.0);
        self.planned_worst_usd += worst_case_usd(offer);
        let plan = self.planned(platform);
        let spare = plan.spare + self.per_host_capacity.get(platform) - request_ids.len() as i64;
        self.planned.insert(platform, Planned { hosts: plan.hosts + 1, spare });
        match self.scale_up.last_mut() {
            Some(last)
                if approved_by == PoolApproval::Standing && last.platform == platform && last.reason == reason && last.approved_by == PoolApproval::Standing =>
            {
                last.count += 1;
                last.request_ids.extend(request_ids);
            }
            _ => self.scale_up.push(PoolScaleUp { platform, count: 1, reason, approved_by, request_ids, hourly_usd: offer.hourly_usd }),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Blocked {
    Capacity,
    Budget,
    Approval,
}

/// What the pool does now: placements, waits, rentals, teardowns and refusals.
pub fn decide_pool(input: PoolInput<'_>) -> PoolDecision {
    let input = &input;
    let (settings, now) = (input.settings, input.now);
    let pool = &settings.pool;
    let mode = pool.placement;
    let host_wait_ms = HOST_WAIT_SECONDS * 1000;
    let mut decision = PoolDecision::default();
    for &platform in DEVICE_PLATFORMS {
        let offer = input.offers.get(platform);
        let capacity = planned_capacity(platform, settings, input.learned, offer.map(|offer| offer.provider.as_str()), offer.map(|offer| offer.size.as_str()));
        decision.per_host_capacity.set(platform, capacity);
    }
    let mut slots = Slots { input, free: IndexMap::new(), future: IndexMap::new(), busy: IndexSet::new() };

    // Placement
    let mut unmet: IndexMap<DevicePlatform, Vec<&PoolRequest>> = IndexMap::new();
    let mut requests: Vec<&PoolRequest> = input.requests.iter().collect();
    rt::sort::sort_by(&mut requests, |a, b| a.requested_at.cmp(&b.requested_at).then_with(|| rt::intl::locale_compare(&a.id, &b.id)));
    for request in requests {
        let platform = request.platform;
        if !platform_enabled(settings, platform) {
            decision.failures.push(PoolFailure { request_id: request.id.clone(), code: PoolFailureCode::Disabled });
            continue;
        }
        let hosts: Vec<&PoolHost> = input.hosts.iter().filter(|host| input.in_scope(host, platform) && !host.draining).collect();
        let local = if mode == DevicePlacementMode::PoolOnly {
            None
        } else {
            hosts.iter().copied().find(|host| host.kind == DeviceHostKind::Local && slots.room(host, platform) > 0)
        };
        let fit = local.or_else(|| {
            let mut fits: Vec<(&PoolHost, i64)> = Vec::new();
            for host in hosts.iter().copied().filter(|host| host.kind != DeviceHostKind::Local) {
                let room = slots.room(host, platform);
                if room > 0 {
                    fits.push((host, room));
                }
            }
            first_by(fits, |(a, room_a), (b, room_b)| {
                ownership_rank(a.kind).cmp(&ownership_rank(b.kind)).then_with(|| room_a.cmp(room_b)).then_with(|| rt::intl::locale_compare(&a.id, &b.id))
            })
            .map(|(host, _)| host)
        });
        if let Some(host) = fit {
            let left = slots.room(host, platform) - 1;
            slots.free.insert(&host.id, left);
            slots.busy.insert(&host.id);
            decision.placements.push(PoolPlacement { request_id: request.id.clone(), host_id: host.id.clone() });
            continue;
        }
        let mut starting: Vec<&PoolHost> = Vec::new();
        for host in hosts.into_iter().filter(|host| is_starting(host)) {
            if slots.future_room(host, platform) > 0 {
                starting.push(host);
            }
        }
        let coming = first_by(starting, |a, b| input.eta(a, platform).cmp(&input.eta(b, platform)).then_with(|| rt::intl::locale_compare(&a.id, &b.id)));
        if let Some(coming) = coming {
            let left = slots.future_room(coming, platform) - 1;
            slots.future.insert(&coming.id, left);
            slots.busy.insert(&coming.id);
            if now - request.requested_at >= host_wait_ms {
                decision.failures.push(PoolFailure { request_id: request.id.clone(), code: PoolFailureCode::DeviceCapacity });
                continue;
            }
            decision.queue.push(PoolQueued {
                request_id: request.id.clone(),
                reason: DevicePoolWaitReason::HostStarting,
                host_id: (!coming.pending).then(|| coming.id.clone()),
                eta_seconds: Some(input.eta(coming, platform)),
                deadline_at: request.requested_at + host_wait_ms,
            });
            continue;
        }
        unmet.entry(platform).or_default().push(request);
    }

    // Scale up
    let pool_hosts: Vec<&PoolHost> = input.hosts.iter().filter(|host| host.kind == DeviceHostKind::Box).collect();
    let mut rentals = Rentals {
        pool,
        month_spent_usd: input.month_spent_usd,
        host_count: pool_hosts.len() as i64,
        hourly: pool_hosts.iter().fold(0.0, |sum, host| sum + host.hourly_usd.unwrap_or(0.0)),
        planned_worst_usd: 0.0,
        planned: IndexMap::new(),
        per_host_capacity: decision.per_host_capacity,
        scale_up: Vec::new(),
    };

    for &platform in DEVICE_PLATFORMS {
        let mut remaining = unmet.get(&platform).cloned().unwrap_or_default();
        if remaining.is_empty() {
            continue;
        }
        let offer = input.offer_of(platform);
        let per = decision.per_host_capacity.get(platform) as usize;
        let mut blocked = if offer.is_some() { None } else { Some(Blocked::Capacity) };
        while let Some(offer) = offer
            && !remaining.is_empty()
        {
            if let Some(cap) = rentals.cap_block(offer) {
                blocked = Some(cap);
                break;
            }
            let (group, approved_by) = if rentals.standing(offer) {
                (remaining.iter().copied().take(per).collect::<Vec<_>>(), PoolApproval::Standing)
            } else {
                // One approved card rents one host; the host then serves whoever is next in line too.
                let Some(approver) = remaining.iter().copied().find(|request| request.rental_approved) else {
                    blocked = Some(Blocked::Approval);
                    break;
                };
                let others = remaining.iter().copied().filter(|request| !std::ptr::eq(*request, approver));
                (std::iter::once(approver).chain(others).take(per).collect(), PoolApproval::Request)
            };
            rentals.rent(platform, offer, PoolScaleUpReason::Demand, approved_by, group.iter().map(|request| request.id.clone()).collect());
            for request in &group {
                decision.queue.push(PoolQueued {
                    request_id: request.id.clone(),
                    reason: DevicePoolWaitReason::HostStarting,
                    host_id: None,
                    eta_seconds: Some(host_start_seconds(platform)),
                    deadline_at: request.requested_at + host_wait_ms,
                });
            }
            remaining.retain(|request| !group.iter().any(|taken| std::ptr::eq(*taken, *request)));
        }
        // What is left waits for a release (or fails).
        let could_free = input.hosts.iter().any(|host| {
            input.in_scope(host, platform)
                && !host.draining
                && (host.status == DeviceHostStatus::Ready || is_starting(host))
                && (host.used > 0 || is_starting(host))
        });
        for request in remaining {
            if blocked == Some(Blocked::Approval) {
                decision.failures.push(PoolFailure { request_id: request.id.clone(), code: PoolFailureCode::Approval });
                continue;
            }
            let budget = blocked == Some(Blocked::Budget);
            let deadline_at = request.requested_at + pool.capacity_wait_seconds * 1000;
            if now >= deadline_at || !could_free {
                let code = if budget { PoolFailureCode::Budget } else { PoolFailureCode::DeviceCapacity };
                decision.failures.push(PoolFailure { request_id: request.id.clone(), code });
                continue;
            }
            let reason = if budget { DevicePoolWaitReason::Budget } else { DevicePoolWaitReason::Capacity };
            decision.queue.push(PoolQueued { request_id: request.id.clone(), reason, host_id: None, eta_seconds: None, deadline_at });
        }
    }

    // Whether a platform is in use with fewer than a quarter of a host's slots free on `hosts` and the planned ones.
    let short_of_headroom = |platform: DevicePlatform, hosts: &[&PoolHost], plan: Planned| {
        let in_use = plan.hosts > 0 || hosts.iter().any(|host| host.used > 0 || slots.busy.contains(host.id.as_str()));
        let spare = plan.spare + hosts.iter().map(|host| slots.left(host, platform)).sum::<i64>();
        // ceil(perHostCapacity / 4)
        in_use && spare < ((decision.per_host_capacity.get(platform) + 3) / 4).max(1)
    };

    // Ahead of demand: headroom while in use, and the warm minimum (standing approval only).
    for &platform in DEVICE_PLATFORMS {
        let Some(offer) = input.offer_of(platform).filter(|_| platform_enabled(settings, platform)) else { continue };
        let mine: Vec<&PoolHost> = pool_hosts
            .iter()
            .copied()
            .filter(|host| host.platforms.contains(&platform) && !host.draining && (host.status == DeviceHostStatus::Ready || is_starting(host)))
            .collect();
        let plan = rentals.planned(platform);
        let up = mine.len() as i64 + plan.hosts;
        let want_warm = (min_warm_hosts(pool, platform) - up).max(0);
        let want_headroom = i64::from(short_of_headroom(platform, &mine, plan));
        for index in 0..want_warm.max(want_headroom) {
            if rentals.cap_block(offer).is_some() || !rentals.standing(offer) {
                break;
            }
            let reason = if index < want_warm { PoolScaleUpReason::Warm } else { PoolScaleUpReason::Headroom };
            rentals.rent(platform, offer, reason, PoolApproval::Standing, Vec::new());
        }
    }

    // Scale down
    let mut gone: IndexSet<&str> = IndexSet::new();
    let unused = |host: &PoolHost| host.used == 0 && !slots.busy.contains(host.id.as_str());
    for host in &pool_hosts {
        if host.destroyable && !host.pending && host.draining && unused(host) {
            decision.scale_down.push(PoolScaleDown { host_id: host.id.clone(), reason: PoolScaleDownReason::Drained });
            gone.insert(&host.id);
        }
    }
    let idle_ms = pool.idle_teardown_minutes * 60_000;
    for host in &pool_hosts {
        // Not ready, not on its way either, and not its factory's to clean up.
        let settled = matches!(
            host.status,
            DeviceHostStatus::Ready | DeviceHostStatus::Starting | DeviceHostStatus::Installing | DeviceHostStatus::Failed | DeviceHostStatus::Stopping
        );
        if host.destroyable && !host.pending && !gone.contains(host.id.as_str()) && !settled && unused(host) && now - input.idle_from(host) >= idle_ms {
            decision.scale_down.push(PoolScaleDown { host_id: host.id.clone(), reason: PoolScaleDownReason::Idle });
            gone.insert(&host.id);
        }
    }
    for &platform in DEVICE_PLATFORMS {
        let keep = if mode == DevicePlacementMode::LocalOnly { 0 } else { min_warm_hosts(pool, platform) };
        let up: Vec<&PoolHost> = pool_hosts
            .iter()
            .copied()
            .filter(|host| {
                host.platforms.contains(&platform)
                    && !host.draining
                    && !gone.contains(host.id.as_str())
                    && (host.status == DeviceHostStatus::Ready || is_starting(host))
            })
            .collect();
        let mut count = up.len() as i64 + rentals.planned(platform).hosts;
        let mut idle: Vec<&PoolHost> = up.iter().copied().filter(|host| is_ready(host) && unused(host)).collect();
        rt::sort::sort_by(&mut idle, |a, b| input.idle_from(a).cmp(&input.idle_from(b)).then_with(|| rt::intl::locale_compare(&a.id, &b.id)));
        let offer = input.offer_of(platform).filter(|_| platform_enabled(settings, platform));
        // Without `host` the pool would rent one more ahead of demand (whatever this month's spend: it falls with the host).
        let rented_again = |host: &PoolHost, gone: &IndexSet<&str>| {
            let left = |entry: &PoolHost| entry.id != host.id && !gone.contains(entry.id.as_str());
            let (count, hourly) = pool_hosts
                .iter()
                .filter(|entry| !left(entry))
                .fold((rentals.host_count, rentals.hourly), |(count, hourly), entry| (count - 1, hourly - entry.hourly_usd.unwrap_or(0.0)));
            offer.is_some_and(|offer| {
                (offer.pre_approved || (pool.rent_without_asking && offer.hourly_usd.is_some()))
                    && count < pool.max_hosts
                    && hourly + offer.hourly_usd.unwrap_or(0.0) <= pool.max_hourly_usd + EPSILON
            }) && short_of_headroom(platform, &up.iter().copied().filter(|entry| left(entry)).collect::<Vec<_>>(), rentals.planned(platform))
        };
        for host in idle {
            if gone.contains(host.id.as_str()) {
                continue;
            }
            if host.destroyable && now - input.idle_from(host) >= idle_ms && count > keep && !rented_again(host, &gone) {
                decision.scale_down.push(PoolScaleDown { host_id: host.id.clone(), reason: PoolScaleDownReason::Idle });
                gone.insert(&host.id);
                count -= 1;
            } else if !decision.warm_host_ids.contains(&host.id)
                && (decision.warm_host_ids.iter().filter(|id| up.iter().any(|entry| entry.id == **id)).count() as i64) < keep
            {
                decision.warm_host_ids.push(host.id.clone());
            }
        }
    }
    decision.scale_up = rentals.scale_up;
    decision
}

/// `list.sort(compare)[0]`.
fn first_by<T>(mut list: Vec<T>, compare: impl FnMut(&T, &T) -> Ordering) -> Option<T> {
    rt::sort::sort_by(&mut list, compare);
    list.into_iter().next()
}

#[cfg(test)]
#[path = "pool_test.rs"]
mod pool_test;
