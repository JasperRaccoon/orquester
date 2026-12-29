//! Port of apps/daemon/src/desktops/windows.test.ts
use super::*;
use crate::desktops::x11::protocol::{longs, opcode, u32_at};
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
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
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

// Rust only: the remote (VM) half of the tracker, against an in-memory X server.

const TITLE: &str = "in a VM";
const WINDOW: u32 = 0x40000a;
const PID: u32 = 700;

/// A VM's display with one window: [`WINDOW`], owned by [`PID`].
#[derive(Default)]
struct FakeVm {
    /// The streams the tracker opened.
    streams: RefCell<Vec<Duplex>>,
    /// GetGeometry requests for [`WINDOW`].
    geometry_reads: Cell<usize>,
    /// So many connections end right after their answer to the last read of the initial state…
    dropped: usize,
    /// … and the next this many cannot be opened.
    refused: Cell<usize>,
    /// How many times `/proc` cannot be read yet.
    failing_chains: Cell<usize>,
}
/// Where [`Atoms`] has them: InternAtom answers 100, 101, … in the order asked.
const FIRST_ATOM: u32 = 100;
const ACTIVE_WINDOW: u32 = FIRST_ATOM + 1;

impl FakeVm {
    fn serve(self: &Rc<Self>) -> Duplex {
        let (vm, dropped) = (self.clone(), self.streams.borrow().len() < self.dropped);
        let stream: Rc<RefCell<Option<Duplex>>> = Rc::default();
        let (server, sequence, atoms) = (stream.clone(), Cell::new(-1), Cell::new(FIRST_ATOM));
        let duplex = Duplex::new(rt::stream::DuplexOptions::new().read(|_, _| {}).write(move |_, request, done| {
            done.ok();
            sequence.set(sequence.get() + 1);
            let Some(stream) = server.borrow().clone() else { return };
            let answer = if sequence.get() == 0 { Some(setup()) } else { vm.answer(&request, sequence.get() as u16, &atoms) };
            let last = dropped && request[0] == opcode::GET_PROPERTY && u32_at(&request, 8) == ACTIVE_WINDOW;
            rt::next_tick(move || {
                if let Some(answer) = answer {
                    stream.push(answer);
                }
                if last {
                    stream.destroy();
                }
            });
        }));
        *stream.borrow_mut() = Some(duplex.clone());
        self.streams.borrow_mut().push(duplex.clone());
        duplex
    }
    fn answer(&self, request: &[u8], sequence: u16, atoms: &Cell<u32>) -> Option<Vec<u8>> {
        let property = |r#type: u32, format: u8, value: &[u8]| (vec![r#type, 0, value.len() as u32 * 8 / u32::from(format)], format, value.to_vec());
        let (fields, byte1, mut extra) = match request[0] {
            opcode::CHANGE_WINDOW_ATTRIBUTES | opcode::CREATE_WINDOW | opcode::SEND_EVENT => return None,
            opcode::INTERN_ATOM => (vec![atoms.replace(atoms.get() + 1)], 0, vec![]),
            opcode::GET_GEOMETRY => {
                if u32_at(request, 4) == WINDOW {
                    self.geometry_reads.set(self.geometry_reads.get() + 1);
                }
                (vec![0x1e5, 0, 800 | 600 << 16], 24, vec![])
            }
            opcode::GET_PROPERTY => match u32_at(request, 8) {
                FIRST_ATOM => property(predefined_atom::WINDOW, 32, &WINDOW.to_le_bytes()),
                ACTIVE_WINDOW => property(predefined_atom::WINDOW, 32, &WINDOW.to_le_bytes()),
                predefined_atom::WM_NAME => property(predefined_atom::STRING, 8, TITLE.as_bytes()),
                atom if atom == FIRST_ATOM + 8 => property(predefined_atom::CARDINAL, 32, &PID.to_le_bytes()),
                _ => (vec![], 0, vec![]),
            },
            _ => (vec![], 0, vec![]),
        };
        extra.resize(extra.len().next_multiple_of(4), 0);
        let [low, high] = sequence.to_le_bytes();
        let mut reply = [vec![1, byte1, low, high], longs(&[extra.len() as u32 / 4]), longs(&fields)].concat();
        reply.resize(32, 0);
        reply.extend(extra);
        Some(reply)
    }
}
/// Ids from 0x200000, one 1024×768 screen, no pixmap formats and no vendor.
fn setup() -> Vec<u8> {
    let mut setup = [vec![1, 0, 11, 0, 0, 0, 18, 0], vec![0; 72]].concat();
    setup[12..20].copy_from_slice(&longs(&[0x200000, 0x1fffff]));
    setup[28] = 1;
    setup[40..44].copy_from_slice(&longs(&[0x1e5]));
    setup
}
#[async_trait(?Send)]
impl DesktopWindowTrackerRemote for Rc<FakeVm> {
    async fn connect(&self) -> Result<Duplex> {
        if self.streams.borrow().len() == self.dropped && self.refused.get() > 0 {
            self.refused.set(self.refused.get() - 1);
            return Err(Error::new("no link"));
        }
        Ok(self.serve())
    }
    async fn read_authority(&self) -> Result<Vec<u8>> {
        Ok(vec![])
    }
    async fn proc_chain(&self, pid: i64) -> Result<Vec<ProcStat>> {
        assert_eq!(pid, i64::from(PID));
        if self.failing_chains.get() > 0 {
            self.failing_chains.set(self.failing_chains.get() - 1);
            return Err(Error::new("the link blipped"));
        }
        Ok(vec![ProcStat { ppid: 600, pgrp: 700 }, ProcStat { ppid: 1, pgrp: 600 }])
    }
}
fn remote_tracker(vm: &Rc<FakeVm>) -> Rc<DesktopWindowTracker> {
    DesktopWindowTracker::new(DesktopWindowTrackerOptions {
        display: 1,
        xauthority_path: "/nonexistent".into(),
        app_for_pgid: Rc::new(only(600, "app")),
        remote: Some(Rc::new(vm.clone())),
    })
}
fn next_change(tracker: &DesktopWindowTracker) -> Promise<DesktopWindowSnapshot> {
    let done = rt::Deferred::new();
    let promise = done.promise();
    tracker.events().change.once(move |snapshot| {
        done.resolve(snapshot.clone());
    });
    promise
}

