//! Port of packages/config/src/index.ts: `plugins.json`, the built-in plugins' state.
//!
//! Keyed by plugin id. Unknown fields and unknown plugin ids written by other app versions are preserved on rewrite. The
//! tsc-rs preload reads this file too, so it must stay plain JSON.
use orq_config_1::config_pkg::workflows::{AccountPolicy, read_account_policy};
use rt::json::{self, Value};
use rt::{re, str16, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, z};

type Map = json::Map<String, Value>;

/// One engine's installed versions and update-check record: the fields shared by `PLUGIN_ENGINE_VERSIONS_SCHEMA` and
/// `PLUGIN_STATE_SCHEMA`.
fn plugin_engine_versions_shape() -> [(&'static str, Schema); 5] {
    [
        ("current", PLUGIN_INSTALLED_VERSION_SCHEMA.optional()),
        ("previous", PLUGIN_INSTALLED_VERSION_SCHEMA.optional()),
        ("skippedVersion", z::string().optional()),
        ("lastCheckAt", z::string().optional()),
        ("lastError", PLUGIN_LAST_ERROR_SCHEMA.optional()),
    ]
}

zod::schema! {
    pub static PLUGIN_INSTALLED_VERSION_SCHEMA =
        z::object([("version", z::string().min(1)), ("integrity", z::string().min(1)), ("installedAt", z::string())]).passthrough();

    pub static PLUGIN_LAST_ERROR_SCHEMA = z::object([("at", z::string()), ("step", z::string()), ("message", z::string())]).passthrough();

    pub static PLUGIN_ENGINE_VERSIONS_SCHEMA = z::object(plugin_engine_versions_shape()).passthrough();

    /// `engine` and `settings` are not validated here: their owners read them (`stored_ts_checker_engine`,
    /// `stored_knowledge_settings`), so a value another build wrote never makes the record unreadable.
    pub static PLUGIN_STATE_SCHEMA = z::object(
        [("enabled", z::boolean().optional()), ("enabledWorkspaces", z::array(z::string()).optional())]
            .into_iter()
            .chain(plugin_engine_versions_shape())
            .chain([("engine", z::unknown().optional()), ("tsrs", PLUGIN_ENGINE_VERSIONS_SCHEMA.optional()), ("settings", z::unknown().optional())]),
    )
    .passthrough();

    /// The `plugins` entries are NOT validated here: a record another app version wrote is kept verbatim, whatever its
    /// shape. A known plugin's record is validated where it is read, by `plugin_state_of`.
    pub static PLUGINS_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("plugins", z::record(z::string(), z::unknown()).default(json!({}))),
    ])
    .passthrough();
}

/// One installed version of an engine.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInstalledVersion {
    pub version: String,
    /// npm `dist.integrity` (sha512-…) of the platform tarball this version came from.
    pub integrity: String,
    /// ISO timestamp the version was installed.
    pub installed_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// Why the last install or check failed.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLastError {
    pub at: String,
    /// Which install step failed, e.g. "registry", "download", "integrity", "extract", "smoke-test".
    pub step: String,
    pub message: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One engine's installed versions and update-check record.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PluginEngineVersions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<PluginInstalledVersion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<PluginInstalledVersion>,
    /// Set by rollback; a check stops at this version until `latest` moves past it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<PluginLastError>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(PluginEngineVersions: ["previous", "current", "skippedVersion", "lastCheckAt", "lastError"]);

string_enum! {
    /// An engine "Better TS Typecheck" can run (`TsCheckerEngine` in `@orquester/api`).
    pub enum StoredTsCheckerEngine {
        Tsrs = "tsrs",
        TscRs = "tsc-rs",
    }
}
/// The engines "Better TS Typecheck" can run.
pub const TS_CHECKER_ENGINE_IDS: &[StoredTsCheckerEngine] = StoredTsCheckerEngine::ALL;

/// The plugin's own record. For ts-rust the top-level version fields are tsc-rs's (as every older build wrote them) and
/// `tsrs` holds tsrs's.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PluginState {
    /// The plugin's on/off for the whole server; absent is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Legacy: the workspaces an older build turned tsc-rs on for. Read only to turn such a record on (`enabled`) once; kept
    /// in the file for those builds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled_workspaces: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<PluginInstalledVersion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<PluginInstalledVersion>,
    /// Set by rollback; a check stops at this version until `latest` moves past it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<PluginLastError>,
    /// ts-rust: the engine chosen; absent is the platform's default. Any other value (a newer build's engine) is kept as it is
    /// and read as absent (`stored_ts_checker_engine`).
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub engine: Option<Value>,
    /// ts-rust: the tsrs engine's versions and checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tsrs: Option<PluginEngineVersions>,
    /// The plugin's own settings object, read field by field by its owner.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(PluginState: [
    "engine", "enabled", "enabledWorkspaces", "tsrs", "previous", "current", "skippedVersion", "lastCheckAt", "lastError", "settings",
]);

/// `plugins.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginsConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// Plugin id → its record, as found (`plugin_state_of` reads one).
    pub plugins: Map,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// No plugin state.
