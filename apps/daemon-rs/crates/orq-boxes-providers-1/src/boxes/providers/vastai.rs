//! Port of apps/daemon/src/boxes/providers/vastai.ts
//!
//! vast.ai — a GPU marketplace (`https://console.vast.ai/api/v0`, docs
//! `https://docs.vast.ai/api-reference/`). Instances are Docker containers on
//! hosts' machines: no systemd, no Docker inside.
//!
//! Offers and size ids: `offers()` searches rentable, verified, on-demand,
//! single-GPU offers from hosts with ≥ 98 % reliability, room for the box disk and
//! a CUDA driver new enough for every image below, and returns each GPU model's
//! best offer per country, one size per price, vCPU and RAM: what is listed can be rented with any
//! image. A size id is the vast.ai `gpu_name` (`RTX 4090`), with `@<country>` where
//! the best offer is another one; a region id is a two-letter country code or `any`.
//! `create()` repeats that search with the chosen image's CUDA floor, narrowed to the
//! size (and country), and rents the cheapest offer; when the offer was taken in
//! between (404/410 `no_such_ask`, nothing rented) it tries the next one, up to three.
//! Rents are never retried on any other failure.
//!
//! Bootstrap: `runtype: "ssh"` keeps vast.ai's own init in the container (it keeps
//! the container alive) and runs `onstart`, which vast.ai caps at 4048 characters:
//! `BoxBootstrap.staged_posix_script`, the compact first stage that writes the
//! secrets, joins the tailnet and fetches the rest of the bootstrap from the
//! daemon (a full `posix_script` with Tailscale does not fit). A bootstrap without
//! a staged script sends `posix_script`; either is refused before renting when it
//! is too long. `env` is `BoxBootstrap.env` minus its secrets, which `onstart`
//! already carries. No ports are mapped; `orq-agent` dials out. The marker is the instance `label`
//! (`orq-<boxId>`). Prices (`dph_total`) include the disk's storage.
use super::gpu_common::{
    GpuSizeLabelExtras, bearer, gone, gpu_size_label, hourly, iso_time, list, no_offers, num, object, provider_request_worded, ref_field, shown,
    sort_by_price, str, text_or_null, validate_with,
};
use super::http::{ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, box_id_from_instance_name};
use super::vm_common::base_size_id;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxGpuInfo, BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer,
};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::ORQ_AGENT_ENV;
use rt::uri::encode_uri_component;
use rt::{Error, Result, json, str16};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "vast.ai";
const API: &str = "https://console.vast.ai/api";
pub const VAST_ANY_REGION: &str = "any";
/// Disk of every box (GB): toolchains, a checkout and build output.
const VAST_DISK_GB: i64 = 64;
/// vast.ai rejects longer `onstart` scripts.
const VAST_ONSTART_MAX: usize = 4048;
const MIN_RELIABILITY: f64 = 0.98;
const RENT_CANDIDATES: usize = 3;

struct VastImage {
    id: &'static str,
    label: &'static str,
    /// The CUDA driver floor.
    min_cuda: f64,
}
/// vast.ai's own images (Ubuntu, curl, bash, tar; `-auto` picks the host's architecture).
const VAST_IMAGES: [VastImage; 3] = [
    VastImage { id: "vastai/base-image:cuda-12.8.1-auto", label: "Ubuntu + CUDA 12.8", min_cuda: 12.8 },
    VastImage { id: "vastai/base-image:cuda-12.4.1-auto", label: "Ubuntu + CUDA 12.4 (older drivers)", min_cuda: 12.4 },
    VastImage { id: "vastai/pytorch:cuda-12.8.1-auto", label: "PyTorch + CUDA 12.8", min_cuda: 12.8 },
];
const VAST_DEFAULT_IMAGE: &str = VAST_IMAGES[0].id;
/// `LOWEST_CUDA`.
fn lowest_cuda() -> f64 {
    VAST_IMAGES.iter().map(|image| image.min_cuda).fold(f64::INFINITY, f64::min)
}
/// `HIGHEST_CUDA`: the floor every image runs on: what is listed with it can be rented with any of them.
fn highest_cuda() -> f64 {
    VAST_IMAGES.iter().map(|image| image.min_cuda).fold(f64::NEG_INFINITY, f64::max)
}

/// vast.ai error bodies are `{success, error, msg}`: `error` is a code (`auth_error`, `no_such_ask`), `msg` the sentence.
async fn vast_request(request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    provider_request_worded(PROVIDER, request, options).await
}

