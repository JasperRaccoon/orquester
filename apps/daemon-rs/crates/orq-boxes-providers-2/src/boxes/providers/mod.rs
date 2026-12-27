//! Port of apps/daemon/src/boxes/providers/index.ts
//!
//! The provider registry: every [`BoxProviderAdapter`] by id (spec §11). The adapters live in `vm_providers.rs`
//! ([`vm_provider_adapters`]), `gpu_providers.rs` ([`gpu_provider_adapters`]), `blacksmith.rs` ([`blacksmith_adapter`]) and `byo.rs`
//! (the owner's own machines); [`box_providers`] is the daemon's registry of all of them. The other modules of
//! `src/boxes/providers/` are in `orq-boxes-providers-1`.
pub mod blacksmith;
pub mod byo;
pub mod exoscale;
pub mod fly;
pub mod gpu_providers;
pub mod gpu_testing;
pub mod hyperstack;
pub mod ionos;
pub mod oracle;
pub mod ovh;
pub mod scaleway;
pub mod upcloud;
pub mod vm_providers;
pub mod fixtures {
    pub mod vm_replay;
}

use blacksmith::blacksmith_adapter;
use byo::byo_adapter;
use gpu_providers::gpu_provider_adapters;
use indexmap::IndexMap;
use orq_api_5::api_pkg::BOX_PROVIDER_IDS;
use orq_boxes_1::boxes::contracts::{BoxProviderAdapter, BoxProviderRegistry};
use rt::{Error, Result};
use std::rc::Rc;
use vm_providers::vm_provider_adapters;

/// A registry over `adapters`, in `BOX_PROVIDER_IDS` order (the order the plugin page lists them). Two adapters with one id are a
/// programming error and fail.
pub fn create_provider_registry(adapters: impl IntoIterator<Item = Rc<dyn BoxProviderAdapter>>) -> Result<BoxProviderRegistry> {
    let mut by_id = IndexMap::new();
    for adapter in adapters {
        let id = adapter.id();
        if by_id.insert(id, adapter).is_some() {
            return Err(Error::new(format!("Two box provider adapters claim \"{id}\"")));
        }
    }
    Ok(Rc::new(BOX_PROVIDER_IDS.iter().filter_map(|id| Some((*id, by_id.get(id)?.clone()))).collect()))
}

/// TS `BOX_PROVIDERS`: every provider this build rents boxes from (adapters with no kinds stay registered but are not offered). The
/// same registry at every call.
pub fn box_providers() -> BoxProviderRegistry {
    thread_local! {
        static BOX_PROVIDERS: BoxProviderRegistry = {
            let own = [blacksmith_adapter(), byo_adapter()];
            let all = vm_provider_adapters().into_iter().chain(gpu_provider_adapters()).chain(own);
            create_provider_registry(all).unwrap_or_else(|error| panic!("{error}"))
        };
    }
    BOX_PROVIDERS.with(Rc::clone)
}
