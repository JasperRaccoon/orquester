//! Port of apps/daemon/src/system-status.test.ts
use super::*;
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::process::{ChildProcess, ExitStatus, SIGKILL, Signal, SpawnOptions, Stdio, StdioOptions, spawn};
use rt::testing::temp_dir;
use rt::{Env, Error};

/// This test process's environment without the agent host's launch marker: run from a Grok chat's shell, every orphan these tests make
/// would carry it, and an "unmanaged" orphan would be managed after all.
fn unmarked_env() -> Env {
    rt::env::all().into_iter().filter(|(name, _)| name != AGENT_LAUNCH_ENV_VAR).collect()
}

fn child(file: &str, args: &[&str], stdio: impl Into<StdioOptions>) -> ChildProcess {
    spawn(file, args, SpawnOptions { stdio: stdio.into(), ..Default::default() }).expect(file)
}

/// `sh -c script` whose stdout is ours.
fn shell(script: &str) -> ChildProcess {
    child("sh", &["-c", script], [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore])
}

fn sleeper() -> ChildProcess {
    child("sleep", &["30"], Stdio::Ignore)
}

fn pid_of(child: &ChildProcess) -> i64 {
    child.pid.expect("a pid")
}

fn alive(pid: i64) -> bool {
    process::kill(pid, Signal::NONE).is_ok()
}

/// SIGKILLs its pids when the test ends, however it does; one already gone is fine.
struct Doomed(Vec<i64>);
impl Drop for Doomed {
    fn drop(&mut self) {
        for pid in &self.0 {
            let _ = process::kill(*pid, SIGKILL);
        }
    }
}

/// `once(child.stdout, "close")`: every process still holding the announcing pipe has exited.
fn closed(child: &ChildProcess) -> Promise<Result<()>> {
    let closed = rt::Deferred::new();
    let promise = closed.promise();
    child.stdout().once_close(move || {
        closed.resolve(Ok(()));
    });
    promise
}

/// The first line a child writes, as pids.
async fn announced(child: &ChildProcess) -> Vec<i64> {
    let line = rt::Deferred::new();
    let first = line.promise();
    let buffer = RefCell::new(String::new());
    let stdout = child.stdout();
    let ended = line.clone();
    stdout.set_encoding_utf8();
    stdout.on_text(move |chunk| {
        buffer.borrow_mut().push_str(chunk);
        if let Some((complete, _)) = buffer.borrow().split_once('\n') {
            line.resolve(complete.to_owned());
        }
    });
    stdout.once_close(move || {
        ended.resolve("it exited before it announced its pids".to_owned());
    });
    let line = first.await;
    let pids = words(&line).into_iter().filter_map(|word| integer(rt::num::number(word))).filter(|pid| *pid > 1).collect::<Vec<_>>();
    assert_eq!(pids.len(), words(&line).len(), "announced: {line}");
    pids
}

/// Run `script` under a `sh` that exits at once, orphaning what it started in the background, which must announce its pids as ONE line on
/// stdout. Answers once that line arrived AND the shell exited (so the orphans are adopted, no longer this process's), with a promise of
/// every process still holding the announcing pipe having exited: the orphan and whatever inherited its stdout.
async fn orphaned(script: &str, env: Env) -> (Vec<i64>, Promise<Result<()>>) {
    let options = SpawnOptions { env: Some(env), stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into(), ..Default::default() };
    let shell = spawn("sh", &["-c", script], options).expect("sh");
    let (gone, exited) = (closed(&shell), shell.exited());
    let (pids, _) = futures::join!(announced(&shell), exited);
    (pids, gone)
}

/// A live user-space process of another user, or `None` when this host shows none (or we are root).
async fn foreign_pid() -> Option<i64> {
    let uid = process::getuid();
    if uid == 0 {
        return None;
    }
    for entry in fs::readdir("/proc").await.expect("/proc") {
        let Some(pid) = integer(rt::num::number(&entry)).filter(|pid| *pid > 2) else {
            continue;
        };
        let status = read_text_file(&format!("/proc/{pid}/status")).await.unwrap_or_default();
        let owner = re!(r"^Uid:\s+(\d+)", "m").exec(&status).map(|found| rt::num::number(found.str(1)) as i64);
        // A kernel thread has no VmRSS; a user-space one always does.
        if owner.is_some_and(|owner| owner != uid) && re!(r"^VmRSS:", "m").test(&status) {
            return Some(pid);
        }
    }
    None
}

/// `gone`, bounded: a process that survives fails the test instead of hanging it.
async fn all_gone<T: Clone + 'static>(gone: Promise<Result<T>>, label: &str) -> T {
    with_deadline(gone, DeadlineOptions::new(label, 5_000)).await.expect(label)
}

/// "parseCpuSample sums the aggregate line and counts iowait as idle"
#[test]
fn parse_cpu_sample_sums_the_aggregate_line_and_counts_iowait_as_idle() {
    let sample = parse_cpu_sample("cpu  100 2 30 900 50 0 8 0 60 1\ncpu0 1 1 1 1\n");
    assert_eq!(sample, Some(CpuSample { total: 1090, idle: 950 }), "guest time is already in user and nice");
}

/// "parseCpuSample tolerates junk"
#[test]
fn parse_cpu_sample_tolerates_junk() {
    assert_eq!(parse_cpu_sample("intr 1 2 3\n"), None);
    assert_eq!(parse_cpu_sample("cpu  1 2\n"), None);
}

/// "parseMemInfo prefers MemAvailable and converts kB to bytes"
#[test]
fn parse_mem_info_prefers_mem_available_and_converts_kb_to_bytes() {
    let info = parse_mem_info("MemTotal:       2048 kB\nMemFree:         100 kB\nMemAvailable:   1024 kB\n");
    assert_eq!(info, Some(MemInfo { total_bytes: 2048 * 1024, available_bytes: 1024 * 1024 }));
}

