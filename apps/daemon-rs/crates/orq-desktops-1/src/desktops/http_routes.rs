//! Port of apps/daemon/src/desktops/http-routes.ts
use super::host_env::is_reserved_app_env_key;
use super::manager::{CreateDesktopInput, DesktopManager, LaunchAppInput, RequestedDesktopSize};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use orq_api_5::api_pkg::{
    DESKTOP_CLIPBOARD_MAX_BYTES, DESKTOP_ENV_KEY_PATTERN, DESKTOP_MAX_COMMAND_LENGTH, DESKTOP_UNAVAILABLE_CODE, DesktopActionLogResponse,
    DesktopActionResponse, DesktopAppSummary, DesktopController, DesktopHostStatus, DesktopSuggestionsResponse, DesktopSummary, DesktopVideoBackend,
    DesktopWindowAction, RecentLaunch, UpdateDesktopRequest, desktop_routes,
};
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_remote_1::boxes::remote::desktop::suggestions::{BOX_DESKTOP_MAX_BUILD_DIRS, box_desktop_refusal, box_suggestions_fs};
use orq_boxes_remote_1::boxes::remote::fs::errors::BoxFsUnavailableError;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{ProjectFs, ProjectFsEntryKind, ProjectFsLocation, ProjectFsStatOptions, locate_project_fs};
use orq_boxes_remote_2::boxes::remote::fs::routes::host_realpath;
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_desktops_automation_1::desktops::errors::DesktopError;
use orq_desktops_automation_1::desktops::screenshots::DesktopScreenshotImage;
use orq_desktops_x11_1::desktops::suggestions::{HostSuggestionsFs, desktop_entry_dirs, find_project_executables, scan_desktop_entries};
use rt::abort::{AbortController, AbortSignal};
use rt::http::HeaderValue;
use rt::path::{is_absolute, posix, resolve};
use rt::process::Env;
use rt::{Error, Result, str16};
use serde::Deserialize;
use serde_json::{Value, json};
use std::rc::Rc;
use zod::{IssueData, ZodError, ZodParams, z};

/// The manager surface the routes use (a stub in the route tests); each is [`DesktopManager`]'s method of that name.
#[async_trait(?Send)]
pub trait DesktopRoutesService: DesktopAutomationRoutesService {
    async fn host_status(&self) -> Result<DesktopHostStatus>;
    async fn install_host(&self) -> Result<DesktopHostStatus>;
    async fn box_host_status(&self, box_id: &str) -> Result<DesktopHostStatus>;
    fn list(&self, project_path: Option<&str>, project_real_path: Option<&str>) -> Vec<DesktopSummary>;
    fn get(&self, id: &str) -> Option<DesktopSummary>;
    fn recent_launches(&self, project_path: &str) -> Vec<RecentLaunch>;
    async fn create(&self, input: CreateDesktopInput) -> Result<DesktopSummary>;
    async fn stop(&self, id: &str) -> Result<DesktopSummary>;
    async fn restart(&self, id: &str) -> Result<DesktopSummary>;
    async fn update(&self, id: &str, request: UpdateDesktopRequest) -> Result<DesktopSummary>;
    async fn close(&self, id: &str) -> Result<()>;
    async fn launch_app(&self, id: &str, input: LaunchAppInput) -> Result<DesktopAppSummary>;
    fn stop_app(&self, id: &str, app_id: &str, force: bool) -> Result<()>;
    async fn app_log(&self, id: &str, app_id: &str) -> Result<String>;
    async fn window_action(&self, id: &str, window_id: &str, action: DesktopWindowAction) -> Result<()>;
}

