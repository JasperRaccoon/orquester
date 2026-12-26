//! Port of apps/daemon/src/boxes/providers/linode.ts
//!
//! Akamai Cloud / Linode (https://techdocs.akamai.com/linode-api/reference/api).
//! Linux and Linux + GPU instances.
//!
//! - Auth: a personal access token (Linodes: Read/Write) as a bearer token.
//! - Prices: `/v4/linode/types` carries live hourly USD prices; `region_prices`
//!   overrides the default price in some regions (Jakarta, São Paulo…), so a
//!   type becomes one offer per price.
//! - Availability: user data needs the Metadata service, so only core regions
//!   with the `Metadata` capability are offered. GPU plans also need
//!   `GPU Linodes`, premium plans `Premium Plans`; `/v4/regions/availability`
//!   marks plans sold out in a region.
//! - Marker: tags `orquester-box` (the `X-Filter` on the list) and
//!   `orquester-box=<boxId>`; the label is the instance name.
//! - Bootstrap: cloud-init in `metadata.user_data` (base64). A root password
//!   is mandatory when deploying an image: a random one is generated, sent once
//!   and never kept; the box's throwaway public key goes in `authorized_keys`.
//! - Errors come as `{ errors: [{ field?, reason }] }`; the reasons become the
//!   error message.
use super::http::{ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, provider_request};
use super::price_tables::round_usd;
use super::vm_common::{
    BOX_TAG_KEY, RegionalSizeBase, assert_kind, base_size_id, base64, finite, instance_ref, is_gpu_kind, is_managed_name, is_not_found, iso_or_null,
    items, managed_box_id, mb_to_gb, number, offers_by_regional_price, present, read, ref_string, require_credential, shown, sort_sizes, spread, text,
    validate_with,
};
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use rt::json::{get, truthy_opt};
use rt::uri::encode_uri_component;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Linode";
const API: &str = "https://api.linode.com/v4";

const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::LinuxGpu];
const PAGE_SIZE: i64 = 500;
const DEFAULT_IMAGE: &str = "linode/ubuntu24.04";
const IMAGES: &[(&str, &str)] =
    &[(DEFAULT_IMAGE, "Ubuntu 24.04 LTS"), ("linode/ubuntu22.04", "Ubuntu 22.04 LTS"), ("linode/debian12", "Debian 12")];
/// Classes offered for plain Linux boxes; `accelerated` (NETINT VPUs) is neither CPU nor GPU.
const LINUX_CLASSES: &[&str] = &["nanode", "standard", "dedicated", "premium", "highmem"];

/// Region capability a class needs beyond `Linodes` and `Metadata`.
fn class_capability(class: &str) -> Option<&'static str> {
    match class {
        "gpu" => Some("GPU Linodes"),
        "premium" => Some("Premium Plans"),
        _ => None,
    }
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let token = require_credential(PROVIDER, credentials, "token", "API token")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]))
}

/// Linode's `{ errors: [{ field, reason }] }` as one line, or `None` for other bodies.
fn error_reasons(body: &Value) -> Option<String> {
    let reasons: Vec<String> = body
        .get("errors")?
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let reason = entry.get("reason")?.as_str()?;
            Some(match entry.get("field").and_then(Value::as_str) {
                Some(field) if !field.is_empty() => format!("{field}: {reason}"),
                _ => reason.to_owned(),
            })
        })
        .collect();
    if reasons.is_empty() { None } else { Some(rt::str16::slice(&reasons.join("; "), 0, 300).into_owned()) }
}

/// [`provider_request`] with Linode's error reasons as the message.
async fn linode_request(request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    provider_request(PROVIDER, request, options).await.map_err(|error| {
        let Some(http) = error.downcast_ref::<ProviderHttpError>() else { return error };
        match error_reasons(&http.body).filter(|reasons| !reasons.is_empty()) {
            Some(reasons) => ProviderHttpError::new(PROVIDER, http.status, format!("{PROVIDER}: {reasons}"), http.body.clone()).into(),
            None => error,
        }
    })
}

