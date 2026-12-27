//! Port of apps/daemon/src/desktops/http-routes.automation.test.ts
//!
//! The automation routes (spec 2026-11-10 §2.4, §3) on the real `create_server` with a real `DesktopManager`: a scripted tmux brings the host
//! up at once (as the manager's own tests do) and a fake engine stands in for X. Handoff, the log, a kept screenshot's bytes and their auth.
use crate::support::{LOCAL, REMOTE, call, resolved, send, server};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use orq_api_5::api_pkg::{DesktopController, DesktopHostStatus, DesktopStatus, DesktopSummary, DesktopWindowAction, desktop_routes};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_config_3::config_pkg::desktops_index_path;
use orq_desktops_1::desktops::manager::{
    CreateDesktopInput, DesktopManager, DesktopManagerOptions, DesktopTmux, NewServiceSessionOptions, NewServiceWindowOptions, ServiceWindow,
};
use orq_desktops_automation_1::desktops::automation::types::DesktopAutomationTarget;
use orq_desktops_automation_1::desktops::automation_testing::{FakeAutomationCall, FakeDesktopAutomation, fake_screenshot_encoder};
use orq_desktops_x11_1::desktops::windows::{DesktopWindowSnapshot, DesktopWindowTrackerEvents, WindowTracker};
use orq_root_7::daemon_index::{CreateServerOptions, Services};
use rt::console::silent;
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn claude() -> Value {
    json!({ "kind": "chat", "threadId": "t1", "label": "Claude" })
}

const HOST: DesktopHostStatus = DesktopHostStatus {
    available: true,
    audio_available: false,
    tools: Vec::new(),
    ffmpeg_pulse: false,
    ffmpeg_opus: false,
    render_node: false,
    tmux_usable: true,
    warnings: Vec::new(),
    install_hint: None,
    can_install: None,
    installs_on_open: None,
    voxl: None,
};