/// Automation, control and the action log (spec 2026-11-10 §2.4); each is [`DesktopManager`]'s method of that name.
#[async_trait(?Send)]
pub trait DesktopAutomationRoutesService {
    /// `request`: a `DesktopActionRequest`, validated by the service (no body: `Null`).
    async fn run_action(&self, id: &str, request: &Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse>;
    fn set_control(&self, id: &str, controller: Option<DesktopController>) -> Result<DesktopSummary>;
    fn action_log(&self, id: &str) -> Result<DesktopActionLogResponse>;
    async fn screenshot(&self, id: &str, screenshot_id: &str) -> Result<DesktopScreenshotImage>;
}

#[async_trait(?Send)]
impl DesktopRoutesService for DesktopManager {
    async fn host_status(&self) -> Result<DesktopHostStatus> {
        DesktopManager::host_status(self).await
    }
    async fn install_host(&self) -> Result<DesktopHostStatus> {
        DesktopManager::install_host(self).await
    }
    async fn box_host_status(&self, box_id: &str) -> Result<DesktopHostStatus> {
        DesktopManager::box_host_status(self, box_id).await
    }
    fn list(&self, project_path: Option<&str>, project_real_path: Option<&str>) -> Vec<DesktopSummary> {
        DesktopManager::list(self, project_path, project_real_path)
    }
    fn get(&self, id: &str) -> Option<DesktopSummary> {
        DesktopManager::get(self, id)
    }
    fn recent_launches(&self, project_path: &str) -> Vec<RecentLaunch> {
        DesktopManager::recent_launches(self, project_path)
    }
    async fn create(&self, input: CreateDesktopInput) -> Result<DesktopSummary> {
        DesktopManager::create(self, input).await
    }
    async fn stop(&self, id: &str) -> Result<DesktopSummary> {
        DesktopManager::stop(self, id).await
    }
    async fn restart(&self, id: &str) -> Result<DesktopSummary> {
        DesktopManager::restart(self, id).await
    }
    async fn update(&self, id: &str, request: UpdateDesktopRequest) -> Result<DesktopSummary> {
        DesktopManager::update(self, id, request).await
    }
    async fn close(&self, id: &str) -> Result<()> {
        DesktopManager::close(self, id).await
    }
    async fn launch_app(&self, id: &str, input: LaunchAppInput) -> Result<DesktopAppSummary> {
        DesktopManager::launch_app(self, id, input).await
    }
    fn stop_app(&self, id: &str, app_id: &str, force: bool) -> Result<()> {
        DesktopManager::stop_app(self, id, app_id, force)
    }
    async fn app_log(&self, id: &str, app_id: &str) -> Result<String> {
        DesktopManager::app_log(self, id, app_id).await
    }
    async fn window_action(&self, id: &str, window_id: &str, action: DesktopWindowAction) -> Result<()> {
        DesktopManager::window_action(self, id, window_id, action).await
    }
}
#[async_trait(?Send)]
impl DesktopAutomationRoutesService for DesktopManager {
    async fn run_action(&self, id: &str, request: &Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        DesktopManager::run_action(self, id, request, signal).await
    }
    fn set_control(&self, id: &str, controller: Option<DesktopController>) -> Result<DesktopSummary> {
        DesktopManager::set_control(self, id, controller)
    }
    fn action_log(&self, id: &str) -> Result<DesktopActionLogResponse> {
        DesktopManager::action_log(self, id)
    }
    async fn screenshot(&self, id: &str, screenshot_id: &str) -> Result<DesktopScreenshotImage> {
        DesktopManager::screenshot(self, id, screenshot_id).await
    }
}

/// [`register_desktop_http_routes`]'s dependencies.
#[derive(Clone)]
pub struct DesktopRoutesDeps {
    pub desktops: Rc<dyn DesktopRoutesService>,
    /// The file browser's sandbox root; a getter because PUT /api/config/daemon can move it.
    pub fs_root: Rc<dyn Fn() -> String>,
    /// boxes: where projects live. A box project's paths are checked in its VM (inside the project, as strictly as the host's), and its
    /// desktops run there. Absent: every project is this machine's.
    pub boxes: Option<Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>>,
}

/// Where a request's project lives: this machine, or a Linux VM (its paths checked there).
type DesktopPlace = ProjectFsLocation;

const MAX_ENV_VARS: usize = 256;
/// UTF-16 units.
const MAX_TITLE_LENGTH: i64 = 200;

fn single_line(value: &str) -> bool {
    !value.contains(['\n', '\r', '\0'])
}

/// A clipboard_set of the largest text, however JSON escapes it (≤ 6 bytes per byte), fits.
const ACTION_BODY_LIMIT: usize = DESKTOP_CLIPBOARD_MAX_BYTES * 6 + 64 * 1024;

/// Screenshot ids never change what they name.
const SCREENSHOT_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

/// `GET desktop_routes::screenshot` as registered.
pub const DESKTOP_SCREENSHOT_ROUTE_PATTERN: &str = "/api/desktops/:id/screenshots/:screenshotId";

/// Whether a request may authenticate with `?token=` (as `device_query_token_allowed`): a GET/HEAD of a kept screenshot, which a chat row's
/// `<img>` loads without a header. Nothing else here.
pub fn desktop_query_token_allowed(method: &str, route_path: Option<&str>) -> bool {
    (method == "GET" || method == "HEAD") && route_path == Some(DESKTOP_SCREENSHOT_ROUTE_PATTERN)
}

fn one_of(names: impl IntoIterator<Item = &'static str>, message: &str) -> zod::Schema {
    z::enum_(names).params(ZodParams { message: Some(message.into()), ..Default::default() })
}
fn video_schema() -> zod::Schema {
    one_of(["rfb", "voxl"], "video must be rfb or voxl").optional()
}

zod::schema! {
    static CONTROL_SCHEMA = z::object([("controller", z::enum_(["agent", "user"]).nullable())]).strict();

    // Launch values may be credentials: no message below ever echoes a value (and the request logger only logs method + redacted URL, never
    // bodies).
    static LAUNCH_SCHEMA = z::object([
        (
            "command",
            z::string()
                .refine(|command| single_line(command.str()), "command must be a single line")
                .transform(|command| Value::from(str16::trim(command.str())))
                .refine(|command| !command.str().is_empty(), "command is required")
                .refine(
                    |command| str16::len(command.str()) <= DESKTOP_MAX_COMMAND_LENGTH,
                    format!("command is longer than {DESKTOP_MAX_COMMAND_LENGTH} characters"),
                ),
        ),
        ("cwd", z::string().refine(|cwd| single_line(cwd.str()), "cwd must be a single line").optional()),
        (
            "env",
            z::record_of(z::string())
                .super_refine(|env, ctx| {
                    let Some(entries) = env.as_object() else { return };
                    if entries.len() > MAX_ENV_VARS {
                        ctx.add_issue(IssueData::custom(format!("at most {MAX_ENV_VARS} environment variables")));
                    }
                    for (key, value) in entries {
                        if !DESKTOP_ENV_KEY_PATTERN.test(key) {
                            ctx.add_issue(IssueData::custom("environment variable names must match [A-Za-z_][A-Za-z0-9_]*"));
                        } else if is_reserved_app_env_key(key) {
                            ctx.add_issue(IssueData::custom(format!("{key} is reserved (names starting with __orq_ or ORQ_APP_)")));
                        } else if value.as_str().is_some_and(|value| !single_line(value)) {
                            ctx.add_issue(IssueData::custom(format!("the value of {key} must be a single line")));
                        }
                    }
                })
                .optional(),
        ),
    ]);

    static CREATE_SCHEMA = z::object([
        ("projectPath", z::string().min(1).message("projectPath is required")),
        (
            "title",
            z::string()
                .max(MAX_TITLE_LENGTH)
                .message(format!("title is longer than {MAX_TITLE_LENGTH} characters"))
                .refine(|title| single_line(title.str()), "title must be a single line")
                .optional(),
        ),
        // Clamped to the display bounds by the record schema.
        ("size", z::object([("width", z::number().finite()), ("height", z::number().finite())]).optional()),
        ("renderThreads", z::number().int().min(1).optional()),
        ("app", LAUNCH_SCHEMA.optional()),
        ("video", video_schema()),
    ]);

    /// PATCH [`desktop_routes::desktop`] (`UpdateDesktopRequest`).
    static UPDATE_SCHEMA = z::object([("video", video_schema())]).strict();

    static WINDOW_ACTION_SCHEMA = one_of(["activate", "maximize", "close"], "action must be activate, maximize or close");
}

/// What [`struct@LAUNCH_SCHEMA`] answers.
#[derive(Deserialize)]
struct LaunchBody {
    command: String,
    cwd: Option<String>,
    env: Option<Env>,
}
/// What [`struct@CREATE_SCHEMA`] answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    project_path: String,
    title: Option<String>,
    size: Option<SizeBody>,
    render_threads: Option<f64>,
    app: Option<LaunchBody>,
    video: Option<DesktopVideoBackend>,
}
#[derive(Deserialize)]
struct SizeBody {
    width: f64,
    height: f64,
}

