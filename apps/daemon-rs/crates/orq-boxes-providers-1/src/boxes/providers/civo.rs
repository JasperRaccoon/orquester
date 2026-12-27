//! Port of apps/daemon/src/boxes/providers/civo.ts
//!
//! Civo (https://www.civo.com/api). Linux boxes only.
//!
//! - Auth: the account API key as a bearer token. Every resource lives in a
//!   region, passed as `region` (query string for reads and deletes, body for
//!   the create).
//! - Prices: `/v2/sizes` has none; the hourly list prices come from
//!   price-tables.ts, matched by size family and vCPU/RAM.
//! - Marker: tags `orquester-box` and `orquester-box=<boxId>` (the create
//!   takes them as one space-separated string); the hostname is the instance
//!   name. Instances are listed per region and filtered here.
//! - Bootstrap: Civo's `script` is a shell script written to
//!   `/usr/local/bin/civo-user-init-script` and run as root at the end of
//!   cloud-init, so it carries `posix_script`, not cloud-config YAML.
//! - Network: the region's default network and default firewall (open to
//!   all); `public_ip: "create"` assigns an ephemeral public IPv4 that Civo
//!   releases with the instance. The root password Civo generates when no SSH
//!   key is given is dropped (no one logs in).
//! - Disk image ids differ per region, so offers name images by their name
//!   (`ubuntu-noble`…) and create resolves the id in the chosen region.
//! - Errors come as `{ code, reason, details? }`; the reason is the message.
use super::gpu_common::object;
use super::http::{ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, provider_request};
use super::price_tables::{CIVO_INSTANCE_HOURLY_USD, CivoInstanceFamily, round_usd};
use super::vm_common::{
    BOX_TAG_KEY, ProviderInputError, assert_kind, finite, instance_ref, is_managed_name, iso_or_null, items, managed_box_id, mb_to_gb, number,
    present, read, ref_string, require_credential, shown, sort_sizes, spread, text, validate_with,
};
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::json::{get as field, truthy_opt};
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Civo";
const API: &str = "https://api.civo.com/v2";

const KINDS: &[BoxKind] = &[BoxKind::Linux];
const PAGE_SIZE: i64 = 100;
const LINUX_MIN_RAM_MB: f64 = 1024.0;
/// The image create picks when none was chosen: Ubuntu 24.04 LTS, whatever Civo names it (distribution, version).
const DEFAULT_DISTRIBUTION: (&str, &str) = ("ubuntu", "24.04");
const INITIAL_USER: &str = "civo";

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let key = require_credential(PROVIDER, credentials, "apiKey", "API key")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {key}"))]))
}

/// Civo's `{ code, reason, details }` (or `{ result }`) as one line, or `None` for other bodies.
fn error_reason(body: &Value) -> Option<String> {
    let part = |key: &str| body.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
    if let Some(reason) = part("reason") {
        let details = part("details").map_or_else(String::new, |details| format!(", {details}"));
        return Some(rt::str16::slice(&format!("{reason}{details}"), 0, 300).into_owned());
    }
    part("result").map(|result| result.replace('_', " "))
}

/// [`provider_request`] with Civo's error reason as the message.
async fn civo_request(request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    provider_request(PROVIDER, request, options).await.map_err(|error| {
        let Some(http) = error.downcast_ref::<ProviderHttpError>() else { return error };
        match error_reason(&http.body) {
            Some(reason) => ProviderHttpError::new(PROVIDER, http.status, format!("{PROVIDER}: {reason}"), http.body.clone()).into(),
            None => error,
        }
    })
}

/// A missing instance: HTTP 404, or Civo's own not-found code under another status.
fn is_instance_not_found(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| {
        error.status == 404 || error.body.get("code").is_some_and(|code| code == "database_instance_not_found")
    })
}

async fn get(credentials: &ProviderCredentials, path: &str, options: &ProviderCallOptions) -> Result<Value> {
    let request = ProviderRequest { url: format!("{API}{path}"), headers: headers(credentials)?, ..Default::default() };
    Ok(civo_request(request, options).await?.data)
}

fn q(region: &str) -> String {
    format!("region={}", encode_uri_component(region))
}

