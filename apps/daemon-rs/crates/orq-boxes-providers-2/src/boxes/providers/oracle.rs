//! Port of apps/daemon/src/boxes/providers/oracle.ts
//!
//! Oracle Cloud Infrastructure (Core Services API 20160918,
//! https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/). Linux and
//! Windows boxes, commercial realm (`oc1`, `*.oraclecloud.com`) only.
//!
//! - Auth: an API signing key of an IAM user. Every request carries an HTTP
//!   signature (https://docs.oracle.com/en-us/iaas/Content/API/Concepts/signingrequests.htm):
//!   RSA-SHA256 over `date (request-target) host`, plus `content-length
//!   content-type x-content-sha256` for POST/PUT/PATCH, signed here with
//!   node:crypto over the exact body string that is sent.
//! - Regions: the configured region only; its availability domains are the
//!   offer "regions" (LaunchInstance needs one, and capacity — A1 above all —
//!   differs per AD). Shapes come per AD from ListShapes.
//! - Sizes: flex shapes only, as a curated set of shape configs whose ids
//!   encode them (`VM.Standard.E5.Flex:2:16` = 2 OCPUs, 16 GB).
//! - Prices: Oracle's public price list API (no auth) per OCPU-hour and
//!   GB-hour, the Windows OS fee per OCPU-hour, and the boot volume (Balanced,
//!   10 VPUs/GB) per GB-month; the bundled table in price-tables.ts when the
//!   price list is unreachable. Ephemeral public IPs are free.
//! - Network: one shared VCN `orquester-boxes` per compartment with an internet
//!   gateway, a 0.0.0.0/0 route and one public regional subnet, found by name
//!   or created on the first create and reused (VCNs cost nothing). Its
//!   security list allows all egress and only ICMP "fragmentation needed"
//!   ingress: orq-agent dials out, nothing dials in. It is never deleted.
//! - Marker: freeform tag `orquester-box=<boxId>`; ListInstances has no tag
//!   filter, so listManaged lists the compartment and filters.
//! - Bootstrap: `metadata.user_data` = base64 cloud-init (Linux, with the
//!   required `ssh_authorized_keys`) or base64 cloudbase-init `#ps1_sysnative`
//!   (OCI's Windows images run cloudbase-init). OCI generates the Windows
//!   `opc` password, readable through GetWindowsInstanceInitialCredentials
//!   only once the instance runs, so create returns none.
use async_trait::async_trait;
use futures::future::{Either, select};
use futures::lock::Mutex;
use futures::try_join;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::{iso_time, object, shown};
use orq_boxes_providers_1::boxes::providers::http::{
    ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, abortable_delay, is_not_found, provider_request,
};
use orq_boxes_providers_1::boxes::providers::price_tables::{ORACLE_PART_PRICES_USD, monthly_to_hourly, round_usd};
use orq_boxes_providers_1::boxes::providers::vm_common::{
    BOX_TAG_KEY, ProviderInputError, assert_kind, base64, finite, is_managed_name, is_windows_kind, items, managed_box_id, optional_credential, read,
    ref_string, require_credential, sort_sizes, spread, user_data_for, validate_with,
};
use rt::crypto::{KeyFormat, KeyObject, create_private_key, public_key_of};
use rt::intl::locale_compare;
use rt::json::{get, get_num, get_str, truthy_opt};
use rt::uri::encode_uri_component;
use rt::url::Url;
use rt::{Error, Result, str16};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::pin::pin;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Oracle Cloud";
const API_VERSION: &str = "20160918";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::Windows];
const PRICE_LIST_URL: &str = "https://apexapps.oracle.com/pls/apex/cetools/api/v1/products/?currencyCode=USD";
const PAGE_SIZE: &str = "100";

const NETWORK_NAME: &str = "orquester-boxes";
const VCN_CIDR: &str = "10.77.0.0/16";
const SUBNET_CIDR: &str = "10.77.0.0/20";
/// How long a new VCN, gateway or subnet may take to become AVAILABLE, and how often to look.
const RESOURCE_WAIT_MS: i64 = 120_000;
const RESOURCE_POLL_MS: i64 = 2_000;

/// Boot volume sizes create asks for (Windows images need 256 GB), which the price includes.
const LINUX_BOOT_GB: i64 = 50;
const WINDOWS_BOOT_GB: i64 = 256;
/// Balanced block volume performance: 10 VPUs per GB.
const BOOT_VPUS_PER_GB: f64 = 10.0;

const WINDOWS_OS_PART: &str = "B88318";
const BLOCK_STORAGE_PART: &str = "B91961";
const BLOCK_VPU_PART: &str = "B91962";

/// A flex shape Orquester offers, with its price list part numbers.
struct ShapeInfo {
    name: &'static str,
    cpu: &'static str,
    arm: bool,
    ocpu_part: &'static str,
    memory_part: &'static str,
}
const SHAPES: &[ShapeInfo] = &[
    ShapeInfo { name: "VM.Standard.E4.Flex", cpu: "AMD EPYC", arm: false, ocpu_part: "B93113", memory_part: "B93114" },
    ShapeInfo { name: "VM.Standard.E5.Flex", cpu: "AMD EPYC", arm: false, ocpu_part: "B97384", memory_part: "B97385" },
    ShapeInfo { name: "VM.Standard.E6.Flex", cpu: "AMD EPYC", arm: false, ocpu_part: "B111129", memory_part: "B111130" },
    ShapeInfo { name: "VM.Standard3.Flex", cpu: "Intel Xeon", arm: false, ocpu_part: "B94176", memory_part: "B94177" },
    ShapeInfo { name: "VM.Standard.A1.Flex", cpu: "Ampere Arm", arm: true, ocpu_part: "B93297", memory_part: "B93298" },
];
fn shape_info(name: &str) -> Option<&'static ShapeInfo> {
    SHAPES.iter().find(|info| info.name == name)
}
const OCPU_CHOICES: &[f64] = &[1.0, 2.0, 4.0, 8.0];
const GB_PER_OCPU_CHOICES: &[f64] = &[8.0, 16.0];

