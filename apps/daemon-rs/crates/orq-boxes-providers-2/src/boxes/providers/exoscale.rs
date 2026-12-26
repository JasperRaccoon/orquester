//! Port of apps/daemon/src/boxes/providers/exoscale.ts
//!
//! Exoscale (https://openapi-v2.exoscale.com/). Linux and Windows boxes.
//!
//! - Auth: an IAM API key (`EXO…`) and secret. Every call is signed with
//!   EXO2-HMAC-SHA256 (https://openapi-v2.exoscale.com/#topic-api-request-signature),
//!   implemented here with node:crypto.
//! - The API is per zone (`https://api-<zone>.exoscale.com/v2`): instances live
//!   in one zone, so the ref carries it and listing walks every zone. Instance
//!   types and templates have the same ids in every zone.
//! - Prices: the portal's public price lists (`/api/pricing/opencompute` and
//!   `/api/pricing/licenses`, no auth, the `usd` column) — the instance type,
//!   the root disk per GiB-hour for the disk size Orquester picks, and the
//!   Windows licence (one rate up to 7 vCPUs, another from 8). A public IPv4 is
//!   part of every instance.
//! - Marker: the `orquester-box=<boxId>` label; the instance name is `orq-<boxId>`.
//! - Bootstrap: base64 `user-data` — cloud-init on Linux, cloudbase-init
//!   (`#ps1_sysnative`) on Exoscale's Windows templates.
//! - Create answers with an async operation; the instance id is the
//!   operation's `reference.id`, polled for (with a deadline) when the first
//!   answer does not carry it yet.
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::object;
use orq_boxes_providers_1::boxes::providers::http::{ProviderMethod, ProviderRequest, provider_request};
use orq_boxes_providers_1::boxes::providers::price_tables::round_usd;
use orq_boxes_providers_1::boxes::providers::vm_common::{
    BOX_TAG_KEY, ProviderInputError, abortable_delay, assert_kind, base64, instance_ref, is_managed_name, is_not_found, is_windows_kind, iso_or_null,
    items, managed_box_id, number, present, read, ref_string, require_credential, shown, sort_sizes, spread, text, user_data_for, validate_with,
};
use rt::json::{get, truthy_opt};
use rt::uri::encode_uri_component;
use rt::url::Url;
use rt::{Error, Result, str16};
use serde_json::{Value, json};
use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Exoscale";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::Windows];

/// How long the adapter polls ([`EXOSCALE_TIMING`]).
#[derive(Debug)]
pub struct ExoscaleTiming {
    pub poll_ms: Cell<i64>,
    pub operation_deadline_ms: Cell<i64>,
}
thread_local! {
    /// TS `exoscaleTiming`: tests set it (`EXOSCALE_TIMING.with(|timing| timing.poll_ms.set(0))`), each for its own thread.
    pub static EXOSCALE_TIMING: ExoscaleTiming =
        const { ExoscaleTiming { poll_ms: Cell::new(2_000), operation_deadline_ms: Cell::new(120_000) } };
}

/// What [`exoscale_authorization`] signs.
#[derive(Clone, Copy, Debug)]
pub struct ExoscaleSignedRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    /// Exactly as sent; `""` without one.
    pub body: &'a str,
}

/// The EXO2-HMAC-SHA256 `Authorization` header for one request: HMAC-SHA256 with the secret over `METHOD path`, the body, the
/// query values (sorted by name), the signed header values (none) and the expiry (Unix seconds), joined by newlines. Fails on an
/// invalid URL.
pub fn exoscale_authorization(api_key: &str, api_secret: &str, request: ExoscaleSignedRequest<'_>, expires: i64) -> Result<String> {
    let url = Url::parse(request.url)?;
    let search_params = url.search_params();
    let mut params: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for (key, value) in search_params.iter() {
        params.entry(key).or_default().push(value);
    }
    // The reference implementations sign single-valued parameters only.
    let mut signed: Vec<(&str, &str)> = params
        .iter()
        .filter_map(|(key, values)| match values.as_slice() {
            [value] => Some((*key, *value)),
            _ => None,
        })
        .collect();
    rt::sort::sort_by(&mut signed, |a, b| str16::compare(a.0, b.0));
    let message = [
        format!("{} {}", request.method, url.pathname()),
        request.body.to_owned(),
        signed.iter().map(|(_, value)| *value).collect(),
        String::new(),
        expires.to_string(),
    ]
    .join("\n");
    let signature = rt::base64::encode(rt::crypto::hmac_sha256(api_secret).update(message).digest());
    let mut pragmas = vec![format!("EXO2-HMAC-SHA256 credential={api_key}")];
    if !signed.is_empty() {
        pragmas.push(format!("signed-query-args={}", signed.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(";")));
    }
    pragmas.extend([format!("expires={expires}"), format!("signature={signature}")]);
    Ok(pragmas.join(","))
}

