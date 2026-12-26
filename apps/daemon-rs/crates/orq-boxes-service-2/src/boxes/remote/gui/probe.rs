//! Port of apps/daemon/src/boxes/remote/gui/probe.ts
//!
//! What a Linux box has for the Browser and Desktop tabs, read by one POSIX shell script run in the box (`key=value` lines, plus `>>> name` …
//! `<<< name` sections for ffmpeg's listings), and the desktop status computed from it by the host's own rules (`evaluate_desktop_host`). Pure: the
//! installer runs the script and hands its stdout to [`parse_gui_probe`].
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DesktopHostStatus, DesktopHostTool};
use orq_desktops_1::desktops::host_status::{DESKTOP_TOOLS, DesktopHostEvaluation};
use std::sync::LazyLock;

rt::string_enum! {
    /// Package managers the installer can drive, by the command the probe found.
    pub enum BoxPackageManager { Apt = "apt", Dnf = "dnf", Yum = "yum" }
}

/// A Chrome/Chromium in a box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGuiChrome {
    pub path: String,
    pub version: String,
}

/// What the probe found in a box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGuiFacts {
    /// `/etc/os-release` ID, ID_LIKE (split) and VERSION_ID; empty when unknown.
    pub os_id: String,
    pub os_like: Vec<String>,
    pub os_version: String,
    /// `uname -m`: "x86_64", "aarch64"…
    pub machine: String,
    /// Effective uid in the box; `None` when unreadable.
    pub uid: Option<i64>,
    /// Passwordless sudo works (never set for root).
    pub sudo: bool,
    /// The first package manager command found (`apt-get`, `dnf`, `yum`, `zypper`, `pacman`, `apk`), or `None`.
    pub package_command: Option<String>,
    pub passwd_entry: bool,
    /// Desktop part only (empty otherwise): resolved path per tool name, `None` when missing.
    pub tools: IndexMap<String, Option<String>>,
    pub tmux_version: Option<String>,
    pub ffmpeg_devices: String,
    pub ffmpeg_encoders: String,
    pub render_node: bool,
    pub mesa_dri: bool,
    pub machine_id: bool,
    /// At least one TrueType/OpenType/PCF font is installed.
    pub fonts: bool,
    /// Desktop part only: whether each of voxl's runtime libraries ([`VOXL_LIBRARIES`]) is installed, by soname; absent = not probed.
    pub libraries: IndexMap<String, bool>,
    /// Browser part only: a font with CJK glyphs is installed (else Chinese, Japanese and Korean pages show boxes).
    pub cjk_fonts: bool,
    /// Browser part only: a color emoji font is installed.
    pub emoji_font: bool,
    /// Browser part only: the first usable non-snap Chrome/Chromium and its `--version`.
    pub chrome: Option<BoxGuiChrome>,
    /// Candidates passed over (snap shims, binaries that would not print a version).
    pub chrome_skipped: Vec<String>,
}

/// One of voxl's runtime libraries and the packages that have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoxlLibrary {
    pub soname: &'static str,
    pub apt: &'static str,
    pub rpm: &'static [&'static str],
}

/// voxl's runtime libraries (spec 2026-11-10 §5: the host's voxl binary runs in the VM when they are there; its direct `NEEDED` entries beside libc),
/// with their packages. Optional like sound: a VM without them streams with RFB.
pub const VOXL_LIBRARIES: &[VoxlLibrary] = &[
    VoxlLibrary { soname: "libx264.so.164", apt: "libx264-164", rpm: &["x264-libs"] },
    VoxlLibrary { soname: "libyuv.so.0", apt: "libyuv0", rpm: &["libyuv"] },
    VoxlLibrary { soname: "libopus.so.0", apt: "libopus0", rpm: &["opus"] },
    VoxlLibrary { soname: "libpulse-simple.so.0", apt: "libpulse0", rpm: &["pulseaudio-libs"] },
];

