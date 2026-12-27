//! Port of apps/daemon/src/boxes/providers/gpu-providers.ts
//!
//! GPU marketplaces and GPU clouds (spec §11.1, "Linux + GPU" and TensorDock). `providers/mod.rs` merges these with the VM providers
//! and Blacksmith into the registry. Per adapter:
//!
//! | Adapter | Machine | Bootstrap delivery | Marker | Prices |
//! |---|---|---|---|---|
//! | vast.ai | container | `onstart` = `staged_posix_script` (≤ 4048 chars) + env | label | live (offer search) |
//! | RunPod | container | ENTRYPOINT (`container_command`) + env | name + env | live (catalog) |
//! | Hyperstack | VM | cloud-init `user_data` | name + label | live (pricebook), table fallback |
//! | Thunder Compute | container | none possible: no kinds (see `thunder.rs`) | name | live (public pricing) |
//! | CloudRift | VM | `cloudinit_commands` line | name + tag | live (instance types) |
//! | Massed Compute | VM | launch `command` line | name | live (inventory) |
//! | Jarvislabs | container | uploaded startup script | name | live (server meta), table fallback |
//! | TensorDock | VM | cloud-init object | name | live (locations) |
//!
//! Shared helpers: `gpu_common.rs`; bundled prices: `gpu_price_tables.rs`; test doubles: `gpu_testing.rs`; recorded fixtures:
//! `fixtures/<id>/`.
use super::hyperstack::hyperstack_adapter;
use orq_boxes_1::boxes::contracts::BoxProviderAdapter;
use orq_boxes_providers_1::boxes::providers::cloudrift::cloudrift_adapter;
use orq_boxes_providers_1::boxes::providers::jarvislabs::jarvislabs_adapter;
use orq_boxes_providers_1::boxes::providers::massed::massed_adapter;
use orq_boxes_providers_1::boxes::providers::runpod::runpod_adapter;
use orq_boxes_providers_1::boxes::providers::tensordock::tensordock_adapter;
use orq_boxes_providers_1::boxes::providers::thunder::thunder_adapter;
use orq_boxes_providers_1::boxes::providers::vastai::vastai_adapter;
use std::rc::Rc;

/// TS `GPU_PROVIDER_ADAPTERS`.
pub fn gpu_provider_adapters() -> Vec<Rc<dyn BoxProviderAdapter>> {
    vec![
        vastai_adapter(),
        runpod_adapter(),
        hyperstack_adapter(),
        thunder_adapter(),
        cloudrift_adapter(),
        massed_adapter(),
        jarvislabs_adapter(),
        tensordock_adapter(),
    ]
}

// The tests of the adapters in `orq-boxes-providers-1` are here: their test doubles are this crate's.
#[cfg(test)]
#[path = "cloudrift_test.rs"]
mod cloudrift_test;
#[cfg(test)]
#[path = "gpu_providers_test.rs"]
mod gpu_providers_test;
#[cfg(test)]
#[path = "jarvislabs_test.rs"]
mod jarvislabs_test;
#[cfg(test)]
#[path = "massed_test.rs"]
mod massed_test;
#[cfg(test)]
#[path = "runpod_test.rs"]
mod runpod_test;
#[cfg(test)]
#[path = "tensordock_test.rs"]
mod tensordock_test;
#[cfg(test)]
#[path = "thunder_test.rs"]
mod thunder_test;
#[cfg(test)]
#[path = "vastai_test.rs"]
mod vastai_test;
