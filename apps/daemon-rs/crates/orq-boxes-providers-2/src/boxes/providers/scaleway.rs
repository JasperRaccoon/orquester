//! Port of apps/daemon/src/boxes/providers/scaleway.ts
//!
//! Scaleway Instances (https://www.scaleway.com/en/developers/api/instance/).
//! Linux and Linux + GPU boxes.
//!
//! - Auth: an IAM API key's secret key in `X-Auth-Token`; resources are created
//!   in the configured Project. The access key is not needed.
//! - Prices: `/products/servers` carries live per-zone hourly prices (EUR);
//!   the root Block Storage volume and the public IPv4 are billed separately
//!   and come from price-tables.ts, so offers say `priceSource: "table"`.
//! - Marker: tags `orquester-box` (the list filter) and `orquester-box=<boxId>`;
//!   the server name is the box name. Every zone is listed: servers are zonal.
//! - Bootstrap: create, then `PATCH /user_data/cloud-init` (raw text), then the
//!   `poweron` action — three calls, so a failure after the create deletes the
//!   stopped server again (it is tagged from the start either way).
//! - Root volume: a Block Storage (`sbs_volume`) volume made from the image.
//!   `terminate` only detaches block volumes, so destroy deletes them through
//!   the Block Storage API once the server is gone. The volume bills on its own,
//!   so a box is gone only once its volumes are too: `status` reads the ref's
//!   volumes after the server has gone, create names and tags the volume like
//!   the server, and `listManaged` lists tagged volumes no server holds (a
//!   destroy cut off between the server and its volume) as instances of their
//!   own (`{ zone, volumeIds }`, no `serverId`), which `destroy` deletes.
//! - Windows is not offered: Scaleway's Windows images run no cloud-init or
//!   cloudbase-init, and their metadata user data is only readable from a
//!   privileged source port, which the images' own PowerShell module documents
//!   as unusable on Windows. Their one automation path is SSH, which Orquester
//!   does not use.
use async_trait::async_trait;
use futures::try_join;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxGpuInfo, BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer,
};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::entries;
use orq_boxes_providers_1::boxes::providers::http::{ProviderHttpError, ProviderMethod, ProviderRequest, provider_request};
use orq_boxes_providers_1::boxes::providers::price_tables::{
    SCALEWAY_BLOCK_EUR_PER_GB_HOUR, SCALEWAY_IPV4_EUR_PER_HOUR, eur_to_usd, round_usd,
};
use orq_boxes_providers_1::boxes::providers::vm_common::{
    BOX_TAG_KEY, ProviderInputError, RegionalSizeBase, abortable_delay, assert_kind, base_size_id, instance_ref, is_gpu_kind, is_managed_name,
    is_not_found, iso_or_null, items, managed_box_id, number, offers_by_regional_price, present, read, ref_string, require_credential, shown,
    sort_sizes, spread, validate_with,
};
use rt::abort::AbortSignal;
use rt::json::{get, get_str, truthy_opt};
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Scaleway";
const API: &str = "https://api.scaleway.com";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::LinuxGpu];
const PAGE_SIZE: i64 = 100;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// An Instance zone the API serves.
struct Zone {
    id: &'static str,
    label: &'static str,
    country: &'static str,
}
const ZONES: &[Zone] = &[
    Zone { id: "fr-par-1", label: "Paris 1", country: "FR" },
    Zone { id: "fr-par-2", label: "Paris 2", country: "FR" },
    Zone { id: "fr-par-3", label: "Paris 3", country: "FR" },
    Zone { id: "nl-ams-1", label: "Amsterdam 1", country: "NL" },
    Zone { id: "nl-ams-2", label: "Amsterdam 2", country: "NL" },
    Zone { id: "nl-ams-3", label: "Amsterdam 3", country: "NL" },
    Zone { id: "pl-waw-1", label: "Warsaw 1", country: "PL" },
    Zone { id: "pl-waw-2", label: "Warsaw 2", country: "PL" },
    Zone { id: "pl-waw-3", label: "Warsaw 3", country: "PL" },
    Zone { id: "it-mil-1", label: "Milan 1", country: "IT" },
];

