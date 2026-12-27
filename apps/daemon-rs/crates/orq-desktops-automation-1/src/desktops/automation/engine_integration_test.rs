//! Port of apps/daemon/src/desktops/automation/engine.integration.test.ts
//!
//! The automation engine against a real Xvnc (no window manager). The test's own X clients draw a known pattern, record the key and
//! button events XTEST produces, and play the other side of the clipboard. Skipped when Xvnc is missing. No sleeps: every wait is an
//! X event, a reply or a process event, bounded by a timeout. The TS tests share one server and run in order; here each brings up its
//! own, as Rust runs them at the same time.
use super::*;
use orq_desktops_x11_1::desktops::automation::pixels::pixels_to_rgb;
use orq_desktops_x11_1::desktops::x11::connection::{X11ConnectOptions, x11_socket_path};
use orq_desktops_x11_1::desktops::x11::protocol::{CURRENT_TIME, InputEvent, InputEventType, XAuthData};
use orq_desktops_x11_1::desktops::x11::xauth::{MIT_MAGIC_COOKIE, XauthEntry, encode_xauth_entry};
use rt::fs::{WriteFileOptions, constants, sync};
use rt::process::{ChildProcess, SIGKILL, SIGTERM, Signal, SpawnOptions, Stdio, spawn};
use rt::testing::{TempDir, temp_dir};
use rt::{Env, path};

const WAIT_MS: i64 = 15_000;
const WIDTH: i64 = 1024;
const HEIGHT: i64 = 768;

fn on_path(name: &str) -> bool {
    let dirs = rt::env::get("PATH").unwrap_or_default();
    dirs.split(path::DELIMITER).any(|dir| sync::access(&path::join(&[dir, name]), constants::X_OK).is_ok())
}

/// The first event on `conn`, from now on, that `pick` maps to a value.
fn next_event<T: Clone + 'static>(conn: &X11Connection, pick: impl Fn(&XEvent) -> Option<T> + 'static, label: &'static str) -> impl Future<Output = T> {
    let done = Deferred::new();
    let found = done.promise();
    let subscription = conn.events.event.on(move |event| {
        if let Some(value) = pick(event) {
            done.resolve(value);
        }
    });
    async move {
        let value = rt::time::timeout(WAIT_MS, found).await;
        subscription.off();
        value.unwrap_or_else(|| panic!("timed out waiting for {label}"))
    }
}

fn signal_group(child: &ChildProcess, signal: Signal) -> bool {
    child.is_running() && child.pid.is_some_and(|pid| rt::process::kill(-pid, signal).is_ok())
}

fn map_window(window: u32) -> Vec<u8> {
    [&[8, 0, 2, 0][..], &window.to_le_bytes()].concat()
}
/// SetInputFocus, revert-to Parent.
fn set_input_focus(window: u32) -> Vec<u8> {
    [&[42, 2, 3, 0][..], &window.to_le_bytes(), &[0; 4]].concat()
}

/// The pixel value of an RGB colour in the root visual.
fn pixel_of(conn: &X11Connection, color: [u8; 3]) -> u32 {
    let visual = conn.setup.screens[0].root_visual.as_ref().unwrap();
    let channel = |(mask, value): (u32, u8)| {
        let shift = mask.trailing_zeros();
        ((f64::from(value) * f64::from(mask >> shift) / 255.0).round() as u32) << shift
    };
    [visual.red_mask, visual.green_mask, visual.blue_mask].into_iter().zip(color).map(channel).fold(0, |pixel, bits| pixel | bits)
}

/// Translate a KeyPress as a client would: the keysym at the shifted level when Shift is down (core rules for a lone letter).
fn keysym_of(mapping: &KeyboardMapping, min_keycode: u8, keycode: u8, state: u16) -> u32 {
    let at = usize::from(keycode - min_keycode) * usize::from(mapping.keysyms_per_keycode);
    let first = mapping.keysyms[at];
    let second = match mapping.keysyms.get(at + 1).copied().unwrap_or(0) {
        0 if (0x61..=0x7a).contains(&first) => first - 0x20,
        0 => first,
        second => second,
    };
    if state & 1 != 0 { second } else { first }
}

/// A display and the test's own X client on it: it draws, listens, and plays the other clipboard party. Xvnc gets a SIGTERM when a
/// failing test drops it.
struct World {
    _dir: TempDir,
    xvnc: ChildProcess,
    client: Rc<X11Connection>,
    engine: Rc<dyn DesktopAutomation>,
}
impl Drop for World {
    fn drop(&mut self) {
        signal_group(&self.xvnc, SIGTERM);
    }
}

