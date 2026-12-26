//! Port of apps/daemon/src/boxes/providers/vultr.ts
//!
//! Vultr (https://www.vultr.com/api/). Linux and Windows boxes.
//!
//! - Auth: an account API key as a bearer token. Vultr checks the caller's IP
//!   against the key's access-control list.
//! - Prices: `/plans` carries live hourly prices; the Windows licence fee is
//!   not in the API and comes from price-tables.ts.
//! - Marker: tags `orquester-box` (the list filter) and `orquester-box=<boxId>`;
//!   the label is the instance name.
//! - Bootstrap: Linux gets cloud-init `user_data`. Windows images run a Vultr
//!   "boot" startup script once at first boot (`C:\image\firstboot.cmd`, as
//!   Administrator); the script created for the box is a cmd/PowerShell
//!   polyglot that runs `powershell_script`, and is deleted with the box.
use super::gpu_common::object;
use super::http::{ProviderMethod, ProviderRequest, provider_request};
use super::price_tables::{VULTR_WINDOWS_LICENCE_USD_PER_VCPU_MONTH, monthly_to_hourly, round_usd};
use super::vm_common::{
    BOX_TAG_KEY, assert_kind, base64, instance_ref, is_managed_name, is_not_found, is_windows_kind, iso_or_null, items, managed_box_id, mb_to_gb,
    number, present, read, ref_string, require_credential, shown, sort_sizes, spread, text, validate_with,
};
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxBootstrap, BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials,
    ProviderInstanceRef, ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::abort::AbortSignal;
use rt::json::{get, truthy_opt};
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Vultr";
const API: &str = "https://api.vultr.com/v2";

const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::Windows];
const PAGE_SIZE: i64 = 500;
/// Vultr refuses Windows on plans below 2 GB of RAM.
const WINDOWS_MIN_RAM_MB: f64 = 2048.0;
const LINUX_MIN_RAM_MB: f64 = 1024.0;
const DEFAULT_LINUX_IMAGE: &str = "Ubuntu 24.04 LTS x64";
const DEFAULT_WINDOWS_IMAGE: &str = "Windows 2022 Standard x64";

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let key = require_credential(PROVIDER, credentials, "apiKey", "API key")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {key}"))]))
}

async fn list_all(credentials: &ProviderCredentials, path: &str, key: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut cursor = String::new();
    loop {
        let separator = if path.contains('?') { "&" } else { "?" };
        let after = if cursor.is_empty() { String::new() } else { format!("&cursor={}", encode_uri_component(&cursor)) };
        let request = ProviderRequest {
            url: format!("{API}{path}{separator}per_page={PAGE_SIZE}{after}"),
            headers: headers(credentials)?,
            ..Default::default()
        };
        let data = provider_request(PROVIDER, request, options).await?.data;
        items.extend(spread(read(&data, &[key])?)?);
        cursor = present(get(&data, &["meta", "links", "next"])).map_or_else(String::new, rt::json::string);
        if cursor.is_empty() {
            return Ok(items);
        }
    }
}

/// [`list_all`] running on its own, for a `Promise.all`.
fn listing(credentials: &ProviderCredentials, path: &'static str, key: &'static str, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move { list_all(&credentials, path, key, &options).await })
}

/// `server_status` values while Vultr is still installing the OS (power reads "stopped" meanwhile).
const INSTALLING_SERVER_STATUSES: &[&str] = &["none", "locked", "installingbooting"];

fn map_state(instance: &Value) -> ProviderInstanceState {
    let field = |key: &str| instance.get(key).and_then(Value::as_str).unwrap_or_default();
    let (status, power, server) = (field("status"), field("power_status"), field("server_status"));
    if status == "pending" {
        return ProviderInstanceState::Pending;
    }
    if status == "active" && power != "running" && INSTALLING_SERVER_STATUSES.contains(&server) {
        return ProviderInstanceState::Pending;
    }
    if status == "suspended" {
        return ProviderInstanceState::Stopped;
    }
    if status == "active" || status == "resizing" {
        return if power == "running" { ProviderInstanceState::Running } else { ProviderInstanceState::Stopped };
    }
    // A status this adapter does not know is transient: Vultr has no failure status.
    ProviderInstanceState::Pending
}