/// "parseMemInfo falls back to MemFree on pre-3.14 kernels"
#[test]
fn parse_mem_info_falls_back_to_mem_free() {
    let info = parse_mem_info("MemTotal:       2048 kB\nMemFree:         100 kB\n");
    assert_eq!(info, Some(MemInfo { total_bytes: 2048 * 1024, available_bytes: 100 * 1024 }));
    assert_eq!(parse_mem_info("Buffers: 4 kB\n"), None);
}

fn proc_status(name: &str, ppid: i64, rss_bytes: i64, uid: Option<i64>) -> Option<ProcStatus> {
    Some(ProcStatus { name: name.into(), ppid, rss_bytes, uid })
}

/// "parseProcStatus reads name, ppid and RSS"
#[test]
fn parse_proc_status_reads_name_ppid_and_rss() {
    let status = "Name:\tclaude\nUmask:\t0022\nState:\tS (sleeping)\nPPid:\t1197\nVmRSS:\t  832852 kB\n";
    assert_eq!(parse_proc_status(status), proc_status("claude", 1197, 832_852 * 1024, None));
}

/// "parseProcStatus reads the real uid when the status names one"
#[test]
fn parse_proc_status_reads_the_real_uid() {
    let status = "Name:\tgrok\nPPid:\t1\nUid:\t999\t998\t997\t996\nVmRSS:\t  4 kB\n";
    assert_eq!(parse_proc_status(status), proc_status("grok", 1, 4096, Some(999)));
}

/// "launchMarkerOf reads the agent host's launch marker and the chat it belongs to"
#[test]
fn launch_marker_of_reads_the_marker_and_the_chat() {
    let environ = |vars: &[(&str, &str)]| vars.iter().map(|(key, value)| format!("{key}={value}\0")).collect::<String>();
    let marker = |launch_id: &str, session_id: Option<&str>| Some(LaunchMarker { launch_id: launch_id.into(), session_id: session_id.map(Into::into) });
    assert_eq!(
        launch_marker_of(&environ(&[("PATH", "/bin"), (AGENT_LAUNCH_ENV_VAR, "l-1"), ("ORQUESTER_SESSION_ID", "chat-1")])),
        marker("l-1", Some("chat-1"))
    );
    assert_eq!(launch_marker_of(&environ(&[(AGENT_LAUNCH_ENV_VAR, "l-2")])), marker("l-2", None));
    assert_eq!(launch_marker_of(&environ(&[(AGENT_LAUNCH_ENV_VAR, "")])), None, "an empty marker is none");
    assert_eq!(launch_marker_of(&environ(&[("ORQUESTER_SESSION_ID", "chat-1")])), None, "a session id alone is not a launch");
    assert_eq!(launch_marker_of(&format!("X{AGENT_LAUNCH_ENV_VAR}=l-3\0")), None);
    assert_eq!(launch_marker_of(""), None);
}

/// "parseProcStatus tolerates a kernel thread with no VmRSS"
#[test]
fn parse_proc_status_tolerates_a_kernel_thread_with_no_rss() {
    assert_eq!(parse_proc_status("Name:\tkthreadd\nPPid:\t2\n"), proc_status("kthreadd", 2, 0, None));
    assert_eq!(parse_proc_status("State:\tS\n"), None);
}

/// "parseCmdline joins the NUL-separated argv"
#[test]
fn parse_cmdline_joins_the_nul_separated_argv() {
    assert_eq!(parse_cmdline("node\0--import\0tsx\0cli.ts\0"), "node --import tsx cli.ts");
    assert_eq!(parse_cmdline(""), "");
}

/// "decodeProcNetAddress decodes little-endian v4 and v6 addresses"
#[test]
fn decode_proc_net_address_decodes_little_endian_addresses() {
    for (cell, ipv6, address, port) in [
        ("0100007F:1F90", false, "127.0.0.1", 8080),
        ("00000000:B9A7", false, "0.0.0.0", 47527),
        ("00000000000000000000000001000000:1F90", true, "::1", 8080),
        ("00000000000000000000000000000000:0016", true, "::", 22),
    ] {
        assert_eq!(decode_proc_net_address(cell, ipv6), Some(ProcNetAddress { address: address.into(), port }));
    }
}

/// "decodeProcNetAddress rejects malformed cells"
#[test]
fn decode_proc_net_address_rejects_malformed_cells() {
    for cell in ["0100007F", "01007F:1F90", "zzzzzzzz:1F90"] {
        assert_eq!(decode_proc_net_address(cell, false), None);
    }
}

/// "parseProcNetTcp keeps only LISTEN rows"
#[test]
fn parse_proc_net_tcp_keeps_only_listen_rows() {
    let dump = [
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode",
        "   0: 0100007F:5B68 00000000:0000 0A 00000000:00000000 00:00000000 00000000   999        0 2142173 1 0 100 0 0 10 0",
        "   1: 0100007F:5B69 0100007F:C350 01 00000000:00000000 00:00000000 00000000   999        0 2142177 1 0 100 0 0 10 0",
    ]
    .join("\n");
    assert_eq!(parse_proc_net_tcp(&dump, false), [ListeningSocket { address: "127.0.0.1".into(), port: 23400, inode: 2_142_173 }]);
    assert_eq!(parse_proc_net_tcp("", false), []);
}

/// "parseSocketInode only matches socket links"
#[test]
fn parse_socket_inode_only_matches_socket_links() {
    assert_eq!(parse_socket_inode("socket:[2142173]"), Some(2_142_173));
    assert_eq!(parse_socket_inode("/dev/null"), None);
    assert_eq!(parse_socket_inode("anon_inode:[eventpoll]"), None);
}

