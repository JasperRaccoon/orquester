//! Port of apps/daemon/src/devices/hosts/box/host-status.ts: what a device host says of its box, the same for iOS and Android: its
//! status, its facts and whether its time limit is near.
use orq_api_5::api_pkg::{DeviceHostBoxInfo, DeviceHostKind, DeviceHostStatus};
use orq_config_3::config_pkg::StoredBox;
use orq_devices_1::devices::host::DeviceHostState;
use rt::time::now_ms;

/// A host whose box's time limit ends within this takes no new lease.
const DEADLINE_MARGIN_MS: i64 = 20 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Pending,
    Preparing,
    Ready,
    NeedsSetup,
    Failed,
    Stopped,
}

fn state(status: DeviceHostStatus, detail: impl Into<String>) -> DeviceHostState {
    DeviceHostState { status, detail: Some(detail.into()) }
}

/// What the box itself answers before the host's phase counts: torn down, not paired, being set up, not connected; `None` when it is
/// there.
pub fn box_state(record: Option<&StoredBox>, connected: bool, kind: DeviceHostKind, phase: Phase) -> Option<DeviceHostState> {
    let Some(record) = record.filter(|record| !matches!(record.state.as_str(), "destroyed" | "destroying" | "destroy-failed")) else {
        return Some(state(DeviceHostStatus::Stopping, "The host is being torn down."));
    };
    if record.state == "pairing" {
        return Some(state(DeviceHostStatus::NeedsSetup, "Pair this machine first (Settings → Ephemeral AI VMs)."));
    }
    if record.state == "provisioning" && phase != Phase::Preparing {
        return Some(state(DeviceHostStatus::Starting, provisioning_detail(record)));
    }
    let offline =
        if kind == DeviceHostKind::Byo { "Your machine is offline (its orq-agent is not connected)." } else { "Reconnecting to the host…" };
    (!connected).then(|| state(DeviceHostStatus::Unreachable, offline))
}

/// The state while the box is there and connected; `ready` is what a ready host adds.
pub fn phase_state(phase: Phase, detail: Option<String>, place: &str, ready: Option<String>) -> DeviceHostState {
    match phase {
        Phase::Pending => state(DeviceHostStatus::Starting, format!("Connecting to the {place}…")),
        Phase::Preparing => state(DeviceHostStatus::Starting, detail.unwrap_or_else(|| format!("Preparing the {place}…"))),
        Phase::Ready => DeviceHostState { status: DeviceHostStatus::Ready, detail: ready },
        Phase::Stopped => state(DeviceHostStatus::NeedsSetup, "Idle: its device helpers start again when a device is opened."),
        Phase::NeedsSetup => DeviceHostState { status: DeviceHostStatus::NeedsSetup, detail },
        Phase::Failed => DeviceHostState { status: DeviceHostStatus::Failed, detail },
    }
}

pub fn box_info(record: Option<&StoredBox>) -> Option<DeviceHostBoxInfo> {
    let record = record?;
    Some(DeviceHostBoxInfo {
        box_id: record.id.clone(),
        provider: record.provider.clone(),
        hourly_usd: if record.provider == "byo" { Some(0.0) } else { record.hourly_usd.flatten() },
        started_at: record.ready_at.clone().flatten().unwrap_or_else(|| record.created_at.clone()),
        deadline_at: record.deadline_at.clone().flatten(),
    })
}

pub fn near_deadline(record: Option<&StoredBox>) -> bool {
    let deadline = record.and_then(|record| record.deadline_at.as_ref()?.as_deref()).and_then(rt::date::parse_ms);
    deadline.is_some_and(|at| at - now_ms() < DEADLINE_MARGIN_MS)
}

/// What a box being set up is doing now (its running setup step).
fn provisioning_detail(record: &StoredBox) -> String {
    let running = record.setup.iter().flatten().find(|step| step.state == "running");
    match running.map(|step| step.id.as_str()) {
        Some("create") => {
            let kind = if record.kind == "macos" { "Mac" } else { "Linux" };
            format!("Renting a {kind} host ({})…", record.size_label.as_ref().unwrap_or(&record.size))
        }
        Some("connect") => "Waiting for the host to start…".to_owned(),
        Some("devices") => {
            let message = running.and_then(|step| step.message.as_ref()?.as_deref()).filter(|message| !message.is_empty());
            message.map_or_else(|| "Preparing the host…".to_owned(), |message| format!("Preparing: {message}"))
        }
        _ => "Setting up the host…".to_owned(),
    }
}