fn map_state(status: Option<&Value>) -> Result<ProviderInstanceState> {
    Ok(match text(status, "status.toUpperCase")?.to_uppercase().as_str() {
        "ACTIVE" => ProviderInstanceState::Running,
        "BUILDING" | "BUILD" | "BUILD_PENDING" | "PENDING" | "STARTING" | "REBOOTING" | "HARD_REBOOTING" | "REBUILDING" | "RESIZING"
        | "MIGRATING" | "RESTORING" => ProviderInstanceState::Pending,
        "SHUTOFF" | "STOPPED" | "STOPPING" | "SHUTTING_DOWN" => ProviderInstanceState::Stopped,
        "DELETING" | "DELETED" => ProviderInstanceState::Gone,
        "FAILED" | "ERROR" | "ERRORED" => ProviderInstanceState::Error,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    })
}

/// `g3.small` → standard, `g4c.large` → CPU-optimised, `g4m.*` → RAM-optimised, `g4p.*` → performance.
fn size_family(name: &str) -> CivoInstanceFamily {
    match rt::re!(r"^g\d+([a-z])?\.").exec(name).and_then(|found| found.get(1)) {
        Some("c") => CivoInstanceFamily::Cpu,
        Some("m") => CivoInstanceFamily::Ram,
        Some("p") => CivoInstanceFamily::Performance,
        _ => CivoInstanceFamily::Standard,
    }
}

fn size_hourly(size: &Value) -> Option<f64> {
    let family = size_family(&shown(size.get("name")));
    let ram_gb = number(size.get("ram_mb")) / 1024.0;
    let vcpu = finite(size.get("cpu_cores"));
    let entry = CIVO_INSTANCE_HOURLY_USD.iter().find(|row| row.family == family && Some(row.vcpu) == vcpu && row.ram_gb == ram_gb);
    entry.map(|entry| round_usd(entry.hourly_usd))
}

fn size_fits(size: &Value) -> Result<bool> {
    let has_gpus = number(size.get("gpu_count")) > 0.0;
    Ok(text(read(size, &["type"])?, "size.type.toLowerCase")?.to_lowercase() == "instance"
        && size.get("selectable") != Some(&Value::Bool(false))
        && !has_gpus
        && number(size.get("ram_mb")) >= LINUX_MIN_RAM_MB)
}

/// `region.features?.iaas !== false`.
fn has_iaas(region: &Value) -> bool {
    field(region, &["features", "iaas"]) != Some(&Value::Bool(false))
}

fn open_regions(regions: &[Value]) -> Vec<&Value> {
    regions.iter().filter(|region| has_iaas(region) && !truthy_opt(region.get("out_of_capacity"))).collect()
}

fn country(region: &Value) -> Option<String> {
    let code = region.get("country")?.as_str().filter(|code| !code.is_empty())?.to_uppercase();
    Some(if code == "UK" { "GB".into() } else { code })
}

fn is_text(value: &Value, key: &str, expected: &str) -> bool {
    value.get(key).and_then(Value::as_str) == Some(expected)
}

fn is_default_image(image: &Value) -> bool {
    is_text(image, "distribution", DEFAULT_DISTRIBUTION.0) && is_text(image, "version", DEFAULT_DISTRIBUTION.1)
}

/// `image`: one of [`linux_images`].
fn image_label(image: &Value) -> String {
    if let Some(label) = image.get("label").and_then(Value::as_str).filter(|label| !label.is_empty()) {
        return label.to_owned();
    }
    let distribution = shown(image.get("distribution"));
    let version = shown(image.get("version"));
    let lts = if distribution == "ubuntu" && rt::re!(r"^\d\d\.04$").test(&version) { " LTS" } else { "" };
    format!("{}{} {version}{lts}", rt::str16::char_at(&distribution, 0).to_uppercase(), rt::str16::slice_from(&distribution, 1))
}

fn linux_images(images: &[Value]) -> Vec<&Value> {
    let linux = |image: &&Value| is_text(image, "distribution", "ubuntu") || is_text(image, "distribution", "debian");
    images.iter().filter(|image| is_text(image, "state", "available")).filter(linux).collect()
}

/// The disk image id in `region` for an offered image name (or an id passed through).
async fn resolve_image_id(credentials: &ProviderCredentials, request: &ProviderCreateRequest, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let images = get(credentials, &format!("/disk_images?{}", q(&request.region)), options).await?;
    let mut available = items(Some(&images), "images.filter")?.iter().filter(|image| is_text(image, "state", "available"));
    let found = match request.image.as_deref().filter(|image| !image.is_empty()) {
        Some(wanted) => available.find(|image| is_text(image, "name", wanted) || is_text(image, "id", wanted)),
        None => available.find(|image| is_default_image(image)),
    };
    let Some(found) = found else {
        let wanted = request.image.as_deref().unwrap_or("for Ubuntu 24.04");
        return Err(ProviderInputError::new(PROVIDER, format!("no disk image {wanted} in {}", request.region)).into());
    };
    Ok(found.get("id").cloned())
}