/// Tools the desktop part resolves: the host's list plus a terminal to launch on a fresh desktop.
pub static GUI_PROBE_TOOLS: LazyLock<Vec<&'static str>> = LazyLock::new(|| DESKTOP_TOOLS.iter().map(|tool| tool.name).chain(["xterm"]).collect());

/// Chrome/Chromium candidates in preference order. Google's deb and rpm install `/opt/google/chrome`; Debian's and Fedora's own `chromium` work too.
/// Ubuntu's `chromium-browser` is only accepted when it is not the snap transition shim (the probe skips anything resolving under /snap or a script
/// that mentions snap): snaps do not run in containers or without snapd.
const CHROME_CANDIDATES: &[&str] = &["/opt/google/chrome/chrome", "google-chrome-stable", "google-chrome", "chromium", "chromium-browser"];

/// Extra PATH entries: `orq-agent`'s service PATH can be narrow, and sbin holds nothing we need but is harmless.
pub const PROBE_PATH: &str = r#""$PATH:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin""#;

/// The parts of the probe script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuiProbeParts {
    pub desktop: bool,
    pub browser: bool,
}

/// The probe script. `desktop` adds the desktop tools and checks, `browser` the Chrome lookup.
pub fn gui_probe_script(parts: GuiProbeParts) -> String {
    todo!()
}

/// The package manager the installer drives for these facts, or `None` (none, or one it does not support).
pub fn package_manager_of(facts: &BoxGuiFacts) -> Option<BoxPackageManager> {
    match facts.package_command.as_deref()? {
        "apt-get" => Some(BoxPackageManager::Apt),
        "dnf" => Some(BoxPackageManager::Dnf),
        "yum" => Some(BoxPackageManager::Yum),
        _ => None,
    }
}

/// Whether the installer can act as root in the box (it is root, or passwordless sudo works).
pub fn can_install(facts: &BoxGuiFacts) -> bool {
    facts.uid == Some(0) || facts.sudo
}

/// Reads [`gui_probe_script`]'s stdout.
pub fn parse_gui_probe(stdout: &str) -> BoxGuiFacts {
    todo!()
}

// Desktop packages

/// One package a box desktop uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopPackage {
    /// The Ubuntu/Debian package (host_status names, so its missing list maps here directly).
    pub apt: &'static str,
    /// Fedora/RHEL alternatives, first preferred (`ffmpeg` from RPM Fusion, else Fedora's `ffmpeg-free`).
    pub rpm: &'static [&'static str],
    /// Without it no desktop starts; the others only cost sound, OpenGL, GTK 4 popover shadows, a terminal or legible text.
    pub required: bool,
}
const fn package(apt: &'static str, rpm: &'static [&'static str], required: bool) -> DesktopPackage {
    DesktopPackage { apt, rpm, required }
}

/// Everything a box desktop uses, in install order (the host's list plus a terminal and fonts, then [`VOXL_LIBRARIES`]).
pub static DESKTOP_PACKAGES: LazyLock<Vec<DesktopPackage>> = LazyLock::new(|| {
    let own = [
        package("tigervnc-standalone-server", &["tigervnc-server-minimal"], true),
        package("openbox", &["openbox"], true),
        package("dbus-x11", &["dbus-daemon"], true),
        package("tmux", &["tmux"], true),
        package("libgl1-mesa-dri", &["mesa-dri-drivers"], false),
        package("pulseaudio", &["pulseaudio"], false),
        package("pulseaudio-utils", &["pulseaudio-utils"], false),
        package("ffmpeg", &["ffmpeg", "ffmpeg-free"], false),
        package("xcompmgr", &["xcompmgr"], false),
        package("xterm", &["xterm"], false),
        package("fonts-dejavu-core", &["dejavu-sans-fonts"], false),
    ];
    own.into_iter().chain(VOXL_LIBRARIES.iter().map(|lib| package(lib.apt, lib.rpm, false))).collect()
});

rt::string_enum! {
    /// The [`BoxGuiFacts`] field a browser font package answers for.
    pub enum BrowserFontFact { CjkFonts = "cjkFonts", EmojiFont = "emojiFont" }
}

/// A font package of the in-box browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserFontPackage {
    pub apt: &'static str,
    pub rpm: &'static [&'static str],
    /// TS `for`.
    pub for_: BrowserFontFact,
}

