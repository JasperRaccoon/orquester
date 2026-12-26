//! Port of apps/daemon/src/boxes/providers/ovh.ts
//!
//! OVHcloud Public Cloud (https://eu.api.ovh.com/console/, `/cloud` section).
//! Linux, Linux + GPU, Windows and Windows + GPU boxes, billed hourly.
//!
//! - Auth: an application key/secret and a consumer key, signed per request
//!   (https://help.ovhcloud.com/csm/en-gb-api-getting-started-ovhcloud-api):
//!   `X-Ovh-Signature = "$1$" + sha1(AS+CK+METHOD+URL+BODY+TIMESTAMP joined by "+")`
//!   with the timestamp taken from the API's clock (`GET /auth/time`, once per
//!   adapter call). Three API endpoints: ovh-eu, ovh-ca, ovh-us.
//! - Prices: flavors carry `planCodes.hourly` (and, for third-generation Windows
//!   flavors, `planCodes.license`, a per-vCore licence); the unsigned public
//!   catalog `/order/catalog/public/cloud` prices them in 10⁻⁸ of the
//!   subsidiary's currency, before VAT (EUR for ovh-eu, CAD for ovh-ca, USD for
//!   ovh-us). Older `win-*` flavors include the licence in their own plan price.
//! - Flavors and images exist once per region with per-region ids: size ids are
//!   flavor names and image ids are image names, resolved to ids at create.
//! - Marker: instances carry no tags or metadata in this API, so the `orq-<boxId>`
//!   name is the marker.
//! - Bootstrap: raw (not base64) `userData` — cloud-init on Linux images,
//!   cloudbase-init `#ps1_sysnative` on Windows images. Linux images need an SSH
//!   key: one is registered per box under the box's name and deleted with it.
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
use orq_boxes_providers_1::boxes::providers::gpu_common::list;
use orq_boxes_providers_1::boxes::providers::http::{ProviderMethod, ProviderRequest, provider_request};
use orq_boxes_providers_1::boxes::providers::price_tables::{OVH_CAD_TO_USD, eur_to_usd, round_usd};
use orq_boxes_providers_1::boxes::providers::vm_common::{
    ProviderInputError, RegionalSizeBase, assert_kind, base_size_id, cloudbase_init_user_data, finite, instance_ref, is_gpu_kind, is_managed_name,
    is_not_found, is_windows_kind, iso_or_null, items, managed_box_id, number, offers_by_regional_price, optional_credential, present, read, ref_string,
    require_credential, shown, sort_sizes, text, validate_with,
};
use rt::abort::AbortSignal;
use rt::intl::{CollatorOptions, locale_compare_with};
use rt::json::{get, get_str, truthy_opt};
use rt::uri::encode_uri_component;
use rt::{Error, Promise, Result};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "OVHcloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::LinuxGpu, BoxKind::Windows, BoxKind::WindowsGpu];
const DEFAULT_LINUX_IMAGE: &str = "Ubuntu 24.04";
const DEFAULT_WINDOWS_IMAGE: &str = "Windows Server 2022 Standard (Desktop)";
/// The public catalog is several megabytes.
const CATALOG_TIMEOUT_MS: i64 = 60_000;

#[derive(Clone, Copy)]
struct OvhEndpoint {
    api: &'static str,
    /// The subsidiary whose public catalog prices this endpoint's accounts.
    subsidiary: &'static str,
}

