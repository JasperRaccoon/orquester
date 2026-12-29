//! Port of apps/daemon/src/boxes/remote/gui/probe.ts
//!
//! What a Linux box has for the Browser and Desktop tabs, read by one POSIX shell script run in the box (`key=value` lines, plus `>>> name` …
//! `<<< name` sections for ffmpeg's listings), and the desktop status computed from it by the host's own rules (`evaluate_desktop_host`). Pure: the
//! installer runs the script and hands its stdout to [`parse_gui_probe`].
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{DesktopHostStatus, DesktopHostTool};
use orq_desktops_1::desktops::host_status::{
    DESKTOP_TOOLS, DesktopHostEvaluation, DesktopHostFacts, EvaluateDesktopHostOptions, evaluate_desktop_host, parse_ffmpeg_opus_encoder,
    parse_ffmpeg_pulse_input,
};
use orq_root_5::tmux::tmux_version_output_ok;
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
    /// Desktop part only: optional packages an install cannot add: already installed, or not in the box's package lists.
    pub uninstallable: Vec<String>,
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

/// voxl's runtime libraries (the host's voxl binary runs in the VM when they are there; its direct `NEEDED` entries beside libc),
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
    let mut lines: Vec<String> = vec![
        format!("PATH={PROBE_PATH}"),
        "LC_ALL=C".into(),
        "export PATH LC_ALL".into(),
        r#"kv() { printf '%s=%s\n' "$1" "$2"; }"#.into(),
        r#"kv machine "$(uname -m)""#.into(),
        r#"kv uid "$(id -u)""#.into(),
        r#"if [ "$(id -u)" != 0 ] && command -v sudo >/dev/null 2>&1 && sudo -n true >/dev/null 2>&1; then kv sudo 1; else kv sudo 0; fi"#.into(),
        r#"pm=; for c in apt-get dnf yum zypper pacman apk; do if command -v "$c" >/dev/null 2>&1; then pm=$c; break; fi; done; kv pm "$pm""#.into(),
        "if id -un >/dev/null 2>&1; then kv passwd 1; else kv passwd 0; fi".into(),
    ];
    if parts.desktop {
        lines.extend([
            format!(r#"for t in {}; do kv "tool:$t" "$(command -v "$t" 2>/dev/null)"; done"#, GUI_PROBE_TOOLS.join(" ")),
            r#"if command -v tmux >/dev/null 2>&1; then kv tmux-version "$(tmux -V 2>/dev/null | head -n 1)"; fi"#.into(),
            "if f=$(command -v ffmpeg 2>/dev/null); then".into(),
            r#"  echo '>>> ffmpeg-devices'; "$f" -hide_banner -devices 2>/dev/null </dev/null; echo '<<< ffmpeg-devices'"#.into(),
            r#"  echo '>>> ffmpeg-encoders'; "$f" -hide_banner -encoders 2>/dev/null </dev/null; echo '<<< ffmpeg-encoders'"#.into(),
            "fi".into(),
            r#"render=0; for n in /dev/dri/renderD*; do if [ -e "$n" ]; then render=1; break; fi; done; kv render "$render""#.into(),
            // Mesa's software rasterizer in any multiarch lib dir (host_status.rs has_mesa_dri).
            r#"mesa=0; for f in /usr/lib/dri/swrast_dri.so /usr/lib/*/dri/swrast_dri.so /usr/lib64/dri/swrast_dri.so /usr/lib64/*/dri/swrast_dri.so; do if [ -r "$f" ]; then mesa=1; break; fi; done; kv mesa "$mesa""#.into(),
            "if grep -q '[^[:space:]]' /etc/machine-id 2>/dev/null; then kv machine-id 1; else kv machine-id 0; fi".into(),
            "fonts=0; for d in /usr/share/fonts /usr/local/share/fonts; do".into(),
            r#"  if [ -d "$d" ] && [ -n "$(find "$d" -type f \( -name '*.ttf' -o -name '*.otf' -o -name '*.pcf*' \) 2>/dev/null | head -n 1)" ]; then fonts=1; break; fi"#.into(),
            r#"done; kv fonts "$fonts""#.into(),
            // voxl's libraries in any (multiarch) lib dir.
            format!("for l in {}; do", VOXL_LIBRARIES.iter().map(|lib| lib.soname).collect::<Vec<_>>().join(" ")),
            r#"  f=0; for d in /usr/lib /usr/lib64 /usr/lib/*-linux-gnu /lib /lib64 /lib/*-linux-gnu; do if [ -e "$d/$l" ]; then f=1; break; fi; done"#.into(),
            r#"  kv "lib:$l" "$f""#.into(),
            "done".into(),
            // The package lists are trusted only when they have openbox, which every supported distro ships beside the optional packages: a fresh
            // box often has no lists, or only part of them. dnf and yum name an installed openbox without any list, under "Installed Packages";
            // with --showduplicates the lists offer the installed version too.
            "names=; known=".into(),
            "case $pm in".into(),
            format!("  apt-get) names='{}'", optional_package_names(BoxPackageManager::Apt)),
            "    known=$(apt-cache madison openbox $names 2>/dev/null | awk '{ print $1 }') ;;".into(),
            format!("  dnf | yum) names='{}'", optional_package_names(BoxPackageManager::Dnf)),
            r#"    as_root=; [ "$(id -u)" = 0 ] || as_root="sudo -n""#.into(),
            r#"    if list=$($as_root "$pm" -C -q list --showduplicates openbox $names 2>/dev/null </dev/null); then"#.into(),
            r#"      known=$(printf '%s\n' "$list" | awk '/^[A-Z][a-z]+ [Pp]ackages$/ { skip = $1 == "Installed"; next } !skip { sub(/\.[^.]*$/, "", $1); print $1 }')"#.into(),
            "    fi ;;".into(),
            "esac".into(),
            r#"known=" $(echo $known) ""#.into(),
            "installed() {".into(),
            r#"  if [ "$pm" = apt-get ]; then dpkg-query -W -f='${db:Status-Status}\n' "$1" 2>/dev/null | grep -qx installed; else rpm -q "$1" >/dev/null 2>&1; fi"#.into(),
            "}".into(),
            "for p in $names; do".into(),
            r#"  if installed "$p"; then kv uninstallable "$p"; continue; fi"#.into(),
            r#"  case $known in *" $p "*) ;; *" openbox "*) kv uninstallable "$p" ;; esac"#.into(),
            "done".into(),
        ]);
    }
    if parts.browser {
        lines.extend([
            // fontconfig answers when it is there (Chrome depends on it); file names otherwise.
            "if command -v fc-list >/dev/null 2>&1; then".to_string(),
            r#"  if [ -n "$(fc-list :lang=zh family 2>/dev/null | head -n 1)" ]; then kv cjk-fonts 1; else kv cjk-fonts 0; fi"#.into(),
            r#"  if [ -n "$(fc-list ':charset=1f600' family 2>/dev/null | head -n 1)" ]; then kv emoji-font 1; else kv emoji-font 0; fi"#.into(),
            "else".into(),
            r#"  if [ -n "$(find /usr/share/fonts /usr/local/share/fonts -type f \( -iname '*cjk*' -o -iname '*wqy*' -o -iname '*droidsansfallback*' \) 2>/dev/null | head -n 1)" ]; then kv cjk-fonts 1; else kv cjk-fonts 0; fi"#.into(),
            r#"  if [ -n "$(find /usr/share/fonts /usr/local/share/fonts -type f -iname '*emoji*' 2>/dev/null | head -n 1)" ]; then kv emoji-font 1; else kv emoji-font 0; fi"#.into(),
            "fi".into(),
            format!("for c in {}; do", CHROME_CANDIDATES.join(" ")),
            r#"  case $c in /*) p=$c ;; *) p=$(command -v "$c" 2>/dev/null) || continue ;; esac"#.into(),
            r#"  [ -n "$p" ] && [ -f "$p" ] && [ -x "$p" ] || continue"#.into(),
            r#"  real=$(readlink -f "$p" 2>/dev/null) || real=$p"#.into(),
            r#"  case $real in /snap/*) kv chrome-skip "$p"; continue ;; esac"#.into(),
            r#"  if [ "$(head -c 2 "$real" 2>/dev/null)" = '#!' ] && grep -q snap "$real" 2>/dev/null; then kv chrome-skip "$p"; continue; fi"#.into(),
            r#"  v=$("$p" --version 2>/dev/null </dev/null | head -n 1)"#.into(),
            r#"  if [ -z "$v" ]; then kv chrome-skip "$p"; continue; fi"#.into(),
            r#"  kv chrome "$p"; kv chrome-version "$v"; break"#.into(),
            "done".into(),
        ]);
    }
    lines.join("\n")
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
    let mut facts = BoxGuiFacts::default();
    let mut sections: IndexMap<&str, Vec<&str>> = IndexMap::new();
    let mut section: Option<&str> = None;
    let mut chrome_path: Option<String> = None;
    let mut chrome_version = String::new();
    for line in rt::re!(r"\r?\n").split(stdout) {
        if let Some(name) = section {
            if line.strip_prefix("<<< ") == Some(name) {
                section = None;
            } else {
                sections.entry(name).or_default().push(line);
            }
            continue;
        }
        if let Some(open) = rt::re!(r"^>>> (\S+)$").exec(line) {
            let name = open.str(1);
            section = Some(name);
            sections.insert(name, vec![]);
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) else { continue };
        let value = rt::str16::trim(value);
        if let Some(soname) = key.strip_prefix("lib:") {
            facts.libraries.insert(soname.into(), value == "1");
            continue;
        }
        if let Some(tool) = key.strip_prefix("tool:") {
            // `command -v` prints a bare name for builtins and functions; only absolute paths count.
            facts.tools.insert(tool.into(), value.starts_with('/').then(|| value.into()));
            continue;
        }
        let filled = || (!value.is_empty()).then(|| value.to_string());
        match key {
            "machine" => facts.machine = value.into(),
            "uid" => facts.uid = if rt::re!(r"^\d+$").test(value) { value.parse().ok() } else { None },
            "sudo" => facts.sudo = value == "1",
            "pm" => facts.package_command = filled(),
            "passwd" => facts.passwd_entry = value == "1",
            "tmux-version" => facts.tmux_version = filled(),
            "render" => facts.render_node = value == "1",
            "mesa" => facts.mesa_dri = value == "1",
            "machine-id" => facts.machine_id = value == "1",
            "fonts" => facts.fonts = value == "1",
            "cjk-fonts" => facts.cjk_fonts = value == "1",
            "emoji-font" => facts.emoji_font = value == "1",
            "uninstallable" => facts.uninstallable.push(value.into()),
            "chrome" => chrome_path = value.starts_with('/').then(|| value.into()),
            "chrome-version" => chrome_version = value.into(),
            "chrome-skip" => facts.chrome_skipped.push(value.into()),
            _ => {}
        }
    }
    let text = |name: &str| sections.get(name).map(|lines| lines.join("\n")).unwrap_or_default();
    facts.ffmpeg_devices = text("ffmpeg-devices");
    facts.ffmpeg_encoders = text("ffmpeg-encoders");
    facts.chrome = chrome_path.map(|path| BoxGuiChrome { path, version: chrome_version });
    facts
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

fn package_names(apt: &'static str, rpm: &'static [&'static str], manager: BoxPackageManager) -> PackageChoice {
    if manager == BoxPackageManager::Apt { vec![apt] } else { rpm.to_vec() }
}

fn optional_package_names(manager: BoxPackageManager) -> String {
    let names = DESKTOP_PACKAGES.iter().filter(|pkg| !pkg.required).flat_map(|pkg| package_names(pkg.apt, pkg.rpm, manager));
    names.collect::<Vec<_>>().join(" ")
}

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
    BROWSER_FONT_PACKAGES
        .iter()
        .filter(|pkg| match pkg.for_ {
            BrowserFontFact::CjkFonts => !facts.cjk_fonts,
            BrowserFontFact::EmojiFont => !facts.emoji_font,
        })
        .map(|pkg| package_names(pkg.apt, pkg.rpm, manager))
        .collect()
}

/// A package to install: its alternatives in the box's package manager naming, first preferred.
pub type PackageChoice = Vec<&'static str>;

/// What [`desktop_install_plan`] found to install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopInstallPlan {
    /// Ubuntu names of everything missing (the status' rules plus the terminal and fonts) that can be installed.
    pub missing: Vec<String>,
    pub required: Vec<PackageChoice>,
    pub optional: Vec<PackageChoice>,
}