/// "collectTree tags descendants with the nearest ancestor session"
#[test]
fn collect_tree_tags_descendants_with_the_nearest_ancestor_session() {
    // pid 10 = daemon, pid 20 = tmux server (NOT a root), 21/22 = panes.
    let procs = IndexMap::from([(1, 0), (10, 1), (11, 10), (20, 1), (21, 20), (22, 20), (30, 21), (31, 30), (40, 1)]);
    let (a, b) = (Some("sess-a".to_owned()), Some("sess-b".to_owned()));
    let roots = SessionTree::from([(10, None), (21, a.clone()), (22, b.clone())]);
    let tree = collect_tree(&procs, &roots);
    let mut rows: Vec<_> = tree.clone().into_iter().collect();
    rows.sort_by_key(|row| row.0);
    assert_eq!(rows, [(10, None), (11, None), (21, a.clone()), (22, b), (30, a.clone()), (31, a)]);
    // The tmux server (20) sits ABOVE the pane roots, so it never enters the tree; neither does an unrelated process (40) or init.
    assert!(![20, 40, 1].iter().any(|pid| tree.contains_key(pid)));
}

/// "collectTree terminates on a corrupted parent cycle"
#[test]
fn collect_tree_terminates_on_a_parent_cycle() {
    let cyclic = IndexMap::from([(5, 6), (6, 5)]);
    assert_eq!(collect_tree(&cyclic, &SessionTree::from([(5, None)])).into_keys().collect::<Vec<_>>(), [5, 6]);
}

/// "descendsFromRoot does not loop on a parent cycle"
#[test]
fn descends_from_root_does_not_loop_on_a_parent_cycle() {
    let cyclic = IndexMap::from([(5, 6), (6, 5)]);
    assert!(!descends_from_root(&cyclic, &IndexSet::from([99]), 5));
}

/// "shieldedPids covers each guarded pid and every ancestor up to init, cycle-safe"
#[test]
fn shielded_pids_covers_each_guarded_pid_and_every_ancestor_up_to_init() {
    let procs = IndexMap::from([(10, 1), (20, 10), (30, 20), (40, 10), (50, 51), (51, 50)]);
    let shielded = |pid: i64| {
        let mut pids: Vec<i64> = shielded_pids(&procs, [pid]).into_iter().collect();
        pids.sort_unstable();
        pids
    };
    assert_eq!(shielded(30), [10, 20, 30], "init is never shielded, nor is a sibling");
    assert_eq!(shielded(50), [50, 51]);
    assert_eq!(shielded(99), [99], "a guarded pid the snapshot missed is still guarded");
}

const WEIRD_STAT: &str = "4242 (my (weird) proc) S 1197 4242 4242 0 -1 4194304 100 0 0 0 11 22 0 0 20 0 5 0 987654 1234 56 \
                          18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n";

/// "parseProcStatDetail reads state, cpu ticks, threads and starttime past a weird comm"
#[test]
fn parse_proc_stat_detail_reads_past_a_weird_comm() {
    let detail =
        ProcStatDetail { kernel_thread: false, state: SystemProcessState::Sleeping, ppid: 1197, cpu_ticks: 33, threads: 5, starttime: 987_654 };
    assert_eq!(parse_proc_stat_detail(WEIRD_STAT), Some(detail));
    // PF_KTHREAD (0x00200000) in the flags field marks a kernel thread, whatever its pid.
    let kthread = "17 (kworker/0:1) I 2 0 0 0 -1 69238880 0 0 0 0 0 5 0 0 20 0 1 0 300 0 0";
    assert!(parse_proc_stat_detail(kthread).is_some_and(|detail| detail.kernel_thread));
    assert_eq!(parse_proc_stat_detail("garbage without a paren"), None);
    assert_eq!(parse_proc_stat_detail("1 (x) R 0"), None);
}

/// "processStateOf names every scheduler state and falls back to other"
#[test]
fn process_state_of_names_every_scheduler_state() {
    use SystemProcessState::*;
    assert_eq!(
        ["R", "S", "D", "T", "t", "Z", "X", "I", "W"].map(process_state_of),
        [Running, Sleeping, DiskWait, Stopped, Stopped, Zombie, Zombie, Idle, Other]
    );
}

/// "parseProcIo reads the block-layer byte counters, not rchar/wchar"
#[test]
fn parse_proc_io_reads_the_block_layer_byte_counters() {
    let io = "rchar: 4092\nwchar: 10\nsyscr: 9\nsyscw: 0\nread_bytes: 8192\nwrite_bytes: 4096\ncancelled_write_bytes: 0\n";
    assert_eq!(parse_proc_io(io), Some(ProcIo { read_bytes: 8192, write_bytes: 4096 }));
    assert_eq!(parse_proc_io("rchar: 1\n"), None);
}

/// "parseNetDev sums physical interfaces and skips loopback, bridges and tunnels"
#[test]
fn parse_net_dev_sums_physical_interfaces_only() {
    let dev = [
        "Inter-|   Receive                                                |  Transmit",
        " face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed",
        "    lo: 900 1 0 0 0 0 0 0 900 1 0 0 0 0 0 0",
        "  eth0: 100 1 0 0 0 0 0 0 200 1 0 0 0 0 0 0",
        "  ens4: 10 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0",
        "  br0: 110 1 0 0 0 0 0 0 220 1 0 0 0 0 0 0",
        "docker0: 50 1 0 0 0 0 0 0 50 1 0 0 0 0 0 0",
        "vnet0: 60 1 0 0 0 0 0 0 60 1 0 0 0 0 0 0",
        "veth1a2b: 50 1 0 0 0 0 0 0 50 1 0 0 0 0 0 0",
        "tailscale0: 70 1 0 0 0 0 0 0 70 1 0 0 0 0 0 0",
    ];
    assert_eq!(parse_net_dev(&dev.join("\n")), Some(NetCounters { rx_bytes: 110, tx_bytes: 220 }));
    assert_eq!(parse_net_dev(&dev[..3].join("\n")), None, "loopback alone is no measurement");
    for name in ["br-12ab", "virbr-lab", "vmbr0", "lxdbr0", "podman0", "bond0", "eth0.100", "wg0", "vmnet8", "vboxnet0", "lxcbr0", "incusbr0", "kube-ipvs0"] {
        assert!(is_virtual_interface(name), "{name}");
    }
    assert!(!is_virtual_interface("enp3s0"));
}

