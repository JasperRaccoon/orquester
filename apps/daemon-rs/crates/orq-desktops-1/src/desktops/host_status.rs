//! Port of apps/daemon/src/desktops/host-status.ts
//!
//! Host prerequisites for desktops (desktop spec §4): which tools resolve, whether ffmpeg can capture PulseAudio and encode Opus, GL and
//! system checks, and one apt install hint for whatever is missing.
use super::voxl::ReadVoxlStatus;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{DesktopHostStatus, DesktopHostTool, DesktopVoxlStatus};
use orq_root_5::tmux::{session_path, tmux_available, tmux_version_ok};
use rt::fs::{constants, sync};
use rt::process::{ExecException, ExecFileOptions, SpawnOptions, Stdio, exec_file};
use rt::{Deferred, Error, ErrorClass, Promise, Result, path};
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
    let path = path.map_or_else(session_path, str::to_owned);
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| path::join(&[dir, name]))
        .find(|candidate| path::is_absolute(candidate) && sync::access(candidate, constants::X_OK).is_ok())
}

/// Whether `ffmpeg -hide_banner -devices` lists `pulse` as an input (demuxing) device. Rows look like
/// ` DE pulse           Pulse audio output`: a space, the D and E flag columns, a space, then the name (or a comma list).
pub fn parse_ffmpeg_pulse_input(devices_output: &str) -> bool {
    devices_output.split('\n').any(|line| {
        rt::re!(r"^ ([D. ])([E. ]) (\S+)").exec(line).is_some_and(|m| m.str(1) == "D" && m.str(3).split(',').any(|name| name == "pulse"))
    })
}

/// Whether `ffmpeg -hide_banner -encoders` lists `libopus` (rows: ` A....D libopus  …`).
pub fn parse_ffmpeg_opus_encoder(encoders_output: &str) -> bool {
    encoders_output.split('\n').any(|line| rt::re!(r"^ [A-Z.]{6} libopus(\s|$)").test(line))
}

/// Each package once: the spec's first, in its order, then any other.
fn order_packages(missing_packages: &[impl AsRef<str>]) -> Vec<String> {
    let missing: IndexSet<&str> = missing_packages.iter().map(AsRef::as_ref).collect();
    let known = PACKAGE_ORDER.iter().copied().filter(|pkg| missing.contains(pkg));
    known.chain(missing.iter().copied().filter(|pkg| !PACKAGE_ORDER.contains(pkg))).map(str::to_owned).collect()
}

/// The apt command for the missing packages in the spec's order, or `None` when nothing is missing.
pub fn build_install_hint(missing_packages: &[impl AsRef<str>]) -> Option<String> {
    let ordered = order_packages(missing_packages);
    (!ordered.is_empty()).then(|| format!("sudo apt-get install -y {}", ordered.join(" ")))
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
    Rc::new(SystemAptGet { root: rt::process::getuid() == 0, allowed: RefCell::default() })
}

