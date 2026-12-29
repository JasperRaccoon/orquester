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
//! instance would carry no Orquester marker either). With no kinds the
//! provider is not listed and has no offers. With credentials stored through the
//! API, `status`, `destroy` and `list_managed` work on its instances (the
//! reconciler finds any `orq-` named one).
use super::gpu_common::{bearer, entries, gone, iso_time, no_offers, object, provider_request_worded, str, validate_with};
use super::http::{ProviderMethod, ProviderRequest, box_id_from_instance_name};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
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

    /// With no kinds, no offers are ever asked for.
    async fn offers(&self, _credentials: &ProviderCredentials, _kind: BoxKind, _options: &ProviderCallOptions) -> Result<ProviderOffers> {
        Ok(no_offers())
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
                created_at: iso_time(instance.get("createdAt"))?,
                state: instance_state(instance),
            });
        }
        Ok(managed)
    }
}
