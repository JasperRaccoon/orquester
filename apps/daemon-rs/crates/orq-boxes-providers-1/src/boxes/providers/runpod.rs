//! Port of apps/daemon/src/boxes/providers/runpod.ts
//!
//! RunPod — GPU pods through the REST API v2 (`https://api.runpod.io/v2`, spec:
//! `/v2/openapi.json`; the GraphQL/v1 API retires 2026-11-15 and is not used).
//!
//! A pod is a Docker container (no systemd, no Docker inside), so the bootstrap
//! is the container's ENTRYPOINT (`BoxBootstrap.container_command`) with
//! `BoxBootstrap.env`; no ports are exposed — `orq-agent` dials out.
//!
//! Size ids are `<cloud>:<gpuTypeId>` (`community:NVIDIA GeForce RTX 4090`): one
//! GPU of that catalog type on RunPod's community or secure cloud. Region ids are
//! data center ids (`EU-RO-1`) or `any` (the scheduler picks; the only choice on
//! community cloud, whose stock is not reported per data center). Pods carry no
//! labels: the marker is the pod name `orq-<boxId>` plus an `ORQUESTER_BOX_ID`
//! env var.
use super::gpu_common::{
    GpuSizeLabelExtras, bearer, checked_iso_time, gone, gpu_size_label, hourly, is_not_found, list, no_offers, num, object, sort_by_price, str, text, text_or_null,
    throw_if_aborted, validate_with,
};
use super::http::{ProviderMethod, ProviderRequest, box_id_from_instance_name, provider_request};
use async_trait::async_trait;
use futures::FutureExt;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxGpuInfo, BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer,
};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::uri::encode_uri_component;
use rt::{Error, Result, json};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "RunPod";
const API: &str = "https://api.runpod.io/v2";
pub const RUNPOD_ANY_REGION: &str = "any";
/// Container disk (GB) of every pod: room for toolchains and a checkout; billed only while running.
const CONTAINER_DISK_GB: f64 = 80.0;

struct RunpodImage {
    id: &'static str,
    label: &'static str,
    min_cuda_version: Option<&'static str>,
}
/// Official RunPod base images (Ubuntu with curl, bash, tar, git); the CUDA floor keeps the host driver compatible.
const RUNPOD_IMAGES: [RunpodImage; 3] = [
    RunpodImage { id: "runpod/base:1.4.1-cuda1281-ubuntu2404", label: "Ubuntu 24.04 + CUDA 12.8", min_cuda_version: Some("12.8") },
    RunpodImage { id: "runpod/base:1.4.1-cuda1300-ubuntu2404", label: "Ubuntu 24.04 + CUDA 13.0", min_cuda_version: Some("13.0") },
    RunpodImage { id: "runpod/base:1.4.1-ubuntu2404", label: "Ubuntu 24.04 (driver only, no CUDA toolkit)", min_cuda_version: None },
];
pub const RUNPOD_DEFAULT_IMAGE: &str = RUNPOD_IMAGES[0].id;

rt::string_enum! {
    /// RunPod's two clouds.
    pub enum RunpodCloud { Community = "COMMUNITY", Secure = "SECURE" }
}

/// What [`parse_runpod_size`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunpodSize {
    pub cloud: RunpodCloud,
    pub gpu_id: String,
}

/// `community:<gpu id>` → its parts; fails on anything else.
pub fn parse_runpod_size(size: &str) -> Result<RunpodSize> {
    let Some(found) = rt::re!(r"^(community|secure):(.+)$").exec(size) else {
        return Err(Error::new(format!("{PROVIDER}: unknown size \"{size}\"")));
    };
    let cloud = if found.str(1) == "community" { RunpodCloud::Community } else { RunpodCloud::Secure };
    Ok(RunpodSize { cloud, gpu_id: found.str(2).to_owned() })
}

