//! Port of apps/daemon/src/boxes/providers/price-tables.ts
//!
//! Bundled prices for the VM providers whose APIs expose no prices (or not the part we need, like Windows licence fees). Offers
//! built from these tables say `price_source: Table`. Every figure is the provider's public list price, USD per hour unless the
//! constant says otherwise, checked on the date in the table's comment; refresh them when a provider changes its price list.
use indexmap::IndexMap;
use std::sync::LazyLock;

/// EUR → USD for providers that bill in euros (Hetzner, IONOS, OVH, Scaleway, Exoscale, UpCloud). A constant on purpose: prices are
/// estimates shown before renting, and a fixed rate keeps them stable between page loads. ECB reference rate, rounded, as of
/// 2026-10-19.
pub const EUR_TO_USD: f64 = 1.16;

/// Hours in a billing month, for providers that publish monthly prices and bill hourly up to a cap.
pub const HOURS_PER_MONTH: f64 = 730.0;

pub fn eur_to_usd(eur: f64) -> f64 {
    eur * EUR_TO_USD
}

/// Round a price to 4 decimals (sub-cent hourly prices stay visible).
pub fn round_usd(value: f64) -> f64 {
    rt::num::round(value * 10_000.0) / 10_000.0
}

pub fn monthly_to_hourly(monthly: f64) -> f64 {
    monthly / HOURS_PER_MONTH
}

// Vultr (checked 2026-10-19)

/// Vultr bills Windows Server licences on top of the plan: $16 per vCPU per month, prorated hourly like the plan itself. `/v2/plans`
/// and `/v2/os` do not carry it.
pub const VULTR_WINDOWS_LICENCE_USD_PER_VCPU_MONTH: f64 = 16.0;

// OVHcloud (checked 2026-10-19)

/// CAD → USD for OVHcloud Canada (`ovh-ca`), whose public catalog is priced in Canadian dollars. Prices themselves come live from
/// the catalog; only the rate is fixed, like [`EUR_TO_USD`]. An approximate rate, rounded, set on 2026-10-19; refresh it with the
/// EUR rate.
pub const OVH_CAD_TO_USD: f64 = 0.72;

// Oracle Cloud Infrastructure (checked 2026-10-19)

/// OCI list prices (USD, pay as you go) by part number, as the public price list API
/// (`https://apexapps.oracle.com/pls/apex/cetools/api/v1/products/`, `lastUpdated` 2026-10-08) reported them on 2026-10-19. The
/// Oracle adapter reads that API live and falls back to this table when it is unreachable. OCI prices are the same in every
/// commercial region. Compute parts are per OCPU-hour or per GB-hour; block volume parts per GB-month. A1 shows the paid tier: the
/// first 3,000 OCPU-hours and 18,000 GB-hours of A1 a month are free per tenancy.
pub static ORACLE_PART_PRICES_USD: LazyLock<IndexMap<&'static str, f64>> = LazyLock::new(|| {
    IndexMap::from([
        // Compute - Standard - E4 - OCPU / Memory.
        ("B93113", 0.025),
        ("B93114", 0.0015),
        // Compute - Standard - E5 - OCPU / Memory.
        ("B97384", 0.03),
        ("B97385", 0.002),
        // OCI - Compute - Standard - E6 - OCPU / Memory.
        ("B111129", 0.03),
        ("B111130", 0.002),
        // Compute - Standard - X9 (VM.Standard3.Flex) - OCPU / Memory.
        ("B94176", 0.04),
        ("B94177", 0.0015),
        // Compute - Standard - A1 (Ampere Arm) - OCPU / Memory, paid tier.
        ("B93297", 0.01),
        ("B93298", 0.0015),
        // Compute - Windows OS, per OCPU-hour.
        ("B88318", 0.092),
        // Storage - Block Volume - Storage, per GB-month.
        ("B91961", 0.0255),
        // Storage - Block Volume - Performance Units, per VPU per GB-month (Balanced = 10 VPUs).
        ("B91962", 0.0017),
    ])
});

// Fly.io Machines (checked 2026-10-19)

