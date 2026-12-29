//! Port of apps/daemon/src/boxes/providers/hyperstack.ts
//!
//! Hyperstack (NexGen Cloud) — GPU VMs through the Infrahub API
//! (`https://infrahub-api.nexgencloud.com/v1`, spec
//! `https://infrahub-api-doc.nexgencloud.com/api.json`). Full VMs with
//! cloud-init: the bootstrap is `BoxBootstrap.cloudInit` as `user_data`.
//!
//! Sizes are flavor names (`n3-RTX-A6000x1`); regions are Hyperstack regions
//! (`CANADA-1`). A VM needs an environment and a key pair: Orquester keeps one
//! environment per region (`orquester-<region>`, created on first use, free) and
//! imports a key pair per box (`orq-<boxId>`, the request's throwaway public key),
//! deleted with the box. The VM gets a public IP so it has a route out (no inbound
//! rules are added; `orq-agent` dials out) and a label `orquester-box=<boxId>`
//! besides the name `orq-<boxId>`. No volumes: the flavor's root disk goes with
//! the VM. Prices come from `/pricebook` (GPU entry × count + the public IP),
//! falling back to the bundled table.
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::{
    GpuSizeLabelExtras, gone, gpu_size_label, hourly, iso_time, list, no_offers, num, object, poll_until, present, require_credential, shown,
    sort_by_price, str, text_or_null, validate_with,
};
use orq_boxes_providers_1::boxes::providers::gpu_price_tables::table_hourly_usd;
use orq_boxes_providers_1::boxes::providers::http::{
    ProviderHttpError, ProviderMethod, ProviderRequest, box_id_from_instance_name, is_not_found, provider_request,
};
use rt::abort::AbortSignal;
use rt::json::{get, get_str, non_empty};
use rt::uri::encode_uri_component;
use rt::{Error, Promise, Result, str16};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Hyperstack";
const API: &str = "https://infrahub-api.nexgencloud.com/v1";
const KINDS: &[BoxKind] = &[BoxKind::LinuxGpu];
const NAME_MAX: i64 = 50;
const LABEL_PREFIX: &str = "orquester-box=";
/// How long destroy waits for a VM that is still being created before it can be deleted.
const DESTROY_WAIT_MS: i64 = 10 * 60_000;

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    Ok(IndexMap::from([("api_key".to_owned(), require_credential(credentials, "apiKey", PROVIDER)?)]))
}

/// Hyperstack limits names to 50 characters; the label carries the full box id either way.
fn hs_name(name: &str) -> String {
    str16::slice(name, 0, NAME_MAX).into_owned()
}

/// The environment boxes of a region are created in: `orquester-<region>`, as Hyperstack allows names.
pub fn hyperstack_environment_name(region: &str) -> String {
    hs_name(&format!("orquester-{}", region.to_lowercase()))
}

/// The newest Ubuntu image with a CUDA driver: highest Ubuntu release, then highest CUDA.
pub fn pick_hyperstack_image(names: &[impl AsRef<str>]) -> Option<String> {
    let release = |found: Option<rt::regex::Match<'_>>| found.map_or(0.0, |found| rt::num::number(found.str(1)) * 100.0 + rt::num::number(found.str(2)));
    let score = |name: &str| {
        (release(rt::re!(r"Ubuntu Server (\d+)\.(\d+)", "i").exec(name)), release(rt::re!(r"CUDA (\d+)\.(\d+)", "i").exec(name)))
    };
    let mut candidates: Vec<&str> =
        names.iter().map(AsRef::as_ref).filter(|name| rt::re!("ubuntu", "i").test(name) && rt::re!("cuda", "i").test(name)).collect();
    rt::sort::sort_by(&mut candidates, |a, b| {
        let ((ua, ca), (ub, cb)) = (score(a), score(b));
        ub.total_cmp(&ua).then_with(|| cb.total_cmp(&ca)).then_with(|| rt::intl::locale_compare(a, b))
    });
    candidates.first().map(|name| (*name).to_owned())
}

