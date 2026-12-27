//! Port of apps/daemon/src/boxes/providers/tensordock.ts
//!
//! TensorDock — GPU VMs through the v2 API (`https://dashboard.tensordock.com/api/v2`,
//! docs `/api/docs/*`). Full VMs with cloud-init, so the bootstrap is cloud-init.
//!
//! Linux + GPU only. TensorDock's one Windows image (`windows10`) runs no
//! first-boot script: `cloud_init` is Linux cloud-config only, the Windows deploy
//! takes nothing but an administrator password, and there is no snapshot API to
//! build a prepared image (spec §11.1, spike 6). Without an unattended way to
//! start `orq-agent`, Windows + GPU stays with OVHcloud.
//!
//! Sizes: one per GPU model (`v0Name`, e.g. `geforcertx4090-pcie-24gb`), always
//! 1 GPU with [`TENSORDOCK_VCPU`] vCPU, [`TENSORDOCK_RAM_GB`] GB RAM and
//! [`TENSORDOCK_STORAGE_GB`] GB disk (TensorDock's minimum), priced from the
//! live per-location rates. Regions are location ids, or `any` for the cheapest
//! location with that GPU at create time. Instances carry no tags: the marker is
//! the instance name `orq-<boxId>`.
use super::gpu_common::{
    GpuSizeLabelExtras, bearer, gone, gpu_size_label, hourly, is_not_found, list, no_offers, num, object, present, sort_by_price, str, text, text_or_null,
    validate_with,
};
use super::http::{ProviderMethod, ProviderRequest, box_id_from_instance_name, provider_request};
use async_trait::async_trait;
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
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "TensorDock";
const API: &str = "https://dashboard.tensordock.com/api/v2";
pub const TENSORDOCK_ANY_REGION: &str = "any";
pub const TENSORDOCK_VCPU: f64 = 8.0;
pub const TENSORDOCK_RAM_GB: f64 = 32.0;
pub const TENSORDOCK_STORAGE_GB: f64 = 100.0;
/// Image id → label.
const TENSORDOCK_IMAGES: [(&str, &str); 3] =
    [("ubuntu2404", "Ubuntu 24.04"), ("ubuntu2204", "Ubuntu 22.04"), ("ubuntu2404_ml_pytorch", "Ubuntu 24.04 + PyTorch")];
pub const TENSORDOCK_DEFAULT_IMAGE: &str = TENSORDOCK_IMAGES[0].0;
/// Where cloud-init writes the bootstrap; root-only.
const BOOTSTRAP_PATH: &str = "/root/.orq-bootstrap.sh";

/// Hourly USD of the fixed size on this location: GPU + vCPU + RAM + storage rates. `gpu`: a location's GPU entry, as sent.
pub fn tensordock_hourly(gpu: &Value) -> Option<f64> {
    let gpu_price = num(gpu.get("price_per_hr"))?;
    let rate = |key: &str| num(json::get(gpu, &["pricing", key])).unwrap_or(0.0);
    hourly(Some(
        gpu_price + TENSORDOCK_VCPU * rate("per_vcpu_hr") + TENSORDOCK_RAM_GB * rate("per_gb_ram_hr") + TENSORDOCK_STORAGE_GB * rate("per_gb_storage_hr"),
    ))
}

/// cloud-init as TensorDock's object form: write the bootstrap root-only, start it detached.
pub fn tensordock_cloud_init(posix_script: &str) -> Value {
    json!({
        "write_files": [{ "path": BOOTSTRAP_PATH, "content": posix_script, "owner": "root:root", "permissions": "0700" }],
        "runcmd": [format!("nohup sh {BOOTSTRAP_PATH} >/var/log/orq-bootstrap.log 2>&1 &")],
    })
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    bearer(credentials, PROVIDER)
}

/// Whether a location can host the fixed box size with this GPU.
fn fits(gpu: &Value) -> bool {
    let max = |key: &str| num(json::get(gpu, &["resources", key])).unwrap_or(f64::INFINITY);
    num(gpu.get("max_count")).unwrap_or(0.0) >= 1.0
        && max("max_vcpus") >= TENSORDOCK_VCPU
        && max("max_ram_gb") >= TENSORDOCK_RAM_GB
        && max("max_storage_gb") >= TENSORDOCK_STORAGE_GB
}

async fn list_locations(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let request = ProviderRequest { url: format!("{API}/locations"), headers: headers(credentials)?, ..Default::default() };
    let data = provider_request(PROVIDER, request, options).await?.data;
    let locations = list(json::get(&data, &["data", "locations"]), "locations")?;
    Ok(locations.iter().filter(|location| location["id"].is_string()).cloned().collect())
}