fn plan_hourly(plan: &Value, windows: bool) -> f64 {
    let base = match present(plan.get("hourly_cost")) {
        Some(hourly) => number(Some(hourly)),
        None => monthly_to_hourly(number(plan.get("monthly_cost"))),
    };
    let licence = if windows { monthly_to_hourly(VULTR_WINDOWS_LICENCE_USD_PER_VCPU_MONTH * number(plan.get("vcpu_count"))) } else { 0.0 };
    round_usd(base + licence)
}

/// Plans this kind can use: no GPU plans, no IPv6-only plans, enough RAM.
fn plan_fits(plan: &Value, windows: bool) -> Result<bool> {
    if truthy_opt(read(plan, &["gpu_type"])?) {
        return Ok(false);
    }
    if text(plan.get("id"), "plan.id.endsWith")?.ends_with("-v6") {
        return Ok(false);
    }
    if items(plan.get("locations"), "plan.locations.length")?.is_empty() {
        return Ok(false);
    }
    Ok(number(plan.get("ram")) >= if windows { WINDOWS_MIN_RAM_MB } else { LINUX_MIN_RAM_MB })
}

fn image_offers(os: &[Value], windows: bool) -> Vec<BoxImageOffer> {
    let wanted = |entry: &&Value| {
        let field = |key: &str| entry.get(key).and_then(Value::as_str);
        if windows {
            return field("family") == Some("windows") && field("arch") == Some("x64");
        }
        matches!(field("family"), Some("ubuntu" | "debian")) && field("arch") == Some("x64") && !rt::re!(r"\d\d\.10").test(&shown(entry.get("name")))
    };
    let preferred = if windows { DEFAULT_WINDOWS_IMAGE } else { DEFAULT_LINUX_IMAGE };
    let mut offers: Vec<BoxImageOffer> =
        os.iter().filter(wanted).map(|entry| BoxImageOffer { id: shown(entry.get("id")), label: shown(entry.get("name")) }).collect();
    rt::sort::sort_by(&mut offers, |a, b| {
        if a.label == preferred {
            Ordering::Less
        } else if b.label == preferred {
            Ordering::Greater
        } else {
            rt::intl::locale_compare(&b.label, &a.label)
        }
    });
    offers
}

/// The Windows boot script: cmd runs PowerShell, which reads this same file and runs everything after the marker line, so the
/// PowerShell script needs no cmd escaping and has no command-line length limit. The marker is split in the command so only the real
/// marker line matches.
pub fn vultr_windows_boot_script(bootstrap: &BoxBootstrap) -> String {
    let marker = "#ORQ-POWERSHELL-BEGIN";
    let command = concat!(
        "$t=[IO.File]::ReadAllText('%~f0');",
        "$m=[char]35+'ORQ-POWERSHELL-'+'BEGIN';",
        "$s=$t.Substring($t.IndexOf($m)+$m.Length);",
        "$f=Join-Path $env:TEMP 'orq-bootstrap.ps1';",
        "[IO.File]::WriteAllText($f,$s);",
        "& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $f;",
        "exit $LASTEXITCODE"
    );
    [
        "@echo off",
        &format!("powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \"{command}\""),
        "exit /b %ERRORLEVEL%",
        marker,
        &bootstrap.powershell_script,
    ]
    .join("\r\n")
}

async fn delete_startup_script(credentials: &ProviderCredentials, script_id: &str, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}/startup-scripts/{}", encode_uri_component(script_id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(())
}

async fn resolve_os_id(credentials: &ProviderCredentials, request: &ProviderCreateRequest, options: &ProviderCallOptions) -> Result<Option<Value>> {
    if let Some(image) = request.image.as_deref().filter(|image| rt::re!(r"^\d+$").test(image)) {
        return Ok(Some(rt::json::number(rt::num::number(image))));
    }
    let os = list_all(credentials, "/os", "os", options).await?;
    let default = if is_windows_kind(request.kind) { DEFAULT_WINDOWS_IMAGE } else { DEFAULT_LINUX_IMAGE };
    let wanted = request.image.as_deref().unwrap_or(default);
    match os.iter().find(|entry| entry.get("name").and_then(Value::as_str) == Some(wanted)) {
        Some(found) => Ok(found.get("id").cloned()),
        None => Err(Error::new(format!("{PROVIDER}: no OS image named {wanted}"))),
    }
}

