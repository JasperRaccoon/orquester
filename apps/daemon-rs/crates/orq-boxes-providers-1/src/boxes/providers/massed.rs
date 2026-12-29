//! Port of apps/daemon/src/boxes/providers/massed.ts
//!
//! Massed Compute — GPU VMs through `https://vm.massedcompute.com/api/v1` (spec
//! `vm-docs.massedcompute.com/api/v1`; not `api.massedcompute.com`).
//!
//! Sizes are inventory product names (`gpu_1x_l40`), regions are region names
//! (`us-central-3`) or `any`, images are Massed `vm_image_id`s. Launch takes SSH
//! keys by registered name, so each box imports its throwaway public key as
//! `orq-<boxId>` and deletes it on destroy. The bootstrap runs from the launch
//! `command` ("the command you want to run on startup") as one detached line
//! (`detached_start_command`). There are no tags: the marker is the instance name
//! `orq-<boxId>`. Prices are the inventory's `price_cents_per_hour`.
use super::gpu_common::{
    GpuSizeLabelExtras, bearer, detached_start_command, entries, gone, gpu_size_label, hourly, iso_time, list, no_offers, num, object, present, shown,
    sort_by_price, str, text_or_null, validate_with,
};
use super::http::{ProviderHttpError, ProviderMethod, ProviderRequest, box_id_from_instance_name, is_not_found, provider_request};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxGpuInfo, BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer,
};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::abort::AbortSignal;
use rt::intl::locale_compare;
use rt::uri::encode_uri_component;
use rt::{Error, Result, json, str16};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Massed Compute";
const API: &str = "https://vm.massedcompute.com/api/v1";
pub const MASSED_ANY_REGION: &str = "any";

/// What [`massed_gpu`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MassedGpu {
    pub model: String,
    pub count: i64,
}

/// `gpu_2x_h100_sxm5` / "2x H100 SXM5" → model and count.
pub fn massed_gpu(name: &str, description: Option<&str>) -> Option<MassedGpu> {
    let from_name = rt::re!(r"^gpu_(\d+)x_(.+)$").exec(name)?;
    let from_description = rt::re!(r"^(\d+)x\s+(.+)$").exec(description.unwrap_or(""));
    Some(MassedGpu {
        count: rt::num::number(from_name.str(1)) as i64,
        model: match from_description {
            Some(found) => str16::trim(found.str(2)).to_owned(),
            None => from_name.str(2).replace('_', " ").to_uppercase(),
        },
    })
}

/// The newest Ubuntu image: highest version in the name, else the first image. `images`: the API's (`vm_image_id`, `vm_image_name`,
/// `vm_image_description`), as sent.
pub fn pick_massed_image(images: &[Value]) -> Option<f64> {
    let version = |image: &Value| {
        let word = |key: &str| text_or_null(image.get(key)).unwrap_or_default();
        let words = format!("{} {}", word("vm_image_name"), word("vm_image_description"));
        let found = rt::re!(r"Ubuntu\s*(\d+)\.(\d+)", "i").exec(&words);
        found.map_or(-1.0, |found| rt::num::number(found.str(1)) * 100.0 + rt::num::number(found.str(2)))
    };
    let mut sorted: Vec<&Value> = images.iter().filter(|image| num(image.get("vm_image_id")).is_some()).collect();
    rt::sort::sort_by_num(&mut sorted, |a, b| version(b) - version(a));
    num(sorted.first()?.get("vm_image_id"))
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    bearer(credentials, PROVIDER)
}

/// Massed documents `rented`, `booting`, `terminated`; the dashboard shows Running/Initializing/Stopped.
fn instance_state(instance: &Value) -> ProviderInstanceState {
    let status = json::get_str(instance, &["status"]).unwrap_or("").to_lowercase();
    let booted = instance["os_booted"] == true || json::get_num(instance, &["os_booted"]) == Some(1.0);
    if status == "terminated" || status == "deleted" {
        ProviderInstanceState::Gone
    } else if status == "stopped" {
        ProviderInstanceState::Stopped
    } else if status.contains("error") || status.contains("fail") {
        ProviderInstanceState::Error
    } else if (status == "rented" || status == "running") && booted {
        ProviderInstanceState::Running
    } else {
        ProviderInstanceState::Pending
    }
}

