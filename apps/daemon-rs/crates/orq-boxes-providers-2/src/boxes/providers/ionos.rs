//! Port of apps/daemon/src/boxes/providers/ionos.ts
//!
//! IONOS Cloud Compute Engine (https://api.ionos.com/docs/cloud/v6/). Linux boxes only.
//!
//! - Auth: an API token from the DCD Token Manager as a bearer token.
//! - Layout: every box is its own virtual data center (VDC) at the chosen
//!   location, named after the box; inside it a public LAN and one vCPU server
//!   whose boot volume and NIC are created with it. Deleting the VDC deletes
//!   everything in it, so destroy is one call.
//! - Prices: no pricing API; vCPU, RAM and BALANCED storage list prices come
//!   from price-tables.ts (`priceSource: "table"`). Sizes are a curated set of
//!   vCPU Server shapes whose ids encode cores and RAM (`vcpu-2-4`).
//! - Marker: the VDC name `orq-<boxId>`, its description and its labels carry
//!   `orquester-box=<boxId>`; listManaged filters VDCs by them.
//! - Bootstrap: cloud-init `userData` (base64) on the boot volume, which IONOS
//!   allows only at creation and only with a cloud-init capable public image.
//! - Writes are asynchronous: a 202 carries a `Location` header with the
//!   request's status URL. Create waits for the VDC and LAN requests before the
//!   server is added; the server request itself is not awaited (status shows it).
//! - Errors come as `{ httpStatus, messages: [{ errorCode, message }] }`, a
//!   shape the shared helper does not read, so this adapter lifts the message.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::{iso_time, object, present, shown};
use orq_boxes_providers_1::boxes::providers::http::{
    ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, abortable_delay, is_not_found, provider_request,
};
use orq_boxes_providers_1::boxes::providers::price_tables::{
    IONOS_BALANCED_EUR_PER_GB_30_DAYS, IONOS_RAM_EUR_PER_GB_HOUR, IONOS_VCPU_EUR_PER_HOUR, eur_to_usd, round_usd,
};
use orq_boxes_providers_1::boxes::providers::vm_common::{
    ProviderInputError, assert_kind, base64, is_managed_name, managed_box_id, number, read, ref_string, require_credential, sort_sizes, spread,
    validate_with,
};
use rt::abort::AbortSignal;
use rt::json::{get, truthy};
use rt::str16;
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "IONOS Cloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux];

const API: &str = "https://api.ionos.com/cloudapi/v6";
const PAGE_SIZE: usize = 100;

struct VcpuLocation {
    id: &'static str,
    label: &'static str,
    country: &'static str,
}

/// Locations that offer vCPU Servers (IONOS service catalog), with display names; offers keep those the account's `/locations` lists.
const VCPU_LOCATIONS: &[VcpuLocation] = &[
    VcpuLocation { id: "de/fra", label: "Frankfurt", country: "DE" },
    VcpuLocation { id: "de/fra/2", label: "Frankfurt 2", country: "DE" },
    VcpuLocation { id: "de/txl", label: "Berlin", country: "DE" },
    VcpuLocation { id: "gb/lhr", label: "London", country: "GB" },
    VcpuLocation { id: "gb/bhx", label: "Worcester", country: "GB" },
    VcpuLocation { id: "fr/par", label: "Paris", country: "FR" },
    VcpuLocation { id: "es/vit", label: "Logroño", country: "ES" },
    VcpuLocation { id: "us/ewr", label: "Newark", country: "US" },
    VcpuLocation { id: "us/mci", label: "Lenexa", country: "US" },
];

/// Offered vCPU Server shapes: (vCPUs, GB RAM).
const SIZES: &[(i64, i64)] = &[(1, 2), (2, 4), (2, 8), (4, 8), (4, 16), (8, 16), (8, 32), (16, 32), (16, 64)];
const DISK_GB: i64 = 30;
/// The current name of the "SSD Standard" storage class.
const VOLUME_TYPE: &str = "BALANCED";
const DEFAULT_IMAGES: [&str; 2] = ["ubuntu:24.04", "ubuntu:latest"];

/// Deadline for a VDC or LAN request to finish during create.
const REQUEST_DEADLINE_MS: i64 = 10 * 60_000;
const POLL_INTERVAL_MS: i64 = 2_000;
/// Cleanup after a failed create runs on its own clock: the caller's signal may be what failed.
const CLEANUP_TIMEOUT_MS: i64 = 60_000;

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let token = require_credential(PROVIDER, credentials, "token", "API token")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]))
}