/// "parseDiskStats counts whole disks only, in 512-byte sectors"
#[test]
fn parse_disk_stats_counts_whole_disks_only() {
    let stats = [
        "   7       0 loop0 11 0 28 0 0 0 0 0 0 1 0",
        "   8       0 sda 100 0 10 0 50 0 20 0 0 0 0",
        "   8       1 sda1 100 0 10 0 50 0 20 0 0 0 0",
        " 259       0 nvme0n1 1 0 2 0 1 0 4 0 0 0 0",
        " 259       1 nvme0n1p1 1 0 2 0 1 0 4 0 0 0 0",
        " 253       0 dm-0 1 0 99 0 1 0 99 0 0 0 0",
    ];
    assert_eq!(parse_disk_stats(&stats.join("\n")), Some(ProcIo { read_bytes: 12 * 512, write_bytes: 24 * 512 }));
    assert_eq!(parse_disk_stats(stats[0]), None);
}

/// "parsePasswd maps uids to names and skips malformed lines"
#[test]
fn parse_passwd_maps_uids_to_names_and_skips_malformed_lines() {
    let users = parse_passwd("root:x:0:0:root:/root:/bin/bash\norquester:x:999:999::/var/lib/orquester:/bin/sh\nbroken\n:x:5:5\n");
    assert_eq!(users.into_iter().collect::<Vec<_>>(), [(0, "root".to_owned()), (999, "orquester".to_owned())]);
}

/// "parseBootTime reads btime from /proc/stat"
#[test]
fn parse_boot_time_reads_btime() {
    assert_eq!(parse_boot_time("cpu  1 2 3 4\nbtime 1700000000\nprocesses 5\n"), Some(1_700_000_000));
    assert_eq!(parse_boot_time("cpu  1 2 3 4\n"), None);
}

/// "parseCgroupPath prefers the unified v2 line, then v1's systemd hierarchy"
#[test]
fn parse_cgroup_path_prefers_the_unified_line_then_systemds_hierarchy() {
    for (content, path) in [
        ("0::/system.slice/orquester.service\n", Some("/system.slice/orquester.service")),
        ("12:cpu,cpuacct:/user.slice\n1:name=systemd:/user.slice/session-3.scope\n0::/\n", Some("/")),
        ("12:cpu,cpuacct:/user.slice\n1:name=systemd:/user.slice/session-3.scope\n", Some("/user.slice/session-3.scope")),
        ("4:memory:/docker/abc\n", Some("/docker/abc")),
        ("", None),
        ("garbage", None),
    ] {
        assert_eq!(parse_cgroup_path(content).as_deref(), path, "{content:?}");
    }
}

/// "ratePerSecond and processCpuPercent refuse resets and empty intervals"
#[test]
fn rates_and_shares_refuse_resets_and_empty_intervals() {
    assert_eq!(rate_per_second(1000, 3000, 2000.0), Some(1000.0));
    assert_eq!(rate_per_second(3000, 1000, 2000.0), None, "a counter that went backwards was reset");
    assert_eq!(rate_per_second(1000, 3000, 0.0), None);
    // 12 ticks of a 400-tick interval across all cores is 3% of the machine.
    assert_eq!(process_cpu_percent(100, 112, 400), Some(3.0));
    assert_eq!(process_cpu_percent(100, 101, 300), Some(0.3));
    assert_eq!(process_cpu_percent(112, 100, 400), None);
    assert_eq!(process_cpu_percent(100, 112, 0), None);
}

/// "procMetrics diffs only the same process within the staleness window"
#[test]
fn proc_metrics_diffs_only_the_same_process_within_the_staleness_window() {
    let reading = |starttime, cpu_ticks, io: Option<(i64, i64)>| ProcReading {
        stat: Some(ProcTicks { starttime, cpu_ticks }),
        io: io.map(|(read_bytes, write_bytes)| ProcIo { read_bytes, write_bytes }),
    };
    let none = Some(ProcMetrics::default());

    let first = proc_metrics(&IndexMap::from([(10, reading(5, 100, Some((0, 0)))), (11, reading(6, 50, None))]), None, 1_000.0, Some(10_000));
    assert_eq!(first.metrics.get(&10).copied(), none, "first sight has no delta");

    // Pid 11 was recycled: a new starttime must not be diffed against the old process.
    let procs = IndexMap::from([(10, reading(5, 120, Some((4096, 2048)))), (11, reading(99, 10, None)), (12, ProcReading::default())]);
    let second = proc_metrics(&procs, first.samples, 3_000.0, Some(10_400));
    let measured = ProcMetrics { cpu_percent: Some(5.0), disk_read_bps: Some(2048.0), disk_write_bps: Some(1024.0) };
    assert_eq!(second.metrics.get(&10), Some(&measured));
    assert_eq!(second.metrics.get(&11).copied(), none);
    assert!(!second.metrics.contains_key(&12), "a row with no stat has nothing to measure");

    let cpu = |scan: &ProcMetricsScan| scan.metrics.get(&10).expect("pid 10").cpu_percent;
    let stale = proc_metrics(&IndexMap::from([(10, reading(5, 200, None))]), second.samples.clone(), 63_000.0, Some(20_000));
    assert_eq!(cpu(&stale), None, "a baseline a minute old is not 'now'");
    // Two scans that land together (the kill guard's fresh scan beside a poll): the second diffs over a sliver of time, which is noise, and
    // must not become the next baseline either.
    let sliver = proc_metrics(&IndexMap::from([(10, reading(5, 121, None))]), second.samples, 3_200.0, Some(10_402));
    assert_eq!(cpu(&sliver), None, "a 200 ms delta is not a rate");
    let next = proc_metrics(&IndexMap::from([(10, reading(5, 130, None))]), sliver.samples, 4_000.0, Some(10_600));
    assert_eq!(cpu(&next), Some(5.0), "a short intervening scan does not replace the rate baseline");
}

