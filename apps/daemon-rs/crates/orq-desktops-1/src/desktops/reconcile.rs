//! Port of apps/daemon/src/desktops/reconcile.ts
//!
//! Boot reconciliation (desktop spec §5.6), pure: records × live tmux sessions and windows × the ready/exit files → statuses, plus the
//! sessions to kill. Status is never trusted from disk; the stored app status and pgid are hints.
use super::host_env::{DESKTOP_HOST_WINDOW, app_window_name, desktop_session_name};
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{DesktopAppRecord, DesktopAppStatus, DesktopRecord};
use std::collections::HashSet;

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
    let live: HashSet<&str> = input.live_sessions.iter().map(String::as_str).collect();
    let mut claimed: HashSet<String> = input.claimed_ids.iter().map(|id| desktop_session_name(id)).collect();
    let mut desktops = Vec::new();
    let no_exits = AppExits::new();

    for record in &input.records {
        let session = desktop_session_name(&record.id);
        let exits = input.app_exit_files.get(&record.id).unwrap_or(&no_exits);
        let display = input.ready_files.get(&record.id).copied();
        let windows: HashSet<&str> = input.windows_by_session.get(&session).into_iter().flatten().map(String::as_str).collect();
        let host_alive =
            live.contains(session.as_str()) && display.is_some() && !input.host_exit_files.contains(&record.id) && windows.contains(DESKTOP_HOST_WINDOW);

        desktops.push(if host_alive {
            let app_state = |app: &DesktopAppRecord| {
                let runs = !exits.contains_key(&app.id) && app.status != DesktopAppStatus::Exited && windows.contains(app_window_name(&app.id).as_str());
                if runs { ReconciledApp { id: app.id.clone(), status: ReconciledAppStatus::Running, exit_code: None } } else { exited_app(app, exits) }
            };
            ReconciledDesktop {
                id: record.id.clone(),
                status: ReconciledDesktopStatus::Running,
                display,
                apps: record.apps.iter().map(app_state).collect(),
                kill_session: false,
            }
        } else {
            ReconciledDesktop {
                id: record.id.clone(),
                status: ReconciledDesktopStatus::Stopped,
                display: None,
                apps: record.apps.iter().map(|app| exited_app(app, exits)).collect(),
                kill_session: live.contains(session.as_str()),
            }
        });
        claimed.insert(session);
    }

    let reap = if input.index_loaded { input.live_sessions.iter().filter(|name| !claimed.contains(*name)).cloned().collect() } else { Vec::new() };
    ReconcileResult { desktops, reap }
}

/// An app that is not running: its exit file's code, else what was recorded when it exited, else `None`.
fn exited_app(app: &DesktopAppRecord, exits: &AppExits) -> ReconciledApp {
    let exit_code = match exits.get(&app.id) {
        Some(code) => *code,
        None if app.status == DesktopAppStatus::Exited => app.exit_code,
        None => None,
    };
    ReconciledApp { id: app.id.clone(), status: ReconciledAppStatus::Exited, exit_code }
}

#[cfg(test)]
#[path = "reconcile_test.rs"]
mod reconcile_test;
