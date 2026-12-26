//! Port of packages/config/src/secret-files.ts
//!
//! `vaults.json`, the Secret files plugin's vault index: one record per vault, keyed by (workspace, repoKey), holding each
//! managed file's versions (newest first), the excluded candidates, and per clone the version it last received or pushed.
//! Content lives beside it as blobs named by their sha256. Host-only: nothing here is sent to a client as is.
//!
//! The repo-key and managed-path rules are MIRRORED from `repoKeyProblem` and `secretFilePathProblem` of `@orquester/api`;
//! keep them in step. A vault this build cannot read is kept VERBATIM in `rejected`; a bad outer shape is an error, so the
//! daemon moves the file aside. Any change to an existing field's TYPE or MEANING must bump the file `version`.
use indexmap::IndexMap;
use rt::json::{Map as JsonMap, Value};
use rt::{Regex, re};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::LazyLock;
use zod::{DatetimeOptions, IssueData, NEVER, Schema, Val, z};

type Map = JsonMap<String, Value>;

/// The index file's name inside `secretFilesDir`.
pub const SECRET_VAULT_INDEX_FILE: &str = "vaults.json";
/// The content blobs' directory name inside `secretFilesDir`.
pub const SECRET_BLOBS_DIR_NAME: &str = "blobs";

/// An opaque, random version id (what the wire calls `version`).
pub static SECRET_VAULT_VERSION_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^v_[A-Za-z0-9_-]{8,64}$").clone());
/// A content hash, lowercase hex; also a blob's file name, so nothing else is ever joined onto the blobs dir.
pub static SECRET_BLOB_SHA256_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[0-9a-f]{64}$").clone());

/// Whether `value` is a content hash (`SECRET_BLOB_SHA256_PATTERN`).
pub fn is_secret_blob_sha256(value: &str) -> bool {
    SECRET_BLOB_SHA256_PATTERN.test(value)
}

// Mirrors of @orquester/api (see the header).
const REPO_KEY_MAX: usize = 512;
const SECRET_FILE_PATH_MAX: usize = 512;

fn repo_key_problem(repo_key: &str) -> Option<&'static str> {
    todo!()
}

fn secret_file_path_problem(path: &str) -> Option<&'static str> {
    todo!()
}

/// The same rule as `isValidName` of `@orquester/config`'s index.
fn workspace_name_problem(name: &str) -> Option<&'static str> {
    todo!()
}

/// A map keyed by stored text (project paths, file paths). Any bad key or value fails the whole map.
fn string_map(value: Schema, key_problem: fn(&str) -> Option<&'static str>) -> Schema {
    z::unknown().transform_ctx(move |raw, ctx| -> Val { todo!() })
}

/// `superRefine` with one custom issue: the text `problem` gives.
fn checked(problem: fn(&str) -> Option<&'static str>) -> Schema {
    z::string().super_refine(move |v, ctx| {
        if let Some(message) = problem(v.str()) {
            ctx.add_issue(IssueData::custom(message));
        }
    })
}
fn managed_path() -> Schema {
    checked(secret_file_path_problem)
}
fn version_id() -> Schema {
    z::string().regex(&SECRET_VAULT_VERSION_ID_PATTERN).message("not a vault version id")
}
fn timestamp() -> Schema {
    z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })
}
/// Whether no two items have the same string at `key`.
fn distinct(items: &Val, key: &str) -> bool {
    let mut seen = HashSet::new();
    items.as_array().is_none_or(|items| items.iter().all(|item| seen.insert(item[key].as_str())))
}
fn project_path_problem(key: &str) -> Option<&'static str> {
    (key.is_empty() || re!(r"[\u0000-\u001f\u007f]").test(key)).then_some("not a project path")
}