const DEFAULT_LINUX_IMAGE: &str = "ubuntu-24.04";
const DEFAULT_WINDOWS_IMAGE: &str = "windows-2022";
const UBUNTU_OS: &str = "Canonical Ubuntu";
const WINDOWS_OS: &str = "Windows";

fn is_region(value: &str) -> bool {
    rt::re!(r"^[a-z]{2,}(?:-[a-z0-9]+)+-\d+$").test(value)
}

fn input_error(message: impl AsRef<str>) -> Error {
    ProviderInputError::new(PROVIDER, message).into()
}

/// The key OCI requests are signed with.
#[derive(Clone)]
pub struct OciSigningKey {
    /// `<tenancy OCID>/<user OCID>/<key fingerprint>`.
    pub key_id: String,
    pub private_key: KeyObject,
}

/// The headers that sign one OCI request (`date`, `authorization`, and for POST/PUT/PATCH the body headers). `body` must be the
/// exact string sent. `host` is signed from the URL and not returned: fetch sends it itself. Fails on an invalid URL or key.
pub fn oci_signed_headers(key: &OciSigningKey, method: &str, url: &str, body: Option<&str>, date: &str) -> Result<IndexMap<String, String>> {
    let target = Url::parse(url)?;
    let mut headers = IndexMap::from([("date".to_owned(), date.to_owned())]);
    let mut names = vec!["date", "(request-target)", "host"];
    let mut lines = vec![
        format!("date: {date}"),
        format!("(request-target): {} {}{}", method.to_lowercase(), target.pathname(), target.search()),
        format!("host: {}", target.host()),
    ];
    if matches!(method.to_uppercase().as_str(), "POST" | "PUT" | "PATCH") {
        let text = body.unwrap_or("");
        for (name, value) in [
            ("content-length", text.len().to_string()),
            ("content-type", "application/json".to_owned()),
            ("x-content-sha256", rt::crypto::sha256().update(text).digest_base64()),
        ] {
            names.push(name);
            lines.push(format!("{name}: {value}"));
            headers.insert(name.to_owned(), value);
        }
    }
    let signature = rt::base64::encode(rt::crypto::sign(Some("sha256"), lines.join("\n").as_bytes(), &key.private_key)?);
    headers.insert(
        "authorization".to_owned(),
        format!(
            r#"Signature version="1",headers="{}",keyId="{}",algorithm="rsa-sha256",signature="{signature}""#,
            names.join(" "),
            key.key_id
        ),
    );
    Ok(headers)
}

/// Read the pasted PEM key. Tolerates the console download's trailing `OCI_API_KEY` line, literal `\n`s and newlines flattened to
/// spaces by a single-line input. Never echoes the key in its errors.
fn parse_private_key(text: &str) -> Result<KeyObject> {
    let normalized = text.replace("\\n", "\n");
    if normalized.contains("ENCRYPTED") {
        return Err(input_error("the private key is encrypted; paste the unencrypted PEM key"));
    }
    let Some(found) = rt::re!(r"-----BEGIN ((?:RSA )?PRIVATE KEY)-----([\s\S]*?)-----END \1-----").exec(&normalized) else {
        return Err(input_error("the private key is not a PEM private key (-----BEGIN PRIVATE KEY-----)"));
    };
    let label = found.str(1);
    let compact = rt::re!(r"\s+", "g").replace(found.str(2), "");
    let lines = rt::re!(".{1,64}", "g").match_strs(&compact).join("\n");
    let Ok(key) = create_private_key(&format!("-----BEGIN {label}-----\n{lines}\n-----END {label}-----\n")) else {
        return Err(input_error("the private key could not be read"));
    };
    if key.asymmetric_key_type() != "rsa" {
        return Err(input_error("the private key must be an RSA key"));
    }
    Ok(key)
}

/// OCI's key fingerprint: MD5 of the DER public key, colon-separated hex.
pub fn oci_key_fingerprint(key: &KeyObject) -> Result<String> {
    let der = public_key_of(key).export_der(KeyFormat::Spki)?;
    let pairs: Vec<String> = rt::crypto::md5().update(der).digest().iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(pairs.join(":"))
}

// Credentials and HTTP

#[derive(Clone)]
struct OciContext {
    key: OciSigningKey,
    fingerprint: String,
    tenancy_id: String,
    region: String,
    compartment_id: String,
}

fn ocid(credentials: &ProviderCredentials, id: &str, label: &str, types: &[&str]) -> Result<String> {
    let value = require_credential(PROVIDER, credentials, id, label)?;
    let found = rt::re!(r"^ocid1\.([a-z]+)\.([a-z0-9]+)\.[A-Za-z0-9.-]*$").exec(&value);
    match found.filter(|found| types.contains(&found.str(1))).map(|found| found.str(2) == "oc1") {
        None => Err(input_error(format!("{label} must be an OCID starting with ocid1.{}.", types.first().copied().unwrap_or_default()))),
        Some(false) => Err(input_error(format!("{label} is not in the commercial realm (oc1)"))),
        Some(true) => Ok(value),
    }
}

fn context(credentials: &ProviderCredentials) -> Result<OciContext> {
    let tenancy_id = ocid(credentials, "tenancyOcid", "Tenancy OCID", &["tenancy"])?;
    let user_id = ocid(credentials, "userOcid", "User OCID", &["user"])?;
    let fingerprint = require_credential(PROVIDER, credentials, "fingerprint", "Fingerprint")?.to_lowercase();
    if !rt::re!("^(?:[0-9a-f]{2}:){15}[0-9a-f]{2}$").test(&fingerprint) {
        return Err(input_error("Fingerprint must look like 12:34:56:…, 16 hex pairs"));
    }
    let region = require_credential(PROVIDER, credentials, "region", "Region")?.to_lowercase();
    if !is_region(&region) {
        return Err(input_error("Region must be a region identifier like eu-frankfurt-1"));
    }
    let compartment_id = match optional_credential(credentials, "compartmentOcid") {
        Some(_) => ocid(credentials, "compartmentOcid", "Compartment OCID", &["compartment", "tenancy"])?,
        None => tenancy_id.clone(),
    };
    let private_key = parse_private_key(&require_credential(PROVIDER, credentials, "privateKey", "Private key")?)?;
    let key = OciSigningKey { key_id: format!("{tenancy_id}/{user_id}/{fingerprint}"), private_key };
    Ok(OciContext { key, fingerprint, tenancy_id, region, compartment_id })
}