/// "cpuPercentFromSamples is the busy share of the delta"
#[test]
fn cpu_percent_from_samples_is_the_busy_share_of_the_delta() {
    let from = |total, idle| cpu_percent_from_samples(CpuSample { total: 1000, idle: 900 }, CpuSample { total, idle });
    assert_eq!(from(1100, 950), Some(50.0));
    assert_eq!(from(1100, 1000), Some(0.0));
    assert_eq!(from(1100, 900), Some(100.0));
    // A counter that did not move (or went backwards after a suspend) is unusable.
    assert_eq!(from(1000, 900), None);
    assert_eq!(from(900, 800), None);
}

/// "resolveSocketOwners picks the lowest pid sharing a listen socket"
#[test]
fn resolve_socket_owners_picks_the_lowest_pid_sharing_a_socket() {
    let pool = [700, 701, 702];
    let tree = pool.into_iter().map(|pid| (pid, Some("sess-a".to_owned()))).collect();
    let names = pool.into_iter().map(|pid| (pid, "nginx".to_owned())).collect();
    // A prefork pool: the whole pool holds inode 55. Scan order must not matter.
    let mut links = [(702, 55), (700, 55), (701, 55), (701, 66)].map(|(pid, inode)| SocketLink { pid, inode });
    let wanted = IndexSet::from([55]);
    let forward = resolve_socket_owners(&links, &tree, &names, &wanted);
    links.reverse();
    let reversed = resolve_socket_owners(&links, &tree, &names, &wanted);
    assert_eq!(forward.get(&55), Some(&SocketOwner { pid: 700, process_name: "nginx".into(), session_id: Some("sess-a".into()) }));
    assert_eq!(reversed.get(&55), forward.get(&55));
    // Inode 66 is not in the LISTEN set, so it is never attributed.
    assert!(!forward.contains_key(&66));
}

// Live-host tests: they only ever touch this process' own children.

fn options() -> SystemStatusOptions {
    SystemStatusOptions {
        fs_root: Rc::new(|| process::cwd().expect("a cwd")),
        // A socket no tmux server listens on: pane_pids()/server_pid() answer empty, so the tree roots at THIS test process and nothing live
        // is ever a target.
        tmux_socket: rt::path::join(&[&os::tmpdir(), &format!("orq-system-status-test-{}.sock", process::pid())]),
        list_session_ids: Rc::new(IndexSet::new),
        protected_pids: None,
        extra_root_pids: None,
    }
}

fn service() -> Rc<SystemStatusService> {
    SystemStatusService::new(options())
}

fn service_knowing(session_id: &'static str) -> Rc<SystemStatusService> {
    SystemStatusService::new(SystemStatusOptions { list_session_ids: Rc::new(move || IndexSet::from([session_id.to_owned()])), ..options() })
}

fn service_protecting(pid: i64, role: Option<SystemProcessRole>) -> Rc<SystemStatusService> {
    let protected = vec![ProtectedPid { pid, label: "the agent host".into(), role }];
    SystemStatusService::new(SystemStatusOptions { protected_pids: Some(Rc::new(move || Ok(protected.clone()))), ..options() })
}

impl SystemStatusService {
    /// `kill(pid)`: the default signal.
    async fn term(self: &Rc<Self>, pid: i64) -> KillResult {
        self.kill(pid as f64, None).await
    }
}

fn code_of(result: &KillResult) -> Option<KillProcessErrorCode> {
    match result {
        KillResult::Refused { code, .. } => Some(*code),
        KillResult::Killed { .. } => None,
    }
}

/// How many were signalled; -1 when refused.
fn killed_by(result: &KillResult) -> i64 {
    match result {
        KillResult::Killed { killed, .. } => *killed,
        KillResult::Refused { .. } => -1,
    }
}

fn row(rows: &[SystemProcessInfo], pid: i64) -> Option<&SystemProcessInfo> {
    rows.iter().find(|row| row.pid == pid)
}

/// "resources() reports an unmeasurable volume as unknown, not as 0 bytes"
#[rt::test]
async fn resources_reports_an_unmeasurable_volume_as_unknown() {
    let dir = temp_dir("orq-no-such-dir-");
    let missing = dir.join("gone");
    let root = missing.clone();
    let service = SystemStatusService::new(SystemStatusOptions { fs_root: Rc::new(move || root.clone()), ..options() });
    let disk = service.resources().await.workspaces_disk;
    assert_eq!(disk, SystemWorkspacesDisk { total_bytes: None, free_bytes: None, used_percent: None, path: missing });
}

/// "resources() measures the volume of a root moved after construction"
#[rt::test]
async fn resources_measures_the_volume_of_a_root_moved_after_construction() {
    let root = Rc::new(RefCell::new("/old".to_owned()));
    let current = root.clone();
    let service = SystemStatusService::new(SystemStatusOptions { fs_root: Rc::new(move || current.borrow().clone()), ..options() });
    *root.borrow_mut() = os::tmpdir();
    assert_eq!(service.resources().await.workspaces_disk.path, os::tmpdir());
}

/// "verifyProcessIdentity rejects a pid whose parent changed under us"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn verify_process_identity_rejects_a_pid_whose_parent_changed() {
    let sleeper = sleeper();
    let pid = pid_of(&sleeper);
    let _doomed = Doomed(vec![pid]);
    let starttime = verify_process_identity(pid, process::pid()).await;
    assert!(starttime.is_some_and(|starttime| starttime > 0), "a matching parent yields the starttime handle");
    // Same pid, a parent that does not match the snapshot: the pid was reused since the scan, so the kill loop must skip it.
    assert_eq!(verify_process_identity(pid, process::pid() + 1).await, None);
    // starttime is stable across reads: that is what makes it usable as the pre-signal identity check once parents start exiting.
    let identity = read_proc_identity(pid).await.expect("it runs");
    assert_eq!((Some(identity.starttime), identity.ppid), (starttime, process::pid()));
    // A pid that no longer exists at all is not signalable either.
    assert_eq!(verify_process_identity((1 << 22) - 1, 1).await, None);
    assert_eq!(read_proc_identity((1 << 22) - 1).await, None);
}