/// Region name prefix, city, country; most specific first. Unknown regions keep their name.
const REGION_SITES: &[(&str, &str, &str)] = &[
    ("AP-SOUTHEAST-SIN", "Singapore", "SG"),
    ("AP-SOUTHEAST-SYD", "Sydney", "AU"),
    ("AP-SOUTH-MUM", "Mumbai", "IN"),
    ("CA-EAST-TOR", "Toronto", "CA"),
    ("EU-SOUTH-MIL", "Milan", "IT"),
    ("EU-WEST-PAR", "Paris", "FR"),
    ("US-EAST-VA", "Vint Hill", "US"),
    ("US-WEST-OR", "Hillsboro", "US"),
    ("GRA", "Gravelines", "FR"),
    ("SBG", "Strasbourg", "FR"),
    ("RBX", "Roubaix", "FR"),
    ("BHS", "Beauharnois", "CA"),
    ("WAW", "Warsaw", "PL"),
    ("SGP", "Singapore", "SG"),
    ("SYD", "Sydney", "AU"),
    ("DE", "Frankfurt", "DE"),
    ("UK", "London", "GB"),
];

/// Hourly USD (`None` when the currency is unknown) and GPU description of a catalog plan.
#[derive(Clone, Debug)]
struct OvhPlan {
    usd: Option<f64>,
    gpu: Option<BoxGpuInfo>,
}
/// Catalog plan code → [`OvhPlan`].
type OvhPrices = IndexMap<String, OvhPlan>;

/// What [`ovh_signature`] signs.
#[derive(Clone, Copy, Debug)]
pub struct OvhSignatureInput<'a> {
    pub application_secret: &'a str,
    pub consumer_key: &'a str,
    pub method: &'a str,
    /// The full URL, query included.
    pub url: &'a str,
    /// Exactly as sent; `""` without one.
    pub body: &'a str,
    pub timestamp: &'a str,
}

/// The `X-Ovh-Signature` header: `$1$` + hex SHA-1 of the application secret, consumer key, method, URL, body and timestamp, joined
/// by `+`.
pub fn ovh_signature(input: OvhSignatureInput<'_>) -> String {
    let payload = [input.application_secret, input.consumer_key, input.method, input.url, input.body, input.timestamp].join("+");
    format!("$1${}", rt::crypto::sha1().update(payload).digest_hex())
}

fn endpoint_for(credentials: &ProviderCredentials) -> Result<OvhEndpoint> {
    match optional_credential(credentials, "endpoint").map(|id| id.to_lowercase()).as_deref().unwrap_or("ovh-eu") {
        "ovh-eu" => Ok(OvhEndpoint { api: "https://eu.api.ovh.com/1.0", subsidiary: "FR" }),
        "ovh-ca" => Ok(OvhEndpoint { api: "https://ca.api.ovh.com/1.0", subsidiary: "CA" }),
        "ovh-us" => Ok(OvhEndpoint { api: "https://api.us.ovhcloud.com/1.0", subsidiary: "US" }),
        _ => Err(ProviderInputError::new(PROVIDER, "API endpoint must be ovh-eu, ovh-ca or ovh-us").into()),
    }
}

/// `OvhCall { path, ..Default::default() }` is a GET.
#[derive(Clone, Default)]
struct OvhCall {
    method: Option<ProviderMethod>,
    /// Path below the endpoint's `/1.0`, query included.
    path: String,
    body: Option<Value>,
    ok_statuses: Vec<u16>,
    attempts: Option<u32>,
}

/// Signs every request with the API's clock, read once by [`connect`].
#[derive(Clone)]
struct OvhClient {
    endpoint: OvhEndpoint,
    application_key: String,
    application_secret: String,
    consumer_key: String,
    /// Seconds the API's clock is ahead of this one.
    delta: i64,
    options: ProviderCallOptions,
}

fn now_seconds() -> i64 {
    rt::time::now_ms().div_euclid(1000)
}

