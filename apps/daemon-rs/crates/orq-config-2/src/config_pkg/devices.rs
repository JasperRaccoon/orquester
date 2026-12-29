//! Port of packages/config/src/devices.ts
//!
//! Devices ("Device simulators" plugin): persisted stores.
//!
//! - `devices.json` ([`parse_devices_settings_file`]): the owner's Settings → Devices choices. Tolerant: a field this build
//!   cannot read falls back to its default on its own, and every key it does not know (at any level) is kept on rewrite.
//! - `device-leases.json` ([`parse_device_leases_file`]): every live lease, read entry by entry; an entry this build cannot
//!   read is kept verbatim.
//! - `device-pool.json` ([`parse_device_pool_state_file`]): the pool's own record.
//!
//! Enum-like lease fields are plain strings here so a record from a newer build is never dropped; readers narrow them with
//! the `is_device_*` guards of the API package.
//!
//! In Rust the unknown keys of each passthrough object are its `extra` map (empty in a fresh value).
use indexmap::{IndexMap, IndexSet};
use rt::json;
use rt::num;
use rt::{Error, Regex, Result, str16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;
use zod::{Schema, Val, z};

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

pub const DEVICES_SETTINGS_VERSION: i64 = 1;

/// Android profiles a fresh install offers (ids of the API's `DEVICE_PROFILES`).
pub const DEFAULT_ANDROID_DEVICE_PROFILE_IDS: &[&str] = &["pixel-9", "pixel-tablet", "pixel-fold"];
/// iOS profiles a fresh install offers.
pub const DEFAULT_IOS_DEVICE_PROFILE_IDS: &[&str] = &["iphone-17-pro", "iphone-17-pro-max", "ipad-pro-13", "iphone-duo"];

rt::string_enum! {
    /// Where new leases go: the host first, the pool only, or the host only.
    pub enum DevicePlacementMode { LocalOnly = "local-only", PreferLocal = "prefer-local", PoolOnly = "pool-only" }
}
pub const DEVICE_PLACEMENT_MODES: &[DevicePlacementMode] = DevicePlacementMode::ALL;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesAndroidSettings {
    /// Android emulators on this host (Settings → Devices).
    pub enabled: bool,
    /// The cap the host's own capacity formula is clamped to.
    #[serde(with = "rt::serde_ext::int")]
    pub max_local_devices: i64,
    /// The profiles AVDs are prepared for, in display order.
    pub profiles: Vec<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesIosSettings {
    /// iOS simulators on rented Mac device hosts.
    pub enabled: bool,
    /// The box provider Mac hosts are rented from.
    pub provider: String,
    /// The provider size id.
    pub size: String,
    /// A rented Mac host's time limit (Linux/Android hosts: `pool.android_lifetime_minutes`).
    #[serde(with = "rt::serde_ext::int")]
    pub lifetime_minutes: i64,
    /// Superseded by `pool.idle_teardown_minutes`. Kept for older builds: a file that has only this one carries it into
    /// `pool` when read, and a patch naming it sets the pool's too.
    #[serde(with = "rt::serde_ext::int")]
    pub idle_teardown_minutes: i64,
    /// The most simulators one Mac host runs at once; a host runs fewer when its memory is short.
    #[serde(with = "rt::serde_ext::int")]
    pub max_simulators_per_host: i64,
    /// Superseded by `pool.rent_without_asking` (kept and mirrored like `idle_teardown_minutes`).
    pub rent_without_asking: bool,
    /// Superseded by `pool.monthly_cap_usd` (kept and mirrored like `idle_teardown_minutes`).
    pub monthly_cap_usd: f64,
    pub profiles: Vec<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesAgentSettings {
    /// "Let agents use devices": the `devices` toolset is advertised.
    pub enabled: bool,
    /// "Show the device when an agent opens one".
    pub follow_agent_devices: bool,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `DevicePoolSettings["minWarmHosts"]`: ready hosts kept warm per platform.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevicePoolMinWarmHosts {
    #[serde(with = "rt::serde_ext::int")]
    pub android: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub ios: i64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Device pools on rented boxes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolSettings {
    pub placement: DevicePlacementMode,
    /// The box provider pool hosts are rented from; `None`: none chosen.
    pub provider: Option<String>,
    /// Linux (KVM) size for Android pool hosts; `None`: the provider's default.
    pub android_size: Option<String>,
    /// macOS size for iOS pool hosts; `None`: `ios.size`.
    pub ios_size: Option<String>,
    /// A rented Linux (Android) device host's time limit; Mac hosts keep `ios.lifetime_minutes`. A file written before
    /// this existed takes its `ios.lifetimeMinutes` (then every device host's one limit).
    #[serde(with = "rt::serde_ext::int")]
    pub android_lifetime_minutes: i64,
    /// Hard cap on pool hosts at once.
    #[serde(with = "rt::serde_ext::int")]
    pub max_hosts: i64,
    /// Hard cap on the pool's summed $/h.
    pub max_hourly_usd: f64,
    /// Ready hosts kept warm per platform.
    pub min_warm_hosts: DevicePoolMinWarmHosts,
    /// A rented device host (any platform) with no device for this long is destroyed, unless kept warm; an own Mac's device
    /// helpers stop after this long.
    #[serde(with = "rt::serde_ext::int")]
    pub idle_teardown_minutes: i64,
    /// How long a request above the caps waits for room before `DEVICE_CAPACITY`.
    #[serde(with = "rt::serde_ext::int")]
    pub capacity_wait_seconds: i64,
    /// "Rent device hosts without asking": the ONE standing approval for renting device hosts of any platform: within the
    /// caps, no spend card.
    pub rent_without_asking: bool,
    /// The month's cap for renting without asking, in USD: this month's device-host spend + what running hosts are committed
    /// to + the new host's whole lifetime must stay within it.
    pub monthly_cap_usd: f64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One bring-your-own Mac's "Virtual iPhones (research)" switch: vphone-cli research VMs on that machine. Keyed by box id
/// in [`DevicesResearchSettings::vphone_hosts`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesVphoneHostSettings {
    /// The switch is on for this machine (its "Use for device simulators" must be on too).
    pub enabled: bool,
    /// The iPhone restore IPSW (a path on that Mac, or a URL) the vphone template is built from; `None`: none set.
    pub iphone_source: Option<String>,
    /// The matching PCC/cloudOS IPSW (a path on that Mac, or a URL); `None`: none set.
    pub cloudos_source: Option<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Phase 3 research hosts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesResearchSettings {
    /// Box id → its vphone switch. A box without an entry is off.
    pub vphone_hosts: IndexMap<String, DevicesVphoneHostSettings>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A key of [`DevicesResearchSettings::vphone_hosts`]: a box id. `DEVICES_VPHONE_HOST_KEY.test(key)`.
pub static DEVICES_VPHONE_HOST_KEY: LazyLock<Regex> = LazyLock::new(|| rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").clone());
/// At most this many machines carry a vphone switch.
pub const DEVICES_VPHONE_HOSTS_MAX: usize = 64;
/// Longest IPSW source (path or URL), in UTF-16 units.
pub const DEVICES_VPHONE_SOURCE_MAX: usize = 2000;

/// An IPSW source vphone-cli may be given (it reaches `sudo -n vphone-cli vm create … --iphone-source <it>`): an absolute
/// path on the Mac or an `https://` URL, never something that starts with `-` (read as an option) or holds control characters.
pub fn is_vphone_source(value: &str) -> bool {
    if value.is_empty() || str16::len(value) > DEVICES_VPHONE_SOURCE_MAX || rt::re!(r"[\u0000-\u001f\u007f]").test(value) {
        return false;
    }
    if value.starts_with('/') {
        return true;
    }
    match rt::url::Url::parse(value) {
        Ok(url) => url.protocol() == "https:" && !url.hostname().is_empty() && value.to_lowercase().starts_with("https://"),
        Err(_) => false,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesSettings {
    pub android: DevicesAndroidSettings,
    pub ios: DevicesIosSettings,
    pub agents: DevicesAgentSettings,
    /// A lease with no agent or viewer activity for this long is released.
    #[serde(with = "rt::serde_ext::int")]
    pub lease_idle_minutes: i64,
    /// Leases one chat may hold at once.
    #[serde(with = "rt::serde_ext::int")]
    pub max_leases_per_chat: i64,
    pub pool: DevicePoolSettings,
    /// Phase 3 research hosts (vphone-cli).
    pub research: DevicesResearchSettings,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An inclusive range of [`DEVICES_SETTINGS_LIMITS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DevicesSettingsLimit {
    pub min: i64,
    pub max: i64,
}

/// The type of [`DEVICES_SETTINGS_LIMITS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesSettingsLimits {
    pub max_local_devices: DevicesSettingsLimit,
    pub lifetime_minutes: DevicesSettingsLimit,
    pub idle_teardown_minutes: DevicesSettingsLimit,
    pub max_simulators_per_host: DevicesSettingsLimit,
    pub monthly_cap_usd: DevicesSettingsLimit,
    pub lease_idle_minutes: DevicesSettingsLimit,
    pub max_leases_per_chat: DevicesSettingsLimit,
    pub max_hosts: DevicesSettingsLimit,
    pub max_hourly_usd: DevicesSettingsLimit,
    pub min_warm_hosts: DevicesSettingsLimit,
    pub capacity_wait_seconds: DevicesSettingsLimit,
}

const fn limit(min: i64, max: i64) -> DevicesSettingsLimit {
    DevicesSettingsLimit { min, max }
}

/// Inclusive ranges of the numeric settings: the persisted schema clamps to them, the PUT route refuses outside them.
pub const DEVICES_SETTINGS_LIMITS: DevicesSettingsLimits = DevicesSettingsLimits {
    max_local_devices: limit(1, 32),
    lifetime_minutes: limit(30, 24 * 60),
    idle_teardown_minutes: limit(5, 24 * 60),
    max_simulators_per_host: limit(1, 16),
    monthly_cap_usd: limit(0, 100_000),
    lease_idle_minutes: limit(5, 24 * 60),
    max_leases_per_chat: limit(1, 8),
    max_hosts: limit(0, 200),
    max_hourly_usd: limit(0, 10_000),
    min_warm_hosts: limit(0, 50),
    capacity_wait_seconds: limit(0, 900),
};

/// The defaults. `DEFAULT_DEVICES_SETTINGS.clone()` is a fresh, mutable copy.
pub static DEFAULT_DEVICES_SETTINGS: LazyLock<DevicesSettings> = LazyLock::new(|| DevicesSettings {
    android: DevicesAndroidSettings { enabled: false, max_local_devices: 6, profiles: strings(DEFAULT_ANDROID_DEVICE_PROFILE_IDS), extra: Map::new() },
    ios: DevicesIosSettings {
        enabled: false,
        provider: "blacksmith".into(),
        size: "blacksmith-6vcpu-macos-26".into(),
        lifetime_minutes: 240,
        idle_teardown_minutes: 20,
        max_simulators_per_host: 8,
        rent_without_asking: false,
        monthly_cap_usd: 100.0,
        profiles: strings(DEFAULT_IOS_DEVICE_PROFILE_IDS),
        extra: Map::new(),
    },
    agents: DevicesAgentSettings { enabled: true, follow_agent_devices: true, extra: Map::new() },
    lease_idle_minutes: 60,
    max_leases_per_chat: 3,
    pool: DevicePoolSettings {
        placement: DevicePlacementMode::PreferLocal,
        provider: None,
        android_size: None,
        ios_size: None,
        android_lifetime_minutes: 240,
        max_hosts: 4,
        max_hourly_usd: 20.0,
        min_warm_hosts: DevicePoolMinWarmHosts { android: 0, ios: 0, extra: Map::new() },
        idle_teardown_minutes: 20,
        capacity_wait_seconds: 120,
        rent_without_asking: false,
        monthly_cap_usd: 100.0,
        extra: Map::new(),
    },
    research: DevicesResearchSettings { vphone_hosts: IndexMap::new(), extra: Map::new() },
    extra: Map::new(),
});

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// An integer in `limit`, or `fallback` when the stored value is not a finite number (out-of-range values are clamped).
fn int_in(limit: DevicesSettingsLimit, fallback: i64) -> Schema {
    z::number().finite().transform(move |v: Val| num::min(limit.max as f64, num::max(limit.min as f64, num::round(v.num())))).catch(fallback)
}
fn number_in(limit: DevicesSettingsLimit, fallback: f64) -> Schema {
    z::number().finite().transform(move |v: Val| num::min(limit.max as f64, num::max(limit.min as f64, v.num()))).catch(fallback)
}
fn bool_(fallback: bool) -> Schema {
    z::boolean().catch(fallback)
}
fn text(fallback: &str) -> Schema {
    z::string().min(1).max(200).catch(fallback)
}
fn nullable_text() -> Schema {
    z::string().min(1).max(200).nullable().catch(Value::Null)
}
fn profile_ids(fallback: &[String]) -> Schema {
    z::array(z::string().min(1).max(64))
        .max(64)
        .transform(|ids: Val| match ids.into_value() {
            Value::Array(ids) => ids.into_iter().collect::<IndexSet<Value>>().into_iter().collect::<Vec<Value>>(),
            _ => Vec::new(),
        })
        .catch(json!(fallback))
}

const L: DevicesSettingsLimits = DEVICES_SETTINGS_LIMITS;

// Every object passes unknown keys through, so a rewrite keeps what a newer build stored.
fn android_schema() -> Schema {
    let d = &DEFAULT_DEVICES_SETTINGS.android;
    z::object([("enabled", bool_(d.enabled)), ("maxLocalDevices", int_in(L.max_local_devices, d.max_local_devices)), ("profiles", profile_ids(&d.profiles))]).passthrough()
}
fn ios_schema() -> Schema {
    let d = &DEFAULT_DEVICES_SETTINGS.ios;
    z::object([
        ("enabled", bool_(d.enabled)),
        ("provider", text(&d.provider)),
        ("size", text(&d.size)),
        ("lifetimeMinutes", int_in(L.lifetime_minutes, d.lifetime_minutes)),
        ("idleTeardownMinutes", int_in(L.idle_teardown_minutes, d.idle_teardown_minutes)),
        ("maxSimulatorsPerHost", int_in(L.max_simulators_per_host, d.max_simulators_per_host)),
        ("rentWithoutAsking", bool_(d.rent_without_asking)),
        ("monthlyCapUsd", number_in(L.monthly_cap_usd, d.monthly_cap_usd)),
        ("profiles", profile_ids(&d.profiles)),
    ])
    .passthrough()
}
fn agents_schema() -> Schema {
    let d = &DEFAULT_DEVICES_SETTINGS.agents;
    z::object([("enabled", bool_(d.enabled)), ("followAgentDevices", bool_(d.follow_agent_devices))]).passthrough()
}
fn pool_schema() -> Schema {
    let d = &DEFAULT_DEVICES_SETTINGS.pool;
    z::object([
        ("placement", z::enum_(DEVICE_PLACEMENT_MODES.iter().map(|m| m.as_str())).catch(d.placement.as_str())),
        ("provider", nullable_text()),
        ("androidSize", nullable_text()),
        ("iosSize", nullable_text()),
        ("androidLifetimeMinutes", int_in(L.lifetime_minutes, d.android_lifetime_minutes)),
        ("maxHosts", int_in(L.max_hosts, d.max_hosts)),
        ("maxHourlyUsd", number_in(L.max_hourly_usd, d.max_hourly_usd)),
        (
            "minWarmHosts",
            z::object([("android", int_in(L.min_warm_hosts, d.min_warm_hosts.android)), ("ios", int_in(L.min_warm_hosts, d.min_warm_hosts.ios))])
                .passthrough()
                .catch(json!({ "android": d.min_warm_hosts.android, "ios": d.min_warm_hosts.ios })),
        ),
        ("idleTeardownMinutes", int_in(L.idle_teardown_minutes, d.idle_teardown_minutes)),
        ("capacityWaitSeconds", int_in(L.capacity_wait_seconds, d.capacity_wait_seconds)),
        ("rentWithoutAsking", bool_(d.rent_without_asking)),
        ("monthlyCapUsd", number_in(L.monthly_cap_usd, d.monthly_cap_usd)),
    ])
    .passthrough()
}
fn vphone_host_schema() -> Schema {
    let source = z::string().trim().refine(|v| is_vphone_source(v.str()), ()).nullable().catch(Value::Null);
    z::object([("enabled", bool_(false)), ("iphoneSource", source.default(Value::Null)), ("cloudosSource", source.default(Value::Null))]).passthrough()
}

/// `research.vphoneHosts` split: the entries this build reads (a box-id key, an object, within [`DEVICES_VPHONE_HOSTS_MAX`])
/// and the rest, as found (a file's are written back verbatim: [`DevicesSettingsFile::dropped_vphone_hosts`]).
fn split_vphone_hosts(value: Option<&Value>) -> (Map<String, Value>, Map<String, Value>) {
    let (mut kept, mut dropped) = (Map::new(), Map::new());
    for (key, entry) in json::record(value).into_iter().flatten() {
        let keep = kept.len() < DEVICES_VPHONE_HOSTS_MAX && DEVICES_VPHONE_HOST_KEY.test(key) && json::is_record(entry);
        if keep {
            kept.insert(key.clone(), entry.clone());
        } else if key != "__proto__" {
            // TS assigns `dropped[key]`, which for this key sets no own property.
            dropped.insert(key.clone(), entry.clone());
        }
    }
    (kept, dropped)
}

fn research_schema() -> Schema {
    let host = vphone_host_schema();
    // Entries keyed by something that is not a box id, that are not objects (a patch's `null`), or past the max are not read.
    let hosts = z::unknown().transform_ctx(move |value: Val, ctx| {
        let mut out = Map::new();
        for (key, entry) in split_vphone_hosts(value.as_ref()).0 {
            // Every field of an entry has its own fallback, so this never fails.
            match host.safe_parse(&entry) {
                Ok(read) => {
                    out.insert(key, read);
                }
                Err(e) => ctx.add_issue(zod::IssueData::custom(e.message())),
            }
        }
        out
    });
    z::object([("vphoneHosts", hosts)]).passthrough()
}

/// A missing or non-object section reads as `{}`, so each of its fields takes its own default.
fn section(schema: Schema) -> Schema {
    z::preprocess(|value: Val| if value.as_ref().is_some_and(json::is_record) { value } else { json!({}).into() }, schema)
}

zod::schema! {
    /// `devicesSettingsSchema`: reads any object, field by field; the output fits [`DevicesSettings`].
    pub static DEVICES_SETTINGS_SCHEMA = z::object([
        ("android", section(android_schema())),
        ("ios", section(ios_schema())),
        ("agents", section(agents_schema())),
        ("leaseIdleMinutes", int_in(L.lease_idle_minutes, DEFAULT_DEVICES_SETTINGS.lease_idle_minutes)),
        ("maxLeasesPerChat", int_in(L.max_leases_per_chat, DEFAULT_DEVICES_SETTINGS.max_leases_per_chat)),
        ("pool", section(pool_schema())),
        ("research", section(research_schema())),
    ])
    .passthrough();
}

/// A file written before `pool.rentWithoutAsking` / `pool.monthlyCapUsd` / `pool.idleTeardownMinutes` existed: its Mac
/// switch, cap and idle teardown become the pool's. One written before `pool.androidLifetimeMinutes`: its
/// `ios.lifetimeMinutes` (then the limit of every device host) stays the Linux hosts' limit.
fn adopt_legacy_rent_switch(record: &Map<String, Value>) -> Map<String, Value> {
    let mut next = record.clone();
    let Some(ios) = json::record(record.get("ios")) else { return next };
    let mut pool = json::record(record.get("pool")).cloned().unwrap_or_default();
    let mut changed = false;
    if !pool.get("rentWithoutAsking").is_some_and(Value::is_boolean) && ios.get("rentWithoutAsking") == Some(&Value::Bool(true)) {
        pool.insert("rentWithoutAsking".into(), Value::Bool(true));
        changed = true;
    }
    for (to, from) in [("monthlyCapUsd", "monthlyCapUsd"), ("idleTeardownMinutes", "idleTeardownMinutes"), ("androidLifetimeMinutes", "lifetimeMinutes")] {
        if let (false, Some(value @ Value::Number(_))) = (pool.get(to).is_some_and(Value::is_number), ios.get(from)) {
            pool.insert(to.into(), value.clone());
            changed = true;
        }
    }
    if changed {
        next.insert("pool".into(), pool.into());
    }
    next
}

/// Any value → valid settings, field by field (unknown keys kept). Never throws. `undefined` reads as `Value::Null` does.
pub fn read_devices_settings(value: &Value) -> DevicesSettings {
    let record = match value.as_object() {
        Some(record) => adopt_legacy_rent_switch(record),
        None => Map::new(),
    };
    // Every field has its own fallback, so neither step fails.
    DEVICES_SETTINGS_SCHEMA.parse_as(&Value::Object(record)).unwrap_or_else(|_| DEFAULT_DEVICES_SETTINGS.clone())
}

/// A read `devices.json`: the settings, plus every other top-level key as found.
#[derive(Clone, Debug, PartialEq)]
pub struct DevicesSettingsFile {
    /// [`DEVICES_SETTINGS_VERSION`].
    pub version: i64,
    pub settings: DevicesSettings,
    /// Every top-level key but `version` and `settings`, kept verbatim.
    pub extra: Map<String, Value>,
    /// `settings.research.vphoneHosts` entries this build does not read, kept verbatim for the rewrite.
    pub dropped_vphone_hosts: Option<Map<String, Value>>,
}

/// A fresh `devices.json`: the defaults.
pub fn create_default_devices_settings_file() -> DevicesSettingsFile {
    DevicesSettingsFile { version: DEVICES_SETTINGS_VERSION, settings: DEFAULT_DEVICES_SETTINGS.clone(), extra: Map::new(), dropped_vphone_hosts: None }
}

/// `record.version` when it is there and not `version`.
fn other_version(record: &Map<String, Value>, version: i64) -> Option<&Value> {
    record.get("version").filter(|found| json::num(found) != Some(version as f64))
}

/// Every entry of `record` but those under `keys`, in order.
fn without_keys(record: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    record.iter().filter(|(key, _)| !keys.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// `{ ...extra, ...fields }`.
fn with_extra(extra: &Map<String, Value>, fields: impl IntoIterator<Item = (&'static str, Value)>) -> Map<String, Value> {
    let mut out = extra.clone();
    out.extend(fields.into_iter().map(|(key, value)| (key.to_string(), value)));
    out
}

/// Tolerant read of `devices.json`. The OUTER shape still throws (not an object, or a `version` other than 1): the daemon
/// reads a throw as "not mine to rewrite" and moves the file aside instead of writing defaults over it.
pub fn parse_devices_settings_file(raw: &Value) -> Result<DevicesSettingsFile> {
    let Some(record) = raw.as_object() else {
        return Err(Error::new("Not a devices settings file (the file is not a JSON object)"));
    };
    if let Some(version) = other_version(record, DEVICES_SETTINGS_VERSION) {
        return Err(Error::new(format!("Not a version-{DEVICES_SETTINGS_VERSION} devices settings file (version {})", json::stringify(version))));
    }
    let settings = record.get("settings");
    let (_, dropped) = split_vphone_hosts(settings.and_then(|settings| json::get(settings, &["research", "vphoneHosts"])));
    Ok(DevicesSettingsFile {
        version: DEVICES_SETTINGS_VERSION,
        settings: read_devices_settings(settings.unwrap_or(&Value::Null)),
        extra: without_keys(record, &["version", "settings"]),
        dropped_vphone_hosts: (!dropped.is_empty()).then_some(dropped),
    })
}

/// The on-disk JSON of `devices.json`.
pub fn serialize_devices_settings_file(file: &DevicesSettingsFile) -> Map<String, Value> {
    let mut settings = json::to_value(&file.settings);
    if let (Some(dropped), Some(Value::Object(hosts))) = (&file.dropped_vphone_hosts, settings.pointer_mut("/research/vphoneHosts")) {
        for (key, entry) in dropped {
            if !hosts.contains_key(key) {
                hosts.insert(key.clone(), entry.clone());
            }
        }
        json::order_keys(hosts);
    }
    with_extra(&file.extra, [("version", DEVICES_SETTINGS_VERSION.into()), ("settings", settings)])
}

/// `Partial<DevicesAndroidSettings>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicesAndroidSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_local_devices: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiles: Option<Vec<String>>,
}

/// `Partial<DevicesIosSettings>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicesIosSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub lifetime_minutes: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub idle_teardown_minutes: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_simulators_per_host: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rent_without_asking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly_cap_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiles: Option<Vec<String>>,
}

/// `Partial<DevicesAgentSettings>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicesAgentSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_agent_devices: Option<bool>,
}

/// `Partial<DevicePoolSettings["minWarmHosts"]>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevicePoolMinWarmHostsPatch {
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub android: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub ios: Option<i64>,
}

/// `Partial<DevicePoolSettings>`, `min_warm_hosts` partial too. `Some(None)` of a nullable field sets it to `null`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicePoolSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<DevicePlacementMode>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub provider: Option<Option<String>>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub android_size: Option<Option<String>>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub ios_size: Option<Option<String>>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub android_lifetime_minutes: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_hosts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hourly_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_warm_hosts: Option<DevicePoolMinWarmHostsPatch>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub idle_teardown_minutes: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub capacity_wait_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rent_without_asking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly_cap_usd: Option<f64>,
}

/// `Partial<DevicesVphoneHostSettings>`. `Some(None)` of a source sets it to `null`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicesVphoneHostSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub iphone_source: Option<Option<String>>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cloudos_source: Option<Option<String>>,
}

/// `DevicesSettingsPatch["research"]`: a box's entry merges field-wise; `None` (JSON `null`) forgets it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicesResearchSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vphone_hosts: Option<IndexMap<String, Option<DevicesVphoneHostSettingsPatch>>>,
}

/// A partial update of the settings: each section's fields optional, `pool.min_warm_hosts` too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicesSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub android: Option<DevicesAndroidSettingsPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ios: Option<DevicesIosSettingsPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<DevicesAgentSettingsPatch>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub lease_idle_minutes: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_leases_per_chat: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<DevicePoolSettingsPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub research: Option<DevicesResearchSettingsPatch>,
}

/// `patch` applied over `current` (a validated patch: the API's `parse_devices_settings_patch`), re-read through the
/// schema. Keys the patch does not name, unknown ones included, are kept.
pub fn merge_devices_settings(current: &DevicesSettings, patch: &DevicesSettingsPatch) -> DevicesSettings {
    let mut patch = patch.clone();
    // An older client's Mac switch / cap / idle teardown sets the pool's too (unless the patch names those).
    if let Some(ios) = patch.ios.as_ref().filter(|ios| ios.rent_without_asking.is_some() || ios.monthly_cap_usd.is_some() || ios.idle_teardown_minutes.is_some()) {
        let pool = patch.pool.get_or_insert_default();
        pool.rent_without_asking = pool.rent_without_asking.or(ios.rent_without_asking);
        pool.monthly_cap_usd = pool.monthly_cap_usd.or(ios.monthly_cap_usd);
        pool.idle_teardown_minutes = pool.idle_teardown_minutes.or(ios.idle_teardown_minutes);
    }
    let mut next = json::to_value(current);
    if let (Value::Object(target), Value::Object(patch)) = (&mut next, json::to_value(&patch)) {
        merge_object(target, patch);
    }
    read_devices_settings(&next)
}

/// `patch` over `target`, object by object (arrays and other values replace).
fn merge_object(target: &mut Map<String, Value>, patch: Map<String, Value>) {
    for (key, value) in patch {
        match value {
            Value::Object(value) => {
                let slot = target.entry(key).or_insert(Value::Null);
                if !slot.is_object() {
                    *slot = Value::Object(Map::new());
                }
                if let Value::Object(slot) = slot {
                    merge_object(slot, value);
                }
            }
            value => {
                target.insert(key, value);
            }
        }
    }
    json::order_keys(target);
}

// ---------------------------------------------------------------------------
// Leases
// ---------------------------------------------------------------------------

pub const DEVICE_LEASES_VERSION: i64 = 1;

zod::schema! {
    /// `storedDeviceLeaseSchema`: one [`StoredDeviceLease`].
    pub static STORED_DEVICE_LEASE_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("threadId", z::string().min(1)),
        ("hostId", z::string().min(1)),
        ("deviceId", z::string().min(1).nullable().default(Value::Null)),
        ("platform", z::string().min(1)),
        ("profile", z::string().default("")),
        ("name", z::string().default("")),
        ("osVersion", z::string().default("")),
        ("state", z::string().min(1)),
        ("controller", z::string().default("agent")),
        ("openedBy", z::string().default("agent")),
        ("createdAt", z::string()),
        ("lastUsedAt", z::string()),
        ("error", z::string().nullable().optional()),
        ("screen", z::object([("width", z::number()), ("height", z::number()), ("scale", z::number())]).passthrough().nullable().optional()),
        ("stream", z::object([("kind", z::string()), ("deviceParam", z::string())]).passthrough().nullable().optional()),
    ])
    .passthrough();
}

/// `StoredDeviceLease["screen"]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredDeviceLeaseScreen {
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `StoredDeviceLease["stream"]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredDeviceLeaseStream {
    pub kind: String,
    pub device_param: String,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One live lease. `platform`, `state`, `controller` and `opened_by` stay plain strings so a newer build's values survive;
/// `device_id` is `None` while the host has not assigned one yet (an iOS simulator being created, an emulator still being placed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct StoredDeviceLease {
    pub id: String,
    pub thread_id: String,
    pub host_id: String,
    pub device_id: Option<String>,
    pub platform: String,
    pub profile: String,
    pub name: String,
    pub os_version: String,
    pub state: String,
    pub controller: String,
    pub opened_by: String,
    pub created_at: String,
    pub last_used_at: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub error: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub screen: Option<Option<StoredDeviceLeaseScreen>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub stream: Option<Option<StoredDeviceLeaseStream>>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(StoredDeviceLease: [
    "id", "threadId", "hostId", "deviceId", "platform", "profile", "name", "osVersion", "state", "controller", "openedBy", "createdAt",
    "lastUsedAt", "screen", "stream", "error",
]);

/// A read `device-leases.json`, with everything this build cannot use kept VERBATIM.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceLeasesFile {
    /// [`DEVICE_LEASES_VERSION`].
    pub version: i64,
    pub leases: Vec<StoredDeviceLease>,
    /// `leases` entries that failed the schema or repeated an id, as found.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `leases`, as found.
    pub extra: Map<String, Value>,
}

/// A fresh `device-leases.json`: no leases.
pub fn create_default_device_leases_file() -> DeviceLeasesFile {
    DeviceLeasesFile { version: DEVICE_LEASES_VERSION, leases: Vec::new(), rejected: Vec::new(), extra: Map::new() }
}

zod::schema! {
    static OUTER_LEASES_SCHEMA = z::object([
        ("version", z::literal(DEVICE_LEASES_VERSION).default(DEVICE_LEASES_VERSION)),
        ("leases", z::array(z::unknown()).default(json!([]))),
    ])
    .passthrough();
}

/// Entry-wise tolerant. The OUTER shape throws (not an object, `leases` not an array, a `version` other than 1): the daemon
/// then moves the file aside and keeps its leases read-only until restart.
pub fn parse_device_leases_file(raw: &Value) -> Result<DeviceLeasesFile> {
    let outer = OUTER_LEASES_SCHEMA.safe_parse(raw).map_err(|error| {
        let issue = error.first();
        let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(|| "the file".to_string(), |issue| issue.path_join("."));
        let message = issue.map_or("invalid", |issue| &issue.message);
        Error::new(format!("Not a version-{DEVICE_LEASES_VERSION} device leases file ({place}: {message})"))
    })?;
    let mut leases: Vec<StoredDeviceLease> = Vec::new();
    let mut rejected = Vec::new();
    let mut ids = HashSet::new();
    for entry in json::get_array(&outer, &["leases"]).into_iter().flatten() {
        match STORED_DEVICE_LEASE_SCHEMA.safe_parse_as::<StoredDeviceLease>(entry) {
            Ok(lease) if !ids.contains(&lease.id) => {
                ids.insert(lease.id.clone());
                leases.push(lease);
            }
            _ => rejected.push(entry.clone()),
        }
    }
    let extra = raw.as_object().map(|record| without_keys(record, &["version", "leases"])).unwrap_or_default();
    Ok(DeviceLeasesFile { version: DEVICE_LEASES_VERSION, leases, rejected, extra })
}

/// `[...read, ...rejected]`.
fn list_with_rejected<T: Serialize>(read: &[T], rejected: &[Value]) -> Value {
    read.iter().map(json::to_value).chain(rejected.iter().cloned()).collect()
}

/// The on-disk JSON: live records first, then the rejected ones as found.
pub fn serialize_device_leases_file(file: &DeviceLeasesFile) -> Map<String, Value> {
    with_extra(&file.extra, [("version", DEVICE_LEASES_VERSION.into()), ("leases", list_with_rejected(&file.leases, &file.rejected))])
}

// ---------------------------------------------------------------------------
// The device pool's own record (`device-pool.json`)
// ---------------------------------------------------------------------------

pub const DEVICE_POOL_STATE_VERSION: i64 = 1;

zod::schema! {
    /// `deviceLearnedCapacitySchema`: one [`DeviceLearnedCapacity`].
    pub static DEVICE_LEARNED_CAPACITY_SCHEMA = z::object([
        ("platform", z::string().min(1)),
        ("provider", z::string().min(1)),
        ("size", z::string().min(1)),
        ("capacity", z::number().int().min(1).max(64)),
        ("measuredAt", z::string()),
        ("samples", z::number().int().min(1).default(1)),
    ])
    .passthrough();

    /// `devicePoolRentalSchema`: one [`DevicePoolRental`].
    pub static DEVICE_POOL_RENTAL_SCHEMA = z::object([
        ("hostId", z::string().min(1)),
        ("platform", z::string().min(1)),
        ("provider", z::string().min(1)),
        ("size", z::string().min(1)),
        ("hourlyUsd", z::number().finite().min(0).nullable().default(Value::Null)),
        ("rentedAt", z::string()),
        ("measured", z::boolean().default(false)),
    ])
    .passthrough();

    /// `devicePoolCacheSchema`: one [`DevicePoolCacheState`].
    pub static DEVICE_POOL_CACHE_SCHEMA = z::object([
        ("lastWarmAt", z::string().nullable().default(Value::Null)),
        ("lastAutoWarmAt", z::string().nullable().default(Value::Null)),
        ("lastRunId", z::string().nullable().default(Value::Null)),
        ("lastConclusion", z::string().nullable().default(Value::Null)),
        ("lastSuccessAt", z::string().nullable().default(Value::Null)),
    ])
    .passthrough();
}

/// The capacity measured on a ready pool host, per platform + provider + size (the scheduler plans new hosts with it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLearnedCapacity {
    pub platform: String,
    pub provider: String,
    pub size: String,
    #[serde(with = "rt::serde_ext::int")]
    pub capacity: i64,
    pub measured_at: String,
    #[serde(with = "rt::serde_ext::int")]
    pub samples: i64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A host the pool rented: what it was rented as (provider, size, price), for learned capacity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolRental {
    pub host_id: String,
    pub platform: String,
    pub provider: String,
    pub size: String,
    pub hourly_usd: Option<f64>,
    pub rented_at: String,
    /// Its capacity was learned already.
    pub measured: bool,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One OS's device caches (`orquester-device-cache.yml` runs). `Default` is the empty record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolCacheState {
    /// The last dispatched warm run (any trigger).
    pub last_warm_at: Option<String>,
    /// The last warm a cache miss dispatched (at most one a day).
    pub last_auto_warm_at: Option<String>,
    /// The last dispatched run's id; with no `last_conclusion` yet it is in flight (polled again after a restart).
    pub last_run_id: Option<String>,
    /// `success`, `failure`, … once the last run completed; `None` while unknown.
    pub last_conclusion: Option<String>,
    /// When the last run that succeeded before this one was dispatched; `None`: none known.
    pub last_success_at: Option<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A value of `DevicePoolState["cache"]`: a read record under `linux` or `macos`, anything else under another key.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum DevicePoolCacheEntry {
    State(DevicePoolCacheState),
    Other(Value),
}

/// `DevicePoolState["cache"]`: `{ linux?, macos? } & Record<string, unknown>`, in the file's key order.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct DevicePoolCaches(pub IndexMap<String, DevicePoolCacheEntry>);
impl DevicePoolCaches {
    /// `cache[os]` for `"linux"` or `"macos"`.
    pub fn get(&self, os: &str) -> Option<&DevicePoolCacheState> {
        match self.0.get(os) {
            Some(DevicePoolCacheEntry::State(state)) => Some(state),
            _ => None,
        }
    }
    /// `cache[os]`, to change in place.
    pub fn get_mut(&mut self, os: &str) -> Option<&mut DevicePoolCacheState> {
        match self.0.get_mut(os) {
            Some(DevicePoolCacheEntry::State(state)) => Some(state),
            _ => None,
        }
    }
    /// `cache[os] = state`.
    pub fn set(&mut self, os: &str, state: DevicePoolCacheState) {
        self.0.insert(os.to_string(), DevicePoolCacheEntry::State(state));
    }
}

/// `device-pool.json`: the hosts the pool rented, learned capacities, drained host ids and cache-warm state (spend is not
/// kept here: the box records are its one source). Tolerant like `devices.json`: each section falls back alone, unknown
/// keys and entries are kept on rewrite.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolState {
    pub rentals: Vec<DevicePoolRental>,
    pub learned_capacity: Vec<DeviceLearnedCapacity>,
    pub draining_host_ids: Vec<String>,
    pub cache: DevicePoolCaches,
}

/// `DevicePoolStateFile["rejected"]`: unreadable rental, learned-capacity and per-OS cache records, kept verbatim for rewrite.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DevicePoolRejected {
    pub rentals: Vec<Value>,
    pub learned_capacity: Vec<Value>,
    pub cache: Option<Map<String, Value>>,
}

/// A read `device-pool.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct DevicePoolStateFile {
    /// [`DEVICE_POOL_STATE_VERSION`].
    pub version: i64,
    pub state: DevicePoolState,
    pub rejected: DevicePoolRejected,
    /// Every top-level key this build does not use, as found.
    pub extra: Map<String, Value>,
}

/// A fresh `device-pool.json`: nothing rented, learned, drained or warmed.
pub fn create_default_device_pool_state_file() -> DevicePoolStateFile {
    DevicePoolStateFile { version: DEVICE_POOL_STATE_VERSION, state: DevicePoolState::default(), rejected: DevicePoolRejected::default(), extra: Map::new() }
}

/// The entries of a list that read, and the others as found. Anything that is no list is empty.
fn entries<T: DeserializeOwned>(value: Option<&Value>, schema: &Schema) -> (Vec<T>, Vec<Value>) {
    let (mut ok, mut rejected) = (Vec::new(), Vec::new());
    for entry in value.and_then(Value::as_array).into_iter().flatten() {
        match schema.safe_parse_as(entry) {
            Ok(read) => ok.push(read),
            Err(_) => rejected.push(entry.clone()),
        }
    }
    (ok, rejected)
}

const POOL_KEYS: &[&str] = &["version", "rentals", "learnedCapacity", "drainingHostIds", "cache"];
const DEVICE_POOL_CACHE_OSES: [&str; 2] = ["linux", "macos"];

/// Tolerant read of `device-pool.json`; the OUTER shape throws (not an object, another version), like the other device stores.
pub fn parse_device_pool_state_file(raw: &Value) -> Result<DevicePoolStateFile> {
    let Some(record) = raw.as_object() else {
        return Err(Error::new("Not a device pool file (the file is not a JSON object)"));
    };
    if let Some(version) = other_version(record, DEVICE_POOL_STATE_VERSION) {
        return Err(Error::new(format!("Not a version-{DEVICE_POOL_STATE_VERSION} device pool file (version {})", json::stringify(version))));
    }
    let (rentals, rejected_rentals) = entries(record.get("rentals"), &DEVICE_POOL_RENTAL_SCHEMA);
    let (learned_capacity, rejected_learned) = entries(record.get("learnedCapacity"), &DEVICE_LEARNED_CAPACITY_SCHEMA);
    let mut cache = DevicePoolCaches::default();
    let mut unreadable_cache = Map::new();
    for (key, value) in json::record(record.get("cache")).into_iter().flatten() {
        let entry = if DEVICE_POOL_CACHE_OSES.contains(&key.as_str()) {
            match DEVICE_POOL_CACHE_SCHEMA.safe_parse_as(value) {
                Ok(state) => DevicePoolCacheEntry::State(state),
                Err(_) => continue,
            }
        } else {
            DevicePoolCacheEntry::Other(value.clone())
        };
        cache.0.insert(key.clone(), entry);
    }
    for os in DEVICE_POOL_CACHE_OSES {
        if let (None, Some(value)) = (cache.get(os), record.get("cache").and_then(|cache| json::get(cache, &[os]))) {
            unreadable_cache.insert(os.to_string(), value.clone());
        }
    }
    let draining = record.get("drainingHostIds").and_then(Value::as_array).into_iter().flatten();
    let draining: IndexSet<&str> = draining.filter_map(Value::as_str).filter(|id| !id.is_empty()).collect();
    Ok(DevicePoolStateFile {
        version: DEVICE_POOL_STATE_VERSION,
        state: DevicePoolState { rentals, learned_capacity, draining_host_ids: draining.into_iter().map(String::from).collect(), cache },
        rejected: DevicePoolRejected {
            rentals: rejected_rentals,
            learned_capacity: rejected_learned,
            cache: (!unreadable_cache.is_empty()).then_some(unreadable_cache),
        },
        extra: without_keys(record, POOL_KEYS),
    })
}

/// The on-disk JSON of `device-pool.json`. A readable cache value the current host writes replaces an unreadable older one.
pub fn serialize_device_pool_state_file(file: &DevicePoolStateFile) -> Map<String, Value> {
    let mut cache = file.rejected.cache.clone().unwrap_or_default();
    json::spread(&mut cache, &json::to_value(&file.state.cache));
    json::order_keys(&mut cache);
    with_extra(
        &file.extra,
        [
            ("version", DEVICE_POOL_STATE_VERSION.into()),
            ("rentals", list_with_rejected(&file.state.rentals, &file.rejected.rentals)),
            ("learnedCapacity", list_with_rejected(&file.state.learned_capacity, &file.rejected.learned_capacity)),
            ("drainingHostIds", file.state.draining_host_ids.clone().into()),
            ("cache", cache.into()),
        ],
    )
}

#[cfg(test)]
#[path = "devices_test.rs"]
mod devices_test;
