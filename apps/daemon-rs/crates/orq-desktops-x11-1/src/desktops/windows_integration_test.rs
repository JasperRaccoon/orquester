//! Port of apps/daemon/src/desktops/windows.integration.test.ts
//!
//! The window tracker and the raw X11 client against a real Xvnc + Openbox, with xterm as the app. Skipped when Xvnc, openbox
//! or xterm is missing. No sleeps: every wait is an X event, a tracker event or a process event, bounded by a timeout. The TS
//! tests share one server and run in order; here each brings up its own, as Rust runs them at the same time.
use super::*;
use crate::desktops::x11::connection::X11SetupError;
use crate::desktops::x11::protocol::XAuthData;
use crate::desktops::x11::xauth::{MIT_MAGIC_COOKIE, XauthEntry, encode_xauth_entry};
use rt::events::Subscription;
use rt::fs::{MkdirOptions, WriteFileOptions, constants, sync};
use rt::process::{ChildProcess, SIGKILL, SIGTERM, SpawnOptions, Stdio, spawn};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env, path};

const WAIT_MS: i64 = 15_000;

fn on_path(name: &str) -> bool {
    let dirs = rt::env::get("PATH").unwrap_or_default();
    dirs.split(path::DELIMITER).any(|dir| sync::access(&path::join(&[dir, name]), constants::X_OK).is_ok())
}

/// The value `ready()` returns once there is one, re-checked whenever `subscribe` calls back.
async fn wait_until<T: Clone + 'static>(subscribe: impl FnOnce(Rc<dyn Fn()>) -> Vec<Subscription>, ready: impl Fn() -> Option<T> + 'static, label: &str) -> T {
    let done = Deferred::new();
    let found = done.promise();
    let check: Rc<dyn Fn()> = Rc::new(move || {
        if let Some(value) = ready() {
            done.resolve(value);
        }
    });
    let subscriptions = subscribe(check.clone());
    check();
    let value = rt::time::timeout(WAIT_MS, found).await;
    subscriptions.iter().for_each(Subscription::off);
    value.unwrap_or_else(|| panic!("timed out waiting for {label}"))
}

/// A snapshot that fits and that the tracker has told: one still behind its debounce could change back untold, and the next wait
/// would then hear nothing.
async fn wait_for_snapshot(tracker: &Rc<DesktopWindowTracker>, predicate: impl Fn(&DesktopWindowSnapshot) -> bool + 'static, label: &str) -> DesktopWindowSnapshot {
    let watched = tracker.clone();
    let subscribe = |check: Rc<dyn Fn()>| vec![tracker.events().change.on(move |_| check())];
    let told = move |snapshot: &DesktopWindowSnapshot| predicate(snapshot) && *watched.last_emitted.borrow() == json::stringify(snapshot);
    let watched = tracker.clone();
    wait_until(subscribe, move || Some(watched.snapshot()).filter(|snapshot| told(snapshot)), label).await
}

/// The emitter's next event, listening from now on.
fn next_event<T: Clone + 'static>(emitter: &Emitter<T>) -> Promise<T> {
    let done = Deferred::new();
    let promise = done.promise();
    emitter.once(move |value| {
        done.resolve(value.clone());
    });
    promise
}
async fn within<T: Clone>(event: Promise<T>, label: &str) -> T {
    rt::time::timeout(WAIT_MS, event).await.unwrap_or_else(|| panic!("timed out waiting for {label}"))
}

async fn exited(child: &ChildProcess) -> Option<i64> {
    if child.is_running() {
        child.exited().await.unwrap();
    }
    child.exit_code()
}

fn signal_group(child: &ChildProcess, signal: rt::process::Signal) -> bool {
    child.is_running() && child.pid.is_some_and(|pid| rt::process::kill(-pid, signal).is_ok())
}
/// Terminate a detached child's whole process group and wait for the child itself to exit.
async fn kill_group(child: &ChildProcess) {
    if signal_group(child, SIGTERM) {
        let stubborn = child.clone();
        let timer = set_timeout(5_000, move || {
            signal_group(&stubborn, SIGKILL);
        });
        exited(child).await;
        timer.clear();
    }
}