/// "kill() refuses with a discriminating code, kills our own user's processes and never another user's"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn kill_refuses_with_a_code_and_kills_only_our_own_users_processes() {
    let status = service();
    assert_eq!(code_of(&status.term(0).await), Some(KillProcessErrorCode::InvalidPid));
    assert!(!status.kill(f64::NAN, None).await.is_ok());
    assert_eq!(code_of(&status.term(process::pid()).await), Some(KillProcessErrorCode::ProcessProtected));
    // pid 1 is init: outside the tree AND below the pid floor.
    assert!(!status.term(1).await.is_ok());

    // A live process OUTSIDE the tree: `sh` exits immediately, so its backgrounded sleep is reparented away from this process, but it still
    // runs as our user, who could `kill` it from any terminal tab, so the guard lets it through.
    let (pids, gone) = orphaned("sleep 30 & echo $!", unmarked_env()).await;
    let _orphans = Doomed(pids.clone());
    let [orphan] = pids[..] else { panic!("one orphan: {pids:?}") };
    assert_eq!(killed_by(&status.term(orphan).await), 1, "our own user's orphan is a target");
    all_gone(gone, "the orphaned sleep exiting").await;

    // Another user's process is never one: refused before anything is signalled.
    if let Some(foreign) = foreign_pid().await {
        assert_eq!(code_of(&status.term(foreign).await), Some(KillProcessErrorCode::ProcessNotManaged));
    }

    // A child of this test process IS in the tree (its pid is a root). The backgrounded sleep is the interesting one: killing the shell
    // orphans it, so it only dies if the whole subtree was signalled before any parent exited.
    let victim = shell(r#"sleep 30 & a=$!; sleep 30 & b=$!; printf "%s %s\n" "$a" "$b"; wait"#);
    let (exited, gone) = (victim.exited(), closed(&victim));
    let mut subtree = announced(&victim).await;
    assert_eq!(subtree.len(), 2, "the shell announced both children after spawning them");
    subtree.push(pid_of(&victim));
    let _subtree = Doomed(subtree);
    let result = status.term(pid_of(&victim)).await;
    assert!(killed_by(&result) >= 2, "the victim subtree should be signalled: {result:?}");
    exited.await.expect("an exit");
    // Both sleeps inherit stdout: closure proves no descendant still holds it.
    all_gone(gone, "the entire selected subtree exiting").await;
}

/// "kill() sends SIGKILL when asked, ending a process SIGTERM cannot, and refuses any other signal"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn kill_sends_sigkill_when_asked_and_refuses_any_other_signal() {
    let status = service();
    // The shell announces itself only once its trap is in place; the sleeps it runs inherit the ignored SIGTERM, so nothing in the subtree
    // dies of one.
    let stubborn = shell(r#"trap "" TERM; echo ready; while :; do sleep 1; done"#);
    let pid = pid_of(&stubborn);
    let _doomed = Doomed(vec![pid]);
    let exited = stubborn.exited();
    stubborn.stdout().once_data().await.expect("it is ready");

    let refused = status.kill(pid as f64, Some(&"SIGSTOP".into())).await;
    assert_eq!(code_of(&refused), Some(KillProcessErrorCode::InvalidSignal));

    let signal_of = |result: KillResult| match result {
        KillResult::Killed { signal, .. } => Some(signal),
        KillResult::Refused { .. } => None,
    };
    assert_eq!(signal_of(status.term(pid).await), Some(KillProcessSignal::Sigterm), "SIGTERM stays the default");
    assert!(alive(pid), "the shell ignores SIGTERM");

    assert_eq!(signal_of(status.kill(pid as f64, Some(&"SIGKILL".into())).await), Some(KillProcessSignal::Sigkill));
    let ExitStatus { signal, .. } = all_gone(exited, "the SIGTERM-proof shell exiting").await;
    assert_eq!(signal, Some(SIGKILL));
}

/// "a process carrying the agent host's launch marker is managed even as an orphan: listed, labelled, killable"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_marked_orphan_is_managed_listed_labelled_and_killable() {
    // What a provider CLI leaves behind when it dies with the host: a shell in a session of its own, with two children, reparented away from
    // every root; only its environment still says whose it is.
    let mut env = unmarked_env();
    env.insert(AGENT_LAUNCH_ENV_VAR.into(), rt::crypto::random_uuid());
    env.insert("ORQUESTER_SESSION_ID".into(), "chat-1".into());
    let (pids, gone) = orphaned(r#"setsid sh -c 'sleep 30 & a=$!; sleep 30 & b=$!; echo "$$ $a $b"; wait' &"#, env).await;
    let _doomed = Doomed(pids.clone());
    let [orphan, children @ ..] = &pids[..] else { panic!("no orphan") };
    assert_eq!(children.len(), 2, "the orphan started its two sleeps");
    let ppid = parse_proc_status(&read_text_file(&format!("/proc/{orphan}/status")).await.unwrap()).unwrap().ppid;
    let adopter = read_text_file(&format!("/proc/{ppid}/comm")).await.unwrap();
    if ppid != 1 && adopter.trim() != "systemd" {
        eprintln!("skipped: this host's orphans are adopted by a subreaper the scan does not know ({})", adopter.trim());
        return;
    }
    let status = service_knowing("chat-1");
    let listed = status.processes(SystemProcessesScope::Tree).await.processes;
    let root = row(&listed, *orphan).expect("the marked orphan is listed");
    assert_eq!(root.session_id.as_deref(), Some("chat-1"), "labelled with the chat its launch belongs to");
    for child in children {
        let sleep = row(&listed, *child).expect("and so is what it started");
        assert_eq!(sleep.session_id.as_deref(), Some("chat-1"));
    }

    let result = status.term(*orphan).await;
    assert!(result.is_ok(), "managed: the kill guard lets it through");
    // `killed` counts signals actually sent: the shell may exit on its own once its foreground sleep dies, so only the two sleeps are
    // guaranteed.
    assert!(killed_by(&result) >= 2, "the orphan's subtree is signalled");
    all_gone(gone, "the orphan and its two sleeps exiting after the kill").await;
}