struct SystemAptGet {
    root: bool,
    allowed: RefCell<Option<Promise<bool>>>,
}
#[async_trait(?Send)]
impl HostAptGet for SystemAptGet {
    async fn available(&self) -> Result<bool> {
        let known = self.allowed.borrow().clone();
        let allowed = known.unwrap_or_else(|| {
            let root = self.root;
            let allowed = rt::spawn(async move {
                if sync::access(APT_GET, constants::X_OK).is_err() {
                    return false;
                }
                root || exec_file("sudo", &["-n", "-l", APT_GET], ExecFileOptions { timeout: 10_000, ..Default::default() }).await.is_ok()
            });
            *self.allowed.borrow_mut() = Some(allowed.clone());
            allowed
        });
        Ok(allowed.await)
    }
    async fn run(&self, args: &[String]) -> Result<HostAptGetResult> {
        let args = args.iter().map(String::as_str);
        let (command, argv): (_, Vec<&str>) = if self.root { (APT_GET, args.collect()) } else { ("sudo", ["-n", APT_GET].into_iter().chain(args).collect()) };
        let mut env = rt::env::all();
        env.insert("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned());
        env.insert("LC_ALL".to_owned(), "C".to_owned());
        let options =
            SpawnOptions { stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(), env: Some(env), timeout: APT_RUN_TIMEOUT_MS, ..Default::default() };
        let child = rt::process::spawn(command, &argv, options)?;
        let output = Rc::<RefCell<String>>::default();
        for stream in [child.stdout(), child.stderr()] {
            let output = output.clone();
            stream.on_data(move |chunk| {
                let joined = format!("{}{}", output.borrow(), String::from_utf8_lossy(chunk));
                *output.borrow_mut() = rt::str16::slice_from(&joined, -16_384).into_owned();
            });
        }
        let done = Deferred::new();
        let (failed, failed_output) = (done.clone(), output.clone());
        child.on_error(move |error| {
            _ = failed.resolve(HostAptGetResult { code: -1, output: format!("{}{}\n", failed_output.borrow(), error.message()) });
        });
        let closed = done.clone();
        child.on_close(move |code, _| _ = closed.resolve(HostAptGetResult { code: code.unwrap_or(-1), output: output.borrow().clone() }));
        Ok(done.promise().await)
    }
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

fn last_lines(output: &str) -> String {
    let lines: Vec<&str> = rt::str16::trim(output).split('\n').collect();
    lines[lines.len().saturating_sub(OUTPUT_TAIL_LINES)..].join("\n")
}

/// The output of `bin` (what it printed before it failed, too), bounded.
async fn run(bin: String, args: &'static [&'static str]) -> String {
    match exec_file(&bin, args, ExecFileOptions { timeout: 10_000, max_buffer: Some(4 * 1024 * 1024), ..Default::default() }).await {
        Ok(output) => output.stdout,
        Err(error) => error.downcast_ref::<ExecException>().map(|error| error.stdout.clone()).unwrap_or_default(),
    }
}

/// A `/dev/dri/renderD*` node exists (hardware GL is possible; else apps get software GL).
pub fn has_render_node() -> bool {
    sync::readdir("/dev/dri").is_ok_and(|names| names.iter().any(|name| name.starts_with("renderD")))
}

/// Mesa's software rasterizer (llvmpipe) from libgl1-mesa-dri, in any multiarch lib dir.
fn has_mesa_dri() -> bool {
    ["/usr/lib", "/usr/lib64"].into_iter().any(|lib| {
        let Ok(entries) = sync::readdir(lib) else { return false };
        let dirs = std::iter::once("dri".to_owned()).chain(entries.iter().map(|entry| path::join(&[entry, "dri"])));
        dirs.into_iter().any(|dir| sync::access(&path::join(&[lib, &dir, "swrast_dri.so"]), constants::R_OK).is_ok())
    })
}

fn machine_id_ok() -> bool {
    sync::read_file_to_string("/etc/machine-id").is_ok_and(|id| !rt::str16::trim(&id).is_empty())
}

fn passwd_entry_ok() -> bool {
    rt::os::user_info().is_ok()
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
    let found = |name: &str| facts.tool_paths.get(name).cloned().flatten();
    let tools = DESKTOP_TOOLS.iter().map(|tool| DesktopHostTool { name: tool.name.to_owned(), path: found(tool.name), required: tool.required }).collect();
    let mut missing: IndexSet<&str> = DESKTOP_TOOLS.iter().filter(|tool| found(tool.name).is_none()).map(|tool| tool.pkg).collect();
    let ffmpeg = found("ffmpeg");
    let pulse = ffmpeg.is_some() && facts.ffmpeg_pulse;
    let opus = ffmpeg.is_some() && facts.ffmpeg_opus;
    let has_ffmpeg = ffmpeg.is_some_and(|path| !path.is_empty());
    let tmux_usable = found("tmux").is_some() && facts.tmux_version_ok;

    let mut warnings: Vec<String> = Vec::new();
    let mut warn = |text: &str| warnings.push(text.to_owned());
    if !facts.mesa_dri {
        missing.insert(MESA_DRI_PACKAGE);
        warn("Mesa's software OpenGL driver (libgl1-mesa-dri) is not installed; OpenGL apps will fail.");
    }
    if found("tmux").is_some() && !facts.tmux_version_ok {
        warn("tmux is older than 3.2; desktops need tmux 3.2 or newer to survive daemon restarts.");
    }
    if has_ffmpeg && !pulse {
        warn("ffmpeg has no PulseAudio input device; desktops run without sound.");
    }
    if has_ffmpeg && !opus {
        warn("ffmpeg has no libopus encoder; desktops run without sound.");
    }
    if found("xcompmgr").is_none() {
        warn("xcompmgr is not installed; menus and popovers of GTK 4 apps show black boxes around them.");
    }
    if !facts.machine_id {
        warn("/etc/machine-id is missing or empty; D-Bus and PulseAudio may refuse to start.");
    }
    if !facts.passwd_entry {
        warn(&format!("{} has no passwd entry; some apps may fail to start.", options.user_label.as_deref().unwrap_or("The daemon's user")));
    }

    DesktopHostEvaluation {
        status: DesktopHostStatus {
            available: DESKTOP_TOOLS.iter().all(|tool| !tool.required || found(tool.name).is_some()) && tmux_usable,
            audio_available: found("pulseaudio").is_some() && pulse && opus,
            tools,
            ffmpeg_pulse: pulse,
            ffmpeg_opus: opus,
            render_node: facts.render_node,
            tmux_usable,
            warnings,
            install_hint: None,
            can_install: None,
            installs_on_open: None,
            voxl: None,
        },
        missing_packages: missing.into_iter().map(str::to_owned).collect(),
    }
}

fn voxl_probe_failed(error: &Error) -> DesktopVoxlStatus {
    DesktopVoxlStatus { available: false, version: None, path: None, reason: Some(format!("voxl could not be checked: {}", error.message())) }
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
        let DesktopHostEvaluation { status, missing_packages } = self.probe().await;
        let install_hint = build_install_hint(&missing_packages);
        let can_install = install_hint.is_some() && self.apt.available().await?;
        // voxl is optional (spec 2026-11-10 R4.7): it never makes desktops unavailable.
        let voxl = match &self.options.voxl {
            Some(voxl) => Some(voxl().await.unwrap_or_else(|error| voxl_probe_failed(&error))),
            None => None,
        };
        Ok(DesktopHostStatus { install_hint, can_install: can_install.then_some(true), voxl, ..status })
    }