/// A display with Openbox, and a raw connection to it. Its processes get a SIGTERM when a failing test drops it.
struct World {
    dir: TempDir,
    cookie: Vec<u8>,
    display: i64,
    env: Env,
    xvnc: ChildProcess,
    clients: RefCell<Vec<ChildProcess>>,
    probe: Rc<X11Connection>,
    apps: Rc<RefCell<IndexMap<i64, String>>>,
}
impl Drop for World {
    fn drop(&mut self) {
        for child in self.clients.borrow().iter().chain([&self.xvnc]) {
            signal_group(child, SIGTERM);
        }
    }
}

/// `None` when a program is missing.
async fn world() -> Option<World> {
    let missing: Vec<_> = ["Xvnc", "openbox", "xterm"].into_iter().filter(|name| !on_path(name)).collect();
    if !missing.is_empty() {
        eprintln!("skipped: missing {}", missing.join(", "));
        return None;
    }
    let dir = temp_dir("orq-x11-");
    let xauthority = dir.join("Xauthority");
    let cookie = rt::crypto::random_bytes(16);
    let entry = XauthEntry { family: 0xffff, address: vec![], number: String::new(), name: MIT_MAGIC_COOKIE.into(), data: cookie.clone() };
    sync::write_file_with(&xauthority, encode_xauth_entry(&entry), WriteFileOptions { mode: 0o600, ..Default::default() }).unwrap();
    sync::mkdir(&dir.join("config"), MkdirOptions { mode: 0o700, ..Default::default() }).unwrap();

    let path = rt::env::get("PATH").unwrap_or_default();
    let mut env = Env::from([("PATH".to_owned(), path), ("HOME".to_owned(), dir.to_string())]);
    let socket = dir.join("vnc.sock");
    #[rustfmt::skip]
    let args = [
        "-displayfd", "3", "-auth", &xauthority, "-rfbunixpath", &socket, "-rfbunixmode", "0600", "-rfbport", "-1",
        "-SecurityTypes", "None", "-nolisten", "tcp", "-geometry", "1024x768", "-depth", "24",
    ];
    let stdio = [Stdio::Ignore, Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into();
    let xvnc = spawn("Xvnc", &args, SpawnOptions { env: Some(env.clone()), detached: true, stdio, ..Default::default() }).unwrap();
    let stderr: Rc<RefCell<String>> = Rc::default();
    let log = stderr.clone();
    xvnc.stderr().on_data(move |chunk| log.borrow_mut().push_str(&to_utf8(chunk)));
    let written: Rc<RefCell<String>> = Rc::default();
    let (data, exit, read) = (written.clone(), written.clone(), written);
    let subscribe = |check: Rc<dyn Fn()>| {
        let exited = check.clone();
        let on_data = xvnc.stdio[3].as_ref().unwrap().on_data(move |chunk| {
            data.borrow_mut().push_str(&to_utf8(chunk));
            check();
        });
        let on_exit = xvnc.on_exit(move |_, _| {
            exit.borrow_mut().push_str("\nexit");
            exited();
        });
        vec![on_data, on_exit]
    };
    let ready = move || {
        let written = read.borrow();
        assert!(!written.ends_with("exit"), "Xvnc exited before reporting a display: {}", stderr.borrow());
        written.split_once('\n').and_then(|(number, _)| number.parse::<i64>().ok())
    };
    let display = wait_until(subscribe, ready, "Xvnc -displayfd").await;

    env.extend([
        ("DISPLAY".to_owned(), format!(":{display}")),
        ("XAUTHORITY".to_owned(), xauthority),
        ("XDG_CONFIG_HOME".to_owned(), dir.join("config")),
        ("XDG_CACHE_HOME".to_owned(), dir.join("cache")),
        ("XDG_DATA_HOME".to_owned(), dir.join("data")),
    ]);
    let auth = Some(XAuthData { name: MIT_MAGIC_COOKIE.into(), data: cookie.clone() });
    let probe = X11Connection::connect(X11ConnectOptions { path: x11_socket_path(display), auth, timeout_ms: None }).await.unwrap();
    let world = World { dir, cookie, display, env, xvnc, clients: RefCell::default(), probe: probe.clone(), apps: Rc::default() };

    // Openbox is up once it answers: the tracker's own wait, started before it (TS's test waits for _NET_SUPPORTING_WM_CHECK).
    let (tracker, _) = world.tracker(1_000);
    tracker.start().await.unwrap();
    let managed = rt::spawn({
        let tracker = tracker.clone();
        async move { tracker.window_manager().await }
    });
    probe.sync().await.unwrap();
    assert!(managed.peek().is_none(), "nothing manages the display yet");
    world.start("openbox", &[]);
    rt::time::timeout(10_000, managed).await.expect("openbox to manage the display").unwrap();
    tracker.stop();
    Some(world)
}

impl World {
    fn start(&self, file: &str, args: &[&str]) -> ChildProcess {
        let options = SpawnOptions { env: Some(self.env.clone()), detached: true, stdio: Stdio::Ignore.into(), ..Default::default() };
        let child = spawn(file, args, options).unwrap();
        self.clients.borrow_mut().push(child.clone());
        child
    }
    fn start_xterm(&self, title: &str, app_id: &str) -> ChildProcess {
        let child = self.start("xterm", &["-title", title, "-e", "cat"]);
        // detached ⇒ setsid ⇒ the xterm is its own process-group leader.
        self.apps.borrow_mut().insert(child.pid.unwrap(), app_id.into());
        child
    }
    /// A tracker with a short reconnect backoff, and the connections it opened.
    fn tracker(&self, give_up_ms: i64) -> (Rc<DesktopWindowTracker>, Rc<RefCell<Vec<Rc<X11Connection>>>>) {
        let connections: Rc<RefCell<Vec<_>>> = Rc::default();
        let (opened, apps) = (connections.clone(), self.apps.clone());
        let open_connection: OpenConnection = Rc::new(move |tracker| {
            let opened = opened.clone();
            Box::pin(async move {
                let conn = tracker.open_connection().await?;
                opened.borrow_mut().push(conn.clone());
                Ok(conn)
            })
        });
        let options = DesktopWindowTrackerOptions {
            display: self.display,
            xauthority_path: self.dir.join("Xauthority"),
            app_for_pgid: Rc::new(move |pgid| apps.borrow().get(&pgid).cloned()),
            remote: None,
        };
        let tuning = DesktopWindowTrackerTuning {
            reconnect_initial_ms: 10,
            reconnect_max_ms: 100,
            reconnect_give_up_ms: give_up_ms,
            open_connection: Some(open_connection),
        };
        (DesktopWindowTracker::with_tuning(options, tuning), connections)
    }
    /// Asks the window manager, as a pager does.
    async fn ask_wm(&self, window: &str, message: &str, data: &[u32]) {
        let r#type = self.probe.intern_atom(message, false).await.unwrap();
        let message = encode_client_message(parse_window_id(window).unwrap(), r#type, data).unwrap();
        self.probe.send_event(false, self.probe.root(), CLIENT_MESSAGE_MASK, &message).await.unwrap();
    }
    async fn end(self) {
        self.probe.close();
        let clients = self.clients.borrow().clone();
        for client in clients.iter().rev() {
            kill_group(client).await;
        }
        kill_group(&self.xvnc).await;
    }
}

fn window_of<'s>(snapshot: &'s DesktopWindowSnapshot, app_id: &str) -> Option<&'s DesktopWindow> {
    snapshot.windows.iter().find(|w| w.app_id.as_deref() == Some(app_id))
}
fn window<'s>(snapshot: &'s DesktopWindowSnapshot, id: &str) -> Option<&'s DesktopWindow> {
    snapshot.windows.iter().find(|w| w.id == id)
}
fn is_maximized(id: &str, maximized: bool) -> impl Fn(&DesktopWindowSnapshot) -> bool + 'static {
    let id = id.to_owned();
    move |s| window(s, &id).is_some_and(|w| w.maximized == maximized)
}

