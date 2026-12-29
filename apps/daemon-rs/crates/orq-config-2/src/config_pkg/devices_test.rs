//! Port of packages/config/src/devices.test.ts, but its first test ("device paths live under the daemon appdir"): the path
//! helpers are the barrel's, in `orq-config-3`.
use super::*;

/// `assert.deepEqual(a, b)` on what both serialise to.
#[track_caller]
pub(crate) fn same<T: Serialize + ?Sized>(actual: &T, expected: Value) {
    let actual = json::to_value(actual);
    assert!(json::deep_equal(&actual, &expected), "{actual}\nis not\n{expected}");
}
fn read(value: Value) -> DevicesSettings {
    read_devices_settings(&value)
}
fn patch(value: Value) -> DevicesSettingsPatch {
    json::from_value(value).unwrap()
}
fn defaults() -> DevicesSettings {
    create_default_devices_settings_file().settings
}

/// settings: old files require rental approval and fresh defaults do not share mutable profiles
#[test]
fn settings_old_files_require_rental_approval() {
    let settings = parse_devices_settings_file(&json!({})).unwrap().settings;
    assert!(!settings.android.enabled);
    assert!(!settings.ios.enabled);
    assert!(!settings.pool.rent_without_asking);
    assert_eq!(settings.pool.placement, DevicePlacementMode::PreferLocal);
    let mut first = create_default_devices_settings_file();
    first.settings.android.profiles.push("x".into());
    assert!(!defaults().android.profiles.contains(&"x".to_string()));
}

/// settings: each bad field falls back alone, numbers are clamped, unknown keys survive a round trip
#[test]
fn settings_each_bad_field_falls_back_alone() {
    let raw = json!({
        "version": 1,
        "future": { "keep": true },
        "settings": {
            "android": { "enabled": true, "maxLocalDevices": 999, "profiles": ["pixel-9", "pixel-9", "galaxy-s26"], "skin": "x" },
            "ios": { "enabled": "yes", "size": 4, "monthlyCapUsd": -3 },
            "agents": "nonsense",
            "leaseIdleMinutes": "60",
            "pool": { "placement": "everywhere", "minWarmHosts": { "android": 2.6 }, "maxHosts": 10 },
            "fleetView": { "thumbnails": true }
        }
    });
    let file = parse_devices_settings_file(&raw).unwrap();
    let s = &file.settings;
    assert!(s.android.enabled);
    assert_eq!(s.android.max_local_devices, 32);
    assert_eq!(s.android.profiles, ["pixel-9", "galaxy-s26"]);
    assert!(!s.ios.enabled);
    assert_eq!(s.ios.size, "blacksmith-6vcpu-macos-26");
    assert_eq!(s.ios.monthly_cap_usd, 0.0);
    same(&s.agents, json!({ "enabled": true, "followAgentDevices": true }));
    assert_eq!(s.lease_idle_minutes, 60);
    assert_eq!(s.pool.placement, DevicePlacementMode::PreferLocal);
    same(&s.pool.min_warm_hosts, json!({ "android": 3, "ios": 0 }));
    assert_eq!(s.pool.max_hosts, 10);

    let written = serialize_devices_settings_file(&file);
    assert_eq!(written["version"], 1);
    assert_eq!(written["future"], json!({ "keep": true }));
    assert_eq!(written["settings"]["android"]["skin"], "x");
    assert_eq!(written["settings"]["fleetView"], json!({ "thumbnails": true }));
}

/// settings: a file that is not version 1 or not an object throws (it is moved aside, never overwritten)
#[test]
fn settings_a_file_that_is_not_version_1_or_not_an_object_throws() {
    for (raw, message) in [
        (json!(null), "Not a devices settings file (the file is not a JSON object)"),
        (json!([]), "Not a devices settings file (the file is not a JSON object)"),
        (json!({ "version": 2, "settings": {} }), "Not a version-1 devices settings file (version 2)"),
    ] {
        assert_eq!(parse_devices_settings_file(&raw).unwrap_err().message(), message);
    }
}

