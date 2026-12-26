//! Port of apps/daemon/src/devices/hosts/box/rental.ts: what renting one more Mac device host means, from Settings → Devices. The
//! provider, size, image and lifetime the box service is asked for, its price, and whether the owner's standing approval covers it:
//! "Rent device hosts without asking" (`pool.rent_without_asking`, the one switch for every platform) up to `pool.monthly_cap_usd`,
//! counting what device hosts spent this month AND what the running ones are committed to until their time limit
//! ([`device_host_spend`]).
use orq_api_5::api_pkg::{BoxSizeOffer, DevicesSettings};
use orq_config_3::config_pkg::StoredBox;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostRentalSpec {
    pub provider: String,
    /// The provider's size id (Blacksmith: `6vcpu`).
    pub size: String,
    pub size_label: String,
    /// The OS image (Blacksmith: `macos-26`); `None`: the provider's default.
    pub image: Option<String>,
    pub hourly_usd: Option<f64>,
    #[serde(with = "rt::serde_ext::int")]
    pub lifetime_minutes: i64,
}

/// The rental of one Mac host. `settings.ios.size` names a Blacksmith runner label (`blacksmith-6vcpu-macos-26`) or a provider size
/// id; other providers' labels and prices come from their `offers` when known (`&[]`: none).
pub fn ios_rental_spec(settings: &DevicesSettings, offers: &[BoxSizeOffer]) -> DeviceHostRentalSpec {
    todo!()
}

/// Device-host spend (USD): today and this month so far (UTC), and what running hosts are committed to until their time limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostSpend {
    pub today_usd: f64,
    pub month_usd: f64,
    pub committed_usd: f64,
}

/// Spend on device-host boxes from their records (`registry.list()`): the one source the box factory's approval and the device pool
/// both read. `committed_usd`: every live device-host box's $/h until its deadline (a running Mac bills until it is destroyed or its
/// time limit ends).
pub fn device_host_spend(records: &[Rc<StoredBox>], now: i64) -> DeviceHostSpend {
    todo!()
}

/// The `spend` of [`rental_needs_approval`]: the USD already spent or committed. A [`DeviceHostSpend`] counts its month and what is
/// committed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RentalSpent(pub f64);
impl From<f64> for RentalSpent {
    fn from(usd: f64) -> Self {
        Self(usd)
    }
}
impl From<DeviceHostSpend> for RentalSpent {
    fn from(spend: DeviceHostSpend) -> Self {
        Self(spend.month_usd + spend.committed_usd)
    }
}
impl From<&DeviceHostSpend> for RentalSpent {
    fn from(spend: &DeviceHostSpend) -> Self {
        (*spend).into()
    }
}

/// The owner's standing approval covers a rental when "Rent device hosts without asking" (`pool.rent_without_asking`) is on, the
/// price is known, and this month's device-host spending, plus what running hosts are committed to, plus the new host's whole
/// lifetime stays within `pool.monthly_cap_usd`. Otherwise the requesting chat needs a `spend` card. Reads `hourly_usd` and
/// `lifetime_minutes` of `spec`.
pub fn rental_needs_approval(settings: &DevicesSettings, spec: &DeviceHostRentalSpec, spend: impl Into<RentalSpent>) -> bool {
    todo!()
}
