//! Port of apps/daemon/src/boxes/providers/upcloud.ts
//!
//! UpCloud (https://developers.upcloud.com/1.3/). Linux boxes only.
//!
//! - Auth: an API token (`ucat_…`) as a bearer token, or the username and
//!   password of an API subaccount (HTTP Basic; UpCloud discourages it and
//!   needs API access enabled for that account).
//! - Prices: `/1.3/price` lists per-zone hourly prices in cents of the account
//!   currency (EUR or USD); `server_plan_<plan>` covers CPU, RAM, the plan's
//!   storage and one public IPv4. Cloud Native plans include no storage, so the
//!   root disk Orquester gives them is added at the `storage_maxiops` rate.
//! - Marker: the `orquester-box=<boxId>` label (`?label=orquester-box` lists
//!   them); title and hostname are `orq-<boxId>`.
//! - Bootstrap: cloud-init `user_data` with the metadata service on, which
//!   UpCloud's cloud-init templates require (as they require an SSH key — the
//!   request's throwaway public key).
//! - Windows is not offered: UpCloud ignores `user_data` and `login_user` on
//!   non-Linux templates and runs no first-boot script on its Windows
//!   templates, and custom Windows images need UpCloud's approval, so there is
//!   no unattended way to start `orq-agent` there.
//! - Destroy: a server must be stopped before it can be deleted; destroy hard
//!   stops it, polls until it is stopped (with a deadline), then deletes it
//!   together with its storage (`storages=1&backups=delete`).
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_providers_1::boxes::providers::gpu_common::object;
use orq_boxes_providers_1::boxes::providers::http::{ProviderHttpError, ProviderMethod, ProviderRequest, provider_request};
use orq_boxes_providers_1::boxes::providers::price_tables::{eur_to_usd, round_usd};
use orq_boxes_providers_1::boxes::providers::vm_common::{
    BOX_TAG_KEY, ProviderInputError, RegionalSizeBase, abortable_delay, assert_kind, base_size_id, base64, instance_ref, is_not_found, iso_or_null,
    items, managed_box_id, mb_to_gb, number, offers_by_regional_price, optional_credential, present, read, ref_string, shown, sort_sizes, spread,
    text, validate_with,
};
use rt::json::{get, truthy_opt};
use rt::uri::encode_uri_component;
use rt::{Error, Result, str16};
use serde_json::{Value, json};
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "UpCloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux];

/// How long the adapter polls ([`UPCLOUD_TIMING`]).
#[derive(Debug)]
pub struct UpcloudTiming {
    pub poll_ms: Cell<i64>,
    pub destroy_deadline_ms: Cell<i64>,
}
thread_local! {
    /// TS `upcloudTiming`: tests set it (`UPCLOUD_TIMING.with(|timing| timing.poll_ms.set(0))`), each for its own thread.
    pub static UPCLOUD_TIMING: UpcloudTiming =
        const { UpcloudTiming { poll_ms: Cell::new(3_000), destroy_deadline_ms: Cell::new(300_000) } };
}

const API: &str = "https://api.upcloud.com/1.3";
const PAGE_SIZE: usize = 100;
const MIN_MEMORY_MB: f64 = 1024.0;
/// Root disk for Cloud Native plans, which include none (GiB).
const CLOUD_NATIVE_DISK_GB: f64 = 40.0;
const CLOUD_NATIVE_TIER: &str = "maxiops";
const DEFAULT_IMAGE_PREFIX: &str = "Ubuntu Server 24.04";
const IMAGE_PREFIXES: [&str; 2] = ["Ubuntu Server", "Debian GNU/Linux"];

/// Hourly cents of the account currency per `amount` units.
#[derive(Clone, Copy)]
struct UpcloudPrice {
    amount: f64,
    price: f64,
}

/// Prices in one zone.
type ZonePrices = IndexMap<String, UpcloudPrice>;

/// Per-zone price maps and the account currency.
#[derive(Clone)]
struct PriceList {
    currency: String,
    zones: IndexMap<String, ZonePrices>,
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let authorization = match optional_credential(credentials, "token") {
        Some(token) => format!("Bearer {token}"),
        None => match (optional_credential(credentials, "username"), optional_credential(credentials, "password")) {
            (Some(username), Some(password)) => format!("Basic {}", base64(&format!("{username}:{password}"))),
            _ => return Err(ProviderInputError::new(PROVIDER, "an API token, or a username and password, is missing").into()),
        },
    };
    Ok(IndexMap::from([("Authorization".to_owned(), authorization)]))
}