/// A started tracker on a display with the xterm windows of `app1` and `app2`.
struct TwoXterms {
    world: World,
    tracker: Rc<DesktopWindowTracker>,
    connections: Rc<RefCell<Vec<Rc<X11Connection>>>>,
    snapshot: DesktopWindowSnapshot,
    first: String,
    second: String,
    first_xterm: ChildProcess,
}
async fn two_xterms() -> Option<TwoXterms> {
    let world = world().await?;
    let (tracker, connections) = world.tracker(30_000);
    tracker.start().await.unwrap();
    assert_eq!(tracker.snapshot().windows, []);
    let first_xterm = world.start_xterm("orq-one", "app1");
    world.start_xterm("orq-two", "app2");
    let both = |s: &DesktopWindowSnapshot| window_of(s, "app1").is_some() && window_of(s, "app2").is_some();
    let snapshot = wait_for_snapshot(&tracker, both, "both xterm windows").await;
    let id = |app: &str| window_of(&snapshot, app).unwrap().id.clone();
    Some(TwoXterms { first: id("app1"), second: id("app2"), world, tracker, connections, snapshot, first_xterm })
}
impl TwoXterms {
    async fn end(self) {
        self.tracker.stop();
        self.world.end().await;
    }
}

/// the server refuses connections without the cookie or with a wrong one
#[rt::test]
async fn the_server_refuses_a_missing_or_wrong_cookie() {
    let Some(world) = world().await else { return };
    let wrong = XAuthData { name: MIT_MAGIC_COOKIE.into(), data: rt::crypto::random_bytes(16) };
    assert_ne!(wrong.data, world.cookie);
    for auth in [None, Some(wrong)] {
        let refused = X11Connection::connect(X11ConnectOptions { path: x11_socket_path(world.display), auth, timeout_ms: None }).await;
        assert!(refused.err().unwrap().is::<X11SetupError>());
    }
    world.end().await;
}