fn invalid_request(message: impl Into<String>) -> Error {
    DesktopError::new(400, "INVALID_REQUEST", message).into()
}

/// The realpath of a directory inside the fs root ([`FsSandboxError`] outside it; 400 when not a directory).
async fn sandboxed_dir(fs_root: &str, path: &str, field: &str) -> Result<String> {
    let real = assert_inside_fs_root(fs_root, path).await?;
    if !rt::fs::stat(&real).await.is_ok_and(|info| info.is_directory()) {
        return Err(invalid_request(format!("{field} is not a directory.")));
    }
    Ok(real)
}

/// boxes: where `path` lives. A box project (or a path in one) is the box's, refused while the box cannot be reached (409/410); a host path
/// that only leads into a box project through a link is refused (403), as the file routes do.
async fn place_of(deps: &DesktopRoutesDeps, path: &str) -> Result<DesktopPlace> {
    let Some(registry) = deps.boxes.as_ref().and_then(|boxes| boxes()).filter(|_| is_absolute(path)) else { return Ok(DesktopPlace::Host) };
    let target = posix::resolve(&[path]);
    let location = locate_project_fs(Some(&*registry), &target)?;
    if matches!(location, DesktopPlace::Box { .. }) {
        return Ok(location);
    }
    if matches!(locate_project_fs(Some(&*registry), &host_realpath(&target).await)?, DesktopPlace::Box { .. }) {
        return Err(FsSandboxError::new("This path leads into a VM project through a link: use the project's own path.").into());
    }
    Ok(DesktopPlace::Host)
}