/// GET every page of a list endpoint.
async fn list_all(
    credentials: &ProviderCredentials,
    path: &str,
    options: &ProviderCallOptions,
    extra_headers: IndexMap<String, String>,
) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut page = 1;
    loop {
        let separator = if path.contains('?') { "&" } else { "?" };
        let mut headers = headers(credentials)?;
        headers.extend(extra_headers.clone());
        let request = ProviderRequest { url: format!("{API}{path}{separator}page={page}&page_size={PAGE_SIZE}"), headers, ..Default::default() };
        let data = linode_request(request, options).await?.data;
        items.extend(spread(read(&data, &["data"])?)?);
        if f64::from(page) >= present(data.get("pages")).map_or(1.0, |pages| number(Some(pages))) {
            return Ok(items);
        }
        page += 1;
    }
}

/// [`list_all`] running on its own, for a `Promise.all`.
fn listing(credentials: &ProviderCredentials, path: &'static str, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move { list_all(&credentials, path, &options, IndexMap::new()).await })
}

fn map_state(status: Option<&Value>) -> ProviderInstanceState {
    match status.and_then(Value::as_str) {
        Some("running") => ProviderInstanceState::Running,
        Some("provisioning" | "booting" | "rebooting" | "busy" | "migrating" | "rebuilding" | "cloning" | "restoring") => {
            ProviderInstanceState::Pending
        }
        Some("offline" | "shutting_down" | "stopped") => ProviderInstanceState::Stopped,
        Some("deleting") => ProviderInstanceState::Gone,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

fn is_private_ipv4(ip: &str) -> bool {
    rt::re!(r"^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)").test(ip)
}

fn public_ip(instance: &Value) -> Option<String> {
    let v4 = instance.get("ipv4").and_then(Value::as_array).and_then(|ips| ips.iter().filter_map(Value::as_str).find(|ip| !is_private_ipv4(ip)));
    if let Some(v4) = v4.filter(|ip| !ip.is_empty()) {
        return Some(v4.to_owned());
    }
    instance.get("ipv6").and_then(Value::as_str).filter(|ip| !ip.is_empty()).map(|ip| rt::re!(r"\/\d+$").replace(ip, ""))
}

fn hourly_in(linode_type: &Value, region: &str) -> Result<Option<f64>> {
    let regional = linode_type
        .get("region_prices")
        .and_then(Value::as_array)
        .and_then(|prices| prices.iter().find(|entry| entry.get("id").and_then(Value::as_str) == Some(region)))
        .and_then(|entry| entry.get("hourly"));
    let hourly = match present(regional) {
        Some(regional) => Some(regional),
        None => read(linode_type, &["price", "hourly"])?,
    };
    Ok(finite(hourly).map(round_usd))
}

/// Linode reports only a GPU count; the model comes from the plan's id and label.
fn gpu_info(linode_type: &Value) -> Option<BoxGpuInfo> {
    let gpus = number(linode_type.get("gpus"));
    if gpus.is_nan() || gpus <= 0.0 {
        return None;
    }
    let text = format!("{} {}", shown(linode_type.get("id")), shown(linode_type.get("label")));
    let (model, vram_gb) = if rt::re!(r"rtx\s?4000\s?a(da)?|rtx4000a", "i").test(&text) {
        ("NVIDIA RTX 4000 Ada", Some(20.0))
    } else if rt::re!(r"rtx\s?6000", "i").test(&text) {
        ("NVIDIA Quadro RTX 6000", Some(24.0))
    } else {
        ("NVIDIA GPU", None)
    };
    Some(BoxGpuInfo { model: model.into(), count: gpus as i64, vram_gb })
}

fn type_fits(linode_type: &Value, gpu: bool) -> bool {
    let class = shown(linode_type.get("class"));
    let has_gpus = number(linode_type.get("gpus")) > 0.0;
    if gpu { class == "gpu" && has_gpus } else { LINUX_CLASSES.contains(&class.as_str()) && !has_gpus }
}

fn has_capability(region: &Value, capability: &str) -> Result<bool> {
    Ok(items(read(region, &["capabilities"])?, "region.capabilities.includes")?.iter().any(|entry| entry.as_str() == Some(capability)))
}

/// Core regions that can run cloud-init user data (the Metadata service) and are not in an outage.
fn eligible_region(region: &Value) -> Result<bool> {
    Ok(has_capability(region, "Linodes")?
        && has_capability(region, "Metadata")?
        && present(region.get("site_type")).is_none_or(|site_type| site_type == "core")
        && region.get("status").is_none_or(|status| status != "outage"))
}

/// Linode timestamps are UTC without a zone suffix (`2026-10-19T23:00:37`).
fn created_at(value: Option<&Value>) -> Result<Option<String>> {
    let Some(value) = value.and_then(Value::as_str).filter(|value| !value.is_empty()) else { return Ok(None) };
    let zoned = if rt::re!(r"(Z|[+-]\d\d:?\d\d)$").test(value) { value.to_owned() } else { format!("{value}Z") };
    iso_or_null(&Value::String(zoned))
}

fn box_id_from_tags(tags: Option<&Value>) -> Option<&str> {
    let tags = tags?.as_array()?;
    tags.iter().filter_map(Value::as_str).find_map(|tag| tag.strip_prefix(BOX_TAG_KEY)?.strip_prefix('='))
}

fn tags_for(request: &ProviderCreateRequest) -> Vec<String> {
    std::iter::once(BOX_TAG_KEY.to_owned()).chain(request.tags.iter().map(|(key, value)| format!("{key}={value}"))).collect()
}

/// Required by the API when deploying an image; nobody logs in with it, so it is never stored.
fn throwaway_root_password() -> String {
    format!("{}-Aa9", rt::base64::encode_url(rt::crypto::random_bytes(30)))
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "token".into(),
        label: "Personal access token".into(),
        secret: true,
        placeholder: None,
        help: Some(
            "Profile → API Tokens → Create a Personal Access Token with Linodes set to Read/Write (everything else may stay No Access).".into(),
        ),
        optional: None,
    }]
});