/// The box's desktop status by the host's rules, without the install hint (`None`).
pub fn evaluate_box_desktop(facts: &BoxGuiFacts) -> DesktopHostEvaluation {
    let tool_paths: IndexMap<String, Option<String>> =
        DESKTOP_TOOLS.iter().map(|tool| (tool.name.to_string(), facts.tools.get(tool.name).cloned().flatten())).collect();
    let ffmpeg = tool_paths.get("ffmpeg").is_some_and(Option::is_some);
    evaluate_desktop_host(
        &DesktopHostFacts {
            tool_paths,
            ffmpeg_pulse: ffmpeg && parse_ffmpeg_pulse_input(&facts.ffmpeg_devices),
            ffmpeg_opus: ffmpeg && parse_ffmpeg_opus_encoder(&facts.ffmpeg_encoders),
            tmux_version_ok: facts.tmux_version.as_deref().is_some_and(tmux_version_output_ok),
            render_node: facts.render_node,
            mesa_dri: facts.mesa_dri,
            machine_id: facts.machine_id,
            passwd_entry: facts.passwd_entry,
        },
        &EvaluateDesktopHostOptions { user_label: Some("The box user".into()) },
    )
}

/// What to install for a desktop in this box, in the package manager's names.
pub fn desktop_install_plan(facts: &BoxGuiFacts, missing_packages: &[String], manager: BoxPackageManager) -> DesktopInstallPlan {
    let mut missing: IndexSet<&str> = missing_packages.iter().map(String::as_str).collect();
    if facts.tools.get("xterm").cloned().flatten().is_none() {
        missing.insert("xterm");
    }
    if !facts.fonts {
        missing.insert("fonts-dejavu-core");
    }
    for lib in VOXL_LIBRARIES {
        if facts.libraries.get(lib.soname) == Some(&false) {
            missing.insert(lib.apt);
        }
    }
    let mut plan = DesktopInstallPlan::default();
    for pkg in DESKTOP_PACKAGES.iter().filter(|pkg| missing.contains(pkg.apt)) {
        let mut choice = package_names(pkg.apt, pkg.rpm, manager);
        if !pkg.required {
            choice.retain(|name| !facts.uninstallable.iter().any(|other| other == name));
        }
        if choice.is_empty() {
            continue;
        }
        plan.missing.push(pkg.apt.into());
        if pkg.required { plan.required.push(choice) } else { plan.optional.push(choice) }
    }
    plan
}

