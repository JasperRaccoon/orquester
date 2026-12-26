//! Port of apps/daemon/src/boxes/providers/thunder.ts
//!
//! Thunder Compute — GPU instances through `https://api.thundercompute.com:8443`
//! (spec `/openapi.json`; the `tnr` CLI uses the same calls).
//!
//! Thunder cannot host boxes yet, so `kinds` is empty: its create call takes
//! only CPU/GPU/disk, a template and a public key — no startup script, user
//! data, cloud-init, env or name — and templates' startup commands are
//! Thunder-defined. The only way to run anything on a new instance is SSH,
//! which Orquester does not use to reach a box (and without a name or tag the
//! instance would carry no Orquester marker either). The rest of the adapter is
//! complete so the provider can be connected, priced and cleaned up: `offers()`
//! reads the public pricing, specs and stock endpoints, and `status`, `destroy`
//! and `list_managed` work on instances (the reconciler finds any `orq-` named
//! one). Sizes are spec keys (`a100xl_x1`): the smallest vCPU option, the
//! included 100 GB disk per GPU.
use super::gpu_common::{
    GpuSizeLabelExtras, bearer, checked_iso_time, entries, gone, gpu_size_label, hourly, list, no_offers, num, object, provider_request_worded, sort_by_price, str,
    text_or_null, validate_with,
};
use super::http::{ProviderMethod, ProviderRequest, box_id_from_instance_name};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::uri::encode_uri_component;
use rt::{Error, Result, json};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Thunder Compute";
const API: &str = "https://api.thundercompute.com:8443";
pub const THUNDER_REGION: &str = "us";
pub const THUNDER_UNSUPPORTED: &str = "Thunder Compute instances cannot run a startup script (no user data, cloud-init or start command), so Orquester cannot start orq-agent in them without SSH";
static ACCOUNT_NOTE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Not available for boxes yet: {THUNDER_UNSUPPORTED}. Single-GPU instances also use a virtualized GPU without CUDA managed memory (UVM), MPS, GPU profilers or FFmpeg GPU acceleration."
    )
});

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    bearer(credentials, PROVIDER)
}

fn instance_state(instance: &Value) -> ProviderInstanceState {
    match json::get_str(instance, &["status"]).unwrap_or("").to_uppercase().as_str() {
        "RUNNING" => ProviderInstanceState::Running,
        "STOPPED" | "STOPPING" => ProviderInstanceState::Stopped,
        "DELETING" | "DELETED" => ProviderInstanceState::Gone,
        "ERROR" | "FAILED" => ProviderInstanceState::Error,
        // PROVISIONING, QUEUED, STARTING, PENDING, UNKNOWN, MODIFYING, SNAPPING, RESTORING, MIGRATING, STAGING.
        _ => ProviderInstanceState::Pending,
    }
}

/// `GET /instances/list` is a map keyed by the instance index (the id the other instance calls take).
async fn list_instances(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<(String, Value)>> {
    let request = ProviderRequest { url: format!("{API}/v1/instances/list"), headers: headers(credentials)?, ..Default::default() };
    let data = provider_request_worded(PROVIDER, request, options).await?.data;
    let instances = entries(&data).into_iter().filter(|(_, instance)| instance.is_object() || instance.is_array());
    Ok(instances.map(|(index, instance)| (index, instance.clone())).collect())
}

fn instance_uuid(ref_: &ProviderInstanceRef) -> Result<&str> {
    str(ref_.get("uuid")).ok_or_else(|| Error::new(format!("{PROVIDER}: the box record has no instance uuid")))
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some("Console → Settings → Tokens.".into()),
        optional: None,
    }]
});

/// Thunder Compute: [`thunder_adapter`].
struct ThunderAdapter;

