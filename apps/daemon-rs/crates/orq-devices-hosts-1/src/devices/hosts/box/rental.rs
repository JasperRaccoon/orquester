//! Port of apps/daemon/src/devices/hosts/box/rental.ts: what renting one more Mac device host means, from Settings → Devices. The
//! provider, size, image and lifetime the box service is asked for, its price, and whether the owner's standing approval covers it:
//! "Rent device hosts without asking" (`pool.rent_without_asking`, the one switch for every platform) up to `pool.monthly_cap_usd`,
//! counting what device hosts spent this month AND what the running ones are committed to until their time limit
//! ([`device_host_spend`]).
use orq_api_5::api_pkg::{BoxSizeOffer, DevicesSettings};
use orq_boxes_github_1::boxes::github::workflow_template::{BLACKSMITH_IMAGES, BLACKSMITH_SIZES, blacksmith_runner_label};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::summary::month_cost_usd;
use rt::{date, num};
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
    let ios = &settings.ios;
    let (provider, size, lifetime_minutes) = (ios.provider.clone(), &ios.size, ios.lifetime_minutes);
    if provider == "blacksmith" {
        for candidate in BLACKSMITH_SIZES {
            let id = candidate.id.as_str();
            for image in std::iter::once(None).chain(BLACKSMITH_IMAGES.iter().map(|image| Some(image.id.as_str()))) {
                let label = image.map_or_else(|| id.to_owned(), |image| blacksmith_runner_label(id, image));
                if label != *size {
                    continue;
                }
                return DeviceHostRentalSpec {
                    provider,
                    size: id.to_owned(),
                    size_label: candidate.label.to_owned(),
                    image: image.map(str::to_owned),
                    hourly_usd: Some(num::round(candidate.per_minute_usd * 60.0 * 100.0) / 100.0),
                    lifetime_minutes,
                };
            }
        }
    }
    let offer = offers.iter().find(|entry| entry.id == *size);
    DeviceHostRentalSpec {
        provider,
        size: size.clone(),
        size_label: offer.map_or(size, |offer| &offer.label).clone(),
        image: None,
        hourly_usd: offer.and_then(|offer| offer.hourly_usd),
        lifetime_minutes,
    }
}

/// Device-host spend (USD): today and this month so far (UTC), and what running hosts are committed to until their time limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostSpend {
    pub today_usd: f64,
    pub month_usd: f64,
    pub committed_usd: f64,
}

const HOUR_MS: f64 = 3_600_000.0;

/// Spend on device-host boxes from their records (`registry.list()`): the one source the box factory's approval and the device pool
/// both read. `committed_usd`: every live device-host box's $/h until its deadline (a running Mac bills until it is destroyed or its
/// time limit ends).
pub fn device_host_spend(records: &[Rc<StoredBox>], now: i64) -> DeviceHostSpend {
    let today = date::fields(now as f64);
    let day_start = date::utc(today.year, today.month, today.day, 0, 0, 0, 0);
    let mut spend = DeviceHostSpend::default();
    for record in records {
        if record.purpose != "device-host" {
            continue;
        }
        let month = month_cost_usd(record, now);
        spend.month_usd += month;
        // The month's cost up to midnight (midnight is never before the month's start).
        spend.today_usd += num::max(0.0, month - month_cost_usd(record, day_start));
        let text = |at: &Option<Option<String>>| at.clone().flatten().filter(|at| !at.is_empty());
        let live = record.state != "destroyed" && text(&record.destroyed_at).is_none();
        let deadline = text(&record.deadline_at).map_or(f64::NAN, |at| date::parse(&at));
        if live
            && let Some(hourly) = record.hourly_usd.flatten()
            && deadline.is_finite()
            && deadline > now as f64
        {
            spend.committed_usd += hourly * (deadline - now as f64) / HOUR_MS;
        }
    }
    spend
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
    if !settings.pool.rent_without_asking {
        return true;
    }
    let Some(hourly_usd) = spec.hourly_usd else { return true };
    let RentalSpent(spent) = spend.into();
    let worst_case = hourly_usd * spec.lifetime_minutes as f64 / 60.0;
    spent + worst_case > settings.pool.monthly_cap_usd + 1e-9
}

#[cfg(test)]
#[path = "rental_test.rs"]
mod rental_test;
