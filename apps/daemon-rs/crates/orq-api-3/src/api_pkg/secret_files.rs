//! Port of packages/api/src/secret-files.ts
//!
//! Secret files, the built-in "Secret files" plugin (docs/superpowers/specs/2026-10-19-secret-files-plugin-design.md).
//!
//! One **vault** per repo per workspace, identified by `(workspace, repoKey)`, holds the source-of-truth copy of the repo's
//! secret files (gitignored `.env` files and any the user adds). Every clone of the repo in that workspace (its non-archived
//! projects with that `repoKey`) gets the files and is kept in sync; a clone whose copy differs is flagged for Push / Reset.
//!
//! Nothing here ever carries secret CONTENT: paths, opaque version ids, timestamps, states and key-name compares only. The
//! vault lives on the daemon (`<appdir>/daemon/secret-files/`).
use indexmap::IndexMap;
use rt::{str16, string_enum};
use serde::{Deserialize, Serialize};

// Limits (enforced by the daemon; the UI mirrors them)

/// One secret file's content, in a clone or the vault.
pub const SECRET_FILE_MAX_BYTES: usize = 1024 * 1024;

/// Managed files per vault.
pub const SECRET_FILES_MAX_PER_VAULT: usize = 50;

/// A managed path, in UTF-16 units.
pub const SECRET_FILE_PATH_MAX: usize = 512;

/// Vault versions kept per file (current + history), for manual recovery only.
pub const SECRET_FILE_HISTORY_MAX: usize = 10;

/// Conventional secret-file names end in none of these (`.env.example` is a template, not a secret).
pub const SECRET_FILE_TEMPLATE_SUFFIXES: &[&str] = &[".example", ".sample", ".template", ".dist", ".defaults"];

// States

string_enum! {
    /// One managed file in one clone (spec §4):
    /// - `synced` — the clone's copy is the vault's current version.
    /// - `missing` — the clone never had it; the daemon copies it in (when its parent dir exists).
    /// - `missing-dir` — missing, and its parent directory doesn't exist in this clone; flagged, nothing created.
    /// - `outdated` — the clone still has the vault version it last received; the daemon updates it.
    /// - `modified` — the clone's copy differs from both its baseline and the vault: flagged (Push / Reset).
    /// - `deleted` — the clone had it (has a baseline) and it's gone: flagged (Reset restores it).
    /// - `refused` — the file can't be managed in this clone (see [`SecretFileRefusal`]).
    pub enum SecretFileState {
        Synced = "synced",
        Missing = "missing",
        MissingDir = "missing-dir",
        Outdated = "outdated",
        Modified = "modified",
        Deleted = "deleted",
        Refused = "refused",
    }
}

pub const SECRET_FILE_STATES: &[SecretFileState] = SecretFileState::ALL;

/// States the user has to act on (badge, header count, project bar).
pub const SECRET_FILE_ATTENTION_STATES: &[SecretFileState] =
    &[SecretFileState::Modified, SecretFileState::Deleted, SecretFileState::MissingDir, SecretFileState::Refused];

/// Whether `state` is one of [`SECRET_FILE_ATTENTION_STATES`].
pub fn secret_file_needs_attention(state: SecretFileState) -> bool {
    SECRET_FILE_ATTENTION_STATES.contains(&state)
}

string_enum! {
    /// Why a managed path can't be synced in a clone: `tracked` (git tracks it there), `symlink` (the file or a parent dir is a
    /// symlink), `outside` (resolves outside the clone), `not-a-file`, `too-large` (over [`SECRET_FILE_MAX_BYTES`]), `unreadable`.
    pub enum SecretFileRefusal {
        Tracked = "tracked",
        Symlink = "symlink",
        Outside = "outside",
        NotAFile = "not-a-file",
        TooLarge = "too-large",
        Unreadable = "unreadable",
    }
}

// Records (wire)