fn core_url(region: &str) -> String {
    format!("https://iaas.{region}.oraclecloud.com/{API_VERSION}")
}

fn identity_url(region: &str) -> String {
    format!("https://identity.{region}.oraclecloud.com/{API_VERSION}")
}

/// `?a=1&b=2`, in the order given.
fn query(params: &[(&str, &str)]) -> String {
    let parts: Vec<String> = params.iter().map(|(key, value)| format!("{key}={}", encode_uri_component(value))).collect();
    if parts.is_empty() { String::new() } else { format!("?{}", parts.join("&")) }
}

fn instances_url(ctx: &OciContext, limit: &str) -> String {
    format!("{}/instances{}", core_url(&ctx.region), query(&[("compartmentId", &ctx.compartment_id), ("limit", limit)]))
}

fn instance_url(ctx: &OciContext, instance_id: &str) -> String {
    format!("{}/instances/{}", core_url(&ctx.region), encode_uri_component(instance_id))
}

/// A signed OCI call. JSON bodies are serialized here so the signature covers the exact bytes sent.
async fn oci_request(ctx: &OciContext, request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    let method = request.method.unwrap_or(ProviderMethod::Get);
    let body = request.body.as_ref().map(rt::json::stringify);
    let date = rt::date::Date::now().to_utc_string();
    let headers = oci_signed_headers(&ctx.key, method.as_str(), &request.url, body.as_deref(), &date)?;
    provider_request(PROVIDER, ProviderRequest { method: Some(method), headers, body: body.map(Value::String), ..request }, options).await
}

/// The body of a signed GET.
async fn oci_get(ctx: &OciContext, url: String, options: &ProviderCallOptions) -> Result<Value> {
    Ok(oci_request(ctx, ProviderRequest { url, ..Default::default() }, options).await?.data)
}

/// The body of a signed, never retried POST.
async fn oci_post(ctx: &OciContext, url: String, body: Value, options: &ProviderCallOptions) -> Result<Value> {
    let request = ProviderRequest { method: Some(ProviderMethod::Post), url, attempts: Some(1), body: Some(body), ..Default::default() };
    Ok(oci_request(ctx, request, options).await?.data)
}

/// GET every page of an OCI list call (`opc-next-page` → `page`).
async fn list_all(ctx: &OciContext, url: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut page_url = url.to_owned();
    loop {
        let response = oci_request(ctx, ProviderRequest { url: page_url, ..Default::default() }, options).await?;
        if let Value::Array(data) = response.data {
            items.extend(data);
        }
        match response.headers.get("opc-next-page").filter(|page| !page.is_empty()) {
            Some(page) => page_url = format!("{url}&page={}", encode_uri_component(page)),
            None => return Ok(items),
        }
    }
}

/// [`list_all`] owning its arguments, for a `Promise.all`.
async fn listing(ctx: OciContext, url: String, options: ProviderCallOptions) -> Result<Vec<Value>> {
    list_all(&ctx, &url, &options).await
}

// Prices, shapes, images

#[derive(Clone, Debug)]
struct PriceBook {
    prices: IndexMap<&'static str, f64>,
    live: bool,
}
impl PriceBook {
    /// `prices[part]`.
    fn part(&self, part: &str) -> f64 {
        self.prices.get(part).copied().unwrap_or(f64::NAN)
    }
}

/// The pay-as-you-go USD price of a part; for tiered parts the paid tier.
fn live_part_price(item: &Value) -> Option<f64> {
    let localizations = item.get("currencyCodeLocalizations")?.as_array()?;
    let usd = localizations.iter().find(|entry| entry["currencyCode"] == "USD")?;
    let mut tiers: Vec<(f64, f64)> = usd
        .get("prices")?
        .as_array()?
        .iter()
        .filter(|price| price["model"] == "PAY_AS_YOU_GO")
        .filter_map(|price| Some((get_num(price, &["rangeMin"]).unwrap_or(0.0), finite(price.get("value"))?)))
        .collect();
    rt::sort::sort_by_num(&mut tiers, |a, b| b.0 - a.0);
    tiers.first().map(|(_, value)| *value)
}

/// Live prices for every part Orquester uses; the bundled table for any the price list lacks or when it fails.
async fn load_prices(options: &ProviderCallOptions) -> Result<PriceBook> {
    let live_prices = async {
        let request = ProviderRequest { url: PRICE_LIST_URL.to_owned(), timeout_ms: Some(20_000), ..Default::default() };
        let data = provider_request(PROVIDER, request, options).await?.data;
        let parts = spread(read(&data, &["items"])?)?;
        let by_part: IndexMap<String, &Value> = parts.iter().map(|item| (shown(item.get("partNumber")), item)).collect();
        let mut live = true;
        let mut prices = IndexMap::new();
        for (part, table_price) in ORACLE_PART_PRICES_USD.iter() {
            let price = by_part.get(*part).and_then(|item| live_part_price(item));
            if price.is_none() {
                live = false;
            }
            prices.insert(*part, price.unwrap_or(*table_price));
        }
        Ok(PriceBook { prices, live })
    };
    match live_prices.await {
        Err(error) if options.signal.aborted() => Err(error),
        Err(_) => Ok(PriceBook { prices: ORACLE_PART_PRICES_USD.clone(), live: false }),
        book => book,
    }
}

