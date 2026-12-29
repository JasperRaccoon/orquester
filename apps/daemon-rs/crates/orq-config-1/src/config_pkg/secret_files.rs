//! Port of packages/config/src/secret-files.ts
//!
//! `vaults.json`, the Secret files plugin's vault index: one record per vault, keyed by (workspace, repoKey), holding each
//! managed file's versions (newest first), the excluded candidates, and per clone the version it last received or pushed.
//! Content lives beside it as blobs named by their sha256. Host-only: nothing here is sent to a client as is.
//!
//! `@orquester/api` re-exports the repo-key and managed-path rules for the rest of the daemon. A vault this build cannot
//! read is kept VERBATIM in `rejected`; a bad outer shape is an error, so the daemon moves the file aside. Any change to an
//! existing field's TYPE or MEANING must bump the file `version`.
use indexmap::IndexMap;
use rt::json::{self, Map as JsonMap, Value};
use rt::{Error, Regex, re, str16};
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

pub const REPO_KEY_MAX: usize = 512;
/// A managed path, in UTF-16 units.
pub const SECRET_FILE_PATH_MAX: usize = 512;

/// Why `repo_key` is not a repo key, or `None` when it is one: a lowercased `host/owner[/…]/repo` of at most
/// [`REPO_KEY_MAX`] chars, never a filesystem path, never `..`. (TS takes `unknown`: pass `""` for a non-string, it answers
/// the same.)
pub fn repo_key_problem(repo_key: &str) -> Option<&'static str> {
    if repo_key.is_empty() {
        return Some("The repo key is empty.");
    }
    if str16::len(repo_key) > REPO_KEY_MAX {
        return Some("The repo key is too long.");
    }
    if re!(r"[\s\u0000-\u001f\u007f]").test(repo_key) {
        return Some("The repo key may not contain whitespace or control characters.");
    }
    if repo_key != repo_key.to_lowercase() {
        return Some("The repo key must be lowercase.");
    }
    if re!(r"^[/\\]|^[a-z]:", "i").test(repo_key) || repo_key.contains('\\') {
        return Some("The repo key may not be a path.");
    }
    let segments: Vec<&str> = repo_key.split('/').collect();
    if segments.len() < 3 || segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
        return Some("The repo key must look like host/owner/repo.");
    }
    None
}

/// Why `path` is not a managed-file path, or `None` when it is one: relative to the clone root, `/`-separated, no empty /
/// `.` / `..` segments, no backslash, no control characters, no `.git` segment (any case), at most
/// [`SECRET_FILE_PATH_MAX`]. (Symlinks and containment are checked on disk by the daemon. TS takes `unknown`: pass `""` for a
/// non-string, it answers the same.)
pub fn secret_file_path_problem(path: &str) -> Option<&'static str> {
    if path.is_empty() {
        return Some("The path is empty.");
    }
    if str16::len(path) > SECRET_FILE_PATH_MAX {
        return Some("The path is too long.");
    }
    if re!(r"[\u0000-\u001f\u007f]").test(path) {
        return Some("The path may not contain control characters.");
    }
    if path.contains('\\') {
        return Some("Use / to separate folders.");
    }
    if path.starts_with('/') || re!(r"^[a-z]:", "i").test(path) {
        return Some("The path must be relative to the project folder.");
    }
    if path.split('/').any(|segment| matches!(segment, "" | "." | "..")) {
        return Some("The path may not contain empty, '.' or '..' parts.");
    }
    if path.split('/').any(|segment| segment.to_lowercase() == ".git") {
        return Some("Files inside .git can't be managed.");
    }
    None
}

/// The same rule as `isValidName` of `@orquester/config`'s index.
fn workspace_name_problem(name: &str) -> Option<&'static str> {
    (name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\\')).then_some("not a workspace name")
}

/// A map keyed by stored text (project paths, file paths). Any bad key or value fails the whole map.
fn string_map(value: Schema, key_problem: fn(&str) -> Option<&'static str>) -> Schema {
    z::unknown().transform_ctx(move |raw, ctx| -> Val {
        let Some(raw) = raw.as_object() else {
            ctx.add_issue(IssueData::custom("expected an object"));
            return NEVER.into();
        };
        let mut out = Map::new();
        for (key, entry) in raw {
            if let Some(problem) = key_problem(key) {
                ctx.add_issue(IssueData::custom_at([key], problem));
                return NEVER.into();
            }
            match value.safe_parse(entry) {
                Ok(parsed) => {
                    out.insert(key.clone(), parsed);
                }
                Err(error) => {
                    let message = error.first().map_or("invalid", |issue| &issue.message);
                    ctx.add_issue(IssueData::custom_at([key], message));
                    return NEVER.into();
                }
            }
        }
        out.into()
    })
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

zod::schema! {
    static SECRET_VAULTS_OUTER_SCHEMA =
        z::object([("version", z::literal(1).default(1)), ("vaults", z::array(z::unknown()).default(json!([])))]);
}

rt::string_enum! {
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
    let mut outer = SECRET_VAULTS_OUTER_SCHEMA.safe_parse(raw).map_err(|error| {
        let issue = error.first();
        let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(|| "the file".into(), |issue| issue.path_join("."));
        let message = issue.map_or("invalid", |issue| &issue.message);
        Error::new(format!("Not a version-1 secret vaults file ({place}: {message})"))
    })?;
    let mut vaults = vec![];
    let mut rejected = vec![];
    let mut keys = HashSet::new();
    for entry in outer["vaults"].as_array_mut().map(std::mem::take).unwrap_or_default() {
        match SECRET_VAULT_RECORD_SCHEMA.safe_parse_as::<SecretVaultRecordConfig>(&entry) {
            Ok(vault) if keys.insert(secret_vault_key(&vault.workspace, &vault.repo_key)) => vaults.push(vault),
            _ => rejected.push(entry),
        }
    }
    let known = |key: &str| matches!(key, "version" | "vaults");
    let entries = raw.as_object().into_iter().flatten();
    let extra = entries.filter(|(key, _)| !known(key)).map(|(key, value)| (key.clone(), value.clone())).collect();
    Ok(SecretVaultsFile { version: 1, vaults, rejected, extra })
}

/// The file as written: the vaults, then the entries this build could not read and the unknown keys, verbatim.
pub fn serialize_secret_vaults_file(file: &SecretVaultsFile) -> Map {
    let vaults = file.vaults.iter().map(json::to_value).chain(file.rejected.iter().cloned());
    let mut out = Map::from_iter([("version".to_string(), 1.into()), ("vaults".to_string(), Value::Array(vaults.collect()))]);
    out.extend(file.extra.clone());
    json::order_keys(&mut out);
    out
}