async fn default_network_id(credentials: &ProviderCredentials, region: &str, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let networks = get(credentials, &format!("/networks?{}", q(region)), options).await?;
    match items(Some(&networks), "networks.find")?.iter().find(|entry| truthy_opt(entry.get("default"))) {
        Some(network) => Ok(network.get("id").cloned()),
        None => Err(ProviderInputError::new(PROVIDER, format!("no default network in {region}")).into()),
    }
}

fn tags_for(request: &ProviderCreateRequest) -> String {
    let tags = request.tags.iter().map(|(key, value)| format!("{key}={value}"));
    std::iter::once(BOX_TAG_KEY.to_owned()).chain(tags).collect::<Vec<_>>().join(" ")
}

fn box_id_from_tags(tags: Option<&Value>) -> Option<&str> {
    let tags = tags?.as_array()?;
    tags.iter().filter_map(Value::as_str).find_map(|tag| tag.strip_prefix(BOX_TAG_KEY)?.strip_prefix('='))
}

async fn list_instances(credentials: &ProviderCredentials, region: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut page = 1;
    loop {
        let data = get(credentials, &format!("/instances?{}&page={page}&per_page={PAGE_SIZE}", q(region)), options).await?;
        items.extend(spread(read(&data, &["items"])?)?);
        if f64::from(page) >= present(data.get("pages")).map_or(1.0, |pages| number(Some(pages))) {
            return Ok(items);
        }
        page += 1;
    }
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("In the Civo dashboard open Settings → Profile → Security and copy the API key (regenerate it there if it leaks).".into()),
        optional: None,
    }]
});

/// Civo: [`civo_adapter`].
struct CivoAdapter;