fn boot_gb(windows: bool) -> i64 {
    if windows { WINDOWS_BOOT_GB } else { LINUX_BOOT_GB }
}

fn hourly_usd(info: &ShapeInfo, ocpus: f64, memory_gb: f64, windows: bool, book: &PriceBook) -> f64 {
    let compute = ocpus * book.part(info.ocpu_part) + memory_gb * book.part(info.memory_part);
    let licence = if windows { ocpus * book.part(WINDOWS_OS_PART) } else { 0.0 };
    let boot =
        monthly_to_hourly(boot_gb(windows) as f64 * (book.part(BLOCK_STORAGE_PART) + BOOT_VPUS_PER_GB * book.part(BLOCK_VPU_PART)));
    round_usd(compute + licence + boot)
}

/// The curated configs (OCPUs, memory in GB) of a flex shape that its OCPU and memory limits allow.
fn shape_configs(shape: &Value) -> Vec<(f64, f64)> {
    let ocpu = |key: &str, default: f64| get_num(shape, &["ocpuOptions", key]).unwrap_or(default);
    let memory = |key: &str, default: f64| get_num(shape, &["memoryOptions", key]).unwrap_or(default);
    let mut configs = Vec::new();
    for &ocpus in OCPU_CHOICES {
        if ocpus < ocpu("min", 1.0) || ocpus > ocpu("max", f64::INFINITY) {
            continue;
        }
        for &per_ocpu in GB_PER_OCPU_CHOICES {
            let memory_gb = ocpus * per_ocpu;
            if per_ocpu < memory("minPerOcpuInGBs", 0.0) || per_ocpu > memory("maxPerOcpuInGBs", f64::INFINITY) {
                continue;
            }
            if memory_gb < memory("minInGBs", 0.0) || memory_gb > memory("maxInGBs", f64::INFINITY) {
                continue;
            }
            configs.push((ocpus, memory_gb));
        }
    }
    configs
}

/// `VM.Standard.E5.Flex:2:16` → the shape and its config (OCPUs, memory in GB).
fn parse_size(size: &str) -> Result<(&'static ShapeInfo, f64, f64)> {
    let found = rt::re!(r"^([A-Za-z0-9.]+):(\d+(?:\.\d+)?):(\d+(?:\.\d+)?)$").exec(size);
    let parsed = found.and_then(|found| Some((shape_info(found.str(1))?, rt::num::number(found.str(2)), rt::num::number(found.str(3)))));
    parsed.ok_or_else(|| input_error(format!("unknown size {size}")))
}

/// `Uocm:EU-FRANKFURT-1-AD-1` in eu-frankfurt-1 → `Frankfurt AD-1 (eu-frankfurt-1)`.
fn ad_label(ad: &str, region: &str) -> String {
    let number = rt::re!(r"-AD-(\d+)$", "i").exec(ad).map_or_else(String::new, |found| format!(" AD-{}", found.str(1)));
    let parts: Vec<&str> = region.split('-').collect();
    let city: Vec<String> = parts
        .get(1..parts.len().saturating_sub(1))
        .unwrap_or_default()
        .iter()
        .map(|part| format!("{}{}", str16::char_at(part, 0).to_uppercase(), str16::slice_from(part, 1)))
        .collect();
    format!("{}{number} ({region})", city.join(" "))
}

struct ImageChoice {
    operating_system: &'static str,
    version: String,
    label: String,
}

/// Image offer ids → the OS and version ListImages filters on.
fn image_choice(kind: BoxKind, image: Option<&str>) -> Result<ImageChoice> {
    let windows = is_windows_kind(kind);
    let id = image.unwrap_or(if windows { DEFAULT_WINDOWS_IMAGE } else { DEFAULT_LINUX_IMAGE });
    if !windows && let Some(ubuntu) = rt::re!(r"^ubuntu-(\d{2}\.\d{2})$").exec(id) {
        let version = ubuntu.str(1).to_owned();
        return Ok(ImageChoice { operating_system: UBUNTU_OS, label: format!("Ubuntu {version} LTS"), version });
    }
    if windows && let Some(server) = rt::re!(r"^windows-(\d{4})$").exec(id) {
        let version = format!("Server {} Standard", server.str(1));
        return Ok(ImageChoice { operating_system: WINDOWS_OS, label: format!("Windows {version}"), version });
    }
    Err(input_error(format!("image {id} is not offered for {kind} boxes")))
}

/// The curated image offers among the platform images the region lists.
fn image_offers(images: &[Value], windows: bool) -> Result<Vec<BoxImageOffer>> {
    let mut ids: IndexSet<String> = IndexSet::new();
    for image in images {
        if image["lifecycleState"] != "AVAILABLE" {
            continue;
        }
        let version = shown(image.get("operatingSystemVersion"));
        if windows {
            let server = rt::re!(r"^Server (\d{4}) Standard$").exec(&version);
            if let Some(year) = server.map(|found| found.str(1)).filter(|year| rt::num::number(year) >= 2019.0) {
                ids.insert(format!("windows-{year}"));
            }
        } else {
            // LTS releases only (even year, .04); `24.04 Minimal` and the like are skipped.
            let year = rt::re!(r"^(\d{2})\.04$").exec(&version).map(|found| rt::num::number(found.str(1)));
            if year.is_some_and(|year| year % 2.0 == 0.0) {
                ids.insert(format!("ubuntu-{version}"));
            }
        }
    }
    let preferred = if windows { DEFAULT_WINDOWS_IMAGE } else { DEFAULT_LINUX_IMAGE };
    let mut ids: Vec<String> = ids.into_iter().collect();
    rt::sort::sort_by(&mut ids, |a, b| {
        if a == preferred {
            Ordering::Less
        } else if b == preferred {
            Ordering::Greater
        } else {
            locale_compare(b, a)
        }
    });
    let kind = if windows { BoxKind::Windows } else { BoxKind::Linux };
    ids.into_iter()
        .map(|id| {
            let label = image_choice(kind, Some(&id))?.label;
            Ok(BoxImageOffer { id, label })
        })
        .collect()
}