/// Check the credentials are present, read the API clock once, and return a client that signs every request with it. Retries inside
/// `provider_request` reuse the signed timestamp, which stays within OVH's accepted drift.
async fn connect(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OvhClient> {
    let endpoint = endpoint_for(credentials)?;
    let application_key = require_credential(PROVIDER, credentials, "applicationKey", "Application key")?;
    let application_secret = require_credential(PROVIDER, credentials, "applicationSecret", "Application secret")?;
    let consumer_key = require_credential(PROVIDER, credentials, "consumerKey", "Consumer key")?;

    let request = ProviderRequest { url: format!("{}/auth/time", endpoint.api), ..Default::default() };
    let server_time = number(Some(&provider_request(PROVIDER, request, options).await?.data));
    if !server_time.is_finite() {
        return Err(Error::new(format!("{PROVIDER}: /auth/time returned no timestamp")));
    }
    let delta = server_time.floor() as i64 - now_seconds();
    Ok(OvhClient { endpoint, application_key, application_secret, consumer_key, delta, options: options.clone() })
}

impl OvhClient {
    /// A signed call under `options`.
    async fn call_with(&self, request: OvhCall, options: &ProviderCallOptions) -> Result<Value> {
        let method = request.method.unwrap_or(ProviderMethod::Get);
        let url = format!("{}{}", self.endpoint.api, request.path);
        let body = request.body.as_ref().map(rt::json::stringify).unwrap_or_default();
        let timestamp = (now_seconds() + self.delta).to_string();
        let signature = ovh_signature(OvhSignatureInput {
            application_secret: &self.application_secret,
            consumer_key: &self.consumer_key,
            method: method.as_str(),
            url: &url,
            body: &body,
            timestamp: &timestamp,
        });
        let mut headers = IndexMap::from([
            ("X-Ovh-Application".to_owned(), self.application_key.clone()),
            ("X-Ovh-Consumer".to_owned(), self.consumer_key.clone()),
            ("X-Ovh-Timestamp".to_owned(), timestamp),
            ("X-Ovh-Signature".to_owned(), signature),
        ]);
        if !body.is_empty() {
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        }
        let request = ProviderRequest {
            method: Some(method),
            url,
            headers,
            // The exact string that was signed.
            body: Some(body).filter(|body| !body.is_empty()).map(Value::String),
            ok_statuses: request.ok_statuses,
            attempts: request.attempts,
            ..Default::default()
        };
        Ok(provider_request(PROVIDER, request, options).await?.data)
    }

    /// A signed call under the options the client was connected with.
    async fn call(&self, request: OvhCall) -> Result<Value> {
        self.call_with(request, &self.options).await
    }

    async fn get(&self, path: String) -> Result<Value> {
        self.call(OvhCall { path, ..Default::default() }).await
    }

    /// [`get`](Self::get) running on its own, for a `Promise.all`.
    fn getting(&self, path: String) -> Promise<Result<Value>> {
        let client = self.clone();
        rt::spawn(async move { client.get(path).await })
    }
}

/// The configured project, or the account's only one.
async fn resolve_project(client: &OvhClient, credentials: &ProviderCredentials) -> Result<String> {
    if let Some(configured) = optional_credential(credentials, "projectId") {
        return Ok(configured);
    }
    let projects = client.get("/cloud/project".into()).await?;
    let projects = items(Some(&projects), "projects.length")?;
    match projects {
        [project] => Ok(shown(Some(project))),
        [] => Err(ProviderInputError::new(PROVIDER, "the account has no Public Cloud project").into()),
        _ => {
            Err(ProviderInputError::new(PROVIDER, format!("the account has {} Public Cloud projects: enter the project ID", projects.len())).into())
        }
    }
}

fn project_path(project_id: &str, rest: &str) -> String {
    format!("/cloud/project/{}{rest}", encode_uri_component(project_id))
}

fn to_usd(currency: Option<&str>, amount: f64) -> Option<f64> {
    match currency {
        Some("USD") => Some(amount),
        Some("EUR") => Some(eur_to_usd(amount)),
        Some("CAD") => Some(amount * OVH_CAD_TO_USD),
        _ => None,
    }
}

async fn catalog_prices(endpoint: OvhEndpoint, options: &ProviderCallOptions) -> Result<OvhPrices> {
    let request = ProviderRequest {
        url: format!("{}/order/catalog/public/cloud?ovhSubsidiary={}", endpoint.api, endpoint.subsidiary),
        timeout_ms: Some(CATALOG_TIMEOUT_MS),
        ..Default::default()
    };
    let data = provider_request(PROVIDER, request, options).await?.data;
    let currency = present(read(&data, &["locale"])?).and_then(|locale| get_str(locale, &["currencyCode"]));
    let mut prices = OvhPrices::new();
    for addon in list(data.get("addons"), "addons")? {
        let pricings = addon.get("pricings").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let consumption = |entry: &&Value| {
            entry.get("capacities").and_then(Value::as_array).is_some_and(|capacities| capacities.iter().any(|capacity| capacity == "consumption"))
                || entry["type"] == "consumption"
        };
        let pricing = pricings.iter().find(consumption).or(pricings.first());
        let usd = finite(pricing.and_then(|pricing| pricing.get("price"))).and_then(|price| to_usd(currency, price / 1e8));
        let gpu = get(addon, &["blobs", "technical", "gpu"]);
        let gpu = gpu.zip(gpu.and_then(|gpu| gpu.get("model")).filter(|model| rt::json::truthy(model))).map(|(gpu, model)| BoxGpuInfo {
            model: shown(Some(model)),
            count: present(gpu.get("number")).map_or(1, |count| number(Some(count)) as i64),
            vram_gb: present(get(gpu, &["memory", "size"])).map(|size| number(Some(size))),
        });
        prices.insert(shown(addon.get("planCode")), OvhPlan { usd, gpu });
    }
    Ok(prices)
}

/// `flavor.planCodes?.[kind]`, when it names a plan.
fn plan_code<'f>(flavor: &'f Value, kind: &str) -> Option<&'f str> {
    get_str(flavor, &["planCodes", kind]).filter(|plan| !plan.is_empty())
}

