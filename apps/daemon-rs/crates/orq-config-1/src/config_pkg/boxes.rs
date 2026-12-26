//! Port of packages/config/src/boxes.ts
//!
//! Ephemeral AI VMs, the persisted stores:
//! - `boxes.json` (`BOXES_STORE_SCHEMA`): box records and the plugin's non-secret settings. Tolerant: unknown fields,
//!   unknown box states and records of other versions are kept on rewrite.
//! - `box-secrets.json` (`BOX_SECRETS_SCHEMA`, mode 0600): provider and Tailscale credentials, Windows passwords. Never
//!   sent to clients, never logged.
use rt::json::{Map as JsonMap, Value};
use rt::{Regex, re};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::LazyLock;
use zod::{Schema, z};

type Map = JsonMap<String, Value>;

pub const BOXES_STORE_VERSION: i64 = 1;
pub const BOX_SECRETS_VERSION: i64 = 1;

fn iso_string() -> Schema {
    z::string()
}

zod::schema! {
    pub static STORED_BOX_SETUP_STEP_SCHEMA = z::object([
        ("id", z::string()),
        ("label", z::string()),
        ("state", z::string()),
        ("startedAt", iso_string().nullable().optional()),
        ("finishedAt", iso_string().nullable().optional()),
        ("message", z::string().nullable().optional()),
    ])
    .passthrough();

    pub static STORED_BOX_PROJECT_SCHEMA = z::object([
        ("workspace", z::string()),
        ("name", z::string()),
        ("path", z::string()),
        ("source", z::string().optional()),
        ("cloneUrl", z::string().optional()),
        ("remoteUrl", z::string().optional()),
        ("ref", z::string().optional()),
        ("repoId", z::string().optional()),
        ("repoKey", z::string().optional()),
        ("repoName", z::string().optional()),
        ("templateCommand", z::string().optional()),
        ("templateStartedAt", z::string().optional()),
    ])
    .passthrough();

    /// An account lent to a box: names and times only, never a token.
    pub static STORED_ACCOUNT_LEND_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("accountId", z::string().min(1)),
        ("agent", z::string()),
        ("label", z::string()),
        ("threadId", z::string().nullable().optional()),
        ("purposeNote", z::string().optional()),
        ("createdAt", iso_string()),
        ("expiresAt", iso_string()),
        ("endedAt", iso_string().nullable().optional()),
        ("endReason", z::string().nullable().optional()),
    ])
    .passthrough();

    /// One box. `state`, `kind`, `provider` and `purpose` stay plain strings so a record from a newer build is never
    /// dropped; readers narrow them with the `is_box_*` guards of `@orquester/api`.
    pub static STORED_BOX_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("purpose", z::string()),
        ("kind", z::string()),
        ("provider", z::string()),
        ("region", z::string()),
        ("regionLabel", z::string().optional()),
        ("size", z::string()),
        ("sizeLabel", z::string().optional()),
        ("image", z::string().nullable().optional()),
        ("name", z::string()),
        ("providerRef", z::record_of(z::unknown()).optional()),
        ("os", z::string().nullable().optional()),
        ("arch", z::string().nullable().optional()),
        ("libc", z::string().nullable().optional()),
        ("kvm", z::boolean().optional()),
        ("hourlyUsd", z::number().nullable().optional()),
        ("createdAt", iso_string()),
        ("readyAt", iso_string().nullable().optional()),
        ("deadlineAt", iso_string().nullable().optional()),
        ("destroyedAt", iso_string().nullable().optional()),
        ("lastSeenAt", iso_string().nullable().optional()),
        ("state", z::string()),
        ("stateReason", z::string().nullable().optional()),
        ("destroyedReason", z::string().nullable().optional()),
        ("project", STORED_BOX_PROJECT_SCHEMA.nullable().optional()),
        ("threadId", z::string().nullable().optional()),
        ("purposeNote", z::string().nullable().optional()),
        ("accountLends", z::unknown().optional()),
        ("credentialHash", z::string().optional()),
        ("bootstrapTokenHash", z::string().optional()),
        ("bootstrapExpiresAt", iso_string().optional()),
        ("connectRoute", z::string().optional()),
        ("machineName", z::string().optional()),
        ("deviceHost", z::boolean().optional()),
        ("pairingCodeHash", z::string().optional()),
        ("pairingExpiresAt", iso_string().optional()),
        ("setup", z::array(STORED_BOX_SETUP_STEP_SCHEMA.clone()).optional()),
    ])
    .passthrough();

    pub static BOX_CONNECTION_SETTINGS_SCHEMA = z::object([
        ("mode", z::string().optional()),
        ("publicUrl", z::string().nullable().optional()),
        ("tailscaleDaemonUrl", z::string().nullable().optional()),
        ("tailnet", z::string().nullable().optional()),
        ("tailscaleWorkloadClientId", z::string().nullable().optional()),
        ("tailscaleWorkloadAudience", z::string().nullable().optional()),
        (
            "lastCheck",
            z::object([("at", iso_string()), ("ok", z::boolean()), ("message", z::string().nullable().optional())])
                .passthrough()
                .optional(),
        ),
    ])
    .passthrough();

    pub static BLACKSMITH_SETTINGS_SCHEMA = z::object([
        ("gitAccountId", z::string().optional()),
        ("org", z::string().optional()),
        ("repo", z::string().optional()),
        ("workflowFile", z::string().optional()),
        ("testedAt", iso_string().optional()),
    ])
    .passthrough();

    pub static BOX_PROVIDER_SETTINGS_SCHEMA = z::object([
        ("status", z::string().optional()),
        ("error", z::string().nullable().optional()),
        ("checkedAt", iso_string().optional()),
        (
            "windowsImage",
            z::object([
                ("state", z::string()),
                ("imageId", z::string().optional()),
                ("region", z::string().optional()),
                ("message", z::string().nullable().optional()),
                ("updatedAt", iso_string().optional()),
            ])
            .passthrough()
            .optional(),
        ),
    ])
    .passthrough();

    /// `boxes.json`. `installationId`: see `BOX_INSTALLATION_ID_PATTERN`, absent in stores written before it existed.
    /// `orphanSweepPausedUntil`: set when a corrupt boxes.json was moved aside; until then the reconciler destroys no
    /// instance of this installation that has no record at all.
    pub static BOXES_STORE_SCHEMA = z::object([
        ("version", z::number().int().optional()),
        ("installationId", z::string().optional()),
        ("orphanSweepPausedUntil", iso_string().optional()),
        ("boxes", z::record_of(STORED_BOX_SCHEMA.clone()).default(json!({}))),
        ("connection", BOX_CONNECTION_SETTINGS_SCHEMA.optional()),
        ("blacksmith", BLACKSMITH_SETTINGS_SCHEMA.optional()),
        ("providers", z::record_of(BOX_PROVIDER_SETTINGS_SCHEMA.clone()).optional()),
    ])
    .passthrough();

    /// `box-secrets.json`. `providers`: provider id → credential field id → value. `windowsPasswords`: box id → the
    /// administrator password the provider returned at creation.
    pub static BOX_SECRETS_SCHEMA = z::object([
        ("version", z::number().int().optional()),
        ("providers", z::record_of(z::record_of(z::string())).default(json!({}))),
        (
            "tailscale",
            z::object([
                ("apiToken", z::string().optional()),
                ("oauthClientId", z::string().optional()),
                ("oauthClientSecret", z::string().optional()),
            ])
            .passthrough()
            .optional(),
        ),
        ("windowsPasswords", z::record_of(z::string()).optional()),
    ])
    .passthrough();
}

