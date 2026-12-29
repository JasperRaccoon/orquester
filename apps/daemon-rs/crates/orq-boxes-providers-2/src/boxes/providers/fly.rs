//! Port of apps/daemon/src/boxes/providers/fly.ts
//!
//! Fly.io Machines (https://fly.io/docs/machines/api/, OpenAPI
//! https://docs.machines.dev/openapi.json). Linux boxes only.
//!
//! - Auth: an org or personal token. Tokens printed by `fly tokens create`
//!   start with `FlyV1 ` and are sent as they are; anything else is sent as a
//!   bearer token.
//! - Prices: no pricing API; price-tables.ts carries the pricing page's
//!   calculator constants and per-region multipliers. Regions are live
//!   (`/v1/platform/regions`, which answers `Regions` with a capital R although
//!   the OpenAPI document says `regions`).
//! - One Fly app per box, named `request.name` (`orq-<boxId>`): app names are
//!   global across Fly, so a name taken by another account fails the create
//!   with that message. The Machine carries the `orquester-box` metadata key;
//!   apps have no tags, so `listManaged` lists the org's apps by name.
//!   Destroying the app (`force`) destroys its Machine with it.
//! - Bootstrap: Fly Machines run the image under Fly's own init (no systemd).
//!   `posixScript` is written into the Machine as a file (`config.files`, so the
//!   bootstrap token stays out of the Machine's argv) and `init.exec` runs it
//!   in the foreground as the Machine's main process. The default image is
//!   `buildpack-deps:noble-scm` (Docker official: Ubuntu 24.04 with curl, wget,
//!   git and CA certificates), because plain `ubuntu` has no way to download
//!   `orq-agent`. No IP is allocated: `orq-agent` dials out, and Machines reach
//!   the internet without one.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::{iso_time, object, present, shown};
use orq_boxes_providers_1::boxes::providers::http::{ProviderHttpError, ProviderMethod, ProviderRequest, is_not_found, provider_request};
use orq_boxes_providers_1::boxes::providers::price_tables::{
    FLY_INCLUDED_RAM_GB_PER_VCPU, FLY_REGION_PRICE_MULTIPLIERS, FLY_USD_PER_RAM_GB_SECOND, FLY_USD_PER_VCPU_SECOND, FlyCpuKind, round_usd,
};
use orq_boxes_providers_1::boxes::providers::vm_common::{
    BOX_TAG_KEY, ProviderInputError, RegionalSizeBase, assert_kind, base64, base_size_id, is_managed_name, items, managed_box_id,
    offers_by_regional_price, optional_credential, read, ref_string, require_credential, sort_sizes, spread, validate_with,
};
use rt::Result;
use rt::abort::AbortSignal;
use rt::json::{get, truthy, truthy_opt};
use rt::uri::encode_uri_component;
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Fly.io";
const KINDS: &[BoxKind] = &[BoxKind::Linux];

const API: &str = "https://api.machines.dev/v1";
const DEFAULT_ORG: &str = "personal";
const DEFAULT_IMAGE: &str = "buildpack-deps:noble-scm";
/// Where the bootstrap script lands in the Machine.
const BOOTSTRAP_PATH: &str = "/orq/bootstrap.sh";
/// Root filesystem size. Fly grows the rootfs past its ~8 GB default with an overlay when `size_gb` is set; a started Machine pays
/// nothing extra for it.
const ROOTFS_GB: i64 = 20;

struct FlySize {
    id: String,
    cpu_kind: FlyCpuKind,
    cpus: i64,
    memory_mb: i64,
}

/// The Fly presets offered, with the memory steps that suit an agent box (shared presets below 1 GB cannot run the agent CLIs). Ids
/// are the preset name plus the RAM.
static SIZES: LazyLock<Vec<FlySize>> = LazyLock::new(|| {
    use FlyCpuKind::{Performance, Shared};
    [
        (Shared, 1, 1),
        (Shared, 1, 2),
        (Shared, 2, 2),
        (Shared, 2, 4),
        (Shared, 4, 4),
        (Shared, 4, 8),
        (Shared, 8, 8),
        (Shared, 8, 16),
        (Performance, 1, 2),
        (Performance, 1, 4),
        (Performance, 2, 4),
        (Performance, 2, 8),
        (Performance, 4, 8),
        (Performance, 4, 16),
        (Performance, 8, 16),
        (Performance, 8, 32),
        (Performance, 16, 32),
        (Performance, 16, 64),
    ]
    .into_iter()
    .map(|(cpu_kind, cpus, gb)| FlySize { id: format!("{}-{gb}gb", preset_name(cpu_kind, cpus)), cpu_kind, cpus, memory_mb: gb * 1024 })
    .collect()
});

