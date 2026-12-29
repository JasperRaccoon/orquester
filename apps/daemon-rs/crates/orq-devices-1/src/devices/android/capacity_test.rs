//! Port of apps/daemon/src/devices/android/capacity.test.ts.
use super::*;

/// capacity: min(setting, running + (MemAvailable − 8 GB) / 3.2 GB); active ≈ threads / 8
#[test]
fn capacity_follows_the_setting_the_memory_and_the_threads() {
    let capacity = |max_local_devices, free_gb: Option<i64>, running, threads| {
        local_capacity(&CapacityInput { max_local_devices, mem_available_bytes: free_gb.map(|gb| gb * 1024 * 1024 * 1024), running, threads, ..Default::default() })
    };
    // The measured host: 61 GB, 16 threads → 8 booted? (55 GB free − 8) / 3.2 = 14, clamped by the setting 6.
    assert_eq!(capacity(6, Some(55), 0, 16), LocalCapacity { total: 6, active: 2 });
    assert_eq!(capacity(32, Some(34), 0, 16), LocalCapacity { total: 8, active: 2 });
    // Running emulators already took their RAM out of MemAvailable: they still count.
    assert_eq!(capacity(32, Some(14), 3, 8).total, 4);
    assert_eq!(capacity(6, Some(6), 0, 4).total, 0);
    assert_eq!(capacity(6, Some(6), 0, 4).active, 1);
    assert_eq!(capacity(5, None, 0, 16).total, 5);
}