/// `REGION_LABELS[region]`.
fn region_label(region: &str) -> Option<&'static str> {
    Some(match region {
        "NORTH_AMERICA" => "North America",
        "SOUTH_AMERICA" => "South America",
        "EUROPE" => "Europe",
        "ASIA" => "Asia",
        "MIDDLE_EAST" => "Middle East",
        "AFRICA" => "Africa",
        "OCEANIA" => "Oceania",
        _ => return None,
    })
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    bearer(credentials, PROVIDER)
}

fn pod_state(status: Option<&str>) -> ProviderInstanceState {
    match status {
        Some("RUNNING") => ProviderInstanceState::Running,
        Some("EXITED") => ProviderInstanceState::Stopped,
        Some("ERROR") => ProviderInstanceState::Error,
        Some("TERMINATED") => ProviderInstanceState::Gone,
        _ => ProviderInstanceState::Pending,
    }
}

fn pod_ip(pod: &Value) -> Result<Option<String>> {
    let ports = list(json::get(pod, &["runtime", "ports"]), "runtime.ports")?;
    Ok(ports.iter().find_map(|port| str(port.get("ip"))).map(str::to_owned))
}

fn pod_id(ref_: &ProviderInstanceRef) -> Result<&str> {
    str(ref_.get("podId")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no pod id")))
}

/// A DC's two-letter country from its id (`EU-RO-1` → RO, `US-KS-2` → US, `EUR-IS-1` → IS).
fn data_center_country(id: &str) -> Option<String> {
    let parts: Vec<&str> = id.split('-').collect();
    match parts[..] {
        [area @ ("US" | "CA"), _, _, ..] => Some(area.to_owned()),
        [_, country, _, ..] if rt::re!(r"^[A-Z]{2}$").test(country) => Some(country.to_owned()),
        _ => None,
    }
}

async fn list_gpu_types(credentials: &ProviderCredentials, cloud: RunpodCloud, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let url = format!("{API}/catalog/gpus?include=AVAILABILITY&product=POD&count=1&cloud={}", cloud.as_str());
    let data = provider_request(PROVIDER, ProviderRequest { url, headers: headers(credentials)?, ..Default::default() }, options).await?.data;
    Ok(list(data.get("gpus"), "gpus")?.to_vec())
}

fn sizes_for(gpus: &[Value], cloud: RunpodCloud) -> Result<Vec<BoxSizeOffer>> {
    let (key, label) = match cloud {
        RunpodCloud::Community => ("community", "Community"),
        RunpodCloud::Secure => ("secure", "Secure"),
    };
    let available = |value: &Value| json::truthy_opt(value.get("availability")) && value["availability"] != "NONE";
    let mut sizes = vec![];
    for gpu in gpus {
        // The catalog lists every type in both answers; `community`/`secure` says whether the cloud offers it at all,
        // `availability` is the stock for one GPU right now.
        if gpu[key] != true || !available(gpu) {
            continue;
        }
        // The images are CUDA images with a CUDA floor; AMD (ROCm) types would never be placed with them.
        if gpu["manufacturer"] != "NVIDIA" {
            continue;
        }
        let Some(price) = hourly(num(json::get(gpu, &["price", key]))) else { continue };
        let info = BoxGpuInfo { model: text(gpu.get("name")), count: 1, vram_gb: num(gpu.get("memory")) };
        let data_centers = list(gpu.get("dataCenters"), "dataCenters")?.iter().filter(|dc| available(dc)).map(|dc| text(dc.get("id")));
        sizes.push(BoxSizeOffer {
            id: format!("{key}:{}", text(gpu.get("id"))),
            label: gpu_size_label(&info, GpuSizeLabelExtras { note: Some(format!("{label} cloud")), ..Default::default() }),
            // RunPod sizes the pod's vCPU and RAM per GPU at placement; they are known once it exists.
            vcpu: 0.0,
            ram_gb: 0.0,
            disk_gb: Some(CONTAINER_DISK_GB),
            regions: std::iter::once(RUNPOD_ANY_REGION.to_owned()).chain(data_centers).collect(),
            gpu: Some(info),
            hourly_usd: Some(price),
        });
    }
    Ok(sizes)
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: Some("rpa_…".into()),
        help: Some("Settings → API Keys. Read/Write access (or restricted with Pods read/write).".into()),
        optional: None,
    }]
});