/// boxes: the status of a VM that cannot run desktops at all: nothing to install, the reason as its warning.
fn unavailable_status(reason: String) -> DesktopHostStatus {
    DesktopHostStatus {
        available: false,
        audio_available: false,
        tools: Vec::new(),
        ffmpeg_pulse: false,
        ffmpeg_opus: false,
        render_node: false,
        tmux_usable: false,
        warnings: vec![reason],
        install_hint: None,
        ..Default::default()
    }
}

/// boxes: desktops run only in Linux VMs (refused for macOS and Windows ones, 409).
fn require_desktop_place(place: &DesktopPlace) -> Result<()> {
    let DesktopPlace::Box { fs, .. } = place else { return Ok(()) };
    match box_desktop_refusal(fs.connection.sys().os) {
        Some(refusal) => Err(DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, refusal).into()),
        None => Ok(()),
    }
}

/// [`sandboxed_dir`] where the project lives: in a VM, the project's folder must be inside the fs root (its host stub) and the path inside the
/// folder, realpath'd in the VM.
async fn sandboxed_dir_in(place: &DesktopPlace, fs_root: &str, path: &str, field: &str) -> Result<String> {
    let DesktopPlace::Box { project_root, fs, .. } = place else { return sandboxed_dir(fs_root, path, field).await };
    assert_inside_fs_root(fs_root, project_root).await?;
    let real = fs.assert_inside(project_root, path).await?;
    let info = fs.stat(&real, ProjectFsStatOptions::default()).await?;
    if info.is_none_or(|info| info.kind != ProjectFsEntryKind::Dir) {
        return Err(invalid_request(format!("{field} is not a directory.")));
    }
    Ok(real)
}