/// settings: a patch merges field-wise and keeps the keys it does not name
#[test]
fn settings_a_patch_merges_field_wise() {
    let current = read(json!({ "android": { "custom": 1 }, "pool": { "custom": 2 } }));
    let next = merge_devices_settings(
        &current,
        &patch(json!({
            "android": { "enabled": true },
            "ios": { "rentWithoutAsking": true, "monthlyCapUsd": 50 },
            "pool": { "minWarmHosts": { "ios": 1 } },
            "maxLeasesPerChat": 2
        })),
    );
    assert!(next.android.enabled);
    assert_eq!(next.android.max_local_devices, 6);
    assert_eq!(next.android.extra["custom"], 1);
    assert_eq!(next.pool.extra["custom"], 2);
    assert!(next.ios.rent_without_asking);
    assert_eq!(next.ios.monthly_cap_usd, 50.0);
    same(&next.pool.min_warm_hosts, json!({ "android": 0, "ios": 1 }));
    assert_eq!(next.max_leases_per_chat, 2);
    // The input is not mutated.
    assert!(!current.android.enabled);
}

/// settings: research vphone hosts are keyed by box id, merge field-wise, and a null entry is forgotten
#[test]
fn settings_research_vphone_hosts() {
    let read_ = read(json!({
        "research": { "vphoneHosts": { "box1": { "enabled": true, "extra": 1 }, "../bad": { "enabled": true }, "box2": "nope" }, "future": true }
    }));
    same(&read_.research.vphone_hosts, json!({ "box1": { "enabled": true, "iphoneSource": null, "cloudosSource": null, "extra": 1 } }));
    assert_eq!(read_.research.extra["future"], true);

    let next = merge_devices_settings(
        &read_,
        &patch(json!({ "research": { "vphoneHosts": { "box1": { "cloudosSource": "https://example.test/cloudOS.ipsw" }, "box3": { "enabled": true } } } })),
    );
    same(
        &next.research.vphone_hosts["box1"],
        json!({ "enabled": true, "iphoneSource": null, "cloudosSource": "https://example.test/cloudOS.ipsw", "extra": 1 }),
    );
    assert!(next.research.vphone_hosts["box3"].enabled);
    let forgotten = merge_devices_settings(&next, &patch(json!({ "research": { "vphoneHosts": { "box1": null } } })));
    assert_eq!(forgotten.research.vphone_hosts.keys().collect::<Vec<_>>(), ["box3"]);
    same(&read(json!({ "research": "x" })).research, json!({ "vphoneHosts": {} }));
}

/// settings: an IPSW source is an absolute path or an https:// URL; anything else reads as unset
#[test]
fn settings_an_ipsw_source_is_an_absolute_path_or_an_https_url() {
    for good in ["/Users/me/iPhone17,3.ipsw", "https://updates.cdn-apple.com/x/iPhone.ipsw"] {
        assert!(is_vphone_source(good), "{good}");
    }
    for bad in ["-rf", "--iphone-source=/x", "relative/x.ipsw", "http://example.test/x.ipsw", "file:///x.ipsw", "https://", "/a\nb", ""] {
        assert!(!is_vphone_source(bad), "{bad}");
    }
    let read = read(json!({ "research": { "vphoneHosts": { "box1": { "enabled": true, "iphoneSource": "--help", "cloudosSource": " /Users/me/cloudOS.ipsw " } } } }));
    same(&read.research.vphone_hosts["box1"], json!({ "enabled": true, "iphoneSource": null, "cloudosSource": "/Users/me/cloudOS.ipsw" }));
}