/// The zone whose endpoint serves zone, instance-type and template lists (they are global).
const HOME_ZONE: &str = "ch-gva-2";
const PRICING: &str = "https://portal.exoscale.com/api/pricing";
/// How long a signature stays valid.
const SIGNATURE_TTL_SECONDS: i64 = 600;
const GIB: f64 = 1_073_741_824.0;
const DEFAULT_LINUX_TEMPLATE: &str = "Linux Ubuntu 24.04 LTS 64-bit";
const DEFAULT_WINDOWS_TEMPLATE: &str = "Windows Server 2022";
/// Root disk Orquester gives a box (GiB); Exoscale bills it per GiB-hour. Windows templates are 50 GiB.
const LINUX_DISK_GB: f64 = 40.0;
const WINDOWS_DISK_GB: f64 = 60.0;
const LINUX_MIN_MEMORY: f64 = GIB;
/// Windows Server with the desktop experience is unusable below 4 GiB (standard.medium).
const WINDOWS_MIN_MEMORY: f64 = 4.0 * GIB;
/// General-purpose families; GPU and storage-optimized types are not offered.
const FAMILIES: &[&str] = &["standard", "cpu", "memory"];
/// Exoscale's base64 `user-data` limit.
const MAX_USER_DATA: usize = 32_768;
/// Windows licence tiers: up to this many vCPUs uses tier 1.
const WINDOWS_TIER1_MAX_CPUS: f64 = 7.0;

/// City and country of the zones known today.
fn zone_label(zone: &str) -> Option<(&'static str, &'static str)> {
    Some(match zone {
        "ch-gva-2" => ("Geneva", "CH"),
        "ch-dk-2" => ("Zurich", "CH"),
        "de-fra-1" => ("Frankfurt", "DE"),
        "de-muc-1" => ("Munich", "DE"),
        "at-vie-1" | "at-vie-2" => ("Vienna", "AT"),
        "bg-sof-1" => ("Sofia", "BG"),
        "hr-zag-1" => ("Zagreb", "HR"),
        _ => return None,
    })
}

fn api_base(zone: &str) -> String {
    format!("https://api-{zone}.exoscale.com/v2")
}

/// One signed API call. The body is serialized here so the signature covers the exact bytes sent.
async fn exo_request(credentials: &ProviderCredentials, request: ProviderRequest, options: &ProviderCallOptions) -> Result<Value> {
    let api_key = require_credential(PROVIDER, credentials, "apiKey", "API key")?;
    let api_secret = require_credential(PROVIDER, credentials, "apiSecret", "API secret")?;
    let method = request.method.unwrap_or(ProviderMethod::Get);
    let body = request.body.as_ref().map(rt::json::stringify);
    let expires = rt::time::now_ms().div_euclid(1000) + SIGNATURE_TTL_SECONDS;
    let signed = ExoscaleSignedRequest { method: method.as_str(), url: &request.url, body: body.as_deref().unwrap_or_default() };
    let mut headers = IndexMap::from([("Authorization".to_owned(), exoscale_authorization(&api_key, &api_secret, signed, expires)?)]);
    if body.is_some() {
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    }
    let request = ProviderRequest { method: Some(method), headers, body: body.map(Value::String), ..request };
    Ok(provider_request(PROVIDER, request, options).await?.data)
}