/// An answer that is no success, in its `msg`, its `error` or `fallback`.
fn refusal(status: u16, data: &Value, fallback: &str, body: Value) -> Error {
    let words = text_or_null(data.get("msg")).or_else(|| text_or_null(data.get("error"))).unwrap_or_else(|| fallback.to_owned());
    ProviderHttpError::new(PROVIDER, status, format!("{PROVIDER}: {words}"), body).into()
}

/// The bootstrap env without its secrets: `onstart` writes them to 0600 files, so they need not sit in every process's environment.
fn vast_env(env: &IndexMap<String, String>) -> IndexMap<String, String> {
    let secrets = [ORQ_AGENT_ENV.bootstrap_token, ORQ_AGENT_ENV.tailscale_auth_key];
    env.iter().filter(|(name, _)| !secrets.contains(&name.as_str())).map(|(name, value)| (name.clone(), value.clone())).collect()
}

/// `"Oregon, US"` → `US`.
fn vast_country(geolocation: Option<&str>) -> Option<String> {
    rt::re!(r"(?:^|,\s*)([A-Z]{2})\s*$").exec(geolocation.unwrap_or("")).map(|found| found.str(1).to_owned())
}

struct SearchFilters<'a> {
    gpu_name: Option<&'a str>,
    country: Option<&'a str>,
    min_cuda: f64,
    limit: usize,
}

/// The search body every offer read and every rent uses (vast.ai's filter language; the object is the body).
fn vast_search_body(filters: SearchFilters) -> Value {
    object([
        ("verified", Some(json!({ "eq": true }))),
        ("external", Some(json!({ "eq": false }))),
        ("rentable", Some(json!({ "eq": true }))),
        ("rented", Some(json!({ "eq": false }))),
        ("reliability", Some(json!({ "gte": MIN_RELIABILITY }))),
        ("num_gpus", Some(json!({ "eq": 1 }))),
        ("disk_space", Some(json!({ "gte": VAST_DISK_GB }))),
        ("cuda_max_good", Some(json!({ "gte": filters.min_cuda }))),
        ("gpu_name", json::non_empty(filters.gpu_name).map(|name| json!({ "eq": name }))),
        ("geolocation", json::non_empty(filters.country).map(|country| json!({ "in": [country] }))),
        ("type", Some(json!("on-demand"))),
        ("allocated_storage", Some(json!(VAST_DISK_GB))),
        ("order", Some(json!([["dph_total", "asc"]]))),
        ("limit", Some(json!(filters.limit))),
    ])
    .into()
}

/// The size `offer` stands for in `region`; its label holds everything a size shows besides the price.
fn vast_size(offer: &Value, model: &str, price: f64, region: &str) -> BoxSizeOffer {
    let vram_mb = num(offer.get("gpu_ram")).filter(|vram| *vram != 0.0);
    let gpu = BoxGpuInfo { model: model.to_owned(), count: 1, vram_gb: vram_mb.map(|vram| rt::num::round(vram / 1024.0)) };
    let vcpu = num(offer.get("cpu_cores_effective")).unwrap_or(0.0).floor();
    let ram_gb = rt::num::round(num(offer.get("cpu_ram")).unwrap_or(0.0) / 1024.0);
    BoxSizeOffer {
        id: if region == VAST_ANY_REGION { model.to_owned() } else { format!("{model}@{region}") },
        label: gpu_size_label(&gpu, GpuSizeLabelExtras { vcpu: Some(vcpu), ram_gb: Some(ram_gb), note: Some("best offer now".into()) }),
        vcpu,
        ram_gb,
        disk_gb: Some(VAST_DISK_GB as f64),
        gpu: Some(gpu),
        hourly_usd: Some(price),
        regions: vec![region.to_owned()],
    }
}

async fn search_offers(credentials: &ProviderCredentials, filters: SearchFilters<'_>, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Post),
        url: format!("{API}/v0/bundles/"),
        headers: bearer(credentials, PROVIDER)?,
        body: Some(vast_search_body(filters)),
        ..Default::default()
    };
    let data = vast_request(request, options).await?.data;
    let offers = list(data.get("offers"), "offers")?.iter();
    Ok(offers.filter(|offer| offer["id"].is_number() && offer["gpu_name"].is_string()).cloned().collect())
}

fn instance_state(instance: &Value) -> ProviderInstanceState {
    match json::get_str(instance, &["actual_status"]) {
        Some("running") => ProviderInstanceState::Running,
        Some("stopped" | "frozen") => ProviderInstanceState::Stopped,
        // A container that exited on its own never comes back to running (vast.ai docs); one the owner stopped did stop.
        Some("exited") if instance["intended_status"] == "stopped" => ProviderInstanceState::Stopped,
        Some("exited") => ProviderInstanceState::Error,
        // null (still being placed), created, loading, rebooting; `offline`/`unknown` (the host lost touch with vast.ai for a while)
        // are transient too.
        _ => ProviderInstanceState::Pending,
    }
}