/// The newest platform image of the choice that runs on `shape` (x86 or Arm build).
async fn resolve_image(ctx: &OciContext, choice: &ImageChoice, shape: &str, options: &ProviderCallOptions) -> Result<Value> {
    let params = query(&[
        ("compartmentId", &ctx.compartment_id),
        ("operatingSystem", choice.operating_system),
        ("operatingSystemVersion", &choice.version),
        ("shape", shape),
        ("lifecycleState", "AVAILABLE"),
        ("sortBy", "TIMECREATED"),
        ("sortOrder", "DESC"),
        ("limit", PAGE_SIZE),
    ]);
    let data = oci_get(ctx, format!("{}/images{params}", core_url(&ctx.region)), options).await?;
    let images = data.as_array().map_or(&[][..], Vec::as_slice);
    match images.iter().find(|entry| !rt::re!("GPU", "i").test(&shown(entry.get("displayName")))) {
        Some(image) => Ok(image.clone()),
        None => Err(input_error(format!("no {} image runs on {shape} in {}", choice.label, ctx.region))),
    }
}

// Shared network

fn lifecycle(resource: &Value) -> Result<Option<&str>> {
    Ok(read(resource, &["lifecycleState"])?.and_then(Value::as_str))
}

/// `encodeURIComponent(resource[key])`.
fn path_id(resource: &Value, key: &str) -> String {
    encode_uri_component(&shown(resource.get(key)))
}

/// Poll a resource until it is AVAILABLE, within [`RESOURCE_WAIT_MS`].
async fn wait_available(ctx: &OciContext, path: &str, what: &str, options: &ProviderCallOptions) -> Result<Value> {
    let deadline = rt::time::now_ms() + RESOURCE_WAIT_MS;
    loop {
        let data = oci_get(ctx, format!("{}{path}", core_url(&ctx.region)), options).await?;
        match lifecycle(&data)? {
            Some("AVAILABLE") => return Ok(data),
            Some("TERMINATING" | "TERMINATED") => {
                return Err(Error::new(format!("{PROVIDER}: the {what} {NETWORK_NAME} was deleted while it was being set up")));
            }
            _ => {}
        }
        if rt::time::now_ms() >= deadline {
            return Err(Error::new(format!("{PROVIDER}: the {what} {NETWORK_NAME} did not become available in time")));
        }
        abortable_delay(RESOURCE_POLL_MS, &options.signal).await?;
    }
}

/// The oldest resource of a listing that is not being deleted.
fn first_live(resources: Value) -> Result<Option<Value>> {
    let mut live = Vec::new();
    for resource in items(Some(&resources), "resources.filter")? {
        if !matches!(lifecycle(resource)?, Some("TERMINATING" | "TERMINATED")) {
            live.push(resource);
        }
    }
    let created = |resource: &Value| get_str(resource, &["timeCreated"]).unwrap_or("").to_owned();
    rt::sort::sort_by(&mut live, |a, b| locale_compare(&created(a), &created(b)));
    Ok(live.first().map(|resource| (*resource).clone()))
}

thread_local! {
    /// Whose turn it is in [`set_up_subnet`], by region and compartment.
    static NETWORK_SETUPS: RefCell<HashMap<String, Rc<Mutex<()>>>> = RefCell::default();
}

/// [`set_up_subnet`], one call at a time per compartment: boxes created together would each find no network and create their own,
/// which Oracle refuses (one gateway per VCN, no overlapping subnets).
async fn ensure_subnet(ctx: &OciContext, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let key = format!("{}/{}", ctx.region, ctx.compartment_id);
    let setups = NETWORK_SETUPS.with_borrow_mut(|setups| Rc::clone(setups.entry(key).or_default()));
    let _turn = match select(pin!(options.signal.wait()), setups.lock()).await {
        Either::Left((reason, _)) => return Err(reason),
        Either::Right((turn, _)) => turn,
    };
    set_up_subnet(ctx, options).await
}