string_enum! {
    #[derive(Default)]
    pub enum SecretFileUpdatedByKind { #[default] User = "user", Agent = "agent" }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileUpdatedBy {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub kind: SecretFileUpdatedByKind,
    /// The agent chat that pushed it (`kind: "agent"`).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// The clone the content came from (its project name), when it came from a clone.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultFile {
    /// Relative to the clone root, `/`-separated (see [`secret_file_path_problem`]).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    /// Opaque id of the vault's current content (never a content hash).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub version: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub updated_by: SecretFileUpdatedBy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCloneState {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    pub state: SecretFileState,
    /// Set with `state: "refused"`.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub refusal: Option<SecretFileRefusal>,
    /// Opaque token of this clone's current copy (absent when it has none): it changes whenever the content does, and is NOT a
    /// content hash (a keyed digest with a per-daemon-process secret), so it reveals nothing. Pass it back in
    /// [`SecretFilesCloneRequest::expect`] to act only on the content the user or the approval card saw.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub content_token: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFilesClone {
    /// The project directory (as `ProjectSummary.path`).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub project_path: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub project_name: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub files: Vec<SecretFileCloneState>,
    /// Any file in a [`SECRET_FILE_ATTENTION_STATES`] state.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub needs_attention: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultSummary {
    pub workspace: String,
    pub repo_key: String,
    #[serde(with = "rt::serde_ext::int")]
    pub file_count: i64,
    /// Clones with `needsAttention`.
    #[serde(with = "rt::serde_ext::int")]
    pub clones_needing_attention: i64,
    /// Conventional candidates found in some clone, neither managed nor excluded.
    #[serde(with = "rt::serde_ext::int")]
    pub new_candidates: i64,
    pub updated_at: String,
}

/// Orders every detail the daemon publishes for one vault: `boot` identifies the daemon process, `seq` grows with every published
/// change (vault or clone state). A client keeps the detail with the higher `seq` of the same `boot`, and accepts any detail of a
/// different `boot` (the daemon restarted).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultRevision {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub boot: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub seq: i64,
}

/// One vault whole: the fields of a [`SecretVaultSummary`] ([`SecretVaultDetail::summary`]), then its own, `revision` last as the
/// daemon writes it. The agent tools only cast the daemon's answers, so a missing or odd field costs itself, not the vault.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultDetail {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub workspace: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub repo_key: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub file_count: i64,
    /// Clones with `needsAttention`.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub clones_needing_attention: i64,
    /// Conventional candidates found in some clone, neither managed nor excluded.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub new_candidates: i64,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub files: Vec<SecretVaultFile>,
    /// Candidate paths the user turned off; never suggested again.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub excluded: Vec<String>,
    /// The new candidates' paths (see `newCandidates`).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub candidates: Vec<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub clones: Vec<SecretFilesClone>,
    /// Absent from daemons predating it: order those by `updatedAt`.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub revision: Option<SecretVaultRevision>,
}
impl SecretVaultDetail {
    /// The detail's own summary fields.
    pub fn summary(&self) -> SecretVaultSummary {
        SecretVaultSummary {
            workspace: self.workspace.clone(),
            repo_key: self.repo_key.clone(),
            file_count: self.file_count,
            clones_needing_attention: self.clones_needing_attention,
            new_candidates: self.new_candidates,
            updated_at: self.updated_at.clone(),
        }
    }
}

// Compare (names only, never values)

string_enum! {
    /// Relative to the vault: `added` = in the clone/left side but not the vault/right side.
    pub enum SecretKeyChange {
        Added = "added",
        Removed = "removed",
        Changed = "changed",
        Same = "same",
    }
}

/// One variable of an `env` compare.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCompareKey {
    pub key: String,
    pub change: SecretKeyChange,
}

string_enum! {
    #[derive(Default)]
    pub enum SecretFileCompareSide { Left = "left", #[default] Right = "right" }
}

/// A compare: names only, never values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SecretFileCompare {
    /// Both sides parse as KEY=VALUE (dotenv).
    Env {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
        keys: Vec<SecretFileCompareKey>,
    },
    /// Anything else: line counts only.
    Lines {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        lines_added: i64,
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        lines_removed: i64,
    },
    /// One side has no file.
    Missing {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        side: SecretFileCompareSide,
    },
}

// Setup scan (the "Secret files…" dialog's first step)

/// One distinct content of a candidate across clones (clones with identical copies share a variant).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileVariant {
    /// Opaque, valid only for this scan's answer.
    pub variant_id: String,
    /// The clones holding this exact content.
    pub project_paths: Vec<String>,
    /// Newest mtime among them.
    pub modified_at: String,
    /// For `format: "env"` candidates: the variable names it has. For others: its line count.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub key_count: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub line_count: Option<i64>,
}

string_enum! {
    /// Whether every variant of a candidate parses as KEY=VALUE.
    pub enum SecretFileCandidateFormat { Env = "env", Lines = "lines" }
}

/// One variable of an `env` candidate, per variant.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCandidateKey {
    pub key: String,
    /// Variant id → the value class it holds; `None` (JSON `null`) where the variant has no such key.
    pub by_variant: IndexMap<String, Option<i64>>,
}