fn instance_uuid(ref_: &ProviderInstanceRef) -> Result<&str> {
    str(ref_.get("uuid")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no instance id")))
}

async fn inventory(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Value> {
    let request = ProviderRequest { url: format!("{API}/gpu-inventory"), headers: headers(credentials)?, ..Default::default() };
    let data = provider_request(PROVIDER, request, options).await?.data;
    Ok(data["gpu_inventory"].clone())
}

async fn images(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let request = ProviderRequest { url: format!("{API}/images"), headers: headers(credentials)?, ..Default::default() };
    let data = provider_request(PROVIDER, request, options).await?.data;
    Ok(list(data.get("images"), "images")?.to_vec())
}

/// The inventory and, side by side, the images (when `with_images`).
async fn products_and_images(credentials: &ProviderCredentials, with_images: bool, options: &ProviderCallOptions) -> Result<(Value, Vec<Value>)> {
    let products = {
        let (credentials, options) = (credentials.clone(), options.clone());
        rt::spawn(async move { inventory(&credentials, &options).await })
    };
    let image_list = {
        let (credentials, options) = (credentials.clone(), options.clone());
        rt::spawn(async move { if with_images { images(&credentials, &options).await } else { Ok(vec![]) } })
    };
    futures::try_join!(products, image_list)
}

async fn get_instance(credentials: &ProviderCredentials, uuid: &str, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let request =
        ProviderRequest { url: format!("{API}/instance/{}", encode_uri_component(uuid)), headers: headers(credentials)?, ..Default::default() };
    match provider_request(PROVIDER, request, options).await {
        Ok(response) => Ok(present(response.data.get("runningInstance")).cloned()),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn delete_ssh_key(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}/ssh-keys/{}", rt::num::to_string(id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some("Settings → API → create a token with Full access (launch and terminate).".into()),
        optional: None,
    }]
});

/// Massed Compute: [`massed_adapter`].
struct MassedAdapter;