/// One step of a box's setup.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredBoxSetupStep {
    pub id: String,
    pub label: String,
    pub state: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub message: Option<Option<String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The project a box was made for.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredBoxProject {
    pub workspace: String,
    pub name: String,
    pub path: String,
    /// How the project was created: "empty" | "clone" | "create" | "template".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone_url: Option<String>,
    /// The clone URL actually used (SSH or HTTPS), credentials stripped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    /// Template tab: the command typed into the box's first terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_command: Option<String>,
    /// When the daemon opened that terminal and typed the command (it is typed once).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_started_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// An account lent to a box. `ended_at` set: ended, and its files on the box are still to be removed once it is connected.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAccountLend {
    pub id: String,
    pub account_id: String,
    pub agent: String,
    pub label: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose_note: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<Option<String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The lends of `StoredBox.account_lends` that parse. That field stays unknown in the box's own schema: one malformed lend
/// must not lose its box, and a rewrite keeps an entry this build cannot read.
pub fn parse_stored_account_lends(raw: Option<&Value>) -> Vec<StoredAccountLend> {
    let entries = raw.and_then(Value::as_array).into_iter().flatten();
    entries.filter_map(|entry| STORED_ACCOUNT_LEND_SCHEMA.safe_parse_as(entry).ok()).collect()
}

/// One box as stored (`STORED_BOX_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredBox {
    pub id: String,
    pub purpose: String,
    pub kind: String,
    pub provider: String,
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region_label: Option<String>,
    pub size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_label: Option<String>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub image: Option<Option<String>>,
    /// The provider-side instance name: `orq-<id>` (the reconciler's marker where tags are missing).
    pub name: String,
    /// Provider-specific identity of the instance (ids, zone, run id …), set once create returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_ref: Option<Map>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub os: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub arch: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub libc: Option<Option<String>>,
    /// Whether `/dev/kvm` was usable by `orq-agent` at connect (Linux; absent: not reported).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kvm: Option<bool>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub hourly_usd: Option<Option<f64>>,
    pub created_at: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub destroyed_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<Option<String>>,
    pub state: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub destroyed_reason: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub project: Option<Option<StoredBoxProject>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub purpose_note: Option<Option<String>>,
    /// Read with `parse_stored_account_lends`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub account_lends: Option<Value>,
    /// SHA-256 (hex) of the per-box credential issued at first connect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_hash: Option<String>,
    /// SHA-256 (hex) of the single-use bootstrap token, until used or expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bootstrap_token_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bootstrap_expires_at: Option<String>,
    /// Which route the box was told to dial: "public-url" | "tailscale".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_route: Option<String>,
    /// Bring-your-own machines (`provider: "byo"`): the owner's name for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_name: Option<String>,
    /// Bring-your-own machines: "Use for device simulators".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_host: Option<bool>,
    /// Bring-your-own machines: SHA-256 (hex) of the one-time pairing code, until fetched or expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_code_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<Vec<StoredBoxSetupStep>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The result of the last connection check.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConnectionLastCheck {
    pub at: String,
    pub ok: bool,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub message: Option<Option<String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof boxConnectionSettingsSchema>` (the box store's `BoxConnectionSettingsRecord`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConnectionSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub public_url: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailscale_daemon_url: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<Option<String>>,
    /// Tailscale federated identity (client id + audience) macOS runners join the tailnet with.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailscale_workload_client_id: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailscale_workload_audience: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check: Option<BoxConnectionLastCheck>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof blacksmithSettingsSchema>` (the box store's `BlacksmithSettingsRecord`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlacksmithSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// `owner/name` of the private control repo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_file: Option<String>,
    /// Last successful test run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tested_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// Prepared Windows image (snapshot) for providers that need one.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProviderWindowsImage {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub message: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof boxProviderSettingsSchema>` (the box store's `BoxProviderSettingsRecord`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProviderSettings {
    /// Validation result of the stored credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub error: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_image: Option<BoxProviderWindowsImage>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// This appdir's installation id, written once. New boxes carry it in their `orquester-install` tag and their
/// `orq-<installationId>-<boxId>` name, so the reconciler of one appdir never sweeps another's boxes on a shared provider
/// account.
pub static BOX_INSTALLATION_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[0-9a-f]{8}$").clone());

// Sync: box → host config changes waiting for approval, and the per-box sync baseline.

pub const BOX_CONFIG_CHANGES_VERSION: i64 = 1;
pub const BOX_SYNC_BASELINE_VERSION: i64 = 1;

zod::schema! {
    /// One file of a change set: the wire `BoxConfigChangeFile` plus what the daemon pins to decide it.
    pub static STORED_BOX_CONFIG_CHANGE_FILE_SCHEMA = z::object([
        ("path", z::string()),
        ("change", z::string()),
        ("executable", z::boolean().optional()),
        ("diff", z::string().optional()),
        ("truncated", z::boolean().optional()),
        ("binary", z::boolean().optional()),
        ("hostHash", z::string().nullable().optional()),
        ("boxHash", z::string().nullable().optional()),
        ("root", z::string().optional()),
        ("agent", z::string().optional()),
    ])
    .passthrough();

    /// A change set; `state` is a plain string so a state from a newer build is kept, not dropped.
    pub static STORED_BOX_CONFIG_CHANGE_SET_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("boxId", z::string()),
        ("threadId", z::string().nullable().optional()),
        ("createdAt", iso_string()),
        ("decidedAt", iso_string().nullable().optional()),
        ("state", z::string()),
        ("files", z::array(STORED_BOX_CONFIG_CHANGE_FILE_SCHEMA.clone())),
    ])
    .passthrough();

    /// `config-changes.json`. `changes` is read entry by entry (`parse_box_config_changes_store`).
    pub static BOX_CONFIG_CHANGES_STORE_SCHEMA = z::object([
        ("version", z::number().int().optional()),
        ("changes", z::array(z::unknown()).default(json!([]))),
    ])
    .passthrough();

    /// What config sync last agreed with a box for one host path.
    pub static BOX_SYNC_BASELINE_ENTRY_SCHEMA =
        z::object([("h", z::string()), ("s", z::number()), ("m", z::number())]).passthrough();

    /// `boxes/sync/<boxId>.json`: host path → `BOX_SYNC_BASELINE_ENTRY_SCHEMA`. A disposable cache.
    pub static BOX_SYNC_BASELINE_SCHEMA = z::object([
        ("version", z::number().int().optional()),
        ("entries", z::record_of(z::unknown()).default(json!({}))),
    ])
    .passthrough();
}