/// vast.ai's no-longer-available offer answers (nothing was rented).
fn offer_gone(error: &Error) -> bool {
    let Some(error) = error.downcast_ref::<ProviderHttpError>() else { return false };
    error.status == 404 || error.status == 410 || json::stringify(&error.body).contains("no_such_ask")
}

async fn show_instance(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let request = ProviderRequest {
        url: format!("{API}/v0/instances/{}/?owner=me", rt::num::to_string(id)),
        headers: bearer(credentials, PROVIDER)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    let data = vast_request(request, options).await?.data;
    Ok(data.get("instances").filter(|instance| instance.is_object()).cloned())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("Account → Keys → API Keys. Needs instance read/write.".into()),
        optional: None,
    }]
});

/// vast.ai: [`vastai_adapter`].
struct VastaiAdapter;

/// TS `vastaiAdapter`. It holds no state.
pub fn vastai_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(VastaiAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for VastaiAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Vastai
    }
    fn label(&self) -> &str {
        "vast.ai"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://vast.ai"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.vast.ai/manage-keys/"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "GPU boxes are Docker containers on third-party hosts (verified hosts with ≥ 98 % reliability only): no systemd and no Docker inside the box.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(PROVIDER, &options.signal, async {
            vast_request(
                ProviderRequest { url: format!("{API}/v0/users/current/"), headers: bearer(credentials, PROVIDER)?, ..Default::default() },
                options,
            )
            .await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        let offers = search_offers(credentials, SearchFilters { gpu_name: None, country: None, min_cuda: highest_cuda(), limit: 1000 }, options).await?;
        // Offers arrive cheapest first, so the first offer per GPU model (and country) is its best one.
        let mut by_model: IndexMap<String, (IndexSet<String>, Vec<BoxSizeOffer>)> = IndexMap::new();
        let mut countries: IndexSet<String> = IndexSet::new();
        for offer in &offers {
            let Some(price) = hourly(num(offer.get("dph_total"))) else { continue };
            let model = shown(offer.get("gpu_name"));
            let (listed, sizes) =
                by_model.entry(model.clone()).or_insert_with(|| (IndexSet::new(), vec![vast_size(offer, &model, price, VAST_ANY_REGION)]));
            let Some(country) = vast_country(json::get_str(offer, &["geolocation"])) else { continue };
            if !listed.insert(country.clone()) {
                continue;
            }
            let size = vast_size(offer, &model, price, &country);
            match sizes.iter_mut().find(|listed| listed.hourly_usd == Some(price) && listed.label == size.label) {
                Some(same) => same.regions.push(country.clone()),
                None => sizes.push(size),
            }
            countries.insert(country);
        }
        let mut countries: Vec<String> = countries.into_iter().collect();
        rt::sort::sort(&mut countries);
        let mut sizes: Vec<BoxSizeOffer> = by_model.into_values().flat_map(|(_, sizes)| sizes).collect();
        sort_by_price(&mut sizes);
        let mut regions = vec![BoxRegionOffer { id: VAST_ANY_REGION.into(), label: "Any country (cheapest)".into(), country: None }];
        regions.extend(countries.into_iter().map(|country| BoxRegionOffer { id: country.clone(), label: country.clone(), country: Some(country) }));
        let images = VAST_IMAGES.iter().map(|image| BoxImageOffer { id: image.id.into(), label: image.label.into() }).collect();
        Ok(ProviderOffers { sizes, regions, images, price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let onstart = request.bootstrap.staged_posix_script.as_deref().unwrap_or(&request.bootstrap.posix_script);
        let length = str16::len(onstart);
        if length > VAST_ONSTART_MAX {
            return Err(Error::new(format!("{PROVIDER}: the bootstrap script is {length} characters; vast.ai accepts at most {VAST_ONSTART_MAX}")));
        }
        let image = request.image.as_deref().unwrap_or(VAST_DEFAULT_IMAGE);
        let min_cuda = VAST_IMAGES.iter().find(|candidate| candidate.id == image).map_or_else(lowest_cuda, |image| image.min_cuda);
        let country = json::non_empty(Some(&request.region)).filter(|region| *region != VAST_ANY_REGION);
        let gpu_name = base_size_id(&request.size);
        let filters = SearchFilters { gpu_name: Some(gpu_name), country, min_cuda, limit: RENT_CANDIDATES };
        let found = search_offers(credentials, filters, options).await?;
        let candidates: Vec<&Value> = found.iter().filter(|offer| offer["gpu_name"] == gpu_name).take(RENT_CANDIDATES).collect();
        if candidates.is_empty() {
            let place = country.map(|country| format!(" in {country}")).unwrap_or_default();
            return Err(Error::new(format!("{PROVIDER}: no rentable {gpu_name} offer{place} right now")));
        }
        let mut env = vast_env(&request.bootstrap.env);
        env.insert("ORQUESTER_BOX_ID".into(), request.box_id.clone());
        let mut last_error = None;
        for offer in candidates {
            options.signal.throw_if_aborted()?;
            let rent = async {
                // One attempt per offer: a retried rent could rent twice.
                let request = ProviderRequest {
                    method: Some(ProviderMethod::Put),
                    url: format!("{API}/v0/asks/{}/", shown(offer.get("id"))),
                    headers: bearer(credentials, PROVIDER)?,
                    body: Some(json!({
                        "client_id": "me",
                        "image": image,
                        "disk": VAST_DISK_GB,
                        "label": request.name,
                        "runtype": "ssh",
                        "onstart": onstart,
                        "env": env,
                        "cancel_unavail": true,
                    })),
                    attempts: Some(1),
                    timeout_ms: Some(60_000),
                    ..Default::default()
                };
                let data = vast_request(request, options).await?.data;
                let contract = num(data.get("new_contract")).filter(|_| data["success"] != false);
                contract.ok_or_else(|| {
                    let member = |key: &str| data.get(key).cloned();
                    let body = object([("success", member("success")), ("error", member("error")), ("msg", member("msg"))]);
                    refusal(200, &data, "the rent was not accepted", body.into())
                })
            };
            match rent.await {
                Ok(contract) => {
                    return Ok(ProviderCreateResult {
                        ref_: object([
                            ("instanceId", Some(json::number(contract))),
                            ("offerId", offer.get("id").cloned()),
                            ("gpuName", offer.get("gpu_name").cloned()),
                        ]),
                        hourly_usd: hourly(num(offer.get("dph_total"))),
                        ..Default::default()
                    });
                }
                Err(error) if offer_gone(&error) => last_error = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| Error::new("undefined")))
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let Some(instance) = show_instance(credentials, ref_field(PROVIDER, num(ref_.get("instanceId")), "instance id")?, options).await? else {
            return Ok(gone("No longer exists in vast.ai"));
        };
        let message = str(instance.get("status_msg")).map(|message| str16::slice(message.split('\n').next().unwrap_or(""), 0, 200).into_owned());
        Ok(ProviderInstanceStatus {
            state: instance_state(&instance),
            detail: message.or_else(|| str(instance.get("actual_status")).map(str::to_owned)),
            public_ip: str(instance.get("public_ipaddr")).map(|ip| str16::trim(ip).to_owned()),
            hourly_usd: hourly(num(instance.get("dph_total"))),
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let id = ref_field(PROVIDER, num(ref_.get("instanceId")), "instance id")?;
        // Destroying deletes the container disk; Orquester attaches no separate volumes.
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/v0/instances/{}/", rt::num::to_string(id)),
            headers: bearer(credentials, PROVIDER)?,
            body: Some(json!({})),
            ok_statuses: vec![404],
            ..Default::default()
        };
        let ProviderResponse { status, data, .. } = vast_request(request, options).await?;
        if status == 404 || data["success"] != false {
            return Ok(());
        }
        // `success: false` with 200: gone already is fine, anything else is a failed destroy.
        if show_instance(credentials, id, options).await?.is_none() {
            return Ok(());
        }
        Err(refusal(status, &data, "destroy was refused", data.clone()))
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let mut managed = vec![];
        let mut token: Option<String> = None;
        loop {
            options.signal.throw_if_aborted()?;
            let after = token.map(|token| format!("&after_token={}", encode_uri_component(&token))).unwrap_or_default();
            let request = ProviderRequest {
                url: format!("{API}/v1/instances/?limit=25{after}"),
                headers: bearer(credentials, PROVIDER)?,
                ..Default::default()
            };
            let data = vast_request(request, options).await?.data;
            for instance in list(data.get("instances"), "instances")? {
                let Some(label) = str(instance.get("label")).filter(|label| label.starts_with("orq-")) else { continue };
                managed.push(ProviderManagedInstance {
                    ref_: object([("instanceId", instance.get("id").cloned()), ("gpuName", Some(instance["gpu_name"].clone()))]),
                    name: label.to_owned(),
                    box_id: box_id_from_instance_name(label),
                    created_at: iso_time(instance.get("start_date"))?,
                    state: instance_state(instance),
                });
            }
            token = str(data.get("next_token")).map(str::to_owned);
            if token.is_none() {
                return Ok(managed);
            }
        }
    }
}
