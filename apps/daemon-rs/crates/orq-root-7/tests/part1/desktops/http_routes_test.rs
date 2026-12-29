//! Port of apps/daemon/src/desktops/http-routes.test.ts
//!
//! Route-level coverage for /api/desktops: the real `create_server` with a stubbed desktops service, so the sandbox,
//! validation and error mapping are the daemon's own.
use crate::support::{LOCAL, REMOTE, call, q, resolved, send, server};
use async_trait::async_trait;
use fastify::{Fastify, Inject};
use orq_api_5::api_pkg::{
    DESKTOP_UNAVAILABLE_CODE, DesktopActionLogResponse, DesktopActionResponse, DesktopAppStatus, DesktopAppSummary, DesktopController, DesktopHostStatus,
    DesktopSummary, DesktopVideoBackend, DesktopWindowAction, RecentLaunch, UpdateDesktopRequest,
};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_desktops_1::desktops::http_routes::{DesktopAutomationRoutesService, DesktopRoutesService};
use orq_desktops_1::desktops::manager::{CreateDesktopInput, DesktopError, LaunchAppInput, RequestedDesktopSize};
use orq_desktops_automation_1::desktops::screenshots::DesktopScreenshotImage;
use orq_root_7::daemon_index::{CreateServerOptions, DesktopTabs, Services};
use rt::abort::AbortSignal;
use rt::json::{Value, from_value};
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn summary(project_path: &str) -> DesktopSummary {
    from_value(json!({
        "id": "d1",
        "projectPath": project_path,
        "title": "Desktop",
        "order": 0,
        "createdAt": "2026-09-30T00:00:00.000Z",
        "display": 1,
        "size": { "width": 1280, "height": 800 },
        "renderThreads": 4,
        "status": "running",
        "audio": "available",
        "apps": [],
        "windows": [],
        "activeWindowId": null,
        "control": null,
        "video": "rfb"
    }))
    .unwrap()
}

/// One desktop, `d1`, and what the routes asked of it.
#[derive(Default)]
pub struct Desktops {
    project: String,
    create: RefCell<Vec<CreateDesktopInput>>,
    launch: RefCell<Vec<(String, LaunchAppInput)>>,
    /// The project path and its realpath.
    list: RefCell<Vec<(Option<String>, Option<String>)>>,
    update: RefCell<Vec<(String, UpdateDesktopRequest)>>,
    create_error: RefCell<Option<DesktopError>>,
}
impl Desktops {
    fn known(&self, id: &str) -> Result<DesktopSummary> {
        if id == "d1" { Ok(summary(&self.project)) } else { Err(DesktopError::new(404, "DESKTOP_NOT_FOUND", "No such desktop.").into()) }
    }
}
#[async_trait(?Send)]
impl DesktopRoutesService for Desktops {
    async fn host_status(&self) -> Result<DesktopHostStatus> {
        unreachable!("the host's status is not read here")
    }
    async fn install_host(&self) -> Result<DesktopHostStatus> {
        let message = "apt-get could not install the desktop packages:\nE: Unable to locate package openbox";
        Err(DesktopError::new(500, "DESKTOP_INSTALL_FAILED", message).into())
    }
    async fn box_host_status(&self, _: &str) -> Result<DesktopHostStatus> {
        unreachable!("no box here")
    }
    fn list(&self, project_path: Option<&str>, real_path: Option<&str>) -> Vec<DesktopSummary> {
        self.list.borrow_mut().push((project_path.map(str::to_owned), real_path.map(str::to_owned)));
        vec![summary(&self.project)]
    }
    fn get(&self, id: &str) -> Option<DesktopSummary> {
        self.known(id).ok()
    }
    fn recent_launches(&self, _: &str) -> Vec<RecentLaunch> {
        Vec::new()
    }
    async fn create(&self, input: CreateDesktopInput) -> Result<DesktopSummary> {
        if let Some(error) = self.create_error.borrow().clone() {
            return Err(error.into());
        }
        self.create.borrow_mut().push(input);
        Ok(summary(&self.project))
    }
    async fn stop(&self, id: &str) -> Result<DesktopSummary> {
        self.known(id)
    }
    async fn restart(&self, _: &str) -> Result<DesktopSummary> {
        unreachable!("no restart here")
    }
    async fn update(&self, id: &str, request: UpdateDesktopRequest) -> Result<DesktopSummary> {
        let known = self.known(id)?;
        self.update.borrow_mut().push((id.to_owned(), request));
        Ok(known)
    }
    async fn close(&self, id: &str) -> Result<()> {
        self.known(id).map(|_| ())
    }
    async fn launch_app(&self, id: &str, input: LaunchAppInput) -> Result<DesktopAppSummary> {
        self.launch.borrow_mut().push((id.to_owned(), input.clone()));
        Ok(DesktopAppSummary {
            id: "a1".into(),
            desktop_id: id.into(),
            command: input.command,
            cwd: input.cwd,
            env: input.env.into_iter().collect(),
            status: DesktopAppStatus::Starting,
            exit_code: None,
            started_at: String::new(),
            exited_at: None,
        })
    }
    fn stop_app(&self, _: &str, _: &str, _: bool) -> Result<()> {
        Ok(())
    }
    async fn app_log(&self, _: &str, _: &str) -> Result<String> {
        Ok("line 1\nline 2\n".into())
    }
    async fn window_action(&self, _: &str, _: &str, _: DesktopWindowAction) -> Result<()> {
        Ok(())
    }
}
#[async_trait(?Send)]
impl DesktopAutomationRoutesService for Desktops {
    async fn run_action(&self, _: &str, _: &Value, _: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        unreachable!("no automation here")
    }
    fn set_control(&self, _: &str, _: Option<DesktopController>) -> Result<DesktopSummary> {
        unreachable!("no automation here")
    }
    fn action_log(&self, _: &str) -> Result<DesktopActionLogResponse> {
        unreachable!("no automation here")
    }
    async fn screenshot(&self, _: &str, _: &str) -> Result<DesktopScreenshotImage> {
        unreachable!("no automation here")
    }
}
impl DesktopTabs for Desktops {}

