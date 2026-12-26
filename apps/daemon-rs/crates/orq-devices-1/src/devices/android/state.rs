//! Port of apps/daemon/src/devices/android/state.ts: the local Android host's process record (`devicesHubStatePath`,
//! `hub.json`), the hub's pid and port, and every emulator it launched (pid, process group, ports, profile, lease). A restarted
//! daemon reattaches to what is still running (pid alive, environment names this appdir) and reaps the rest (emulators no live
//! lease holds). Tolerant: unreadable entries are dropped, unknown keys kept on rewrite. Holds no secrets (the hub token stays in
//! the hub's own state file).
use indexmap::IndexSet;
use rt::json::{Map, Value};
use serde::Serialize;

pub const HOST_STATE_VERSION: i64 = 1;

/// Read from a file only by [`parse_host_state`], which is tolerant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubRecord {
    pub pid: i64,
    pub port: i64,
    pub started_at: String,
}

/// Read from a file only by [`parse_host_state`], which is tolerant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmulatorRecord {
    pub serial: String,
    /// The QEMU process.
    pub pid: i64,
    /// The launcher's process group.
    pub pgid: Option<i64>,
    /// The QEMU process's start time (`/proc/<pid>/stat` field 22): a reused pid never matches it. Absent in older records.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_ticks: Option<i64>,
    pub console_port: i64,
    pub grpc_port: i64,
    pub profile: String,
    pub avd: String,
    /// The lease it was booted for; `None` while none holds it.
    pub lease_id: Option<String>,
    /// A golden-snapshot boot (never leased; reaped after a restart).
    pub golden: bool,
    pub started_at: String,
    pub log_path: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostStateFile {
    pub version: i64,
    pub hub: Option<HubRecord>,
    pub emulators: Vec<EmulatorRecord>,
    /// Keys this build does not know, kept on rewrite.
    pub extra: Map<String, Value>,
}

/// No hub, no emulators.
pub fn empty_host_state() -> HostStateFile {
    HostStateFile { version: HOST_STATE_VERSION, hub: None, emulators: Vec::new(), extra: Map::new() }
}

/// A record's text; empty when it is not one.
pub fn parse_host_state(text: &str) -> HostStateFile {
    todo!()
}

/// The file's text.
pub fn serialize_host_state(state: &HostStateFile) -> String {
    todo!()
}

/// The record in `file`; empty when it cannot be read.
pub async fn read_host_state(file: &str) -> HostStateFile {
    todo!()
}

/// Atomic rewrite (temp file + rename), 0600.
pub async fn write_host_state(file: &str, state: &HostStateFile) -> rt::Result<()> {
    todo!()
}

rt::string_enum! {
    /// [`ReattachPlan::hub`].
    pub enum ReattachHub {
        Reattach = "reattach",
        Forget = "forget",
        None = "none",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReattachPlan {
    /// Still running under a live lease: supervise again.
    pub keep: Vec<EmulatorRecord>,
    /// Running, but no live lease holds it (or a golden boot a crash interrupted): stop it.
    pub reap: Vec<EmulatorRecord>,
    /// Gone (or its pid now belongs to someone else): forget.
    pub forget: Vec<EmulatorRecord>,
    pub hub: ReattachHub,
}

/// What a restarted daemon does with the recorded processes. `ours` holds the pids that are alive and still the process this
/// appdir started (its environment names the appdir); `live_leases` are the leases the service still holds on this host.
pub fn plan_reattach(state: &HostStateFile, ours: &IndexSet<i64>, live_leases: &IndexSet<String>) -> ReattachPlan {
    todo!()
}
