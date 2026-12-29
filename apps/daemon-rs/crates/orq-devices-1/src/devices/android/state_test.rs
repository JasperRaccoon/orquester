//! Port of apps/daemon/src/devices/android/state.test.ts.
use super::*;
use rt::testing::temp_dir;
use serde_json::json;

fn emulator(serial: &str, pid: i64, lease_id: Option<&str>, golden: bool) -> EmulatorRecord {
    EmulatorRecord {
        serial: serial.into(),
        pid,
        pgid: Some(pid - 1),
        start_ticks: None,
        console_port: serial[9..].parse().unwrap(),
        grpc_port: 8570,
        profile: "pixel-9".into(),
        avd: "orq-pixel-9".into(),
        lease_id: lease_id.map(String::from),
        golden,
        stopping: false,
        started_at: "2026-10-27T00:00:00.000Z".into(),
        log_path: format!("/logs/{serial}.log"),
    }
}

/// state file: unreadable entries are dropped, unknown keys kept on rewrite
#[test]
fn unreadable_entries_are_dropped_and_unknown_keys_kept() {
    let file = json!({
        "version": 1,
        "future": { "keep": true },
        "hub": { "pid": 10, "port": 4000, "startedAt": "x" },
        "emulators": [emulator("emulator-5586", 20, Some("L1"), false), { "serial": "broken" }, "nope"]
    });
    let parsed = parse_host_state(&file.to_string());
    assert_eq!(parsed.emulators.len(), 1);
    assert_eq!(parsed.hub, Some(HubRecord { pid: 10, port: 4000, started_at: "x".into() }));
    let again = json::parse(&serialize_host_state(&parsed)).unwrap();
    assert_eq!(again["future"], json!({ "keep": true }));
    assert_eq!(again["emulators"][0]["serial"], "emulator-5586");
    assert_eq!(parse_host_state("not json"), HostStateFile { version: 1, hub: None, emulators: vec![], extra: Map::new() });
    assert_eq!(parse_host_state(&json!({ "hub": { "pid": "x" } }).to_string()).hub, None);
}

/// reattach: keep what runs under a live lease, reap running orphans, golden boots and what a failed stop left, forget the gone
#[test]
fn reattach_keeps_reaps_and_forgets() {
    let state = parse_host_state(
        &json!({
            "hub": { "pid": 10, "port": 4000 },
            "emulators": [
                emulator("emulator-5586", 20, Some("live"), false),
                emulator("emulator-5588", 21, Some("released"), false),
                emulator("emulator-5590", 22, Some("live2"), false),
                emulator("emulator-5592", 23, None, true),
                emulator("emulator-5594", 24, None, false),
                EmulatorRecord { stopping: true, ..emulator("emulator-5596", 25, Some("live"), false) },
            ]
        })
        .to_string(),
    );
    let plan = plan_reattach(&state, &IndexSet::from([10, 20, 21, 23, 24, 25]), &["live", "live2"].map(String::from).into_iter().collect());
    let serials = |list: &[EmulatorRecord]| list.iter().map(|emulator| emulator.serial.clone()).collect::<Vec<_>>();
    assert_eq!(serials(&plan.keep), ["emulator-5586"]);
    assert_eq!(serials(&plan.reap), ["emulator-5588", "emulator-5592", "emulator-5594", "emulator-5596"]);
    assert_eq!(serials(&plan.forget), ["emulator-5590"]);
    assert_eq!(plan.hub, ReattachHub::Reattach);
    assert_eq!(plan_reattach(&state, &IndexSet::from([20]), &IndexSet::new()).hub, ReattachHub::Forget);
    assert_eq!(plan_reattach(&parse_host_state("{}"), &IndexSet::new(), &IndexSet::new()).hub, ReattachHub::None);
}

/// state file: written atomically with mode 0600; a missing file reads empty, one that cannot be read is refused
#[rt::test]
async fn written_atomically_with_mode_0600() {
    let dir = temp_dir("orq-devices-state-");
    let file = dir.join("hub.json");
    assert!(read_host_state(&file).await.unwrap().emulators.is_empty());
    let state = HostStateFile { emulators: vec![emulator("emulator-5586", 20, Some("L"), false)], ..empty_host_state() };
    write_host_state(&file, &state).await.unwrap();
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    assert_eq!(read_host_state(&file).await.unwrap().emulators[0].lease_id.as_deref(), Some("L"));
    assert_eq!(read_host_state(dir.path()).await.unwrap_err().code(), Some("EISDIR"));
}