/// Root volume sizes: GPU OS images carry the NVIDIA stack and CUDA containers need room.
const LINUX_ROOT_GB: i64 = 20;
const GPU_ROOT_GB: i64 = 100;

/// Marketplace image labels offered per kind, in display order; the first is the default.
const LINUX_IMAGES: &[&str] = &["ubuntu_noble", "ubuntu_resolute", "ubuntu_jammy", "debian_trixie", "debian_bookworm"];
/// GPU OS: Ubuntu 24.04 with the NVIDIA driver, Docker and the NVIDIA container toolkit.
const GPU_IMAGES: &[&str] = &["ubuntu_noble_gpu_os_13_nvidia", "ubuntu_noble"];

/// Deadline for destroy's wait until the server is gone and its volumes are detached.
const DESTROY_DEADLINE_MS: i64 = 10 * 60_000;
const POLL_INTERVAL_MS: i64 = 3_000;
/// Cleanup after a failed create runs on its own clock: the caller's signal may be what failed.
const CLEANUP_TIMEOUT_MS: i64 = 5 * 60_000;

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    Ok(IndexMap::from([("X-Auth-Token".to_owned(), require_credential(PROVIDER, credentials, "secretKey", "Secret key")?)]))
}

fn is_uuid(value: &str) -> bool {
    rt::re!("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", "i").test(value)
}

fn project_id(credentials: &ProviderCredentials) -> Result<String> {
    let value = require_credential(PROVIDER, credentials, "projectId", "Project ID")?;
    if !is_uuid(&value) {
        return Err(ProviderInputError::new(PROVIDER, "Project ID must be a UUID (Project settings → Project ID)").into());
    }
    Ok(value)
}

fn zone_url(zone: &str, path: &str) -> String {
    format!("{API}/instance/v1/zones/{}{path}", encode_uri_component(zone))
}

fn server_url(zone: &str, server_id: &str, rest: &str) -> String {
    zone_url(zone, &format!("/servers/{}{rest}", encode_uri_component(server_id)))
}

fn assert_zone(zone: &str) -> Result<()> {
    if ZONES.iter().any(|entry| entry.id == zone) { Ok(()) } else { Err(ProviderInputError::new(PROVIDER, format!("unknown zone {zone}")).into()) }
}

/// Every page of a paged endpoint. The Instance API takes `per_page` and reports the total in `X-Total-Count`; the Marketplace API
/// takes `page_size` and reports `total_count` in the body. `merge` adds one page's body and returns how many items it held.
async fn for_each_page(
    credentials: &ProviderCredentials,
    url: &str,
    options: &ProviderCallOptions,
    mut merge: impl FnMut(&Value) -> Result<usize>,
) -> Result<()> {
    let page_sized = url.starts_with(&format!("{API}/marketplace/")) || url.starts_with(&format!("{API}/block/"));
    let size_param = if page_sized { "page_size" } else { "per_page" };
    let separator = if url.contains('?') { "&" } else { "?" };
    let mut seen = 0;
    let mut page = 1;
    loop {
        let request = ProviderRequest {
            url: format!("{url}{separator}page={page}&{size_param}={PAGE_SIZE}"),
            headers: headers(credentials)?,
            ..Default::default()
        };
        let response = provider_request(PROVIDER, request, options).await?;
        let count = merge(&response.data)?;
        seen += count;
        let total = match response.headers.get("x-total-count") {
            Some(header) => rt::num::number(header),
            None => number(response.data.get("total_count")),
        };
        if count == 0 || !total.is_finite() || seen as f64 >= total {
            return Ok(());
        }
        page += 1;
    }
}

/// Every page's `data[key] ?? []`.
async fn list_pages(credentials: &ProviderCredentials, url: &str, key: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    for_each_page(credentials, url, options, |data| {
        let page = spread(read(data, &[key])?)?;
        let count = page.len();
        all.extend(page);
        Ok(count)
    })
    .await?;
    Ok(all)
}

