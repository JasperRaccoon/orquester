//! Port of apps/daemon/src/boxes/providers/morph.ts
//!
//! Morph Cloud (https://cloud.morph.so/docs/api-reference, OpenAPI
//! https://cloud.morph.so/api/openapi.json). Linux boxes only.
//!
//! - Auth: an API key as a bearer token.
//! - Prices: none in the API; Morph bills MCUs (price-tables.ts). Morph has no
//!   region choice, so there is one region offer.
//! - Instances start from snapshots. Each size gets one snapshot of the base
//!   image, created once and found again by its `digest`
//!   (`orquester-<image>-<vcpus>c-<memory>m-<disk>d`); boxes share it, so
//!   destroy leaves it (a pristine base image costs ~nothing to keep).
//! - Marker: instance metadata `orquester-box=<boxId>` and `name=orq-<boxId>`.
//!   The list filter matches exact metadata values only, so `list_managed` lists
//!   all instances and keeps the marked ones.
//! - Bootstrap: Morph has no user data. Once the instance is ready, one `exec`
//!   (run over SSH, no stdin) writes `posix_script` to a file from base64 and
//!   starts it detached (`setsid nohup`), installing curl first on images that
//!   have neither curl nor wget. The exec API takes only argv, so the script
//!   text — bootstrap token included — is visible in the box's own process
//!   list for the few milliseconds the writer runs; the token is single-use.
//!   The script deletes its file as soon as it starts (`self_deleting_script`).
use super::gpu_common::{object, self_deleting_script};
use super::http::{ProviderMethod, ProviderRequest, provider_request};
use super::price_tables::{MORPH_MCU_DISK_GB, MORPH_MCU_RAM_GB, MORPH_USD_PER_MCU, round_usd};
use super::vm_common::{
    BOX_TAG_KEY, ProviderInputError, abortable_delay, assert_kind, base_size_id, base64, instance_ref, is_managed_name, is_not_found, iso_or_null,
    items, managed_box_id, present, read, ref_string, require_credential, shown, sort_sizes, validate_with,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::abort::AbortSignal;
use rt::json::get;
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Morph";
const API: &str = "https://cloud.morph.so/api";

const KINDS: &[BoxKind] = &[BoxKind::Linux];
const DEFAULT_IMAGE: &str = "morphvm-minimal";
/// How long a snapshot or instance may take to become ready.
const READY_TIMEOUT_MS: i64 = 5 * 60_000;
const POLL_INTERVAL_MS: i64 = 2_000;
const EXEC_TIMEOUT_MS: i64 = 120_000;

/// A balanced size: each resource uses exactly the MCUs its vCPUs do.
#[derive(Clone, Copy)]
struct MorphSize {
    vcpus: f64,
    memory_gb: f64,
    disk_gb: f64,
}
const fn morph_size(vcpus: f64) -> MorphSize {
    MorphSize { vcpus, memory_gb: vcpus * MORPH_MCU_RAM_GB, disk_gb: vcpus * MORPH_MCU_DISK_GB }
}
impl MorphSize {
    fn id(&self) -> String {
        format!("{}vcpu-{}gb", self.vcpus, self.memory_gb)
    }
}
const SIZES: &[MorphSize] = &[morph_size(1.0), morph_size(2.0), morph_size(4.0), morph_size(8.0), morph_size(16.0)];

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let key = require_credential(PROVIDER, credentials, "apiKey", "API key")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {key}"))]))
}

fn size_for(size_id: &str) -> Result<MorphSize> {
    let size = SIZES.iter().find(|entry| entry.id() == base_size_id(size_id)).copied();
    size.ok_or_else(|| ProviderInputError::new(PROVIDER, format!("unknown size {size_id}")).into())
}

fn hourly_usd(size: &MorphSize) -> f64 {
    let mcus = size.vcpus.max((size.memory_gb / MORPH_MCU_RAM_GB).ceil()).max((size.disk_gb / MORPH_MCU_DISK_GB).ceil());
    round_usd(mcus * MORPH_USD_PER_MCU)
}

