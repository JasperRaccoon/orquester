//! Port of apps/daemon/src/boxes/providers/hetzner.ts
//!
//! Hetzner Cloud (https://docs.hetzner.cloud/reference/cloud). Linux boxes only.
//!
//! - Auth: a project API token (Read & Write) as a bearer token.
//! - Prices: `/server_types` carries per-location prices and `/pricing` the
//!   primary IPv4 price, both in EUR (`gross` = what the account pays).
//! - Marker: the `orquester-box=<boxId>` label; `label_selector` lists them.
//! - Bootstrap: cloud-init `user_data`. The primary IPs a create allocates are
//!   `auto_delete`, so deleting the server releases them too.
use super::gpu_common::{iso_time, object, present, shown};
use super::http::{ProviderMethod, ProviderRequest, is_not_found, provider_request};
use super::price_tables::{eur_to_usd, round_usd};
use super::vm_common::{
    BOX_TAG_KEY, RegionalSizeBase, assert_kind, base_size_id, finite, items, managed_box_id, number, offers_by_regional_price, read, ref_string,
    require_credential, sort_sizes, spread, validate_with,
};
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use rt::json::{get, truthy_opt};
use rt::uri::encode_uri_component;
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Hetzner";
const API: &str = "https://api.hetzner.cloud/v1";

const KINDS: &[BoxKind] = &[BoxKind::Linux];
const DEFAULT_IMAGE: &str = "ubuntu-24.04";
const PAGE_SIZE: i64 = 50;

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let token = require_credential(PROVIDER, credentials, "token", "API token")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]))
}

/// GET every page of a list endpoint.
async fn list_all(credentials: &ProviderCredentials, path: &str, key: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut page = "1".to_owned();
    loop {
        let separator = if path.contains('?') { "&" } else { "?" };
        let request = ProviderRequest {
            url: format!("{API}{path}{separator}page={page}&per_page={PAGE_SIZE}"),
            headers: headers(credentials)?,
            ..Default::default()
        };
        let data = provider_request(PROVIDER, request, options).await?.data;
        items.extend(spread(read(&data, &[key])?)?);
        match present(get(&data, &["meta", "pagination", "next_page"])) {
            Some(next) => page = shown(Some(next)),
            None => return Ok(items),
        }
    }
}

/// [`list_all`] running on its own, for a `Promise.all`.
fn listing(credentials: &ProviderCredentials, path: &'static str, key: &'static str, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move { list_all(&credentials, path, key, &options).await })
}

fn map_state(status: Option<&Value>) -> ProviderInstanceState {
    match status.and_then(Value::as_str) {
        Some("running") => ProviderInstanceState::Running,
        Some("initializing" | "starting" | "rebuilding" | "migrating") => ProviderInstanceState::Pending,
        Some("stopping" | "off") => ProviderInstanceState::Stopped,
        Some("deleting") => ProviderInstanceState::Gone,
        // `unknown` and states this adapter does not know are transient: Hetzner has no failure state.
        _ => ProviderInstanceState::Pending,
    }
}