/// Plan price plus, for Windows, the per-vCore licence the flavor names. `None` when either is unknown.
fn flavor_hourly(flavor: &Value, prices: Option<&OvhPrices>, windows: bool) -> Option<f64> {
    let usd = |plan: &str| prices?.get(plan)?.usd;
    let mut total = usd(plan_code(flavor, "hourly")?)?;
    if windows && let Some(licence) = plan_code(flavor, "license") {
        total += usd(licence)? * number(flavor.get("vcpus"));
    }
    Some(round_usd(total))
}

fn gpu_of(flavor: &Value, prices: Option<&OvhPrices>) -> Result<Option<BoxGpuInfo>> {
    if let Some(described) = plan_code(flavor, "hourly").and_then(|plan| prices?.get(plan)?.gpu.clone()) {
        return Ok(Some(described));
    }
    let name = shown(flavor.get("name"));
    // Flavors whose name says GPU, for catalogs that lack the GPU description.
    let family = rt::re!(r"^(?:win-)?(t1|t2|l4|l40s|a10|a100|h100|h200|rtx5000)-").exec(&name).map(|found| found.str(1));
    if family.is_some() || text(flavor.get("type"), "flavor.type.includes")?.contains("gpu") {
        return Ok(Some(BoxGpuInfo { model: family.unwrap_or(&name).to_uppercase(), count: 1, vram_gb: None }));
    }
    Ok(None)
}

fn ram_gb(flavor: &Value) -> f64 {
    let ram = number(flavor.get("ram"));
    // MB in practice; tolerate a GB figure should the API start reporting one.
    if ram >= 256.0 { rt::num::round(ram / 1000.0 * 10.0) / 10.0 } else { ram }
}

fn region_offer(region: &str) -> BoxRegionOffer {
    let upper = region.to_uppercase();
    match REGION_SITES.iter().find(|(prefix, ..)| upper.starts_with(prefix)) {
        Some((_, city, country)) => {
            BoxRegionOffer { id: region.to_owned(), label: format!("{city} ({region})"), country: Some((*country).to_owned()) }
        }
        None => BoxRegionOffer { id: region.to_owned(), label: region.to_owned(), country: None },
    }
}

fn os_type_for(kind: BoxKind) -> &'static str {
    if is_windows_kind(kind) { "windows" } else { "linux" }
}

