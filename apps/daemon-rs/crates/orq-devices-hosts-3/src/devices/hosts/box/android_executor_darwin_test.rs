//! Port of apps/daemon/src/devices/hosts/box/android-executor-darwin.test.ts.
use super::*;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_devices_1::devices::android::procs::read_proc_stat;
use rt::path::join;
use rt::process::SIGKILL;

// Output captured on an M4 Max (macOS 26.2), user and addresses redacted.
const PS: &str = "    1     0     1 Ss     1:15.41 Sun Nov 22 04:07:38 2026     launchd
25467 25464 25464 S      0:00.00 Sun Nov 22 06:32:17 2026     sshd-session
31002 31001 31001 S    1:02:03.50 Sun Nov 22 06:30:01 2026     qemu-system-aarc
31003 31002 31001 Z      0:00.00 Sun Nov 22 06:30:02 2026     adb
";
const ENVIRON: &str = "/Users/owner/.orquester/devices/android/android-sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64 -avd orq-pixel-9 -no-window -gpu host ANDROID_AVD_HOME=/Users/owner/.orquester/devices/android/avd SHELL=/bin/zsh SSH_CLIENT=192.0.2.10 34912 22 HOME=/Users/owner/.orquester/devices/android/home\n";
const NETSTAT: &str = "Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)
tcp4       0      0  192.168.2.14.52583     198.51.100.7.443       ESTABLISHED
tcp4       0      0  127.0.0.1.21877        127.0.0.1.52590        ESTABLISHED
tcp4       0      0  127.0.0.1.21877        *.*                    LISTEN
tcp46      0      0  *.58143                *.*                    LISTEN
tcp4      24      0  192.168.2.14.65030     203.0.113.5.443        CLOSE_WAIT
udp4       0      0  *.5353                 *.*
";
const VM_STAT: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                              187518.
Pages active:                            631251.
Pages inactive:                         1206682.
Pages speculative:                        26405.
Pages throttled:                              0.
Pages wired down:                        240758.
";

/// reads ps, ps -E, netstat and vm_stat output from a Mac
#[test]
fn reads_ps_environ_netstat_and_vm_stat() {
    let stats = parse_darwin_ps(PS);
    let of = |pid: i64| stats.iter().find(|stat| stat.pid == pid).unwrap();
    let qemu = of(31002);
    assert!(qemu.comm.starts_with("qemu-system"), "what finds and verifies an emulator's QEMU process");
    assert_eq!(qemu.pgrp, 31001);
    assert_eq!(qemu.cpu_ticks, 372_350);
    assert_eq!(qemu.start_ticks, Some(rt::date::utc(2026, 10, 22, 6, 30, 1, 0) / 1000));
    assert_eq!(of(31003).state, "Z");

    let env = parse_darwin_environ(ENVIRON).unwrap();
    assert_eq!(env["ANDROID_AVD_HOME"], "/Users/owner/.orquester/devices/android/avd");
    assert_eq!(env["SSH_CLIENT"], "192.0.2.10 34912 22");
    assert_eq!(env["HOME"], "/Users/owner/.orquester/devices/android/home");
    assert_eq!(parse_darwin_environ(""), None);

    let rows = parse_netstat_tcp(NETSTAT);
    let mut ports: Vec<i64> = rows.iter().filter(|row| row.state == "0A").map(|row| row.local_port).collect();
    ports.sort_unstable();
    assert_eq!(ports, [21877, 58143]);
    assert_eq!(rows.iter().filter(|row| row.state == "01" && row.local_port == 21877).count(), 1);

    assert_eq!(parse_vm_stat(VM_STAT), Some((187_518 + 1_206_682 + 26_405) * 16_384));
    assert_eq!(parse_vm_stat("vm_stat: not found"), None);
}

/// The detached program, killed with its group when the test ends.
struct Killed(i64);
impl Drop for Killed {
    fn drop(&mut self) {
        // It may already be gone.
        let _ = rt::process::kill(-self.0, SIGKILL);
    }
}

/// reads a text file in chunks that split a character
#[rt::test]
async fn reads_a_text_file_in_chunks_that_split_a_character() {
    let dir = rt::testing::temp_dir("orq-darwin-read-");
    let link: Rc<dyn BoxConnection> = local_box_connection(LocalBoxConnectionOptions { box_id: Some("mac1".into()), ..Default::default() });
    // Two-byte characters after a one-byte one: every chunk of an even size ends inside one.
    let text = format!("a{}", "é".repeat(100_000));
    let path = dir.write("log.txt", &text);
    let read = box_darwin_executor(Rc::new(move || Ok(link.clone()))).read_text(&path).await.unwrap();
    assert!(read.as_deref() == Some(text.as_str()));
}

/// starts a detached program in its own session without setsid
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn detached_program_leads_its_own_session() {
    let dir = rt::testing::temp_dir("orq-darwin-exec-");
    let link: Rc<dyn BoxConnection> = local_box_connection(LocalBoxConnectionOptions { box_id: Some("mac1".into()), ..Default::default() });
    let x = box_darwin_executor(Rc::new(move || Ok(link.clone())));
    let log = join(&[&dir, "logs", "child.log"]);
    let node = rt::process::node_path();
    let env = [("PATH".to_owned(), format!("{}:/usr/bin:/bin", join(&[&node, ".."]))), ("HOME".to_owned(), dir.to_string())].into_iter().collect();
    let args = strings(&["-e", r#"console.log("started"); setInterval(() => undefined, 1000)"#]);
    let pid = x.spawn_detached(&node, &args, DetachedSpawn { env, cwd: None, log_path: log.clone() }).await.unwrap();
    let _killed = Killed(pid);
    // It leads its own process group (setsid's effect), so a hang-up of the exec's group never reaches it.
    let stat = read_proc_stat(pid).await.unwrap().expect("the detached program runs");
    assert_eq!(stat.pgrp, pid);
    // The same read through `ps` (the Mac's way; procps takes the same columns).
    let via_ps = x.proc_stat(pid).await.unwrap().unwrap();
    assert_eq!(via_ps.pgrp, pid);
    assert!(via_ps.start_ticks.is_some());
    // Its output goes to the log, made 0600 before it starts.
    assert_eq!(rt::fs::sync::stat(&log).unwrap().mode & 0o777, 0o600);
}