    /// Install the missing packages with apt-get as root (one run at a time; a second caller shares it), refreshing the package lists once
    /// when the install fails. Resolves with the new status; fails with a [`DesktopHostInstallError`].
    pub fn install(self: &Rc<Self>) -> Promise<Result<DesktopHostStatus>> {
        if let Some(installing) = self.installing.borrow().clone() {
            return installing;
        }
        let this = self.clone();
        let installing = rt::spawn(async move {
            let result = this.run_install().await;
            this.installing.take();
            result
        });
        if !installing.is_settled() {
            *self.installing.borrow_mut() = Some(installing.clone());
        }
        installing
    }

    async fn run_install(&self) -> Result<DesktopHostStatus> {
        let missing_packages = self.probe().await.missing_packages;
        if missing_packages.is_empty() {
            return self.status().await;
        }
        if !self.apt.available().await? {
            return Err(DesktopHostInstallError::new(
                DesktopHostInstallErrorReason::Unavailable,
                "The daemon cannot run apt-get as root here; install the packages yourself.",
                build_install_hint(&missing_packages),
            )
            .into());
        }
        let apt = |args: &[&str]| -> Vec<String> { APT_OPTIONS.iter().chain(args).map(|arg| (*arg).to_owned()).collect() };
        let mut install = apt(&["install", "--no-install-recommends"]);
        install.extend(order_packages(&missing_packages));
        let mut result = self.apt.run(&install).await?;
        if result.code != 0 {
            // Stale package lists name versions the mirror no longer has: refresh once and retry.
            let update = self.apt.run(&apt(&["update"])).await?;
            if update.code == 0 {
                result = self.apt.run(&install).await?;
            }
        }
        // A newly installed tmux has not had its version checked yet.
        self.tmux_ok.set(None);
        if result.code != 0 {
            return Err(DesktopHostInstallError::new(
                DesktopHostInstallErrorReason::Failed,
                format!("apt-get could not install the desktop packages:\n{}", last_lines(&result.output)),
                build_install_hint(&missing_packages),
            )
            .into());
        }
        self.status().await
    }

    async fn probe(&self) -> DesktopHostEvaluation {
        let path = self.options.path.as_ref().map_or_else(session_path, |path| path());
        let tool_paths: IndexMap<String, Option<String>> =
            DESKTOP_TOOLS.iter().map(|tool| (tool.name.to_owned(), resolve_tool(tool.name, Some(&path)))).collect();
        let caps = match tool_paths.get("ffmpeg").cloned().flatten() {
            Some(ffmpeg) => self.ffmpeg_capabilities(ffmpeg).await,
            None => FfmpegCaps::default(),
        };
        let tmux_version_ok = self.tmux_ok.get().unwrap_or_else(|| tmux_available() && tmux_version_ok());
        self.tmux_ok.set(Some(tmux_version_ok));
        let facts = DesktopHostFacts {
            tool_paths,
            ffmpeg_pulse: caps.pulse,
            ffmpeg_opus: caps.opus,
            tmux_version_ok,
            render_node: has_render_node(),
            mesa_dri: has_mesa_dri(),
            machine_id: machine_id_ok(),
            passwd_entry: passwd_entry_ok(),
        };
        evaluate_desktop_host(&facts, &EvaluateDesktopHostOptions::default())
    }

    fn ffmpeg_capabilities(&self, ffmpeg: String) -> Promise<FfmpegCaps> {
        if let Some((path, caps)) = &*self.ffmpeg_caps.borrow()
            && *path == ffmpeg
        {
            return caps.clone();
        }
        let (devices, encoders) =
            (rt::spawn(run(ffmpeg.clone(), &["-hide_banner", "-devices"])), rt::spawn(run(ffmpeg.clone(), &["-hide_banner", "-encoders"])));
        let caps = rt::spawn(async move {
            FfmpegCaps { pulse: parse_ffmpeg_pulse_input(&devices.await), opus: parse_ffmpeg_opus_encoder(&encoders.await) }
        });
        *self.ffmpeg_caps.borrow_mut() = Some((ffmpeg, caps.clone()));
        caps
    }
}

#[cfg(test)]
#[path = "host_status_test.rs"]
mod host_status_test;