/// Not in TS: a window mapped as soon as the window manager answers is managed. Openbox, only said to be there, would leave it out.
#[rt::test]
async fn a_window_is_managed_as_soon_as_the_window_manager_answers() {
    let Some(world) = world().await else { return };
    let id = world.probe.allocate_id().unwrap();
    let rect = DesktopRect { x: 10, y: 10, width: 200, height: 100 };
    let create = encode_create_window(id, world.probe.root(), &rect, window_class::INPUT_OUTPUT, &CreateWindowValues::default()).unwrap();
    world.probe.request_void(create).await.unwrap();
    let map_window: Vec<u8> = [&[8, 0, 2, 0], &id.to_le_bytes()[..]].concat();
    world.probe.request_void(map_window).await.unwrap();
    let (tracker, _) = world.tracker(30_000);
    tracker.start().await.unwrap();
    wait_for_snapshot(&tracker, |s| s.windows.len() == 1, "the window").await;
    tracker.stop();
    world.end().await;
}

/// windows appear with their app, title and class
#[rt::test]
async fn windows_appear_with_their_app_title_and_class() {
    let Some(t) = two_xterms().await else { return };
    let (one, two) = (window_of(&t.snapshot, "app1").unwrap(), window_of(&t.snapshot, "app2").unwrap());
    assert!(rt::re!(r"^0x[0-9a-f]+$").test(&one.id));
    assert_eq!((one.title.as_str(), two.title.as_str()), ("orq-one", "orq-two"));
    assert_eq!(one.wm_class.as_deref(), Some("XTerm"));
    assert!(!one.maximized);
    // The frame, decorations included, is on the 1024×768 screen.
    for w in [one, two] {
        let b = w.bounds.unwrap();
        assert!(b.width > 0 && b.height > 0, "{b:?}");
        assert!(b.x >= 0 && b.y >= 0 && b.x + b.width <= 1024 && b.y + b.height <= 768, "{b:?}");
    }
    // The mapping came from X-Resource: the server knows the window's owning pid.
    let xres = t.world.probe.query_extension(XRES_EXTENSION_NAME).await.unwrap();
    assert!(xres.present);
    assert_eq!(t.world.probe.xres_client_pid(xres.major_opcode, parse_window_id(&t.first).unwrap()).await.unwrap(), t.first_xterm.pid);
    t.end().await;
}

/// moving a window updates its bounds
#[rt::test]
async fn moving_a_window_updates_its_bounds() {
    let Some(t) = two_xterms().await else { return };
    let before = window(&t.tracker.snapshot(), &t.first).unwrap().bounds.unwrap();
    // _NET_MOVERESIZE_WINDOW: x and y given, the frame's top-left (NorthWest gravity), from a pager.
    t.world.ask_wm(&t.first, "_NET_MOVERESIZE_WINDOW", &[(1 << 8) | (1 << 9) | (2 << 12), 100, 120, 0, 0]).await;
    let first = t.first.clone();
    let moved = move |s: &DesktopWindowSnapshot| window(s, &first).and_then(|w| w.bounds).is_some_and(|b| b.x == 100);
    let snapshot = wait_for_snapshot(&t.tracker, moved, "bounds after the move").await;
    assert_eq!(window(&snapshot, &t.first).unwrap().bounds, Some(DesktopRect { x: 100, y: 120, ..before }));
    t.end().await;
}