/// IONOS's `messages[0].message`, or `None` for other bodies.
fn ionos_message(body: &Value) -> Option<String> {
    let message = str16::trim(body.get("messages")?.as_array()?.first()?.get("message")?.as_str()?);
    (!message.is_empty()).then(|| str16::slice(message, 0, 300).into_owned())
}

/// [`provider_request`] with the token attached and IONOS's error message lifted into the error.
async fn ionos(credentials: &ProviderCredentials, request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    let mut all = headers(credentials)?;
    all.extend(request.headers);
    provider_request(PROVIDER, ProviderRequest { headers: all, ..request }, options).await.map_err(|error| {
        let Some(http) = error.downcast_ref::<ProviderHttpError>() else { return error };
        match ionos_message(&http.body) {
            Some(message) => ProviderHttpError::new(PROVIDER, http.status, format!("{PROVIDER}: {message}"), http.body.clone()).into(),
            None => error,
        }
    })
}

/// A GET of `url`.
fn reading(url: String) -> ProviderRequest {
    ProviderRequest { url, ..Default::default() }
}

/// A POST that is never retried.
fn creating(url: String, body: Value) -> ProviderRequest {
    ProviderRequest { method: Some(ProviderMethod::Post), url, attempts: Some(1), body: Some(body), ..Default::default() }
}

/// Wait for an asynchronous request from its `Location` header. Only status URLs on the Cloud API itself are followed, so the token
/// never goes elsewhere.
async fn wait_for_request(credentials: &ProviderCredentials, response: &ProviderResponse, what: &str, options: &ProviderCallOptions) -> Result<()> {
    let Some(url) = response.headers.get("location").filter(|url| url.starts_with(&format!("{API}/requests/"))) else { return Ok(()) };
    let deadline = rt::time::now_ms() + REQUEST_DEADLINE_MS;
    loop {
        let data = ionos(credentials, reading(url.to_string()), options).await?.data;
        let metadata = present(read(&data, &["metadata"])?);
        let field = |key: &str| metadata.and_then(|metadata| metadata.get(key));
        match field("status").and_then(Value::as_str) {
            Some("DONE") => return Ok(()),
            Some("FAILED") => {
                let reason = present(field("message")).map_or_else(|| "no reason given".to_owned(), rt::json::string);
                return Err(Error::new(format!("{PROVIDER}: creating the {what} failed: {reason}")));
            }
            _ => {}
        }
        if rt::time::now_ms() >= deadline {
            return Err(Error::new(format!("{PROVIDER}: creating the {what} did not finish within 10 minutes")));
        }
        abortable_delay(POLL_INTERVAL_MS, &options.signal).await?;
    }
}

/// Every item of a collection that pages with `offset`/`limit`.
async fn list_all(credentials: &ProviderCredentials, path: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut offset = 0;
    loop {
        let separator = if path.contains('?') { "&" } else { "?" };
        let request = reading(format!("{API}{path}{separator}offset={offset}&limit={PAGE_SIZE}"));
        let data = ionos(credentials, request, options).await?.data;
        let page = spread(read(&data, &["items"])?)?;
        let last = page.len() < PAGE_SIZE;
        items.extend(page);
        if last {
            return Ok(items);
        }
        offset += PAGE_SIZE;
    }
}

async fn locations(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let data = ionos(credentials, reading(format!("{API}/locations?depth=1")), options).await?.data;
    spread(read(&data, &["items"])?)
}

/// `location.properties?.imageAliases ?? []`.
fn image_aliases(location: &Value) -> Result<Vec<Value>> {
    spread(get(location, &["properties", "imageAliases"]))
}

fn size_id(cores: i64, ram_gb: i64) -> String {
    format!("vcpu-{cores}-{ram_gb}")
}

fn parse_size(size: &str) -> Result<(i64, i64)> {
    let shape = rt::re!(r"^vcpu-(\d+)-(\d+)$").exec(size).and_then(|found| {
        let (cores, ram) = (rt::num::number(found.str(1)), rt::num::number(found.str(2)));
        SIZES.iter().find(|shape| shape.0 as f64 == cores && shape.1 as f64 == ram)
    });
    shape.copied().ok_or_else(|| ProviderInputError::new(PROVIDER, format!("unknown size {size}")).into())
}

fn hourly_usd(cores: i64, ram_gb: i64) -> f64 {
    let storage = (DISK_GB as f64 * IONOS_BALANCED_EUR_PER_GB_30_DAYS) / (30.0 * 24.0);
    round_usd(eur_to_usd(cores as f64 * IONOS_VCPU_EUR_PER_HOUR + ram_gb as f64 * IONOS_RAM_EUR_PER_GB_HOUR + storage))
}