/// A GET of `url`.
fn reading(url: String) -> ProviderRequest {
    ProviderRequest { url, ..Default::default() }
}

async fn list_zones(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<String>> {
    let data = exo_request(credentials, reading(format!("{}/zone", api_base(HOME_ZONE))), options).await?;
    items(read(&data, &["zones"])?, "data.zones.map")?.iter().map(|zone| Ok(shown(read(zone, &["name"])?))).collect()
}

async fn list_instance_types(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let data = exo_request(credentials, reading(format!("{}/instance-type", api_base(zone))), options).await?;
    items(read(&data, &["instance-types"])?, "types.filter").map(<[Value]>::to_vec)
}

async fn list_templates(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let data = exo_request(credentials, reading(format!("{}/template?visibility=public", api_base(zone))), options).await?;
    items(read(&data, &["templates"])?, "templates.filter").map(<[Value]>::to_vec)
}

/// [`list_instance_types`] running on its own, for a `Promise.all`.
fn types_listing(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, zone, options) = (credentials.clone(), zone.to_owned(), options.clone());
    rt::spawn(async move { list_instance_types(&credentials, &zone, &options).await })
}

/// [`list_templates`] running on its own, for a `Promise.all`.
fn templates_listing(credentials: &ProviderCredentials, zone: &str, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, zone, options) = (credentials.clone(), zone.to_owned(), options.clone());
    rt::spawn(async move { list_templates(&credentials, &zone, &options).await })
}

/// The two public price lists (price name → USD, a string): compute/disk prices and licences.
#[derive(Clone)]
struct PriceLists {
    compute: Value,
    licenses: Value,
}

async fn price_lists(options: &ProviderCallOptions) -> Result<PriceLists> {
    let list = |name: &'static str| {
        let options = options.clone();
        rt::spawn(async move {
            let data = provider_request(PROVIDER, reading(format!("{PRICING}/{name}")), &options).await?.data;
            Ok::<_, Error>(read(&data, &["usd"])?.cloned().unwrap_or_default())
        })
    };
    let (compute, licenses) = try_join!(list("opencompute"), list("licenses"))?;
    Ok(PriceLists { compute, licenses })
}

/// `standard.medium`, as the CLI names instance types.
fn type_id(instance_type: &Value) -> String {
    format!("{}.{}", shown(instance_type.get("family")), shown(instance_type.get("size")))
}

fn disk_gb_for(kind: BoxKind) -> f64 {
    if is_windows_kind(kind) { WINDOWS_DISK_GB } else { LINUX_DISK_GB }
}

/// Hourly USD for a type with `disk_gb` of root disk (and the Windows licence), `None` when the list lacks the type.
fn hourly_usd(instance_type: &Value, disk_gb: f64, windows: bool, prices: &PriceLists) -> Result<Option<f64>> {
    let size = text(instance_type.get("size"), "type.size.replace")?.replace('-', "_");
    let family = shown(instance_type.get("family"));
    let key = if family == "standard" { format!("running_{size}") } else { format!("running_{family}_{size}") };
    let listed = read(&prices.compute, &[&key])?;
    let running = number(listed);
    let volume = present(prices.compute.get("volume")).map_or(0.0, |volume| number(Some(volume)));
    let licence = if windows {
        let tier = if number(instance_type.get("cpus")) <= WINDOWS_TIER1_MAX_CPUS { "license_win_tier1" } else { "license_win_tier2" };
        number(read(&prices.licenses, &[tier])?)
    } else {
        0.0
    };
    if listed.is_none() || !(running + volume + licence).is_finite() {
        return Ok(None);
    }
    Ok(Some(round_usd(running + volume * disk_gb + licence)))
}

fn type_fits(instance_type: &Value, windows: bool) -> Result<bool> {
    let family = read(instance_type, &["family"])?.and_then(Value::as_str);
    if !family.is_some_and(|family| FAMILIES.contains(&family))
        || instance_type.get("authorized") == Some(&Value::Bool(false))
        || number(instance_type.get("gpus")) > 0.0
    {
        return Ok(false);
    }
    Ok(number(instance_type.get("memory")) >= if windows { WINDOWS_MIN_MEMORY } else { LINUX_MIN_MEMORY })
}

