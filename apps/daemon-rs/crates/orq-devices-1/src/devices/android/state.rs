//! Port of apps/daemon/src/devices/android/state.ts: the local Android host's process record (`devicesHubStatePath`,
//! `hub.json`), the hub's pid and port, and every emulator it launched (pid, process group, ports, profile, lease). A restarted
//! daemon reattaches to what is still running (pid alive, environment names this appdir) and reaps the rest (emulators no live
//! lease holds). Tolerant: unreadable entries are dropped, unknown keys kept on rewrite. Holds no secrets (the hub token stays in
//! the hub's own state file).
use indexmap::IndexSet;
use rt::fs::{self, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::num;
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
    /// Its stop was asked for and failed: tried again until it succeeds. No lease holds it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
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

fn pos_int(value: &Value, key: &str) -> Option<i64> {
    json::get_num(value, &[key]).filter(|n| num::is_integer(*n) && *n > 0.0).map(|n| n as i64)
}

fn text(value: &Value, key: &str) -> Option<String> {
    json::get_str(value, &[key]).filter(|text| !text.is_empty()).map(String::from)
}

fn read_hub(value: &Value) -> Option<HubRecord> {
    Some(HubRecord { pid: pos_int(value, "pid")?, port: pos_int(value, "port")?, started_at: text(value, "startedAt").unwrap_or_default() })
}

fn read_emulator(value: &Value) -> Option<EmulatorRecord> {
    Some(EmulatorRecord {
        serial: text(value, "serial")?,
        pid: pos_int(value, "pid")?,
        pgid: pos_int(value, "pgid"),
        start_ticks: pos_int(value, "startTicks"),
        console_port: pos_int(value, "consolePort")?,
        grpc_port: pos_int(value, "grpcPort")?,
        profile: text(value, "profile")?,
        avd: text(value, "avd")?,
        lease_id: text(value, "leaseId"),
        golden: json::get_bool(value, &["golden"]) == Some(true),
        stopping: json::get_bool(value, &["stopping"]) == Some(true),
        started_at: text(value, "startedAt").unwrap_or_default(),
        log_path: text(value, "logPath").unwrap_or_default(),
    })
}

/// No hub, no emulators.
pub fn empty_host_state() -> HostStateFile {
    HostStateFile { version: HOST_STATE_VERSION, hub: None, emulators: Vec::new(), extra: Map::new() }
}

/// A record's text; empty when it is not one.
pub fn parse_host_state(text: &str) -> HostStateFile {
    let Ok(Value::Object(mut extra)) = json::parse(text) else { return empty_host_state() };
    json::delete(&mut extra, "version");
    let hub = json::delete(&mut extra, "hub");
    let emulators = json::delete(&mut extra, "emulators");
    HostStateFile {
        version: HOST_STATE_VERSION,
        hub: hub.as_ref().and_then(read_hub),
        emulators: emulators.as_ref().and_then(Value::as_array).into_iter().flatten().filter_map(read_emulator).collect(),
        extra,
    }
}

/// The file's text.
pub fn serialize_host_state(state: &HostStateFile) -> String {
    let mut file = state.extra.clone();
    file.insert("version".into(), HOST_STATE_VERSION.into());
    file.insert("hub".into(), json::to_value(&state.hub));
    file.insert("emulators".into(), json::to_value(&state.emulators));
    format!("{}\n", json::stringify_pretty(&file, 2))
}

/// The record in `file`; empty when there is no file. Any other failed read is an error: what runs is recorded there, and not known.
pub async fn read_host_state(file: &str) -> rt::Result<HostStateFile> {
    match fs::read_file_to_string(file).await {
        Ok(text) => Ok(parse_host_state(&text)),
        Err(error) if error.code() == Some("ENOENT") => Ok(empty_host_state()),
        Err(error) => Err(error),
    }
}

/// Atomic rewrite (temp file + rename), 0600.
pub async fn write_host_state(file: &str, state: &HostStateFile) -> rt::Result<()> {
    let temp = format!("{file}.{}.{}.tmp", rt::process::pid(), &rt::crypto::random_uuid()[..8]);
    fs::write_file_with(&temp, serialize_host_state(state), WriteFileOptions::new().mode(0o600)).await?;
    fs::rename(&temp, file).await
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
    /// Running, but no live lease holds it (or a golden boot a crash interrupted, or a stop that failed): stop it.
    pub reap: Vec<EmulatorRecord>,
    /// Gone (or its pid now belongs to someone else): forget.
    pub forget: Vec<EmulatorRecord>,
    pub hub: ReattachHub,
}

/// What a restarted daemon does with the recorded processes. `ours` holds the pids that are alive and still the process this
/// appdir started (its environment names the appdir); `live_leases` are the leases the service still holds on this host.
pub fn plan_reattach(state: &HostStateFile, ours: &IndexSet<i64>, live_leases: &IndexSet<String>) -> ReattachPlan {
    let hub = match &state.hub {
        Some(hub) if ours.contains(&hub.pid) => ReattachHub::Reattach,
        Some(_) => ReattachHub::Forget,
        None => ReattachHub::None,
    };
    let mut plan = ReattachPlan { keep: Vec::new(), reap: Vec::new(), forget: Vec::new(), hub };
    for emulator in &state.emulators {
        let list = if !ours.contains(&emulator.pid) {
            &mut plan.forget
        } else if !emulator.golden && !emulator.stopping && emulator.lease_id.as_ref().is_some_and(|lease| live_leases.contains(lease)) {
            &mut plan.keep
        } else {
            &mut plan.reap
        };
        list.push(emulator.clone());
    }
    plan
}

#[cfg(test)]
#[path = "state_test.rs"]
mod state_test;