struct Harness {
    app: Fastify,
    auth: TestAuthSessions,
    root: String,
    project: String,
    /// A link to the project: a spelling whose realpath differs.
    link: String,
    desktops: Rc<Desktops>,
    _root: TempDir,
}
async fn harness_with(options: CreateServerOptions) -> Harness {
    let temp = temp_dir("orq-desktop-routes-");
    let root = fs::realpath(temp.path()).await.unwrap();
    let project = format!("{root}/ws/proj");
    fs::mkdir(&format!("{project}/sub"), fs::MkdirOptions::RECURSIVE).await.unwrap();
    let link = format!("{root}/ws/link");
    fs::symlink(&project, &link).await.unwrap();
    let desktops = Rc::new(Desktops { project: project.clone(), ..Desktops::default() });
    let auth = test_auth_sessions().await;
    let services = Services { auth_sessions: Some(auth.auth_sessions.clone()), desktops: Some(desktops.clone()), ..Services::default() };
    let app = server(resolved(&root, &root), services, options);
    Harness { app, auth, root, project, link, desktops, _root: temp }
}
async fn harness() -> Harness {
    harness_with(LOCAL).await
}
impl Harness {
    async fn post(&self, url: &str, payload: Value) -> fastify::InjectResponse {
        send(&self.app, "POST", url, &payload).await
    }
    async fn status(&self, method: &str, url: &str) -> i64 {
        call(&self.app, method, url).await.status_code
    }
}

/// create: projectPath outside the sandbox is 403 and never reaches the manager
#[rt::test]
async fn create_outside_the_sandbox_is_403() {
    let h = harness().await;
    let res = h.post("/api/desktops", json!({ "projectPath": "/etc" })).await;
    assert_eq!(res.status_code, 403);
    assert_eq!(res.json().unwrap()["code"], "FS_FORBIDDEN");
    assert!(h.desktops.create.borrow().is_empty());
    h.app.close().await.unwrap();
}

/// create: a missing project directory is 400
#[rt::test]
async fn create_in_a_missing_project_directory_is_400() {
    let h = harness().await;
    let res = h.post("/api/desktops", json!({ "projectPath": format!("{}/nope", h.root) })).await;
    assert_eq!(res.status_code, 400);
    h.app.close().await.unwrap();
}