/// Curated images: Ubuntu LTS (even-year .04) and Debian on Linux, Windows Server Standard on Windows; one entry per name.
fn image_offers(images: &[Value], windows: bool) -> Vec<BoxImageOffer> {
    let wanted = if windows {
        rt::re!(r"^Windows Server 20\d\d Standard \((?:Desktop|Core)\)$")
    } else {
        rt::re!(r"^(?:Ubuntu \d[02468]\.04|Debian \d+)$")
    };
    let preferred = if windows { DEFAULT_WINDOWS_IMAGE } else { DEFAULT_LINUX_IMAGE };
    let names: IndexSet<&str> =
        images.iter().filter(|image| image["status"] == "active").filter_map(|image| image["name"].as_str()).filter(|name| wanted.test(name)).collect();
    let mut names: Vec<&str> = names.into_iter().collect();
    rt::sort::sort_by(&mut names, |a, b| {
        if *a == preferred {
            return Ordering::Less;
        }
        if *b == preferred {
            return Ordering::Greater;
        }
        let ubuntu = b.starts_with("Ubuntu").cmp(&a.starts_with("Ubuntu"));
        ubuntu.then_with(|| locale_compare_with(b, a, "en", CollatorOptions { numeric: true, ..Default::default() }))
    });
    names.into_iter().map(|name| BoxImageOffer { id: name.to_owned(), label: name.to_owned() }).collect()
}

