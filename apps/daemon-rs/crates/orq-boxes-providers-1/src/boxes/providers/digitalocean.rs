//! Port of apps/daemon/src/boxes/providers/digitalocean.ts
//!
//! DigitalOcean (https://docs.digitalocean.com/reference/api/digitalocean/).
//! Linux and Linux + GPU Droplets.
//!
//! - Auth: a personal access token as a bearer token. Custom scopes need
//!   droplet create/read/delete, ssh_key create/read/delete, tag create/read,
//!   sizes, regions and image read.
//! - Prices: `/v2/sizes` carries live hourly USD prices and the regions each
//!   size can be created in.
//! - Marker: tags `orquester-box` (the list filter, `tag_name=`) and
//!   `orquester-box:<boxId>` (DO tag names allow only letters, digits, `:`,
//!   `-` and `_`, so the value follows a colon instead of `=`).
//! - Bootstrap: cloud-init `user_data` (plain text, ≤ 64 KiB).
//! - SSH key: a Droplet created without one gets a root password that DO
//!   emails to the account owner, once per box. To avoid that mail the box's
//!   throwaway public key is registered as an account key named after the box
//!   and deleted with it.
//! - GPU Droplets boot DO's AI/ML-ready image (drivers and CUDA preinstalled);
//!   its slug depends on the plan (single NVIDIA GPU, 8 NVIDIA GPUs, AMD), so
//!   the offered image is a virtual id resolved per size at create.
use super::gpu_common::{iso_time, object, present, shown};
use super::http::{ProviderMethod, ProviderRequest, is_not_found, provider_request};
use super::price_tables::round_usd;
use super::vm_common::{
    BOX_TAG_KEY, assert_kind, finite, is_gpu_kind, is_managed_name, items, managed_box_id, mb_to_gb, number, read, ref_string, require_credential,
    sort_sizes, spread, text, validate_with,
};
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxGpuInfo, BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer,
};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::abort::AbortSignal;
use rt::json::{get, truthy_opt};
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "DigitalOcean";
const API: &str = "https://api.digitalocean.com/v2";

const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::LinuxGpu];
const PAGE_SIZE: i64 = 200;
const LINUX_MIN_MEMORY_MB: f64 = 1024.0;
/// Virtual image id for GPU plans: DO's AI/ML-ready image matching the plan (see [`gpu_image_slug`]).
const GPU_IMAGE: &str = "gpu-ai-ml-ready";

const LINUX_IMAGES: &[(&str, &str)] =
    &[("ubuntu-24-04-x64", "Ubuntu 24.04 LTS"), ("ubuntu-22-04-x64", "Ubuntu 22.04 LTS"), ("debian-12-x64", "Debian 12")];
const GPU_IMAGES: &[(&str, &str)] = &[(GPU_IMAGE, "AI/ML-ready Ubuntu (GPU drivers and CUDA)")];

/// Region slug prefix → ISO country; DO's region objects carry only a display name.
fn region_country(prefix: &str) -> Option<&'static str> {
    match prefix {
        "nyc" | "sfo" | "atl" | "ric" => Some("US"),
        "tor" => Some("CA"),
        "lon" => Some("GB"),
        "ams" => Some("NL"),
        "fra" => Some("DE"),
        "sgp" => Some("SG"),
        "blr" => Some("IN"),
        "syd" => Some("AU"),
        _ => None,
    }
}

fn headers(credentials: &ProviderCredentials) -> Result<IndexMap<String, String>> {
    let token = require_credential(PROVIDER, credentials, "token", "API token")?;
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]))
}