/// create: keeps the client's projectPath beside its realpath; a first app's relative cwd resolves against the project
#[rt::test]
async fn create_keeps_the_clients_project_path_beside_its_realpath() {
    let h = harness().await;
    let res = h
        .post(
            "/api/desktops",
            json!({
                "projectPath": h.link,
                "title": "Editor",
                "size": { "width": 1600, "height": 900 },
                "app": { "command": "  xterm  ", "cwd": "sub", "env": { "FOO": "bar" } }
            }),
        )
        .await;
    assert_eq!(res.status_code, 200);
    let app = LaunchAppInput {
        command: "xterm".into(),
        cwd: format!("{}/sub", h.project),
        env: [("FOO".to_owned(), "bar".to_owned())].into(),
    };
    let expected = CreateDesktopInput {
        project_path: h.link.clone(),
        project_real_path: h.project.clone(),
        title: Some("Editor".into()),
        size: Some(RequestedDesktopSize { width: 1600.0, height: 900.0 }),
        app: Some(app),
        ..CreateDesktopInput::default()
    };
    assert_eq!(*h.desktops.create.borrow(), [expected]);
    h.app.close().await.unwrap();
}

/// create: 409 DESKTOP_UNAVAILABLE carries the install hint
#[rt::test]
async fn create_409_desktop_unavailable_carries_the_install_hint() {
    let h = harness().await;
    let hint = "sudo apt-get install -y tigervnc-standalone-server";
    let message = "Desktops need Xvnc on the server.";
    h.desktops.create_error.replace(Some(DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, message).with_hint(Some(hint.into()))));
    let res = h.post("/api/desktops", json!({ "projectPath": h.project })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(res.json().unwrap(), json!({ "code": DESKTOP_UNAVAILABLE_CODE, "message": message, "hint": hint }));
    h.app.close().await.unwrap();
}

/// host install: apt-get's failure reaches the client
#[rt::test]
async fn host_install_apt_gets_failure_reaches_the_client() {
    let h = harness().await;
    // (A path given several times is no path: not the status of the host.)
    assert_eq!(call(&h.app, "GET", "/api/desktops/host?projectPath=a&projectPath=b").await.status_code, 500);
    let res = call(&h.app, "POST", "/api/desktops/host/install").await;
    assert_eq!(res.status_code, 500);
    let body = res.json().unwrap();
    assert_eq!(body["code"], "DESKTOP_INSTALL_FAILED");
    assert!(body["message"].as_str().unwrap().contains("Unable to locate package openbox"));
    h.app.close().await.unwrap();
}

/// launch: cwd escaping the sandbox is 403
#[rt::test]
async fn launch_with_a_cwd_escaping_the_sandbox_is_403() {
    let h = harness().await;
    for cwd in ["../../../..", "/etc"] {
        let res = h.post("/api/desktops/d1/apps", json!({ "command": "xterm", "cwd": cwd })).await;
        assert_eq!(res.status_code, 403, "{cwd}");
    }
    assert!(h.desktops.launch.borrow().is_empty());
    h.app.close().await.unwrap();
}

/// launch: defaults cwd to the project
#[rt::test]
async fn launch_defaults_cwd_to_the_project() {
    let h = harness().await;
    let res = h.post("/api/desktops/d1/apps", json!({ "command": "xterm" })).await;
    assert_eq!(res.status_code, 200);
    let input = LaunchAppInput { command: "xterm".into(), cwd: h.project.clone(), ..LaunchAppInput::default() };
    assert_eq!(*h.desktops.launch.borrow(), [("d1".to_owned(), input)]);
    h.app.close().await.unwrap();
}

/// launch: command and env validation (400), never echoing a value
#[rt::test]
async fn launch_validates_command_and_env_never_echoing_a_value() {
    let h = harness().await;
    for payload in [
        json!({}),
        json!({ "command": "   " }),
        json!({ "command": "xterm\nrm -rf /" }),
        json!({ "command": "xterm\r" }),
        json!({ "command": "xterm\u{0}" }),
        json!({ "command": "x".repeat(4097) }),
        json!({ "command": "xterm", "env": { "BAD-KEY": "v" } }),
        json!({ "command": "xterm", "env": { "1ABC": "v" } }),
        json!({ "command": "xterm", "env": { "TOKEN": "sekrit-line-1\nsekrit-line-2" } }),
        json!({ "command": "xterm", "env": { "TOKEN": 5 } }),
        json!({ "command": "xterm", "cwd": "a\nb" }),
    ] {
        let res = h.post("/api/desktops/d1/apps", payload.clone()).await;
        assert_eq!(res.status_code, 400, "{payload}");
        assert_eq!(res.json().unwrap()["code"], "INVALID_REQUEST");
        assert!(!res.body().contains("sekrit"));
    }
    assert!(h.desktops.launch.borrow().is_empty());
    let ok = h.post("/api/desktops/d1/apps", json!({ "command": "x".repeat(4096), "env": { "_A1": "it's $fine" } })).await;
    assert_eq!(ok.status_code, 200);
    h.app.close().await.unwrap();
}

