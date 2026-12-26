//! Port of packages/api/src/storage.ts
//!
//! Host storage: a WizTree-style map of what fills each local filesystem, scanned by the pinned `gdu` binary in the
//! background (nightly, or on demand) and acted on (delete / rename / download) behind a server-side guard that is separate
//! from the /api/fs sandbox. See docs/superpowers/specs/2026-11-13-host-storage-treemap-design.md.
//!
//! Linux-only like the other /api/system routes: off Linux the status answers `supported: false` and every other route 501s.
use rt::string_enum;
use serde::{Deserialize, Serialize};

/// TS `storageRoutes`.
pub mod storage_routes {
    /// GET → StorageStatusResponse.
    pub const STATUS: &str = "/api/system/storage";
    /// POST StorageScanRequest → StorageStatusResponse (start); DELETE → StorageStatusResponse (cancel).
    pub const SCAN: &str = "/api/system/storage/scan";
    /// GET ?volume=&path=&depth= → StorageTreeResponse.
    pub const TREE: &str = "/api/system/storage/tree";
    /// POST StorageDeleteRequest → StorageDeleteResponse.
    pub const DELETE: &str = "/api/system/storage/delete";
    /// POST StorageRenameRequest → StorageRenameResponse.
    pub const RENAME: &str = "/api/system/storage/rename";
    /// GET ?p=<base64url path> (or plain ?path=) — streams a file, or a folder zipped on the fly, like /api/fs/download (and, like
    /// it, also accepts the auth token as ?token= so a native `<a download>` works).
    pub const DOWNLOAD: &str = "/api/system/storage/download";
}

/// `/events` channel the storage service publishes on.
pub const STORAGE_EVENTS_CHANNEL: &str = "storage";

/// Event type on [`STORAGE_EVENTS_CHANNEL`]; payload is a full [`StorageStatusResponse`]. Published when a scan starts, finishes,
/// fails or is cancelled, and after a delete/rename changes a saved scan.
pub const STORAGE_CHANGED_EVENT: &str = "storage.changed";

string_enum! {
    /// Error codes in `{ code, message }` error bodies from the storage routes.
    pub enum StorageErrorCode {
        /// 501: not Linux (or, downloading a folder, no zip tool on the server)
        StorageUnsupported = "STORAGE_UNSUPPORTED",
        /// 501: gdu is not installed
        StorageScannerMissing = "STORAGE_SCANNER_MISSING",
        /// 404
        StorageUnknownVolume = "STORAGE_UNKNOWN_VOLUME",
        /// 409: one scan at a time, host-wide
        StorageScanRunning = "STORAGE_SCAN_RUNNING",
        /// 404: the volume has never been scanned (or its saved scan is unreadable)
        StorageNoScan = "STORAGE_NO_SCAN",
        /// 404: path is not in the saved scan, or no longer exists on disk
        StoragePathNotFound = "STORAGE_PATH_NOT_FOUND",
        /// 403: the guard refuses this path; `message` is the reason to show
        StorageForbidden = "STORAGE_FORBIDDEN",
        /// 400: delete outside the workspaces root without the right typed name
        StorageConfirmMismatch = "STORAGE_CONFIRM_MISMATCH",
        /// 409: rename onto a name that is already taken (like /api/fs/rename's FS_EXISTS)
        StorageExists = "STORAGE_EXISTS",
        /// 400
        InvalidRequest = "INVALID_REQUEST",
        /// 400: the OS refused (EACCES, EBUSY, ENOTEMPTY…); `message` is the OS's reason
        StorageError = "STORAGE_ERROR",
    }
}

/// A local filesystem that can be scanned. Bind mounts of one device collapse into the mount closest to `/` (so `/etc`, `/usr`,
/// `/var` under systemd's ProtectSystem are one `/` volume). The volume's id IS its mount point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageVolume {
    /// Mount point, e.g. "/" or "/data". Used as `volume` in every request.
    pub id: String,
    pub mount_point: String,
    /// Mount source, e.g. "/dev/md2".
    pub device: String,
    pub fs_type: String,
    /// statfs now; null when it could not be measured.
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub total_bytes: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub used_bytes: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub free_bytes: Option<i64>,
    /// The latest saved scan, or null when there is none.
    pub last_scan: Option<StorageScanSummary>,
}

