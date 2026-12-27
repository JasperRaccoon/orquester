//! Port of apps/daemon/src/boxes/remote/gui/types.ts
//!
//! The seam between the box GUI installer and its callers (the box Browser and Desktop tabs). Chromium and the desktop stack run inside a Linux
//! box; this module makes them usable there, installing what is missing the first time a tab needs it.
use async_trait::async_trait;
use orq_api_5::api_pkg::DesktopHostStatus;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_remote_1::boxes::remote::browser::box_browsers::{self, BoxBrowserInstaller, BoxEnsureBrowserOptions};
use orq_boxes_service_1::boxes::hub::hub::BoxHubLogger;
use rt::abort::AbortSignal;
use rt::{ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

rt::string_enum! {
    /// What the installer makes usable in a box.
    pub enum BoxGuiFeature { Browser = "browser", Desktop = "desktop" }
}

/// Refusal both tabs show verbatim: why the box cannot run it, and what the owner can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxGuiUnavailableError {
    pub message: String,
    pub hint: Option<String>,
}
impl BoxGuiUnavailableError {
    /// The error's `code`.
    pub const CODE: &'static str = "BOX_GUI_UNAVAILABLE";
    /// `new BoxGuiUnavailableError(message)`: no hint.
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), hint: None }
    }
    /// The second constructor argument.
    pub fn with_hint(self, hint: impl Into<String>) -> Self {
        Self { hint: Some(hint.into()), ..self }
    }
}
impl ErrorClass for BoxGuiUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "BoxGuiUnavailableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(Self::CODE.into())
    }
    fn props(&self) -> Map<String, Value> {
        self.hint.iter().map(|hint| ("hint".to_string(), hint.as_str().into())).collect()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["hint", "code", "name"]
    }
}

/// Chromium as a box runs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxBrowserRuntime {
    /// Absolute path of the Chromium/Chrome (or chrome-headless-shell) binary in the box.
    pub chromium_path: String,
    /// True when it must run with --no-sandbox (box user is root, or no usable sandbox: container, userns blocked).
    pub no_sandbox: bool,
    /// What `--version` printed ("Google Chrome 141.0.7390.54"), for logs.
    pub version: Option<String>,
}

/// Told each line of an install's output.
pub type BoxGuiProgress = Rc<dyn Fn(&str)>;

/// Options of [`BoxGuiInstaller::desktop_status`].
#[derive(Clone, Default)]
pub struct BoxGuiStatusOptions {
    pub signal: Option<AbortSignal>,
}

/// Options of [`BoxGuiInstaller::ensure_desktop`] and [`BoxGuiInstaller::ensure_browser`]: `signal`, `on_progress`.
pub type BoxGuiInstallOptions = BoxEnsureBrowserOptions;

/// The installer.
#[async_trait(?Send)]
pub trait BoxGuiInstaller {
    /// The desktop stack as present in the box now (same shape the host's GET /api/desktops/host-status returns); never installs. `install_hint`
    /// says Orquester installs the missing packages when a desktop opens, or why it cannot (no root/sudo, unsupported OS/distro, non-Linux box).
    async fn desktop_status(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiStatusOptions) -> Result<DesktopHostStatus>;
    /// Make the desktop stack usable (installs once per box; concurrent callers share one run). Resolves with the status after install; fails with
    /// [`BoxGuiUnavailableError`] when it cannot (non-Linux box, no root/sudo and packages missing, no supported package manager, install failed:
    /// message includes the tail of the install log).
    async fn ensure_desktop(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<DesktopHostStatus>;
    /// Make Chromium usable (same once-per-box/shared-run rules).
    async fn ensure_browser(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<BoxBrowserRuntime>;
    /// Drop the memo for a box (destroyed/forgotten).
    fn forget(&self, box_id: &str);
}

/// What the installer uses.
#[derive(Clone, Default)]
pub struct BoxGuiInstallerDeps {
    /// `warn(message, meta)`: the hub's logger (only `warn` is used).
    pub logger: Option<Rc<dyn BoxHubLogger>>,
}

/// The installer as the box Browser tabs take it (`BoxBrowsersDeps`), which do not read the version.
pub fn box_browser_installer(installer: Rc<dyn BoxGuiInstaller>) -> Rc<dyn BoxBrowserInstaller> {
    Rc::new(BrowserHalf(installer))
}
struct BrowserHalf(Rc<dyn BoxGuiInstaller>);
#[async_trait(?Send)]
impl BoxBrowserInstaller for BrowserHalf {
    async fn ensure_browser(&self, connection: Rc<dyn BoxConnection>, options: BoxEnsureBrowserOptions) -> Result<box_browsers::BoxBrowserRuntime> {
        let runtime = self.0.ensure_browser(connection, options).await?;
        Ok(box_browsers::BoxBrowserRuntime { chromium_path: runtime.chromium_path, no_sandbox: runtime.no_sandbox })
    }
}
