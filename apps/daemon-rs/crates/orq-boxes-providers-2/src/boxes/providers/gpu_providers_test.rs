//! Port of apps/daemon/src/boxes/providers/gpu-providers.test.ts
//!
//! Missing credentials are refused at the adapter boundary before any network request.
use super::super::gpu_testing::{call_options, routed_fetch};
use super::gpu_provider_adapters;
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxProviderId;
use orq_boxes_providers_1::boxes::providers::gpu_price_tables::table_hourly_usd;

/// gpu providers: validate with no credentials answers ok:false without a request
#[rt::test]
async fn validate_without_credentials_sends_no_request() {
    let stub = routed_fetch(vec![]);
    for adapter in gpu_provider_adapters() {
        let result = adapter.validate(&IndexMap::new(), &call_options(&stub.fetch)).await.unwrap();
        assert!(result.is_err(), "{}", adapter.id());
    }
    assert!(stub.seen.borrow().is_empty());
}

/// gpu price tables: per-GPU price × count plus the per-box extra; unknown GPUs are null
#[test]
fn table_prices_are_per_gpu_plus_the_per_box_extra() {
    assert_eq!(table_hourly_usd(BoxProviderId::Hyperstack, "RTX-A6000", 2), Some(1.007));
    assert_eq!(table_hourly_usd(BoxProviderId::Jarvislabs, "L4", 1), Some(0.44));
    assert_eq!(table_hourly_usd(BoxProviderId::Jarvislabs, "nope", 1), None);
    assert_eq!(table_hourly_usd(BoxProviderId::Runpod, "anything", 1), None);
}