/// GET every page of a list endpoint (`links.pages.next` marks a further page).
async fn list_all(credentials: &ProviderCredentials, path: &str, key: &str, options: &ProviderCallOptions) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut page = 1;
    loop {
        let separator = if path.contains('?') { "&" } else { "?" };
        let request = ProviderRequest {
            url: format!("{API}{path}{separator}page={page}&per_page={PAGE_SIZE}"),
            headers: headers(credentials)?,
            ..Default::default()
        };
        let data = provider_request(PROVIDER, request, options).await?.data;
        items.extend(spread(read(&data, &[key])?)?);
        if !truthy_opt(get(&data, &["links", "pages", "next"])) {
            return Ok(items);
        }
        page += 1;
    }
}

/// [`list_all`] running on its own, for a `Promise.all`.
fn listing(credentials: &ProviderCredentials, path: &'static str, key: &'static str, options: &ProviderCallOptions) -> rt::Promise<Result<Vec<Value>>> {
    let (credentials, options) = (credentials.clone(), options.clone());
    rt::spawn(async move { list_all(&credentials, path, key, &options).await })
}

fn map_state(status: Option<&Value>) -> ProviderInstanceState {
    match status.and_then(Value::as_str) {
        Some("active") => ProviderInstanceState::Running,
        Some("new") => ProviderInstanceState::Pending,
        Some("off") => ProviderInstanceState::Stopped,
        Some("archive") => ProviderInstanceState::Gone,
        // A state this adapter does not know is taken as transient: only a failure state destroys a box.
        _ => ProviderInstanceState::Pending,
    }
}

fn public_ip(droplet: &Value) -> Option<String> {
    let first = |family: &str| {
        let networks = get(droplet, &["networks", family])?.as_array()?;
        networks.iter().find(|network| get(network, &["type"]).and_then(Value::as_str) == Some("public"))?.get("ip_address")?.as_str()
    };
    first("v4").filter(|ip| !ip.is_empty()).or_else(|| first("v6")).map(str::to_owned)
}

fn is_gpu_size(size: &Value) -> Result<bool> {
    Ok(number(get(size, &["gpu_info", "count"])) > 0.0 || text(size.get("slug"), "size.slug.startsWith")?.starts_with("gpu-"))
}

/// `nvidia_rtx_4000_ada` → `NVIDIA RTX 4000 ADA`.
fn gpu_model(model: &str) -> String {
    model.split('_').filter(|part| !part.is_empty()).map(str::to_uppercase).collect::<Vec<_>>().join(" ")
}

fn gpu_info(size: &Value) -> Result<Option<BoxGpuInfo>> {
    let Some(info) = size.get("gpu_info").filter(|info| rt::json::truthy(info)) else { return Ok(None) };
    let count = number(info.get("count"));
    if count <= 0.0 {
        return Ok(None);
    }
    let vram = info.get("vram");
    let mut vram_gb = finite(vram.and_then(|vram| vram.get("amount"))).map(|amount| {
        let unit = shown(vram.and_then(|vram| vram.get("unit")));
        if rt::re!(r"^mi?b$", "i").test(&unit) { rt::num::round(amount / 1024.0) } else { amount }
    });
    // Multi-GPU plans may report the plan's total (the `-640gb` of `gpu-h100x8-640gb`); offers show VRAM per GPU.
    let slug = shown(size.get("slug"));
    let slug_total = rt::re!(r"-(\d+)gb$").exec(&slug).map(|found| rt::num::number(found.str(1)));
    if let Some(total) = vram_gb
        && count > 1.0
        && Some(total) == slug_total
    {
        vram_gb = Some(rt::num::round(total / count));
    }
    Ok(Some(BoxGpuInfo { model: gpu_model(text(info.get("model"), "model.split")?), count: count as i64, vram_gb }))
}