/// A zone's server types (the API returns them as a map keyed by commercial type).
async fn server_types(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> Result<IndexMap<String, Value>> {
    let mut types = IndexMap::new();
    for_each_page(credentials, &zone_url(zone, "/products/servers"), options, |data| {
        let servers = entries(read(data, &["servers"])?);
        let count = servers.len();
        types.extend(servers.into_iter().map(|(name, server_type)| (name, server_type.clone())));
        Ok(count)
    })
    .await?;
    Ok(types)
}

/// A zone's stock level per server type (`available`, `scarce`, `shortage`).
async fn availability(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> Result<IndexMap<String, Option<String>>> {
    let mut levels = IndexMap::new();
    for_each_page(credentials, &zone_url(zone, "/products/servers/availability"), options, |data| {
        let servers = entries(read(data, &["servers"])?);
        let count = servers.len();
        levels.extend(servers.into_iter().map(|(name, entry)| (name, get_str(entry, &["availability"]).map(str::to_owned))));
        Ok(count)
    })
    .await?;
    Ok(levels)
}

async fn list_servers(credentials: &ProviderCredentials, zone: &str, query: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    list_pages(credentials, &zone_url(zone, &format!("/servers?{query}")), "servers", options).await
}

/// Server types a kind may use: GPU types only for linux-gpu, never the `-WIN` licence types.
fn type_fits(name: &str, server_type: &Value, kind: BoxKind) -> bool {
    if truthy_opt(server_type.get("end_of_service")) || name.ends_with("-WIN") {
        return false;
    }
    if get(server_type, &["capabilities", "block_storage"]) == Some(&Value::Bool(false)) {
        return false;
    }
    if !matches!(get_str(server_type, &["arch"]), Some("x86_64" | "arm64")) {
        return false;
    }
    let gpu = number(server_type.get("gpu")) > 0.0;
    is_gpu_kind(kind) == gpu
}

fn root_gb(kind: BoxKind) -> i64 {
    if is_gpu_kind(kind) { GPU_ROOT_GB } else { LINUX_ROOT_GB }
}

/// Server plus its root block volume and public IPv4, EUR → USD.
fn hourly_usd(server_type: &Value, kind: BoxKind) -> f64 {
    let eur = number(server_type.get("hourly_price")) + root_gb(kind) as f64 * SCALEWAY_BLOCK_EUR_PER_GB_HOUR + SCALEWAY_IPV4_EUR_PER_HOUR;
    round_usd(eur_to_usd(eur))
}

fn gib(bytes: f64) -> f64 {
    rt::num::round(bytes / GIB * 10.0) / 10.0
}

/// `type.gpu_info` and `type.gpu`, when both are there.
fn gpu_of(server_type: &Value) -> Option<(&Value, &Value)> {
    let there = |key: &str| server_type.get(key).filter(|value| rt::json::truthy(value));
    there("gpu_info").zip(there("gpu"))
}

fn size_label(name: &str, server_type: &Value) -> String {
    let arch = if server_type["arch"] == "arm64" { "Arm64" } else { "x86" };
    let gpu = gpu_of(server_type).map_or_else(String::new, |(info, count)| format!(", {}× {}", shown(Some(count)), shown(info.get("gpu_name"))));
    let ram = rt::num::to_string(gib(number(server_type.get("ram"))));
    format!("{name} — {} vCPU ({arch}), {ram} GB{gpu}", shown(server_type.get("ncpus")))
}

fn map_state(state: Option<&Value>) -> ProviderInstanceState {
    match state.and_then(Value::as_str) {
        Some("running") => ProviderInstanceState::Running,
        Some("starting" | "locked") => ProviderInstanceState::Pending,
        Some("stopping" | "stopped" | "stopped in place") => ProviderInstanceState::Stopped,
        // `locked` (a Scaleway hold) and unknown states are transient: Scaleway has no failure state.
        _ => ProviderInstanceState::Pending,
    }
}

fn public_ip(server: &Value) -> Option<String> {
    let ips = server.get("public_ips").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let address = |ip: &Value| get_str(ip, &["address"]).map(str::to_owned);
    ips.iter()
        .find(|ip| ip["family"] == "inet")
        .and_then(address)
        .or_else(|| ips.first().and_then(address))
        .or_else(|| server.get("public_ip").and_then(address))
}

fn block_volume_ids(server: &Value) -> Vec<String> {
    entries(server.get("volumes"))
        .into_iter()
        .filter(|(_, volume)| volume["volume_type"] == "sbs_volume")
        .map(|(_, volume)| shown(volume.get("id")))
        .collect()
}

fn box_id_from_tags(tags: &[Value]) -> Option<&str> {
    tags.iter().filter_map(Value::as_str).find_map(|tag| tag.strip_prefix(BOX_TAG_KEY)?.strip_prefix('='))
}

fn has_box_tag(tags: &[Value]) -> bool {
    tags.iter().any(|tag| tag == BOX_TAG_KEY)
}

fn ref_volume_ids(ref_: &ProviderInstanceRef) -> Vec<String> {
    let ids = ref_.get("volumeIds").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    ids.iter().filter_map(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned).collect()
}

/// The zone's image id for a marketplace label and server type: the local image built for Block Storage boot volumes that lists the
/// type as compatible.
async fn resolve_image(
    credentials: &ProviderCredentials,
    zone: &str,
    commercial_type: &str,
    image: &str,
    options: &ProviderCallOptions,
) -> Result<String> {
    if is_uuid(image) {
        return Ok(image.to_owned());
    }
    let query = format!("image_label={}&zone={}&type=instance_sbs", encode_uri_component(image), encode_uri_component(zone));
    let candidates = list_pages(credentials, &format!("{API}/marketplace/v2/local-images?{query}"), "local_images", options).await?;
    for entry in &candidates {
        let types = items(read(entry, &["compatible_commercial_types"])?, "entry.compatible_commercial_types.includes")?;
        if types.iter().any(|name| name == commercial_type) {
            return Ok(shown(entry.get("id")));
        }
    }
    Err(ProviderInputError::new(PROVIDER, format!("image {image} is not available for {commercial_type} in {zone}")).into())
}

async fn get_server(credentials: &ProviderCredentials, zone: &str, server_id: &str, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let request = ProviderRequest { url: server_url(zone, server_id, ""), headers: headers(credentials)?, ..Default::default() };
    match provider_request(PROVIDER, request, options).await {
        Ok(response) => Ok(present(read(&response.data, &["server"])?).cloned()),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn block_volume_url(zone: &str, volume_id: &str) -> String {
    format!("{API}/block/v1/zones/{}/volumes/{}", encode_uri_component(zone), encode_uri_component(volume_id))
}

/// The ref's volumes that still exist (each one bills).
async fn remaining_volumes(
    credentials: &ProviderCredentials,
    zone: &str,
    volume_ids: Vec<String>,
    options: &ProviderCallOptions,
) -> Result<Vec<String>> {
    let mut remaining = Vec::new();
    for volume_id in volume_ids {
        let request = ProviderRequest {
            url: block_volume_url(zone, &volume_id),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        if provider_request(PROVIDER, request, options).await?.status != 404 {
            remaining.push(volume_id);
        }
    }
    Ok(remaining)
}

/// `volume.tags ?? []`.
fn volume_tags(volume: &Value) -> &[Value] {
    volume.get("tags").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Tagged volumes in a zone that no server holds: leftovers of a destroy cut off before its volume went.
async fn loose_volumes(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let query = format!("project_id={}&tags={}", encode_uri_component(&project_id(credentials)?), encode_uri_component(BOX_TAG_KEY));
    let url = format!("{API}/block/v1/zones/{}/volumes?{query}", encode_uri_component(zone));
    let mut volumes = list_pages(credentials, &url, "volumes", options).await?;
    volumes.retain(|volume| {
        has_box_tag(volume_tags(volume))
            && volume.get("references").and_then(Value::as_array).is_none_or(Vec::is_empty)
            && !matches!(get_str(volume, &["status"]), Some("in_use" | "deleting" | "deleted"))
    });
    Ok(volumes)
}

/// Delete a block volume once it is detached; 404 means it is already gone.
async fn delete_block_volume(
    credentials: &ProviderCredentials,
    zone: &str,
    volume_id: &str,
    deadline: i64,
    options: &ProviderCallOptions,
) -> Result<()> {
    loop {
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: block_volume_url(zone, volume_id),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        let Err(error) = provider_request(PROVIDER, request, options).await else { return Ok(()) };
        // A volume still `in_use` (the detach trails the server's deletion) is refused; wait for it.
        let in_use = error.downcast_ref::<ProviderHttpError>().is_some_and(|error| matches!(error.status, 400 | 409 | 412));
        if !in_use || rt::time::now_ms() >= deadline {
            return Err(error);
        }
        abortable_delay(POLL_INTERVAL_MS, &options.signal).await?;
    }
}

/// Remove the server and the block volumes it had. `terminate` works on a running server; a stopped one is deleted directly; a
/// server in transition is polled until it settles.
async fn destroy_server(
    credentials: &ProviderCredentials,
    zone: &str,
    server_id: &str,
    known_volume_ids: Vec<String>,
    options: &ProviderCallOptions,
) -> Result<()> {
    let deadline = rt::time::now_ms() + DESTROY_DEADLINE_MS;
    let mut volume_ids: IndexSet<String> = known_volume_ids.into_iter().collect();
    let action = async |name: &str| {
        let request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: server_url(zone, server_id, "/action"),
            headers: headers(credentials)?,
            body: Some(json!({ "action": name })),
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request(PROVIDER, request, options).await
    };
    let mut requested = false;
    let mut powering_off = false;
    while let Some(server) = get_server(credentials, zone, server_id, options).await? {
        volume_ids.extend(block_volume_ids(&server));
        if !requested {
            let allows = |name: &str| server.get("allowed_actions").and_then(Value::as_array).is_some_and(|actions| actions.iter().any(|a| a == name));
            if allows("terminate") {
                action("terminate").await?;
                requested = true;
                continue;
            }
            // "Stopped in place" keeps its hypervisor slot and cannot be deleted; release it first.
            if server["state"] == "stopped in place" && !powering_off && allows("poweroff") {
                action("poweroff").await?;
                powering_off = true;
                continue;
            }
            if server["state"] == "stopped" {
                let request = ProviderRequest {
                    method: Some(ProviderMethod::Delete),
                    url: server_url(zone, server_id, ""),
                    headers: headers(credentials)?,
                    ok_statuses: vec![404],
                    ..Default::default()
                };
                provider_request(PROVIDER, request, options).await?;
                requested = true;
                continue;
            }
        }
        if rt::time::now_ms() >= deadline {
            return Err(Error::new(format!("{PROVIDER}: server {server_id} is still {} after 10 minutes", shown(server.get("state")))));
        }
        abortable_delay(POLL_INTERVAL_MS, &options.signal).await?;
    }
    for volume_id in &volume_ids {
        delete_block_volume(credentials, zone, volume_id, deadline, options).await?;
    }
    Ok(())
}

/// What a zone sells: its types and their stock levels, read side by side.
struct Catalog {
    zone: &'static str,
    types: IndexMap<String, Value>,
    levels: IndexMap<String, Option<String>>,
}

async fn catalog(credentials: ProviderCredentials, zone: &'static str, options: ProviderCallOptions) -> Result<Rc<Catalog>> {
    let types = {
        let (credentials, options) = (credentials.clone(), options.clone());
        rt::spawn(async move { server_types(&credentials, zone, &options).await })
    };
    let levels = rt::spawn(async move { availability(&credentials, zone, &options).await });
    let (types, levels) = try_join!(types, levels)?;
    Ok(Rc::new(Catalog { zone, types, levels }))
}

/// A zone's marked servers and loose volumes.
#[derive(Clone)]
struct ZoneInstances {
    zone: &'static str,
    servers: Vec<Value>,
    volumes: Vec<Value>,
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "secretKey".into(),
            label: "Secret key".into(),
            secret: true,
            placeholder: Some("xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx".into()),
            help: Some(
                "IAM → API keys → Generate an API key, and copy the secret key (shown once). The key's user or application needs a policy with InstancesFullAccess and BlockStorageFullAccess on the Project."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "projectId".into(),
            label: "Project ID".into(),
            secret: false,
            placeholder: Some("xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx".into()),
            help: Some(
                "Project settings → Project ID of the Project boxes are created in."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`scaleway_adapter`].
struct ScalewayAdapter;

/// TS `scalewayAdapter`. It holds no state.
pub fn scaleway_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ScalewayAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ScalewayAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Scaleway
    }
    fn label(&self) -> &str {
        "Scaleway"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.scaleway.com/en/virtual-instances/"
    }
    fn credentials_url(&self) -> &str {
        "https://console.scaleway.com/iam/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Scaleway asks for an identity check before most Instance types and every GPU type can be used; after it an account may run one L4-1-24G or L40S-1-48G, while H100 and multi-GPU types need a quota increase from Scaleway support.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let project = project_id(credentials)?;
            let request = ProviderRequest {
                url: zone_url("fr-par-1", &format!("/servers?project={}&per_page=1", encode_uri_component(&project))),
                headers: headers(credentials)?,
                ..Default::default()
            };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let catalogs = rt::promise::all(ZONES.iter().map(|zone| catalog(credentials.clone(), zone.id, options.clone())).collect::<Vec<_>>());
        let images = {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move { list_pages(&credentials, &format!("{API}/marketplace/v2/images?arch=x86_64"), "images", &options).await }
        };
        let (catalogs, images) = try_join!(rt::spawn(catalogs), rt::spawn(images))?;

        // Per type: the price in each zone that stocks it, and one representative definition.
        let mut by_type: IndexMap<&str, (&Value, IndexMap<String, Option<f64>>)> = IndexMap::new();
        for Catalog { zone, types, levels } in catalogs.iter().map(Rc::as_ref) {
            for (name, server_type) in types {
                if !type_fits(name, server_type, kind) || levels.get(name).and_then(Option::as_deref) == Some("shortage") {
                    continue;
                }
                let (_, prices) = by_type.entry(name).or_insert_with(|| (server_type, IndexMap::new()));
                prices.insert((*zone).to_owned(), Some(hourly_usd(server_type, kind)));
            }
        }

        let mut sizes: Vec<BoxSizeOffer> = Vec::new();
        let mut used_zones: HashSet<&str> = HashSet::new();
        for (name, (server_type, prices)) in &by_type {
            used_zones.extend(prices.keys().map(String::as_str));
            let gpu = gpu_of(server_type).map(|(info, count)| BoxGpuInfo {
                model: shown(info.get("gpu_name")),
                count: number(Some(count)) as i64,
                vram_gb: Some(rt::num::round(number(info.get("gpu_memory")) / GIB)),
            });
            let base = RegionalSizeBase {
                label: size_label(name, server_type),
                vcpu: number(server_type.get("ncpus")),
                ram_gb: gib(number(server_type.get("ram"))),
                disk_gb: Some(root_gb(kind) as f64),
                gpu,
            };
            sizes.extend(offers_by_regional_price(&base, name, prices));
        }

        let regions = ZONES
            .iter()
            .filter(|zone| used_zones.contains(zone.id))
            .map(|zone| BoxRegionOffer {
                id: zone.id.to_owned(),
                label: format!("{} ({})", zone.label, zone.id),
                country: Some(zone.country.to_owned()),
            })
            .collect();

        let wanted = if is_gpu_kind(kind) { GPU_IMAGES } else { LINUX_IMAGES };
        let image_offers = wanted
            .iter()
            .filter_map(|label| images.iter().find(|entry| entry["label"] == *label).map(|image| (label, image)))
            .map(|(label, image)| BoxImageOffer { id: (*label).to_owned(), label: shown(image.get("name")) })
            .collect();

        Ok(ProviderOffers { sizes: sort_sizes(sizes), regions, images: image_offers, price_source: BoxPriceSource::Table })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        assert_zone(&request.region)?;
        let auth = headers(credentials)?;
        let project = project_id(credentials)?;
        let zone = request.region.as_str();
        let commercial_type = base_size_id(&request.size);
        let label = request.image.as_deref().unwrap_or(if is_gpu_kind(request.kind) { GPU_IMAGES[0] } else { LINUX_IMAGES[0] });

        // Reads that can fail happen before anything billable exists; the price may stay unknown.
        let server_type = match server_types(credentials, zone, options).await {
            Ok(mut types) => types.swap_remove(commercial_type),
            Err(error) if options.signal.aborted() => return Err(error),
            Err(_) => None,
        };
        let image_id = resolve_image(credentials, zone, commercial_type, label, options).await?;
        let tags: Vec<String> =
            std::iter::once(BOX_TAG_KEY.to_owned()).chain(request.tags.iter().map(|(key, value)| format!("{key}={value}"))).collect();

        let server_request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: zone_url(zone, "/servers"),
            headers: auth.clone(),
            attempts: Some(1),
            body: Some(json!({
                "name": request.name,
                "commercial_type": commercial_type,
                "image": image_id,
                "project": project,
                "tags": tags,
                "dynamic_ip_required": true,
                "volumes": { "0": { "size": root_gb(request.kind) * 1_000_000_000, "volume_type": "sbs_volume" } },
                "protected": false,
            })),
            ..Default::default()
        };
        let data = provider_request(PROVIDER, server_request, options).await?.data;
        let server = read(&data, &["server"])?;
        read(server, &["volumes"])?;
        let volume_ids = server.map(block_volume_ids).unwrap_or_default();
        let server_id = shown(server.and_then(|server| server.get("id")));

        let started = async {
            let mut headers = auth.clone();
            headers.insert("Content-Type".to_owned(), "text/plain".to_owned());
            let user_data = ProviderRequest {
                method: Some(ProviderMethod::Patch),
                url: server_url(zone, &server_id, "/user_data/cloud-init"),
                headers,
                body: Some(Value::String(request.bootstrap.cloud_init.clone())),
                ..Default::default()
            };
            provider_request(PROVIDER, user_data, options).await?;
            // The volume carries the box's marker too, so a volume left by a cut-off destroy is found.
            // Best effort: the record's ref names the volume either way.
            for volume_id in &volume_ids {
                let mark = ProviderRequest {
                    method: Some(ProviderMethod::Patch),
                    url: block_volume_url(zone, volume_id),
                    headers: auth.clone(),
                    body: Some(json!({ "name": request.name, "tags": tags })),
                    ..Default::default()
                };
                if let Err(error) = provider_request(PROVIDER, mark, options).await
                    && options.signal.aborted()
                {
                    return Err(error);
                }
            }
            let power_on = ProviderRequest {
                method: Some(ProviderMethod::Post),
                url: server_url(zone, &server_id, "/action"),
                headers: auth.clone(),
                body: Some(json!({ "action": "poweron" })),
                ..Default::default()
            };
            provider_request(PROVIDER, power_on, options).await
        };
        if let Err(error) = started.await {
            // The server never started: remove it and its volume. If that fails too, its tags let the reconciler find it.
            let cleanup = ProviderCallOptions { signal: AbortSignal::timeout(CLEANUP_TIMEOUT_MS) };
            let _ = destroy_server(credentials, zone, &server_id, volume_ids, &cleanup).await;
            return Err(error);
        }

        Ok(ProviderCreateResult {
            ref_: instance_ref([
                ("serverId", server.and_then(|server| server.get("id")).cloned()),
                ("zone", Some(zone.into())),
                ("volumeIds", Some(volume_ids.into())),
            ]),
            hourly_usd: server_type.map(|server_type| hourly_usd(&server_type, request.kind)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let zone = ref_string(PROVIDER, ref_, "zone")?;
        // A loose volume's ref (list_managed) has volumes only.
        let server = if !ref_.contains_key("serverId") && !ref_volume_ids(ref_).is_empty() {
            None
        } else {
            get_server(credentials, &zone, &ref_string(PROVIDER, ref_, "serverId")?, options).await?
        };
        let Some(server) = server else {
            // The server is gone; its block volumes bill until they are deleted (destroy does that).
            let remaining = remaining_volumes(credentials, &zone, ref_volume_ids(ref_), options).await?;
            let (state, detail) = if remaining.is_empty() {
                (ProviderInstanceState::Gone, "The server no longer exists in Scaleway".to_owned())
            } else {
                let detail = format!("The server is gone but its block volume {} remains in Scaleway", remaining.join(", "));
                (ProviderInstanceState::Error, detail)
            };
            return Ok(ProviderInstanceStatus { state, detail: Some(detail), public_ip: None, hourly_usd: None });
        };
        let state = map_state(server.get("state"));
        let reason = server.get("state_detail").filter(|detail| rt::json::truthy(detail));
        let reason = reason.map_or_else(String::new, |detail| format!(" ({})", shown(Some(detail))));
        Ok(ProviderInstanceStatus {
            state,
            detail: (state != ProviderInstanceState::Running)
                .then(|| format!("Scaleway reports the server {}{reason}", shown(server.get("state")))),
            public_ip: public_ip(&server),
            hourly_usd: None,
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let zone = ref_string(PROVIDER, ref_, "zone")?;
        let volume_ids = ref_volume_ids(ref_);
        if !ref_.contains_key("serverId") && !volume_ids.is_empty() {
            // A loose volume (list_managed): nothing holds it any more.
            let deadline = rt::time::now_ms() + DESTROY_DEADLINE_MS;
            for volume_id in &volume_ids {
                delete_block_volume(credentials, &zone, volume_id, deadline, options).await?;
            }
            return Ok(());
        }
        destroy_server(credentials, &zone, &ref_string(PROVIDER, ref_, "serverId")?, volume_ids, options).await
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let query: Rc<str> =
            format!("tags={}&project={}", encode_uri_component(BOX_TAG_KEY), encode_uri_component(&project_id(credentials)?)).into();
        let reads = ZONES.iter().map(|zone| {
            let (credentials, options, query) = (credentials.clone(), options.clone(), Rc::clone(&query));
            async move {
                Ok(ZoneInstances {
                    zone: zone.id,
                    servers: list_servers(&credentials, zone.id, &query, &options).await?,
                    volumes: loose_volumes(&credentials, zone.id, &options).await?,
                })
            }
        });
        let per_zone = rt::promise::all(reads).await?;
        let mut managed = Vec::new();
        for server in per_zone.iter().flat_map(|entry| &entry.servers) {
            let tags = items(read(server, &["tags"])?, "server.tags.includes")?;
            let name = shown(server.get("name"));
            if !has_box_tag(tags) && !is_managed_name(&name) {
                continue;
            }
            managed.push(ProviderManagedInstance {
                ref_: instance_ref([
                    ("serverId", server.get("id").cloned()),
                    ("zone", server.get("zone").cloned()),
                    ("volumeIds", Some(block_volume_ids(server).into())),
                ]),
                box_id: managed_box_id(box_id_from_tags(tags), &name),
                name,
                created_at: iso_or_null(server.get("creation_date"))?,
                state: map_state(server.get("state")),
            });
        }
        let held: HashSet<String> = managed.iter().flat_map(|server| ref_volume_ids(&server.ref_)).collect();
        for entry in &per_zone {
            for volume in entry.volumes.iter().filter(|volume| !held.contains(&shown(volume.get("id")))) {
                let name = shown(volume.get("name"));
                managed.push(ProviderManagedInstance {
                    ref_: instance_ref([
                        ("zone", Some(present(volume.get("zone")).cloned().unwrap_or_else(|| entry.zone.into()))),
                        ("volumeIds", Some(json!([volume.get("id")]))),
                    ]),
                    box_id: managed_box_id(box_id_from_tags(volume_tags(volume)), &name),
                    name,
                    created_at: iso_or_null(volume.get("created_at"))?,
                    // Billing with no server: a live record holding it is destroyed, an orphan swept.
                    state: ProviderInstanceState::Error,
                });
            }
        }
        Ok(managed)
    }
}

#[cfg(test)]
#[path = "scaleway_test.rs"]
mod scaleway_test;
