//! Port of apps/daemon/src/desktops/http-routes.ts
use super::manager::{CreateDesktopInput, DesktopManager, LaunchAppInput};
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{
    DESKTOP_CLIPBOARD_MAX_BYTES, DesktopActionLogResponse, DesktopActionResponse, DesktopAppSummary, DesktopController, DesktopHostStatus, DesktopSummary,
    DesktopWindowAction, RecentLaunch, UpdateDesktopRequest,
};
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_desktops_automation_1::desktops::screenshots::DesktopScreenshotImage;
use rt::Result;
use rt::abort::AbortSignal;
use serde_json::Value;
use std::rc::Rc;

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

const MAX_ENV_VARS: usize = 256;
/// UTF-16 units.
const MAX_TITLE_LENGTH: i64 = 200;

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

/// The desktop REST routes (desktop spec §7.1), on both transports like the browser routes. `projectPath` and every `cwd` pass
/// `assert_inside_fs_root`, and the manager keeps the realpath next to the client's spelling (the UI's project key). The live view rides the
/// WebSocket routes (ws_routes.rs).
///
/// boxes: for a Linux box project those paths are realpath'd in its VM and kept inside the project there (`BoxProjectFs::assert_inside`, as
/// the file routes); macOS and Windows box projects are refused (409). The list route stays a host check, so a VM project's tabs list while
/// its VM is away.
pub fn register_desktop_http_routes(app: &Fastify, deps: DesktopRoutesDeps) {
    todo!()
}
