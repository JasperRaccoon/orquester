//! Port of apps/daemon/src/boxes/providers/jarvislabs.ts
//!
//! Jarvislabs.ai — GPU instances through the backend the official `jarvislabs`
//! SDK/CLI uses (OpenAPI at `https://backendn.jarvislabs.net/openapi.json`).
//! Each region has its own host: create and destroy go to the instance's region
//! host, account-wide reads (instances, scripts, balance, prices) to the default
//! (Noida) host. Many failures come back as HTTP 200 with `success: false` or
//! without the expected id, so bodies are checked, not only statuses.
//!
//! Instances are containers from Jarvislabs templates (no systemd, no Docker
//! inside); boxes use the `pytorch` template (Ubuntu, curl, bash). The bootstrap
//! is a Jarvislabs startup script: uploaded per box (`orq-<boxId>`), passed by id
//! at create, run as root on launch, deleted with the box; it starts
//! `posix_script` detached. Sizes are Jarvislabs `gpu_type`s (1 GPU), regions
//! their region names; prices come live from `misc/server_meta`, with the bundled
//! table as fallback. The marker is the instance name `orq-<boxId>` (Jarvislabs
//! allows 40 characters).
use super::gpu_common::{
    GpuSizeLabelExtras, bearer, detached_start_command, gone, gpu_size_label, hourly, list, no_offers, num, object, present, shown, sort_by_price, str,
    validate_with,
};
use super::gpu_price_tables::table_hourly_usd;
use super::http::{ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, box_id_from_instance_name, provider_request};
use super::vm_common::{RegionalSizeBase, base_size_id, offers_by_regional_price};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::abort::AbortSignal;
use rt::intl::locale_compare;
use rt::uri::encode_uri_component;
use rt::{Error, Result, json};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Jarvislabs";
const DEFAULT_HOST: &str = "https://backendn.jarvislabs.net/";
const TEMPLATE: &str = "pytorch";

/// Region → its API host.
pub static JARVIS_HOSTS: LazyLock<IndexMap<&'static str, &'static str>> = LazyLock::new(|| {
    IndexMap::from([
        ("india-noida-01", DEFAULT_HOST),
        ("india-chennai-01", "https://backendc.jarvislabs.net/"),
        ("europe-01", "https://backendeu.jarvislabs.net/"),
    ])
});
pub const JARVIS_STORAGE_GB: f64 = 100.0;

/// What [`multipart_script`] makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultipartScript {
    pub body: String,
    pub content_type: String,
}

/// `multipart/form-data` with one file field, as `scripts/add` wants (the HTTP helper sends strings as is).
pub fn multipart_script(content: &str, filename: &str) -> MultipartScript {
    let boundary = format!("----orq{}", rt::crypto::random_hex(12));
    let body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"script\"; filename=\"{filename}\"\r\n\
         Content-Type: application/x-sh\r\n\r\n\
         {content}\r\n\
         --{boundary}--\r\n"
    );
    MultipartScript { body, content_type: format!("multipart/form-data; boundary={boundary}") }
}

/// The startup script Jarvislabs runs: start `posix_script` detached so the container start is not held up.
pub fn jarvis_startup_script(posix_script: &str) -> String {
    format!("#!/bin/bash\n{}\n", detached_start_command(posix_script))
}

/// `REGION_LABELS[region]`: label and country.
fn region_label(region: &str) -> Option<(&'static str, Option<&'static str>)> {
    match region {
        "india-noida-01" => Some(("Noida, India (IN2)", Some("IN"))),
        "india-chennai-01" => Some(("Chennai, India (IN1)", Some("IN"))),
        "europe-01" => Some(("Europe (EU1)", None)),
        _ => None,
    }
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    bearer(credentials, PROVIDER)
}

fn host_for(region: &str) -> Result<&'static str> {
    JARVIS_HOSTS.get(region).copied().ok_or_else(|| Error::new(format!("{PROVIDER}: unknown region {region}")))
}

/// Jarvislabs spells success as `success`, `"True"`, or `sucess`.
fn succeeded(body: &Value) -> bool {
    let value = present(body.get("success")).or_else(|| body.get("sucess"));
    value.is_some_and(|value| *value == true || value == "True" || value == "true")
}

fn body_message(body: &Value) -> Option<&str> {
    ["message", "error", "detail"].into_iter().find_map(|key| str(body.get(key)))
}