rt::string_enum! {
    /// Fly's two vCPU kinds.
    pub enum FlyCpuKind { Shared = "shared", Performance = "performance" }
}

/// A figure per [`FlyCpuKind`] (TS `Record<"shared" | "performance", number>`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlyPerCpuKind {
    pub shared: f64,
    pub performance: f64,
}
impl FlyPerCpuKind {
    pub const fn get(&self, kind: FlyCpuKind) -> f64 {
        match kind {
            FlyCpuKind::Shared => self.shared,
            FlyCpuKind::Performance => self.performance,
        }
    }
}

/// Fly has no pricing API. These are the constants of the calculator on https://fly.io/docs/about/pricing/: a preset costs its vCPUs
/// plus the RAM above what the preset includes (¼ GB per shared vCPU, 2 GB per performance vCPU), per second while started, at the
/// Ashburn (iad) price; other regions multiply the whole price (below). A started Machine's rootfs is not billed separately (stopped
/// Machines pay $0.15/GB-month for it; boxes never stop).
pub const FLY_USD_PER_VCPU_SECOND: FlyPerCpuKind = FlyPerCpuKind { shared: 8.465e-7, performance: 1.2732e-5 };
pub const FLY_INCLUDED_RAM_GB_PER_VCPU: FlyPerCpuKind = FlyPerCpuKind { shared: 0.25, performance: 2.0 };
pub const FLY_USD_PER_RAM_GB_SECOND: f64 = 2.316e-6;

/// Fly's per-region price multiplier (iad and ewr are the 1.0 baseline).
pub static FLY_REGION_PRICE_MULTIPLIERS: LazyLock<IndexMap<&'static str, f64>> = LazyLock::new(|| {
    IndexMap::from([
        ("ams", 1.038461538),
        ("arn", 1.038461538),
        ("cdg", 1.134615385),
        ("dfw", 1.25),
        ("ewr", 1.0),
        ("fra", 1.153846154),
        ("gru", 1.615384615),
        ("iad", 1.0),
        ("jnb", 1.302884615),
        ("lax", 1.199519231),
        ("lhr", 1.134615385),
        ("nrt", 1.307692308),
        ("ord", 1.25),
        ("sin", 1.269230769),
        ("sjc", 1.192307692),
        ("syd", 1.269230769),
        ("yyz", 1.115384615),
    ])
});

// Morph Cloud (checked 2026-10-19)

/// Morph bills Morph Compute Units: one MCU is 1 vCPU-hour, 4 GB RAM-hours or 16 GB disk-hours, and a machine uses
/// max(vCPUs, ⌈RAM / 4 GiB⌉, ⌈disk / 16 GiB⌉) MCUs per hour. The pay-as-you-go rate is $0.05 per MCU; paid plans include MCUs at a
/// discount, which the shown price ignores (https://cloud.morph.so/web/subscribe).
pub const MORPH_USD_PER_MCU: f64 = 0.05;
pub const MORPH_MCU_RAM_GB: f64 = 4.0;
pub const MORPH_MCU_DISK_GB: f64 = 16.0;

// Civo (checked 2026-10-19)

rt::string_enum! {
    pub enum CivoInstanceFamily { Standard = "standard", Cpu = "cpu", Performance = "performance", Ram = "ram" }
}

/// One row of [`CIVO_INSTANCE_HOURLY_USD`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CivoInstancePrice {
    pub family: CivoInstanceFamily,
    pub vcpu: f64,
    pub ram_gb: f64,
    pub hourly_usd: f64,
}