/// The AI/ML-ready image for a GPU plan, per DO's recommended GPU setup: `gpu-amd-base` for AMD GPUs, `gpu-h100x8-base` for 8-GPU
/// NVIDIA plans and `gpu-h100x1-base` for every single-GPU NVIDIA plan (whatever the GPU model).
fn gpu_image_slug(slug: &str, gpu_info: Option<&Value>) -> &'static str {
    let model = present(gpu_info.and_then(|info| info.get("model"))).map_or_else(String::new, rt::json::string);
    if rt::re!(r"^amd", "i").test(&model) || rt::re!(r"^gpu-mi\d").test(slug) {
        return "gpu-amd-base";
    }
    let count = match present(gpu_info.and_then(|info| info.get("count"))) {
        Some(count) => number(Some(count)),
        None if rt::re!(r"x8-").test(slug) => 8.0,
        None => 1.0,
    };
    if count >= 8.0 { "gpu-h100x8-base" } else { "gpu-h100x1-base" }
}

fn size_label(size: &Value, gpu: Option<&BoxGpuInfo>) -> String {
    let ram_gb = rt::num::to_string(mb_to_gb(number(size.get("memory"))));
    let gpu_text = gpu.map_or_else(String::new, |gpu| {
        let vram = gpu.vram_gb.filter(|vram| *vram != 0.0).map_or_else(String::new, |vram| format!(" {} GB", rt::num::to_string(vram)));
        format!(", {}× {}{vram}", gpu.count, gpu.model)
    });
    format!("{} — {}, {} vCPU, {ram_gb} GB{gpu_text}", shown(size.get("slug")), shown(size.get("description")), shown(size.get("vcpus")))
}

fn size_fits(size: &Value, gpu: bool) -> Result<bool> {
    if !truthy_opt(read(size, &["available"])?) || items(size.get("regions"), "size.regions.length")?.is_empty() {
        return Ok(false);
    }
    if is_gpu_size(size)? != gpu {
        return Ok(false);
    }
    Ok(gpu || number(size.get("memory")) >= LINUX_MIN_MEMORY_MB)
}

fn box_id_from_tags(tags: Option<&Value>) -> Option<&str> {
    let tags = tags?.as_array()?;
    tags.iter().filter_map(Value::as_str).find_map(|tag| tag.strip_prefix(BOX_TAG_KEY)?.strip_prefix(':'))
}

fn tags_for(request: &ProviderCreateRequest) -> Vec<String> {
    std::iter::once(BOX_TAG_KEY.to_owned()).chain(request.tags.iter().map(|(key, value)| format!("{key}:{value}"))).collect()
}

async fn delete_ssh_key(credentials: &ProviderCredentials, key_id: &str, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest {
        method: Some(ProviderMethod::Delete),
        url: format!("{API}/account/keys/{}", encode_uri_component(key_id)),
        headers: headers(credentials)?,
        ok_statuses: vec![404],
        ..Default::default()
    };
    provider_request(PROVIDER, request, options).await?;
    Ok(())
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "API token".into(),
            secret: true,
            placeholder: Some("dop_v1_…".into()),
            help: Some("API → Tokens → Generate New Token. Full Access works; with custom scopes grant droplet (create, read, delete), ssh_key (create, read, delete), tag (create, read), sizes, regions and image read. Boxes go into the team's default project.".into()),
            optional: None,
        },
    ]
});

/// DigitalOcean: [`digitalocean_adapter`].
struct DigitaloceanAdapter;

