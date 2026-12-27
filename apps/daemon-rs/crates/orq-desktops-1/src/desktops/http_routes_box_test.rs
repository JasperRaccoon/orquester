//! Port of apps/daemon/src/desktops/http-routes.box.test.ts
//!
//! The desktop routes for box projects (boxes: Linux VM desktops): paths are realpath'd in the box and kept inside its project, the host
//! status answers for the box, macOS/Windows boxes are refused. The "box" is this machine (`local_box_connection`), so its project folder is a
//! temp dir here.
use super::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{DesktopAppStatus, DesktopAudioAvailability, DesktopBoxInfo, DesktopSize, DesktopStatus, BoxOs};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{box_record, fake_boxes};
use orq_config_3::config_pkg::StoredBoxProject;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use rt::uri::encode_uri_component;
use std::cell::{Cell, RefCell};

fn host_status() -> DesktopHostStatus {
    DesktopHostStatus { available: true, audio_available: true, ffmpeg_pulse: true, ffmpeg_opus: true, tmux_usable: true, ..Default::default() }
}
fn box_status() -> DesktopHostStatus {
    let install_hint = Some("Orquester installs the desktop packages in the VM when a desktop opens.".into());
    DesktopHostStatus { available: false, install_hint, ..host_status() }
}

fn summary(project_path: &str, r#box: Option<DesktopBoxInfo>) -> DesktopSummary {
    DesktopSummary {
        id: "d1".into(),
        project_path: project_path.into(),
        title: "Desktop".into(),
        order: 0,
        created_at: "2026-10-22T00:00:00.000Z".into(),
        display: Some(1),
        size: DesktopSize { width: 1280, height: 800 },
        render_threads: 4,
        status: DesktopStatus::Running,
        audio: DesktopAudioAvailability::Unavailable,
        apps: Vec::new(),
        windows: Vec::new(),
        active_window_id: None,
        r#box,
        error: None,
        status_detail: None,
        control: None,
        video: None,
        voxl: None,
    }
}

/// The service, recording what the routes ask of it.
struct FakeDesktops {
    desktop: DesktopSummary,
    create: RefCell<Vec<CreateDesktopInput>>,
    launch: RefCell<Vec<LaunchAppInput>>,
    box_status: RefCell<Vec<String>>,
    host_status: Cell<usize>,
}
fn not_modelled<T>() -> Result<T> {
    Err(Error::new("not modelled by the fake desktops"))
}
#[async_trait(?Send)]
impl DesktopRoutesService for FakeDesktops {
    async fn host_status(&self) -> Result<DesktopHostStatus> {
        self.host_status.set(self.host_status.get() + 1);
        Ok(host_status())
    }
    async fn install_host(&self) -> Result<DesktopHostStatus> {
        not_modelled()
    }
    async fn box_host_status(&self, box_id: &str) -> Result<DesktopHostStatus> {
        self.box_status.borrow_mut().push(box_id.into());
        Ok(box_status())
    }
    fn list(&self, _project_path: Option<&str>, _project_real_path: Option<&str>) -> Vec<DesktopSummary> {
        vec![self.desktop.clone()]
    }
    fn get(&self, id: &str) -> Option<DesktopSummary> {
        (id == "d1").then(|| self.desktop.clone())
    }
    fn recent_launches(&self, _project_path: &str) -> Vec<RecentLaunch> {
        Vec::new()
    }
    async fn create(&self, input: CreateDesktopInput) -> Result<DesktopSummary> {
        self.create.borrow_mut().push(input);
        Ok(self.desktop.clone())
    }
    async fn stop(&self, _id: &str) -> Result<DesktopSummary> {
        not_modelled()
    }
    async fn restart(&self, _id: &str) -> Result<DesktopSummary> {
        not_modelled()
    }
    async fn update(&self, _id: &str, _request: UpdateDesktopRequest) -> Result<DesktopSummary> {
        not_modelled()
    }
    async fn close(&self, _id: &str) -> Result<()> {
        not_modelled()
    }
    async fn launch_app(&self, _id: &str, input: LaunchAppInput) -> Result<DesktopAppSummary> {
        self.launch.borrow_mut().push(input.clone());
        Ok(DesktopAppSummary {
            id: "a1".into(),
            desktop_id: "d1".into(),
            command: input.command,
            cwd: input.cwd,
            env: input.env,
            status: DesktopAppStatus::Starting,
            exit_code: None,
            started_at: String::new(),
            exited_at: None,
        })
    }
    fn stop_app(&self, _id: &str, _app_id: &str, _force: bool) -> Result<()> {
        not_modelled()
    }
    async fn app_log(&self, _id: &str, _app_id: &str) -> Result<String> {
        not_modelled()
    }
    async fn window_action(&self, _id: &str, _window_id: &str, _action: DesktopWindowAction) -> Result<()> {
        not_modelled()
    }
}
#[async_trait(?Send)]
impl DesktopAutomationRoutesService for FakeDesktops {
    async fn run_action(&self, _id: &str, _request: &Value, _signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        not_modelled()
    }
    fn set_control(&self, _id: &str, _controller: Option<DesktopController>) -> Result<DesktopSummary> {
        not_modelled()
    }
    fn action_log(&self, _id: &str) -> Result<DesktopActionLogResponse> {
        not_modelled()
    }
    async fn screenshot(&self, _id: &str, _screenshot_id: &str) -> Result<DesktopScreenshotImage> {
        not_modelled()
    }
}