fn template_fits(template: &Value, windows: bool) -> Result<bool> {
    if read(template, &["maintainer"])?.is_some_and(|maintainer| maintainer != "Exoscale") {
        return Ok(false);
    }
    let family = template.get("family").and_then(Value::as_str);
    Ok(if windows { family == Some("windows") } else { matches!(family, Some("ubuntu" | "debian")) })
}

fn map_state(state: Option<&Value>) -> ProviderInstanceState {
    match state.and_then(Value::as_str) {
        Some("running") => ProviderInstanceState::Running,
        Some("starting" | "migrating") => ProviderInstanceState::Pending,
        Some("stopping" | "stopped") => ProviderInstanceState::Stopped,
        Some("destroying" | "destroyed" | "expunging") => ProviderInstanceState::Gone,
        Some("error") => ProviderInstanceState::Error,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

fn zone_offer(zone: &str) -> BoxRegionOffer {
    let (label, country) = match zone_label(zone) {
        Some((city, country)) => (format!("{city} ({zone})"), country.to_owned()),
        None => (zone.to_owned(), str16::slice(zone, 0, 2).to_uppercase()),
    };
    BoxRegionOffer { id: zone.to_owned(), label, country: Some(country) }
}

/// The first of `names` the object has a truthy value for (`a || b || …`).
fn first_truthy<'v>(value: &'v Value, names: &[&str]) -> Option<&'v Value> {
    names.iter().filter_map(|name| value.get(*name)).find(|value| rt::json::truthy(value))
}