/// TS `massedAdapter`. It holds no state.
pub fn massed_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(MassedAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for MassedAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Massed
    }
    fn label(&self) -> &str {
        "Massed Compute"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://massedcompute.com"
    }
    fn credentials_url(&self) -> &str {
        "https://vm.massedcompute.com/settings/api"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Launching needs a billing method with auto-recharge set up in the Massed Compute dashboard; the recharge amount also caps how many instances can run.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(PROVIDER, &options.signal, async {
            let request = ProviderRequest {
                method: Some(ProviderMethod::Post),
                url: format!("{API}/account/token/validation"),
                headers: headers(credentials)?,
                ..Default::default()
            };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        let (products, image_list) = products_and_images(credentials, true, options).await?;
        let mut sizes = vec![];
        let mut regions: IndexMap<String, BoxRegionOffer> = IndexMap::new();
        for (key, product) in entries(&products) {
            let type_ = &product["instance_type"];
            let name = text_or_null(type_.get("name")).unwrap_or(key);
            let gpu = massed_gpu(&name, json::get_str(type_, &["description"]));
            let available = list(product.get("regions_with_capacity_available"), "regions_with_capacity_available")?;
            let where_: Vec<(&str, &Value)> = available.iter().filter_map(|region| Some((json::get_str(region, &["name"])?, region))).collect();
            let price = hourly(Some(num(type_.get("price_cents_per_hour")).unwrap_or(0.0) / 100.0));
            let (Some(gpu), Some(price)) = (gpu, price) else { continue };
            if num(product.get("capacity_available")).unwrap_or(0.0) < 1.0 || where_.is_empty() {
                continue;
            }
            for (region, value) in &where_ {
                let label = match value.get("description").filter(|description| json::truthy(description)) {
                    Some(description) => format!("{} ({region})", json::string(description)),
                    None => (*region).to_owned(),
                };
                regions.insert((*region).to_owned(), BoxRegionOffer { id: (*region).to_owned(), label, country: None });
            }
            let info = BoxGpuInfo { model: gpu.model, count: gpu.count, vram_gb: None };
            let specs = &type_["specs"];
            let vcpu = num(specs.get("vcpu_count")).unwrap_or(0.0);
            let ram_gb = num(specs.get("memory_gib")).unwrap_or(0.0);
            sizes.push(BoxSizeOffer {
                id: name,
                label: gpu_size_label(&info, GpuSizeLabelExtras { vcpu: Some(vcpu), ram_gb: Some(ram_gb), note: None }),
                vcpu,
                ram_gb,
                disk_gb: num(specs.get("storage_gb")),
                gpu: Some(info),
                hourly_usd: Some(price),
                regions: std::iter::once(MASSED_ANY_REGION).chain(where_.iter().map(|(region, _)| *region)).map(str::to_owned).collect(),
            });
        }
        sort_by_price(&mut sizes);
        let image_offers = image_list.iter().filter(|image| num(image.get("vm_image_id")).is_some()).map(|image| {
            let id = shown(image.get("vm_image_id"));
            BoxImageOffer { label: text_or_null(image.get("vm_image_name")).unwrap_or_else(|| format!("Image {id}")), id }
        });
        let mut found: Vec<BoxRegionOffer> = regions.into_values().collect();
        rt::sort::sort_by(&mut found, |a, b| locale_compare(&a.id, &b.id));
        let mut regions = vec![BoxRegionOffer { id: MASSED_ANY_REGION.into(), label: "Any region".into(), country: None }];
        regions.extend(found);
        Ok(ProviderOffers { sizes, regions, images: image_offers.collect(), price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let image = json::non_empty(request.image.as_deref());
        let (products, image_list) = products_and_images(credentials, image.is_none(), options).await?;
        let products = entries(&products);
        let named = |key: &str, candidate: &Value| match present(json::get(candidate, &["instance_type", "name"])) {
            Some(name) => *name == request.size.as_str(),
            None => key == request.size,
        };
        let Some((_, product)) = products.iter().find(|(key, candidate)| named(key, candidate)) else {
            return Err(Error::new(format!("{PROVIDER}: unknown product {}", request.size)));
        };
        let image_id = match image {
            Some(image) => num(&Value::from(image)),
            None => pick_massed_image(&image_list),
        };
        let Some(image_id) = image_id else { return Err(Error::new(format!("{PROVIDER}: no VM image to launch"))) };

        let key_request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/ssh-keys"),
            headers: headers(credentials)?,
            body: Some(json!({ "name": request.name, "publicKey": request.ssh_public_key })),
            attempts: Some(1),
            ..Default::default()
        };
        let key_data = provider_request(PROVIDER, key_request, options).await?.data;
        let ssh_key_id = num(json::get(&key_data, &["sshKey", "id"]));
        let key_name = str(json::get(&key_data, &["sshKey", "name"])).unwrap_or(&request.name);

        // One attempt: launch has no idempotency key.
        let region = if request.region.is_empty() { MASSED_ANY_REGION } else { &request.region };
        let launch = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/instance/launch"),
            headers: headers(credentials)?,
            body: Some(json!({
                "imageId": json::number(image_id),
                "productName": request.size,
                "regionName": region,
                "instanceName": request.name,
                "command": detached_start_command(&request.bootstrap.posix_script),
                "sshKeys": [key_name],
            })),
            attempts: Some(1),
            timeout_ms: Some(90_000),
            ..Default::default()
        };
        let launched = match provider_request(PROVIDER, launch, options).await {
            Ok(response) => str(response.data.get("response"))
                .map(str::to_owned)
                .ok_or_else(|| Error::new(format!("{PROVIDER}: the launch response carried no instance id"))),
            Err(error) => Err(error),
        };
        let uuid = match launched {
            Ok(uuid) => uuid,
            Err(error) => {
                // Drop the key here: without an instance nothing else finds it. A launch cut off by the daemon's stop may have started
                // one, which the next daemon takes over with its key.
                if let Some(id) = ssh_key_id
                    && !options.signal.aborted()
                {
                    let _ = delete_ssh_key(credentials, id, &ProviderCallOptions { signal: AbortSignal::timeout(30_000) }).await;
                }
                return Err(error);
            }
        };
        Ok(ProviderCreateResult {
            ref_: object([
                ("uuid", Some(json!(uuid))),
                ("sshKeyId", Some(ssh_key_id.map_or(Value::Null, json::number))),
                ("product", Some(json!(request.size))),
            ]),
            hourly_usd: hourly(Some(num(json::get(product, &["instance_type", "price_cents_per_hour"])).unwrap_or(0.0) / 100.0)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let Some(instance) = get_instance(credentials, instance_uuid(ref_)?, options).await? else {
            return Ok(gone("No longer exists in Massed Compute"));
        };
        Ok(ProviderInstanceStatus {
            state: instance_state(&instance),
            detail: str(instance.get("status")).map(str::to_owned),
            public_ip: str(instance.get("ip")).map(str::to_owned),
            hourly_usd: hourly(num(json::get(&instance, &["product", "price_hr"]))),
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let uuid = instance_uuid(ref_)?;
        let request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/instance/terminate"),
            headers: headers(credentials)?,
            body: Some(json!({ "instanceUuids": [uuid] })),
            ok_statuses: vec![404],
            ..Default::default()
        };
        if let Err(error) = provider_request(PROVIDER, request, options).await {
            // Terminating an instance that is already gone is refused; that is the outcome destroy wants.
            if error.downcast_ref::<ProviderHttpError>().is_none_or(|error| error.status >= 500) {
                return Err(error);
            }
            let instance = get_instance(credentials, uuid, options).await?;
            if instance.is_some_and(|instance| instance_state(&instance) != ProviderInstanceState::Gone) {
                return Err(error);
            }
        }
        let mut ssh_key_id = num(ref_.get("sshKeyId"));
        let key_name = str(ref_.get("keyName")).filter(|name| name.starts_with("orq-"));
        if ssh_key_id.is_none()
            && let Some(key_name) = key_name
        {
            // Refs from list_managed know the key only by its name (= the instance name).
            let request = ProviderRequest { url: format!("{API}/ssh-keys"), headers: headers(credentials)?, ..Default::default() };
            let data = provider_request(PROVIDER, request, options).await?.data;
            ssh_key_id = list(data.get("sshKeys"), "sshKeys")?.iter().find(|key| key["name"] == key_name).and_then(|key| num(key.get("id")));
        }
        if let Some(id) = ssh_key_id {
            delete_ssh_key(credentials, id, options).await?;
        }
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let request = ProviderRequest { url: format!("{API}/instance"), headers: headers(credentials)?, ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let mut managed = vec![];
        for instance in list(data.get("runningInstances"), "runningInstances")? {
            let Some(name) = json::get_str(instance, &["name"]).filter(|name| name.starts_with("orq-")) else { continue };
            managed.push(ProviderManagedInstance {
                ref_: object([
                    ("uuid", instance.get("uuid").cloned()),
                    ("product", Some(instance["product"]["name"].clone())),
                    ("keyName", Some(json!(name))),
                ]),
                name: name.to_owned(),
                box_id: box_id_from_instance_name(name),
                created_at: iso_time(instance.get("created"))?,
                state: instance_state(instance),
            });
        }
        Ok(managed)
    }
}