/// Fonts the in-box browser adds so CJK and emoji text renders (best effort; Ubuntu names first).
pub const BROWSER_FONT_PACKAGES: &[BrowserFontPackage] = &[
    BrowserFontPackage {
        apt: "fonts-noto-cjk",
        rpm: &["google-noto-sans-cjk-fonts", "google-noto-sans-cjk-ttc-fonts"],
        for_: BrowserFontFact::CjkFonts,
    },
    BrowserFontPackage {
        apt: "fonts-noto-color-emoji",
        rpm: &["google-noto-color-emoji-fonts", "google-noto-emoji-color-fonts"],
        for_: BrowserFontFact::EmojiFont,
    },
];

/// The browser fonts this box lacks, in the package manager's names.
pub fn browser_font_choices(facts: &BoxGuiFacts, manager: BoxPackageManager) -> Vec<PackageChoice> {
    todo!()
}

/// A package to install: its alternatives in the box's package manager naming, first preferred.
pub type PackageChoice = Vec<&'static str>;

/// What [`desktop_install_plan`] found to install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopInstallPlan {
    /// Ubuntu names of everything missing (the status' rules plus the terminal and fonts).
    pub missing: Vec<String>,
    pub required: Vec<PackageChoice>,
    pub optional: Vec<PackageChoice>,
}

/// The box's desktop status by the host's rules, without the install hint (`None`).
pub fn evaluate_box_desktop(facts: &BoxGuiFacts) -> DesktopHostEvaluation {
    todo!()
}

/// What to install for a desktop in this box, in the package manager's names.
pub fn desktop_install_plan(facts: &BoxGuiFacts, missing_packages: &[String], manager: BoxPackageManager) -> DesktopInstallPlan {
    todo!()
}

/// The one-line install command an owner would type for `choices` (first alternatives).
pub fn manual_install_command(manager: BoxPackageManager, choices: &[PackageChoice]) -> String {
    todo!()
}

/// Whether a desktop opening in this box installs what is missing by itself (a package manager, root or passwordless sudo).
pub fn box_desktop_installs_on_open(facts: &BoxGuiFacts, missing_packages: &[String]) -> bool {
    match package_manager_of(facts) {
        Some(manager) if can_install(facts) => !desktop_install_plan(facts, missing_packages, manager).missing.is_empty(),
        _ => false,
    }
}

/// The status' `install_hint` for a box: what Orquester will install, or why it cannot.
pub fn box_desktop_install_hint(facts: &BoxGuiFacts, missing_packages: &[String], user: &str) -> Option<String> {
    todo!()
}

/// The status a non-Linux box reports: nothing found, and why.
pub fn non_linux_desktop_status() -> DesktopHostStatus {
    DesktopHostStatus {
        tools: DESKTOP_TOOLS.iter().map(|tool| DesktopHostTool { name: tool.name.into(), path: None, required: tool.required }).collect(),
        install_hint: Some(NON_LINUX_DESKTOP.into()),
        ..DesktopHostStatus::default()
    }
}

pub const NON_LINUX_DESKTOP: &str = "Desktops run only in Linux VMs.";
pub const NON_LINUX_BROWSER: &str = "The in-box browser runs only in Linux VMs.";

rt::string_enum! {
    /// Chrome's Linux builds (Google's deb/rpm repositories).
    pub enum ChromeArch { Amd64 = "amd64", Arm64 = "arm64" }
}

/// The Chrome build for a `uname -m`: x86-64 and arm64 have one.
pub fn chrome_arch(machine: &str) -> Option<ChromeArch> {
    match machine {
        "x86_64" | "amd64" => Some(ChromeArch::Amd64),
        "aarch64" | "arm64" => Some(ChromeArch::Arm64),
        _ => None,
    }
}