/// One API call. UpCloud's general errors are `{"error": {"error_code", "error_message"}}`, which the shared helper does not read, so
/// the message is lifted here.
async fn up_request(credentials: &ProviderCredentials, request: ProviderRequest, options: &ProviderCallOptions) -> Result<Value> {
    let request = ProviderRequest { headers: headers(credentials)?, ..request };
    match provider_request(PROVIDER, request, options).await {
        Ok(response) => Ok(response.data),
        Err(error) => {
            if let Some(http) = error.downcast_ref::<ProviderHttpError>()
                && let Some(detail) = rt::json::get_str(&http.body, &["error", "error_message"]).map(str16::trim).filter(|detail| !detail.is_empty())
            {
                let message = format!("{PROVIDER}: {}", str16::slice(detail, 0, 300));
                return Err(ProviderHttpError::new(PROVIDER, http.status, message, http.body.clone()).into());
            }
            Err(error)
        }
    }
}

/// A GET of `url`.
fn reading(url: String) -> ProviderRequest {
    ProviderRequest { url, ..Default::default() }
}

async fn list_plans(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let data = up_request(credentials, reading(format!("{API}/plan")), options).await?;
    items(read(&data, &["plans", "plan"])?, "plans.filter").map(<[Value]>::to_vec)
}

async fn list_templates(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let data = up_request(credentials, reading(format!("{API}/storage/template")), options).await?;
    items(read(&data, &["storages", "storage"])?, "templates.filter").map(<[Value]>::to_vec)
}

/// [`list_plans`] running on its own, for a `Promise.all`.
fn plans_listing(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move { list_plans(&credentials, &options).await })
}

/// [`list_templates`] running on its own, for a `Promise.all`.
fn templates_listing(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move { list_templates(&credentials, &options).await })
}

async fn price_list(credentials: &ProviderCredentials, zone: Option<&str>, options: &ProviderCallOptions) -> Result<PriceList> {
    let url = match zone {
        None => format!("{API}/price"),
        Some(zone) => format!("{API}/price?zone={}", encode_uri_component(zone)),
    };
    let data = up_request(credentials, reading(url), options).await?;
    let mut zones = IndexMap::new();
    for entry in items(read(&data, &["prices", "zone"])?, "data.prices.zone")? {
        // The 1.3 docs put the price entries beside `name`; the OpenAPI schema nests them under `items`.
        let source = present(read(entry, &["items"])?).unwrap_or(entry);
        let mut prices = ZonePrices::new();
        for (key, value) in source.as_object().into_iter().flatten() {
            if let (Some(price), Some(amount)) = (value.get("price").and_then(Value::as_f64), value.get("amount").and_then(Value::as_f64))
                && amount > 0.0
            {
                prices.insert(key.clone(), UpcloudPrice { amount, price });
            }
        }
        zones.insert(shown(entry.get("name")), prices);
    }
    // Accounts bill in EUR unless set up otherwise; older answers carry no currency.
    let currency = present(get(&data, &["prices", "currency"])).map_or_else(|| "EUR".to_owned(), rt::json::string);
    Ok(PriceList { currency, zones })
}

fn is_cloud_native(plan: &Value) -> bool {
    plan.get("family").and_then(Value::as_str) == Some("cloud_native") || !truthy_opt(plan.get("storage_size"))
}

fn disk_gb(plan: &Value) -> f64 {
    if is_cloud_native(plan) { CLOUD_NATIVE_DISK_GB } else { number(plan.get("storage_size")) }
}

/// Hourly USD of a plan in one zone (plus its root disk on Cloud Native), `None` when the zone does not price it.
fn plan_hourly(plan: &Value, prices: Option<&ZonePrices>, currency: &str) -> Option<f64> {
    let prices = prices?;
    let server = prices.get(&format!("server_plan_{}", shown(plan.get("name"))))?;
    let mut cents = server.price / server.amount;
    if is_cloud_native(plan) {
        let storage = prices.get(&format!("storage_{CLOUD_NATIVE_TIER}"))?;
        cents += (storage.price / storage.amount) * CLOUD_NATIVE_DISK_GB;
    }
    let amount = cents / 100.0;
    match currency {
        "USD" => Some(round_usd(amount)),
        "EUR" => Some(round_usd(eur_to_usd(amount))),
        _ => None,
    }
}