/// A reply that is no success, in its own words or `fallback`.
fn refusal(status: u16, body: Value, fallback: &str) -> Error {
    let message = format!("{PROVIDER}: {}", body_message(&body).unwrap_or(fallback));
    ProviderHttpError::new(PROVIDER, status, message, body).into()
}

fn instance_state(instance: &Value) -> ProviderInstanceState {
    match json::get_str(instance, &["status"]).unwrap_or("").to_lowercase().as_str() {
        "running" => ProviderInstanceState::Running,
        "paused" | "pausing" => ProviderInstanceState::Stopped,
        "destroying" | "destroyed" => ProviderInstanceState::Gone,
        "failed" => ProviderInstanceState::Error,
        // Creating, Resuming.
        _ => ProviderInstanceState::Pending,
    }
}

fn machine_id(ref_: &ProviderInstanceRef) -> Result<f64> {
    num(ref_.get("machineId")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no machine id")))
}

async fn call(request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    provider_request(PROVIDER, request, options).await
}

async fn server_meta(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let url = format!("{DEFAULT_HOST}misc/server_meta?workload_type=container");
    let data = call(ProviderRequest { url, headers: headers(credentials)?, ..Default::default() }, options).await?.data;
    let rows = list(data.get("server_meta"), "server_meta")?.iter();
    Ok(rows.filter(|row| row["gpu_type"].is_string() && row["region"].is_string() && row["workload_type"] != "vm").cloned().collect())
}

fn free_devices(row: &Value) -> f64 {
    num(row.get("effective_num_free_devices")).or_else(|| num(row.get("num_free_devices"))).unwrap_or(0.0)
}

fn row_price(row: &Value) -> (Option<f64>, BoxPriceSource) {
    match hourly(num(row.get("price_per_hour"))) {
        Some(live) => (Some(live), BoxPriceSource::Live),
        None => (table_hourly_usd(BoxProviderId::Jarvislabs, &shown(row.get("gpu_type")), 1), BoxPriceSource::Table),
    }
}

/// A `success: false` reply that says the instance does not exist (`"Instance not found"`).
fn says_not_found(body: &Value) -> bool {
    rt::re!(r"\b(not found|does not exist|no such)\b", "i").test(body_message(body).unwrap_or(""))
}

/// The instance, or `None` when Jarvislabs says it does not exist (404, or a 200 `success: false` reply saying so). Any other
/// unsuccessful reply fails: it proves nothing about the instance.
async fn fetch_instance(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let request = ProviderRequest {
        url: format!("{DEFAULT_HOST}users/fetch/{}", rt::num::to_string(id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    let ProviderResponse { status, data, .. } = call(request, options).await?;
    if status == 404 {
        return Ok(None);
    }
    if succeeded(&data)
        && let Some(instance) = data.get("instance").filter(|instance| json::truthy(instance))
    {
        return Ok(Some(instance.clone()));
    }
    if !succeeded(&data) && says_not_found(&data) {
        return Ok(None);
    }
    Err(refusal(status, data, "the instance could not be read"))
}

async fn script_id_by_name(credentials: &ProviderCredentials, name: &str, options: &ProviderCallOptions) -> Result<Option<f64>> {
    let request = ProviderRequest { url: format!("{DEFAULT_HOST}scripts/"), headers: headers(credentials)?, ..Default::default() };
    let data = call(request, options).await?.data;
    let named = list(data.get("script_meta"), "script_meta")?.iter().filter(|script| script["script_name"] == name);
    let newest = named.map(|script| num(script.get("script_id")).unwrap_or(-1.0)).fold(-1.0, f64::max);
    Ok(Some(newest).filter(|newest| *newest >= 0.0))
}

async fn delete_script(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{DEFAULT_HOST}scripts/?script_id={}", rt::num::to_string(id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    call(request, options).await?;
    Ok(())
}

/// Delete a box's script, looked up by name when its id is not known.
async fn remove_script(credentials: &ProviderCredentials, name: &str, id: Option<f64>, options: &ProviderCallOptions) -> Result<()> {
    let id = match id {
        Some(id) => Some(id),
        None => script_id_by_name(credentials, name, options).await?,
    };
    match id {
        Some(id) => delete_script(credentials, id, options).await,
        None => Ok(()),
    }
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("Settings → API keys.".into()),
        optional: None,
    }]
});

/// Jarvislabs: [`jarvislabs_adapter`].
struct JarvislabsAdapter;

/// TS `jarvislabsAdapter`. It holds no state.
pub fn jarvislabs_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(JarvislabsAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for JarvislabsAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Jarvislabs
    }
    fn label(&self) -> &str {
        "Jarvislabs"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://jarvislabs.ai"
    }
    fn credentials_url(&self) -> &str {
        "https://jarvislabs.ai/settings/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("GPU boxes are Jarvislabs template containers (no systemd, no Docker inside). Regions are in India and Europe.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(PROVIDER, &options.signal, async {
            call(ProviderRequest { url: format!("{DEFAULT_HOST}users/balance"), headers: headers(credentials)?, ..Default::default() }, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        let rows = server_meta(credentials, options).await?;
        let mut by_gpu: IndexMap<String, (RegionalSizeBase, IndexMap<String, Option<f64>>)> = IndexMap::new();
        let mut regions: IndexMap<String, BoxRegionOffer> = IndexMap::new();
        let mut from_table = false;
        for row in &rows {
            if free_devices(row) < 1.0 {
                continue;
            }
            let (price, source) = row_price(row);
            let Some(price) = price else { continue };
            if source == BoxPriceSource::Table {
                from_table = true;
            }
            let region = shown(row.get("region"));
            let known = region_label(&region);
            regions.insert(
                region.clone(),
                BoxRegionOffer {
                    id: region.clone(),
                    label: known.map_or_else(|| region.clone(), |(label, _)| label.to_owned()),
                    country: known.and_then(|(_, country)| country).map(str::to_owned),
                },
            );
            let gpu_type = shown(row.get("gpu_type"));
            if let Some((_, prices)) = by_gpu.get_mut(&gpu_type) {
                let cheapest = prices.entry(region).or_insert(Some(price));
                *cheapest = cheapest.map(|cheapest| cheapest.min(price));
                continue;
            }
            let gpu = BoxGpuInfo { model: gpu_type.clone(), count: 1, vram_gb: num(row.get("vram")) };
            let vcpu = num(row.get("cpus_per_gpu")).unwrap_or(0.0);
            let ram_gb = num(row.get("ram_per_gpu")).unwrap_or(0.0);
            let base = RegionalSizeBase {
                label: gpu_size_label(&gpu, GpuSizeLabelExtras { vcpu: Some(vcpu), ram_gb: Some(ram_gb), note: None }),
                vcpu,
                ram_gb,
                disk_gb: Some(JARVIS_STORAGE_GB),
                gpu: Some(gpu),
            };
            by_gpu.insert(gpu_type, (base, IndexMap::from([(region, Some(price))])));
        }
        let mut sizes: Vec<BoxSizeOffer> =
            by_gpu.iter().flat_map(|(gpu_type, (base, prices))| offers_by_regional_price(base, gpu_type, prices)).collect();
        sort_by_price(&mut sizes);
        let mut regions: Vec<BoxRegionOffer> = regions.into_values().collect();
        rt::sort::sort_by(&mut regions, |a, b| locale_compare(&a.id, &b.id));
        let price_source = if from_table { BoxPriceSource::Table } else { BoxPriceSource::Live };
        Ok(ProviderOffers { sizes, regions, images: vec![], price_source })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let host = host_for(&request.region)?;
        let gpu_type = base_size_id(&request.size);
        let rows = server_meta(credentials, options).await?;
        let Some(row) = rows.iter().find(|row| row["gpu_type"] == gpu_type && row["region"] == request.region.as_str()) else {
            return Err(Error::new(format!("{PROVIDER}: {gpu_type} is not offered in {}", request.region)));
        };
        let name = &request.name;

        let mut script_id = None;
        let created = async {
            // 1. The startup script, uploaded under the box's name (the upload answers without an id).
            let upload = multipart_script(&jarvis_startup_script(&request.bootstrap.posix_script), "orq-bootstrap.sh");
            let mut upload_headers = headers(credentials)?;
            upload_headers.insert("Content-Type".into(), upload.content_type);
            let uploaded = call(
                ProviderRequest {
                    method: Some(ProviderMethod::Post),
                    url: format!("{DEFAULT_HOST}scripts/add?name={}", encode_uri_component(name)),
                    headers: upload_headers,
                    body: Some(upload.body.into()),
                    attempts: Some(1),
                    ..Default::default()
                },
                options,
            )
            .await?
            .data;
            script_id = script_id_by_name(credentials, name, options).await?;
            let Some(script_id) = script_id else {
                let reason = body_message(&uploaded).map(|message| format!(" ({message})")).unwrap_or_default();
                return Err(Error::new(format!("{PROVIDER}: the startup script was not stored{reason}")));
            };

            // 2. The instance. One attempt: the API has no idempotency key.
            let created = call(
                ProviderRequest {
                    method: Some(ProviderMethod::Post),
                    url: format!("{host}templates/{TEMPLATE}/create"),
                    headers: headers(credentials)?,
                    body: Some(json!({
                        "gpu_type": gpu_type,
                        "num_gpus": 1,
                        "hdd": JARVIS_STORAGE_GB,
                        "region": request.region,
                        "name": name,
                        "is_spot": false,
                        "duration": "hour",
                        "disk_type": "ssd",
                        "http_ports": "",
                        "script_id": rt::num::to_string(script_id),
                        "script_args": "",
                        "fs_id": null,
                        "arguments": "",
                    })),
                    attempts: Some(1),
                    timeout_ms: Some(120_000),
                    ..Default::default()
                },
                options,
            )
            .await?;
            let Some(id) = num(created.data.get("machine_id")) else {
                return Err(refusal(created.status, created.data, "the instance was not created"));
            };
            Ok(ProviderCreateResult {
                ref_: object([
                    ("machineId", Some(json::number(id))),
                    ("region", Some(json!(request.region))),
                    ("scriptId", Some(json::number(script_id))),
                    ("name", Some(json!(name))),
                ]),
                hourly_usd: row_price(row).0,
                ..Default::default()
            })
        };
        let created = created.await;
        // Drop the script here: without an instance nothing else finds it. A create cut off by the daemon's stop may have made one,
        // which the next daemon takes over with its script.
        if created.is_err() && !options.signal.aborted() {
            let _ = remove_script(credentials, name, script_id, &ProviderCallOptions { signal: AbortSignal::timeout(30_000) }).await;
        }
        created
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let Some(instance) = fetch_instance(credentials, machine_id(ref_)?, options).await? else {
            return Ok(gone("No longer exists in Jarvislabs"));
        };
        Ok(ProviderInstanceStatus {
            state: instance_state(&instance),
            detail: str(instance.get("status")).map(str::to_owned),
            public_ip: str(instance.get("public_ip")).map(str::to_owned),
            hourly_usd: None,
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let id = machine_id(ref_)?;
        let host = match str(ref_.get("region")) {
            Some(region) => host_for(region)?,
            None => DEFAULT_HOST,
        };
        let request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{host}misc/destroy?machine_id={}", rt::num::to_string(id)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        let failure = match call(request, options).await {
            Ok(response) if succeeded(&response.data) => None,
            Ok(response) => Some(refusal(200, response.data, "destroy was refused")),
            Err(error) if error.is::<ProviderHttpError>() => Some(error),
            Err(error) => return Err(error),
        };
        if let Some(failure) = failure {
            // Destroy is not reliably idempotent: gone or already destroying counts as done.
            let instance = fetch_instance(credentials, id, options).await?;
            if instance.is_some_and(|instance| instance_state(&instance) != ProviderInstanceState::Gone) {
                return Err(failure);
            }
        }
        let mut script_id = num(ref_.get("scriptId"));
        if script_id.is_none()
            && let Some(name) = str(ref_.get("name")).filter(|name| name.starts_with("orq-"))
        {
            script_id = script_id_by_name(credentials, name, options).await?;
        }
        if let Some(script_id) = script_id {
            delete_script(credentials, script_id, options).await?;
        }
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let request = ProviderRequest { url: format!("{DEFAULT_HOST}users/fetch"), headers: headers(credentials)?, ..Default::default() };
        let ProviderResponse { status, data, .. } = call(request, options).await?;
        // An error reply is not an empty account: the reconciler would take every box for gone.
        if !succeeded(&data) || data.get("instances").is_some_and(|instances| !instances.is_array()) {
            return Err(refusal(status, data, "the instance list could not be read"));
        }
        let managed = list(data.get("instances"), "instances")?.iter().filter_map(|instance| {
            let name = json::get_str(instance, &["name"]).filter(|name| name.starts_with("orq-"))?;
            Some(ProviderManagedInstance {
                ref_: object([
                    ("machineId", instance.get("machine_id").cloned()),
                    ("region", Some(instance["region"].clone())),
                    ("name", Some(json!(name))),
                ]),
                name: name.to_owned(),
                box_id: box_id_from_instance_name(name),
                created_at: None,
                state: instance_state(instance),
            })
        });
        Ok(managed.collect())
    }
}