fn instance_state(status: Option<&Value>) -> ProviderInstanceState {
    match upper(status).as_str() {
        "ACTIVE" => ProviderInstanceState::Running,
        "SHUTOFF" | "STOPPING" | "HIBERNATING" | "HIBERNATED" => ProviderInstanceState::Stopped,
        "DELETING" | "DELETED" => ProviderInstanceState::Gone,
        "ERROR" => ProviderInstanceState::Error,
        // CREATING, BUILD, STARTING, REBOOTING, RESTORING.
        _ => ProviderInstanceState::Pending,
    }
}

/// `(status ?? "").toUpperCase()`.
fn upper(status: Option<&Value>) -> String {
    text_or_null(status).unwrap_or_default().to_uppercase()
}

fn vm_id(ref_: &ProviderInstanceRef) -> Result<f64> {
    num(ref_.get("vmId")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no VM id")))
}

fn box_id_of(instance: &Value) -> Option<String> {
    let labels = instance.get("labels").and_then(Value::as_array);
    match labels.and_then(|labels| labels.iter().filter_map(Value::as_str).find_map(|label| label.strip_prefix(LABEL_PREFIX))) {
        Some(box_id) => Some(box_id.to_owned()),
        None => box_id_from_instance_name(get_str(instance, &["name"]).unwrap_or("")),
    }
}

/// A GET of `path` running on its own, for a `Promise.all`.
fn reading(credentials: &ProviderCredentials, path: String, options: &ProviderCallOptions) -> Promise<Result<Value>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move {
        let request = ProviderRequest { url: format!("{API}{path}"), headers: headers(&credentials)?, ..Default::default() };
        Ok(provider_request(PROVIDER, request, &options).await?.data)
    })
}