/// A launch request → the manager's input: `cwd` resolved against the project, sandboxed, realpath'd.
async fn launch_input(place: &DesktopPlace, fs_root: &str, project_path: &str, request: LaunchBody) -> Result<LaunchAppInput> {
    let cwd = match request.cwd.as_deref().map(str16::trim).filter(|cwd| !cwd.is_empty()) {
        Some(cwd) if is_absolute(cwd) => cwd.to_owned(),
        Some(cwd) => resolve(&[project_path, cwd]),
        None => project_path.to_owned(),
    };
    Ok(LaunchAppInput {
        command: request.command,
        cwd: sandboxed_dir_in(place, fs_root, &cwd, "cwd").await?,
        env: request.env.unwrap_or_default(),
    })
}

fn send_error(reply: &Reply, error: &Error) -> Result<Payload> {
    if error.is::<FsSandboxError>() {
        return reply.code(403).send(json!({ "code": "FS_FORBIDDEN", "message": error.message() }));
    }
    if let Some(unavailable) = error.downcast_ref::<BoxFsUnavailableError>() {
        return reply.code(unavailable.status()).send(json!({ "code": unavailable.code, "message": error.message() }));
    }
    if let Some(invalid) = error.downcast_ref::<ZodError>() {
        let issues = invalid.issues.iter().map(|issue| {
            let at = if issue.path.is_empty() { String::new() } else { format!("{}: ", issue.path_join(".")) };
            format!("{at}{}", issue.message)
        });
        return reply.code(400).send(json!({ "code": "INVALID_REQUEST", "message": issues.collect::<Vec<_>>().join("; ") }));
    }
    if let Some(refused) = error.downcast_ref::<DesktopError>() {
        let mut body = json!({ "code": refused.code, "message": error.message() });
        if refused.code == DESKTOP_UNAVAILABLE_CODE {
            body["hint"] = json!(refused.hint);
        }
        return reply.code(refused.status.into()).send(body);
    }
    reply.code(500).send(json!({ "code": "DESKTOP_ERROR", "message": error.message() }))
}

/// What a route answers: its payload, or the error as the routes spell it.
fn answer(reply: &Reply, outcome: Result<Payload>) -> Result<Payload> {
    outcome.or_else(|error| send_error(reply, &error))
}
fn no_content(reply: &Reply) -> Result<Payload> {
    reply.code(204).send(())
}
/// `request.body ?? {}`.
fn body_of(request: &Request) -> Value {
    request.body_value().filter(|body| !body.is_null()).unwrap_or_else(|| json!({}))
}
/// `request.query.projectPath`, when not empty. Given several times it is a list: the error of the `argument` it is read as.
fn project_path_of(request: &Request, argument: &str) -> Result<Option<String>> {
    match request.query().value("projectPath") {
        Some(HeaderValue::Many(paths)) => Err(rt::json::not_a_string(argument, Some(&paths.clone().into()))),
        path => Ok(path.map(ToString::to_string).filter(|path| !path.is_empty())),
    }
}