/// A chain the VM could not give is asked for again; a burst of ConfigureNotify reads the bounds once.
#[rt::test(paused)]
async fn a_remote_display_maps_apps_and_coalesces_moves() {
    let vm = Rc::new(FakeVm { failing_chains: Cell::new(1), ..Default::default() });
    let tracker = remote_tracker(&vm);
    tracker.start().await.unwrap();
    let snapshot = tracker.snapshot();
    let bounds = Some(DesktopRect { x: 0, y: 0, width: 800, height: 600 });
    let expected = DesktopWindow { id: "0x40000a".into(), title: TITLE.into(), app_id: None, wm_class: None, maximized: false, bounds };
    assert_eq!(snapshot, DesktopWindowSnapshot { windows: vec![expected.clone()], active_window_id: Some("0x40000a".into()) });

    let changed = next_change(&tracker);
    tracker.refresh_apps();
    assert_eq!(changed.await.windows, [DesktopWindow { app_id: Some("app".into()), ..expected }]);

    vm.geometry_reads.set(0);
    let mut moved = [vec![22, 0, 0, 0], longs(&[WINDOW, WINDOW])].concat();
    moved.resize(32, 0);
    let stream = vm.streams.borrow()[0].clone();
    stream.push(moved.repeat(20));
    rt::time::sleep(100).await;
    assert_eq!(vm.geometry_reads.get(), 1);
    // A later one reads them again.
    stream.push(moved);
    rt::time::sleep(100).await;
    assert_eq!(vm.geometry_reads.get(), 2);
    tracker.stop();
}

/// A connection that ends right behind the last answer of the initial read is a lost one: it is opened again, also when that
/// was a reconnect and the next attempt fails.
#[rt::test(paused)]
async fn a_connection_lost_right_after_the_initial_read_is_reopened() {
    let vm = Rc::new(FakeVm { dropped: 2, refused: Cell::new(1), ..Default::default() });
    let tracker = remote_tracker(&vm);
    tracker.start().await.unwrap();
    rt::time::sleep(5_000).await;
    assert_eq!(vm.streams.borrow().len(), 3);
    assert!(!vm.streams.borrow()[2].destroyed());
    tracker.action("0x40000a", DesktopWindowAction::Close).await.unwrap();
    tracker.stop();
}

/// A caller that stops waiting for the window manager leaves no listener on the connection.
#[rt::test(paused)]
async fn a_dropped_wait_for_the_window_manager_leaves_no_listener() {
    let tracker = remote_tracker(&Rc::default());
    tracker.start().await.unwrap();
    let conn = tracker.session.borrow().as_ref().unwrap().conn.clone();
    let listeners = || (conn.events.event.listener_count(), conn.events.close.listener_count());
    let before = listeners();
    // This server never answers the question.
    let mut waiting = Box::pin(tracker.window_manager());
    assert!(rt::time::timeout(1_000, &mut waiting).await.is_none());
    assert_eq!(listeners(), (before.0 + 1, before.1 + 1));
    drop(waiting);
    assert_eq!(listeners(), before);
    tracker.stop();
}