fn location_label(location: &Value) -> String {
    let parts: Vec<&str> = ["city", "stateprovince", "country"].into_iter().filter_map(|key| str(location.get(key))).collect();
    if parts.is_empty() { text(location.get("id")) } else { parts.join(", ") }
}

/// TensorDock's status words vary in case (`running`, `Running`, `StoppedDisassociated`).
fn instance_state(status: Option<&Value>) -> ProviderInstanceState {
    let value = status.and_then(Value::as_str).unwrap_or("").to_lowercase();
    if value == "running" {
        ProviderInstanceState::Running
    } else if value.starts_with("stopped") {
        ProviderInstanceState::Stopped
    } else if value == "deleted" || value == "terminated" {
        ProviderInstanceState::Gone
    } else if value.contains("error") || value.contains("fail") {
        ProviderInstanceState::Error
    } else {
        ProviderInstanceState::Pending
    }
}

fn instance_id(ref_: &ProviderInstanceRef) -> Result<&str> {
    str(ref_.get("instanceId")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no instance id")))
}

/// The two list shapes the docs show: `data.instances[]` and `data.attributes.instances[]`.
fn listed_instances(body: &Value) -> impl Iterator<Item = &Value> {
    let instances = json::get_array(body, &["data", "instances"]).or_else(|| json::get_array(body, &["data", "attributes", "instances"]));
    instances.into_iter().flatten().filter(|instance| instance["id"].is_string())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some("Developers → API tokens.".into()),
        optional: None,
    }]
});

/// TensorDock: [`tensordock_adapter`].
struct TensordockAdapter;

