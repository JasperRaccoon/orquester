//! Port of apps/daemon/src/boxes/providers/cloudrift.ts
//!
//! CloudRift — GPU VMs through `https://api.cloudrift.ai/api/v1` (spec
//! `/api-docs/openapi.json`). Every call is a POST with a `{version, data}`
//! envelope; the protocol version is pinned below. Errors come back as plain
//! text — and a 403 for an unknown key quotes the key, so error messages are
//! scrubbed of it before they leave this module.
//!
//! Sizes are instance-type variants (`rtx59-16c-nr.1`), regions are data center
//! names (`us-east-nc-nr-1`) or `any`. VMs boot a CloudRift Ubuntu image with the
//! NVIDIA driver the GPU's kernel modules need (open vs proprietary) and run the
//! bootstrap through `cloudinit_commands` (`detached_start_command`: one line that
//! decodes the base64 `posix_script` into a private file and starts it detached;
//! the command is templated into CloudRift's cloud-init `runcmd`, so it must stay
//! one YAML-safe line). The marker is the instance name `orq-<boxId>` plus the tag
//! `orquester-box=<boxId>`. Prices (`cost_per_hour`) are cents.
use super::gpu_common::{
    GpuSizeLabelExtras, checked_iso_time, detached_start_command, entries, gone, gpu_size_label, hourly, list, no_offers, num, object, present, require_credential,
    sort_by_price, str, text, text_or_null, validate_with,
};
use super::http::{ProviderHttpError, ProviderMethod, ProviderRequest, box_id_from_instance_name, provider_request};
use async_trait::async_trait;
use futures::FutureExt;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::intl::locale_compare;
use rt::{Error, Result, json};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "CloudRift";
const API: &str = "https://api.cloudrift.ai/api/v1";
/// The protocol date this adapter speaks (rent needs ≥ v062, list/terminate ≥ v061).
const CLOUDRIFT_PROTOCOL: &str = "2026-10-12";
const CLOUDRIFT_ANY_REGION: &str = "any";
const TAG_PREFIX: &str = "orquester-box=";
const GIB: f64 = 1_073_741_824.0;
const LIVE_STATUSES: [&str; 4] = ["Initializing", "Active", "Deactivating", "Failed"];

/// What a call sets besides its path and data.
#[derive(Default)]
struct Extra {
    attempts: Option<u32>,
    timeout_ms: Option<i64>,
}

/// One CloudRift call in its envelope, with the key scrubbed from any error it raises. The answer's envelope.
async fn call(credentials: &ProviderCredentials, path: &str, data: Option<Value>, options: &ProviderCallOptions, extra: Extra) -> Result<Value> {
    let key = require_credential(credentials, "apiKey", PROVIDER)?;
    let request = ProviderRequest {
        method: Some(ProviderMethod::Post),
        url: format!("{API}{path}"),
        headers: IndexMap::from([("X-API-Key".to_owned(), key.clone())]),
        body: data.map(|data| json!({ "version": CLOUDRIFT_PROTOCOL, "data": data })),
        attempts: extra.attempts,
        timeout_ms: extra.timeout_ms,
        ..Default::default()
    };
    let error = match provider_request(PROVIDER, request, options).await {
        Ok(response) => return Ok(response.data),
        Err(error) => error,
    };
    if let Some(failure) = error.downcast_ref::<ProviderHttpError>()
        && (failure.message.contains(&key) || json::stringify(&failure.body).contains(&key))
    {
        let scrub = |text: &str| text.replace(&key, "…");
        let body = failure.body.as_str().map_or(Value::Null, |body| scrub(body).into());
        return Err(ProviderHttpError::new(PROVIDER, failure.status, scrub(&failure.message), body).into());
    }
    Err(error)
}