fn map_state(status: Option<&Value>) -> ProviderInstanceState {
    match status.and_then(Value::as_str) {
        Some("ACTIVE" | "SNAPSHOTTING") => ProviderInstanceState::Running,
        Some(
            "BUILD" | "BUILDING" | "REBOOT" | "HARD_REBOOT" | "REBUILD" | "MIGRATING" | "PASSWORD" | "RESIZE" | "RESIZED" | "VERIFY_RESIZE"
            | "REVERT_RESIZE" | "RESUMING" | "UNSHELVING" | "UNRESCUING",
        ) => ProviderInstanceState::Pending,
        Some(
            "SHUTOFF" | "STOPPED" | "PAUSED" | "SUSPENDED" | "SHELVING" | "SHELVED" | "SHELVED_OFFLOADED" | "RESCUING" | "RESCUE" | "RESCUED",
        ) => ProviderInstanceState::Stopped,
        Some("DELETING" | "DELETED" | "SOFT_DELETED") => ProviderInstanceState::Gone,
        Some("ERROR") => ProviderInstanceState::Error,
        // UNKNOWN and states this adapter does not know are transient: only ERROR destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

fn public_ip(instance: &Value) -> Option<String> {
    let addresses = instance.get("ipAddresses")?.as_array()?;
    let of_version = |version: i64| {
        addresses.iter().find(|address| address["type"] == "public" && address["version"] == version).and_then(|address| get_str(address, &["ip"]))
    };
    of_version(4).or_else(|| of_version(6)).map(str::to_owned)
}

/// `region`: the instance's, or what stands in for it.
fn ref_of(project_id: &str, instance: &Value, region: Option<Value>, ssh_key_id: Option<&Value>) -> ProviderInstanceRef {
    instance_ref([
        ("projectId", Some(project_id.into())),
        ("instanceId", instance.get("id").cloned()),
        ("region", region),
        ("sshKeyId", ssh_key_id.filter(|id| rt::json::truthy(id)).cloned()),
    ])
}

async fn delete_ssh_key(client: &OvhClient, project_id: &str, key_id: &str, options: &ProviderCallOptions) -> Result<()> {
    let request = OvhCall {
        method: Some(ProviderMethod::Delete),
        path: project_path(project_id, &format!("/sshkey/{}", encode_uri_component(key_id))),
        ok_statuses: vec![404],
        ..Default::default()
    };
    client.call_with(request, options).await?;
    Ok(())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "endpoint".into(),
            label: "API endpoint".into(),
            secret: false,
            placeholder: Some("ovh-eu".into()),
            help: Some(
                "ovh-eu (OVHcloud Europe, the default), ovh-ca (OVHcloud Canada and Asia-Pacific) or ovh-us (OVHcloud US)."
                    .into(),
            ),
            optional: Some(true),
        },
        BoxProviderCredentialField {
            id: "applicationKey".into(),
            label: "Application key".into(),
            secret: false,
            placeholder: None,
            help: Some(
                "Create the keys at https://eu.api.ovh.com/createToken/ (ca.api.ovh.com/createToken/ or api.us.ovhcloud.com/createToken/ for those endpoints) with the rights GET, POST, PUT and DELETE on /cloud/project/* (and GET on /cloud/project when the project ID is left empty), validity Unlimited."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "applicationSecret".into(),
            label: "Application secret".into(),
            secret: true,
            placeholder: None,
            help: None,
            optional: None,
        },
        BoxProviderCredentialField {
            id: "consumerKey".into(),
            label: "Consumer key".into(),
            secret: true,
            placeholder: None,
            help: None,
            optional: None,
        },
        BoxProviderCredentialField {
            id: "projectId".into(),
            label: "Project ID".into(),
            secret: false,
            placeholder: Some("32 hexadecimal characters".into()),
            help: Some(
                "The Public Cloud project boxes are created in (shown under the project name in the Control Panel). Leave empty when the account has exactly one project."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`ovh_adapter`].
struct OvhAdapter;

/// TS `ovhAdapter`. It holds no state.
pub fn ovh_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(OvhAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for OvhAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Ovh
    }
    fn label(&self) -> &str {
        "OVHcloud Public Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.ovhcloud.com/en/public-cloud/"
    }
    fn credentials_url(&self) -> &str {
        "https://eu.api.ovh.com/createToken/"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "New Public Cloud projects start with small quotas; GPU flavors in particular may need a quota increase in the Control Panel before they are offered.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let client = connect(credentials, options).await?;
            let project_id = resolve_project(&client, credentials).await?;
            client.get(project_path(&project_id, "")).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let windows = is_windows_kind(kind);
        let gpu = is_gpu_kind(kind);
        let os_type = os_type_for(kind);
        let client = connect(credentials, options).await?;
        let project_id = resolve_project(&client, credentials).await?;
        let (flavors, images, prices) = try_join!(
            client.getting(project_path(&project_id, "/flavor")),
            client.getting(project_path(&project_id, &format!("/image?osType={os_type}"))),
            {
                let (endpoint, options) = (client.endpoint, options.clone());
                rt::spawn(async move { catalog_prices(endpoint, &options).await })
            }
        )?;
        let prices = Some(&prices);

        // Hourly flavors of the kind's OS that can be created now (in stock, quota left).
        let mut by_name: IndexMap<String, Vec<&Value>> = IndexMap::new();
        for flavor in flavors.as_array().ok_or_else(|| Error::type_error("flavors is not iterable"))? {
            if flavor["osType"] != os_type
                || !truthy_opt(flavor.get("available"))
                || flavor.get("quota").and_then(Value::as_f64) == Some(0.0)
                || plan_code(flavor, "hourly").is_none()
            {
                continue;
            }
            if gpu_of(flavor, prices)?.is_some() != gpu {
                continue;
            }
            by_name.entry(shown(flavor.get("name"))).or_default().push(flavor);
        }

        let mut sizes: Vec<BoxSizeOffer> = Vec::new();
        let mut used_regions: IndexSet<String> = IndexSet::new();
        for (name, regional) in &by_name {
            let Some(first) = regional.first() else { continue };
            let gpu_info = gpu_of(first, prices)?;
            let mut regional_prices: IndexMap<String, Option<f64>> = IndexMap::new();
            for flavor in regional {
                let region = shown(flavor.get("region"));
                regional_prices.insert(region.clone(), flavor_hourly(flavor, prices, windows));
                used_regions.insert(region);
            }
            let ram = ram_gb(first);
            let gpu_label = gpu_info.as_ref().map_or_else(String::new, |gpu| {
                let vram = gpu.vram_gb.filter(|vram| *vram != 0.0).map_or_else(String::new, |vram| format!(" {} GB", rt::num::to_string(vram)));
                format!(", {}× {}{vram}", gpu.count, gpu.model)
            });
            let base = RegionalSizeBase {
                label: format!("{name} — {} vCPU, {} GB{gpu_label}", shown(first.get("vcpus")), rt::num::to_string(ram)),
                vcpu: number(first.get("vcpus")),
                ram_gb: ram,
                disk_gb: Some(number(first.get("disk"))).filter(|disk| *disk != 0.0 && !disk.is_nan()),
                gpu: gpu_info,
            };
            sizes.extend(offers_by_regional_price(&base, name, &regional_prices));
        }

        let mut regions: Vec<String> = used_regions.into_iter().collect();
        rt::sort::sort(&mut regions);
        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions: regions.iter().map(|region| region_offer(region)).collect(),
            images: image_offers(items(Some(&images), "images.filter")?, windows),
            price_source: BoxPriceSource::Live,
        })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let windows = is_windows_kind(request.kind);
        let os_type = os_type_for(request.kind);
        let size_name = base_size_id(&request.size);
        let region = encode_uri_component(&request.region);
        let client = connect(credentials, options).await?;
        let project_id = resolve_project(&client, credentials).await?;

        // Every read happens before anything billable exists; a price failure just leaves it unknown.
        let (flavors, images, prices) = try_join!(
            client.getting(project_path(&project_id, &format!("/flavor?region={region}"))),
            client.getting(project_path(&project_id, &format!("/image?osType={os_type}&region={region}"))),
            {
                let (endpoint, options) = (client.endpoint, options.clone());
                rt::spawn(async move {
                    match catalog_prices(endpoint, &options).await {
                        Ok(prices) => Ok(Some(prices)),
                        Err(error) if options.signal.aborted() => Err(error),
                        Err(_) => Ok(None),
                    }
                })
            }
        )?;
        let flavor = items(Some(&flavors), "flavors.find")?
            .iter()
            .find(|entry| entry["name"] == size_name && entry["osType"] == os_type && entry["region"] == request.region.as_str());
        let Some(flavor) = flavor else {
            return Err(ProviderInputError::new(PROVIDER, format!("size {size_name} is not offered for {os_type} in {}", request.region)).into());
        };
        if !truthy_opt(flavor.get("available")) {
            return Err(ProviderInputError::new(PROVIDER, format!("size {size_name} is out of stock in {}", request.region)).into());
        }

        let image_name = request.image.as_deref().unwrap_or(if windows { DEFAULT_WINDOWS_IMAGE } else { DEFAULT_LINUX_IMAGE });
        // Images built for one flavor type (flavorType set) only boot that type; prefer an exact match.
        let same_type = |image: &Value| image.get("flavorType") == flavor.get("type");
        let candidates: Vec<&Value> = items(Some(&images), "images.filter")?
            .iter()
            .filter(|image| {
                image["name"] == image_name && image["status"] == "active" && (!truthy_opt(image.get("flavorType")) || same_type(image))
            })
            .collect();
        let Some(image) = candidates.iter().find(|image| same_type(image)).or(candidates.first()) else {
            return Err(ProviderInputError::new(PROVIDER, format!("no image named {image_name} for {size_name} in {}", request.region)).into());
        };

        let mut ssh_key_id = None;
        if !windows {
            let key = client.call(OvhCall {
                method: Some(ProviderMethod::Post),
                path: project_path(&project_id, "/sshkey"),
                attempts: Some(1),
                body: Some(json!({ "name": request.name, "publicKey": request.ssh_public_key })),
                ..Default::default()
            });
            ssh_key_id = read(&key.await?, &["id"])?.filter(|id| rt::json::truthy(id)).cloned();
        }

        let user_data = if windows { cloudbase_init_user_data(&request.bootstrap) } else { request.bootstrap.cloud_init.clone() };
        let mut body = Map::from_iter([
            ("name".to_owned(), json!(request.name)),
            ("flavorId".to_owned(), flavor["id"].clone()),
            ("imageId".to_owned(), image["id"].clone()),
            ("region".to_owned(), json!(request.region)),
            ("monthlyBilling".to_owned(), json!(false)),
            ("userData".to_owned(), json!(user_data)),
        ]);
        if let Some(id) = &ssh_key_id {
            body.insert("sshKeyId".to_owned(), id.clone());
        }

        let created = client.call(OvhCall {
            method: Some(ProviderMethod::Post),
            path: project_path(&project_id, "/instance"),
            attempts: Some(1),
            body: Some(Value::Object(body)),
            ..Default::default()
        });
        let instance = match created.await {
            Ok(instance) => instance,
            Err(error) => {
                // No instance means nothing uses the key; leave nothing behind.
                if let Some(id) = &ssh_key_id {
                    let cleanup = ProviderCallOptions { signal: AbortSignal::timeout(30_000) };
                    let _ = delete_ssh_key(&client, &project_id, &shown(Some(id)), &cleanup).await;
                }
                return Err(error);
            }
        };

        let region = instance.get("region").filter(|region| rt::json::truthy(region)).cloned().unwrap_or_else(|| json!(request.region));
        Ok(ProviderCreateResult {
            ref_: ref_of(&project_id, &instance, Some(region), ssh_key_id.as_ref()),
            hourly_usd: flavor_hourly(flavor, prices.as_ref(), windows),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let project_id = ref_string(PROVIDER, ref_, "projectId")?;
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let client = connect(credentials, options).await?;
        match client.get(project_path(&project_id, &format!("/instance/{}", encode_uri_component(&instance_id)))).await {
            Ok(instance) => {
                let status = read(&instance, &["status"])?;
                let state = map_state(status);
                Ok(ProviderInstanceStatus {
                    state,
                    detail: (state != ProviderInstanceState::Running).then(|| format!("OVHcloud reports the instance {}", shown(status))),
                    public_ip: public_ip(&instance),
                    hourly_usd: None,
                })
            }
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The instance no longer exists in OVHcloud".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            Err(error) => Err(error),
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let project_id = ref_string(PROVIDER, ref_, "projectId")?;
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let client = connect(credentials, options).await?;
        let request = OvhCall {
            method: Some(ProviderMethod::Delete),
            path: project_path(&project_id, &format!("/instance/{}", encode_uri_component(&instance_id))),
            ok_statuses: vec![404],
            ..Default::default()
        };
        client.call(request).await?;
        // A key pair is only read at boot, so it can go while the instance is still being deleted.
        match ref_.get("sshKeyId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            Some(id) => delete_ssh_key(&client, &project_id, id, options).await,
            None => Ok(()),
        }
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let client = connect(credentials, options).await?;
        let project_id = resolve_project(&client, credentials).await?;
        let instances = client.get(project_path(&project_id, "/instance")).await?;
        // No tags in this API: the `orq-<boxId>` name is the marker, and every such key pair is the box's own.
        let mut managed = Vec::new();
        for instance in items(Some(&instances), "instances.filter")? {
            let Some(name) = get_str(instance, &["name"]).filter(|name| is_managed_name(name)) else { continue };
            managed.push(ProviderManagedInstance {
                ref_: ref_of(&project_id, instance, instance.get("region").cloned(), instance.get("sshKeyId")),
                name: name.to_owned(),
                box_id: managed_box_id(None, name),
                created_at: iso_or_null(instance.get("created"))?,
                state: map_state(instance.get("status")),
            });
        }
        Ok(managed)
    }
}

#[cfg(test)]
#[path = "ovh_test.rs"]
mod ovh_test;