struct Harness {
    app: Fastify,
    temp: TempDir,
    root: String,
    project: String,
    host_project: String,
    home: String,
    connection: Rc<LocalBoxConnection>,
    calls: Rc<FakeDesktops>,
}
impl Harness {
    fn new(os: BoxOs, desktop_box: Option<DesktopBoxInfo>) -> Self {
        let temp = temp_dir("orq-desktop-box-routes-");
        let root = sync::realpath(temp.path()).unwrap();
        let (project, host_project, home) = (format!("{root}/ws/vm"), format!("{root}/ws/local"), format!("{root}/box-home"));
        for dir in [format!("{project}/sub"), host_project.clone(), format!("{home}/.local/share/applications")] {
            sync::mkdir(&dir, rt::fs::MkdirOptions::RECURSIVE).unwrap();
        }
        let connection = local_box_connection(LocalBoxConnectionOptions {
            box_id: Some("b1".into()),
            sys: BoxSysInfoOverrides { os: Some(os), home: Some(home.clone()), ..Default::default() },
            ..Default::default()
        });
        let boxes = fake_boxes();
        let project_of = StoredBoxProject { path: project.clone(), ..Default::default() };
        boxes.add(box_record("b1", |record| record.project = Some(Some(project_of))), Some(connection.clone()));
        let calls = Rc::new(FakeDesktops {
            desktop: summary(&project, desktop_box),
            create: RefCell::default(),
            launch: RefCell::default(),
            box_status: RefCell::default(),
            host_status: Cell::new(0),
        });
        let app = Fastify::new(FastifyOptions::default());
        let (fs_root, registry) = (root.clone(), boxes.registry.clone());
        let deps = DesktopRoutesDeps {
            desktops: calls.clone(),
            fs_root: Rc::new(move || fs_root.clone()),
            boxes: Some(Rc::new(move || Some(registry.clone()))),
        };
        register_desktop_http_routes(&app, deps);
        Self { app, temp, root, project, host_project, home, connection, calls }
    }
    fn linux() -> Self {
        Self::new(BoxOs::Linux, Some(DesktopBoxInfo { id: "b1".into(), connected: true }))
    }
    async fn get(&self, url: &str) -> InjectResponse {
        self.app.inject(url).await.unwrap()
    }
    async fn get_of(&self, route: &str, project_path: &str) -> InjectResponse {
        self.get(&format!("{route}?projectPath={}", encode_uri_component(project_path))).await
    }
    async fn post(&self, url: &str, payload: Value) -> InjectResponse {
        self.app.inject(Inject::post(url).payload(payload)).await.unwrap()
    }
    async fn done(self) {
        self.app.close().await.unwrap();
    }
}

