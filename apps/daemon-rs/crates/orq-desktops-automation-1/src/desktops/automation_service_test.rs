//! Port of apps/daemon/src/desktops/automation-service.test.ts
//!
//! The automation service against a fake engine (no X server) and a real screenshot store in a temp appdir: validation, coordinate
//! mapping, control and the agent-lapse timer, the engine's lifecycle.
use super::*;
use crate::desktops::automation_testing::{FakeAutomationCall, FakeDesktopAutomation, fake_screenshot_encoder};
use rt::Deferred;
use rt::testing::{TempDir, temp_dir};
use rt::time::advance;
use serde_json::json;

fn claude() -> orq_api_5::api_pkg::DesktopActor {
    orq_api_5::api_pkg::DesktopActor::Chat { thread_id: "t1".into(), label: "Claude".into() }
}
fn target() -> DesktopAutomationTarget {
    DesktopAutomationTarget {
        display: 7,
        connect: Rc::new(|| Box::pin(async { Err(rt::Error::new("unused")) })),
        read_authority: Rc::new(|| Box::pin(async { Ok(vec![]) })),
    }
}

#[derive(Default)]
struct Observed {
    engines: RefCell<Vec<Rc<FakeDesktopAutomation>>>,
    windows: RefCell<Vec<DesktopWindow>>,
    stopped: Cell<bool>,
    control_changes: Cell<i64>,
    logged: RefCell<Vec<DesktopActionEventPayload>>,
}
struct Harness {
    service: Rc<DesktopAutomationService>,
    seen: Rc<Observed>,
    _appdir: TempDir,
}

fn harness_at(now: Option<Rc<dyn Fn() -> Date>>) -> Harness {
    let appdir = temp_dir("orq-desktop-automation-");
    let seen = Rc::<Observed>::default();
    let (opened, found, changed, logged) = (seen.clone(), seen.clone(), seen.clone(), seen.clone());
    let service = DesktopAutomationService::new(DesktopAutomationServiceOptions {
        open: Rc::new(move |_| {
            let engine = FakeDesktopAutomation::new();
            opened.engines.borrow_mut().push(engine.clone());
            Box::pin(async move { Ok(engine as Rc<dyn DesktopAutomation>) })
        }),
        encode: fake_screenshot_encoder(),
        screenshots: DesktopScreenshotStore::new(&appdir, Some(rt::console::silent())),
        desktop: Rc::new(move |id| {
            let (running, shown) = (found.clone(), found.clone());
            (id == "d1").then(|| DesktopAutomationDesktop {
                target: Rc::new(move || if running.stopped.get() { Err(not_running().into()) } else { Ok(target()) }),
                windows: Rc::new(move || shown.windows.borrow().clone()),
            })
        }),
        control_changed: Rc::new(move |_| changed.control_changes.set(changed.control_changes.get() + 1)),
        action_logged: Rc::new(move |payload| logged.logged.borrow_mut().push(payload)),
        now,
        logger: Some(rt::console::silent()),
    });
    Harness { service, seen, _appdir: appdir }
}
fn harness() -> Harness {
    harness_at(None)
}

impl Harness {
    /// The engine of the last open.
    fn engine(&self) -> Rc<FakeDesktopAutomation> {
        self.seen.engines.borrow().last().expect("an engine was opened").clone()
    }
    fn opened(&self) -> usize {
        self.seen.engines.borrow().len()
    }
    /// `request` with Claude as its actor, unless it names one. The action starts now.
    fn act(&self, mut request: Value) -> Promise<Result<DesktopActionResponse>> {
        if request.get("actor").is_none() {
            request["actor"] = json!({ "kind": "chat", "threadId": "t1", "label": "Claude" });
        }
        let service = self.service.clone();
        rt::spawn(async move { service.run("d1", &request, None).await })
    }
    async fn ok(&self, request: Value) -> DesktopActionResponse {
        self.act(request).await.unwrap()
    }
    async fn refusal(&self, request: Value) -> DesktopError {
        refusal(self.act(request)).await
    }
    fn control(&self) -> Option<DesktopController> {
        self.service.control("d1").map(|control| control.controller)
    }
    fn control_changes(&self) -> i64 {
        self.seen.control_changes.get()
    }
}

async fn refusal(action: impl Future<Output = Result<DesktopActionResponse>>) -> DesktopError {
    let error = action.await.expect_err("the action ran");
    error.downcast_ref::<DesktopError>().unwrap_or_else(|| panic!("{error:?}")).clone()
}