/// Primary IPv4 hourly price (EUR) per location, from `/pricing`.
async fn ipv4_prices(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<IndexMap<String, f64>> {
    let request = ProviderRequest { url: format!("{API}/pricing"), headers: headers(credentials)?, ..Default::default() };
    let data = provider_request(PROVIDER, request, options).await?.data;
    let mut prices = IndexMap::new();
    let Some(primary_ips) = present(read(&data, &["pricing", "primary_ips"])?) else { return Ok(prices) };
    let ipv4 = items(Some(primary_ips), "data.pricing.primary_ips.find")?
        .iter()
        .find(|entry| entry.get("type").and_then(Value::as_str) == Some("ipv4"));
    for price in spread(ipv4.and_then(|entry| entry.get("prices")))? {
        prices.insert(shown(price.get("location")), number(read(&price, &["price_hourly", "gross"])?));
    }
    Ok(prices)
}

fn hourly_usd(prices: Option<&Value>, location: &str, ipv4: &IndexMap<String, f64>) -> Result<Option<f64>> {
    let price = prices.and_then(Value::as_array).and_then(|prices| {
        prices.iter().find(|entry| entry.get("location").and_then(Value::as_str) == Some(location))
    });
    let Some(price) = price else { return Ok(None) };
    let eur = number(read(price, &["price_hourly", "gross"])?) + ipv4.get(location).copied().unwrap_or(0.0);
    Ok(eur.is_finite().then(|| round_usd(eur_to_usd(eur))))
}

/// IPv4, else the server's IPv6 address (Hetzner reports its /64; the server holds `::1`).
fn public_ip(server: &Value) -> Option<String> {
    let ip = |family: &str| get(server, &["public_net", family, "ip"]).and_then(Value::as_str).filter(|ip| !ip.is_empty());
    ip("ipv4").map(str::to_owned).or_else(|| ip("ipv6").map(|ipv6| rt::re!(r"::\/\d+$").replace(ipv6, "::1")))
}

fn available_locations(server_type: &Value) -> Result<Vec<String>> {
    if let Some(locations) = server_type.get("locations").filter(|locations| rt::json::truthy(locations)) {
        return Ok(items(Some(locations), "type.locations.filter")?
            .iter()
            .filter(|entry| entry.get("available") != Some(&Value::Bool(false)) && !truthy_opt(entry.get("deprecation")))
            .map(|entry| shown(entry.get("name")))
            .collect());
    }
    Ok(items(server_type.get("prices"), "type.prices.map")?.iter().map(|price| shown(price.get("location"))).collect())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "token".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some(
            "In the Hetzner Console open a project → Security → API tokens and generate a Read & Write token. Boxes are created in that project."
                .into(),
        ),
        optional: None,
    }]
});

/// Hetzner Cloud: [`hetzner_adapter`].
struct HetznerAdapter;