/// The desktop REST routes (desktop spec §7.1), on both transports like the browser routes. `projectPath` and every `cwd` pass
/// `assert_inside_fs_root`, and the manager keeps the realpath next to the client's spelling (the UI's project key). The live view rides the
/// WebSocket routes (ws_routes.rs).
///
/// boxes: for a Linux box project those paths are realpath'd in its VM and kept inside the project there (`BoxProjectFs::assert_inside`, as
/// the file routes); macOS and Windows box projects are refused (409). The list route stays a host check, so a VM project's tabs list while
/// its VM is away.
pub fn register_desktop_http_routes(app: &Fastify, deps: DesktopRoutesDeps) {
    // boxes: `?projectPath=` answers for the machine that project's desktops run on.
    let of = deps.clone();
    app.get(desktop_routes::HOST, move |request, reply| {
        let deps = of.clone();
        async move { answer(&reply, host_status(&deps, &request).await) }
    });

    // This host's packages only: a VM installs its own when a desktop opens.
    let desktops = deps.desktops.clone();
    app.post(desktop_routes::HOST_INSTALL, move |_, reply| {
        let desktops = desktops.clone();
        async move { answer(&reply, desktops.install_host().await.map(|status| Payload::json(&status))) }
    });

    let of = deps.clone();
    app.get(desktop_routes::LIST, move |request, reply| {
        let deps = of.clone();
        async move { answer(&reply, list(&deps, &request).await) }
    });

    let of = deps.clone();
    app.get(desktop_routes::SUGGESTIONS, move |request, reply| {
        let deps = of.clone();
        async move { answer(&reply, suggestions(&deps, &request).await) }
    });

    let of = deps.clone();
    app.post(desktop_routes::CREATE, move |request, reply| {
        let deps = of.clone();
        async move { answer(&reply, create(&deps, &request).await) }
    });

    let desktops = deps.desktops.clone();
    app.post("/api/desktops/:id/stop", move |request, reply| {
        let desktops = desktops.clone();
        async move { answer(&reply, desktops.stop(request.param("id")).await.map(|desktop| Payload::json(&desktop))) }
    });

    let desktops = deps.desktops.clone();
    app.post("/api/desktops/:id/restart", move |request, reply| {
        let desktops = desktops.clone();
        async move { answer(&reply, desktops.restart(request.param("id")).await.map(|desktop| Payload::json(&desktop))) }
    });

    // Switch the video backend: only the stream restarts, never the desktop or its apps.
    let desktops = deps.desktops.clone();
    app.patch("/api/desktops/:id", move |request, reply| {
        let desktops = desktops.clone();
        async move {
            let updated = async {
                let body = UPDATE_SCHEMA.parse_as(&body_of(&request))?;
                Ok(Payload::json(&desktops.update(request.param("id"), body).await?))
            };
            answer(&reply, updated.await)
        }
    });

    let desktops = deps.desktops.clone();
    app.delete("/api/desktops/:id", move |request, reply| {
        let desktops = desktops.clone();
        async move { answer(&reply, desktops.close(request.param("id")).await.and_then(|()| no_content(&reply))) }
    });

    let of = deps.clone();
    app.post("/api/desktops/:id/apps", move |request, reply| {
        let deps = of.clone();
        async move { answer(&reply, launch_app(&deps, &request).await) }
    });

    let desktops = deps.desktops.clone();
    app.delete("/api/desktops/:id/apps/:appId", move |request, reply| {
        let desktops = desktops.clone();
        async move {
            let force = matches!(request.query_str("force").as_deref(), Some("1" | "true"));
            let stopped = desktops.stop_app(request.param("id"), request.param("appId"), force);
            answer(&reply, stopped.and_then(|()| no_content(&reply)))
        }
    });

    let desktops = deps.desktops.clone();
    app.get("/api/desktops/:id/apps/:appId/log", move |request, reply| {
        let desktops = desktops.clone();
        async move {
            let text = desktops.app_log(request.param("id"), request.param("appId")).await;
            answer(&reply, text.and_then(|text| reply.type_("text/plain; charset=utf-8").send(text)))
        }
    });

    let desktops = deps.desktops.clone();
    app.post("/api/desktops/:id/windows/:windowId/:action", move |request, reply| {
        let desktops = desktops.clone();
        async move {
            let acted = async {
                let action: DesktopWindowAction = WINDOW_ACTION_SCHEMA.parse_as(&Value::from(request.param("action")))?;
                desktops.window_action(request.param("id"), request.param("windowId"), action).await?;
                no_content(&reply)
            };
            answer(&reply, acted.await)
        }
    });

    register_desktop_automation_routes(app, deps.desktops);
}