/// `None` when Xvnc is missing.
async fn world() -> Option<World> {
    if !on_path("Xvnc") {
        eprintln!("skipped: missing Xvnc");
        return None;
    }
    let dir = temp_dir("orq-automation-");
    let xauthority = dir.join("Xauthority");
    let cookie = rt::crypto::random_bytes(16);
    let entry = XauthEntry { family: 0xffff, address: vec![], number: String::new(), name: MIT_MAGIC_COOKIE.into(), data: cookie.clone() };
    sync::write_file_with(&xauthority, encode_xauth_entry(&entry), WriteFileOptions { mode: 0o600, ..Default::default() }).unwrap();
    let env = Env::from([("PATH".to_owned(), rt::env::get("PATH").unwrap_or_default()), ("HOME".to_owned(), dir.to_string())]);
    let (socket, geometry) = (dir.join("vnc.sock"), format!("{WIDTH}x{HEIGHT}"));
    #[rustfmt::skip]
    let args = [
        "-displayfd", "3", "-auth", &xauthority, "-rfbunixpath", &socket, "-rfbunixmode", "0600", "-rfbport", "-1",
        "-SecurityTypes", "None", "-nolisten", "tcp", "-geometry", &geometry, "-depth", "24",
    ];
    let stdio = [Stdio::Ignore, Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into();
    let xvnc = spawn("Xvnc", &args, SpawnOptions { env: Some(env), detached: true, stdio, ..Default::default() }).unwrap();
    let stderr = Rc::new(RefCell::new(String::new()));
    let log = stderr.clone();
    xvnc.stderr().on_data(move |chunk| log.borrow_mut().push_str(&rt::buffer::to_utf8(chunk)));
    let reported = Deferred::new();
    let display = reported.promise();
    let (written, exited) = (RefCell::new(String::new()), reported.clone());
    xvnc.stdio[3].as_ref().unwrap().on_data(move |chunk| {
        written.borrow_mut().push_str(&rt::buffer::to_utf8(chunk));
        if let Some(number) = written.borrow().split_once('\n').and_then(|(number, _)| number.parse::<i64>().ok()) {
            reported.resolve(Some(number));
        }
    });
    xvnc.on_exit(move |_, _| {
        exited.resolve(None);
    });
    let display = rt::time::timeout(WAIT_MS, display).await.flatten().unwrap_or_else(|| panic!("Xvnc reported no display: {}", stderr.borrow()));

    let auth = Some(XAuthData { name: MIT_MAGIC_COOKIE.into(), data: cookie });
    let client = X11Connection::connect(X11ConnectOptions { path: x11_socket_path(display), auth, timeout_ms: None }).await.unwrap();
    let engine = open_desktop_automation(DesktopAutomationTarget {
        display,
        connect: Rc::new(move || Box::pin(async move { Ok(rt::net::create_connection(x11_socket_path(display)).into()) })),
        read_authority: Rc::new(move || {
            let xauthority = xauthority.clone();
            Box::pin(async move { rt::fs::read_file(&xauthority).await })
        }),
    })
    .await
    .unwrap();
    Some(World { _dir: dir, xvnc, client, engine })
}

type KeyPresses = Rc<RefCell<Vec<InputEvent>>>;

impl World {
    async fn create_window(&self, rect: DesktopRect, class: u16, values: CreateWindowValues) -> u32 {
        let window = self.client.allocate_id().unwrap();
        self.client.request_void(encode_create_window(window, self.client.root(), &rect, class, &values).unwrap()).await.unwrap();
        window
    }
    /// A focused window at (500, 400) and the key presses it gets.
    async fn key_window(&self) -> (u32, KeyPresses) {
        let values = CreateWindowValues { override_redirect: Some(true), event_mask: Some(event_mask::KEY_PRESS | event_mask::BUTTON_PRESS), ..Default::default() };
        let window = self.create_window(DesktopRect { x: 500, y: 400, width: 200, height: 100 }, window_class::INPUT_OUTPUT, values).await;
        self.client.request_void(map_window(window)).await.unwrap();
        self.client.request_void(set_input_focus(window)).await.unwrap();
        let presses = KeyPresses::default();
        let seen = presses.clone();
        self.client.events.event.on(move |event| match event {
            XEvent::Input(event) if event.r#type == InputEventType::KeyPress && event.event == window => seen.borrow_mut().push(event.clone()),
            _ => {}
        });
        (window, presses)
    }
    async fn end(self) {
        self.engine.close().await.unwrap();
        self.client.close();
        if signal_group(&self.xvnc, SIGTERM) {
            let stubborn = self.xvnc.clone();
            let timer = set_timeout(5_000, move || {
                signal_group(&stubborn, SIGKILL);
            });
            self.xvnc.exited().await.unwrap();
            timer.clear();
        }
    }
}

const COLORS: [[u8; 3]; 4] = [[220, 30, 20], [20, 200, 40], [30, 40, 210], [250, 250, 250]];
/// Four 100×50 quadrants at (200, 100).
fn quadrant(i: i64) -> DesktopRect {
    DesktopRect { x: 200 + (i % 2) * 100, y: 100 + i / 2 * 50, width: 100, height: 50 }
}

/// a change in the region ends a wait; the pattern drawn is captured exactly; then the screen is idle
#[rt::test]
async fn a_change_ends_a_wait_and_the_pattern_drawn_is_captured_exactly() {
    let Some(world) = world().await else { return };
    let (client, engine) = (&world.client, world.engine.clone());
    assert_eq!(engine.size(), DesktopSize { width: WIDTH, height: HEIGHT });
    let since = engine.seq();
    let pattern = Some(DesktopRect { x: 200, y: 100, width: 200, height: 100 });
    let (waiting, options) = (engine.clone(), DesktopWaitOptions { region: pattern, ..DesktopWaitOptions::new(DesktopWaitFor::Change, 0, WAIT_MS) });
    let changed = rt::spawn(async move { waiting.wait(options).await });
    for (i, color) in (0..).zip(COLORS) {
        let values = CreateWindowValues { background_pixel: Some(pixel_of(client, color)), override_redirect: Some(true), ..Default::default() };
        let window = world.create_window(quadrant(i), window_class::INPUT_OUTPUT, values).await;
        client.request_void(map_window(window)).await.unwrap();
    }
    let result = changed.await.unwrap();
    assert!(result.changed && !result.timed_out);
    assert!(result.seq > since);

    let capture = engine.capture(Some(DesktopRect { x: 190, y: 95, width: 220, height: 110 })).await.unwrap();
    assert_eq!((capture.width, capture.height, capture.origin.x, capture.origin.y), (220, 110, 190, 95));
    let rgb = pixels_to_rgb(&capture.pixels, &capture.format, 220 * 110).unwrap();
    let at = |x: i64, y: i64| rgb[(((y - capture.origin.y) * capture.width + (x - capture.origin.x)) * 3) as usize..][..3].to_vec();
    for (i, color) in (0..).zip(COLORS) {
        let DesktopRect { x, y, width, height } = quadrant(i);
        for (px, py) in [(x, y), (x + width - 1, y + height - 1), (x + 50, y + 25)] {
            assert_eq!(at(px, py), color, "quadrant {i} at {px},{py}");
        }
    }
    // Just outside the pattern is the root's background, not a quadrant colour.
    assert!(COLORS.iter().all(|color| at(199, 99) != color));

    let full = engine.capture(None).await.unwrap();
    assert_eq!((full.width, full.height, full.pixels.len() as i64), (WIDTH, HEIGHT, WIDTH * HEIGHT * 4));
    let idle = engine.wait(DesktopWaitOptions { region: pattern, ..DesktopWaitOptions::new(DesktopWaitFor::Idle, 100, WAIT_MS) }).await.unwrap();
    assert!(!idle.timed_out);
    world.end().await;
}

/// typing reaches the focused window as the right keysyms, shifted where needed
#[rt::test]
async fn typing_reaches_the_focused_window_as_the_right_keysyms() {
    let Some(world) = world().await else { return };
    let (client, engine) = (&world.client, &world.engine);
    let (_, presses) = world.key_window().await;
    let original = client.get_keyboard_mapping().await.unwrap();
    let min_keycode = client.setup.min_keycode;

    engine.r#type("Hi! a_1\n", None).await.unwrap();
    // The engine's last barrier has passed: a round trip on this connection delivers every event before it.
    client.sync().await.unwrap();
    let typed: Vec<u32> = presses.take().iter().map(|press| keysym_of(&original, min_keycode, press.detail, press.state)).collect();
    // Shift_L…Hyper_R presses are the modifiers themselves.
    let typed: Vec<u32> = typed.into_iter().filter(|keysym| !(0xffe1..=0xffee).contains(keysym)).collect();
    assert_eq!(typed, "Hi! a_1".chars().map(u32::from).chain([0xff0d]).collect::<Vec<_>>());

    engine.key("ctrl+shift+t", 1, None).await.unwrap();
    client.sync().await.unwrap();
    let t = presses.borrow().last().unwrap().clone();
    assert_eq!(keysym_of(&original, min_keycode, t.detail, 0), 0x74);
    assert_eq!(t.state & 0b101, 0b101, "Shift and Control are down for the t");
    world.end().await;
}

/// a character the keymap lacks is typed on a spare keycode, which is restored on close
#[rt::test]
async fn a_character_the_keymap_lacks_is_typed_on_a_spare_keycode() {
    let Some(world) = world().await else { return };
    let client = &world.client;
    let (_, presses) = world.key_window().await;
    let original = client.get_keyboard_mapping().await.unwrap();
    world.engine.r#type("é", None).await.unwrap();
    client.sync().await.unwrap();
    assert_eq!(presses.borrow().len(), 1);
    let index = usize::from(presses.borrow()[0].detail - client.setup.min_keycode);
    let per = usize::from(original.keysyms_per_keycode);
    assert!(original.keysyms[index * per..][..per].iter().all(|keysym| *keysym == 0), "a keycode that had no keysyms");
    let bound = client.get_keyboard_mapping().await.unwrap();
    assert_eq!(bound.keysyms[index * usize::from(bound.keysyms_per_keycode)], 0xe9);
    world.end().await;
}

/// a click lands on the window under the pointer; the pointer is where it was moved
#[rt::test]
async fn a_click_lands_on_the_window_under_the_pointer() {
    let Some(world) = world().await else { return };
    let (key_window, _) = world.key_window().await;
    let press = move |event: &XEvent| match event {
        XEvent::Input(event) if event.r#type == InputEventType::ButtonPress && event.event == key_window => Some(event.clone()),
        _ => None,
    };
    let pressed = next_event(&world.client, press, "ButtonPress");
    world.engine.click(520, 430, 1, 1, &[], None).await.unwrap();
    let press = pressed.await;
    assert_eq!((press.detail, press.event_x, press.event_y), (1, 20, 30));
    world.engine.r#move(10, 20, None).await.unwrap();
    assert_eq!(world.engine.pointer().await.unwrap(), DesktopPoint { x: 10, y: 20 });
    world.end().await;
}

/// clipboard round trip: another client reads what the engine set, and the engine reads what it set
#[rt::test]
async fn clipboard_round_trip() {
    let Some(world) = world().await else { return };
    let (client, engine) = (&world.client, &world.engine);
    let clipboard = client.intern_atom("CLIPBOARD", false).await.unwrap();
    let utf8 = client.intern_atom("UTF8_STRING", false).await.unwrap();
    let property = client.intern_atom("ORQ_TEST", false).await.unwrap();
    let requestor = world.create_window(DesktopRect { x: 0, y: 0, width: 1, height: 1 }, window_class::INPUT_ONLY, CreateWindowValues::default()).await;

    let text = "héllo ✓ from the engine";
    engine.set_clipboard(text, None).await.unwrap();
    let answer = move |event: &XEvent| match event {
        XEvent::SelectionNotify(event) if event.requestor == requestor => Some(event.clone()),
        _ => None,
    };
    let notified = next_event(client, answer, "SelectionNotify");
    client.request_void(encode_convert_selection(requestor, clipboard, utf8, property, CURRENT_TIME)).await.unwrap();
    assert_eq!(notified.await.property, property);
    let value = client.get_property(requestor, property, None, None).await.unwrap().unwrap();
    assert_eq!(value.r#type, utf8);
    assert_eq!(rt::buffer::to_utf8(&value.value), text);

    // Now this client owns it (the engine gets SelectionClear) and answers the engine's request.
    let reply = "naïve ✓ from the other client";
    let owner = client.clone();
    client.events.event.on(move |event| {
        let XEvent::SelectionRequest(event) = event else { return };
        if event.owner != requestor {
            return;
        }
        let (client, event) = (owner.clone(), event.clone());
        rt::spawn(async move {
            let write = encode_change_property(property_mode::REPLACE, event.requestor, event.property, utf8, 8, reply.as_bytes()).unwrap();
            client.request_void(write).await.unwrap();
            let notify = encode_selection_notify(event.time, event.requestor, event.selection, event.target, event.property);
            client.send_event(false, event.requestor, 0, &notify).await.unwrap();
        })
        .detach();
    });
    client.request_void(encode_set_selection_owner(requestor, clipboard, CURRENT_TIME)).await.unwrap();
    assert_eq!(engine.get_clipboard().await.unwrap(), reply);
    world.end().await;
}

/// close restores the keymap and leaves the display alone
#[rt::test]
async fn close_restores_the_keymap_and_leaves_the_display_alone() {
    let Some(world) = world().await else { return };
    let (client, engine) = (&world.client, &world.engine);
    let original = client.get_keyboard_mapping().await.unwrap();
    engine.r#type("é", None).await.unwrap();
    assert_ne!(client.get_keyboard_mapping().await.unwrap().keysyms, original.keysyms, "a keycode is bound");
    engine.close().await.unwrap();
    assert!(engine.closed());
    assert_eq!(client.get_keyboard_mapping().await.unwrap().keysyms, original.keysyms);
    assert_eq!(engine.capture(None).await.unwrap_err().code(), Some("DESKTOP_NOT_RUNNING"));
    world.end().await;
}
