//! Port of apps/daemon/src/desktops/windows.test.ts
use super::*;
use crate::desktops::x11::xauth::{MIT_MAGIC_COOKIE, XauthEntry, encode_xauth_entry};

/// parseProcStat reads ppid and pgrp after a comm with spaces and parentheses
#[test]
fn parse_proc_stat_after_an_odd_comm() {
    assert_eq!(parse_proc_stat("4242 (my (odd) app) S 4100 4000 4000 0 -1 4194560 120 0 0 0"), Some(ProcStat { ppid: 4100, pgrp: 4000 }));
    assert_eq!(parse_proc_stat("1 (systemd) S 0 1 1 0 -1"), Some(ProcStat { ppid: 0, pgrp: 1 }));
    assert_eq!(parse_proc_stat("garbage"), None);
    assert_eq!(parse_proc_stat("5 (x) S"), None);
}

/// readProcStat reads this process and returns null for a missing pid
#[test]
fn read_proc_stat_of_this_process() {
    assert_eq!(read_proc_stat(rt::process::pid()).map(|stat| stat.ppid), Some(rt::process::ppid()));
    assert_eq!(read_proc_stat(0x7ffffffe), None);
}

/// A fake process table: (pid, ppid, pgrp).
fn table(entries: &'static [(i64, i64, i64)]) -> impl Fn(i64) -> Option<ProcStat> {
    move |pid| entries.iter().find(|entry| entry.0 == pid).map(|&(_, ppid, pgrp)| ProcStat { ppid, pgrp })
}
fn only(group: i64, app: &'static str) -> impl Fn(i64) -> Option<String> {
    move |pgid| (pgid == group).then(|| app.to_owned())
}

/// appForPid: the process's own group matches
#[test]
fn app_for_pid_own_group() {
    assert_eq!(app_for_pid(500, &only(500, "app1"), &table(&[(500, 400, 500)])).as_deref(), Some("app1"));
}

/// appForPid: walks ancestors whose groups differ (a child that made its own group)
#[test]
fn app_for_pid_walks_ancestors() {
    // app (pgid 300) → shell 310 in group 310 → game 320 in group 320
    let read = table(&[(320, 310, 320), (310, 300, 310), (300, 200, 300), (200, 1, 200)]);
    assert_eq!(app_for_pid(320, &only(300, "app2"), &read).as_deref(), Some("app2"));
}

/// appForPid: unmatched up to pid 1, a vanished process, and a ppid cycle all give null
#[test]
fn app_for_pid_without_a_match() {
    let none = |_: i64| None;
    let any = |_: i64| Some("x".to_owned());
    let read = table(&[(50, 40, 50), (40, 1, 40), (1, 0, 1)]);
    assert_eq!(app_for_pid(50, &none, &read), None);
    assert_eq!(app_for_pid(60, &any, &read), None, "missing /proc entry");
    assert_eq!(app_for_pid(70, &none, &table(&[(70, 71, 70), (71, 70, 71)])), None);
    assert_eq!(app_for_pid(1, &any, &read), None);
}

/// window ids are 0x-prefixed lowercase hex
#[test]
fn window_ids_are_lowercase_hex() {
    assert_eq!(format_window_id(0x40000a), "0x40000a");
    assert_eq!(parse_window_id("0x40000a"), Some(0x40000a));
    assert_eq!(parse_window_id("0x40000A"), Some(0x40000a));
    for bad in ["40000a", "0x", "0x0", "0x123456789", "0xzz", " 0x1"] {
        assert_eq!(parse_window_id(bad), None, "{bad}");
    }
}

/// start rejects when the display is unreachable; actions on unknown windows throw DesktopWindowNotFoundError
#[rt::test]
async fn start_rejects_when_the_display_is_unreachable() {
    let dir = rt::testing::temp_dir("orq-windows-");
    let entry = XauthEntry { family: 0xffff, address: vec![], number: String::new(), name: MIT_MAGIC_COOKIE.into(), data: vec![1; 16] };
    let options = |xauthority_path: String| DesktopWindowTrackerOptions {
        // Display numbers are 16-bit in practice; nothing listens at this one.
        display: 65_432,
        xauthority_path,
        app_for_pgid: Rc::new(|_| None),
        remote: None,
    };
    let tracker = DesktopWindowTracker::new(options(dir.write("Xauthority", encode_xauth_entry(&entry))));
    assert!(tracker.start().await.is_err());
    assert_eq!(tracker.snapshot(), DesktopWindowSnapshot { windows: vec![], active_window_id: None });
    for (id, action) in [("0x400001", DesktopWindowAction::Close), ("nope", DesktopWindowAction::Activate)] {
        assert!(tracker.action(id, action).await.unwrap_err().is::<DesktopWindowNotFoundError>());
    }
    tracker.stop();

    let missing_auth = DesktopWindowTracker::new(options(dir.join("missing")));
    assert!(missing_auth.start().await.unwrap_err().message().contains("ENOENT"));
}