/// an action is checked before anything runs: a misplaced field, a bad value or a missing one opens no engine
#[rt::test]
async fn an_action_is_checked_before_anything_runs() {
    let h = harness();
    for request in [
        json!({ "action": "click", "x": 10, "y": 10, "keys": "Return" }),
        json!({ "action": "scroll", "x": 10, "y": 10 }),
        json!({ "action": "move", "x": 10 }),
        json!({ "action": "type", "text": "x".repeat(4001) }),
        json!({ "action": "type", "text": "bell\u{7}" }),
        json!({ "action": "click", "x": 1, "y": 1, "maxSize": 640 }),
        json!({ "action": "screenshot", "region": { "x": 0, "y": 0, "width": 10, "height": 10 }, "windowId": "0x400001" }),
        json!({ "action": "wait", "since": 3 }),
        json!({ "action": "key", "keys": "Return", "repeat": 21 }),
        // What only the engine knew: no such key, a C1 control character.
        json!({ "action": "key", "keys": "ctrl+bogus" }),
        // Names every JavaScript object has are no keys either.
        json!({ "action": "key", "keys": "constructor" }),
        json!({ "action": "key", "keys": "toString" }),
        json!({ "action": "type", "text": "next\u{85}line" }),
        json!({ "action": "click", "actor": { "kind": "chat", "threadId": "t1", "label": "" } }),
    ] {
        let error = h.refusal(request.clone()).await;
        assert_eq!((error.status, error.code.as_str()), (400, "INVALID_ARGUMENT"), "{request}");
    }
    assert_eq!(h.opened(), 0);
    assert!(h.seen.logged.borrow().is_empty(), "a malformed request is not an action");
    assert_eq!((h.service.control("d1"), h.control_changes()), (None, 0), "nor does it take control");
    // Bounds need the display: checked once the engine is open, before any input.
    let outside = h.refusal(json!({ "action": "click", "x": 1280, "y": 10 })).await;
    assert_eq!(outside.code, "INVALID_ARGUMENT");
    assert_eq!(h.engine().input(), []);
    let screenshot = json!({ "action": "screenshot", "actor": claude() });
    assert_eq!(refusal(h.service.run("nope", &screenshot, None)).await.status, 404);
}

/// points named by a screenshot map through its scale and origin; after a resize they fail DESKTOP_RESIZED
#[rt::test]
async fn points_named_by_a_screenshot_map_through_its_scale_and_origin() {
    let h = harness();
    let bounds = DesktopRect { x: 100, y: 50, width: 800, height: 600 };
    let window = DesktopWindow { id: "0x400001".into(), title: "xterm".into(), bounds: Some(bounds), ..Default::default() };
    *h.seen.windows.borrow_mut() = vec![window.clone()];
    let shot = h.ok(json!({ "action": "screenshot", "windowId": "0x400001", "maxSize": 400 })).await;
    assert_eq!(h.engine().calls.borrow()[0], FakeAutomationCall::Capture { region: Some(bounds) });
    let info = shot.screenshot.unwrap();
    assert_eq!((info.width, info.height, info.scale, info.origin), (400, 300, 2.0, DesktopPoint { x: 100, y: 50 }));
    assert_eq!(rt::base64::decode(&info.base64), b"png:400x300");

    let clicked = h.ok(json!({ "action": "click", "x": 10, "y": 20, "screenshotId": info.screenshot_id, "button": "right" })).await;
    assert_eq!(h.engine().input(), [FakeAutomationCall::Click { x: 120, y: 90, button: 3, count: 1, modifiers: vec![] }]);
    assert_eq!(clicked.summary, "Right-clicked at 120, 90");
    assert_eq!(clicked.entry.point, Some(DesktopPoint { x: 120, y: 90 }));
    let beyond = h.refusal(json!({ "action": "click", "x": 400, "y": 20, "screenshotId": info.screenshot_id })).await;
    assert_eq!(beyond.code, "INVALID_ARGUMENT", "outside the image");

    h.engine().display.set(DesktopSize { width: 1920, height: 1080 });
    let resized = h.refusal(json!({ "action": "drag", "x": 10, "y": 20, "toX": 30, "toY": 40, "screenshotId": info.screenshot_id })).await;
    assert_eq!((resized.status, resized.code.as_str()), (409, "DESKTOP_RESIZED"));
    assert_eq!(h.engine().input().len(), 1, "nothing ran");
    // Display pixels are still fine, and a window without known bounds cannot be cropped to.
    h.ok(json!({ "action": "move", "x": 1900, "y": 1000 })).await;
    *h.seen.windows.borrow_mut() = vec![DesktopWindow { bounds: None, ..window }];
    assert!(h.refusal(json!({ "action": "screenshot", "windowId": "0x400001" })).await.message.contains("window bounds unknown"));
}