/// TS `civoAdapter`. It holds no state.
pub fn civo_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(CivoAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for CivoAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Civo
    }
    fn label(&self) -> &str {
        "Civo"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.civo.com"
    }
    fn credentials_url(&self) -> &str {
        "https://dashboard.civo.com/security"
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
        validate_with(options, get(credentials, "/instances?page=1&per_page=1", options)).await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let reading = |path: &'static str| {
            let (credentials, options) = (credentials.clone(), options.clone());
            rt::spawn(async move { get(&credentials, path, &options).await })
        };
        let (regions, sizes) = try_join!(reading("/regions"), reading("/sizes"))?;
        let open = open_regions(items(Some(&regions), "regions.filter")?);
        // Image names are the same in every region; the account's default region is asked for them.
        let image_region = open.iter().find(|region| truthy_opt(region.get("default"))).or(open.first());
        let images = match image_region {
            Some(region) => get(credentials, &format!("/disk_images?{}", q(&shown(region.get("code")))), options).await?,
            None => Value::Array(Vec::new()),
        };

        let mut size_offers = Vec::new();
        for size in items(Some(&sizes), "sizes.filter")? {
            if !size_fits(size)? {
                continue;
            }
            let ram_gb = mb_to_gb(number(size.get("ram_mb")));
            let name = shown(size.get("name"));
            size_offers.push(BoxSizeOffer {
                label: format!(
                    "{name} — {}, {} vCPU, {} GB",
                    shown(size.get("nice_name")),
                    shown(size.get("cpu_cores")),
                    rt::num::to_string(ram_gb)
                ),
                id: name,
                vcpu: number(size.get("cpu_cores")),
                ram_gb,
                disk_gb: finite(size.get("disk_gb")),
                gpu: None,
                hourly_usd: size_hourly(size),
                // Civo does not say which sizes each region sells: every open region.
                regions: Vec::new(),
            });
        }
        let region_offers = open
            .iter()
            .map(|region| {
                let code = shown(region.get("code"));
                BoxRegionOffer { label: format!("{} ({code})", shown(region.get("name"))), id: code, country: country(region) }
            })
            .collect();
        let linux = linux_images(items(Some(&images), "images.filter")?);
        let mut seen: HashSet<String> = HashSet::new();
        let mut image_offers = Vec::new();
        for image in &linux {
            let name = shown(image.get("name"));
            if !seen.insert(name.clone()) {
                continue;
            }
            image_offers.push(BoxImageOffer { id: name, label: image_label(image) });
        }
        let default_name = linux.iter().find(|image| is_default_image(image)).map(|image| shown(image.get("name")));
        rt::sort::sort_by(&mut image_offers, |a, b| {
            if Some(&a.id) == default_name.as_ref() {
                Ordering::Less
            } else if Some(&b.id) == default_name.as_ref() {
                Ordering::Greater
            } else {
                rt::intl::locale_compare(&b.label, &a.label)
            }
        });
        Ok(ProviderOffers { sizes: sort_sizes(size_offers), regions: region_offers, images: image_offers, price_source: BoxPriceSource::Table })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        // Every read happens before the create: the image id and network for the region, and the price.
        let template_id = resolve_image_id(credentials, request, options).await?;
        let network_id = default_network_id(credentials, &request.region, options).await?;
        let sizes = async {
            let sizes = get(credentials, "/sizes", options).await?;
            Ok::<_, Error>(items(Some(&sizes), "sizes.find")?.iter().find(|entry| is_text(entry, "name", &request.size)).cloned())
        };
        let size = match sizes.await {
            Err(error) if options.signal.aborted() => return Err(error),
            size => size.unwrap_or_default(),
        };

        let create = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/instances"),
            headers: headers(credentials)?,
            attempts: Some(1),
            body: Some(Value::Object(object([
                ("hostname", Some(json!(request.name))),
                ("size", Some(json!(request.size))),
                ("region", Some(json!(request.region))),
                ("count", Some(json!(1))),
                ("template_id", template_id),
                ("network_id", network_id),
                ("public_ip", Some(json!("create"))),
                ("initial_user", Some(json!(INITIAL_USER))),
                ("script", Some(json!(request.bootstrap.posix_script))),
                ("tags", Some(json!(tags_for(request)))),
            ]))),
            ..Default::default()
        };
        let data = civo_request(create, options).await?.data;
        // The response's initial_password is dropped: no one logs in.
        Ok(ProviderCreateResult {
            ref_: instance_ref([("instanceId", read(&data, &["id"])?.cloned()), ("region", Some(request.region.as_str().into()))]),
            hourly_usd: size.as_ref().and_then(size_hourly),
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
        let region = ref_string(PROVIDER, ref_, "region")?;
        let read_status = async {
            let instance = get(credentials, &format!("/instances/{}?{}", encode_uri_component(&instance_id), q(&region)), options).await?;
            let status = read(&instance, &["status"])?;
            let state = map_state(status)?;
            let ip = |key: &str| instance.get(key).and_then(Value::as_str).filter(|ip| !ip.is_empty());
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("Civo reports the instance {}", shown(status))),
                public_ip: ip("public_ip").or_else(|| ip("ipv6")).map(str::to_owned),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_instance_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The instance no longer exists in Civo".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let region = ref_string(PROVIDER, ref_, "region")?;
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/instances/{}?{}", encode_uri_component(&instance_id), q(&region)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        match civo_request(request, options).await {
            Err(error) if !is_instance_not_found(&error) => Err(error),
            _ => Ok(()),
        }
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let regions = get(credentials, "/regions", options).await?;
        let mut managed = Vec::new();
        // Regions out of capacity for new instances can still hold boxes.
        for region in items(Some(&regions), "(intermediate value).filter")?.iter().filter(|region| has_iaas(region)) {
            for instance in list_instances(credentials, &shown(region.get("code")), options).await? {
                let hostname = shown(read(&instance, &["hostname"])?);
                let tagged = field(&instance, &["tags"]).and_then(Value::as_array).is_some_and(|tags| tags.iter().any(|tag| tag == BOX_TAG_KEY));
                if !tagged && !is_managed_name(&hostname) {
                    continue;
                }
                managed.push(ProviderManagedInstance {
                    ref_: instance_ref([("instanceId", instance.get("id").cloned()), ("region", region.get("code").cloned())]),
                    box_id: managed_box_id(box_id_from_tags(instance.get("tags")), &hostname),
                    name: hostname,
                    created_at: iso_or_null(instance.get("created_at"))?,
                    state: map_state(instance.get("status"))?,
                });
            }
        }
        Ok(managed)
    }
}