/// settings: vphone host entries this build does not read (bad key, not an object, past the max) are written back verbatim
#[test]
fn settings_vphone_host_entries_this_build_does_not_read_are_written_back() {
    let mut hosts = json!({ "../odd": { "enabled": true }, "box0": "future-shape" });
    for i in 1..=66 {
        hosts[format!("box{i}")] = json!({ "enabled": i % 2 == 0 });
    }
    let file = parse_devices_settings_file(&json!({ "version": 1, "settings": { "research": { "vphoneHosts": hosts } } })).unwrap();
    assert_eq!(file.settings.research.vphone_hosts.len(), 64);
    let mut dropped: Vec<&str> = file.dropped_vphone_hosts.iter().flatten().map(|(key, _)| key.as_str()).collect();
    dropped.sort_unstable();
    assert_eq!(dropped, ["../odd", "box0", "box65", "box66"]);
    let written = serialize_devices_settings_file(&file);
    let hosts = &written["settings"]["research"]["vphoneHosts"];
    assert_eq!(hosts["../odd"], json!({ "enabled": true }));
    assert_eq!(hosts["box0"], "future-shape");
    assert_eq!(hosts["box66"], json!({ "enabled": true }));
    assert_eq!(hosts.as_object().unwrap().len(), 68);
}

fn lease(id: &str, extra: Value) -> Value {
    let mut lease = json!({
        "id": id,
        "threadId": "t1",
        "hostId": "local",
        "deviceId": "emulator-5554",
        "platform": "android",
        "profile": "pixel-9",
        "name": "Pixel 9",
        "osVersion": "Android 15",
        "state": "ready",
        "controller": "agent",
        "openedBy": "agent",
        "createdAt": "2026-10-27T10:00:00.000Z",
        "lastUsedAt": "2026-10-27T10:00:00.000Z"
    });
    json::spread(lease.as_object_mut().unwrap(), &extra);
    lease
}