/// `GET /pricebook` → [`prices_of`].
fn pricebook(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Promise<Result<Value>> {
    reading(credentials, "/pricebook".into(), options)
}

/// Pricebook entry name → its USD per hour.
fn prices_of(pricebook: &Value) -> IndexMap<String, f64> {
    let entries = pricebook.as_array().map_or(&[][..], Vec::as_slice);
    entries.iter().filter_map(|entry| Some((get_str(entry, &["name"])?.to_owned(), num(entry.get("value"))?))).collect()
}

/// Live price of a flavor (GPU × count + public IP), else the bundled table; the source says which.
fn flavor_price(flavor: &Value, prices: &IndexMap<String, f64>) -> (Option<f64>, BoxPriceSource) {
    let gpu = text_or_null(flavor.get("gpu")).unwrap_or_default();
    let count = num(flavor.get("gpu_count")).unwrap_or(0.0);
    if let Some(per_gpu) = prices.get(&gpu).filter(|per_gpu| **per_gpu > 0.0) {
        return (hourly(Some(per_gpu * count + prices.get("PublicIP").copied().unwrap_or(0.0))), BoxPriceSource::Live);
    }
    (table_hourly_usd(BoxProviderId::Hyperstack, &gpu, count as i64), BoxPriceSource::Table)
}

/// The flavors of every group of a `/core/flavors` answer.
fn flavors_of(data: &Value) -> Result<Vec<&Value>> {
    let mut flavors = vec![];
    for group in list(data.get("data"), "data")? {
        flavors.extend(list(group.get("flavors"), "flavors")?);
    }
    Ok(flavors)
}

async fn get_vm(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let request = ProviderRequest {
        url: format!("{API}/core/virtual-machines/{}", rt::num::to_string(id)),
        headers: headers(credentials)?,
        ..Default::default()
    };
    match provider_request(PROVIDER, request, options).await {
        Ok(response) => Ok(present(response.data.get("instance")).cloned()),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn ensure_environment(credentials: &ProviderCredentials, region: &str, options: &ProviderCallOptions) -> Result<String> {
    let name = hyperstack_environment_name(region);
    // 409 `already_exist`: made by an earlier box.
    let request = ProviderRequest {
        method: Some(ProviderMethod::Post),
        url: format!("{API}/core/environments"),
        headers: headers(credentials)?,
        body: Some(json!({ "name": name, "region": region })),
        ok_statuses: vec![409],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(name)
}

async fn keypair_id_by_name(credentials: &ProviderCredentials, name: &str, options: &ProviderCallOptions) -> Result<Option<f64>> {
    let request = ProviderRequest {
        url: format!("{API}/core/keypairs?search={}", encode_uri_component(name)),
        headers: headers(credentials)?,
        ..Default::default()
    };
    let data = provider_request(PROVIDER, request, options).await?.data;
    Ok(list(data.get("keypairs"), "keypairs")?.iter().find(|keypair| keypair["name"] == name).and_then(|keypair| num(keypair.get("id"))))
}

async fn delete_keypair(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}/core/keypair/{}", rt::num::to_string(id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(())
}

async fn delete_vm(credentials: &ProviderCredentials, id: f64, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}/core/virtual-machines/{}", rt::num::to_string(id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "apiKey".into(),
            label: "API key".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "Console → API Keys → Generate."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`hyperstack_adapter`].
struct HyperstackAdapter;

/// TS `hyperstackAdapter`. It holds no state.
pub fn hyperstack_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(HyperstackAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for HyperstackAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Hyperstack
    }
    fn label(&self) -> &str {
        "Hyperstack"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.hyperstack.cloud"
    }
    fn credentials_url(&self) -> &str {
        "https://console.hyperstack.cloud/api-keys"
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
        validate_with(PROVIDER, &options.signal, async {
            let request = ProviderRequest { url: format!("{API}/core/environments"), headers: headers(credentials)?, ..Default::default() };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        let (flavor_data, region_data, prices) = try_join!(
            reading(credentials, "/core/flavors".into(), options),
            reading(credentials, "/core/regions".into(), options),
            pricebook(credentials, options)
        )?;
        let prices = prices_of(&prices);
        let mut by_name: IndexMap<String, BoxSizeOffer> = IndexMap::new();
        let mut from_table = false;
        for flavor in flavors_of(&flavor_data)? {
            let count = num(flavor.get("gpu_count")).unwrap_or(0.0);
            let (Some(model), Some(region)) = (str(flavor.get("gpu")), str(flavor.get("region_name"))) else { continue };
            if count < 1.0 || flavor["stock_available"] != true {
                continue;
            }
            let name = shown(flavor.get("name"));
            if let Some(existing) = by_name.get_mut(&name) {
                existing.regions.push(region.to_owned());
                continue;
            }
            let (usd, source) = flavor_price(flavor, &prices);
            if usd.is_some() && source == BoxPriceSource::Table {
                from_table = true;
            }
            let gpu = BoxGpuInfo { model: model.to_owned(), count: count as i64, vram_gb: None };
            let vcpu = num(flavor.get("cpu")).unwrap_or(0.0);
            let ram_gb = num(flavor.get("ram")).unwrap_or(0.0);
            let disk_gb = num(flavor.get("disk")).unwrap_or(0.0) + num(flavor.get("ephemeral")).unwrap_or(0.0);
            let size = BoxSizeOffer {
                id: name.clone(),
                label: gpu_size_label(&gpu, GpuSizeLabelExtras { vcpu: Some(vcpu), ram_gb: Some(ram_gb), note: None }),
                vcpu,
                ram_gb,
                disk_gb: Some(disk_gb).filter(|disk_gb| *disk_gb != 0.0),
                gpu: Some(gpu),
                hourly_usd: usd,
                regions: vec![region.to_owned()],
            };
            by_name.insert(name, size);
        }
        let mut sizes: Vec<BoxSizeOffer> = by_name.into_values().collect();
        sort_by_price(&mut sizes);
        let used: HashSet<&str> = sizes.iter().flat_map(|size| size.regions.iter().map(String::as_str)).collect();
        let regions = list(region_data.get("regions"), "regions")?
            .iter()
            .filter_map(|region| Some((get_str(region, &["name"]).filter(|name| used.contains(name))?, region)))
            .map(|(name, region)| BoxRegionOffer { id: name.to_owned(), label: name.to_owned(), country: text_or_null(region.get("country")) })
            .collect();
        let price_source = if from_table { BoxPriceSource::Table } else { BoxPriceSource::Live };
        Ok(ProviderOffers { sizes, regions, images: vec![], price_source })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let box_id = request.tags.get("orquester-box").unwrap_or(&request.box_id);
        let region = encode_uri_component(&request.region);
        let (flavor_data, prices, image_data) = try_join!(
            reading(credentials, format!("/core/flavors?region={region}"), options),
            pricebook(credentials, options),
            match non_empty(request.image.as_deref()) {
                Some(_) => Promise::resolved(Ok(Value::Null)),
                None => reading(credentials, format!("/core/images?region={region}"), options),
            }
        )?;
        let prices = prices_of(&prices);
        let flavors = flavors_of(&flavor_data)?;
        let Some(flavor) = flavors.into_iter().find(|candidate| candidate["name"] == request.size.as_str()) else {
            return Err(Error::new(format!("{PROVIDER}: flavor {} is not offered in {}", request.size, request.region)));
        };
        let mut image_names = vec![];
        for group in list(image_data.get("images"), "images")? {
            image_names.extend(list(group.get("images"), "images")?.iter().map(|image| text_or_null(image.get("name")).unwrap_or_default()));
        }
        let image = request.image.clone().or_else(|| pick_hyperstack_image(&image_names)).filter(|image| !image.is_empty());
        let Some(image) = image else { return Err(Error::new(format!("{PROVIDER}: no Ubuntu CUDA image in {}", request.region))) };

        let environment = ensure_environment(credentials, &request.region, options).await?;
        options.signal.throw_if_aborted()?;
        let key_request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/core/keypairs"),
            headers: headers(credentials)?,
            body: Some(json!({ "name": hs_name(&request.name), "environment_name": environment, "public_key": request.ssh_public_key })),
            ok_statuses: vec![409],
            attempts: Some(1),
            ..Default::default()
        };
        let key = provider_request(PROVIDER, key_request, options).await?;
        let key_name = match str(get(&key.data, &["keypair", "name"])) {
            Some(name) if key.status != 409 => name.to_owned(),
            _ => hs_name(&request.name),
        };
        // 409: an earlier attempt for this box imported it already (nobody uses its private half); reuse it.
        let keypair_id = if key.status == 409 {
            keypair_id_by_name(credentials, &key_name, options).await?
        } else {
            num(get(&key.data, &["keypair", "id"]))
        };

        // One attempt: a retried create could start a second VM.
        let vm_request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/core/virtual-machines"),
            headers: headers(credentials)?,
            body: Some(json!({
                "name": hs_name(&request.name),
                "environment_name": environment,
                "image_name": image,
                "flavor_name": request.size,
                "key_name": key_name,
                "count": 1,
                "assign_floating_ip": true,
                "create_bootable_volume": false,
                "user_data": request.bootstrap.cloud_init,
                "labels": [format!("{LABEL_PREFIX}{box_id}")],
            })),
            attempts: Some(1),
            timeout_ms: Some(90_000),
            ..Default::default()
        };
        let created = match provider_request(PROVIDER, vm_request, options).await {
            Ok(response) => get(&response.data, &["instances", "0", "id"])
                .filter(|id| num(*id).is_some())
                .cloned()
                .ok_or_else(|| Error::new(format!("{PROVIDER}: the create response carried no VM id"))),
            Err(error) => Err(error),
        };
        let id = match created {
            Ok(id) => id,
            Err(error) => {
                // Drop the key pair here: without a VM nothing else finds it. A create cut off by the daemon's stop may have made one,
                // which the next daemon takes over with its key pair.
                if let Some(id) = keypair_id
                    && !options.signal.aborted()
                {
                    let _ = delete_keypair(credentials, id, &ProviderCallOptions { signal: AbortSignal::timeout(30_000) }).await;
                }
                return Err(error);
            }
        };
        Ok(ProviderCreateResult {
            ref_: object([
                ("vmId", Some(id)),
                ("region", Some(json!(request.region))),
                ("environment", Some(json!(environment))),
                ("keypairId", Some(keypair_id.map_or(Value::Null, rt::json::number))),
                ("keyName", Some(json!(key_name))),
            ]),
            hourly_usd: flavor_price(flavor, &prices).0,
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let Some(vm) = get_vm(credentials, vm_id(ref_)?, options).await? else {
            return Ok(gone("No longer exists in Hyperstack"));
        };
        Ok(ProviderInstanceStatus {
            state: instance_state(vm.get("status")),
            detail: str(vm.get("status")).map(str::to_owned),
            public_ip: str(vm.get("floating_ip")).map(str::to_owned),
            hourly_usd: None,
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let id = vm_id(ref_)?;
        if let Err(error) = delete_vm(credentials, id, options).await {
            // A VM still being created cannot be deleted yet (400): wait until it leaves CREATING/BUILD.
            if error.downcast_ref::<ProviderHttpError>().is_none_or(|error| error.status != 400) {
                return Err(error);
            }
            let settled = poll_until(
                async || {
                    let Some(vm) = get_vm(credentials, id, options).await? else { return Ok(Some("gone".to_owned())) };
                    let status = upper(vm.get("status"));
                    Ok(if status == "CREATING" || status == "BUILD" { None } else { Some(status) })
                },
                &options.signal,
                DESTROY_WAIT_MS,
            );
            match settled.await?.as_deref() {
                None => return Err(error),
                Some("gone") => {}
                Some(_) => delete_vm(credentials, id, options).await?,
            }
        }
        let mut keypair_id = num(ref_.get("keypairId"));
        // Refs from list_managed know the key pair only by name.
        if keypair_id.is_none()
            && let Some(key_name) = str(ref_.get("keyName")).filter(|name| name.starts_with("orq-"))
        {
            keypair_id = keypair_id_by_name(credentials, key_name, options).await?;
        }
        if let Some(id) = keypair_id {
            delete_keypair(credentials, id, options).await?;
        }
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        const PAGE_SIZE: usize = 100;
        let mut managed = vec![];
        let mut page: usize = 1;
        loop {
            options.signal.throw_if_aborted()?;
            let request = ProviderRequest {
                url: format!("{API}/core/virtual-machines?page={page}&pageSize={PAGE_SIZE}"),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            let instances = list(data.get("instances"), "instances")?;
            for vm in instances {
                let box_id = box_id_of(vm);
                let name = text_or_null(vm.get("name")).unwrap_or_default();
                if box_id.as_deref().is_none_or(str::is_empty) && !name.starts_with("orq-") {
                    continue;
                }
                let or_null = |path: &[&str]| Some(get(vm, path).cloned().unwrap_or(Value::Null));
                managed.push(ProviderManagedInstance {
                    ref_: object([
                        ("vmId", vm.get("id").cloned()),
                        ("region", or_null(&["environment", "region"])),
                        ("environment", or_null(&["environment", "name"])),
                        ("keyName", or_null(&["keypair", "name"])),
                    ]),
                    name,
                    box_id,
                    created_at: iso_time(vm.get("created_at"))?,
                    state: instance_state(vm.get("status")),
                });
            }
            let total = num(data.get("count"));
            if instances.len() < PAGE_SIZE || total.is_some_and(|total| (page * PAGE_SIZE) as f64 >= total) {
                break;
            }
            page += 1;
        }
        Ok(managed)
    }
}

#[cfg(test)]
#[path = "hyperstack_test.rs"]
mod hyperstack_test;
