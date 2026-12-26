//! Port of apps/daemon/src/boxes/providers/gpu-price-tables.ts
//!
//! Bundled GPU prices (USD per GPU-hour, on demand) for when a provider's live price source has no entry for a GPU or cannot be
//! read. Offers priced from these say `price_source: Table`. Refresh them from each `source` page when providers change list prices;
//! the live paths stay authoritative.
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxProviderId;
use std::sync::LazyLock;

/// One provider's prices.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuPriceTable {
    /// When the figures were copied (ISO date).
    pub refreshed_at: &'static str,
    /// The public page they come from.
    pub source: &'static str,
    /// Provider GPU key (as its API names the GPU) → USD per GPU-hour.
    pub per_gpu_hourly_usd: IndexMap<&'static str, f64>,
    /// Flat USD per hour added to every box (e.g. a public IP).
    pub per_box_hourly_usd: Option<f64>,
}

pub static GPU_PRICE_TABLES: LazyLock<IndexMap<BoxProviderId, GpuPriceTable>> = LazyLock::new(|| {
    IndexMap::from([
        // Keys are Hyperstack flavor `gpu` names (they double as `/pricebook` entry names).
        (
            BoxProviderId::Hyperstack,
            GpuPriceTable {
                refreshed_at: "2026-10-20",
                source: "https://www.hyperstack.cloud/gpu-pricing",
                per_gpu_hourly_usd: IndexMap::from([
                    ("RTX-A4000", 0.15),
                    ("RTX-A6000", 0.5),
                    ("L40", 1.0),
                    ("A100-80G-PCIe", 1.35),
                    ("A100-80G-PCIe-NVLink", 1.4),
                    ("A100-80G-SXM4", 1.6),
                    ("RTX-PRO-6000-SE", 1.85),
                    ("H100-80G-PCIe", 2.5),
                    ("H100-80G-PCIe-NVLink", 2.6),
                    ("H100-80G-SXM5", 3.2),
                    ("H200-141G-SXM5", 3.99),
                    ("B200-180G-SXM6", 6.0),
                    ("B300-288G-SXM6", 7.4),
                ]),
                // A public IP is attached so the VM can reach the daemon.
                per_box_hourly_usd: Some(0.00672),
            },
        ),
        // Keys are Jarvislabs `gpu_type` values (`/misc/server_meta`).
        (
            BoxProviderId::Jarvislabs,
            GpuPriceTable {
                refreshed_at: "2026-10-20",
                source: "https://jarvislabs.ai/pricing",
                per_gpu_hourly_usd: IndexMap::from([
                    ("A30", 0.41),
                    ("L4", 0.44),
                    ("RTX5000", 0.39),
                    ("A5000", 0.49),
                    ("A6000", 0.79),
                    ("A100", 0.89),
                    ("RTX6000Ada", 0.99),
                    ("A100-80GB", 1.49),
                    ("RTX-PRO6000", 2.19),
                    ("H100", 3.49),
                    ("H200", 4.59),
                ]),
                per_box_hourly_usd: None,
            },
        ),
    ])
});

/// Table price of `count` GPUs of `gpu` (plus the per-box extra), or `None` when the table has no entry.
pub fn table_hourly_usd(provider: BoxProviderId, gpu: &str, count: i64) -> Option<f64> {
    let table = GPU_PRICE_TABLES.get(&provider)?;
    let per_gpu = *table.per_gpu_hourly_usd.get(gpu)?;
    Some(rt::num::round((per_gpu * count as f64 + table.per_box_hourly_usd.unwrap_or(0.0)) * 1000.0) / 1000.0)
}