/// Civo compute instance list prices, USD per hour, from https://www.civo.com/pricing ("Compute" tables). `/v2/sizes` carries no
/// prices and the page names sizes only by family and vCPU/RAM, so entries are matched on those. Transfer is free and the page lists
/// no IPv4 fee.
pub static CIVO_INSTANCE_HOURLY_USD: &[CivoInstancePrice] = &[
    CivoInstancePrice { family: CivoInstanceFamily::Standard, vcpu: 1.0, ram_gb: 1.0, hourly_usd: 0.00744 },
    CivoInstancePrice { family: CivoInstanceFamily::Standard, vcpu: 1.0, ram_gb: 2.0, hourly_usd: 0.014881 },
    CivoInstancePrice { family: CivoInstanceFamily::Standard, vcpu: 2.0, ram_gb: 4.0, hourly_usd: 0.029762 },
    CivoInstancePrice { family: CivoInstanceFamily::Standard, vcpu: 4.0, ram_gb: 8.0, hourly_usd: 0.059524 },
    CivoInstancePrice { family: CivoInstanceFamily::Standard, vcpu: 6.0, ram_gb: 16.0, hourly_usd: 0.119048 },
    CivoInstancePrice { family: CivoInstanceFamily::Standard, vcpu: 8.0, ram_gb: 32.0, hourly_usd: 0.238095 },
    CivoInstancePrice { family: CivoInstanceFamily::Cpu, vcpu: 8.0, ram_gb: 16.0, hourly_usd: 0.190476 },
    CivoInstancePrice { family: CivoInstanceFamily::Cpu, vcpu: 16.0, ram_gb: 32.0, hourly_usd: 0.380952 },
    CivoInstancePrice { family: CivoInstanceFamily::Cpu, vcpu: 32.0, ram_gb: 64.0, hourly_usd: 0.761905 },
    CivoInstancePrice { family: CivoInstanceFamily::Cpu, vcpu: 64.0, ram_gb: 128.0, hourly_usd: 1.52381 },
    CivoInstancePrice { family: CivoInstanceFamily::Performance, vcpu: 4.0, ram_gb: 16.0, hourly_usd: 0.119055 },
    CivoInstancePrice { family: CivoInstanceFamily::Performance, vcpu: 8.0, ram_gb: 32.0, hourly_usd: 0.238096 },
    CivoInstancePrice { family: CivoInstanceFamily::Performance, vcpu: 16.0, ram_gb: 64.0, hourly_usd: 0.476192 },
    CivoInstancePrice { family: CivoInstanceFamily::Performance, vcpu: 32.0, ram_gb: 128.0, hourly_usd: 0.952384 },
    CivoInstancePrice { family: CivoInstanceFamily::Ram, vcpu: 2.0, ram_gb: 16.0, hourly_usd: 0.107137 },
    CivoInstancePrice { family: CivoInstanceFamily::Ram, vcpu: 4.0, ram_gb: 32.0, hourly_usd: 0.214288 },
    CivoInstancePrice { family: CivoInstanceFamily::Ram, vcpu: 8.0, ram_gb: 64.0, hourly_usd: 0.428575 },
    CivoInstancePrice { family: CivoInstanceFamily::Ram, vcpu: 16.0, ram_gb: 128.0, hourly_usd: 0.857137 },
];

// Scaleway (checked 2026-10-19)

/// Scaleway's Instance prices (live from `/products/servers`) exclude storage and the public IPv4
/// (https://www.scaleway.com/en/pricing/virtual-instances/). Boxes boot from a Block Storage volume at the default 5K IOPS class, EUR
/// per GB-hour, Paris list price (https://www.scaleway.com/en/pricing/storage/); other regions are assumed to match.
pub const SCALEWAY_BLOCK_EUR_PER_GB_HOUR: f64 = 0.00013;

/// One public IPv4 on an Instance, EUR per hour (https://www.scaleway.com/en/pricing/network/).
pub const SCALEWAY_IPV4_EUR_PER_HOUR: f64 = 0.005;

// IONOS Cloud (checked 2026-10-19)

/// IONOS Cloud has no pricing API. vCPU Server list prices, EUR net, from https://cloud.ionos.de/preise (the same in every location):
/// per vCPU-hour and per GB of RAM-hour, and the BALANCED (formerly "SSD Standard") block storage class per GB per 30 days, billed
/// hourly. The first public IPv4 of a NIC (DHCP) is free. Contracts with IONOS Inc. are billed the USD list on
/// https://cloud.ionos.com/prices instead, within a few percent of these.
pub const IONOS_VCPU_EUR_PER_HOUR: f64 = 0.012;
pub const IONOS_RAM_EUR_PER_GB_HOUR: f64 = 0.002;
pub const IONOS_BALANCED_EUR_PER_GB_30_DAYS: f64 = 0.07;