/// "a marked orphan the user's own service manager adopted is managed"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_marked_orphan_the_users_service_manager_adopted_is_managed() {
    // A shell that goes by the name and arguments of `systemd --user`, with a marked child of its own, looks to the scan like the manager and
    // an orphan. The marked shell announces the pids itself: it carries its marker by then.
    let dir = temp_dir("orq-user-manager-");
    std::os::unix::fs::symlink("/bin/sh", dir.join("systemd")).unwrap();
    let mut env = unmarked_env();
    env.insert("MANAGER".into(), dir.join("systemd"));
    let script = format!(
        r#"setsid "$MANAGER" -c '{AGENT_LAUNCH_ENV_VAR}={} ORQUESTER_SESSION_ID=chat-1 sh -c "sleep 30 & echo \$PPID \$\$ \$!; wait" & wait' --user &"#,
        rt::crypto::random_uuid()
    );
    let (pids, gone) = orphaned(&script, env).await;
    let doomed = Doomed(pids.clone());
    let listed = service_knowing("chat-1").processes(SystemProcessesScope::Host).await.processes;
    let [manager, marked, _] = pids[..] else { panic!("three pids: {pids:?}") };
    let orphan = row(&listed, marked).expect("the marked orphan");
    assert_eq!(orphan.managed, Some(true));
    assert_eq!(orphan.session_id.as_deref(), Some("chat-1"));
    assert_eq!(row(&listed, manager).expect("the manager").managed, Some(false), "the manager itself is not Orquester's");
    drop(doomed);
    all_gone(gone, "the test's own processes exiting").await;
}

/// "a marked process whose parent still runs outside every root is no orphan: listed unmanaged, stoppable as our user's"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_marked_process_with_a_live_parent_outside_every_root_is_no_orphan() {
    // Only a process init or the user's service manager adopted, or whose parent is gone, is what a provider CLI left behind; what such an
    // orphan started comes with it, as a descendant. A marked process whose parent is alive and none of ours (here an unmarked shell that set
    // the marker on its child by hand) is that parent's, and no marker makes it ours.
    let script = format!(
        r#"setsid sh -c '{AGENT_LAUNCH_ENV_VAR}={} ORQUESTER_SESSION_ID=chat-1 sleep 30 & echo "$$ $!"; wait' &"#,
        rt::crypto::random_uuid()
    );
    let (pids, gone) = orphaned(&script, unmarked_env()).await;
    let doomed = Doomed(pids.clone());
    let listed = service_knowing("chat-1").processes(SystemProcessesScope::Host).await.processes;
    let [parent, marked] = pids[..] else { panic!("two pids: {pids:?}") };
    for (pid, which) in [(marked, "the marked child"), (parent, "its unmarked parent")] {
        let row = row(&listed, pid).expect(which);
        assert_eq!(row.managed, Some(false), "{which} is not Orquester's");
        assert_eq!(row.stoppable, Some(true), "but {which} runs as our user, so Stop is offered");
    }
    drop(doomed);
    all_gone(gone, "the test's own processes exiting").await;
}

/// "kill() refuses when the system lets it signal nothing, instead of reporting an exited process"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn kill_refuses_when_the_system_lets_it_signal_nothing() {
    if process::getuid() == 0 {
        // Root may signal every process: the test runs again as nobody, beside a childless process of root's.
        let foreign = sleeper();
        let _doomed = Doomed(vec![pid_of(&foreign)]);
        let name = format!("{}::kill_refuses_when_the_system_lets_it_signal_nothing", module_path!().split_once("::").unwrap().1);
        let path = rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned());
        let env = Some(Env::from([("PATH".to_owned(), path)]));
        let options = process::ExecFileOptions { uid: Some(65534), gid: Some(65534), cwd: Some("/".to_owned()), env, ..Default::default() };
        let ran = process::exec_file("/proc/self/exe", &["--exact", &name], options).await.unwrap();
        assert!(ran.stdout.contains("1 passed"), "{}", ran.stdout);
        return;
    }
    // A childless process this user may not signal (the probe answers EPERM), put in the tree as an extra root. A container can have none.
    let listed = service().processes(SystemProcessesScope::Host).await.processes;
    let denied = |pid: i64| process::kill(pid, Signal::NONE).is_err_and(|error| error.code() == Some("EPERM"));
    let Some(foreign) = listed.iter().map(|row| row.pid).find(|&pid| pid > 1 && denied(pid) && listed.iter().all(|row| row.ppid != pid)) else {
        return;
    };
    let rooted = SystemStatusOptions { extra_root_pids: Some(Rc::new(move || Ok(vec![foreign]))), ..options() };
    assert_eq!(code_of(&SystemStatusService::new(rooted).term(foreign).await), Some(KillProcessErrorCode::ProcessNotManaged));
}