const IMAGES: &[(&str, &str)] = &[
    (DEFAULT_IMAGE, "Ubuntu 24.04 LTS (with git and curl)"),
    ("buildpack-deps:noble", "Ubuntu 24.04 LTS (with build tools)"),
    ("buildpack-deps:jammy-scm", "Ubuntu 22.04 LTS (with git and curl)"),
    ("buildpack-deps:bookworm-scm", "Debian 12 (with git and curl)"),
];

/// ISO country of each region, for the region picker (the API gives a city name only).
fn region_country(code: &str) -> Option<&'static str> {
    Some(match code {
        "ams" => "NL",
        "arn" => "SE",
        "cdg" => "FR",
        "dfw" | "ewr" | "iad" | "lax" | "ord" | "sjc" => "US",
        "fra" => "DE",
        "gru" => "BR",
        "jnb" => "ZA",
        "lhr" => "GB",
        "nrt" => "JP",
        "sin" => "SG",
        "syd" => "AU",
        "yyz" => "CA",
        _ => return None,
    })
}

fn preset_name(cpu_kind: FlyCpuKind, cpus: i64) -> String {
    let kind = match cpu_kind {
        FlyCpuKind::Shared => "shared-cpu",
        FlyCpuKind::Performance => "performance",
    };
    format!("{kind}-{cpus}x")
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let token = require_credential(PROVIDER, credentials, "token", "Access token")?;
    let authorization = if token.starts_with("FlyV1 ") { token } else { format!("Bearer {token}") };
    Ok(IndexMap::from([("Authorization".to_owned(), authorization)]))
}

fn org_slug(credentials: &ProviderCredentials) -> String {
    optional_credential(credentials, "orgSlug").unwrap_or_else(|| DEFAULT_ORG.to_owned())
}

fn app_path(app: &str) -> String {
    format!("{API}/apps/{}", encode_uri_component(app))
}

fn size_for(size_id: &str) -> Result<&'static FlySize> {
    let id = base_size_id(size_id);
    SIZES.iter().find(|entry| entry.id == id).ok_or_else(|| ProviderInputError::new(PROVIDER, format!("unknown size {size_id}")).into())
}

/// Hourly USD of a size in a region; `None` for a region the price table does not know.
fn hourly_usd(size: &FlySize, region: &str) -> Option<f64> {
    let multiplier = *FLY_REGION_PRICE_MULTIPLIERS.get(region)?;
    let cpus = size.cpus as f64;
    let extra_ram_gb = (size.memory_mb as f64 / 1024.0 - cpus * FLY_INCLUDED_RAM_GB_PER_VCPU.get(size.cpu_kind)).max(0.0);
    let per_second = cpus * FLY_USD_PER_VCPU_SECOND.get(size.cpu_kind) + extra_ram_gb * FLY_USD_PER_RAM_GB_SECOND;
    Some(round_usd(per_second * 3600.0 * multiplier))
}