/// RunPod: [`runpod_adapter`].
struct RunpodAdapter;

/// TS `runpodAdapter`. It holds no state.
pub fn runpod_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(RunpodAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for RunpodAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Runpod
    }
    fn label(&self) -> &str {
        "RunPod"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://www.runpod.io"
    }
    fn credentials_url(&self) -> &str {
        "https://console.runpod.io/user/settings"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("GPU boxes are RunPod pods (Docker containers): no systemd and no Docker inside the box.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(PROVIDER, &options.signal, async {
            provider_request(PROVIDER, ProviderRequest { url: format!("{API}/pods?limit=1"), headers: headers(credentials)?, ..Default::default() }, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        let gpu_types = |cloud: RunpodCloud| {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move { list_gpu_types(&credentials, cloud, &options).await }.boxed_local()
        };
        let data_centers = {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move {
                let request = ProviderRequest { url: format!("{API}/catalog/datacenters"), headers: headers(&credentials)?, ..Default::default() };
                let data = provider_request(PROVIDER, request, &options).await?.data;
                Ok(list(data.get("dataCenters"), "dataCenters")?.to_vec())
            }
            .boxed_local()
        };
        let answers = rt::promise::all([gpu_types(RunpodCloud::Community), gpu_types(RunpodCloud::Secure), data_centers]).await?;
        let [community, secure, data_centers] = <[_; 3]>::try_from(answers).unwrap_or_default();
        let mut sizes = sizes_for(&community, RunpodCloud::Community)?;
        sizes.extend(sizes_for(&secure, RunpodCloud::Secure)?);
        sort_by_price(&mut sizes);
        let used: HashSet<&str> = sizes.iter().flat_map(|size| &size.regions).map(String::as_str).collect();
        let mut regions = vec![BoxRegionOffer { id: RUNPOD_ANY_REGION.into(), label: "Any data center".into(), country: None }];
        for data_center in &data_centers {
            let Some(id) = json::get_str(data_center, &["id"]).filter(|id| used.contains(id)) else { continue };
            let area = json::get_str(data_center, &["region"]).and_then(region_label);
            regions.push(BoxRegionOffer {
                id: id.to_owned(),
                label: area.map_or_else(|| id.to_owned(), |area| format!("{id} ({area})")),
                country: data_center_country(id),
            });
        }
        let images = RUNPOD_IMAGES.iter().map(|image| BoxImageOffer { id: image.id.into(), label: image.label.into() }).collect();
        Ok(ProviderOffers { sizes, regions, images, price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let RunpodSize { cloud, gpu_id } = parse_runpod_size(&request.size)?;
        let image = request.image.as_deref().unwrap_or(RUNPOD_DEFAULT_IMAGE);
        let min_cuda_version = RUNPOD_IMAGES.iter().find(|candidate| candidate.id == image).and_then(|image| image.min_cuda_version);
        let box_id = request.tags.get("orquester-box").unwrap_or(&request.box_id);
        let mut env = request.bootstrap.env.clone();
        env.insert("ORQUESTER_BOX_ID".into(), box_id.clone());
        let placed = !request.region.is_empty() && request.region != RUNPOD_ANY_REGION;
        let gpu = object([("id", Some(json!(gpu_id))), ("count", Some(json!(1))), ("minCudaVersion", min_cuda_version.map(Value::from))]);
        let body = object([
            ("name", Some(json!(request.name))),
            ("image", Some(json!(image))),
            ("cloud", Some(json!(cloud.as_str()))),
            ("gpu", Some(gpu.into())),
            ("dataCenterIds", placed.then(|| json!([request.region]))),
            ("disk", Some(json!(CONTAINER_DISK_GB))),
            // Exec form: the image's own start script (sshd, Jupyter) is replaced by the bootstrap.
            ("entrypoint", Some(json!(request.bootstrap.container_command))),
            ("cmd", Some(json!([]))),
            ("env", Some(json!(env))),
            ("ports", Some(json!([]))),
            ("startSsh", Some(json!(false))),
            ("startJupyter", Some(json!(false))),
        ]);
        // One attempt: a retried create could rent a second pod.
        let request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/pods"),
            headers: headers(credentials)?,
            body: Some(body.into()),
            attempts: Some(1),
            timeout_ms: Some(60_000),
            ..Default::default()
        };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let Some(id) = json::get_str(&data, &["id"]) else {
            return Err(Error::new(format!("{PROVIDER}: the create response carried no pod id")));
        };
        Ok(ProviderCreateResult {
            ref_: object([
                ("podId", Some(json!(id))),
                ("cloud", Some(json!(cloud.as_str()))),
                ("gpuId", Some(json!(gpu_id))),
                ("dataCenterId", Some(data["dataCenterId"].clone())),
            ]),
            hourly_usd: hourly(num(data.get("cost"))),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let read = async {
            let request = ProviderRequest {
                url: format!("{API}/pods/{}", encode_uri_component(pod_id(ref_)?)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            if data.is_null() {
                return Err(Error::type_error("Cannot read properties of null (reading 'status')"));
            }
            let state = pod_state(json::get_str(&data, &["status"]));
            Ok(ProviderInstanceStatus {
                state,
                detail: match state {
                    ProviderInstanceState::Gone => Some("Terminated in RunPod".into()),
                    ProviderInstanceState::Error => Some("RunPod reports the pod failed".into()),
                    _ => text_or_null(data.get("status")),
                },
                public_ip: pod_ip(&data)?,
                hourly_usd: hourly(num(data.get("cost"))),
            })
        };
        match read.await {
            Err(error) if is_not_found(&error) => Ok(gone("No longer exists in RunPod")),
            answer => answer,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        // DELETE terminates the pod and its container disk; no volumes are attached. 404 = already gone.
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/pods/{}", encode_uri_component(pod_id(ref_)?)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request(PROVIDER, request, options).await?;
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let mut managed = vec![];
        let mut cursor: Option<String> = None;
        loop {
            throw_if_aborted(&options.signal)?;
            let after = cursor.map(|cursor| format!("&cursor={}", encode_uri_component(&cursor))).unwrap_or_default();
            let request = ProviderRequest { url: format!("{API}/pods?limit=500{after}"), headers: headers(credentials)?, ..Default::default() };
            let data = provider_request(PROVIDER, request, options).await?.data;
            for pod in list(data.get("pods"), "pods")? {
                let Some(name) = json::get_str(pod, &["name"]).filter(|name| name.starts_with("orq-")) else { continue };
                managed.push(ProviderManagedInstance {
                    ref_: object([
                        ("podId", pod.get("id").cloned()),
                        ("cloud", Some(pod["cloud"].clone())),
                        ("gpuId", Some(pod["gpu"]["id"].clone())),
                        ("dataCenterId", Some(pod["dataCenterId"].clone())),
                    ]),
                    name: name.to_owned(),
                    box_id: str(json::get(pod, &["env", "ORQUESTER_BOX_ID"])).map(str::to_owned).or_else(|| box_id_from_instance_name(name)),
                    created_at: checked_iso_time(pod.get("createdAt"))?,
                    state: pod_state(json::get_str(pod, &["status"])),
                });
            }
            let more = json::truthy_opt(json::get(&data, &["pagination", "hasNextPage"]));
            cursor = json::get(&data, &["pagination", "nextCursor"]).filter(|cursor| more && json::truthy(cursor)).map(json::string);
            if cursor.is_none() {
                return Ok(managed);
            }
        }
    }
}