/// The newest NVIDIA-driver Ubuntu recipe whose kernel modules this GPU type can load.
fn pick_cloudrift_image(recipes: &[Value], support: Option<&str>) -> Option<String> {
    let tagged = |recipe: &Value, tag: &str| json::get_array(recipe, &["tags"]).is_some_and(|tags| tags.iter().any(|candidate| candidate == tag));
    let image_url = |recipe: &Value| json::get(recipe, &["details", "VirtualMachine", "image_url"]).filter(|url| json::truthy(url)).map(json::string);
    let proprietary = |recipe: &Value| tagged(recipe, "nvidia-driver-proprietary");
    let score = |recipe: &Value| {
        let name = text(recipe.get("name"));
        let version = |found: Option<rt::regex::Match>| {
            found.map_or(0.0, |found| rt::num::number(found.str(1)) * 100.0 + rt::num::number(found.str(2)))
        };
        version(rt::re!(r"Ubuntu (\d+)\.(\d+)").exec(&name)) * 10_000.0 + version(rt::re!(r"CUDA (\d+)\.(\d+)").exec(&name))
    };
    let vm = recipes.iter().filter(|recipe| tagged(recipe, "nvidia-driver") && image_url(recipe).is_some());
    let mut allowed: Vec<&Value> = vm
        .filter(|recipe| match support {
            Some("ProprietaryOnly") => proprietary(recipe),
            Some("OpenOnly") => !proprietary(recipe),
            _ => true,
        })
        .collect();
    // Open modules where the GPU accepts either (CloudRift's own default).
    rt::sort::sort_by(&mut allowed, |a, b| proprietary(a).cmp(&proprietary(b)).then_with(|| score(b).total_cmp(&score(a))));
    image_url(allowed.first()?)
}

fn instance_state(instance: &Value) -> ProviderInstanceState {
    match json::get_str(instance, &["status"]) {
        Some("Active") => ProviderInstanceState::Running,
        Some("Deactivating" | "Inactive") => ProviderInstanceState::Gone,
        Some("Failed") => ProviderInstanceState::Error,
        _ => ProviderInstanceState::Pending,
    }
}

fn instance_id(ref_: &ProviderInstanceRef) -> Result<&str> {
    str(ref_.get("instanceId")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no instance id")))
}

fn box_id_of(instance: &Value) -> Option<String> {
    let tags = json::get_array(instance, &["tags"]).into_iter().flatten();
    match tags.filter_map(Value::as_str).find_map(|tag| tag.strip_prefix(TAG_PREFIX)) {
        Some(box_id) => Some(box_id.to_owned()),
        None => box_id_from_instance_name(json::get_str(instance, &["instance_name"]).unwrap_or("")),
    }
}

async fn list_instance_types(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let selector = json!({ "selector": { "ByServiceAndLocation": { "services": ["vm"], "datacenters": null } } });
    let data = call(credentials, "/instance-types/list", Some(selector), options, Extra::default()).await?;
    Ok(list(json::get(&data, &["data", "instance_types"]), "instance_types")?.to_vec())
}

async fn find_instance(credentials: &ProviderCredentials, id: &str, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let query = json!({
        "selector": { "ById": [id] },
        "mask": { "with_connection_info": true, "with_usage_info": false, "with_hardware_info": false, "with_credentials": false },
    });
    let data = call(credentials, "/instances/list", Some(query), options, Extra::default()).await?;
    Ok(list(json::get(&data, &["data", "instances"]), "instances")?.iter().find(|instance| instance["id"] == id).cloned())
}

/// Data centers with a free node for this variant.
fn free_data_centers(variant: &Value) -> Vec<String> {
    let nodes = entries(variant.get("available_nodes_per_dc")).into_iter();
    let mut free: Vec<String> = nodes.filter(|(_, free)| num(*free).unwrap_or(0.0) > 0.0).map(|(dc, _)| dc).collect();
    rt::sort::sort(&mut free);
    free
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("Console → Settings → API keys.".into()),
        optional: None,
    }]
});

/// CloudRift: [`cloudrift_adapter`].
struct CloudriftAdapter;