/// TS `hetznerAdapter`. It holds no state.
pub fn hetzner_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(HetznerAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for HetznerAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Hetzner
    }
    fn label(&self) -> &str {
        "Hetzner Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.hetzner.com/cloud"
    }
    fn credentials_url(&self) -> &str {
        "https://console.hetzner.cloud/projects"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("New Hetzner accounts may be asked for an ID check before the first server can be created.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let request = ProviderRequest { url: format!("{API}/servers?per_page=1"), headers: headers(credentials)?, ..Default::default() };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let (types, locations, images, ipv4) = try_join!(
            listing(credentials, "/server_types", "server_types", options),
            listing(credentials, "/locations", "locations", options),
            listing(credentials, "/images?type=system&status=available", "images", options),
            {
                let (credentials, options) = (credentials.clone(), options.clone());
                rt::spawn(async move { ipv4_prices(&credentials, &options).await })
            }
        )?;

        let mut sizes = Vec::new();
        let mut used_locations: HashSet<String> = HashSet::new();
        for server_type in &types {
            if truthy_opt(read(server_type, &["deprecation"])?) {
                continue;
            }
            let available = available_locations(server_type)?;
            if available.is_empty() {
                continue;
            }
            let mut prices = IndexMap::new();
            for location in available {
                prices.insert(location.clone(), hourly_usd(server_type.get("prices"), &location, &ipv4)?);
                used_locations.insert(location);
            }
            let field = |key: &str| shown(server_type.get(key));
            let arch = if field("architecture") == "arm" { "Arm64" } else { "x86" };
            let name = field("name");
            let base = RegionalSizeBase {
                label: format!("{} — {} {} vCPU ({arch}), {} GB", name.to_uppercase(), field("cores"), field("cpu_type"), field("memory")),
                vcpu: number(server_type.get("cores")),
                ram_gb: number(server_type.get("memory")),
                disk_gb: finite(server_type.get("disk")),
                gpu: None,
            };
            sizes.extend(offers_by_regional_price(&base, &name, &prices));
        }

        let regions = locations
            .iter()
            .filter_map(|location| Some((location, location.get("name")?.as_str().filter(|name| used_locations.contains(*name))?)))
            .map(|(location, name)| BoxRegionOffer {
                id: name.to_owned(),
                label: format!("{} ({name})", shown(location.get("city"))),
                country: location.get("country").and_then(Value::as_str).map(str::to_owned),
            })
            .collect();

        // System images exist once per architecture under the same name, which is what create sends.
        let mut seen: HashSet<&str> = HashSet::new();
        let mut image_offers: Vec<BoxImageOffer> = Vec::new();
        for image in &images {
            let Some(name) = read(image, &["name"])?.and_then(Value::as_str).filter(|name| !name.is_empty()) else { continue };
            if truthy_opt(image.get("deprecated")) || seen.contains(name) {
                continue;
            }
            if !matches!(image.get("os_flavor").and_then(Value::as_str), Some("ubuntu" | "debian")) {
                continue;
            }
            seen.insert(name);
            image_offers.push(BoxImageOffer { id: name.to_owned(), label: shown(image.get("description")) });
        }
        rt::sort::sort_by(&mut image_offers, |a, b| {
            if a.id == DEFAULT_IMAGE {
                Ordering::Less
            } else if b.id == DEFAULT_IMAGE {
                Ordering::Greater
            } else {
                rt::intl::locale_compare(&b.id, &a.id)
            }
        });

        Ok(ProviderOffers { sizes: sort_sizes(sizes), regions, images: image_offers, price_source: BoxPriceSource::Live })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        assert_kind(PROVIDER, KINDS, request.kind)?;
        let auth = headers(credentials)?;
        // Read before the create so a pricing failure can never follow a billable create.
        let ipv4 = match ipv4_prices(credentials, options).await {
            Err(error) if options.signal.aborted() => return Err(error),
            prices => prices.unwrap_or_default(),
        };
        let create = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/servers"),
            headers: auth,
            attempts: Some(1),
            body: Some(json!({
                "name": request.name,
                "server_type": base_size_id(&request.size),
                "location": request.region,
                "image": request.image.as_deref().unwrap_or(DEFAULT_IMAGE),
                "user_data": request.bootstrap.cloud_init,
                "labels": request.tags,
                "start_after_create": true,
                "public_net": { "enable_ipv4": true, "enable_ipv6": true }
            })),
            ..Default::default()
        };
        let data = provider_request(PROVIDER, create, options).await?.data;
        // The response's root_password (set because no SSH key is attached) is dropped: no one logs in.
        Ok(ProviderCreateResult {
            ref_: object([
                ("serverId", read(&data, &["server", "id"])?.cloned()),
                ("location", Some(request.region.as_str().into())),
            ]),
            hourly_usd: hourly_usd(get(&data, &["server", "server_type", "prices"]), &request.region, &ipv4)?,
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let server_id = ref_string(PROVIDER, ref_, "serverId")?;
        let read_status = async {
            let request = ProviderRequest {
                url: format!("{API}/servers/{}", encode_uri_component(&server_id)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            let status = read(&data, &["server", "status"])?;
            let state = map_state(status);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("Hetzner reports the server {}", shown(status))),
                public_ip: public_ip(&data["server"]),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The server no longer exists in Hetzner Cloud".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let server_id = ref_string(PROVIDER, ref_, "serverId")?;
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/servers/{}", encode_uri_component(&server_id)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request(PROVIDER, request, options).await?;
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let path = format!("/servers?label_selector={}", encode_uri_component(BOX_TAG_KEY));
        let servers = list_all(credentials, &path, "servers", options).await?;
        servers
            .iter()
            .map(|server| {
                let location = present(get(server, &["location", "name"])).or_else(|| present(get(server, &["datacenter", "location", "name"])));
                let name = shown(read(server, &["name"])?);
                Ok(ProviderManagedInstance {
                    ref_: object([("serverId", server.get("id").cloned()), ("location", Some(location.cloned().unwrap_or_default()))]),
                    box_id: managed_box_id(read(server, &["labels", BOX_TAG_KEY])?.and_then(Value::as_str), &name),
                    name,
                    created_at: iso_time(server.get("created"))?,
                    state: map_state(server.get("status")),
                })
            })
            .collect()
    }
}