/// TS `thunderAdapter`. It holds no state.
pub fn thunder_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ThunderAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ThunderAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Thunder
    }
    fn label(&self) -> &str {
        "Thunder Compute"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[]
    }
    fn website(&self) -> &str {
        "https://www.thundercompute.com"
    }
    fn credentials_url(&self) -> &str {
        "https://console.thundercompute.com/settings/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(&ACCOUNT_NOTE)
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(PROVIDER, &options.signal, list_instances(credentials, options)).await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        if kind != BoxKind::LinuxGpu {
            return Ok(no_offers());
        }
        // Public endpoints: no credentials needed.
        let read = |path: &str| {
            let (url, options) = (format!("{API}{path}"), options.clone());
            async move { Ok(provider_request_worded(PROVIDER, ProviderRequest { url, ..Default::default() }, &options).await?.data) }
        };
        let answers = rt::promise::all([read("/v2/pricing"), read("/v2/specs"), read("/v2/status")]).await?;
        let [pricing, specs, stock] = <[_; 3]>::try_from(answers).unwrap_or_default();
        let mut sizes = vec![];
        for (key, spec) in entries(specs.get("specs")) {
            if json::get_str(&stock, &["specs", &key]) != Some("available") {
                continue;
            }
            let price = hourly(num(json::get(&pricing, &["pricing", &key])));
            let vcpu = list(spec.get("vcpuOptions"), "spec.vcpuOptions")?.iter().filter_map(Value::as_f64).fold(f64::INFINITY, f64::min);
            let Some(price) = price.filter(|_| vcpu.is_finite()) else { continue };
            let ram_gb = (vcpu * num(spec.get("ramPerVCPUGiB")).unwrap_or(0.0)).min(num(spec.get("ramCapGiB")).unwrap_or(f64::INFINITY));
            let gpu = BoxGpuInfo {
                model: text_or_null(spec.get("displayName")).unwrap_or_else(|| key.clone()),
                count: num(spec.get("gpuCount")).unwrap_or(1.0) as i64,
                vram_gb: num(spec.get("vramGB")),
            };
            sizes.push(BoxSizeOffer {
                label: gpu_size_label(
                    &BoxGpuInfo { vram_gb: None, ..gpu.clone() },
                    GpuSizeLabelExtras { vcpu: Some(vcpu), ram_gb: Some(ram_gb), note: None },
                ),
                id: key,
                vcpu,
                ram_gb,
                disk_gb: num(json::get(spec, &["storageGB", "min"])),
                gpu: Some(gpu),
                hourly_usd: Some(price),
                regions: vec![THUNDER_REGION.into()],
            });
        }
        sort_by_price(&mut sizes);
        let regions = vec![BoxRegionOffer { id: THUNDER_REGION.into(), label: "United States".into(), country: Some("US".into()) }];
        Ok(ProviderOffers { sizes, regions, images: vec![], price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        Err(Error::new(format!("{PROVIDER}: {THUNDER_UNSUPPORTED}")))
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let uuid = instance_uuid(ref_)?;
        let instances = list_instances(credentials, options).await?;
        let Some((_, found)) = instances.iter().find(|(_, instance)| instance["uuid"] == uuid) else {
            return Ok(gone("No longer exists in Thunder Compute"));
        };
        Ok(ProviderInstanceStatus {
            state: instance_state(found),
            detail: str(found.get("status")).map(str::to_owned),
            public_ip: str(found.get("ip")).map(str::to_owned),
            hourly_usd: None,
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let uuid = instance_uuid(ref_)?;
        // The delete call takes the instance's current index; an instance no longer listed is gone.
        let instances = list_instances(credentials, options).await?;
        let listed = instances.iter().find(|(_, instance)| instance["uuid"] == uuid);
        let Some((index, _)) = listed.filter(|(_, instance)| instance_state(instance) != ProviderInstanceState::Gone) else { return Ok(()) };
        let request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/v1/instances/{}/delete", encode_uri_component(index)),
            headers: headers(credentials)?,
            body: Some(json!({})),
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request_worded(PROVIDER, request, options).await?;
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let instances = list_instances(credentials, options).await?;
        let mut managed = vec![];
        for (index, instance) in &instances {
            let Some(name) = json::get_str(instance, &["name"]).filter(|name| name.starts_with("orq-")) else { continue };
            let Some(uuid) = json::get_str(instance, &["uuid"]) else { continue };
            managed.push(ProviderManagedInstance {
                ref_: object([("uuid", Some(json!(uuid))), ("index", Some(json!(index)))]),
                name: name.to_owned(),
                box_id: box_id_from_instance_name(name),
                created_at: checked_iso_time(instance.get("createdAt"))?,
                state: instance_state(instance),
            });
        }
        Ok(managed)
    }
}
