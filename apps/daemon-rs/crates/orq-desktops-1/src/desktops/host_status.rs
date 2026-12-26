//! Port of apps/daemon/src/desktops/host-status.ts
//!
//! Host prerequisites for desktops (desktop spec §4): which tools resolve, whether ffmpeg can capture PulseAudio and encode Opus, GL and
//! system checks, and one apt install hint for whatever is missing.
use super::voxl::ReadVoxlStatus;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DesktopHostStatus;
use rt::{ErrorClass, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopToolSpec {
    pub name: &'static str,
    /// The Ubuntu package that provides it (the install hint).
    pub pkg: &'static str,
    pub required: bool,
}
const fn tool(name: &'static str, pkg: &'static str, required: bool) -> DesktopToolSpec {
    DesktopToolSpec { name, pkg, required }
}

/// The tools a desktop host runs (desktop-host.sh and the tmux service session), in report order.
pub const DESKTOP_TOOLS: &[DesktopToolSpec] = &[
    tool("Xvnc", "tigervnc-standalone-server", true),
    tool("openbox", "openbox", true),
    tool("dbus-daemon", "dbus-x11", true),
    tool("tmux", "tmux", true),
    tool("pulseaudio", "pulseaudio", false),
    tool("pactl", "pulseaudio-utils", false),
    tool("ffmpeg", "ffmpeg", false),
    tool("xcompmgr", "xcompmgr", false),
];

/// Ubuntu package of Mesa's software OpenGL driver (recommended, not required).
const MESA_DRI_PACKAGE: &str = "libgl1-mesa-dri";

/// Package order in the hint (the spec's list).
const PACKAGE_ORDER: &[&str] =
    &["tigervnc-standalone-server", "openbox", "pulseaudio", "pulseaudio-utils", "dbus-x11", "libgl1-mesa-dri", "tmux", "ffmpeg", "xcompmgr"];

/// First executable `name` on `path` (X_OK on each absolute PATH dir). The default PATH is the sessions' one: the daemon's own is narrow
/// under systemd, and the host script runs with the session PATH.
pub fn resolve_tool(name: &str, path: Option<&str>) -> Option<String> {
    todo!()
}

/// Whether `ffmpeg -hide_banner -devices` lists `pulse` as an input (demuxing) device. Rows look like
/// ` DE pulse           Pulse audio output`: a space, the D and E flag columns, a space, then the name (or a comma list).
pub fn parse_ffmpeg_pulse_input(devices_output: &str) -> bool {
    todo!()
}

/// Whether `ffmpeg -hide_banner -encoders` lists `libopus` (rows: ` A....D libopus  …`).
pub fn parse_ffmpeg_opus_encoder(encoders_output: &str) -> bool {
    todo!()
}

/// The apt command for the missing packages in the spec's order, or `None` when nothing is missing.
pub fn build_install_hint(missing_packages: &[impl AsRef<str>]) -> Option<String> {
    todo!()
}

/// One apt-get run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostAptGetResult {
    /// -1 when it did not start, or a signal ended it.
    pub code: i64,
    /// The tail of its stdout and stderr.
    pub output: String,
}

/// apt-get run as root: whether this daemon may, and one run's exit code and output.
#[async_trait(?Send)]
pub trait HostAptGet {
    async fn available(&self) -> Result<bool>;
    async fn run(&self, args: &[String]) -> Result<HostAptGetResult>;
}

const APT_GET: &str = "/usr/bin/apt-get";
/// Wait for another apt (unattended-upgrades) instead of failing on its lock; keep changed config files.
const APT_OPTIONS: &[&str] =
    &["-q", "-y", "-o", "DPkg::Lock::Timeout=600", "-o", "Dpkg::Options::=--force-confdef", "-o", "Dpkg::Options::=--force-confold"];
const APT_RUN_TIMEOUT_MS: i64 = 30 * 60_000;
const OUTPUT_TAIL_LINES: usize = 8;

/// `/usr/bin/apt-get` as root: directly when the daemon is root, else through `sudo -n` (the deploy's scoped rule allows apt-get only, so no
/// environment can be passed through it). Stdin is closed and there is no TTY, so debconf takes each question's default and needrestart only
/// lists services instead of restarting them.
pub fn system_apt_get() -> Rc<dyn HostAptGet> {
    todo!()
}

rt::string_enum! {
    /// [`DesktopHostInstallError::reason`].
    pub enum DesktopHostInstallErrorReason { Unavailable = "unavailable", Failed = "failed" }
}