fn map_state(status: Option<&Value>) -> ProviderInstanceState {
    match status.and_then(Value::as_str) {
        Some("ready") => ProviderInstanceState::Running,
        Some("pending" | "saving") => ProviderInstanceState::Pending,
        Some("paused") => ProviderInstanceState::Stopped,
        Some("error" | "failed") => ProviderInstanceState::Error,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

/// What a poll found.
enum Polled {
    Ready,
    Failed(String),
    Waiting,
}

/// GET `url` until `done` says the resource is ready or failed, waiting between polls only: the first check is immediate.
async fn poll_until(
    url: &str,
    credentials: &ProviderCredentials,
    options: &ProviderCallOptions,
    what: &str,
    done: impl Fn(Option<&Value>) -> Polled,
) -> Result<Value> {
    let deadline = rt::time::now_ms() + READY_TIMEOUT_MS;
    loop {
        let request = ProviderRequest { url: url.to_owned(), headers: headers(credentials)?, ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        match done(read(&data, &["status"])?) {
            Polled::Ready => return Ok(data),
            Polled::Failed(message) => return Err(Error::new(format!("{PROVIDER}: {message}"))),
            Polled::Waiting => {}
        }
        if rt::time::now_ms() >= deadline {
            return Err(Error::new(format!("{PROVIDER}: {what} was not ready after {} minutes", READY_TIMEOUT_MS / 60_000)));
        }
        abortable_delay(POLL_INTERVAL_MS, &options.signal).await?;
    }
}

/// The snapshot of `image` at `size`: an existing one with the same digest, or a new one.
async fn size_snapshot(credentials: &ProviderCredentials, image: &str, size: &MorphSize, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let memory = size.memory_gb * 1024.0;
    let disk = size.disk_gb * 1024.0;
    let digest = format!("orquester-{image}-{}c-{memory}m-{disk}d", size.vcpus);
    let auth = headers(credentials)?;
    let request = ProviderRequest {
        url: format!("{API}/snapshot?digest={}", encode_uri_component(&digest)),
        headers: auth.clone(),
        ..Default::default()
    };
    let existing = provider_request(PROVIDER, request, options).await?.data;
    let found = items(read(&existing, &["data"])?, "existing.data.find")?.iter().find(|entry| {
        entry.get("digest").and_then(Value::as_str) == Some(&digest)
            && matches!(entry.get("status").and_then(Value::as_str), Some("ready" | "pending"))
    });
    let snapshot = match found {
        Some(snapshot) => snapshot.clone(),
        None => {
            // Morph returns the existing snapshot for a digest it already has, so this POST is safe to retry.
            let request = ProviderRequest {
                method: Some(ProviderMethod::Post),
                url: format!("{API}/snapshot"),
                headers: auth,
                body: Some(json!({
                    "image_id": image,
                    "vcpus": rt::json::number(size.vcpus),
                    "memory": rt::json::number(memory),
                    "disk_size": rt::json::number(disk),
                    "digest": digest,
                    "metadata": { "orquester": "base" }
                })),
                ..Default::default()
            };
            provider_request(PROVIDER, request, options).await?.data
        }
    };
    if read(&snapshot, &["status"])?.and_then(Value::as_str) == Some("ready") {
        return Ok(snapshot.get("id").cloned());
    }
    let url = format!("{API}/snapshot/{}", encode_uri_component(&shown(snapshot.get("id"))));
    let ready = poll_until(&url, credentials, options, "the base snapshot", |status| match status.and_then(Value::as_str) {
        Some("ready") => Polled::Ready,
        Some("pending") => Polled::Waiting,
        _ => Polled::Failed(format!("the base snapshot is {}", shown(status))),
    });
    Ok(ready.await?.get("id").cloned())
}

/// The `sh -c` program the bootstrap exec runs (see the header), as argv.
pub fn bootstrap_command(posix_script: &str) -> Vec<String> {
    let program = [
        "set -e",
        "umask 077",
        r#"f="${HOME:-/root}/.orq-bootstrap.sh""#,
        &format!(r#"printf '%s' '{}' | base64 -d > "$f""#, base64(&self_deleting_script(posix_script))),
        r#"chmod 700 "$f""#,
        concat!(
            "setsid nohup /bin/sh -c '",
            "command -v curl >/dev/null 2>&1 || command -v wget >/dev/null 2>&1 || ",
            "{ apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends curl ca-certificates; }; ",
            r#"exec /bin/sh "$0"' "$f" > "${f%.sh}.log" 2>&1 < /dev/null &"#
        ),
    ]
    .join("\n");
    vec!["/bin/sh".into(), "-c".into(), program]
}

async fn delete_instance(credentials: &ProviderCredentials, instance_id: &str, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}/instance/{}", encode_uri_component(instance_id)),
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
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("In the Morph Cloud console open API Keys and create a key (the value the SDK reads as MORPH_API_KEY).".into()),
        optional: None,
    }]
});

/// Morph Cloud: [`morph_adapter`].
struct MorphAdapter;