/// The instance id an accepted create operation refers to, polling the operation until it names one.
async fn instance_id_from_operation(credentials: &ProviderCredentials, zone: &str, first: Value, options: &ProviderCallOptions) -> Result<Value> {
    let deadline = rt::time::now_ms() + EXOSCALE_TIMING.with(|timing| timing.operation_deadline_ms.get());
    let first_id = shown(read(&first, &["id"])?);
    let mut operation = first;
    loop {
        if matches!(read(&operation, &["state"])?.and_then(Value::as_str), Some("failure" | "timeout")) {
            let reason = shown(first_truthy(&operation, &["message", "reason", "state"]));
            return Err(Error::new(format!("{PROVIDER}: creating the instance failed ({reason})")));
        }
        if let Some(id) = get(&operation, &["reference", "id"]).filter(|id| truthy_opt(Some(id))) {
            return Ok(id.clone());
        }
        if rt::time::now_ms() >= deadline {
            // The instance, if any, carries the name and label, so the reconciler still finds it.
            return Err(Error::new(format!("{PROVIDER}: the create operation {} named no instance in time", shown(operation.get("id")))));
        }
        abortable_delay(EXOSCALE_TIMING.with(|timing| timing.poll_ms.get()), &options.signal).await?;
        let poll = reading(format!("{}/operation/{}", api_base(zone), encode_uri_component(&first_id)));
        operation = exo_request(credentials, poll, options).await?;
    }
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "apiKey".into(),
            label: "API key".into(),
            secret: false,
            placeholder: Some("EXO…".into()),
            help: Some(
                "In the Exoscale Portal open IAM → Keys and add an API key whose role may manage Compute instances. Boxes are created in that organization."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "apiSecret".into(),
            label: "API secret".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "Shown once when the key is created."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`exoscale_adapter`].
struct ExoscaleAdapter;

/// TS `exoscaleAdapter`. It holds no state.
pub fn exoscale_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ExoscaleAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ExoscaleAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Exoscale
    }
    fn label(&self) -> &str {
        "Exoscale"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.exoscale.com"
    }
    fn credentials_url(&self) -> &str {
        "https://portal.exoscale.com/iam/keys"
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
        validate_with(options, exo_request(credentials, reading(format!("{}/instance", api_base(HOME_ZONE))), options)).await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let windows = is_windows_kind(kind);
        let (zones, types, templates, prices) = try_join!(
            {
                let (credentials, options) = (credentials.clone(), options.clone());
                rt::spawn(async move { list_zones(&credentials, &options).await })
            },
            types_listing(credentials, HOME_ZONE, options),
            templates_listing(credentials, HOME_ZONE, options),
            {
                let options = options.clone();
                rt::spawn(async move { price_lists(&options).await })
            }
        )?;
        let disk_gb = disk_gb_for(kind);
        let mut sizes = Vec::new();
        for instance_type in &types {
            if !type_fits(instance_type, windows)? {
                continue;
            }
            let field = |key: &str| shown(instance_type.get(key));
            let ram_gb = rt::num::round(number(instance_type.get("memory")) / GIB * 10.0) / 10.0;
            let family = field("family");
            let family = format!("{}{}", str16::char_at(&family, 0).to_uppercase(), str16::slice_from(&family, 1));
            let regions = match present(instance_type.get("zones")) {
                Some(listed) => {
                    items(Some(listed), "(type.zones ?? zones).filter")?.iter().map(|zone| shown(Some(zone))).filter(|zone| zones.contains(zone)).collect()
                }
                None => zones.clone(),
            };
            let size = BoxSizeOffer {
                id: type_id(instance_type),
                label: format!("{family} {} — {} vCPU, {} GB", field("size"), field("cpus"), rt::num::to_string(ram_gb)),
                vcpu: number(instance_type.get("cpus")),
                ram_gb,
                disk_gb: Some(disk_gb),
                gpu: None,
                hourly_usd: hourly_usd(instance_type, disk_gb, windows, &prices)?,
                regions,
            };
            if !size.regions.is_empty() {
                sizes.push(size);
            }
        }
        let preferred = if windows { DEFAULT_WINDOWS_TEMPLATE } else { DEFAULT_LINUX_TEMPLATE };
        let mut images = Vec::new();
        for template in &templates {
            if template_fits(template, windows)? {
                images.push(BoxImageOffer { id: shown(template.get("id")), label: shown(template.get("name")) });
            }
        }
        rt::sort::sort_by(&mut images, |a, b| {
            if a.label == preferred {
                Ordering::Less
            } else if b.label == preferred {
                Ordering::Greater
            } else {
                rt::intl::locale_compare(&b.label, &a.label)
            }
        });
        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions: zones.iter().map(|zone| zone_offer(zone)).collect(),
            images,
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
        let zone = request.region.as_str();
        let user_data = base64(&user_data_for(request.kind, &request.bootstrap));
        if user_data.len() > MAX_USER_DATA {
            let message = format!("the bootstrap is larger than Exoscale's {MAX_USER_DATA}-byte user-data limit");
            return Err(ProviderInputError::new(PROVIDER, message).into());
        }

        // Every read happens before the create, so a failed read never follows a billable create.
        let (types, templates) = try_join!(types_listing(credentials, zone, options), templates_listing(credentials, zone, options))?;
        let mut instance_type = None;
        for entry in &types {
            read(entry, &["family"])?;
            if type_id(entry) == request.size && type_fits(entry, windows)? {
                instance_type = Some(entry);
                break;
            }
        }
        let Some(instance_type) = instance_type else {
            let message = format!("no instance type {} for {} boxes in {zone}", request.size, request.kind);
            return Err(ProviderInputError::new(PROVIDER, message).into());
        };
        let (key, wanted) = match rt::json::non_empty(request.image.as_deref()) {
            Some(image) => ("id", image),
            None => ("name", if windows { DEFAULT_WINDOWS_TEMPLATE } else { DEFAULT_LINUX_TEMPLATE }),
        };
        let Some(template) = templates.iter().find(|entry| entry.get(key).and_then(Value::as_str) == Some(wanted)) else {
            let message = format!("no template {} in {zone}", request.image.as_deref().unwrap_or("for the default image"));
            return Err(ProviderInputError::new(PROVIDER, message).into());
        };
        let template_size = present(template.get("size")).map_or(0.0, |size| number(Some(size)));
        let disk_gb = rt::num::max(disk_gb_for(request.kind), (template_size / GIB).ceil());
        let prices = match price_lists(options).await {
            Ok(prices) => Some(prices),
            Err(error) if options.signal.aborted() => return Err(error),
            Err(_) => None,
        };

        let create = ProviderRequest {
            method: Some(ProviderMethod::Post),
            attempts: Some(1),
            body: Some(json!({
                "name": request.name,
                "instance-type": object([("id", instance_type.get("id").cloned())]),
                "template": object([("id", template.get("id").cloned())]),
                "disk-size": rt::json::number(disk_gb),
                "user-data": user_data,
                "labels": request.tags,
                "public-ip-assignment": "inet4"
            })),
            ..reading(format!("{}/instance", api_base(zone)))
        };
        let operation = exo_request(credentials, create, options).await?;
        let instance_id = instance_id_from_operation(credentials, zone, operation, options).await?;

        let hourly_usd = match &prices {
            Some(prices) => hourly_usd(instance_type, disk_gb, windows, prices)?,
            None => None,
        };
        let mut windows_password = None;
        if windows {
            // Exoscale keeps the generated Administrator password for 24 hours; fetch it once, it is optional.
            let url = format!("{}/instance/{}:password", api_base(zone), encode_uri_component(&shown(Some(&instance_id))));
            let password = match exo_request(credentials, ProviderRequest { attempts: Some(1), ..reading(url) }, options).await {
                Ok(password) => password,
                Err(error) if options.signal.aborted() => return Err(error),
                Err(_) => Value::Null,
            };
            windows_password = password.get("password").and_then(Value::as_str).filter(|password| !password.is_empty()).map(str::to_owned);
        }
        Ok(ProviderCreateResult {
            ref_: instance_ref([("instanceId", Some(instance_id)), ("zone", Some(zone.into()))]),
            hourly_usd,
            windows_password,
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
        let zone = ref_string(PROVIDER, ref_, "zone")?;
        let read_status = async {
            let request = reading(format!("{}/instance/{}", api_base(&zone), encode_uri_component(&instance_id)));
            let instance = exo_request(credentials, request, options).await?;
            let reported = read(&instance, &["state"])?;
            let state = map_state(reported);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("Exoscale reports the instance {}", shown(reported))),
                public_ip: first_truthy(&instance, &["public-ip", "ipv6-address"]).map(rt::json::string),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The instance no longer exists in Exoscale".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let zone = ref_string(PROVIDER, ref_, "zone")?;
        // Nothing else was created: the root disk and public IPv4 belong to the instance.
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            ok_statuses: vec![404],
            ..reading(format!("{}/instance/{}", api_base(&zone), encode_uri_component(&instance_id)))
        };
        exo_request(credentials, request, options).await?;
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        // The label filter's syntax is undocumented, so every zone's instances are filtered here.
        let zones = list_zones(credentials, options).await?;
        let per_zone = rt::promise::all(zones.into_iter().map(|zone| {
            let (credentials, options) = (credentials.clone(), options.clone());
            async move {
                let data = exo_request(&credentials, reading(format!("{}/instance", api_base(&zone))), &options).await?;
                Ok((zone, spread(read(&data, &["instances"])?)?))
            }
        }))
        .await?;
        let mut managed = Vec::new();
        for (zone, instances) in &per_zone {
            for instance in instances {
                read(instance, &["labels"])?;
                let tag = get(instance, &["labels", BOX_TAG_KEY]);
                let name = shown(instance.get("name"));
                if tag.is_none() && !is_managed_name(&name) {
                    continue;
                }
                managed.push(ProviderManagedInstance {
                    ref_: instance_ref([("instanceId", instance.get("id").cloned()), ("zone", Some(zone.as_str().into()))]),
                    box_id: managed_box_id(tag.and_then(Value::as_str), &name),
                    name,
                    created_at: iso_or_null(instance.get("created-at"))?,
                    state: map_state(instance.get("state")),
                });
            }
        }
        Ok(managed)
    }
}

#[cfg(test)]
#[path = "exoscale_test.rs"]
mod exoscale_test;