async fn host_status(deps: &DesktopRoutesDeps, request: &Request) -> Result<Payload> {
    let Some(project_path) = project_path_of(request, "paths[0]")? else { return Ok(Payload::json(&deps.desktops.host_status().await?)) };
    assert_inside_fs_root(&(deps.fs_root)(), &project_path).await?;
    let DesktopPlace::Box { box_id, fs, .. } = place_of(deps, &project_path).await? else {
        return Ok(Payload::json(&deps.desktops.host_status().await?));
    };
    match box_desktop_refusal(fs.connection.sys().os) {
        Some(refusal) => Ok(Payload::json(&unavailable_status(refusal))),
        None => Ok(Payload::json(&deps.desktops.box_host_status(&box_id).await?)),
    }
}

async fn list(deps: &DesktopRoutesDeps, request: &Request) -> Result<Payload> {
    let Some(project_path) = project_path_of(request, "paths[0]")? else { return Ok(Payload::json(&deps.desktops.list(None, None))) };
    let real = assert_inside_fs_root(&(deps.fs_root)(), &project_path).await?;
    Ok(Payload::json(&deps.desktops.list(Some(&project_path), Some(&real))))
}

async fn suggestions(deps: &DesktopRoutesDeps, request: &Request) -> Result<Payload> {
    // Where projects may live in a box, `isAbsolute` reads it first.
    let argument = if deps.boxes.as_ref().and_then(|boxes| boxes()).is_some() { "path" } else { "paths[0]" };
    let Some(requested) = project_path_of(request, argument)? else { return Err(invalid_request("projectPath is required.")) };
    let place = place_of(deps, &requested).await?;
    require_desktop_place(&place)?;
    let project_path = sandboxed_dir_in(&place, &(deps.fs_root)(), &requested, "projectPath").await?;
    // boxes: a VM project's suggestions are what is installed in its VM.
    let (entries, executables) = match &place {
        DesktopPlace::Box { fs, .. } => {
            let (dirs, entries_fs, project_fs) =
                (desktop_entry_dirs(Some(&fs.connection.sys().home)), box_suggestions_fs(fs.clone()), box_suggestions_fs(fs.clone()));
            futures::join!(scan_desktop_entries(&dirs, &*entries_fs), find_project_executables(&project_path, &*project_fs, Some(BOX_DESKTOP_MAX_BUILD_DIRS)))
        }
        DesktopPlace::Host => {
            let dirs = desktop_entry_dirs(None);
            futures::join!(scan_desktop_entries(&dirs, &HostSuggestionsFs), find_project_executables(&project_path, &HostSuggestionsFs, None))
        }
    };
    Ok(Payload::json(&DesktopSuggestionsResponse { entries, executables, recent: deps.desktops.recent_launches(&project_path) }))
}

async fn create(deps: &DesktopRoutesDeps, request: &Request) -> Result<Payload> {
    let body: CreateBody = CREATE_SCHEMA.parse_as(&body_of(request))?;
    let fs_root = (deps.fs_root)();
    let place = place_of(deps, &body.project_path).await?;
    require_desktop_place(&place)?;
    let project_real_path = sandboxed_dir_in(&place, &fs_root, &body.project_path, "projectPath").await?;
    let app = match body.app {
        Some(app) => Some(launch_input(&place, &fs_root, &project_real_path, app).await?),
        None => None,
    };
    let input = CreateDesktopInput {
        project_path: body.project_path,
        project_real_path,
        title: body.title,
        size: body.size.map(|size| RequestedDesktopSize { width: size.width, height: size.height }),
        render_threads: body.render_threads.map(|threads| threads as i64),
        app,
        video: body.video,
        box_id: match place {
            DesktopPlace::Box { box_id, .. } => Some(box_id),
            DesktopPlace::Host => None,
        },
    };
    Ok(Payload::json(&deps.desktops.create(input).await?))
}

