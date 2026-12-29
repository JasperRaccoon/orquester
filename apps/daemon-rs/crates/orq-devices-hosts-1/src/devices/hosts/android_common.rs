//! Port of apps/daemon/src/devices/hosts/android-common.ts: what every Android device host shares, `local_android.rs` (this machine) and
//! `box/android_host_base.rs` (another one).
use orq_api_5::api_pkg::{DevicePlatform, DeviceProfile, DeviceSummary, device_key, device_profile};
use orq_devices_1::devices::android::avd_config::avd_name;
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::golden::GoldenBootRecord;
use orq_devices_1::devices::android::state::EmulatorRecord;
use orq_devices_1::devices::errors::unavailable;
use orq_devices_1::devices::host::{DeviceHostProgress, ProgressFn};
use rt::path::posix;
use rt::{Error, str16};
use std::rc::Rc;

/// An uploaded file keeps its base name, made safe.
pub fn safe_file_name(name: &str) -> String {
    let base = rt::re!(r"[^A-Za-z0-9._-]", "g").replace(&posix::basename(name), "_");
    let base = str16::slice(base.trim_start_matches('.'), 0, 120).into_owned();
    if base.is_empty() { "upload".to_owned() } else { base }
}

/// The helper APKs of the agent-device package at `pkg`, pre-installed into golden snapshots (its first snapshot then skips the install).
pub async fn helper_apks(x: &dyn DeviceExecutor, pkg: &str) -> Vec<String> {
    let mut apks = Vec::new();
    for helper in ["snapshot-helper", "ime-helper"] {
        let dir = posix::join(&[pkg, "android", helper, "dist"]);
        let files = x.list(&dir).await.unwrap_or_default();
        apks.extend(files.iter().filter(|file| file.ends_with(".apk")).map(|file| posix::join(&[&dir, file])));
    }
    apks
}

/// A golden boot as the state file records it: no lease holds it.
pub fn golden_record(record: GoldenBootRecord, profile_id: &str) -> EmulatorRecord {
    EmulatorRecord {
        serial: record.serial,
        pid: record.pid,
        pgid: Some(record.pgid),
        start_ticks: record.start_ticks,
        console_port: record.console_port,
        grpc_port: record.grpc_port,
        profile: profile_id.to_owned(),
        avd: avd_name(profile_id),
        lease_id: None,
        golden: true,
        stopping: false,
        started_at: rt::date::now_iso(),
        log_path: record.log_path,
    }
}

/// A boot's progress while its golden snapshot is made: all of it is the `prepare-device` step.
pub fn preparing_device(on_progress: &Option<ProgressFn>) -> ProgressFn {
    let on_progress = on_progress.clone();
    Rc::new(move |progress| {
        if let Some(on_progress) = &on_progress {
            on_progress(DeviceHostProgress { step: "prepare-device".to_owned(), ..progress });
        }
    })
}

/// What the agent reads; the details (paths, emulator output) go to the daemon log.
pub fn not_prepared(profile: &DeviceProfile) -> Error {
    let message = format!(
        "Preparing {} for first use failed. Try again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).",
        profile.label
    );
    unavailable(message)
}

pub fn not_started(profile: &DeviceProfile) -> Error {
    let message = format!(
        "{} did not start. Try opening it again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).",
        profile.label
    );
    unavailable(message)
}

/// A profile's AVD in the device list.
pub fn shutdown_device(host_id: &str, profile: &DeviceProfile) -> DeviceSummary {
    let name = avd_name(&profile.id);
    DeviceSummary {
        key: device_key(host_id, &name),
        host_id: host_id.to_owned(),
        id: name,
        platform: DevicePlatform::Android,
        name: profile.label.clone(),
        os_version: profile.os.clone(),
        profile: Some(profile.id.clone()),
        booted: false,
        lease_id: None,
    }
}

/// A running emulator in the device list.
pub fn running_device(host_id: &str, record: &EmulatorRecord) -> DeviceSummary {
    let profile = device_profile(&record.profile);
    DeviceSummary {
        key: device_key(host_id, &record.serial),
        host_id: host_id.to_owned(),
        id: record.serial.clone(),
        platform: DevicePlatform::Android,
        name: profile.map_or(&record.avd, |profile| &profile.label).clone(),
        os_version: profile.map_or("Android", |profile| &profile.os).to_owned(),
        profile: Some(record.profile.clone()),
        booted: true,
        lease_id: record.lease_id.clone(),
    }
}