/// "kill() refuses a protectedPids entry and every process it runs under"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn kill_refuses_a_protected_pid_and_every_process_it_runs_under() {
    let guarded = sleeper();
    let guarded_gone = guarded.exited();
    let parent = shell(r#"sleep 30 & child=$!; printf '%s\n' "$child"; wait "$child""#);
    let parent_gone = parent.exited();
    let (guarded, parent_pid) = (pid_of(&guarded), pid_of(&parent));
    let mut doomed = Doomed(vec![guarded, parent_pid]);
    let pids = announced(&parent).await;
    let [spared] = pids[..] else { panic!("one child: {pids:?}") };
    doomed.0.push(spared);

    let refused = service_protecting(guarded, None).term(guarded).await;
    assert_eq!(code_of(&refused), Some(KillProcessErrorCode::ProcessProtected));
    assert!(alive(guarded));

    // The parent of a protected pid is refused outright: a subtree kill would orphan the protected process at best.
    let refused = service_protecting(spared, None).term(parent_pid).await;
    assert_eq!(code_of(&refused), Some(KillProcessErrorCode::ProcessProtected));
    assert!(alive(parent_pid) && alive(spared), "a refused kill signalled nothing");

    let failing = SystemStatusOptions { protected_pids: Some(Rc::new(|| Err(Error::new("boom")))), ..options() };
    assert!(SystemStatusService::new(failing).term(guarded).await.is_ok());
    all_gone(guarded_gone, "the unprotected child exiting").await;
    drop(doomed);
    all_gone(parent_gone, "owned children exiting").await;
}

/// "processes() lists only our own tree unless the whole host is asked for"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn processes_lists_only_our_own_tree_unless_the_whole_host_is_asked_for() {
    let status = service();
    let tree = status.processes(SystemProcessesScope::Tree).await.processes;
    assert!(!tree.is_empty());
    assert!(tree.iter().all(|row| row.managed == Some(true)), "an older client offers Stop on every row it gets");
    let host = status.processes(SystemProcessesScope::Host).await.processes;
    assert!(host.len() > tree.len(), "the host has processes that are not ours");
}

/// `performance.timeOrigin`, near enough: when this process began.
fn began_now(started_at: Option<i64>) -> bool {
    let time_origin = now_ms() - (process::uptime() * 1000.0) as i64;
    started_at.is_some_and(|started_at| (started_at - time_origin).abs() < 5_000)
}

/// "processes() lists the whole host, marks our tree managed and tags the daemon and agent host"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn processes_lists_the_whole_host_and_tags_the_daemon_and_agent_host() {
    let child = sleeper();
    let exited = child.exited();
    let pid = pid_of(&child);
    let doomed = Doomed(vec![pid]);
    let status = service_protecting(pid, Some(SystemProcessRole::AgentHost));
    let SystemProcessesResponse { processes, daemon_pid, .. } = status.processes(SystemProcessesScope::Host).await;
    let ours = row(&processes, daemon_pid).expect("this process");
    assert_eq!(ours.role, Some(SystemProcessRole::Daemon));
    assert_eq!(ours.managed, Some(true));
    assert!(ours.state.as_ref().is_some_and(|state| *state != SystemProcessState::Zombie));
    assert!(ours.threads.is_some_and(|threads| threads >= 1));
    assert!(ours.user.as_ref().is_some_and(|user| !user.is_empty()));
    assert!(began_now(ours.started_at), "started_at is when this process began");
    assert_eq!(ours.stoppable, Some(false), "the daemon is never a target");
    if let Some(parent) = row(&processes, process::ppid()) {
        assert_eq!(parent.stoppable, Some(false), "nor is what it runs under");
    }

    let sleeper = row(&processes, pid).expect("the sleep");
    assert_eq!(sleeper.role, Some(SystemProcessRole::AgentHost));
    assert_eq!(sleeper.managed, Some(true));
    assert_eq!(sleeper.stoppable, Some(false), "nor is the agent host");
    assert_eq!(sleeper.cpu_percent, Some(None), "nothing to diff against on the first scan");

    if let Some(init) = row(&processes, 1) {
        assert_eq!(init.managed, Some(false), "init is listed but never ours");
        assert_eq!(init.stoppable, Some(false));
    }
    if let Some(other) = foreign_pid().await.and_then(|foreign| row(&processes, foreign)) {
        assert_eq!(other.stoppable, Some(false), "another user's process is listed read-only");
    }
    assert!(!processes.iter().any(|row| row.pid == 2 || row.ppid == 2), "kernel threads are left out");
    drop(doomed);
    all_gone(exited, "the sleep exiting").await;
}

/// "processDetails() resolves our own exe and cwd, refuses a bad pid and reports a gone one"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn process_details_resolves_our_own_refuses_a_bad_pid_and_reports_a_gone_one() {
    let status = service();
    let ours = status.process_details(process::pid() as f64).await.expect("details");
    assert!(ours.found);
    assert_eq!(ours.exe, Some(process::exec_path()));
    assert_eq!(ours.cwd, process::cwd().ok());
    assert!(ours.open_files.is_some_and(|files| files >= 3), "stdin, stdout and stderr at least");
    assert!(began_now(ours.started_at));

    assert_eq!(status.process_details(0.0).await, None);
    assert_eq!(status.process_details(f64::NAN).await, None);

    let child = child("true", &[], Stdio::Ignore);
    child.exited().await.expect("an exit");
    let gone = status.process_details(pid_of(&child) as f64).await.expect("details");
    assert!(!gone.found);
    assert_eq!(gone.exe, None);
}

/// "resources() reports host rates, load, uptime and identity"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn resources_reports_host_rates_load_uptime_and_identity() {
    let resources = service().resources().await;
    assert!(resources.load_average.is_some());
    assert!(resources.uptime_seconds.is_some_and(|seconds| seconds > 0));
    let host = resources.host.expect("a host");
    assert!(!host.hostname.is_empty());
    assert!(!host.kernel.is_empty());
    // Null in a container without a physical interface / a whole disk, but always reported.
    assert!(resources.network.is_some() && resources.disk_io.is_some());
}

/// Not in TS: a port this process listens on is listed as its own.
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn ports_attributes_a_listening_socket_to_its_process() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a socket");
    let port = i64::from(listener.local_addr().expect("its address").port());
    let ports = service().ports().await.ports;
    let found = ports.iter().find(|row| row.port == port).expect("our port");
    assert_eq!((found.address.as_str(), found.pid), ("127.0.0.1", process::pid()));
}