/// host status: a box project's is its VM's; a host project's and the bare route stay the host's
#[rt::test]
async fn host_status_answers_for_the_projects_machine() {
    let h = Harness::linux();
    let r#box = h.get_of("/api/desktops/host", &h.project).await;
    assert_eq!(r#box.status_code, 200);
    assert_eq!(r#box.json().unwrap(), serde_json::to_value(box_status()).unwrap());
    assert_eq!(*h.calls.box_status.borrow(), ["b1"]);
    let host = serde_json::to_value(host_status()).unwrap();
    assert_eq!(h.get_of("/api/desktops/host", &h.host_project).await.json().unwrap(), host);
    assert_eq!(h.get("/api/desktops/host").await.json().unwrap(), host);
    assert_eq!(h.calls.host_status.get(), 2);
    assert_eq!(h.get_of("/api/desktops/host", "/etc").await.status_code, 403);
    h.done().await;
}

/// create in a Linux box project: the project and the first app's cwd are realpath'd and contained in the box
#[rt::test]
async fn create_contains_the_project_and_cwd_in_the_box() {
    let h = Harness::linux();
    let app = json!({ "command": "xterm", "cwd": "sub" });
    let created = h.post("/api/desktops", json!({ "projectPath": rt::path::join(&[&h.project, "sub", ".."]), "app": app })).await;
    assert_eq!(created.status_code, 200, "{}", created.body());
    assert_eq!(h.calls.create.borrow().len(), 1);
    let input = h.calls.create.borrow()[0].clone();
    assert_eq!(input.box_id.as_deref(), Some("b1"));
    assert_eq!(input.project_real_path, h.project);
    assert_eq!(input.app.unwrap().cwd, format!("{}/sub", h.project));
    assert!(h.connection.calls.borrow().iter().any(|call| call.method == "fs.realpath"), "resolved in the box");

    // A link in the project that leads out of it is refused, as the file routes do.
    sync::symlink(&h.root, &format!("{}/out", h.project)).unwrap();
    let escape = h.post("/api/desktops", json!({ "projectPath": h.project, "app": { "command": "xterm", "cwd": "out" } })).await;
    assert_eq!(escape.status_code, 403);
    assert_eq!(escape.json().unwrap()["code"], "FS_FORBIDDEN");
    let not_dir = h.post("/api/desktops", json!({ "projectPath": format!("{}/missing", h.project) })).await;
    assert_eq!(not_dir.status_code, 400);
    assert_eq!(h.calls.create.borrow().len(), 1);
    h.done().await;
}

/// a box project whose VM is not connected answers 409 BOX_NOT_READY
#[rt::test]
async fn a_disconnected_vm_answers_box_not_ready() {
    let h = Harness::linux();
    h.connection.set_connected(false);
    let refused = h.post("/api/desktops", json!({ "projectPath": h.project })).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(refused.json().unwrap()["code"], "BOX_NOT_READY");
    // The tab list still answers from the host (a VM project's tabs list while its VM is away).
    assert_eq!(h.get_of("/api/desktops", &h.project).await.status_code, 200);
    h.done().await;
}

/// macOS and Windows box projects are refused: no desktop, no suggestions, a status saying why
#[rt::test]
async fn macos_and_windows_boxes_are_refused() {
    for (os, name) in [(BoxOs::Darwin, "macOS"), (BoxOs::Win32, "Windows")] {
        let h = Harness::new(os, Some(DesktopBoxInfo { id: "b1".into(), connected: true }));
        let create = h.post("/api/desktops", json!({ "projectPath": h.project })).await;
        assert_eq!(create.status_code, 409);
        let body = create.json().unwrap();
        assert_eq!(body["code"], DESKTOP_UNAVAILABLE_CODE);
        assert!(body["message"].as_str().unwrap().contains("only in Linux VMs"));
        assert_eq!(h.get_of("/api/desktops/suggestions", &h.project).await.status_code, 409);
        let status = h.get_of("/api/desktops/host", &h.project).await.json().unwrap();
        assert_eq!(status["available"], false);
        assert_eq!(status["installHint"], Value::Null);
        assert!(status["warnings"][0].as_str().unwrap().contains(name));
        assert_eq!(h.calls.create.borrow().len(), 0);
        assert!(h.calls.box_status.borrow().is_empty());
        h.done().await;
    }
}

/// a VM desktop's app cwd is checked in its VM; a desktop that runs elsewhere than its project is refused
#[rt::test]
async fn a_vm_desktops_app_cwd_is_checked_in_its_vm() {
    let h = Harness::linux();
    let launched = h.post("/api/desktops/d1/apps", json!({ "command": "xterm", "cwd": "sub" })).await;
    assert_eq!(launched.status_code, 200, "{}", launched.body());
    assert_eq!(*h.calls.launch.borrow(), [LaunchAppInput { command: "xterm".into(), cwd: format!("{}/sub", h.project), env: Env::new() }]);
    let outside = h.post("/api/desktops/d1/apps", json!({ "command": "xterm", "cwd": h.root })).await;
    assert_eq!(outside.status_code, 403);
    h.done().await;

    let mismatched = Harness::new(BoxOs::Linux, None);
    let refused = mismatched.post("/api/desktops/d1/apps", json!({ "command": "xterm" })).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(refused.json().unwrap()["code"], "DESKTOP_BOX_MISMATCH");
    mismatched.done().await;
}

/// suggestions of a VM project are the VM's: its user's .desktop apps and the project's executables there
#[rt::test]
async fn suggestions_of_a_vm_project_are_the_vms() {
    let h = Harness::linux();
    let entry = "[Desktop Entry]\nType=Application\nName=VM Editor\nExec=vm-editor %F\n";
    sync::write_file(&format!("{}/.local/share/applications/vm-editor.desktop", h.home), entry).unwrap();
    let game = h.temp.write("ws/vm/bin/game", "#!/bin/sh\n");
    sync::chmod(&game, 0o755).unwrap();
    let answered = h.get_of("/api/desktops/suggestions", &h.project).await;
    assert_eq!(answered.status_code, 200, "{}", answered.body());
    let body = answered.json().unwrap();
    let is_editor = |entry: &Value| entry["name"] == "VM Editor" && entry["command"] == "vm-editor" && entry["source"] == "user";
    assert!(body["entries"].as_array().unwrap().iter().any(is_editor));
    assert_eq!(body["executables"], json!(["bin/game"]));
    assert!(h.connection.calls.borrow().iter().any(|call| call.method == "fs.readdir"), "read through the box");
    h.done().await;
}