/// The one-line install command an owner would type for `choices` (first alternatives).
pub fn manual_install_command(manager: BoxPackageManager, choices: &[PackageChoice]) -> String {
    let names = choices.iter().filter_map(|choice| choice.first().copied()).collect::<Vec<_>>().join(" ");
    match manager {
        BoxPackageManager::Apt => format!("sudo apt-get install -y {names}"),
        manager => format!("sudo {} install -y {names}", manager.as_str()),
    }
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
    let Some(manager) = package_manager_of(facts) else {
        if missing_packages.is_empty() {
            return None;
        }
        return Some(format!(
            "Orquester installs desktop packages only with apt or dnf/yum; install {} (Ubuntu names) in the box yourself.",
            missing_packages.join(", ")
        ));
    };
    let plan = desktop_install_plan(facts, missing_packages, manager);
    if plan.missing.is_empty() {
        return None;
    }
    let choices = [plan.required, plan.optional].concat();
    let names = choices.iter().filter_map(|choice| choice.first().copied()).collect::<Vec<_>>().join(" ");
    if !can_install(facts) {
        return Some(format!(
            "Orquester cannot install {names}: the box user {user} has no root access or passwordless sudo. Install them in the box ({}).",
            manual_install_command(manager, &choices)
        ));
    }
    Some(format!("Orquester installs {names} in the box when a desktop opens."))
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

/// Whether Google's deb/rpm repositories have a Chrome for this `uname -m` (x86-64 and arm64).
pub fn chrome_supports(machine: &str) -> bool {
    matches!(machine, "x86_64" | "amd64" | "aarch64" | "arm64")
}

#[cfg(test)]
#[path = "probe_test.rs"]
mod probe_test;