string_enum! {
    pub enum StorageScanTrigger {
        Manual = "manual",
        Schedule = "schedule",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageScanSummary {
    /// ISO timestamps.
    pub started_at: String,
    pub finished_at: String,
    #[serde(with = "rt::serde_ext::int")]
    pub duration_ms: i64,
    pub trigger: StorageScanTrigger,
    /// gdu's version string, e.g. "v5.39.0".
    pub scanner_version: String,
    /// Disk usage (allocated blocks) of everything readable; hard links counted once.
    #[serde(with = "rt::serde_ext::int")]
    pub scanned_bytes: i64,
    /// Apparent (logical) size of the same.
    #[serde(with = "rt::serde_ext::int")]
    pub apparent_bytes: i64,
    /// Files + directories seen.
    #[serde(with = "rt::serde_ext::int")]
    pub items: i64,
    /// Directories gdu could not read (their contents are missing from the totals).
    #[serde(with = "rt::serde_ext::int")]
    pub unreadable_dirs: i64,
    /// The volume's used bytes (statfs) when the scan finished; null when unknown.
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub used_bytes_at_scan: Option<i64>,
    /// max(0, usedBytesAtScan − scannedBytes): space the service user cannot see.
    #[serde(with = "rt::serde_ext::int")]
    pub unaccounted_bytes: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StorageScanState {
    Idle,
    Scanning {
        volume: String,
        trigger: StorageScanTrigger,
        started_at: String,
        /// The previous scan of this volume's duration, for an elapsed-vs-expected progress bar (gdu reports no live progress
        /// while exporting); null when there is no previous scan.
        #[serde(default, with = "rt::serde_ext::int_opt")]
        expected_duration_ms: Option<i64>,
        /// Volumes still queued behind this one in the same (scheduled) run.
        queued: Vec<String>,
    },
}

/// [`StorageStatusResponse::scanner`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageScannerStatus {
    pub installed: bool,
    /// e.g. "v5.39.0"; null when not installed or unreadable.
    pub version: Option<String>,
    /// Resolved binary path; null when not installed.
    pub path: Option<String>,
}

/// [`StorageStatusResponse::last_error`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageScanFailure {
    pub volume: String,
    pub message: String,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatusResponse {
    /// False off Linux; everything below is then empty.
    pub supported: bool,
    pub scanner: StorageScannerStatus,
    pub volumes: Vec<StorageVolume>,
    pub scan: StorageScanState,
    /// The most recent failed scan (cleared by the next successful scan of that volume).
    pub last_error: Option<StorageScanFailure>,
    /// When the next scheduled scan runs (ISO), or null when none is scheduled.
    pub next_scheduled_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageScanRequest {
    pub volume: String,
}

string_enum! {
    /// - `dir` / `file`: a real entry (`file` also covers symlinks, sockets and other non-directories).
    /// - `smaller`: synthetic — the entries of one directory too small to keep in the saved scan, folded together (`items` counts
    ///   everything inside them, like a folder's). Path = the parent's.
    /// - `other`: synthetic — children folded together by the tree query because they are too small to draw at this zoom (`items`
    ///   counts everything inside them; the name counts the folded entries). Path = the parent's.
    /// - `unaccounted`: synthetic, only a child of the volume root — used space the scan could not see (unreadable dirs, other
    ///   users' files, systemd's hidden /home and /root). Path = the volume root.
    pub enum StorageNodeKind {
        Dir = "dir",
        File = "file",
        Smaller = "smaller",
        Other = "other",
        Unaccounted = "unaccounted",
    }
}

/// Per action: null = allowed, otherwise the reason it is refused (shown to the user).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageNodeActions {
    pub delete: Option<String>,
    pub rename: Option<String>,
    pub download: Option<String>,
    /// Delete needs the entry's name typed back (outside the workspaces root).
    pub confirm_delete: bool,
}

/// The project a [`StorageNode`] is inside.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageNodeProject {
    pub workspace: String,
    pub project: String,
    pub project_path: String,
}

/// One entry of the tree. (The fields are in the order the daemon writes them.)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageNode {
    /// Basename; for the volume root, the mount point. Synthetic nodes get a display label.
    pub name: String,
    /// Absolute path (synthetic nodes: see [`StorageNodeKind`]).
    pub path: String,
    pub kind: StorageNodeKind,
    /// Disk usage in bytes (what deleting frees, modulo hard links elsewhere).
    #[serde(with = "rt::serde_ext::int")]
    pub size_bytes: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub apparent_bytes: i64,
    /// Entries under a dir (recursive), or folded entries for `smaller`/`other`.
    #[serde(with = "rt::serde_ext::int")]
    pub items: i64,
    /// True when the dir has children in the saved scan (whether or not they were returned).
    pub has_children: bool,
    /// Only on `dir` and `file` nodes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actions: Option<StorageNodeActions>,
    /// A dir gdu could not (fully) read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<bool>,
    /// Set when the path is inside a project (`<workspacesRoot>/<workspace>/<project>/…`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<StorageNodeProject>,
    /// Present on a `dir` within the requested depth (sorted by sizeBytes desc); absent beyond it — fetch the subtree with `path`
    /// to see more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<StorageNode>>,
}

/// One breadcrumb of [`StorageTreeResponse::ancestors`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageAncestor {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageTreeResponse {
    pub volume: String,
    pub scan: StorageScanSummary,
    /// The requested subtree; `root.path` = the requested path (default: the volume root).
    pub root: StorageNode,
    /// Breadcrumb from the volume root down to (excluding) `root`.
    pub ancestors: Vec<StorageAncestor>,
}

/// Defaults/limits for `depth` on the tree route.
pub const STORAGE_TREE_DEFAULT_DEPTH: i64 = 3;

pub const STORAGE_TREE_MAX_DEPTH: i64 = 6;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageDeleteRequest {
    pub path: String,
    /// The entry's basename, required when the node's `actions.confirmDelete` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageDeleteResponse {
    pub ok: bool,
    /// The size the saved scan had for it (0 when it wasn't in the scan).
    #[serde(with = "rt::serde_ext::int")]
    pub freed_bytes: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageRenameRequest {
    pub path: String,
    /// A single path segment (no "/", not "." or "..").
    pub new_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageRenameResponse {
    pub ok: bool,
    /// The new absolute path.
    pub path: String,
}