/// leases: entry-wise tolerant; rejected entries and unknown keys are written back verbatim
#[test]
fn leases_entry_wise_tolerant() {
    let bad = json!({ "id": "", "threadId": 3 });
    let leases = [lease("a", json!({ "future": { "x": 1 }, "state": "suspended-v9" })), bad.clone(), lease("a", json!({})), lease("b", json!({ "deviceId": null }))];
    let file = parse_device_leases_file(&json!({ "version": 1, "note": "kept", "leases": leases })).unwrap();
    assert_eq!(file.leases.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(file.leases[0].state, "suspended-v9");
    assert_eq!(file.leases[0].extra["future"], json!({ "x": 1 }));
    assert_eq!(file.leases[1].device_id, None);
    assert_eq!(file.rejected.len(), 2);
    let written = serialize_device_leases_file(&file);
    assert_eq!(written["version"], 1);
    assert_eq!(written["note"], "kept");
    assert_eq!(written["leases"].as_array().unwrap().len(), 4);
    same(&written["leases"], json!([leases[0], leases[3], bad, leases[2]]));
}

/// leases: defaults fill optional fields; a broken outer shape throws
#[test]
fn leases_defaults_fill_optional_fields() {
    let minimal = json!({ "id": "x", "threadId": "t", "hostId": "local", "platform": "ios", "state": "starting", "createdAt": "a", "lastUsedAt": "b" });
    let file = parse_device_leases_file(&json!({ "leases": [minimal] })).unwrap();
    let mut expected = minimal;
    json::spread(
        expected.as_object_mut().unwrap(),
        &json!({ "deviceId": null, "profile": "", "name": "", "osVersion": "", "controller": "agent", "openedBy": "agent" }),
    );
    same(&file.leases[0], expected);
    assert!(parse_device_leases_file(&json!({})).unwrap().leases.is_empty());
    for (raw, message) in [
        (json!({ "leases": {} }), "Not a version-1 device leases file (leases: Expected array, received object)"),
        (json!({ "version": 2, "leases": [] }), "Not a version-1 device leases file (version: Invalid literal value, expected 1)"),
        (json!("nope"), "Not a version-1 device leases file (the file: Expected object, received string)"),
    ] {
        assert_eq!(parse_device_leases_file(&raw).unwrap_err().message(), message);
    }
}

/// rent without asking: one pool switch; a legacy Mac switch is adopted on read and mirrored from patches
#[test]
fn rent_without_asking_one_pool_switch() {
    let legacy = read(json!({ "ios": { "rentWithoutAsking": true, "monthlyCapUsd": 40 } }));
    assert!(legacy.pool.rent_without_asking);
    assert_eq!(legacy.pool.monthly_cap_usd, 40.0);
    // A file that already has the pool's keeps them.
    let both = read(json!({ "ios": { "rentWithoutAsking": true, "monthlyCapUsd": 40 }, "pool": { "rentWithoutAsking": false, "monthlyCapUsd": 70 } }));
    assert!(!both.pool.rent_without_asking);
    assert_eq!(both.pool.monthly_cap_usd, 70.0);
    let merged = merge_devices_settings(&defaults(), &patch(json!({ "ios": { "rentWithoutAsking": true, "monthlyCapUsd": 25 } })));
    assert!(merged.pool.rent_without_asking);
    assert_eq!(merged.pool.monthly_cap_usd, 25.0);
    let named = patch(json!({ "ios": { "rentWithoutAsking": true }, "pool": { "rentWithoutAsking": false } }));
    assert!(!merge_devices_settings(&defaults(), &named).pool.rent_without_asking);
}

/// idle teardown: the pool's one setting; a legacy Mac idle teardown is adopted on read and mirrored from patches
#[test]
fn idle_teardown_the_pools_one_setting() {
    assert_eq!(read(json!({ "ios": { "idleTeardownMinutes": 45 } })).pool.idle_teardown_minutes, 45);
    // A file that already has the pool's keeps it; an out-of-range legacy value is clamped like any.
    assert_eq!(read(json!({ "ios": { "idleTeardownMinutes": 45 }, "pool": { "idleTeardownMinutes": 15 } })).pool.idle_teardown_minutes, 15);
    assert_eq!(read(json!({ "ios": { "idleTeardownMinutes": 1 } })).pool.idle_teardown_minutes, 5);
    let merged = merge_devices_settings(&defaults(), &patch(json!({ "ios": { "idleTeardownMinutes": 30 } })));
    assert_eq!(merged.pool.idle_teardown_minutes, 30);
    assert_eq!(merged.ios.idle_teardown_minutes, 30);
    let named = patch(json!({ "ios": { "idleTeardownMinutes": 30 }, "pool": { "idleTeardownMinutes": 10 } }));
    assert_eq!(merge_devices_settings(&defaults(), &named).pool.idle_teardown_minutes, 10);
}

/// Linux host lifetime: its own pool setting; a file without it keeps its Mac lifetime for Linux hosts
#[test]
fn linux_host_lifetime_its_own_pool_setting() {
    let lifetime = |value: Value| read(value).pool.android_lifetime_minutes;
    assert_eq!(lifetime(json!({})), 240);
    // Absent: the stored `ios.lifetimeMinutes` (the one device-host limit before) carries over, clamped like any.
    assert_eq!(lifetime(json!({ "ios": { "lifetimeMinutes": 90 } })), 90);
    assert_eq!(lifetime(json!({ "ios": { "lifetimeMinutes": 5 } })), 30);
    assert_eq!(lifetime(json!({ "ios": { "lifetimeMinutes": "x" } })), 240);
    // Present: kept, independent of the Mac one; invalid falls back to the default alone.
    let both = read(json!({ "ios": { "lifetimeMinutes": 90 }, "pool": { "androidLifetimeMinutes": 600, "maxHosts": 3 } }));
    assert_eq!(both.pool.android_lifetime_minutes, 600);
    assert_eq!(both.ios.lifetime_minutes, 90);
    assert_eq!(lifetime(json!({ "pool": { "androidLifetimeMinutes": 99_999 } })), 24 * 60);
    let invalid = read(json!({ "pool": { "androidLifetimeMinutes": "x", "maxHosts": 3, "future": 1 } }));
    assert_eq!(invalid.pool.android_lifetime_minutes, 240);
    assert_eq!(invalid.pool.max_hosts, 3);
    assert_eq!(invalid.pool.extra["future"], 1);
    // A patch of one never moves the other.
    let merged = merge_devices_settings(&defaults(), &patch(json!({ "pool": { "androidLifetimeMinutes": 120 } })));
    assert_eq!(merged.pool.android_lifetime_minutes, 120);
    assert_eq!(merged.ios.lifetime_minutes, 240);
    assert_eq!(merge_devices_settings(&merged, &patch(json!({ "ios": { "lifetimeMinutes": 60 } }))).pool.android_lifetime_minutes, 120);
}

/// pool settings: the monthly cap defaults, clamps and falls back alone
#[test]
fn pool_settings_the_monthly_cap() {
    assert_eq!(read(json!({})).pool.monthly_cap_usd, 100.0);
    assert_eq!(read(json!({ "pool": { "monthlyCapUsd": -5 } })).pool.monthly_cap_usd, 0.0);
    let bad = read(json!({ "pool": { "monthlyCapUsd": "x", "maxHosts": 3 } }));
    assert_eq!(bad.pool.monthly_cap_usd, 100.0);
    assert_eq!(bad.pool.max_hosts, 3);
}

/// device-pool.json: tolerant per section; rejected entries and unknown keys are written back
#[test]
fn device_pool_json_tolerant_per_section() {
    same(&parse_device_pool_state_file(&json!({})).unwrap().state, json!({ "rentals": [], "learnedCapacity": [], "drainingHostIds": [], "cache": {} }));
    let raw = json!({
        "version": 1,
        "future": { "keep": true },
        "spend": { "note": "an older build's key, kept" },
        "rentals": [
            { "hostId": "box:a", "platform": "android", "provider": "blacksmith", "size": "16vcpu", "hourlyUsd": 1.92, "rentedAt": "2026-10-27T00:00:00.000Z", "extra": 1 },
            { "hostId": 7 }
        ],
        "learnedCapacity": [{ "platform": "android", "provider": "blacksmith", "size": "16vcpu", "capacity": 9, "measuredAt": "2026-10-27T00:00:00.000Z" }, "junk"],
        "drainingHostIds": ["box:a", "box:a", 3],
        "cache": { "linux": { "lastWarmAt": "2026-10-20T00:00:00.000Z" }, "macos": 5, "other": { "x": 1 } }
    });
    let mut file = parse_device_pool_state_file(&raw).unwrap();
    assert_eq!(file.state.rentals.len(), 1);
    assert!(!file.state.rentals[0].measured);
    assert_eq!(file.state.learned_capacity[0].samples, 1);
    assert_eq!(file.state.draining_host_ids, ["box:a"]);
    assert_eq!(file.state.cache.get("linux").unwrap().last_auto_warm_at, None);
    assert_eq!(file.state.cache.get("macos"), None);
    let out = serialize_device_pool_state_file(&file);
    assert_eq!(out["version"], 1);
    assert_eq!(out["future"], json!({ "keep": true }));
    assert_eq!(out["rentals"].as_array().unwrap().len(), 2);
    assert_eq!(out["learnedCapacity"][1], "junk");
    assert_eq!(out["spend"], json!({ "note": "an older build's key, kept" }));
    assert_eq!(out["cache"]["other"], json!({ "x": 1 }));
    assert_eq!(out["cache"]["macos"], 5, "unreadable cache records are retained for a newer build");
    assert_eq!(out["rentals"][0]["extra"], 1);
    file.state.cache.set("macos", DevicePoolCacheState { last_warm_at: Some("2026-10-27T01:00:00.000Z".into()), ..Default::default() });
    let refreshed = serialize_device_pool_state_file(&file);
    assert_eq!(refreshed["cache"]["macos"]["lastWarmAt"], "2026-10-27T01:00:00.000Z", "a current cache write supersedes the retained raw value");
    assert_eq!(parse_device_pool_state_file(&json!({ "version": 2 })).unwrap_err().message(), "Not a version-1 device pool file (version 2)");
    assert!(parse_device_pool_state_file(&json!([])).is_err());
}
