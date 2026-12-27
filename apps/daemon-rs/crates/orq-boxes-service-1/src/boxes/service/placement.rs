//! Port of apps/daemon/src/boxes/service/placement.ts
//!
//! Where a new box goes: provider, size, region, image and lifetime, checked against the provider's live offers (spec §8.1, §13.1).
//! Project boxes name everything; temporary boxes may leave the provider, size and region to the cheapest offer.
use super::settings::BoxSettings;
use orq_api_5::api_pkg::{BOX_KIND_LABELS, BoxErrorCode, BoxKind, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::BoxProviderAdapter;
use orq_root_4::boxes::service::errors::BoxError;
use rt::{Error, Result, num, sort, str16};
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

fn invalid(message: impl Into<String>) -> Error {
    BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into()
}

fn optional_id<'v>(value: &'v Value, name: &str) -> Result<Option<&'v str>> {
    match value {
        Value::Null => Ok(None),
        Value::String(id) if !id.is_empty() && str16::len(id) <= 200 => Ok(Some(id)),
        _ => Err(invalid(format!("`{name}` must be an id from the provider's offers."))),
    }
}

/// Cheapest priced size first; sizes without a price last.
fn by_size_price(a: &BoxSizeOffer, b: &BoxSizeOffer) -> f64 {
    let price = |size: &BoxSizeOffer| size.hourly_usd.unwrap_or(f64::INFINITY);
    // As TS's `||`: 0 and NaN (two sizes without a price) go on to the next.
    let differences = [price(a) - price(b), a.vcpu - b.vcpu, a.ram_gb - b.ram_gb];
    differences.into_iter().find(|difference| *difference != 0.0 && !difference.is_nan()).unwrap_or(0.0)
}

/// The placement of `request`, or the `BoxError` that refuses it.
pub async fn resolve_placement(settings: &Rc<BoxSettings>, request: &PlacementRequest) -> Result<Placement> {
    let Some(kind) = BoxKind::from_value(&request.kind) else { return Err(invalid("`kind` must be a box kind.")) };
    let kind_label = &BOX_KIND_LABELS[kind];
    let provider_id = optional_id(&request.provider, "provider")?;
    let size_id = optional_id(&request.size, "size")?;
    let region_id = optional_id(&request.region, "region")?;
    let image_id = optional_id(&request.image, "image")?;
    if request.explicit && (provider_id.is_none() || size_id.is_none() || region_id.is_none()) {
        return Err(invalid("Choose a provider, a size and a region."));
    }

    let adapter = if let Some(provider_id) = provider_id {
        let Ok(adapter) = settings.adapter(provider_id) else {
            return Err(invalid(format!("No box provider \"{}\".", str16::slice(provider_id, 0, 64))));
        };
        if !adapter.kinds().contains(&kind) {
            return Err(BoxError::new(400, BoxErrorCode::BoxUnsupported, format!("{} does not rent {kind_label} boxes.", adapter.label())).into());
        }
        if !settings.configured(adapter.id()) {
            return Err(BoxError::new(409, BoxErrorCode::BoxProviderNotConfigured, format!("{} is not connected.", adapter.label())).into());
        }
        adapter
    } else {
        let kinds = settings.kinds(None).await;
        let available = kinds.into_iter().find(|entry| entry.kind == kind);
        let Some(first) = available.as_ref().and_then(|entry| entry.providers.first().copied()) else {
            let reason = available.and_then(|entry| entry.unavailable_reason).unwrap_or_else(|| format!("No connected provider rents {kind_label} boxes."));
            return Err(BoxError::new(409, BoxErrorCode::BoxProviderNotConfigured, reason).into());
        };
        settings.adapter(first.as_str())?
    };
    // No route to this daemon: nothing would ever connect.
    settings.route(Some(adapter.id()))?;

    let label = adapter.label().to_owned();
    let offers = settings.offers(adapter.id().as_str(), Some(kind.as_str()), None).await?;
    // The owner's own machines: each free, connected machine is a "size".
    let byo = adapter.id() == BoxProviderId::Byo;
    let size = if let Some(size_id) = size_id {
        match offers.sizes.iter().find(|candidate| candidate.id == size_id) {
            Some(size) => size.clone(),
            None if byo => return Err(BoxError::new(409, BoxErrorCode::BoxNotReady, "That machine of yours is in use or not connected right now.").into()),
            None => return Err(invalid(format!("{label} does not offer the size \"{size_id}\" for {kind_label} boxes."))),
        }
    } else {
        let mut sizes = offers.sizes.clone();
        sort::sort_by_num(&mut sizes, by_size_price);
        match sizes.into_iter().next() {
            Some(size) => size,
            None if byo => {
                let machines = if kind == BoxKind::Macos { "macOS" } else { "Linux" };
                return Err(BoxError::new(409, BoxErrorCode::BoxNotReady, format!("None of your {machines} machines is free and connected right now.")).into());
            }
            None => return Err(BoxError::new(409, BoxErrorCode::BoxProviderError, format!("{label} offers no {kind_label} size right now.")).into()),
        }
    };
    let in_size = |id: &str| size.regions.is_empty() || size.regions.iter().any(|region| region == id);
    let region = if let Some(region_id) = region_id {
        let Some(region) = offers.regions.iter().find(|candidate| candidate.id == region_id) else {
            return Err(invalid(format!("{label} has no region \"{region_id}\".")));
        };
        if !in_size(&region.id) {
            return Err(invalid(format!("{} is not available in {}.", size.label, region.label)));
        }
        region.clone()
    } else {
        let Some(region) = offers.regions.iter().find(|candidate| in_size(&candidate.id)) else {
            return Err(BoxError::new(409, BoxErrorCode::BoxProviderError, format!("{} is not available in any region right now.", size.label)).into());
        };
        region.clone()
    };

    if let Some(image_id) = image_id
        && !offers.images.iter().any(|candidate| candidate.id == image_id)
    {
        return Err(invalid(format!("{label} has no image \"{image_id}\".")));
    }
    let image = image_id.map(str::to_owned).or_else(|| offers.images.first().map(|image| image.id.clone()));

    let max = adapter.max_lifetime_minutes();
    let lifetime_minutes = if request.lifetime_minutes.is_null() {
        if request.lifetime_required {
            return Err(invalid("`lifetimeMinutes` is required."));
        }
        max
    } else {
        let Some(value) = request.lifetime_minutes.as_f64().filter(|value| num::is_integer(*value) && *value >= 1.0) else {
            return Err(invalid("`lifetimeMinutes` must be a whole number of minutes."));
        };
        if let Some(max) = max
            && value > max as f64
        {
            return Err(invalid(format!("{label} boxes live at most {max} minutes.")));
        }
        Some(value as i64)
    };
    Ok(Placement { adapter, kind, size, region, image, lifetime_minutes })
}
