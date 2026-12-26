//! Port of apps/daemon/src/desktops/reconcile.ts
//!
//! Boot reconciliation (desktop spec §5.6), pure: records × live tmux sessions and windows × the ready/exit files → statuses, plus the
//! sessions to kill. Status is never trusted from disk; the stored app status and pgid are hints.
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::DesktopRecord;

/// App id → exit status in its `.exit` file (`None`: unreadable).
pub type AppExits = IndexMap<String, Option<i64>>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconcileInput {
    pub records: Vec<DesktopRecord>,
    /// Names of the live `orqsvc-desktop-*` sessions.
    pub live_sessions: Vec<String>,
    /// Window names of each live session.
    pub windows_by_session: IndexMap<String, Vec<String>>,
    /// Display number in each desktop's `ready` file (absent: no readable file).
    pub ready_files: IndexMap<String, i64>,
    /// Desktops whose `host.exit` exists.
    pub host_exit_files: IndexSet<String>,
    /// Per desktop, its apps' exit files.
    pub app_exit_files: IndexMap<String, AppExits>,
    /// The index loaded cleanly; when false, unrecorded sessions are never reaped.
    pub index_loaded: bool,
    /// Ids of records this build could not parse (kept in the file): their sessions are never reaped. Optional in TS: empty.
    pub claimed_ids: Vec<String>,
}

rt::string_enum! {
    pub enum ReconciledAppStatus { Running = "running", Exited = "exited" }
}
rt::string_enum! {
    pub enum ReconciledDesktopStatus { Running = "running", Stopped = "stopped" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciledApp {
    pub id: String,
    pub status: ReconciledAppStatus,
    pub exit_code: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciledDesktop {
    pub id: String,
    pub status: ReconciledDesktopStatus,
    pub display: Option<i64>,
    pub apps: Vec<ReconciledApp>,
    /// A live session whose host is gone or never came up: kill what is left of it.
    pub kill_session: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileResult {
    pub desktops: Vec<ReconciledDesktop>,
    /// Live desktop sessions no record claims (empty unless the index loaded).
    pub reap: Vec<String>,
}

/// Every record's state, in the records' order, and the sessions to reap.
pub fn reconcile(input: &ReconcileInput) -> ReconcileResult {
    todo!()
}
