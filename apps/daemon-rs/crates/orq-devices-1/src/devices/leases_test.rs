//! Port of apps/daemon/src/devices/leases.test.ts
use super::*;

const T0: &str = "2026-10-27T10:00:00.000Z";

fn lease(id: &str, change: impl FnOnce(&mut StoredDeviceLease)) -> StoredDeviceLease {
    let mut lease = new_lease(NewLease {
        id: id.into(),
        thread_id: "t1".into(),
        host_id: "local".into(),
        platform: DevicePlatform::Android,
        profile: "pixel-9".into(),
        name: "Pixel 9".into(),
        os_version: "Android 15".into(),
        opened_by: DeviceController::Agent,
        now: T0.into(),
    });
    lease.state = "ready".into();
    lease.device_id = Some(format!("emulator-{id}"));
    change(&mut lease);
    lease
}
fn plain(id: &str) -> StoredDeviceLease {
    lease(id, |_| {})
}
fn in_state(id: &str, state: &str) -> StoredDeviceLease {
    lease(id, |lease| lease.state = state.into())
}
fn of_thread(id: &str, thread: &str) -> StoredDeviceLease {
    lease(id, |lease| lease.thread_id = thread.into())
}

/// "acquire: one device ↔ one live lease; a chat holds at most the limit"
#[test]
fn acquire_one_device_one_live_lease_and_a_limit_per_chat() {
    let leases = [plain("1"), plain("2"), of_thread("3", "t2")];
    let t1 = AcquireRequest { thread_id: "t1", ..Default::default() };
    let on = |device_id| AcquireRequest { host_id: Some("local"), device_id: Some(device_id), ..t1 };
    let limit = |max_per_thread| LeaseLimits { max_per_thread };
    assert_eq!(check_acquire(&leases, t1, limit(3)), None);
    let refusal = check_acquire(&leases, t1, limit(2)).unwrap();
    assert_eq!(refusal.code.as_str(), "DEVICE_LEASE_LIMIT");
    assert!(refusal.message.contains("close_device"), "{}", refusal.message);
    assert_eq!(check_acquire(&leases, on("emulator-3"), limit(3)).unwrap().code.as_str(), "DEVICE_BUSY");
    // Already this chat's: fine whatever the limit.
    assert_eq!(check_acquire(&leases, on("emulator-1"), limit(1)), None);
    // Lost and released leases hold nothing.
    assert_eq!(check_acquire(&[in_state("1", "lost"), in_state("2", "released")], t1, limit(1)), None);
    // A newer build's state holds its device (fail closed).
    assert!(is_live_lease(&in_state("x", "parked-v9")));
}

/// "a tool's device handle: key or lease id among the chat's own; none = its only one"
#[test]
fn a_tools_device_handle_is_a_key_or_lease_id_of_the_chats_own() {
    let leases = [plain("1"), of_thread("2", "t2"), in_state("3", "lost")];
    assert_eq!(resolve_lease_handle(&leases, "t1", Some("local/emulator-1")).unwrap().id, "1");
    assert_eq!(resolve_lease_handle(&leases, "t1", Some("1")).unwrap().id, "1");
    assert_eq!(resolve_lease_handle(&leases, "t1", None).unwrap().id, "1");
    assert_eq!(resolve_lease_handle(&leases, "t1", Some("3")).unwrap().state, "lost");
    // Another chat's device is never confirmed.
    assert_eq!(resolve_lease_handle(&leases, "t1", Some("local/emulator-2")).unwrap_err().code.as_str(), "DEVICE_NOT_LEASED");
    assert_eq!(resolve_lease_handle(&[], "t1", None).unwrap_err().code.as_str(), "DEVICE_NOT_LEASED");
    assert_eq!(resolve_lease_handle(&[plain("1"), plain("4")], "t1", None).unwrap_err().code.as_str(), "INVALID_ARGUMENT");
}

/// "idle: live and lost leases past the idle time; host changes mark leases lost, suspended or back"
#[test]
fn idle_leases_and_host_changes() {
    let now = rt::date::parse_ms("2026-10-27T11:30:00.000Z").unwrap();
    let leases = [
        plain("old"),
        in_state("lost", "lost"),
        lease("recent", |lease| lease.last_used_at = "2026-10-27T11:00:00.000Z".into()),
        lease("other-host", |lease| lease.host_id = "box:b1".into()),
    ];
    assert_eq!(idle_leases(&leases, now, 60).iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["old", "lost", "other-host"]);
    let lost = host_leases_changed(&leases, "box:b1", HostLeaseChange::Lost, Some("gone"));
    assert_eq!(lost.iter().map(|entry| (entry.id.as_str(), entry.state.as_str(), error_of(entry))).collect::<Vec<_>>(), [("other-host", "lost", Some("gone"))]);
    let suspended = host_leases_changed(&leases, "local", HostLeaseChange::Suspended, None);
    assert_eq!(suspended.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["old", "recent"]);
    let back = host_leases_changed(&suspended, "local", HostLeaseChange::Ready, None);
    assert_eq!(back.iter().map(|entry| entry.state.as_str()).collect::<Vec<_>>(), ["ready", "ready"]);
}