/// input is refused while the user has control and reads still run; an agent's control lapses 2 minutes after its last action
#[rt::test(paused)]
async fn input_is_refused_while_the_user_has_control_and_an_agents_control_lapses() {
    const LAPSE: u64 = DESKTOP_AGENT_CONTROL_LAPSE_MS as u64;
    let h = harness();
    let typed = h.ok(json!({ "action": "type", "text": "hello\nworld" })).await;
    let control = typed.control.unwrap();
    assert_eq!((control.controller, control.actor), (DesktopController::Agent, Some(claude())));
    assert_eq!(typed.summary, "Typed “hello world”");
    assert_eq!(h.control_changes(), 1);

    let taken = h.service.set_control("d1", Some(DesktopController::User)).unwrap();
    assert_eq!((taken.controller, &taken.actor), (DesktopController::User, &Some(claude())));
    assert_eq!(h.service.control("d1"), Some(taken));
    let refused = h.refusal(json!({ "action": "key", "keys": "ctrl+s" })).await;
    assert_eq!((refused.status, refused.code.as_str()), (409, "DESKTOP_CONTROLLED_BY_USER"));
    assert_eq!(h.engine().input(), [FakeAutomationCall::Type { text: "hello\nworld".into() }]);
    assert_eq!(h.ok(json!({ "action": "screenshot" })).await.summary, "Took a screenshot");
    let rows: Vec<_> = h.seen.logged.borrow().iter().map(|row| (row.entry.summary.clone(), row.entry.ok)).collect();
    let expected = [("Typed “hello world”", true), ("Could not press Ctrl+S", false), ("Took a screenshot", true)];
    assert_eq!(rows, expected.map(|(summary, ok)| (summary.to_owned(), ok)));
    // The user's control never lapses.
    advance(LAPSE * 2).await;
    assert_eq!(h.control(), Some(DesktopController::User));

    let given_back = h.service.set_control("d1", Some(DesktopController::Agent)).map(|control| control.controller);
    assert_eq!(given_back, Some(DesktopController::Agent), "given back to Claude");
    advance(LAPSE - 1).await;
    h.ok(json!({ "action": "wait" })).await;
    advance(LAPSE - 1).await;
    assert_eq!(h.control(), Some(DesktopController::Agent), "its last action restarted the clock");
    let changes = h.control_changes();
    advance(1).await;
    assert_eq!(h.service.control("d1"), None);
    assert_eq!(h.control_changes(), changes + 1, "the lapse goes out as an update");
}

/// the user taking over stops the agent's input in flight: it fails DESKTOP_CONTROLLED_BY_USER
#[rt::test]
async fn the_user_taking_over_stops_the_agents_input_in_flight() {
    let h = harness();
    h.ok(json!({ "action": "screenshot" })).await;
    let (entered, finish) = (Deferred::new(), Deferred::<Result<()>>::new());
    let (in_type, ended) = (entered.promise(), finish.clone());
    *h.engine().during_type.borrow_mut() = Some(Rc::new(move |signal| {
        if let Some(signal) = signal {
            let stopped = ended.clone();
            signal.on_abort(move |reason| {
                stopped.reject(reason.clone());
            });
        }
        entered.resolve(());
        Box::pin(ended.promise())
    }));
    let typing = h.act(json!({ "action": "type", "text": "a long text" }));
    in_type.await;
    h.service.set_control("d1", Some(DesktopController::User));
    // Were the input not stopped, it would end well now.
    finish.resolve(Ok(()));
    let stopped = refusal(typing).await;
    assert_eq!((stopped.status, stopped.code.as_str()), (409, "DESKTOP_CONTROLLED_BY_USER"));
    assert!(!h.seen.logged.borrow().last().unwrap().entry.ok);
    assert_eq!(h.control(), Some(DesktopController::User));
}

/// Not in TS, where the garbage collector does it: an input's signal goes once the input ended, though the desktop's own stays.
#[rt::test]
async fn an_ended_inputs_signal_is_let_go() {
    let h = harness();
    h.ok(json!({ "action": "screenshot" })).await;
    let token = Rc::new(());
    let held = Rc::downgrade(&token);
    let token = RefCell::new(Some(token));
    *h.engine().during_type.borrow_mut() = Some(Rc::new(move |signal| {
        let token = token.take();
        signal.unwrap().on_abort(move |_| drop(token.clone()));
        Box::pin(async { Ok(()) })
    }));
    let caller = AbortController::new();
    let request = json!({ "action": "type", "text": "a", "actor": claude() });
    h.service.run("d1", &request, Some(caller.signal())).await.unwrap();
    assert!(held.upgrade().is_none());
}