/// A clone a candidate's path is refused in, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCandidateRefusal {
    pub project_path: String,
    pub refusal: SecretFileRefusal,
}

/// One path a scan found. (The fields are in the order the daemon writes them.)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCandidate {
    pub path: String,
    /// Matched the conventional `.env` / `.env.*` rule (vs added by hand or managed).
    pub conventional: bool,
    pub managed: bool,
    pub excluded: bool,
    pub format: SecretFileCandidateFormat,
    pub variants: Vec<SecretFileVariant>,
    /// Pre-selected source: the newest variant.
    pub default_variant_id: Option<String>,
    /// Clones where this path is refused, and why.
    pub refused: Vec<SecretFileCandidateRefusal>,
    /// `format: "env"` only: every variable name across variants and, per variant, whether it has the key and which value class
    /// it holds (variants with equal values for a key share a class number; values themselves are never sent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<SecretFileCandidateKey>>,
}

/// One of the repo's clones in a scan's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCandidateClone {
    pub project_path: String,
    pub project_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCandidatesResponse {
    pub workspace: String,
    pub repo_key: String,
    /// The repo's clones in this workspace.
    pub clones: Vec<SecretFileCandidateClone>,
    pub candidates: Vec<SecretFileCandidate>,
}

// Routes

/// TS `secretFilesRoutes`.
pub mod secret_files_routes {
    /// GET → `SecretVaultsResponse`.
    pub const LIST: &str = "/api/secret-files";
    /// `?workspace=&repoKey=` GET → `SecretVaultResponse` (404 VAULT_NOT_FOUND); DELETE → 204.
    pub const VAULT: &str = "/api/secret-files/vault";
    /// `?workspace=&repoKey=` GET → `SecretFileCandidatesResponse`. Also `&path=` to scan one hand-typed path.
    pub const CANDIDATES: &str = "/api/secret-files/candidates";
    /// POST `SetupSecretVaultRequest` → `SecretVaultResponse`.
    pub const SETUP: &str = "/api/secret-files/setup";
    /// PUT `UpdateSecretFilesRequest` → `SecretVaultResponse`.
    pub const FILES: &str = "/api/secret-files/files";
    /// POST `SecretFilesCloneRequest` → `SecretVaultResponse`.
    pub const PUSH: &str = "/api/secret-files/push";
    /// POST `SecretFilesCloneRequest` → `SecretVaultResponse`.
    pub const RESET: &str = "/api/secret-files/reset";
    /// `?workspace=&repoKey=&projectPath=&path=` GET → `SecretFileCompareResponse` (clone = left, vault = right).
    pub const COMPARE: &str = "/api/secret-files/compare";
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultsResponse {
    pub vaults: Vec<SecretVaultSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultResponse {
    pub vault: SecretVaultDetail,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileCompareResponse {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    pub compare: SecretFileCompare,
    /// The compared clone copy's `contentToken` (absent when the clone has none).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub content_token: Option<String>,
}

/// Where a managed file's first version comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum SecretFileSource {
    /// Union of every clone's variables; `primary`'s value wins where they differ (env files only).
    Merge {
        /// Always `true`.
        merge: bool,
        primary: String,
    },
    /// Take this clone's copy as the vault's first version.
    Clone { project_path: String },
}

/// One entry of [`SetupSecretVaultRequest::files`] and [`UpdateSecretFilesRequest::add`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFileToManage {
    pub path: String,
    pub source: SecretFileSource,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupSecretVaultRequest {
    pub workspace: String,
    pub repo_key: String,
    /// The files to manage and where each one's first version comes from. Re-running setup adds files.
    pub files: Vec<SecretFileToManage>,
    /// Candidates to turn off.
    pub excluded: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSecretFilesRequest {
    pub workspace: String,
    pub repo_key: String,
    /// Start managing these paths; each one's first version comes from its source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add: Option<Vec<SecretFileToManage>>,
    /// Turn these candidates off (also stops managing them if they were managed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// Un-exclude these candidates (they show as new candidates again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Stop managing these paths: they stop syncing, clones keep their files, and the vault keeps the file's version history (kept
    /// as a retired file; adding the path again starts a new history).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unmanage: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFilesCloneRequest {
    pub workspace: String,
    pub repo_key: String,
    pub project_path: String,
    /// Default: every file of that clone in a state the action applies to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    /// Act only if each named file's copy in this clone still has this `contentToken` (null: the clone must have no copy);
    /// otherwise the answer is 409 CONTENT_CHANGED. The approval card and the UI pass what they showed.
    ///
    /// Push writes nothing on CONTENT_CHANGED. Reset re-checks each file again just before writing it, so an edit landing mid-reset
    /// is never overwritten: the reset stops there, files it already reset stay reset, and the message names both. Either way the
    /// answer carries the clone re-evaluated, so a refetch shows the new tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect: Option<IndexMap<String, Option<String>>>,
}

string_enum! {
    /// Refusal codes (`{ code, message }` bodies). A message never quotes file content.
    pub enum SecretFilesErrorCode {
        /// 409 — the plugin is off
        SecretFilesDisabled = "SECRET_FILES_DISABLED",
        /// 400 — a malformed body/query (bad workspace, repoKey, path list…)
        InvalidRequest = "INVALID_REQUEST",
        /// 400 — see secretFilePathProblem
        InvalidPath = "INVALID_PATH",
        /// 400 — projectPath isn't a non-archived clone of that repo in that workspace
        InvalidClone = "INVALID_CLONE",
        /// 404
        VaultNotFound = "VAULT_NOT_FOUND",
        /// 400 — a path that isn't one of the vault's files
        FileNotManaged = "FILE_NOT_MANAGED",
        /// 409 — the source copy is refused (tracked, symlink, too large…)
        FileRefused = "FILE_REFUSED",
        /// 409 — the chosen source clone has no such file
        SourceMissing = "SOURCE_MISSING",
        /// 400 — merge asked for a file that isn't KEY=VALUE
        NotEnvFormat = "NOT_ENV_FORMAT",
        /// 400 — over SECRET_FILES_MAX_PER_VAULT
        TooManyFiles = "TOO_MANY_FILES",
        /// 409 — no selected file is modified in that clone
        NothingToPush = "NOTHING_TO_PUSH",
        /// 409 — a file's content no longer matches `expect` (or changed mid-reset; see `expect`)
        ContentChanged = "CONTENT_CHANGED",
        /// 503 — the vault store could not be read; changes are refused
        SecretFilesUnavailable = "SECRET_FILES_UNAVAILABLE",
        /// 500
        SecretFilesError = "SECRET_FILES_ERROR",
    }
}

// Events

/// The `/events` channel every vault change and clone-state change goes out on.
pub const SECRET_FILES_CHANNEL: &str = "secret-files";

/// Payload: [`SecretFilesChangedPayload`].
pub const SECRET_FILES_CHANGED: &str = "secretFiles.changed";

/// What [`SECRET_FILES_CHANGED`] carries.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum SecretFilesChangedPayload {
    Changed {
        vault: SecretVaultDetail,
    },
    Deleted {
        workspace: String,
        repo_key: String,
        /// Always `true`.
        deleted: bool,
    },
}

// Shared rules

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
    if rt::re!(r"[\u0000-\u001f\u007f]").test(path) {
        return Some("The path may not contain control characters.");
    }
    if path.contains('\\') {
        return Some("Use / to separate folders.");
    }
    if path.starts_with('/') || rt::re!(r"^[a-z]:", "i").test(path) {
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

/// Folders agent tools keep their own checkouts and state in — Claude Code's `.claude/worktrees/…` (including leftovers whose
/// worktree was removed but whose files weren't), Codex, Cursor, OpenCode, Grok — plus `node_modules`. A secret file inside one is
/// never suggested and can't be added: it belongs to that tool's copy, not to the project.
pub const SECRET_FILE_TOOL_FOLDERS: &[&str] = &[".claude", ".codex", ".cursor", ".opencode", ".grok", "node_modules"];

/// Whether `path` (a valid managed-file path) sits inside one of [`SECRET_FILE_TOOL_FOLDERS`], at any depth.
pub fn is_in_secret_file_tool_folder(path: &str) -> bool {
    let Some((folders, _name)) = path.rsplit_once('/') else { return false };
    folders.split('/').any(|folder| SECRET_FILE_TOOL_FOLDERS.contains(&folder.to_lowercase().as_str()))
}

/// Whether a file NAME (last path segment) is a conventional secret file: `.env` or `.env.*`, not a template.
pub fn is_conventional_secret_file_name(name: &str) -> bool {
    if name != ".env" && !name.starts_with(".env.") {
        return false;
    }
    if name == ".env." {
        return false;
    }
    !SECRET_FILE_TEMPLATE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

#[cfg(test)]
#[path = "secret_files_test.rs"]
mod secret_files_test;