/// The public subnet boxes launch into: the shared `orquester-boxes` VCN's subnet, created with its gateway, route and security list
/// when missing. A partly set up network (a failed earlier attempt) is completed.
async fn set_up_subnet(ctx: &OciContext, options: &ProviderCallOptions) -> Result<Option<Value>> {
    let core = core_url(&ctx.region);
    let compartment_id = ctx.compartment_id.as_str();
    let vcns = query(&[("compartmentId", compartment_id), ("displayName", NETWORK_NAME), ("limit", PAGE_SIZE)]);
    let mut vcn = match first_live(oci_get(ctx, format!("{core}/vcns{vcns}"), options).await?)? {
        Some(vcn) => vcn,
        None => {
            let body = json!({
                "compartmentId": compartment_id,
                "cidrBlocks": [VCN_CIDR],
                "displayName": NETWORK_NAME,
                "freeformTags": { "orquester-network": "boxes" },
            });
            oci_post(ctx, format!("{core}/vcns"), body, options).await?
        }
    };
    if lifecycle(&vcn)? != Some("AVAILABLE") {
        vcn = wait_available(ctx, &format!("/vcns/{}", path_id(&vcn, "id")), "VCN", options).await?;
    }
    // An id Oracle left out is left out of the queries and bodies too.
    let vcn_id = vcn.get("id").cloned();
    let vcn_param = vcn_id.as_ref().map(|id| shown(Some(id)));
    let in_vcn = vcn_param.as_deref().map(|id| ("vcnId", id));

    let compartment = ("compartmentId", compartment_id);
    let subnets = [Some(compartment), in_vcn, Some(("displayName", NETWORK_NAME)), Some(("limit", PAGE_SIZE))];
    let subnets = query(&subnets.into_iter().flatten().collect::<Vec<_>>());
    if let Some(existing) = first_live(oci_get(ctx, format!("{core}/subnets{subnets}"), options).await?)? {
        return available_subnet(ctx, existing, options).await;
    }

    let gateways = query(&[Some(compartment), in_vcn].into_iter().flatten().collect::<Vec<_>>());
    let mut gateway = match first_live(oci_get(ctx, format!("{core}/internetGateways{gateways}"), options).await?)? {
        Some(gateway) => gateway,
        None => {
            let body = object([
                ("compartmentId", Some(compartment_id.into())),
                ("vcnId", vcn_id.clone()),
                ("isEnabled", Some(true.into())),
                ("displayName", Some(NETWORK_NAME.into())),
            ]);
            oci_post(ctx, format!("{core}/internetGateways"), Value::Object(body), options).await?
        }
    };
    if lifecycle(&gateway)? != Some("AVAILABLE") {
        gateway = wait_available(ctx, &format!("/internetGateways/{}", path_id(&gateway, "id")), "internet gateway", options).await?;
    }

    // The VCN is Orquester's own, so its default route table and security list are replaced outright.
    let route_table = ProviderRequest {
        method: Some(ProviderMethod::Put),
        url: format!("{core}/routeTables/{}", path_id(&vcn, "defaultRouteTableId")),
        body: Some(json!({
            "routeRules": [object([
                ("destination", Some("0.0.0.0/0".into())),
                ("destinationType", Some("CIDR_BLOCK".into())),
                ("networkEntityId", gateway.get("id").cloned()),
            ])],
        })),
        ..Default::default()
    };
    oci_request(ctx, route_table, options).await?;
    let security_list = ProviderRequest {
        method: Some(ProviderMethod::Put),
        url: format!("{core}/securityLists/{}", path_id(&vcn, "defaultSecurityListId")),
        body: Some(json!({
            "egressSecurityRules": [
                { "destination": "0.0.0.0/0", "destinationType": "CIDR_BLOCK", "protocol": "all", "isStateless": false },
            ],
            "ingressSecurityRules": [
                {
                    "source": "0.0.0.0/0",
                    "sourceType": "CIDR_BLOCK",
                    "protocol": "1",
                    "isStateless": false,
                    "icmpOptions": { "type": 3, "code": 4 },
                },
            ],
        })),
        ..Default::default()
    };
    oci_request(ctx, security_list, options).await?;
    let body = object([
        ("compartmentId", Some(compartment_id.into())),
        ("vcnId", vcn_id),
        ("cidrBlock", Some(SUBNET_CIDR.into())),
        ("displayName", Some(NETWORK_NAME.into())),
        ("routeTableId", vcn.get("defaultRouteTableId").cloned()),
        ("securityListIds", Some(json!([vcn["defaultSecurityListId"]]))),
        ("prohibitPublicIpOnVnic", Some(false.into())),
    ]);
    let subnet = oci_post(ctx, format!("{core}/subnets"), Value::Object(body), options).await?;
    available_subnet(ctx, subnet, options).await
}

/// The subnet's id, once it is AVAILABLE.
async fn available_subnet(ctx: &OciContext, mut subnet: Value, options: &ProviderCallOptions) -> Result<Option<Value>> {
    if lifecycle(&subnet)? != Some("AVAILABLE") {
        subnet = wait_available(ctx, &format!("/subnets/{}", path_id(&subnet, "id")), "subnet", options).await?;
    }
    Ok(subnet.get("id").cloned())
}

// Instances