/// the caller going away stops its input too, with that signal's own reason
#[rt::test]
async fn the_caller_going_away_stops_its_input() {
    let h = harness();
    h.ok(json!({ "action": "screenshot" })).await;
    let caller = AbortController::new();
    let gone = caller.clone();
    *h.engine().during_type.borrow_mut() = Some(Rc::new(move |signal| {
        gone.abort_with(rt::Error::new("the caller went away"));
        Box::pin(async move { signal.unwrap().throw_if_aborted() })
    }));
    let request = json!({ "action": "type", "text": "a", "actor": claude() });
    let stopped = refusal(h.service.run("d1", &request, Some(caller.signal()))).await;
    assert_eq!((stopped.status, stopped.code.as_str(), stopped.message.as_str()), (500, "DESKTOP_AUTOMATION_FAILED", "the caller went away"));
    // One already gone never starts.
    let calls = h.engine().input().len();
    refusal(h.service.run("d1", &request, Some(caller.signal()))).await;
    assert_eq!(h.engine().input().len(), calls);
}

/// one engine per desktop: opened once, replaced after its connection drops, closed when idle 5 minutes or released
#[rt::test(paused)]
async fn one_engine_per_desktop() {
    let h = harness();
    rt::promise::all([h.act(json!({ "action": "screenshot" })), h.act(json!({ "action": "clipboard_get" }))]).await.unwrap();
    assert_eq!(h.opened(), 1);
    h.engine().closed.set(true);
    h.ok(json!({ "action": "move", "x": 1, "y": 1 })).await;
    assert_eq!(h.opened(), 2);
    advance(5 * 60_000).await;
    assert_eq!(h.engine().closes.get(), 1, "idle: closed");
    h.ok(json!({ "action": "move", "x": 2, "y": 2 })).await;
    assert_eq!(h.opened(), 3);
    h.service.release("d1").detach();
    h.seen.stopped.set(true);
    assert_eq!(h.engine().closes.get(), 1, "released: closed");
    let stopped = h.refusal(json!({ "action": "screenshot" })).await;
    assert_eq!((stopped.status, stopped.code.as_str()), (409, DESKTOP_NOT_RUNNING_CODE));
    assert_eq!(h.opened(), 3);
}

/// daemon shutdown waits for the automations to close, at most a second
#[rt::test(paused)]
async fn daemon_shutdown_waits_for_the_automations_to_close_at_most_a_second() {
    let h = harness();
    h.ok(json!({ "action": "screenshot" })).await;
    let closed = Deferred::new();
    *h.engine().closing.borrow_mut() = Some(closed.promise());
    let service = h.service.clone();
    let shutdown = rt::spawn(async move { service.shutdown().await });
    rt::promise::tick().await;
    assert!(!shutdown.is_settled(), "the close is still running");
    let before = rt::time::monotonic_ms();
    closed.resolve(());
    shutdown.await;
    assert_eq!(rt::time::monotonic_ms(), before, "not the bound");
    assert_eq!(h.engine().closes.get(), 1);

    // A close that never ends holds shutdown back for a second only.
    let other = harness();
    other.ok(json!({ "action": "screenshot" })).await;
    *other.engine().closing.borrow_mut() = Some(Deferred::new().promise());
    let service = other.service.clone();
    let bounded = rt::spawn(async move { service.shutdown().await });
    advance(1_000).await;
    assert!(bounded.is_settled());
}

/// a desktop's seq only rises, across an engine reopen and a daemon restart; a since from an earlier engine counts as changed
#[rt::test]
async fn a_desktops_seq_only_rises() {
    let clock = Rc::new(Cell::new(rt::date::parse_ms("2026-11-10T12:00:00.000Z").unwrap()));
    let at = clock.clone();
    let now: Rc<dyn Fn() -> Date> = Rc::new(move || Date::from_ms(at.get()));
    let h = harness_at(Some(now.clone()));
    let first = h.ok(json!({ "action": "screenshot" })).await.seq;
    // Its connection drops: the next action opens a new engine, which counts from its own start.
    h.engine().closed.set(true);
    let reopened = h.ok(json!({ "action": "screenshot" })).await.seq;
    assert_eq!(h.opened(), 2);
    assert!(reopened > first, "{reopened} > {first}");
    let since = |since: i64| json!({ "action": "wait", "for": "change", "since": since });
    assert_eq!(h.ok(since(first)).await.changed, Some(true), "the new engine cannot tell what changed since");
    assert_eq!(h.ok(since(reopened)).await.changed, Some(false));

    clock.set(clock.get() + 1);
    let restarted = harness_at(Some(now));
    assert!(restarted.ok(json!({ "action": "screenshot" })).await.seq > reopened, "a restarted daemon numbers above the run before");
}

/// an engine that owns the clipboard is not closed when idle; once another client takes it, it is
#[rt::test(paused)]
async fn an_engine_that_owns_the_clipboard_is_not_closed_when_idle() {
    let h = harness();
    h.ok(json!({ "action": "clipboard_set", "text": "copied" })).await;
    advance(5 * 60_000).await;
    assert_eq!(h.engine().closes.get(), 0, "closing would lose the clipboard");
    h.engine().owns_clipboard.set(false);
    advance(5 * 60_000).await;
    assert_eq!(h.engine().closes.get(), 1);
}