/// activate switches the active window
#[rt::test]
async fn activate_switches_the_active_window() {
    let Some(t) = two_xterms().await else { return };
    for id in [&t.second, &t.first] {
        t.tracker.action(id, DesktopWindowAction::Activate).await.unwrap();
        let active = id.clone();
        wait_for_snapshot(&t.tracker, move |s| s.active_window_id.as_ref() == Some(&active), "the window active").await;
    }
    t.end().await;
}

/// maximize toggles
#[rt::test]
async fn maximize_toggles() {
    let Some(t) = two_xterms().await else { return };
    for (maximized, label) in [(true, "maximized"), (false, "restored")] {
        t.tracker.action(&t.first, DesktopWindowAction::Maximize).await.unwrap();
        wait_for_snapshot(&t.tracker, is_maximized(&t.first, maximized), label).await;
    }
    t.end().await;
}

/// refreshApps re-resolves the app mapping
#[rt::test]
async fn refresh_apps_re_resolves_the_mapping() {
    let Some(t) = two_xterms().await else { return };
    for app in t.world.apps.borrow_mut().values_mut().filter(|app| *app == "app2") {
        *app = "app2-renamed".into();
    }
    let changed = next_event(&t.tracker.events().change);
    t.tracker.refresh_apps();
    let snapshot = within(changed, "change after refreshApps").await;
    assert_eq!(window(&snapshot, &t.second).unwrap().app_id.as_deref(), Some("app2-renamed"));
    t.end().await;
}

/// reconnects after the connection drops
#[rt::test]
async fn reconnects_after_the_connection_drops() {
    let Some(t) = two_xterms().await else { return };
    let current = t.connections.borrow().last().unwrap().clone();
    current.close();
    // Change state behind the tracker's back; it sees it once it has reconnected and re-read.
    let vert = t.world.probe.intern_atom("_NET_WM_STATE_MAXIMIZED_VERT", false).await.unwrap();
    let horz = t.world.probe.intern_atom("_NET_WM_STATE_MAXIMIZED_HORZ", false).await.unwrap();
    t.world.ask_wm(&t.second, "_NET_WM_STATE", &[2, vert, horz, 2, 0]).await;
    wait_for_snapshot(&t.tracker, is_maximized(&t.second, true), "maximized seen after reconnect").await;
    // Actions work on the new connection.
    t.tracker.action(&t.second, DesktopWindowAction::Maximize).await.unwrap();
    wait_for_snapshot(&t.tracker, is_maximized(&t.second, false), "restored after reconnect").await;
    t.end().await;
}

/// close asks the app to close; the window goes and the app exits
#[rt::test]
async fn close_asks_the_app_to_close() {
    let Some(t) = two_xterms().await else { return };
    t.tracker.action(&t.first, DesktopWindowAction::Close).await.unwrap();
    let first = t.first.clone();
    wait_for_snapshot(&t.tracker, move |s| window(s, &first).is_none(), "window gone").await;
    exited(&t.first_xterm).await;
    assert!(window(&t.tracker.snapshot(), &t.second).is_some());
    t.end().await;
}

/// a root resize emits resize
#[rt::test]
async fn a_root_resize_emits_resize() {
    if !on_path("xrandr") {
        eprintln!("skipped: xrandr missing");
        return;
    }
    let Some(world) = world().await else { return };
    let (tracker, _) = world.tracker(30_000);
    tracker.start().await.unwrap();
    let resized = next_event(&tracker.events().resize);
    let xrandr = world.start("xrandr", &["-s", "800x600"]);
    assert_eq!(exited(&xrandr).await, Some(0));
    assert_eq!(within(resized, "resize event").await, DesktopSize { width: 800, height: 600 });
    tracker.stop();
    world.end().await;
}

/// gives up and emits error when the display is gone for good
#[rt::test]
async fn gives_up_when_the_display_is_gone() {
    let Some(world) = world().await else { return };
    let (doomed, _) = world.tracker(300);
    doomed.start().await.unwrap();
    let failed = next_event(&doomed.events().error);
    kill_group(&world.xvnc).await;
    let error = within(failed, "give-up error").await;
    assert!(error.message().contains("could not reconnect"), "{error}");
    assert_eq!(doomed.snapshot(), DesktopWindowSnapshot { windows: vec![], active_window_id: None });
    doomed.stop();
    world.end().await;
}