fn map_state(state: Option<&Value>) -> ProviderInstanceState {
    match state.and_then(Value::as_str) {
        Some("RUNNING") => ProviderInstanceState::Running,
        Some("PROVISIONING" | "STARTING" | "CREATING_IMAGE" | "MOVING") => ProviderInstanceState::Pending,
        Some("STOPPING" | "STOPPED") => ProviderInstanceState::Stopped,
        Some("TERMINATING" | "TERMINATED") => ProviderInstanceState::Gone,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

/// The context for a stored ref: its own region and compartment, the credentials' key.
fn ref_context(mut ctx: OciContext, ref_: &ProviderInstanceRef) -> OciContext {
    if let Some(region) = ref_.get("region").and_then(Value::as_str).filter(|region| is_region(region)) {
        ctx.region = region.to_owned();
    }
    if let Some(compartment_id) = ref_.get("compartmentId").and_then(Value::as_str).filter(|id| id.starts_with("ocid1.")) {
        ctx.compartment_id = compartment_id.to_owned();
    }
    ctx
}

fn ref_of(instance: &Value, region: &str) -> Result<ProviderInstanceRef> {
    Ok(object([
        ("instanceId", read(instance, &["id"])?.cloned()),
        ("region", Some(get_str(instance, &["region"]).filter(|region| is_region(region)).unwrap_or(region).into())),
        ("compartmentId", instance.get("compartmentId").cloned()),
        ("availabilityDomain", instance.get("availabilityDomain").cloned()),
    ]))
}

async fn get_instance(ctx: &OciContext, instance_id: &str, options: &ProviderCallOptions) -> Result<Value> {
    oci_get(ctx, instance_url(ctx, instance_id), options).await
}

/// The primary VNIC's public IP; best effort (`None` on any failure but the caller's abort).
async fn public_ip(ctx: &OciContext, instance_id: &str, options: &ProviderCallOptions) -> Result<Option<String>> {
    let lookup = async {
        let core = core_url(&ctx.region);
        let params = query(&[("compartmentId", &ctx.compartment_id), ("instanceId", instance_id)]);
        let attachments = oci_get(ctx, format!("{core}/vnicAttachments{params}"), options).await?;
        let mut attached: Vec<&Value> = items(Some(&attachments), "attachments.filter")?
            .iter()
            .filter(|entry| entry["lifecycleState"] == "ATTACHED" && truthy_opt(entry.get("vnicId")))
            .collect();
        let index = |entry: &Value| get_num(entry, &["nicIndex"]).unwrap_or(0.0);
        rt::sort::sort_by_num(&mut attached, |a, b| index(a) - index(b));
        for attachment in attached {
            let vnic = oci_get(ctx, format!("{core}/vnics/{}", path_id(attachment, "vnicId")), options).await?;
            if let Some(ip) = read(&vnic, &["publicIp"])?.and_then(Value::as_str).filter(|ip| !ip.is_empty()) {
                return Ok(Some(ip.to_owned()));
            }
        }
        Ok(None)
    };
    match lookup.await {
        Err(error) if options.signal.aborted() => Err(error),
        Err(_) => Ok(None),
        ip => ip,
    }
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "tenancyOcid".into(),
            label: "Tenancy OCID".into(),
            secret: false,
            placeholder: Some("ocid1.tenancy.oc1..aaaa…".into()),
            help: Some(
                "Profile menu → Tenancy: copy the OCID. Also shown in the configuration preview after adding an API key."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "userOcid".into(),
            label: "User OCID".into(),
            secret: false,
            placeholder: Some("ocid1.user.oc1..aaaa…".into()),
            help: Some(
                "Profile menu → My profile: copy the OCID of the user the API key belongs to."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "fingerprint".into(),
            label: "Key fingerprint".into(),
            secret: false,
            placeholder: Some("12:34:56:78:9a:bc:de:f0:12:34:56:78:9a:bc:de:f0".into()),
            help: Some(
                "My profile → API keys → Add API key (generate a key pair and download the private key); the fingerprint is listed next to the key."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "privateKey".into(),
            label: "Private key (PEM)".into(),
            secret: true,
            placeholder: Some("-----BEGIN PRIVATE KEY-----".into()),
            help: Some(
                "The whole unencrypted private key file downloaded when the API key was added, including the BEGIN and END lines."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "region".into(),
            label: "Region".into(),
            secret: false,
            placeholder: Some("eu-frankfurt-1".into()),
            help: Some(
                "The region identifier boxes run in (one of the tenancy's subscribed regions), e.g. eu-frankfurt-1 or us-ashburn-1."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "compartmentOcid".into(),
            label: "Compartment OCID".into(),
            secret: false,
            placeholder: Some("ocid1.compartment.oc1..aaaa…".into()),
            help: Some(
                "Where boxes and the shared orquester-boxes network are created. Empty = the tenancy's root compartment. The user needs to manage instances and virtual networks there."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`oracle_adapter`].
struct OracleAdapter;

/// TS `oracleAdapter`. It holds no state.
pub fn oracle_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(OracleAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for OracleAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Oracle
    }
    fn label(&self) -> &str {
        "Oracle Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.oracle.com/cloud/compute/"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.oracle.com/identity/domains/my-profile/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "After the 30-day free trial an Oracle Cloud account can only launch Always Free resources until it is upgraded to Pay As You Go. New tenancies have low compute service limits, and Ampere A1 capacity is often exhausted in popular regions — try another availability domain or shape.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let ctx = context(credentials)?;
            if oci_key_fingerprint(&ctx.key.private_key)? != ctx.fingerprint {
                return Err(input_error("the fingerprint does not belong to this private key"));
            }
            oci_get(&ctx, instances_url(&ctx, "1"), options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let ctx = context(credentials)?;
        let windows = is_windows_kind(kind);
        let core = core_url(&ctx.region);
        let domains = query(&[("compartmentId", &ctx.tenancy_id)]);
        let ads = oci_get(&ctx, format!("{}/availabilityDomains{domains}", identity_url(&ctx.region)), options).await?;
        let mut ad_names: Vec<String> = Vec::new();
        for ad in items(Some(&ads), "ads.map")? {
            ad_names.push(shown(read(ad, &["name"])?));
        }
        let shape_lists: Vec<_> = ad_names
            .iter()
            .map(|ad| {
                let params = query(&[("compartmentId", &ctx.compartment_id), ("availabilityDomain", ad), ("limit", PAGE_SIZE)]);
                listing(ctx.clone(), format!("{core}/shapes{params}"), options.clone())
            })
            .collect();
        let image_params = query(&[
            ("compartmentId", &ctx.compartment_id),
            ("operatingSystem", if windows { WINDOWS_OS } else { UBUNTU_OS }),
            ("lifecycleState", "AVAILABLE"),
            ("sortBy", "TIMECREATED"),
            ("sortOrder", "DESC"),
            ("limit", PAGE_SIZE),
        ]);
        let (shapes_by_ad, images, book) = try_join!(
            rt::spawn(rt::promise::all(shape_lists)),
            rt::spawn(listing(ctx.clone(), format!("{core}/images{image_params}"), options.clone())),
            {
                let options = options.clone();
                rt::spawn(async move { load_prices(&options).await })
            }
        )?;

        // One entry per offered shape: its limits (from the first AD listing it) and the ADs that list it.
        let mut shapes: IndexMap<&str, (&ShapeInfo, &Value, Vec<String>)> = IndexMap::new();
        for (ad, listed) in ad_names.iter().zip(&shapes_by_ad) {
            for shape in listed {
                let Some(info) = get_str(shape, &["shape"]).and_then(shape_info) else { continue };
                if shape["isFlexible"] == false || (windows && info.arm) {
                    continue;
                }
                shapes.entry(info.name).or_insert_with(|| (info, shape, Vec::new())).2.push(ad.clone());
            }
        }

        let mut sizes: Vec<BoxSizeOffer> = Vec::new();
        let mut used_ads: HashSet<&str> = HashSet::new();
        for (name, (info, shape, shape_ads)) in &shapes {
            used_ads.extend(shape_ads.iter().map(String::as_str));
            for (ocpus, memory_gb) in shape_configs(shape) {
                let vcpu = if info.arm { ocpus } else { ocpus * 2.0 };
                sizes.push(BoxSizeOffer {
                    id: format!("{name}:{ocpus}:{memory_gb}"),
                    label: format!("{name} — {ocpus} OCPU ({vcpu} vCPU {}), {memory_gb} GB", info.cpu),
                    vcpu,
                    ram_gb: memory_gb,
                    disk_gb: Some(boot_gb(windows) as f64),
                    gpu: None,
                    hourly_usd: Some(hourly_usd(info, ocpus, memory_gb, windows, &book)),
                    regions: shape_ads.clone(),
                });
            }
        }

        let regions = ad_names
            .iter()
            .filter(|ad| used_ads.contains(ad.as_str()))
            .map(|ad| BoxRegionOffer { id: ad.clone(), label: ad_label(ad, &ctx.region), country: None })
            .collect();

        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions,
            images: image_offers(&images, windows)?,
            price_source: if book.live { BoxPriceSource::Live } else { BoxPriceSource::Table },
        })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let ctx = context(credentials)?;
        let windows = is_windows_kind(request.kind);
        let (info, ocpus, memory_gb) = parse_size(&request.size)?;
        let shape = info.name;
        if windows && info.arm {
            return Err(input_error(format!("{shape} cannot run Windows")));
        }
        if request.region.is_empty() {
            return Err(input_error("an availability domain is required"));
        }

        // Every read (and the free shared network) before the one billable call.
        let image = resolve_image(&ctx, &image_choice(request.kind, request.image.as_deref())?, shape, options).await?;
        let book = load_prices(options).await?;
        let subnet_id = ensure_subnet(&ctx, options).await?;

        let mut metadata = json!({ "user_data": base64(&user_data_for(request.kind, &request.bootstrap)) });
        if !windows {
            metadata["ssh_authorized_keys"] = json!(request.ssh_public_key);
        }
        let body = json!({
            "availabilityDomain": request.region,
            "compartmentId": ctx.compartment_id,
            "displayName": request.name,
            "shape": shape,
            "shapeConfig": { "ocpus": rt::json::number(ocpus), "memoryInGBs": rt::json::number(memory_gb) },
            "sourceDetails": object([
                ("sourceType", Some("image".into())),
                ("imageId", image.get("id").cloned()),
                ("bootVolumeSizeInGBs", Some(json!(boot_gb(windows)))),
            ]),
            "createVnicDetails": object([
                ("subnetId", subnet_id),
                ("assignPublicIp", Some(true.into())),
                ("displayName", Some(json!(request.name))),
            ]),
            "metadata": metadata,
            "freeformTags": request.tags,
        });
        let data = oci_post(&ctx, format!("{}/instances", core_url(&ctx.region)), body, options).await?;
        Ok(ProviderCreateResult {
            ref_: ref_of(&data, &ctx.region)?,
            hourly_usd: Some(hourly_usd(info, ocpus, memory_gb, windows, &book)),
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
        let ctx = ref_context(context(credentials)?, ref_);
        let instance = match get_instance(&ctx, &instance_id, options).await {
            Ok(instance) => instance,
            Err(error) if !is_not_found(&error) => return Err(error),
            Err(_) => {
                // Oracle answers 404 `NotAuthorizedOrNotFound` for a missing instance and for one this key
                // may not read alike: gone only when the compartment's listing (which must work) lacks it.
                let instances = list_all(&ctx, &instances_url(&ctx, PAGE_SIZE), options).await?;
                let listed = instances.into_iter().find(|candidate| candidate["id"] == instance_id.as_str());
                match listed.filter(|listed| map_state(listed.get("lifecycleState")) != ProviderInstanceState::Gone) {
                    Some(listed) => listed,
                    None => {
                        return Ok(ProviderInstanceStatus {
                            state: ProviderInstanceState::Gone,
                            detail: Some("The instance no longer exists in Oracle Cloud".into()),
                            public_ip: None,
                            hourly_usd: None,
                        });
                    }
                }
            }
        };
        let lifecycle_state = read(&instance, &["lifecycleState"])?;
        let state = map_state(lifecycle_state);
        let running = state == ProviderInstanceState::Running;
        Ok(ProviderInstanceStatus {
            state,
            detail: (!running).then(|| format!("Oracle Cloud reports the instance {}", shown(lifecycle_state))),
            public_ip: if running { public_ip(&ctx, &instance_id, options).await? } else { None },
            hourly_usd: None,
        })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let ctx = ref_context(context(credentials)?, ref_);
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{}{}", instance_url(&ctx, &instance_id), query(&[("preserveBootVolume", "false")])),
            ok_statuses: vec![404],
            ..Default::default()
        };
        let Err(error) = oci_request(&ctx, request, options).await else { return Ok(()) };
        // A 409 while the instance is already terminating (or gone) is the outcome destroy wants.
        if error.downcast_ref::<ProviderHttpError>().is_none_or(|error| error.status != 409) {
            return Err(error);
        }
        match get_instance(&ctx, &instance_id, options).await {
            Ok(current) if !current.is_null() && map_state(current.get("lifecycleState")) != ProviderInstanceState::Gone => Err(error),
            Err(read_error) if !is_not_found(&read_error) => Err(read_error),
            _ => Ok(()),
        }
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let ctx = context(credentials)?;
        let instances = list_all(&ctx, &instances_url(&ctx, PAGE_SIZE), options).await?;
        let mut managed = Vec::new();
        for instance in instances.iter().filter(|instance| instance["lifecycleState"] != "TERMINATED") {
            let tag = get(instance, &["freeformTags", BOX_TAG_KEY]).filter(|tag| rt::json::truthy(tag)).map(|tag| shown(Some(tag)));
            let name = shown(instance.get("displayName"));
            if tag.is_none() && !is_managed_name(&name) {
                continue;
            }
            managed.push(ProviderManagedInstance {
                ref_: ref_of(instance, &ctx.region)?,
                box_id: managed_box_id(tag.as_deref(), &name),
                name,
                created_at: iso_time(instance.get("timeCreated"))?,
                state: map_state(instance.get("lifecycleState")),
            });
        }
        Ok(managed)
    }
}

#[cfg(test)]
#[path = "oracle_test.rs"]
mod oracle_test;