/// One file of a change set (`STORED_BOX_CONFIG_CHANGE_FILE_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredBoxConfigChangeFile {
    pub path: String,
    pub change: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<bool>,
    /// SHA-256 hex of the host content when the set was made; null when the file was absent there.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub host_hash: Option<Option<String>>,
    /// SHA-256 hex of the box content when the set was made; null when the file was absent there.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub box_hash: Option<Option<String>>,
    /// The sync root the file belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A change set (`STORED_BOX_CONFIG_CHANGE_SET_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredBoxConfigChangeSet {
    pub id: String,
    pub box_id: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    pub created_at: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<Option<String>>,
    pub state: String,
    pub files: Vec<StoredBoxConfigChangeFile>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `config-changes.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedBoxConfigChangesStore {
    /// The envelope's own fields other than `changes` (kept on rewrite).
    pub envelope: Map,
    /// Readable sets, in file order.
    pub sets: Vec<StoredBoxConfigChangeSet>,
    /// Entries this build could not read, kept verbatim.
    pub unreadable: Vec<Value>,
}

/// Tolerant read of `config-changes.json`; a value that is not an envelope at all reads as empty.
pub fn parse_box_config_changes_store(value: Option<&Value>) -> ParsedBoxConfigChangesStore {
    let Ok(Value::Object(mut envelope)) = BOX_CONFIG_CHANGES_STORE_SCHEMA.safe_parse(value) else {
        let envelope = Map::from_iter([("version".to_string(), BOX_CONFIG_CHANGES_VERSION.into())]);
        return ParsedBoxConfigChangesStore { envelope, ..Default::default() };
    };
    let changes = rt::json::delete(&mut envelope, "changes");
    let mut store = ParsedBoxConfigChangesStore { envelope, ..Default::default() };
    for entry in changes.as_ref().and_then(Value::as_array).into_iter().flatten() {
        match STORED_BOX_CONFIG_CHANGE_SET_SCHEMA.safe_parse_as(entry) {
            Ok(set) => store.sets.push(set),
            Err(_) => store.unreadable.push(entry.clone()),
        }
    }
    store
}

/// `h`: SHA-256 of the file's synced view (equal on both sides then); `s`/`m`: the box file's size and mtime then (a box
/// file still at those is unchanged).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSyncBaselineEntry {
    pub h: String,
    pub s: f64,
    pub m: f64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