pub fn create_default_plugins_config() -> PluginsConfig {
    PluginsConfig { version: 1, plugins: Map::new(), extra: Map::new() }
}

/// `plugins.json`; a `ZodError` when the outer shape does not read.
pub fn parse_plugins_config(value: &Value) -> rt::Result<PluginsConfig> {
    PLUGINS_CONFIG_SCHEMA.parse_as(value)
}

/// A plugin's state, validated, or the empty default when the file has no record for it. A `ZodError` when the record is
/// malformed: the caller must treat that plugin's state as unreadable and never write over it.
pub fn plugin_state_of(config: &PluginsConfig, id: &str) -> rt::Result<PluginState> {
    match config.plugins.get(id).filter(|record| !record.is_null()) {
        Some(record) => PLUGIN_STATE_SCHEMA.parse_as(record),
        None => PLUGIN_STATE_SCHEMA.parse_as(&json!({})),
    }
}

/// The knowledge-graph settings fields a record carries with a usable type; others read as absent (`None`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct StoredKnowledgeSettings {
    /// Legacy (the single indexing account, `Some(None)` = automatic); still written beside `account_policy` for older builds.
    pub account_id: Option<Option<String>>,
    /// The indexing accounts' selection policy, read field by field (`read_account_policy`).
    pub account_policy: Option<AccountPolicy>,
    pub model: Option<Option<String>>,
    pub concurrency: Option<i64>,
    pub relink: Option<bool>,
}

/// The knowledge-graph record's `settings`, field by field: a field of the wrong type (or a `settings` that is not an
/// object) reads as absent. Range checks and the legacy `accountId` → policy mapping are the caller's.
pub fn stored_knowledge_settings(state: &PluginState) -> StoredKnowledgeSettings {
    let Some(record) = state.settings.as_ref().and_then(Value::as_object) else { return StoredKnowledgeSettings::default() };
    // `null`, or a string that is not blank.
    let nullable_string = |key: &str| match record.get(key)? {
        Value::Null => Some(None),
        Value::String(text) if !str16::trim(text).is_empty() => Some(Some(text.clone())),
        _ => None,
    };
    StoredKnowledgeSettings {
        account_id: nullable_string("accountId"),
        account_policy: read_account_policy(record.get("accountPolicy")),
        model: nullable_string("model"),
        concurrency: record.get("concurrency").and_then(json::int),
        relink: record.get("relink").and_then(Value::as_bool),
    }
}

/// Mirrors `GptImageSaveTo` in `@orquester/api`; a project save whose folder does not read has none (the caller uses its
/// default folder).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StoredGptImageSaveTo {
    Chat,
    Project {
        #[serde(skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
}

/// The GPT Image settings fields a record carries with a usable value; others read as absent.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredGptImageSettings {
    /// `"auto"` or a Codex account id (whether it still exists is the caller's to check).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_to: Option<StoredGptImageSaveTo>,
}

const GPT_IMAGE_FOLDER_MAX_LENGTH: usize = 200;

/// Whether `folder` is a project-relative folder GPT Image may write into: POSIX separators, no leading `/`, no `.` or `..`
/// segment, no empty segment, no control character or backslash, at most 200 characters. A trailing `/` is allowed.
pub fn is_safe_gpt_image_folder(folder: &str) -> bool {
    if folder.is_empty() || str16::len(folder) > GPT_IMAGE_FOLDER_MAX_LENGTH {
        return false;
    }
    if re!(r"[\u0000-\u001f\u007f\\:]").test(folder) || folder.starts_with('/') {
        return false;
    }
    let path = folder.strip_suffix('/').unwrap_or(folder);
    path.split('/').all(|segment| !matches!(segment, "" | "." | "..") && str16::trim(segment) == segment)
}

/// The GPT Image record's `settings` (only `state.settings` is read), field by field: a field that does not read is absent;
/// a project folder that is not a safe relative path is dropped from its save. Unknown fields are left in the record.
pub fn stored_gpt_image_settings(state: &PluginState) -> StoredGptImageSettings {
    let Some(record) = state.settings.as_ref().and_then(Value::as_object) else { return StoredGptImageSettings::default() };
    let account = record.get("account").and_then(Value::as_str).filter(|id| !str16::trim(id).is_empty() && str16::len(id) <= 200);
    let save_to = record.get("saveTo").and_then(Value::as_object).and_then(|save_to| match save_to.get("kind")?.as_str()? {
        "chat" => Some(StoredGptImageSaveTo::Chat),
        "project" => {
            let folder = save_to.get("folder").and_then(Value::as_str).filter(|folder| is_safe_gpt_image_folder(folder));
            Some(StoredGptImageSaveTo::Project { folder: folder.map(str::to_owned) })
        }
        _ => None,
    });
    StoredGptImageSettings { account: account.map(str::to_owned), save_to }
}

/// The engine a ts-rust record names, or `None` when it names none this build knows.
pub fn stored_ts_checker_engine(state: &PluginState) -> Option<StoredTsCheckerEngine> {
    StoredTsCheckerEngine::from_name(state.engine.as_ref()?.as_str()?)
}