/// TS `digitaloceanAdapter`. It holds no state.
pub fn digitalocean_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(DigitaloceanAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for DigitaloceanAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Digitalocean
    }
    fn label(&self) -> &str {
        "DigitalOcean"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.digitalocean.com"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.digitalocean.com/account/api/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "GPU Droplets depend on the account's resource tier (new accounts may have a GPU limit of 0): request an increase in the control panel, and ask support for access before using AMD GPUs.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        validate_with(options, async {
            let request = ProviderRequest { url: format!("{API}/droplets?per_page=1"), headers: headers(credentials)?, ..Default::default() };
            provider_request(PROVIDER, request, options).await
        })
        .await
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        assert_kind(PROVIDER, KINDS, kind)?;
        let gpu = is_gpu_kind(kind);
        let (sizes, regions) =
            try_join!(listing(credentials, "/sizes", "sizes", options), listing(credentials, "/regions", "regions", options))?;
        let mut open: HashSet<&str> = HashSet::new();
        for region in &regions {
            if truthy_opt(read(region, &["available"])?) {
                open.extend(region.get("slug").and_then(Value::as_str));
            }
        }
        let mut used: HashSet<String> = HashSet::new();
        let mut offers = Vec::new();
        for size in &sizes {
            if !size_fits(size, gpu)? {
                continue;
            }
            let size_regions: Vec<String> = items(size.get("regions"), "size.regions.filter")?
                .iter()
                .filter_map(Value::as_str)
                .filter(|region| open.contains(region))
                .map(str::to_owned)
                .collect();
            if size_regions.is_empty() {
                continue;
            }
            used.extend(size_regions.iter().cloned());
            let info = gpu_info(size)?;
            offers.push(BoxSizeOffer {
                id: shown(size.get("slug")),
                label: size_label(size, info.as_ref()),
                vcpu: number(size.get("vcpus")),
                ram_gb: mb_to_gb(number(size.get("memory"))),
                disk_gb: finite(size.get("disk")),
                gpu: info,
                hourly_usd: finite(size.get("price_hourly")).map(round_usd),
                regions: size_regions,
            });
        }
        let region_offers = regions
            .iter()
            .filter_map(|region| Some((region, region.get("slug")?.as_str().filter(|slug| used.contains(*slug))?)))
            .map(|(region, slug)| BoxRegionOffer {
                id: slug.to_owned(),
                label: format!("{} ({slug})", shown(region.get("name"))),
                country: region_country(&rt::re!(r"\d+$").replace(slug, "")).map(str::to_owned),
            })
            .collect();
        let images = if gpu { GPU_IMAGES } else { LINUX_IMAGES };
        Ok(ProviderOffers {
            sizes: sort_sizes(offers),
            regions: region_offers,
            images: images.iter().map(|(id, label)| BoxImageOffer { id: (*id).to_owned(), label: (*label).to_owned() }).collect(),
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
        let gpu = is_gpu_kind(request.kind);
        let auth = headers(credentials)?;
        // Read before anything billable exists: the price, and for GPU plans the image matching the plan.
        let size = match list_all(credentials, "/sizes", "sizes", options).await {
            Ok(sizes) => sizes.into_iter().find(|entry| entry.get("slug").and_then(Value::as_str) == Some(&request.size)),
            Err(error) if options.signal.aborted() => return Err(error),
            Err(_) => None,
        };
        let mut image = request.image.as_deref().unwrap_or(if gpu { GPU_IMAGE } else { LINUX_IMAGES[0].0 });
        if image == GPU_IMAGE {
            image = gpu_image_slug(&request.size, size.as_ref().and_then(|size| size.get("gpu_info")));
        }

        let key_request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/account/keys"),
            headers: auth.clone(),
            attempts: Some(1),
            body: Some(json!({ "name": request.name, "public_key": request.ssh_public_key })),
            ..Default::default()
        };
        let key_data = provider_request(PROVIDER, key_request, options).await?.data;
        let key_id = read(&key_data, &["ssh_key", "id"])?;
        let ssh_key_id = shown(key_id);

        let droplet_request = ProviderRequest {
            method: Some(ProviderMethod::Post),
            url: format!("{API}/droplets"),
            headers: auth,
            attempts: Some(1),
            body: Some(json!({
                "name": request.name,
                "region": request.region,
                "size": request.size,
                "image": image,
                "ssh_keys": [key_id],
                "user_data": request.bootstrap.cloud_init,
                "tags": tags_for(request),
                "ipv6": true,
                "monitoring": false,
                "backups": false
            })),
            ..Default::default()
        };
        let created = async {
            let data = provider_request(PROVIDER, droplet_request, options).await?.data;
            Ok::<_, Error>(read(&data, &["droplet"])?.cloned())
        };
        let droplet = match created.await {
            Ok(droplet) => droplet,
            Err(error) => {
                // No Droplet means nothing uses the key; leave nothing behind.
                let _ = delete_ssh_key(credentials, &ssh_key_id, &ProviderCallOptions { signal: AbortSignal::timeout(30_000) }).await;
                return Err(error);
            }
        };

        let hourly = match present(size.as_ref().and_then(|size| size.get("price_hourly"))) {
            Some(hourly) => finite(Some(hourly)),
            None => finite(present(read(droplet.as_ref(), &["size"])?).and_then(|size| size.get("price_hourly"))),
        };
        Ok(ProviderCreateResult {
            ref_: object([
                ("dropletId", read(droplet.as_ref(), &["id"])?.cloned()),
                ("region", Some(request.region.as_str().into())),
                ("sshKeyId", Some(ssh_key_id.into())),
            ]),
            hourly_usd: hourly.map(round_usd),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let droplet_id = ref_string(PROVIDER, ref_, "dropletId")?;
        let read_status = async {
            let request = ProviderRequest {
                url: format!("{API}/droplets/{}", encode_uri_component(&droplet_id)),
                headers: headers(credentials)?,
                ..Default::default()
            };
            let data = provider_request(PROVIDER, request, options).await?.data;
            let status = read(&data, &["droplet", "status"])?;
            let state = map_state(status);
            Ok(ProviderInstanceStatus {
                state,
                detail: (state != ProviderInstanceState::Running).then(|| format!("DigitalOcean reports the Droplet {}", shown(status))),
                public_ip: public_ip(&data["droplet"]),
                hourly_usd: None,
            })
        };
        match read_status.await {
            Err(error) if is_not_found(&error) => Ok(ProviderInstanceStatus {
                state: ProviderInstanceState::Gone,
                detail: Some("The Droplet no longer exists in DigitalOcean".into()),
                public_ip: None,
                hourly_usd: None,
            }),
            status => status,
        }
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let droplet_id = ref_string(PROVIDER, ref_, "dropletId")?;
        let request = ProviderRequest {
            method: Some(ProviderMethod::Delete),
            url: format!("{API}/droplets/{}", encode_uri_component(&droplet_id)),
            headers: headers(credentials)?,
            ok_statuses: vec![404],
            ..Default::default()
        };
        provider_request(PROVIDER, request, options).await?;
        // The key only matters at create; it can go whether or not the Droplet is fully deleted yet.
        if let Some(key_id) = ref_.get("sshKeyId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            return delete_ssh_key(credentials, key_id, options).await;
        }
        // Instances found by the reconciler carry the box name instead: delete every key registered under it.
        if let Some(name) = ref_.get("sshKeyName").and_then(Value::as_str).filter(|name| is_managed_name(name)) {
            let keys = list_all(credentials, "/account/keys", "ssh_keys", options).await?;
            for key in keys.iter().filter(|entry| entry.get("name").and_then(Value::as_str) == Some(name)) {
                delete_ssh_key(credentials, &shown(key.get("id")), options).await?;
            }
        }
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let path = format!("/droplets?tag_name={}", encode_uri_component(BOX_TAG_KEY));
        let droplets = list_all(credentials, &path, "droplets", options).await?;
        droplets
            .iter()
            .map(|droplet| {
                let name = read(droplet, &["name"])?;
                let region = present(get(droplet, &["region", "slug"])).cloned().unwrap_or_default();
                Ok(ProviderManagedInstance {
                    ref_: object([("dropletId", droplet.get("id").cloned()), ("region", Some(region)), ("sshKeyName", name.cloned())]),
                    name: shown(name),
                    box_id: managed_box_id(box_id_from_tags(droplet.get("tags")), &shown(name)),
                    created_at: iso_time(droplet.get("created_at"))?,
                    state: map_state(droplet.get("status")),
                })
            })
            .collect()
    }
}