fn map_state(state: Option<&Value>) -> ProviderInstanceState {
    match state.and_then(Value::as_str) {
        Some("started") => ProviderInstanceState::Running,
        Some("created" | "creating" | "starting" | "restarting" | "updating" | "replacing") => ProviderInstanceState::Pending,
        Some("stopping" | "stopped" | "suspending" | "suspended") => ProviderInstanceState::Stopped,
        Some("destroying" | "destroyed") => ProviderInstanceState::Gone,
        Some("failed") => ProviderInstanceState::Error,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

async fn app_machines(credentials: &ProviderCredentials, app: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let request = ProviderRequest { url: format!("{}/machines?summary=true", app_path(app)), headers: headers(credentials)?, ..Default::default() };
    Ok(match provider_request(PROVIDER, request, options).await?.data {
        Value::Array(machines) => machines,
        _ => Vec::new(),
    })
}

async fn delete_app(credentials: &ProviderCredentials, app: &str, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{}?force=true", app_path(app)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(())
}

fn gone(detail: impl Into<String>) -> ProviderInstanceStatus {
    ProviderInstanceStatus { state: ProviderInstanceState::Gone, detail: Some(detail.into()), public_ip: None, hourly_usd: None }
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "Access token".into(),
            secret: true,
            placeholder: Some("FlyV1 fm2_…".into()),
            help: Some(
                "An org token from `fly tokens create org` (or the dashboard's Tokens page). Paste it whole, including the `FlyV1 ` prefix."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "orgSlug".into(),
            label: "Organization slug".into(),
            secret: false,
            placeholder: Some("personal".into()),
            help: Some(
                "The organization boxes are created in (`fly orgs list`). Leave empty for your personal organization."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`fly_adapter`].
struct FlyAdapter;

/// TS `flyAdapter`. It holds no state.
pub fn fly_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(FlyAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for FlyAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Fly
    }
    fn label(&self) -> &str {
        "Fly.io Machines"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://fly.io"
    }
    fn credentials_url(&self) -> &str {
        "https://fly.io/dashboard/personal/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Fly.io asks for a credit card before an organization can run Machines. Each box is its own Fly app, named orq-<box id>.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let request = ProviderRequest {
                url: format!("{API}/apps?org_slug={}&limit=1", encode_uri_component(&org_slug(credentials))),
                headers: headers(credentials)?,
                ..Default::default()
            };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let request = ProviderRequest { url: format!("{API}/platform/regions"), headers: headers(credentials)?, ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let mut live: Vec<(String, &Value)> = Vec::new();
        if let Some(listed) = present(read(&data, &["Regions"])?).or_else(|| present(data.get("regions"))) {
            for region in items(Some(listed), "(data.Regions ?? data.regions ?? []).filter")? {
                if !truthy_opt(read(region, &["deprecated"])?) {
                    live.push((shown(region.get("code")), region));
                }
            }
        }
        let regions = live
            .iter()
            .map(|(code, region)| BoxRegionOffer {
                id: code.clone(),
                label: format!("{} ({code})", shown(region.get("name"))),
                country: region_country(code).map(str::to_owned),
            })
            .collect();

        let mut sizes = Vec::new();
        for size in SIZES.iter() {
            let prices = live.iter().map(|(code, _)| (code.clone(), hourly_usd(size, code))).collect::<IndexMap<_, _>>();
            let kind_label = if size.cpu_kind == FlyCpuKind::Shared { "shared" } else { "dedicated" };
            let ram_gb = size.memory_mb / 1024;
            let base = RegionalSizeBase {
                label: format!("{} — {} {kind_label} vCPU, {ram_gb} GB", preset_name(size.cpu_kind, size.cpus), size.cpus),
                vcpu: size.cpus as f64,
                ram_gb: ram_gb as f64,
                disk_gb: Some(ROOTFS_GB as f64),
                gpu: None,
            };
            sizes.extend(offers_by_regional_price(&base, &size.id, &prices));
        }
        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions,
            images: IMAGES.iter().map(|(id, label)| BoxImageOffer { id: (*id).to_owned(), label: (*label).to_owned() }).collect(),
            price_source: BoxPriceSource::Table,
        })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let auth = headers(credentials)?;
        let org = org_slug(credentials);
        let size = size_for(&request.size)?;
        let app = request.name.as_str();
        // Fly app names: lowercase letters, digits and dashes.
        if !rt::re!(r"^[a-z0-9][a-z0-9-]{0,62}$").test(app) {
            return Err(ProviderInputError::new(PROVIDER, format!("{app} is not a valid Fly app name")).into());
        }

        let create_app = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/apps"),
            headers: auth.clone(),
            attempts: Some(1),
            // The OpenAPI document names the field `name`, the prose docs `app_name`: send both.
            body: Some(json!({ "name": app, "app_name": app, "org_slug": org, "idempotency_key": request.box_id })),
            ..Default::default()
        };
        if let Err(error) = provider_request(PROVIDER, create_app, options).await {
            if let Some(http) = error.downcast_ref::<ProviderHttpError>()
                && http.status == 422
                && http.body.get("status").and_then(Value::as_str) == Some("name_taken")
            {
                let message = format!(
                    "{PROVIDER}: the app name {app} is already taken on Fly.io (app names are global); it belongs to another account or organization"
                );
                return Err(ProviderHttpError::new(PROVIDER, 422, message, http.body.clone()).into());
            }
            return Err(error);
        }

        let create_machine = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{}/machines", app_path(app)),
            headers: auth,
            attempts: Some(1),
            body: Some(json!({
                "name": request.name,
                "region": request.region,
                "config": {
                    "image": request.image.as_deref().unwrap_or(DEFAULT_IMAGE),
                    "guest": { "cpu_kind": size.cpu_kind.as_str(), "cpus": size.cpus, "memory_mb": size.memory_mb },
                    "init": { "exec": ["/bin/sh", BOOTSTRAP_PATH] },
                    "env": request.bootstrap.env,
                    "files": [{ "guest_path": BOOTSTRAP_PATH, "raw_value": base64(&request.bootstrap.posix_script), "mode": 0o700 }],
                    // A crash restarts orq-agent; a clean exit (Orquester told it to stop) does not.
                    "restart": { "policy": "on-failure" },
                    // Keep the box's files across such a restart.
                    "rootfs": { "persist": "restart", "size_gb": ROOTFS_GB },
                    "auto_destroy": false,
                    "metadata": request.tags
                }
            })),
            ..Default::default()
        };
        let machine = match provider_request(PROVIDER, create_machine, options).await {
            Ok(response) => response.data,
            Err(error) => {
                // The app alone bills nothing, but it would hold the name: remove it.
                let _ = delete_app(credentials, app, &ProviderCallOptions { signal: AbortSignal::timeout(30_000) }).await;
                return Err(error);
            }
        };

        Ok(ProviderCreateResult {
            ref_: object([
                ("app", Some(app.into())),
                ("machineId", read(&machine, &["id"])?.cloned()),
                ("region", Some(present(machine.get("region")).cloned().unwrap_or_else(|| request.region.as_str().into()))),
            ]),
            hourly_usd: hourly_usd(size, &request.region),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let app = ref_string(PROVIDER, ref_, "app")?;
        let read_status = async {
            let machine = match ref_.get("machineId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                Some(machine_id) => {
                    let request = ProviderRequest {
                        url: format!("{}/machines/{}", app_path(&app), encode_uri_component(machine_id)),
                        headers: headers(credentials)?,
                        ..Default::default()
                    };
                    Some(provider_request(PROVIDER, request, options).await?.data)
                }
                None => app_machines(credentials, &app, options).await?.into_iter().next(),
            };
            let Some(machine) = machine.filter(truthy) else { return Ok(gone(format!("The Fly app {app} has no Machine"))) };
            let reported = machine.get("state");
            let state = map_state(reported);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("Fly.io reports the Machine {}", shown(reported))),
                public_ip: None,
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(gone("The Machine no longer exists on Fly.io")),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        delete_app(credentials, &ref_string(PROVIDER, ref_, "app")?, options).await
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let request = ProviderRequest {
            url: format!("{API}/apps?org_slug={}", encode_uri_component(&org_slug(credentials))),
            headers: headers(credentials)?,
            ..Default::default()
        };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let mut managed = Vec::new();
        for app in spread(read(&data, &["apps"])?)? {
            let name = shown(read(&app, &["name"])?);
            if !is_managed_name(&name) {
                continue;
            }
            let machines = match app_machines(credentials, &name, options).await {
                Err(error) if is_not_found(&error) => continue,
                machines => machines?,
            };
            let machine = machines.into_iter().next().filter(truthy);
            let field = |key: &str| machine.as_ref().and_then(|machine| machine.get(key));
            managed.push(ProviderManagedInstance {
                ref_: object([("app", Some(name.as_str().into())), ("machineId", field("id").cloned()), ("region", field("region").cloned())]),
                box_id: managed_box_id(machine.as_ref().and_then(|machine| get(machine, &["config", "metadata", BOX_TAG_KEY])?.as_str()), &name),
                name,
                created_at: iso_time(field("created_at"))?,
                // An app without a Machine is a create in progress (or one that failed half-way).
                state: if machine.is_some() { map_state(field("state")) } else { ProviderInstanceState::Pending },
            });
        }
        Ok(managed)
    }
}

#[cfg(test)]
#[path = "fly_test.rs"]
mod fly_test;