/// TS `tensordockAdapter`. It holds no state.
pub fn tensordock_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(TensordockAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for TensordockAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Tensordock
    }
    fn label(&self) -> &str {
        "TensorDock"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://tensordock.com"
    }
    fn credentials_url(&self) -> &str {
        "https://dashboard.tensordock.com/developers"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Linux + GPU only: TensorDock's Windows 10 image runs no first-boot script, so Orquester cannot start a Windows box unattended (Windows + GPU uses OVHcloud). Deploys need at least $1 of balance.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        // `/locations` answers 200 even without a token; `/instances` checks it.
        validate_with(PROVIDER, &options.signal, async {
            provider_request(PROVIDER, ProviderRequest { url: format!("{API}/instances"), headers: headers(credentials)?, ..Default::default() }, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        struct Entry<'a> {
            gpu: &'a Value,
            price: f64,
            regions: Vec<String>,
        }
        let locations = list_locations(credentials, options).await?;
        let mut by_gpu: IndexMap<&str, Entry> = IndexMap::new();
        let mut regions = vec![BoxRegionOffer { id: TENSORDOCK_ANY_REGION.into(), label: "Cheapest location".into(), country: None }];
        for location in &locations {
            let mut used = false;
            let id = text(location.get("id"));
            for gpu in list(location.get("gpus"), "location.gpus")? {
                let Some(v0_name) = json::get_str(gpu, &["v0Name"]).filter(|_| fits(gpu)) else { continue };
                let Some(price) = tensordock_hourly(gpu) else { continue };
                used = true;
                match by_gpu.get_mut(v0_name) {
                    None => {
                        by_gpu.insert(v0_name, Entry { gpu, price, regions: vec![id.clone()] });
                    }
                    Some(entry) => {
                        entry.regions.push(id.clone());
                        if price < entry.price {
                            (entry.gpu, entry.price) = (gpu, price);
                        }
                    }
                }
            }
            if used {
                regions.push(BoxRegionOffer { label: location_label(location), id, country: text_or_null(location.get("country")) });
            }
        }
        let mut sizes: Vec<BoxSizeOffer> = by_gpu
            .into_iter()
            .map(|(v0_name, Entry { gpu, price, regions })| {
                let info = BoxGpuInfo {
                    model: text_or_null(gpu.get("displayName")).unwrap_or_else(|| v0_name.to_owned()),
                    count: 1,
                    vram_gb: rt::re!(r"(\d+)gb$", "i").exec(v0_name).map(|vram| rt::num::number(vram.str(1))),
                };
                BoxSizeOffer {
                    id: v0_name.to_owned(),
                    label: gpu_size_label(
                        &BoxGpuInfo { vram_gb: None, ..info.clone() },
                        GpuSizeLabelExtras { vcpu: Some(TENSORDOCK_VCPU), ram_gb: Some(TENSORDOCK_RAM_GB), note: None },
                    ),
                    vcpu: TENSORDOCK_VCPU,
                    ram_gb: TENSORDOCK_RAM_GB,
                    disk_gb: Some(TENSORDOCK_STORAGE_GB),
                    gpu: Some(info),
                    hourly_usd: Some(price),
                    regions: std::iter::once(TENSORDOCK_ANY_REGION.to_owned()).chain(regions).collect(),
                }
            })
            .collect();
        sort_by_price(&mut sizes);
        let images = TENSORDOCK_IMAGES.iter().map(|(id, label)| BoxImageOffer { id: (*id).into(), label: (*label).into() }).collect();
        Ok(ProviderOffers { sizes, regions, images, price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        if request.kind != BoxKind::LinuxGpu {
            return Err(Error::new(format!("{PROVIDER}: only Linux + GPU boxes are supported")));
        }
        if request.ssh_public_key.is_empty() {
            return Err(Error::new(format!("{PROVIDER}: Ubuntu instances need an SSH public key")));
        }
        // Price (and, for `any`, place) the box from the live location rates.
        let locations = list_locations(credentials, options).await?;
        let any = request.region == TENSORDOCK_ANY_REGION;
        let mut best: Option<(String, f64)> = None;
        for location in &locations {
            let id = text(location.get("id"));
            if !any && id != request.region {
                continue;
            }
            let gpu = list(location.get("gpus"), "location.gpus")?.iter().find(|gpu| gpu["v0Name"] == request.size.as_str() && fits(gpu));
            if let Some(price) = gpu.and_then(tensordock_hourly)
                && best.as_ref().is_none_or(|(_, cheapest)| price < *cheapest)
            {
                best = Some((id, price));
            }
        }
        let Some((location_id, price)) = best else {
            let place = if any { "" } else { " in that location" };
            return Err(Error::new(format!("{PROVIDER}: {} is not available{place} right now", request.size)));
        };

        let body = json!({
            "data": {
                "type": "virtualmachine",
                "attributes": {
                    "name": request.name,
                    "type": "virtualmachine",
                    "image": request.image.as_deref().unwrap_or(TENSORDOCK_DEFAULT_IMAGE),
                    "resources": {
                        "vcpu_count": TENSORDOCK_VCPU,
                        "ram_gb": TENSORDOCK_RAM_GB,
                        "storage_gb": TENSORDOCK_STORAGE_GB,
                        "gpus": { request.size.as_str(): { "count": 1 } },
                    },
                    "location_id": location_id,
                    // TensorDock needs a dedicated IP or at least one forward; orq-agent dials out, so only the
                    // key-only SSH port is forwarded (its private key was discarded).
                    "port_forwards": [{ "internal_port": 22, "external_port": 0 }],
                    "ssh_key": request.ssh_public_key,
                    "cloud_init": tensordock_cloud_init(&request.bootstrap.posix_script),
                },
            },
        });
        // One attempt: a retried create could rent a second VM.
        let call = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/instances"),
            headers: headers(credentials)?,
            body: Some(body),
            attempts: Some(1),
            timeout_ms: Some(90_000),
            ..Default::default()
        };
        let data = provider_request(PROVIDER, call, options).await?.data;
        let Some(id) = str(json::get(&data, &["data", "id"])) else {
            return Err(Error::new(format!("{PROVIDER}: the create response carried no instance id")));
        };
        Ok(ProviderCreateResult {
            ref_: object([("instanceId", Some(json!(id))), ("locationId", Some(json!(location_id))), ("gpu", Some(json!(request.size)))]),
            hourly_usd: Some(price),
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
                url: format!("{API}/instances/{}", encode_uri_component(instance_id(ref_)?)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            // The docs show this one without the `data` wrapper; accept both.
            let instance = present(data.get("data")).unwrap_or(&data);
            let raw = present(instance.get("status")).or_else(|| json::get(instance, &["attributes", "status"]));
            Ok(ProviderInstanceStatus {
                state: instance_state(raw),
                detail: str(raw).map(str::to_owned),
                public_ip: str(instance.get("ipAddress")).map(str::to_owned),
                hourly_usd: hourly(num(instance.get("rateHourly"))),
            })
        };
        match read.await {
            Err(error) if is_not_found(&error) => Ok(gone("No longer exists in TensorDock")),
            answer => answer,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        // Deleting the VM deletes its disk; nothing else is created. 404 = already gone.
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/instances/{}", encode_uri_component(instance_id(ref_)?)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request(PROVIDER, request, options).await?;
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let request = ProviderRequest { url: format!("{API}/instances"), headers: headers(credentials)?, ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let mut managed = vec![];
        for instance in listed_instances(&data) {
            let attributes = instance.get("attributes");
            let either = |key: &str| present(attributes.and_then(|attributes| attributes.get(key))).or_else(|| instance.get(key));
            let Some(name) = either("name").and_then(Value::as_str).filter(|name| name.starts_with("orq-")) else { continue };
            managed.push(ProviderManagedInstance {
                ref_: object([("instanceId", instance.get("id").cloned())]),
                name: name.to_owned(),
                box_id: box_id_from_instance_name(name),
                created_at: None,
                state: instance_state(either("status")),
            });
        }
        Ok(managed)
    }
}