fn tags_for(request: &ProviderCreateRequest) -> Vec<String> {
    std::iter::once(BOX_TAG_KEY.to_owned()).chain(request.tags.iter().map(|(key, value)| format!("{key}={value}"))).collect()
}

fn box_id_from_tags(tags: Option<&Value>) -> Option<&str> {
    let tags = tags?.as_array()?;
    tags.iter().filter_map(Value::as_str).find_map(|tag| tag.strip_prefix(BOX_TAG_KEY)?.strip_prefix('='))
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some(
            "Account → API: enable the API and copy the key. Under Access Control, allow this Orquester host's IP address (or any IPv4/IPv6).".into(),
        ),
        optional: None,
    }]
});

/// Vultr: [`vultr_adapter`].
struct VultrAdapter;

/// TS `vultrAdapter`. It holds no state.
pub fn vultr_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(VultrAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for VultrAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Vultr
    }
    fn label(&self) -> &str {
        "Vultr"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.vultr.com"
    }
    fn credentials_url(&self) -> &str {
        "https://my.vultr.com/settings/#settingsapi"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("The API key's access control list must allow this Orquester host's public IP.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let request = ProviderRequest { url: format!("{API}/instances?per_page=1"), headers: headers(credentials)?, ..Default::default() };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let windows = is_windows_kind(kind);
        let (plans, regions, os) = try_join!(
            listing(credentials, "/plans", "plans", options),
            listing(credentials, "/regions", "regions", options),
            listing(credentials, "/os", "os", options)
        )?;
        let mut used: HashSet<String> = HashSet::new();
        let mut sizes = Vec::new();
        for plan in &plans {
            if !plan_fits(plan, windows)? {
                continue;
            }
            let locations: Vec<String> = items(plan.get("locations"), "plan.locations")?.iter().map(rt::json::string).collect();
            used.extend(locations.iter().cloned());
            let id = shown(plan.get("id"));
            let ram_gb = mb_to_gb(number(plan.get("ram")));
            let disk_gb = number(plan.get("disk")) * present(plan.get("disk_count")).map_or(1.0, |count| number(Some(count)));
            sizes.push(BoxSizeOffer {
                label: format!("{id} — {} vCPU, {} GB", shown(plan.get("vcpu_count")), rt::num::to_string(ram_gb)),
                id,
                vcpu: number(plan.get("vcpu_count")),
                ram_gb,
                disk_gb: Some(disk_gb),
                gpu: None,
                hourly_usd: Some(plan_hourly(plan, windows)),
                regions: locations,
            });
        }
        let region_offers = regions
            .iter()
            .filter_map(|region| Some((region, region.get("id")?.as_str().filter(|id| used.contains(*id))?)))
            .map(|(region, id)| BoxRegionOffer {
                id: id.to_owned(),
                label: format!("{} ({id})", shown(region.get("city"))),
                country: region.get("country").and_then(Value::as_str).map(str::to_owned),
            })
            .collect();
        Ok(ProviderOffers {
            sizes: sort_sizes(sizes),
            regions: region_offers,
            images: image_offers(&os, windows),
            price_source: if windows { BoxPriceSource::Table } else { BoxPriceSource::Live },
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
        let auth = headers(credentials)?;
        let os_id = resolve_os_id(credentials, request, options).await?;
        // The price is read before anything billable exists; a failure here just leaves it unknown.
        let plan = match list_all(credentials, "/plans", "plans", options).await {
            Ok(plans) => plans.into_iter().find(|entry| entry.get("id").and_then(Value::as_str) == Some(&request.size)),
            Err(error) if options.signal.aborted() => return Err(error),
            Err(_) => None,
        };

        let mut script_id: Option<Value> = None;
        if windows {
            let script = ProviderRequest {
                method: Some(ProviderMethod::Post),
                url: format!("{API}/startup-scripts"),
                headers: auth.clone(),
                attempts: Some(1),
                body: Some(json!({ "name": request.name, "type": "boot", "script": base64(&vultr_windows_boot_script(&request.bootstrap)) })),
                ..Default::default()
            };
            let data = provider_request(PROVIDER, script, options).await?.data;
            // `null` is no script: nothing to clean up, and no field of the ref.
            script_id = present(read(&data, &["startup_script", "id"])?).cloned();
        }

        let mut body = object([
            ("region", Some(json!(request.region))),
            ("plan", Some(json!(request.size))),
            ("os_id", os_id),
            ("label", Some(json!(request.name))),
            ("hostname", Some(json!(if windows { rt::str16::slice(&request.name, 0, 15) } else { request.name.as_str().into() }))),
            ("tags", Some(json!(tags_for(request)))),
            ("enable_ipv6", Some(json!(true))),
            ("backups", Some(json!("disabled"))),
            ("activation_email", Some(json!(false))),
        ]);
        if windows {
            body.insert("script_id".into(), json!(script_id));
        } else {
            body.insert("user_data".into(), base64(&request.bootstrap.cloud_init).into());
        }

        let create = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/instances"),
            headers: auth,
            attempts: Some(1),
            body: Some(body.into()),
            ..Default::default()
        };
        let created = async {
            let data = provider_request(PROVIDER, create, options).await?.data;
            Ok::<_, Error>(read(&data, &["instance"])?.cloned())
        };
        let instance = match created.await {
            Ok(instance) => instance,
            Err(error) => {
                // No instance means nothing references the script; leave nothing behind.
                if let Some(script_id) = &script_id {
                    let cleanup = ProviderCallOptions { signal: AbortSignal::timeout(30_000) };
                    let _ = delete_startup_script(credentials, &rt::json::string(script_id), &cleanup).await;
                }
                return Err(error);
            }
        };

        let password = instance.as_ref().and_then(|instance| instance.get("default_password")).and_then(Value::as_str);
        Ok(ProviderCreateResult {
            ref_: instance_ref([("instanceId", read(instance.as_ref(), &["id"])?.cloned()), ("startupScriptId", script_id)]),
            hourly_usd: plan.map(|plan| plan_hourly(&plan, windows)),
            // Linux root passwords are dropped (no one logs in); the Windows Administrator password is kept on the host.
            windows_password: password.filter(|password| windows && !password.is_empty()).map(str::to_owned),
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
                url: format!("{API}/instances/{}", encode_uri_component(&instance_id)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            let status = shown(read(&data, &["instance", "status"])?);
            let instance = &data["instance"];
            let state = map_state(instance);
            let ip = |key: &str| instance.get(key).and_then(Value::as_str).filter(|ip| !ip.is_empty());
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running)
                    .then(|| format!("Vultr reports the instance {status}, power {}", shown(instance.get("power_status")))),
                public_ip: ip("main_ip").filter(|ip| *ip != "0.0.0.0").or_else(|| ip("v6_main_ip")).map(str::to_owned),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The instance no longer exists in Vultr".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let instance_id = ref_string(PROVIDER, ref_, "instanceId")?;
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/instances/{}", encode_uri_component(&instance_id)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request(PROVIDER, request, options).await?;
        if let Some(script_id) = ref_.get("startupScriptId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            delete_startup_script(credentials, script_id, options).await?;
        }
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        // Every instance, filtered here: tags are the marker, the `orq-` label the fallback.
        let (instances, scripts) = try_join!(
            listing(credentials, "/instances", "instances", options),
            listing(credentials, "/startup-scripts", "startup_scripts", options)
        )?;
        // A Windows box's boot script carries the instance's name; the ref lets destroy delete it too.
        let mut script_by_name: IndexMap<String, Option<Value>> = IndexMap::new();
        for script in &scripts {
            script_by_name.insert(shown(read(script, &["name"])?), script.get("id").cloned());
        }
        let mut managed = Vec::new();
        for instance in &instances {
            let label = shown(read(instance, &["label"])?);
            let tagged = get(instance, &["tags"]).and_then(Value::as_array).is_some_and(|tags| tags.iter().any(|tag| tag == BOX_TAG_KEY));
            if !tagged && !is_managed_name(&label) {
                continue;
            }
            let script_id = script_by_name.get(&label).cloned().flatten();
            managed.push(ProviderManagedInstance {
                ref_: instance_ref([("instanceId", instance.get("id").cloned()), ("startupScriptId", script_id)]),
                box_id: managed_box_id(box_id_from_tags(instance.get("tags")), &label),
                name: label,
                created_at: iso_or_null(instance.get("date_created"))?,
                state: map_state(instance),
            });
        }
        Ok(managed)
    }
}