/// Why installing the host's packages did not happen: apt-get cannot run as root here, or it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopHostInstallError {
    pub reason: DesktopHostInstallErrorReason,
    pub message: String,
    /// The command to run by hand.
    pub hint: Option<String>,
}
impl DesktopHostInstallError {
    pub fn new(reason: DesktopHostInstallErrorReason, message: impl Into<String>, hint: Option<String>) -> Self {
        Self { reason, message: message.into(), hint }
    }
}
impl ErrorClass for DesktopHostInstallError {
    fn name(&self) -> Cow<'static, str> {
        "DesktopHostInstallError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("reason".to_string(), Value::from(self.reason.as_str())), ("hint".to_string(), Value::from(self.hint.clone()))])
    }
}

/// A `/dev/dri/renderD*` node exists (hardware GL is possible; else apps get software GL).
pub fn has_render_node() -> bool {
    todo!()
}

/// What a desktop host was found to have: the inputs of [`evaluate_desktop_host`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopHostFacts {
    /// Resolved path of each [`DESKTOP_TOOLS`] entry by name; missing or `None` = not found.
    pub tool_paths: IndexMap<String, Option<String>>,
    pub ffmpeg_pulse: bool,
    pub ffmpeg_opus: bool,
    /// `tmux -V` reports 3.2 or newer.
    pub tmux_version_ok: bool,
    pub render_node: bool,
    /// Mesa's software rasterizer (`swrast_dri.so`) is installed.
    pub mesa_dri: bool,
    /// `/etc/machine-id` is non-empty.
    pub machine_id: bool,
    /// The desktop user has a passwd entry.
    pub passwd_entry: bool,
}

/// [`evaluate_desktop_host`]'s options.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvaluateDesktopHostOptions {
    /// The account desktops run as, in the passwd warning (default "The daemon's user").
    pub user_label: Option<String>,
}

/// [`evaluate_desktop_host`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopHostEvaluation {
    /// TS leaves `installHint` out: here it is `None`, for the caller to word.
    pub status: DesktopHostStatus,
    /// Ubuntu packages, each once.
    pub missing_packages: Vec<String>,
}

/// The desktop rules over detected facts, shared by this host's probe and the probe of a box (boxes/remote/gui): which tools are required,
/// when audio works, the warnings, and the Ubuntu packages that are missing (the caller words the install hint).
pub fn evaluate_desktop_host(facts: &DesktopHostFacts, options: &EvaluateDesktopHostOptions) -> DesktopHostEvaluation {
    todo!()
}

/// [`DesktopHostProbe::new`]'s options.
#[derive(Clone, Default)]
pub struct DesktopHostProbeOptions {
    /// Default: the sessions' PATH.
    pub path: Option<Rc<dyn Fn() -> String>>,
    /// Default: [`system_apt_get`].
    pub apt: Option<Rc<dyn HostAptGet>>,
    /// Absent: the status has no `voxl`.
    pub voxl: Option<ReadVoxlStatus>,
}

#[derive(Clone, Copy, Debug, Default)]
struct FfmpegCaps {
    pulse: bool,
    opus: bool,
}

/// Detects the host once per call for the tools (installing a package lights desktops up without a restart), and once per daemon run for the
/// ffmpeg capability probe and the tmux version (both spawn a process).
pub struct DesktopHostProbe {
    options: DesktopHostProbeOptions,
    apt: Rc<dyn HostAptGet>,
    /// By the ffmpeg's path.
    ffmpeg_caps: RefCell<Option<(String, Promise<FfmpegCaps>)>>,
    tmux_ok: Cell<Option<bool>>,
    installing: RefCell<Option<Promise<Result<DesktopHostStatus>>>>,
}
impl DesktopHostProbe {
    /// A probe that has checked nothing yet.
    pub fn new(options: DesktopHostProbeOptions) -> Rc<Self> {
        let apt = options.apt.clone().unwrap_or_else(system_apt_get);
        Rc::new(Self { options, apt, ffmpeg_caps: RefCell::default(), tmux_ok: Cell::new(None), installing: RefCell::default() })
    }

    /// The host as it is now. A `voxl` that cannot be checked is reported as unavailable, never an error.
    pub async fn status(&self) -> Result<DesktopHostStatus> {
        todo!()
    }

    /// Install the missing packages with apt-get as root (one run at a time; a second caller shares it), refreshing the package lists once
    /// when the install fails. Resolves with the new status; fails with a [`DesktopHostInstallError`].
    pub fn install(self: &Rc<Self>) -> Promise<Result<DesktopHostStatus>> {
        todo!()
    }
}