/// Akamai Cloud (Linode): [`linode_adapter`].
struct LinodeAdapter;

/// TS `linodeAdapter`. It holds no state.
pub fn linode_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(LinodeAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for LinodeAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Linode
    }
    fn label(&self) -> &str {
        "Akamai Cloud (Linode)"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.linode.com"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.linode.com/profile/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("GPU plans need a one-time account review: open a support ticket asking for GPU access before renting a Linux + GPU box.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let request = ProviderRequest {
                url: format!("{API}/linode/instances?page=1&page_size=25"),
                headers: headers(credentials)?,
                ..Default::default()
            };
            linode_request(request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let gpu = is_gpu_kind(kind);
        let (types, regions, availability) = try_join!(
            listing(credentials, "/linode/types", options),
            listing(credentials, "/regions", options),
            listing(credentials, "/regions/availability", options)
        )?;
        let mut eligible: Vec<&Value> = Vec::new();
        for region in &regions {
            if eligible_region(region)? {
                eligible.push(region);
            }
        }
        let sold_out: HashSet<String> = availability
            .iter()
            .filter(|entry| !truthy_opt(entry.get("available")))
            .map(|entry| format!("{}|{}", shown(entry.get("plan")), shown(entry.get("region"))))
            .collect();

        let mut sizes = Vec::new();
        let mut used: HashSet<String> = HashSet::new();
        for linode_type in &types {
            if !type_fits(linode_type, gpu) {
                continue;
            }
            let type_id = shown(linode_type.get("id"));
            let capability = class_capability(&shown(linode_type.get("class")));
            let mut prices = IndexMap::new();
            for region in &eligible {
                if let Some(capability) = capability
                    && !has_capability(region, capability)?
                {
                    continue;
                }
                let region_id = shown(region.get("id"));
                if sold_out.contains(&format!("{type_id}|{region_id}")) {
                    continue;
                }
                prices.insert(region_id.clone(), hourly_in(linode_type, &region_id)?);
                used.insert(region_id);
            }
            if prices.is_empty() {
                continue;
            }
            let gpu_detail = gpu_info(linode_type);
            let ram_gb = mb_to_gb(number(linode_type.get("memory")));
            let gpu_text = gpu_detail.as_ref().map_or_else(String::new, |gpu| format!(", {}× {}", gpu.count, gpu.model));
            let base = RegionalSizeBase {
                label: format!(
                    "{} — {} vCPU, {} GB{gpu_text}",
                    shown(linode_type.get("label")),
                    shown(linode_type.get("vcpus")),
                    rt::num::to_string(ram_gb)
                ),
                vcpu: number(linode_type.get("vcpus")),
                ram_gb,
                disk_gb: finite(linode_type.get("disk")).map(|disk| rt::num::round(disk / 1024.0)),
                gpu: gpu_detail,
            };
            sizes.extend(offers_by_regional_price(&base, &type_id, &prices));
        }
        let region_offers = eligible
            .iter()
            .map(|region| (region, shown(region.get("id"))))
            .filter(|(_, id)| used.contains(id))
            .map(|(region, id)| BoxRegionOffer {
                label: format!("{} ({id})", shown(region.get("label"))),
                id,
                country: region.get("country").and_then(Value::as_str).filter(|country| !country.is_empty()).map(str::to_uppercase),
            })
            .collect();
        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions: region_offers,
            images: IMAGES.iter().map(|(id, label)| BoxImageOffer { id: (*id).to_owned(), label: (*label).to_owned() }).collect(),
            price_source: BoxPriceSource::Live,
        })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let type_id = base_size_id(&request.size);
        // The price is read before anything billable exists; a failure here just leaves it unknown.
        let type_request = ProviderRequest {
            url: format!("{API}/linode/types/{}", encode_uri_component(type_id)),
            headers: headers(credentials)?,
            ..Default::default()
        };
        let linode_type = match linode_request(type_request, options).await {
            Ok(response) => Some(response.data),
            Err(error) if options.signal.aborted() => return Err(error),
            Err(_) => None,
        };
        let create = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/linode/instances"),
            headers: headers(credentials)?,
            attempts: Some(1),
            body: Some(json!({
                "label": request.name,
                "type": type_id,
                "region": request.region,
                "image": request.image.as_deref().unwrap_or(DEFAULT_IMAGE),
                "root_pass": throwaway_root_password(),
                "authorized_keys": [request.ssh_public_key],
                "tags": tags_for(request),
                "metadata": { "user_data": base64(&request.bootstrap.cloud_init) },
                "booted": true,
                "backups_enabled": false
            })),
            ..Default::default()
        };
        let data = linode_request(create, options).await?.data;
        Ok(ProviderCreateResult {
            ref_: instance_ref([("linodeId", read(&data, &["id"])?.cloned()), ("region", Some(request.region.as_str().into()))]),
            hourly_usd: match linode_type.filter(rt::json::truthy) {
                Some(linode_type) => hourly_in(&linode_type, &request.region)?,
                None => None,
            },
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let linode_id = ref_string(PROVIDER, ref_, "linodeId")?;
        let read_status = async {
            let request = ProviderRequest {
                url: format!("{API}/linode/instances/{}", encode_uri_component(&linode_id)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = linode_request(request, options).await?.data;
            let status = read(&data, &["status"])?;
            let state = map_state(status);
            let detail = match state {
                ProviderInstanceState::Running => None,
                _ => Some(format!("Linode reports the instance {}", text(status, "data.status.replace")?.replace('_', " "))),
            };
            Ok(ProviderInstanceStatus { state, detail, public_ip: public_ip(&data), hourly_usd: None })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The instance no longer exists in Akamai Cloud".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let linode_id = ref_string(PROVIDER, ref_, "linodeId")?;
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/linode/instances/{}", encode_uri_component(&linode_id)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        linode_request(request, options).await?;
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let filter = IndexMap::from([("X-Filter".to_owned(), rt::json::stringify(&json!({ "tags": BOX_TAG_KEY })))]);
        let instances = list_all(credentials, "/linode/instances", options, filter).await?;
        let mut managed = Vec::new();
        for instance in &instances {
            let label = shown(read(instance, &["label"])?);
            // The server-side filter narrows the list; the marker check here keeps the result exact either way.
            let tagged = get(instance, &["tags"]).and_then(Value::as_array).is_some_and(|tags| tags.iter().any(|tag| tag == BOX_TAG_KEY));
            if !tagged && !is_managed_name(&label) {
                continue;
            }
            managed.push(ProviderManagedInstance {
                ref_: instance_ref([("linodeId", instance.get("id").cloned()), ("region", instance.get("region").cloned())]),
                box_id: managed_box_id(box_id_from_tags(instance.get("tags")), &label),
                name: label,
                created_at: created_at(instance.get("created"))?,
                state: map_state(instance.get("status")),
            });
        }
        Ok(managed)
    }
}