/// Ubuntu and Debian aliases a volume can be created from (`*_iso` aliases are installer CDs).
fn usable_alias(alias: &str) -> bool {
    rt::re!(r"^(ubuntu|debian):").test(alias) && !alias.ends_with("_iso")
}

fn alias_label(alias: &str) -> String {
    let mut parts = alias.split(':');
    let (os, version) = (parts.next().unwrap_or_default(), parts.next().unwrap_or("undefined"));
    let name = format!("{}{}", str16::char_at(os, 0).to_uppercase(), str16::slice_from(os, 1));
    if version == "latest" { format!("{name} (latest)") } else { format!("{name} {version}") }
}

fn map_state(server: &Value) -> ProviderInstanceState {
    match get(server, &["properties", "vmState"]).and_then(Value::as_str) {
        Some("RUNNING") => return ProviderInstanceState::Running,
        Some("SHUTOFF" | "SHUTDOWN" | "PAUSED" | "SUSPENDED") => return ProviderInstanceState::Stopped,
        Some("CRASHED") => return ProviderInstanceState::Error,
        _ => {}
    }
    match get(server, &["metadata", "state"]).and_then(Value::as_str) {
        Some("FAILED") => ProviderInstanceState::Error,
        Some("INACTIVE") => ProviderInstanceState::Stopped,
        // NOSTATE/BLOCKED, or the resource still BUSY/DEPLOYING.
        _ => ProviderInstanceState::Pending,
    }
}

fn public_ip(server: &Value) -> Option<String> {
    let nics = get(server, &["entities", "nics", "items"])?.as_array()?;
    let ip = nics.iter().find_map(|nic| get(nic, &["properties", "ips"])?.as_array()?.first()?.as_str().filter(|ip| !ip.is_empty()));
    ip.map(str::to_owned)
}

/// `orquester-box=<boxId>` from a VDC description.
fn box_id_from_description(description: Option<&Value>) -> Option<String> {
    let found = rt::re!(r"(?:^|\s)orquester-box=([A-Za-z0-9-]+)").exec(description?.as_str()?)?;
    Some(found.str(1).to_owned())
}

/// `/datacenters/<id>`.
fn datacenter_path(datacenter_id: &str) -> String {
    format!("/datacenters/{}", encode_uri_component(datacenter_id))
}

async fn delete_datacenter(credentials: &ProviderCredentials, datacenter_id: &str, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}{}", datacenter_path(datacenter_id)),
        ok_statuses: vec![404],
        ..Default::default()
    };
    ionos(credentials, request, options).await?;
    Ok(())
}

/// A status without IP or price: the data center tells it, not the server.
fn status_of(state: ProviderInstanceState, detail: &str) -> ProviderInstanceStatus {
    ProviderInstanceStatus { state, detail: Some(detail.to_owned()), public_ip: None, hourly_usd: None }
}

/// A listed data center with its server's state; `None` when it was deleted since the listing.
async fn managed_instance(credentials: &ProviderCredentials, datacenter: &Value, options: &ProviderCallOptions) -> Result<Option<ProviderManagedInstance>> {
    let id = datacenter.get("id");
    let servers = list_all(credentials, &format!("{}/servers?depth=1", datacenter_path(&shown(id))), options).await;
    let servers = match servers {
        Err(error) if is_not_found(&error) => return Ok(None),
        servers => servers?,
    };
    let server = servers.first().filter(|server| truthy(server));
    let property = |key: &str| get(datacenter, &["properties", key]);
    let name = shown(property("name"));
    Ok(Some(ProviderManagedInstance {
        // A data center whose server never got created still has to be destroyed; destroy needs only its id.
        ref_: object([
            ("datacenterId", id.cloned()),
            ("serverId", server.and_then(|server| server.get("id")).cloned()),
            ("location", property("location").cloned()),
        ]),
        box_id: managed_box_id(box_id_from_description(property("description")).as_deref(), &name),
        name,
        created_at: iso_time(get(datacenter, &["metadata", "createdDate"]))?,
        state: server.map_or(ProviderInstanceState::Error, map_state),
    }))
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "API token".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "In the Data Center Designer open Menu → Management → Token Manager and generate a token (pick a long TTL; it stops working when it expires). The user needs the Create Data Center privilege; each box is its own virtual data center."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`ionos_adapter`].
struct IonosAdapter;