/// TS `morphAdapter`. It holds no state.
pub fn morph_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(MorphAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for MorphAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Morph
    }
    fn label(&self) -> &str {
        "Morph Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://cloud.morph.so"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.morph.so/web/keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("Morph bills compute in MCUs ($0.05 each) from the account's credits; a plan's included MCUs make boxes cheaper than shown.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let request = ProviderRequest { url: format!("{API}/image"), headers: headers(credentials)?, ..Default::default() };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let request = ProviderRequest { url: format!("{API}/image"), headers: headers(credentials)?, ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let mut images: Vec<BoxImageOffer> = items(read(&data, &["data"])?, "data.data.map")?
            .iter()
            .map(|image| {
                let label = ["description", "name"].into_iter().find_map(|key| image.get(key)?.as_str().filter(|text| !text.is_empty()));
                let id = shown(image.get("id"));
                BoxImageOffer { label: label.map_or_else(|| id.clone(), str::to_owned), id }
            })
            .collect();
        rt::sort::sort_by(&mut images, |a, b| {
            if a.id == DEFAULT_IMAGE {
                Ordering::Less
            } else if b.id == DEFAULT_IMAGE {
                Ordering::Greater
            } else {
                rt::intl::locale_compare(&a.id, &b.id)
            }
        });

        let sizes = SIZES
            .iter()
            .map(|size| BoxSizeOffer {
                id: size.id(),
                label: format!("{} vCPU, {} GB RAM, {} GB disk", size.vcpus, size.memory_gb, size.disk_gb),
                vcpu: size.vcpus,
                ram_gb: size.memory_gb,
                disk_gb: Some(size.disk_gb),
                gpu: None,
                hourly_usd: Some(hourly_usd(size)),
                regions: Vec::new(),
            })
            .collect();
        let region = BoxRegionOffer { id: "default".into(), label: "Morph Cloud".into(), country: None };
        Ok(ProviderOffers { sizes: sort_sizes(sizes), regions: vec![region], images, price_source: BoxPriceSource::Table })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let size = size_for(&request.size)?;
        let auth = headers(credentials)?;
        let snapshot_id = size_snapshot(credentials, request.image.as_deref().unwrap_or(DEFAULT_IMAGE), &size, options).await?;

        let mut metadata = request.tags.clone();
        metadata.insert("name".into(), request.name.clone());
        let start = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/instance"),
            headers: auth.clone(),
            attempts: Some(1),
            body: Some(object([("snapshot_id", snapshot_id.clone()), ("metadata", Some(json!(metadata)))]).into()),
            ..Default::default()
        };
        let started = provider_request(PROVIDER, start, options).await?.data;

        let bootstrap = async {
            let status = read(&started, &["status"])?;
            let instance_url = format!("{API}/instance/{}", encode_uri_component(&shown(started.get("id"))));
            if status.and_then(Value::as_str) != Some("ready") {
                poll_until(&instance_url, credentials, options, "the instance", |status| match status.and_then(Value::as_str) {
                    Some("ready") => Polled::Ready,
                    Some("pending" | "saving") => Polled::Waiting,
                    _ => Polled::Failed(format!("the instance is {}", shown(status))),
                })
                .await?;
            }
            let exec = ProviderRequest {
                method: Some(ProviderMethod::Post),
                url: format!("{instance_url}/exec"),
                headers: auth,
                attempts: Some(1),
                timeout_ms: Some(EXEC_TIMEOUT_MS),
                body: Some(json!({ "command": bootstrap_command(&request.bootstrap.posix_script) })),
                ..Default::default()
            };
            let exec = provider_request(PROVIDER, exec, options).await?.data;
            // stderr is not surfaced: a shell error could echo the script, token included.
            let exit_code = read(&exec, &["exit_code"])?;
            if exit_code.and_then(Value::as_f64) != Some(0.0) {
                return Err(Error::new(format!("{PROVIDER}: starting the bootstrap failed (exit code {})", shown(exit_code))));
            }
            Ok(())
        };
        if let Err(error) = bootstrap.await {
            // A box whose bootstrap never started can never connect: do not leave it billing. Without an id there is nothing to delete.
            let id = read(&started, &["id"])?;
            let _ = delete_instance(credentials, &shown(id), &ProviderCallOptions { signal: AbortSignal::timeout(30_000) }).await;
            return Err(error);
        }

        Ok(ProviderCreateResult {
            ref_: instance_ref([("instanceId", started.get("id").cloned()), ("snapshotId", snapshot_id)]),
            hourly_usd: Some(hourly_usd(&size)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let read_status = async {
            let request = ProviderRequest {
                url: format!("{API}/instance/{}", encode_uri_component(&instance_id)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            let status = read(&data, &["status"])?;
            let state = map_state(status);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("Morph reports the instance {}", shown(status))),
                public_ip: None,
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The instance no longer exists in Morph Cloud".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        delete_instance(credentials, &ref_string(PROVIDER, ref_, "instanceId")?, options).await
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let request = ProviderRequest { url: format!("{API}/instance"), headers: headers(credentials)?, ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let mut managed = Vec::new();
        for instance in items(read(&data, &["data"])?, "data.data")? {
            let id = read(instance, &["id"])?;
            let tag = get(instance, &["metadata", BOX_TAG_KEY]).and_then(Value::as_str).filter(|tag| !tag.is_empty());
            let name = shown(present(get(instance, &["metadata", "name"])).or(id));
            if tag.is_none() && !is_managed_name(&name) {
                continue;
            }
            let snapshot_id = present(get(instance, &["refs", "snapshot_id"])).cloned().unwrap_or_default();
            managed.push(ProviderManagedInstance {
                ref_: instance_ref([("instanceId", id.cloned()), ("snapshotId", Some(snapshot_id))]),
                box_id: managed_box_id(tag, &name),
                name,
                created_at: iso_or_null(instance.get("created"))?,
                state: map_state(instance.get("status")),
            });
        }
        Ok(managed)
    }
}