fn plan_fits(plan: &Value) -> Result<bool> {
    let is = |key: &str, value: &str| plan.get(key).and_then(Value::as_str) == Some(value);
    read(plan, &["current_offering"])?;
    if is("current_offering", "no") || is("family", "gpu") || number(plan.get("gpu_amount")) > 0.0 {
        return Ok(false);
    }
    Ok(number(plan.get("memory_amount")) >= MIN_MEMORY_MB)
}

fn template_fits(template: &Value) -> Result<bool> {
    if read(template, &["access"])?.is_some_and(|access| access != "public") {
        return Ok(false);
    }
    if template.get("template_type").and_then(Value::as_str) != Some("cloud-init") {
        return Ok(false);
    }
    let title = template.get("title");
    if rt::re!(r"nvidia|cuda|gpu", "i").test(&shown(title)) {
        return Ok(false);
    }
    let title = text(title, "template.title.startsWith")?;
    Ok(IMAGE_PREFIXES.iter().any(|prefix| title.starts_with(prefix)))
}

/// The first of `list` that `fits`.
fn find(list: &[Value], fits: impl Fn(&Value) -> Result<bool>) -> Result<Option<&Value>> {
    for entry in list {
        if fits(entry)? {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

fn map_state(state: Option<&Value>) -> ProviderInstanceState {
    match state.and_then(Value::as_str) {
        Some("started") => ProviderInstanceState::Running,
        Some("maintenance") => ProviderInstanceState::Pending,
        Some("stopped") => ProviderInstanceState::Stopped,
        Some("pending_delete") => ProviderInstanceState::Gone,
        Some("error") => ProviderInstanceState::Error,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

fn zone_offer(id: &str, zone: &Value) -> BoxRegionOffer {
    let prefix = str16::slice(id, 0, 2).to_uppercase();
    BoxRegionOffer {
        id: id.to_owned(),
        label: format!("{} ({id})", shown(zone.get("description"))),
        country: Some(if prefix == "UK" { "GB".to_owned() } else { prefix }),
    }
}

fn public_ip(server: &Value) -> Option<String> {
    let addresses = get(server, &["ip_addresses", "ip_address"])?.as_array()?;
    let is = |entry: &Value, key: &str, value: &str| entry.get(key).and_then(Value::as_str) == Some(value);
    let public = |family: &str| addresses.iter().find(|entry| is(entry, "access", "public") && is(entry, "family", family));
    public("IPv4").or_else(|| public("IPv6"))?.get("address")?.as_str().map(str::to_owned)
}

fn box_id_label(server: &Value) -> Option<&str> {
    let labels = get(server, &["labels", "label"])?.as_array()?;
    labels.iter().find(|entry| entry.get("key").and_then(Value::as_str) == Some(BOX_TAG_KEY))?.get("value")?.as_str()
}

/// `/server/<uuid>`'s answer: `{ server }`.
async fn get_server(credentials: &ProviderCredentials, uuid: &str, options: &ProviderCallOptions) -> Result<Value> {
    up_request(credentials, reading(format!("{API}/server/{}", encode_uri_component(uuid))), options).await
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "API token".into(),
            secret: true,
            placeholder: Some("ucat_…".into()),
            help: Some(
                "In the UpCloud Control Panel open Account → API Tokens and create a token (shown once). Or leave this empty and enter an API subaccount's username and password."
                    .into(),
            ),
            optional: Some(true),
        },
        BoxProviderCredentialField {
            id: "username".into(),
            label: "Username".into(),
            secret: false,
            placeholder: None,
            help: Some(
                "Only without a token: an API subaccount (People page) with API access enabled."
                    .into(),
            ),
            optional: Some(true),
        },
        BoxProviderCredentialField {
            id: "password".into(),
            label: "Password".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "Only without a token: the subaccount's password."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`upcloud_adapter`].
struct UpcloudAdapter;

/// TS `upcloudAdapter`. It holds no state.
pub fn upcloud_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(UpcloudAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for UpcloudAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Upcloud
    }
    fn label(&self) -> &str {
        "UpCloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://upcloud.com"
    }
    fn credentials_url(&self) -> &str {
        "https://hub.upcloud.com/account/api-tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "UpCloud API tokens expire (365 days at most); save a new token here when the old one runs out.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, up_request(credentials, reading(format!("{API}/account")), options)).await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let (plans, prices, zones_data, templates) = try_join!(
            plans_listing(credentials, options),
            {
                let (credentials, options) = (credentials.clone(), options.clone());
                rt::spawn(async move { price_list(&credentials, None, &options).await })
            },
            {
                let (credentials, options) = (credentials.clone(), options.clone());
                rt::spawn(async move { up_request(&credentials, reading(format!("{API}/zone")), &options).await })
            },
            templates_listing(credentials, options)
        )?;

        let mut zones: Vec<(String, &Value)> = Vec::new();
        for zone in items(read(&zones_data, &["zones", "zone"])?, "zonesData.zones.zone.filter")? {
            if read(zone, &["public"])?.and_then(Value::as_str) == Some("yes") {
                zones.push((shown(zone.get("id")), zone));
            }
        }
        let mut used: HashSet<&str> = HashSet::new();
        let mut sizes = Vec::new();
        for plan in &plans {
            if !plan_fits(plan)? {
                continue;
            }
            let name = shown(plan.get("name"));
            // A zone that has no price for the plan does not sell it.
            let mut zone_prices = IndexMap::new();
            for (id, _) in &zones {
                let listed = prices.zones.get(id);
                if !listed.is_some_and(|listed| listed.contains_key(&format!("server_plan_{name}"))) {
                    continue;
                }
                zone_prices.insert(id.clone(), plan_hourly(plan, listed, &prices.currency));
                used.insert(id);
            }
            if zone_prices.is_empty() {
                continue;
            }
            let ram_gb = mb_to_gb(number(plan.get("memory_amount")));
            let family = if is_cloud_native(plan) { " Cloud Native" } else { "" };
            let base = RegionalSizeBase {
                label: format!("{name}{family} — {} vCPU, {} GB", shown(plan.get("core_number")), rt::num::to_string(ram_gb)),
                vcpu: number(plan.get("core_number")),
                ram_gb,
                disk_gb: Some(disk_gb(plan)),
                gpu: None,
            };
            sizes.extend(offers_by_regional_price(&base, &name, &zone_prices));
        }
        let mut images = Vec::new();
        for template in &templates {
            if template_fits(template)? {
                images.push(BoxImageOffer { id: shown(template.get("uuid")), label: shown(template.get("title")) });
            }
        }
        rt::sort::sort_by(&mut images, |a, b| {
            match (a.label.starts_with(DEFAULT_IMAGE_PREFIX), b.label.starts_with(DEFAULT_IMAGE_PREFIX)) {
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => rt::intl::locale_compare(&b.label, &a.label),
            }
        });
        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions: zones.iter().filter(|(id, _)| used.contains(id.as_str())).map(|(id, zone)| zone_offer(id, zone)).collect(),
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
        let plan_name = base_size_id(&request.size);
        // Every read happens before the create, so a failed read never follows a billable create.
        let (plans, templates) = try_join!(plans_listing(credentials, options), templates_listing(credentials, options))?;
        let named = |plan: &Value| Ok(read(plan, &["name"])?.and_then(Value::as_str) == Some(plan_name) && plan_fits(plan)?);
        let Some(plan) = find(&plans, named)? else {
            return Err(ProviderInputError::new(PROVIDER, format!("no plan {plan_name}")).into());
        };
        let wanted = rt::json::non_empty(request.image.as_deref());
        let template = find(&templates, |entry| match wanted {
            Some(image) => Ok(read(entry, &["uuid"])?.and_then(Value::as_str) == Some(image) && template_fits(entry)?),
            None => Ok(template_fits(entry)? && shown(entry.get("title")).starts_with(DEFAULT_IMAGE_PREFIX)),
        })?;
        let Some(template) = template else {
            let image = request.image.as_deref().unwrap_or(DEFAULT_IMAGE_PREFIX);
            return Err(ProviderInputError::new(PROVIDER, format!("no Linux template {image}")).into());
        };
        let prices = match price_list(credentials, Some(&request.region), options).await {
            Ok(prices) => Some(prices),
            Err(error) if options.signal.aborted() => return Err(error),
            Err(_) => None,
        };

        let template_size = present(template.get("size")).map_or(0.0, |size| number(Some(size)));
        let storage = object([
            ("action", Some("clone".into())),
            ("storage", template.get("uuid").cloned()),
            ("title", Some(format!("{}-disk", request.name).into())),
            ("size", Some(rt::json::number(rt::num::max(disk_gb(plan), template_size)))),
            ("tier", is_cloud_native(plan).then(|| CLOUD_NATIVE_TIER.into())),
        ]);
        let labels: Vec<Value> = request.tags.iter().map(|(key, value)| json!({ "key": key, "value": value })).collect();
        let create = ProviderRequest {
            method: Some(ProviderMethod::Post),
            attempts: Some(1),
            body: Some(json!({
                "server": {
                    "zone": request.region,
                    "title": request.name,
                    "hostname": request.name,
                    "plan": plan_name,
                    "labels": { "label": labels },
                    "metadata": "yes",
                    "user_data": request.bootstrap.cloud_init,
                    "login_user": { "create_password": "no", "ssh_keys": { "ssh_key": [request.ssh_public_key] } },
                    "password_delivery": "none",
                    "simple_backup": "no",
                    "storage_devices": { "storage_device": [storage] },
                    "networking": {
                        "interfaces": {
                            "interface": [
                                { "type": "public", "ip_addresses": { "ip_address": [{ "family": "IPv4" }] } },
                                { "type": "public", "ip_addresses": { "ip_address": [{ "family": "IPv6" }] } }
                            ]
                        }
                    }
                }
            })),
            ..reading(format!("{API}/server"))
        };
        let data = up_request(credentials, create, options).await?;
        Ok(ProviderCreateResult {
            ref_: instance_ref([("serverUuid", read(&data, &["server", "uuid"])?.cloned()), ("zone", Some(request.region.as_str().into()))]),
            hourly_usd: prices.and_then(|prices| plan_hourly(plan, prices.zones.get(&request.region), &prices.currency)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let uuid = ref_string(PROVIDER, ref_, "serverUuid")?;
        let read_status = async {
            let data = get_server(credentials, &uuid, options).await?;
            let reported = read(&data, &["server", "state"])?;
            let state = map_state(reported);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("UpCloud reports the server {}", shown(reported))),
                public_ip: public_ip(&data["server"]),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The server no longer exists in UpCloud".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let uuid = ref_string(PROVIDER, ref_, "serverUuid")?;
        let server_url = format!("{API}/server/{}", encode_uri_component(&uuid));
        let deadline = rt::time::now_ms() + UPCLOUD_TIMING.with(|timing| timing.destroy_deadline_ms.get());
        loop {
            let data = match get_server(credentials, &uuid, options).await {
                Err(error) if is_not_found(&error) => return Ok(()),
                data => data?,
            };
            let state = shown(read(&data, &["server", "state"])?);
            if state == "stopped" || state == "error" {
                // `storages=1` deletes the cloned disk with the server; there is nothing else to clean up.
                let delete = ProviderRequest {
                    method: Some(ProviderMethod::Delete),
                    ok_statuses: vec![404],
                    ..reading(format!("{server_url}?storages=1&backups=delete"))
                };
                up_request(credentials, delete, options).await?;
                return Ok(());
            }
            if state == "started" {
                let stop = ProviderRequest {
                    method: Some(ProviderMethod::Post),
                    body: Some(json!({ "stop_server": { "stop_type": "hard" } })),
                    ..reading(format!("{server_url}/stop"))
                };
                match up_request(credentials, stop, options).await {
                    Ok(_) => {}
                    Err(error) if is_not_found(&error) => return Ok(()),
                    // 409: already stopping, or in maintenance; the next poll sees where it went.
                    Err(error) if error.downcast_ref::<ProviderHttpError>().is_some_and(|http| http.status == 409) => {}
                    Err(error) => return Err(error),
                }
            }
            if rt::time::now_ms() >= deadline {
                return Err(Error::new(format!("{PROVIDER}: the server {uuid} did not stop in time (state {state})")));
            }
            abortable_delay(UPCLOUD_TIMING.with(|timing| timing.poll_ms.get()), &options.signal).await?;
        }
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let mut servers = Vec::new();
        let mut offset = 0;
        loop {
            let url = format!("{API}/server?label={}&limit={PAGE_SIZE}&offset={offset}", encode_uri_component(BOX_TAG_KEY));
            let data = up_request(credentials, reading(url), options).await?;
            let page = spread(read(&data, &["servers", "server"])?)?;
            let last = page.len() < PAGE_SIZE;
            servers.extend(page);
            if last {
                break;
            }
            offset += PAGE_SIZE;
        }
        servers
            .iter()
            .map(|server| {
                let title = shown(read(server, &["title"])?);
                Ok(ProviderManagedInstance {
                    ref_: instance_ref([("serverUuid", server.get("uuid").cloned()), ("zone", server.get("zone").cloned())]),
                    box_id: managed_box_id(box_id_label(server), &title),
                    name: title,
                    created_at: iso_or_null(server.get("created"))?,
                    state: map_state(server.get("state")),
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "upcloud_test.rs"]
mod upcloud_test;