/// TS `ionosAdapter`. It holds no state.
pub fn ionos_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(IonosAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for IonosAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Ionos
    }
    fn label(&self) -> &str {
        "IONOS Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://cloud.ionos.com/compute"
    }
    fn credentials_url(&self) -> &str {
        "https://dcd.ionos.com/latest/"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "New IONOS Cloud accounts are checked manually (up to 24 hours) before resources can be created, and each contract has resource limits (cores, RAM, storage) that IONOS support raises on request.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, ionos(credentials, reading(format!("{API}/datacenters?depth=0&limit=1")), options)).await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let listed = locations(credentials, options).await?;
        let mut listed_ids = Vec::new();
        for entry in &listed {
            listed_ids.push(shown(read(entry, &["id"])?));
        }
        let available: Vec<&VcpuLocation> = VCPU_LOCATIONS.iter().filter(|location| listed_ids.iter().any(|id| id == location.id)).collect();
        let regions = available
            .iter()
            .map(|location| BoxRegionOffer {
                id: location.id.to_owned(),
                label: format!("{} ({})", location.label, location.id),
                country: Some(location.country.to_owned()),
            })
            .collect();
        let region_ids: Vec<String> = available.iter().map(|location| location.id.to_owned()).collect();

        let sizes = SIZES
            .iter()
            .map(|&(cores, ram_gb)| BoxSizeOffer {
                id: size_id(cores, ram_gb),
                label: format!("vCPU Server — {cores} vCPU, {ram_gb} GB"),
                vcpu: cores as f64,
                ram_gb: ram_gb as f64,
                disk_gb: Some(DISK_GB as f64),
                gpu: None,
                hourly_usd: Some(hourly_usd(cores, ram_gb)),
                regions: region_ids.clone(),
            })
            .collect();

        let mut aliases = IndexSet::new();
        for (entry, id) in listed.iter().zip(&listed_ids) {
            if !region_ids.contains(id) {
                continue;
            }
            for alias in image_aliases(entry)? {
                if let Value::String(alias) = alias
                    && usable_alias(&alias)
                {
                    aliases.insert(alias);
                }
            }
        }
        let rank = |alias: &str| DEFAULT_IMAGES.iter().position(|image| *image == alias).unwrap_or(DEFAULT_IMAGES.len());
        let mut aliases: Vec<String> = aliases.into_iter().collect();
        rt::sort::sort_by(&mut aliases, |a, b| rank(a).cmp(&rank(b)).then_with(|| rt::intl::locale_compare(b, a)));
        let images = aliases.into_iter().map(|alias| BoxImageOffer { label: alias_label(&alias), id: alias }).collect();

        Ok(ProviderOffers { sizes: sort_sizes(sizes), regions, images, price_source: BoxPriceSource::Table })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let (cores, ram_gb) = parse_size(&request.size)?;
        let region = request.region.as_str();
        if !VCPU_LOCATIONS.iter().any(|location| location.id == region) {
            return Err(ProviderInputError::new(PROVIDER, format!("location {region} offers no vCPU Servers")).into());
        }

        // The image alias is checked against the location before anything is created.
        let listed = locations(credentials, options).await?;
        let Some(location) = listed.iter().find(|entry| entry.get("id").and_then(Value::as_str) == Some(region)) else {
            return Err(ProviderInputError::new(PROVIDER, format!("location {region} is not available to this account")).into());
        };
        let aliases = image_aliases(location)?;
        let offered = |image: &str| aliases.iter().any(|alias| alias.as_str() == Some(image));
        let image = match &request.image {
            Some(image) => image.as_str(),
            None => DEFAULT_IMAGES.into_iter().find(|alias| offered(alias)).unwrap_or(DEFAULT_IMAGES[0]),
        };
        if !offered(image) {
            return Err(ProviderInputError::new(PROVIDER, format!("image {image} is not available in {region}")).into());
        }

        let marker = request.tags.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join(" ");
        let body = json!({ "properties": { "name": request.name, "description": marker, "location": region } });
        let datacenter = ionos(credentials, creating(format!("{API}/datacenters"), body), options).await?;
        let datacenter_id = read(&datacenter.data, &["id"])?;
        let dc_path = format!("{API}{}", datacenter_path(&shown(datacenter_id)));

        let build = async {
            wait_for_request(credentials, &datacenter, "data center", options).await?;
            for (key, value) in &request.tags {
                let body = json!({ "properties": { "key": key, "value": value } });
                ionos(credentials, creating(format!("{dc_path}/labels"), body), options).await?;
            }
            let body = json!({ "properties": { "name": request.name, "public": true } });
            let lan = ionos(credentials, creating(format!("{dc_path}/lans"), body), options).await?;
            wait_for_request(credentials, &lan, "public LAN", options).await?;
            let body = json!({
                "properties": { "name": request.name, "type": "VCPU", "cores": cores, "ram": ram_gb * 1024, "availabilityZone": "AUTO" },
                "entities": {
                    "volumes": {
                        "items": [
                            {
                                "properties": {
                                    "name": request.name,
                                    "type": VOLUME_TYPE,
                                    "size": DISK_GB,
                                    "imageAlias": image,
                                    // Public Linux images require a key or a password; the private key is discarded.
                                    "sshKeys": [request.ssh_public_key],
                                    "userData": base64(&request.bootstrap.cloud_init)
                                }
                            }
                        ]
                    },
                    "nics": {
                        "items": [
                            {
                                "properties": {
                                    "name": request.name,
                                    "lan": rt::json::number(number(read(&lan.data, &["id"])?)),
                                    "dhcp": true,
                                    "firewallActive": false
                                }
                            }
                        ]
                    }
                }
            });
            let server = ionos(credentials, creating(format!("{dc_path}/servers"), body), options).await?;
            Ok(read(&server.data, &["id"])?.cloned())
        };
        let server_id = match build.await {
            Ok(server_id) => server_id,
            Err(error) => {
                // Nothing billable runs yet; drop the data center. If that fails too, its name marks it for the reconciler.
                let cleanup = ProviderCallOptions { signal: AbortSignal::timeout(CLEANUP_TIMEOUT_MS) };
                let _ = delete_datacenter(credentials, &shown(datacenter_id), &cleanup).await;
                return Err(error);
            }
        };

        Ok(ProviderCreateResult {
            ref_: object([("datacenterId", datacenter_id.cloned()), ("serverId", server_id), ("location", Some(region.into()))]),
            hourly_usd: Some(hourly_usd(cores, ram_gb)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let datacenter = datacenter_path(&ref_string(PROVIDER, ref_, "datacenterId")?);
        let gone = || status_of(ProviderInstanceState::Gone, "The server no longer exists in IONOS Cloud");
        // A ref from list_managed for a data center whose server never got created (or whose id was never recorded) has the data
        // center only: it is gone with the data center, else its server (if any) tells; an empty data center is a failed box, to be
        // destroyed.
        let server_id = match ref_.get("serverId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            Some(server_id) => server_id.to_owned(),
            None => {
                let servers = match list_all(credentials, &format!("{datacenter}/servers?depth=1"), options).await {
                    Err(error) if is_not_found(&error) => return Ok(gone()),
                    servers => servers?,
                };
                match servers.first().filter(|server| truthy(server)) {
                    Some(server) => shown(server.get("id")),
                    None => return Ok(status_of(ProviderInstanceState::Error, "The IONOS Cloud data center has no server")),
                }
            }
        };
        let read_status = async {
            let request = reading(format!("{API}{datacenter}/servers/{}?depth=2", encode_uri_component(&server_id)));
            let data = ionos(credentials, request, options).await?.data;
            read(&data, &["properties"])?;
            let state = map_state(&data);
            let reported = present(get(&data, &["properties", "vmState"])).or_else(|| present(get(&data, &["metadata", "state"])));
            let reported = reported.map_or_else(|| "unknown".to_owned(), rt::json::string);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("IONOS Cloud reports the server {reported}")),
                public_ip: public_ip(&data),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => {}
            status => return status,
        }
        // The server is gone; the box is only once its data center is (its volumes bill until then).
        let request = ProviderRequest { ok_statuses: vec![404], ..reading(format!("{API}{datacenter}?depth=0")) };
        if ionos(credentials, request, options).await?.status == 404 {
            return Ok(gone());
        }
        Ok(status_of(ProviderInstanceState::Error, "The server is gone but its IONOS Cloud data center remains"))
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        delete_datacenter(credentials, &ref_string(PROVIDER, ref_, "datacenterId")?, options).await
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let mut managed = Vec::new();
        for datacenter in list_all(credentials, "/datacenters?depth=1", options).await? {
            let name = shown(read(&datacenter, &["properties", "name"])?);
            if is_managed_name(&name) || box_id_from_description(get(&datacenter, &["properties", "description"])).is_some() {
                managed.push(datacenter);
            }
        }
        let instances = rt::promise::all(managed.into_iter().map(|datacenter| {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move { managed_instance(&credentials, &datacenter, &options).await }
        }))
        .await?;
        Ok(instances.into_iter().flatten().collect())
    }
}

#[cfg(test)]
#[path = "ionos_test.rs"]
mod ionos_test;