/// PATCH switches the video backend; anything but rfb/voxl (or another field) is 400; create passes video on
#[rt::test]
async fn patch_switches_the_video_backend_and_create_passes_video_on() {
    let h = harness().await;
    for (id, payload, status) in [
        ("d1", json!({ "video": "voxl" }), 200),
        ("d1", json!({ "video": "h264" }), 400),
        ("d1", json!({ "title": "x" }), 400),
        ("nope", json!({ "video": "rfb" }), 404),
    ] {
        let res = send(&h.app, "PATCH", &format!("/api/desktops/{id}"), &payload).await;
        assert_eq!(res.status_code, status, "{id} {payload}");
    }
    assert_eq!(*h.desktops.update.borrow(), [("d1".to_owned(), UpdateDesktopRequest { video: Some(DesktopVideoBackend::Voxl) })]);
    assert_eq!(h.post("/api/desktops", json!({ "projectPath": h.project, "video": "voxl" })).await.status_code, 200);
    assert_eq!(h.desktops.create.borrow().last().unwrap().video, Some(DesktopVideoBackend::Voxl));
    assert_eq!(h.post("/api/desktops", json!({ "projectPath": h.project, "video": "vnc" })).await.status_code, 400);
    h.app.close().await.unwrap();
}

/// unknown desktop ids are 404
#[rt::test]
async fn unknown_desktop_ids_are_404() {
    let h = harness().await;
    assert_eq!(h.post("/api/desktops/nope/apps", json!({ "command": "xterm" })).await.status_code, 404);
    assert_eq!(h.status("DELETE", "/api/desktops/nope").await, 404);
    assert_eq!(h.status("POST", "/api/desktops/nope/stop").await, 404);
    assert_eq!(h.status("DELETE", "/api/desktops/d1").await, 204);
    h.app.close().await.unwrap();
}

/// app log is text/plain
#[rt::test]
async fn app_log_is_text_plain() {
    let h = harness().await;
    let res = call(&h.app, "GET", "/api/desktops/d1/apps/a1/log").await;
    assert_eq!(res.status_code, 200);
    assert!(res.header("content-type").unwrap().starts_with("text/plain"));
    assert_eq!(res.body(), "line 1\nline 2\n");
    h.app.close().await.unwrap();
}

/// window action must be activate, maximize or close
#[rt::test]
async fn window_action_must_be_activate_maximize_or_close() {
    let h = harness().await;
    assert_eq!(h.status("POST", "/api/desktops/d1/windows/0x1/explode").await, 400);
    assert_eq!(h.status("POST", "/api/desktops/d1/windows/0x1/close").await, 204);
    h.app.close().await.unwrap();
}

/// list: projectPath is sandboxed and realpath'd; omitted lists all
#[rt::test]
async fn list_sandboxes_and_realpaths_the_project_path_and_lists_all_without_one() {
    let h = harness().await;
    assert_eq!(h.status("GET", "/api/desktops?projectPath=/etc").await, 403);
    h.status("GET", &format!("/api/desktops?projectPath={}", q(&h.link))).await;
    h.status("GET", "/api/desktops").await;
    assert_eq!(*h.desktops.list.borrow(), [(Some(h.link.clone()), Some(h.project.clone())), (None, None)]);
    h.app.close().await.unwrap();
}

/// suggestions need a sandboxed projectPath
#[rt::test]
async fn suggestions_need_a_sandboxed_project_path() {
    let h = harness().await;
    assert_eq!(h.status("GET", "/api/desktops/suggestions").await, 400);
    assert_eq!(h.status("GET", "/api/desktops/suggestions?projectPath=/etc").await, 403);
    let res = call(&h.app, "GET", &format!("/api/desktops/suggestions?projectPath={}", q(&h.project))).await;
    assert_eq!(res.status_code, 200);
    let body = res.json().unwrap();
    let mut keys: Vec<_> = body.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["entries", "executables", "recent"]);
    h.app.close().await.unwrap();
}

/// remote transport: desktop routes need the bearer
#[rt::test]
async fn remote_transport_desktop_routes_need_the_bearer() {
    let h = harness_with(REMOTE).await;
    assert_eq!(h.status("GET", "/api/desktops").await, 401);
    let authed = Inject::get("/api/desktops").header("authorization", h.auth.bearer.as_str());
    assert_eq!(h.app.inject(authed).await.unwrap().status_code, 200);
    h.app.close().await.unwrap();
}