zod::schema! {
    pub static SECRET_VAULT_UPDATED_BY_SCHEMA = z::object([
        ("kind", z::enum_(["user", "agent"])),
        ("threadId", z::string().min(1).optional()),
        ("projectName", z::string().min(1).optional()),
    ])
    .passthrough();

    pub static SECRET_VAULT_FILE_VERSION_SCHEMA = z::object([
        ("id", version_id()),
        ("sha256", z::string().regex(&SECRET_BLOB_SHA256_PATTERN).message("not a sha256")),
        ("updatedAt", timestamp()),
        ("updatedBy", SECRET_VAULT_UPDATED_BY_SCHEMA.clone()),
    ])
    .passthrough();

    /// Checks SHAPE, not the service's limits: a read that re-applied them would hide a vault a build with other limits
    /// stored.
    pub static SECRET_VAULT_FILE_SCHEMA = z::object([
        ("path", managed_path()),
        (
            "versions",
            z::array(SECRET_VAULT_FILE_VERSION_SCHEMA.clone()).min(1).refine(|v| distinct(v, "id"), "repeated version id"),
        ),
    ])
    .passthrough();

    pub static SECRET_VAULT_CLONE_SCHEMA = z::object([
        ("baselines", string_map(version_id(), secret_file_path_problem)),
        ("unlistedAt", timestamp().optional()),
    ])
    .passthrough();

    pub static SECRET_VAULT_RECORD_SCHEMA = z::object([
        ("workspace", checked(workspace_name_problem)),
        ("repoKey", checked(repo_key_problem)),
        ("files", z::array(SECRET_VAULT_FILE_SCHEMA.clone()).refine(|v| distinct(v, "path"), "repeated file path")),
        ("excluded", z::array(managed_path()).default(json!([]))),
        (
            "retired",
            z::array(SECRET_VAULT_FILE_SCHEMA.clone()).refine(|v| distinct(v, "path"), "repeated retired file path").optional(),
        ),
        (
            "clones",
            string_map(SECRET_VAULT_CLONE_SCHEMA.clone(), project_path_problem)
                .optional()
                .transform(|clones| Val(clones.0.or_else(|| Some(json!({}))))),
        ),
        ("createdAt", timestamp()),
        ("updatedAt", timestamp()),
    ])
    .passthrough();
}

crate::string_enum! {
    /// Who wrote a file version.
    pub enum SecretVaultUpdatedByKind {
        User = "user",
        Agent = "agent",
    }
}

/// `z.infer<typeof secretVaultUpdatedBySchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultUpdatedByRecord {
    pub kind: SecretVaultUpdatedByKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof secretVaultFileVersionSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultFileVersionRecord {
    pub id: String,
    pub sha256: String,
    pub updated_at: String,
    pub updated_by: SecretVaultUpdatedByRecord,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof secretVaultFileSchema>`: a managed file, its versions newest first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultFileRecordConfig {
    pub path: String,
    pub versions: Vec<SecretVaultFileVersionRecord>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof secretVaultCloneSchema>`: file path → the version id the clone last received or pushed.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultCloneRecordConfig {
    pub baselines: IndexMap<String, String>,
    /// Since when this clone is no longer listed with the vault's repo (absent: listed). Its baselines are kept through a
    /// grace period, so a clone that briefly drops out of the listing keeps its `deleted` files flagged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlisted_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof secretVaultRecordSchema>`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultRecordConfig {
    pub workspace: String,
    pub repo_key: String,
    pub files: Vec<SecretVaultFileRecordConfig>,
    pub excluded: Vec<String>,
    /// Files the vault no longer manages, with their version history kept for manual recovery. A path appears at most
    /// once, and may also be managed again (a new history).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retired: Option<Vec<SecretVaultFileRecordConfig>>,
    /// By the clone's project path.
    pub clones: IndexMap<String, SecretVaultCloneRecordConfig>,
    pub created_at: String,
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The key a vault is identified by in maps (a NUL cannot occur in either part).
pub fn secret_vault_key(workspace: &str, repo_key: &str) -> String {
    format!("{workspace}\0{repo_key}")
}

/// A read `vaults.json`: the vaults, plus everything this build cannot use, kept VERBATIM. Not serialised as is:
/// `serialize_secret_vaults_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct SecretVaultsFile {
    /// Always 1.
    pub version: i64,
    pub vaults: Vec<SecretVaultRecordConfig>,
    /// The `vaults` entries not in `vaults`, exactly as found, in file order: those that fail the record schema, and those
    /// whose (workspace, repoKey) an earlier record already has.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `vaults`, exactly as found.
    pub extra: Map,
}

/// Entry-wise tolerant; a bad outer shape (a `version` other than 1 included) is an error.
pub fn parse_secret_vaults_config(raw: &Value) -> rt::Result<SecretVaultsFile> {
    todo!()
}

/// The file as written: the vaults, then the entries this build could not read and the unknown keys, verbatim.
pub fn serialize_secret_vaults_file(file: &SecretVaultsFile) -> Map {
    todo!()
}
