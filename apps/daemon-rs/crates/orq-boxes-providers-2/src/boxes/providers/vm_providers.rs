//! Port of apps/daemon/src/boxes/providers/vm-providers.ts
//!
//! The VM providers of spec §11.1 (Linux, Linux + GPU and Windows VMs). One adapter per file; `providers/mod.rs` assembles these with
//! the GPU marketplaces and Blacksmith into the registry.
use super::exoscale::exoscale_adapter;
use super::fly::fly_adapter;
use super::ionos::ionos_adapter;
use super::oracle::oracle_adapter;
use super::ovh::ovh_adapter;
use super::scaleway::scaleway_adapter;
use super::upcloud::upcloud_adapter;
use orq_boxes_1::boxes::contracts::BoxProviderAdapter;
use orq_boxes_providers_1::boxes::providers::civo::civo_adapter;
use orq_boxes_providers_1::boxes::providers::digitalocean::digitalocean_adapter;
use orq_boxes_providers_1::boxes::providers::hetzner::hetzner_adapter;
use orq_boxes_providers_1::boxes::providers::linode::linode_adapter;
use orq_boxes_providers_1::boxes::providers::morph::morph_adapter;
use orq_boxes_providers_1::boxes::providers::vultr::vultr_adapter;
use std::rc::Rc;

/// TS `VM_PROVIDER_ADAPTERS`, in the catalog order of `BOX_PROVIDER_IDS`.
pub fn vm_provider_adapters() -> Vec<Rc<dyn BoxProviderAdapter>> {
    vec![
        hetzner_adapter(),
        vultr_adapter(),
        ionos_adapter(),
        ovh_adapter(),
        scaleway_adapter(),
        digitalocean_adapter(),
        exoscale_adapter(),
        linode_adapter(),
        fly_adapter(),
        morph_adapter(),
        civo_adapter(),
        oracle_adapter(),
        upcloud_adapter(),
    ]
}
