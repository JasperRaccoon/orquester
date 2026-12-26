//! Port of apps/daemon/src/devices/pool.ts: where a new lease goes (devices spec §6; phase 2 §2.3–2.4 extends it into the pool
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
use orq_api_5::api_pkg::{DeviceHostKind, DeviceHostStatus, DevicePlatform, DevicePoolWaitReason, DeviceReadinessCheck, DevicesSettings};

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
    todo!()
}

// Phase 2: the pool scheduler (phase 2 spec goals 3, 4, 5, 8, 10; §4)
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
//   waits up to `host_wait_seconds`.
// Scale down (the only idle teardown of rented hosts): a drained rented host with no lease goes; a ready rented host idle for
//   `idleTeardownMinutes` goes unless it is one of the platform's `minWarmHosts`; one that is not ready (unreachable, needs setup)
//   and has no lease goes after the same time (it bills either way). Failed hosts are their factory's to clean up.
// Android hosts never run more than ANDROID_HOST_HARD_CAP devices (spike §3).

/// No host runs more Android emulators than this (the 17th aborts and may take others down; spike §3).
const ANDROID_HOST_HARD_CAP: i64 = 16;
/// Devices a new Android pool host is planned with before one was measured (16 vCPU Blacksmith Linux: 8; spike §3).
const DEFAULT_ANDROID_POOL_CAPACITY: i64 = 8;
/// How long a request may wait on a starting host before it fails.
const DEFAULT_HOST_WAIT_SECONDS: i64 = 600;

/// Seconds from renting a host to its first device (spike §3: ~30–40 s Linux with caches; a Mac takes minutes).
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
    /// 600 when `None`.
    pub host_wait_seconds: Option<i64>,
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
    todo!()
}

/// Devices one new host runs: the learned capacity of the provider + size, else the default.
pub fn planned_capacity(platform: DevicePlatform, settings: &DevicesSettings, learned: &[PoolLearnedCapacity], provider: Option<&str>, size: Option<&str>) -> i64 {
    todo!()
}

/// What the pool does now: placements, waits, rentals, teardowns and refusals.
pub fn decide_pool(input: PoolInput<'_>) -> PoolDecision {
    todo!()
}