/// TS `cloudriftAdapter`. It holds no state.
pub fn cloudrift_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(CloudriftAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for CloudriftAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Cloudrift
    }
    fn label(&self) -> &str {
        "CloudRift"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://www.cloudrift.ai"
    }
    fn credentials_url(&self) -> &str {
        "https://console.cloudrift.ai/settings/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        None
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(PROVIDER, &options.signal, call(credentials, "/auth/me", None, options, Extra::default())).await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        let types = list_instance_types(credentials, options).await?;
        let mut sizes = vec![];
        let mut regions: IndexMap<String, BoxRegionOffer> = IndexMap::new();
        for type_ in &types {
            for variant in list(type_.get("variants"), "type.variants")? {
                let count = num(variant.get("gpu_count")).unwrap_or(0.0);
                let where_ = free_data_centers(variant);
                let price = hourly(Some(num(variant.get("cost_per_hour")).unwrap_or(0.0) / 100.0));
                let Some(price) = price.filter(|_| count >= 1.0 && !where_.is_empty()) else { continue };
                for dc in &where_ {
                    let candidate = list(type_.get("datacenters"), "type.datacenters")?.iter().find(|candidate| candidate["name"] == dc.as_str());
                    let country = candidate.and_then(|candidate| text_or_null(candidate.get("country_code")));
                    let label = match country.as_deref() {
                        Some(country) if !country.is_empty() => format!("{dc} ({country})"),
                        _ => dc.clone(),
                    };
                    regions.insert(dc.clone(), BoxRegionOffer { id: dc.clone(), label, country });
                }
                let gib = |value: Option<f64>| value.filter(|bytes| *bytes != 0.0).map(|bytes| rt::num::round(bytes / GIB));
                let gpu = BoxGpuInfo {
                    model: text(present(type_.get("brand_short")).or_else(|| type_.get("name"))),
                    count: count as i64,
                    vram_gb: gib(num(variant.get("vram"))),
                };
                let vcpu = num(variant.get("logical_cpu_count")).or_else(|| num(variant.get("cpu_count"))).unwrap_or(0.0);
                let ram_gb = rt::num::round(num(variant.get("dram")).unwrap_or(0.0) / GIB);
                sizes.push(BoxSizeOffer {
                    id: text(variant.get("name")),
                    label: gpu_size_label(&gpu, GpuSizeLabelExtras { vcpu: Some(vcpu), ram_gb: Some(ram_gb), note: None }),
                    vcpu,
                    ram_gb,
                    disk_gb: gib(num(variant.get("disk"))),
                    gpu: Some(gpu),
                    hourly_usd: Some(price),
                    regions: std::iter::once(CLOUDRIFT_ANY_REGION.to_owned()).chain(where_).collect(),
                });
            }
        }
        sort_by_price(&mut sizes);
        let mut found: Vec<BoxRegionOffer> = regions.into_values().collect();
        rt::sort::sort_by(&mut found, |a, b| locale_compare(&a.id, &b.id));
        let mut regions = vec![BoxRegionOffer { id: CLOUDRIFT_ANY_REGION.into(), label: "Any data center".into(), country: None }];
        regions.extend(found);
        Ok(ProviderOffers { sizes, regions, images: vec![], price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let types = {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move { list_instance_types(&credentials, &options).await }.boxed_local()
        };
        let recipes = {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move {
                let data = call(&credentials, "/recipes/list", Some(json!({})), &options, Extra::default()).await?;
                let mut recipes = vec![];
                for group in list(json::get(&data, &["data", "groups"]), "groups")? {
                    recipes.extend_from_slice(list(group.get("recipes"), "group.recipes")?);
                }
                recipes.extend_from_slice(list(json::get(&data, &["data", "other_recipes"]), "other_recipes")?);
                Ok(recipes)
            }
            .boxed_local()
        };
        let [types, recipes] = <[_; 2]>::try_from(rt::promise::all([types, recipes]).await?).unwrap_or_default();
        let mut wanted = None;
        for type_ in &types {
            wanted = list(type_.get("variants"), "type.variants")?.iter().find(|variant| variant["name"] == request.size.as_str()).map(|variant| (type_, variant));
            if wanted.is_some() {
                break;
            }
        }
        let Some((type_, variant)) = wanted else {
            return Err(Error::new(format!("{PROVIDER}: unknown instance type {}", request.size)));
        };
        let any = request.region == CLOUDRIFT_ANY_REGION;
        let datacenters: Vec<String> = free_data_centers(variant).into_iter().filter(|dc| any || *dc == request.region).collect();
        if datacenters.is_empty() {
            let place = if any { String::new() } else { format!(" in {}", request.region) };
            return Err(Error::new(format!("{PROVIDER}: no free {} node{place} right now", request.size)));
        }
        let image_url = request.image.clone().or_else(|| pick_cloudrift_image(&recipes, json::get_str(type_, &["nvidia_kernel_module_support"])));
        let Some(image_url) = image_url.filter(|url| !url.is_empty()) else {
            return Err(Error::new(format!("{PROVIDER}: no NVIDIA Ubuntu image fits {}", text(type_.get("name")))));
        };
        // A public IP where every candidate DC has one; outbound works either way.
        let public_ip = datacenters.iter().all(|dc| json::get_bool(variant, &["ip_availability_per_dc", dc, "public_ips"]) == Some(true));
        let box_id = request.tags.get("orquester-box").unwrap_or(&request.box_id);

        // One attempt: rent has no idempotency key, a retry could rent twice.
        let data = call(
            credentials,
            "/instances/rent",
            Some(json!({
                "selector": { "ByInstanceTypeAndLocation": { "instance_type": request.size, "datacenters": datacenters } },
                "config": {
                    "VirtualMachine": {
                        "image_url": image_url,
                        "cloudinit_commands": detached_start_command(&request.bootstrap.posix_script),
                        "ssh_key": { "PublicKeys": [request.ssh_public_key] },
                    },
                },
                "with_public_ip": public_ip,
                "name": request.name,
                "tags": [format!("{TAG_PREFIX}{box_id}")],
            })),
            options,
            Extra { attempts: Some(1), timeout_ms: Some(90_000) },
        )
        .await?;
        let Some(id) = str(json::get(&data, &["data", "instance_ids", "0"])) else {
            return Err(Error::new(format!("{PROVIDER}: the rent response carried no instance id")));
        };
        Ok(ProviderCreateResult {
            ref_: object([("instanceId", Some(json!(id))), ("instanceType", Some(json!(request.size)))]),
            hourly_usd: hourly(Some(num(variant.get("cost_per_hour")).unwrap_or(0.0) / 100.0)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let Some(instance) = find_instance(credentials, instance_id(ref_)?, options).await? else {
            return Ok(gone("No longer exists in CloudRift"));
        };
        Ok(ProviderInstanceStatus {
            state: instance_state(&instance),
            detail: str(json::get(&instance, &["failure", "user_message"])).or_else(|| str(instance.get("status"))).map(str::to_owned),
            public_ip: str(instance.get("host_address")).map(str::to_owned),
            hourly_usd: None,
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let id = instance_id(ref_)?;
        let data = call(credentials, "/instances/terminate", Some(json!({ "selector": { "ById": [id] } })), options, Extra::default()).await?;
        if list(json::get(&data, &["data", "terminated"]), "terminated")?.iter().any(|instance| instance["id"] == id) {
            return Ok(());
        }
        // Not in `terminated`: fine if it is already gone or inactive, a failure otherwise.
        let instance = find_instance(credentials, id, options).await?;
        let Some(instance) = instance.filter(|instance| instance_state(instance) != ProviderInstanceState::Gone) else { return Ok(()) };
        let status = text_or_null(instance.get("status")).unwrap_or_else(|| "unknown".into());
        Err(ProviderHttpError::new(PROVIDER, 200, format!("{PROVIDER}: terminate did not stop instance {id} ({status})"), Value::Null).into())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let data = call(
            credentials,
            "/instances/list",
            Some(json!({
                "selector": { "ByStatus": { "statuses": LIVE_STATUSES } },
                "mask": { "with_connection_info": false, "with_usage_info": false, "with_hardware_info": false, "with_credentials": false },
            })),
            options,
            Extra::default(),
        )
        .await?;
        let mut managed = vec![];
        for instance in list(json::get(&data, &["data", "instances"]), "instances")? {
            let name = json::get_str(instance, &["instance_name"]).unwrap_or("");
            let box_id = box_id_of(instance);
            if box_id.as_deref().is_none_or(str::is_empty) && !name.starts_with("orq-") {
                continue;
            }
            managed.push(ProviderManagedInstance {
                ref_: object([("instanceId", instance.get("id").cloned()), ("instanceType", Some(instance["resource_info"]["instance_type"].clone()))]),
                name: name.to_owned(),
                box_id,
                created_at: checked_iso_time(instance.get("created_at"))?,
                state: instance_state(instance),
            });
        }
        Ok(managed)
    }
}
