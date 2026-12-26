//! Port of apps/daemon/src/boxes/service/placement.ts
//!
//! Where a new box goes: provider, size, region, image and lifetime, checked against the provider's live offers (spec §8.1, §13.1).
//! Project boxes name everything; temporary boxes may leave the provider, size and region to the cheapest offer.
use super::settings::BoxSettings;
use orq_api_5::api_pkg::{BoxKind, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::BoxProviderAdapter;
use rt::Result;
use serde_json::Value;
use std::rc::Rc;

/// A request as sent, unchecked; `Value::Null` is absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlacementRequest {
    pub kind: Value,
    pub provider: Value,
    pub size: Value,
    pub region: Value,
    pub image: Value,
    pub lifetime_minutes: Value,
    /// Project boxes must name provider, size and region.
    pub explicit: bool,
    /// Required for temporary boxes; project boxes default to the provider's maximum (macOS) or none.
    pub lifetime_required: bool,
}

/// A checked [`PlacementRequest`].
#[derive(Clone)]
pub struct Placement {
    pub adapter: Rc<dyn BoxProviderAdapter>,
    pub kind: BoxKind,
    pub size: BoxSizeOffer,
    pub region: BoxRegionOffer,
    pub image: Option<String>,
    pub lifetime_minutes: Option<i64>,
}

/// The placement of `request`, or the `BoxError` that refuses it.
pub async fn resolve_placement(settings: &Rc<BoxSettings>, request: &PlacementRequest) -> Result<Placement> {
    todo!()
}