async fn launch_app(deps: &DesktopRoutesDeps, request: &Request) -> Result<Payload> {
    let id = request.param("id");
    let Some(desktop) = deps.desktops.get(id) else { return Err(DesktopError::new(404, "DESKTOP_NOT_FOUND", "No such desktop.").into()) };
    let body = LAUNCH_SCHEMA.parse_as(&body_of(request))?;
    // boxes: a VM desktop's cwd is checked in its VM, the one the desktop runs in.
    let place = place_of(deps, &desktop.project_path).await?;
    let lives_in = match &place {
        DesktopPlace::Box { box_id, .. } => Some(box_id),
        DesktopPlace::Host => None,
    };
    if lives_in != desktop.r#box.as_ref().map(|r#box| &r#box.id) {
        return Err(DesktopError::new(409, "DESKTOP_BOX_MISMATCH", "This desktop's project no longer lives where the desktop runs.").into());
    }
    let input = launch_input(&place, &(deps.fs_root)(), &desktop.project_path, body).await?;
    Ok(Payload::json(&deps.desktops.launch_app(id, input).await?))
}

/// Automation, control and the action log (spec 2026-11-10 §2.4, §3): one action per POST (the agent tools' `desktop_action`), the log, a
/// kept screenshot's bytes (the store names them: no path input), and the user's take over / give back.
fn register_desktop_automation_routes(app: &Fastify, desktops: Rc<dyn DesktopRoutesService>) {
    let service = desktops.clone();
    app.post_with("/api/desktops/:id/actions", RouteOptions::body_limit(ACTION_BODY_LIMIT as i64), move |request, reply| {
        let desktops = service.clone();
        async move {
            // The caller went away before the answer: a wait stops waiting.
            let abort = AbortController::new();
            let signal = abort.signal();
            let raw = reply.raw().downgrade();
            reply.raw().once_close(move || {
                if raw.upgrade().is_some_and(|raw| !raw.writable_finished()) {
                    abort.abort();
                }
            });
            let body = request.body_value().unwrap_or(Value::Null);
            let acted = desktops.run_action(request.param("id"), &body, Some(signal)).await;
            answer(&reply, acted.map(|response| Payload::json(&response)))
        }
    });

    let service = desktops.clone();
    app.get("/api/desktops/:id/actions/log", move |request, reply| {
        let desktops = service.clone();
        async move { answer(&reply, desktops.action_log(request.param("id")).map(|log| Payload::json(&log))) }
    });

    let service = desktops.clone();
    app.get(DESKTOP_SCREENSHOT_ROUTE_PATTERN, move |request, reply| {
        let desktops = service.clone();
        async move {
            let image = desktops.screenshot(request.param("id"), request.param("screenshotId")).await;
            let sent = image.and_then(|image| reply.type_(image.mime_type.as_str()).header("cache-control", SCREENSHOT_CACHE_CONTROL).send(image.data));
            answer(&reply, sent)
        }
    });

    app.put("/api/desktops/:id/control", move |request, reply| {
        let desktops = desktops.clone();
        async move {
            let controlled = CONTROL_SCHEMA.parse(&body_of(&request)).and_then(|body| {
                let controller = body["controller"].as_str().and_then(DesktopController::from_name);
                Ok(Payload::json(&desktops.set_control(request.param("id"), controller)?))
            });
            answer(&reply, controlled)
        }
    });
}

#[cfg(test)]
#[path = "http_routes_box_test.rs"]
mod http_routes_box_test;