/// The host comes up at once on display 77.
struct ScriptedTmux;
#[async_trait(?Send)]
impl DesktopTmux for ScriptedTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        let ready = format!("{}/ready", opts.cwd);
        fs::write_file(&format!("{ready}.tmp"), "77\n").await?;
        fs::rename(&format!("{ready}.tmp"), &ready).await
    }
    async fn new_service_window(&self, _: NewServiceWindowOptions) -> Result<()> {
        Ok(())
    }
    async fn list_service_sessions(&self, _: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn list_service_windows(&self, _: &str) -> Result<Vec<ServiceWindow>> {
        Ok(Vec::new())
    }
    async fn kill_service_session(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

/// A window tracker that sees no window.
#[derive(Default)]
struct NoWindows(DesktopWindowTrackerEvents);
#[async_trait(?Send)]
impl WindowTracker for NoWindows {
    fn events(&self) -> &DesktopWindowTrackerEvents {
        &self.0
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    fn stop(&self) {}
    fn snapshot(&self) -> DesktopWindowSnapshot {
        DesktopWindowSnapshot::default()
    }
    fn refresh_apps(&self) {}
    async fn action(&self, _: &str, _: DesktopWindowAction) -> Result<()> {
        Ok(())
    }
}

struct Harness {
    app: Fastify,
    auth: TestAuthSessions,
    manager: Rc<DesktopManager>,
    desktop: DesktopSummary,
    engines: Rc<RefCell<Vec<Rc<FakeDesktopAutomation>>>>,
    targets: Rc<RefCell<Vec<DesktopAutomationTarget>>>,
    updates: Rc<RefCell<Vec<DesktopSummary>>>,
    _root: TempDir,
}

async fn harness(options: CreateServerOptions) -> Harness {
    let temp = temp_dir("orq-desktop-automation-routes-");
    let root = fs::realpath(temp.path()).await.unwrap();
    let (engines, targets, updates): (Rc<RefCell<Vec<Rc<FakeDesktopAutomation>>>>, Rc<RefCell<Vec<_>>>, Rc<RefCell<Vec<_>>>) = Default::default();
    let (opened, asked) = (engines.clone(), targets.clone());
    let manager = DesktopManager::new(DesktopManagerOptions {
        base_env: Some(Rc::new(|| [("PATH".to_owned(), "/usr/bin:/bin".to_owned())].into())),
        render_node: Some(Rc::new(|| false)),
        create_tracker: Some(Rc::new(|_| Rc::new(NoWindows::default()))),
        tmp_dir: Some(root.clone()),
        logger: Some(silent()),
        open_automation: Some(Rc::new(move |target| {
            asked.borrow_mut().push(target);
            let engine = FakeDesktopAutomation::new();
            opened.borrow_mut().push(engine.clone());
            Box::pin(async move { Ok(engine as Rc<_>) })
        })),
        encode_screenshot: Some(fake_screenshot_encoder()),
        ..DesktopManagerOptions::new(&root, desktops_index_path(&root), Rc::new(ScriptedTmux), Rc::new(|| Box::pin(async { Ok(HOST) })))
    });
    manager.load().await;
    let input = CreateDesktopInput { project_path: root.clone(), project_real_path: root.clone(), ..CreateDesktopInput::default() };
    let desktop = manager.create(input).await.unwrap();
    assert_eq!(desktop.status, DesktopStatus::Running);
    let seen = updates.clone();
    manager.events.updated.on(move |summary| seen.borrow_mut().push(summary.clone()));

    let auth = test_auth_sessions().await;
    let services = Services { auth_sessions: Some(auth.auth_sessions.clone()), desktops: Some(manager.clone()), ..Services::default() };
    let app = server(resolved(&root, &root), services, options);
    Harness { app, auth, manager, desktop, engines, targets, updates, _root: temp }
}
impl Harness {
    /// `payload` as Claude's action.
    async fn act(&self, mut payload: Value) -> InjectResponse {
        payload["actor"] = claude();
        send(&self.app, "POST", &desktop_routes::actions(&self.desktop.id), &payload).await
    }
    async fn control(&self, controller: &str) -> InjectResponse {
        send(&self.app, "PUT", &desktop_routes::control(&self.desktop.id), &json!({ "controller": controller })).await
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.manager.shutdown().await;
    }
}

/// take over → the agent's input is refused (reads still run) → give back → its input works again
#[rt::test]
async fn take_over_refuses_the_agents_input_until_it_is_given_back() {
    let h = harness(LOCAL).await;
    let id = &h.desktop.id;

    let clicked = h.act(json!({ "action": "click", "x": 412, "y": 300 })).await;
    assert_eq!(clicked.status_code, 200, "{}", clicked.body());
    assert_eq!(clicked.json().unwrap()["summary"], "Clicked at 412, 300");
    // The engine reaches this machine's display: the X socket and the desktop's own authority file.
    let target = h.targets.borrow()[0].clone();
    assert_eq!(target.display, 77);
    assert!(!(target.read_authority)().await.unwrap().is_empty());
    let control = h.updates.borrow().last().unwrap().control.clone().flatten().unwrap();
    assert_eq!(control.controller, DesktopController::Agent, "control went out as desktop.updated");

    let take_over = h.control("user").await;
    assert_eq!(take_over.status_code, 200);
    let control = take_over.json().unwrap()["control"].clone();
    assert_eq!(control, json!({ "controller": "user", "actor": claude(), "since": control["since"] }));
    let refused = h.act(json!({ "action": "type", "text": "hello" })).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(refused.json().unwrap()["code"], "DESKTOP_CONTROLLED_BY_USER");
    assert_eq!(h.act(json!({ "action": "screenshot" })).await.status_code, 200);

    let give_back = h.control("agent").await;
    assert_eq!(give_back.json().unwrap()["control"]["controller"], "agent");
    assert_eq!(h.act(json!({ "action": "type", "text": "hello" })).await.status_code, 200);
    let input = h.engines.borrow()[0].input();
    assert!(matches!(input[..], [FakeAutomationCall::Click { .. }, FakeAutomationCall::Type { .. }]), "{input:?}");

    let log = call(&h.app, "GET", &desktop_routes::action_log(id)).await.json().unwrap();
    let entries: Vec<_> = log["entries"].as_array().unwrap().iter().map(|entry| (entry["summary"].as_str().unwrap(), entry["ok"] == true)).collect();
    assert_eq!(entries, [("Clicked at 412, 300", true), ("Could not type", false), ("Took a screenshot", true), ("Typed “hello”", true)]);
    assert_eq!(h.control("nobody").await.status_code, 400);
    assert_eq!(send(&h.app, "POST", &desktop_routes::actions(id), &json!({ "action": "click" })).await.status_code, 400, "no actor");
    let nowhere = send(&h.app, "POST", &desktop_routes::actions("nope"), &json!({ "action": "screenshot", "actor": claude() })).await;
    assert_eq!(nowhere.status_code, 404);
    h.close().await;
}

/// a kept screenshot is served with its type and an immutable cache, by ?token= too; nothing else takes the query token
#[rt::test]
async fn a_kept_screenshot_is_served_by_query_token_too_and_nothing_else_is() {
    let h = harness(REMOTE).await;
    let id = &h.desktop.id;
    let authed = |request: Inject| h.app.inject(request.header("authorization", h.auth.bearer.as_str()));
    let take = json!({ "action": "screenshot", "actor": claude() });
    let shot = authed(Inject::post(desktop_routes::actions(id)).json(&take)).await.unwrap();
    assert_eq!(shot.status_code, 200, "{}", shot.body());
    let answer = shot.json().unwrap();
    let kept = desktop_routes::screenshot(id, answer["screenshot"]["screenshotId"].as_str().unwrap());
    let token = crate::support::q(&h.auth.token);

    let image = call(&h.app, "GET", &format!("{kept}?token={token}")).await;
    assert_eq!(image.status_code, 200);
    assert_eq!(image.header("content-type"), Some("image/png"));
    assert_eq!(image.header("cache-control"), Some("private, max-age=31536000, immutable"));
    assert_eq!(image.body(), "png:1280x800");
    assert_eq!(call(&h.app, "GET", &kept).await.status_code, 401, "no token at all");
    assert_eq!(call(&h.app, "GET", &format!("{}?token={token}", desktop_routes::action_log(id))).await.status_code, 401);
    assert_eq!(send(&h.app, "POST", &format!("{}?token={token}", desktop_routes::actions(id)), &take).await.status_code, 401);
    assert_eq!(authed(Inject::get(desktop_routes::screenshot(id, "unknown"))).await.unwrap().status_code, 404);
    h.close().await;
}
