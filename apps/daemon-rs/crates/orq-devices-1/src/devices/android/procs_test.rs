//! Port of apps/daemon/src/devices/android/procs.test.ts.
use super::*;
use rt::process::{SIGKILL, SpawnOptions, spawn};

/// stat: comm with spaces and parentheses, ppid, pgrp, cpu ticks
#[test]
fn stat_with_spaces_and_parentheses_in_the_comm() {
    let stat = parse_proc_stat("4242 (qemu-system (x) 86) S 4240 4240 4240 0 -1 4194560 1 0 0 0 1500 250 0 0 20 0 9 0 123456 8000000 900");
    let expected =
        ProcStat { pid: 4242, comm: "qemu-system (x) 86".into(), state: "S".into(), ppid: 4240, pgrp: 4240, cpu_ticks: 1750, start_ticks: Some(123456) };
    assert_eq!(stat, Some(expected));
    assert_eq!(parse_proc_stat("garbage"), None);
}

/// descendants: children and grandchildren only
#[test]
fn descendants_are_children_and_grandchildren() {
    let all = [(10, 1), (11, 10), (12, 11), (13, 1), (14, 10)].map(|(pid, ppid)| ProcStat { pid, ppid, pgrp: 1, comm: "x".into(), state: "S".into(), ..Default::default() });
    let mut pids: Vec<i64> = descendants_of(10, &all).iter().map(|stat| stat.pid).collect();
    pids.sort();
    assert_eq!(pids, [11, 12, 14]);
}

/// /proc/net/tcp: established connections accepted on a port
#[test]
fn proc_net_tcp_counts_accepted_connections() {
    let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:B8B3 00000000:0000 0A 00000000:00000000 00:00000000 00000000   999        0 1 1 0 100 0 0 10 0
   1: 0100007F:B8B3 0100007F:D2F0 01 00000000:00000000 00:00000000 00000000   999        0 2 1 0 20 4 30 10 -1
   2: 0100007F:D2F0 0100007F:B8B3 01 00000000:00000000 00:00000000 00000000   999        0 3 1 0 20 4 30 10 -1";
    let rows = parse_proc_net_tcp(text);
    assert_eq!(rows.len(), 3);
    assert_eq!(established_on_port(&rows, 0xb8b3), 1);
    assert_eq!(established_on_port(&rows, 1234), 0);
}

/// meminfo: MemAvailable in bytes
#[test]
fn meminfo_mem_available_in_bytes() {
    assert_eq!(parse_mem_available("MemTotal: 100 kB\nMemAvailable:    2048 kB\n"), Some(2048 * 1024));
    assert_eq!(parse_mem_available("MemTotal: 1 kB\n"), None);
}

/// processMatches: a live process is ours only with the appdir marker in its environment
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn process_matches_needs_the_appdir_marker() {
    let marker = |value: &str| ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: value.into() };
    let mut env = rt::env::all();
    env.insert("ANDROID_AVD_HOME".into(), "/tmp/orq-marker-test".into());
    let child = spawn("sleep", &["30"], SpawnOptions { env: Some(env), ..Default::default() }).unwrap();
    child.spawned().await.unwrap();
    let pid = child.pid.unwrap();
    let ours = process_matches(pid, &marker("/tmp/orq-marker-test"), &["sleep"], None).await.unwrap();
    let elsewhere = process_matches(pid, &marker("/elsewhere"), &[], None).await.unwrap();
    let qemu = process_matches(pid, &marker("/tmp/orq-marker-test"), &["qemu"], None).await.unwrap();
    child.kill(SIGKILL);
    assert_eq!((ours, elsewhere, qemu), (true, false, false));
    assert!(wait_for_exit(pid, 5_000, None, None).await.unwrap());
    assert!(!is_process_alive(pid, None).await.unwrap());
}
