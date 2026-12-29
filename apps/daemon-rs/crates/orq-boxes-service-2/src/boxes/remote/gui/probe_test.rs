//! Port of apps/daemon/src/boxes/remote/gui/probe.test.ts
use super::*;
use rt::process::{SpawnSyncOptions, exec_file_sync};

/// What the probe printed on a fresh Hetzner Ubuntu 24.04 box with the desktop packages installed (trimmed).
const INSTALLED: &str = "machine=x86_64
uid=0
sudo=0
pm=apt-get
passwd=1
tool:Xvnc=/usr/bin/Xvnc
tool:openbox=/usr/bin/openbox
tool:dbus-daemon=/usr/bin/dbus-daemon
tool:tmux=/usr/bin/tmux
tool:pulseaudio=/usr/bin/pulseaudio
tool:pactl=/usr/bin/pactl
tool:ffmpeg=/usr/bin/ffmpeg
tool:xcompmgr=/usr/bin/xcompmgr
tool:xterm=/usr/bin/xterm
tmux-version=tmux 3.4
>>> ffmpeg-devices
Devices:
 D. = Demuxing supported
 .E = Muxing supported
 --
 DE alsa            ALSA audio output
 DE pulse           Pulse audio output
<<< ffmpeg-devices
>>> ffmpeg-encoders
Encoders:
 A....D libopus              libopus Opus (codec opus)
<<< ffmpeg-encoders
render=0
mesa=1
machine-id=1
fonts=1
chrome=/opt/google/chrome/chrome
chrome-version=Google Chrome 156.0.8078.47
";

/// The same box before anything was installed (Ubuntu's cloud image has tmux and dbus).
const FRESH: &str = "machine=aarch64
uid=1000
sudo=1
pm=apt-get
passwd=1
tool:Xvnc=
tool:openbox=
tool:dbus-daemon=/usr/bin/dbus-daemon
tool:tmux=/usr/bin/tmux
tool:pulseaudio=
tool:pactl=
tool:ffmpeg=
tool:xcompmgr=
tool:xterm=
tmux-version=tmux 3.4
render=0
mesa=0
machine-id=1
fonts=0
chrome-skip=/usr/bin/chromium-browser
";

fn syntax_ok(script: &str) {
    exec_file_sync("/bin/sh", &["-n", "-c", script], SpawnSyncOptions::default()).unwrap();
}

/// parses the probe's key=value lines and ffmpeg sections
#[test]
fn parses_lines_and_sections() {
    let parsed = parse_gui_probe(INSTALLED);
    assert_eq!(parsed.machine, "x86_64");
    assert_eq!(parsed.uid, Some(0));
    assert_eq!(parsed.package_command.as_deref(), Some("apt-get"));
    assert_eq!(parsed.tools["Xvnc"].as_deref(), Some("/usr/bin/Xvnc"));
    assert_eq!(parsed.tmux_version.as_deref(), Some("tmux 3.4"));
    assert!(rt::re!(r"^ DE pulse", "m").test(&parsed.ffmpeg_devices));
    assert!(parsed.ffmpeg_encoders.contains("libopus"));
    assert_eq!(parsed.chrome, Some(BoxGuiChrome { path: "/opt/google/chrome/chrome".into(), version: "Google Chrome 156.0.8078.47".into() }));
    assert!(parsed.chrome_skipped.is_empty());

    let fresh = parse_gui_probe(FRESH);
    assert_eq!(fresh.tools["Xvnc"], None);
    assert!(fresh.sudo);
    assert_eq!(fresh.chrome, None);
    assert_eq!(fresh.chrome_skipped, ["/usr/bin/chromium-browser"]);
}

/// only absolute tool paths count; unknown keys and garbage are ignored
#[test]
fn only_absolute_tool_paths_count() {
    let parsed = parse_gui_probe("tool:tmux=tmux\nuid=abc\nnonsense\n=x\nfoo=bar\nchrome=chromium\n");
    assert_eq!(parsed.tools["tmux"], None);
    assert_eq!(parsed.uid, None);
    assert_eq!(parsed.chrome, None);
    assert_eq!(parsed.package_command, None);
}

/// a section line that looks like key=value stays in its section
#[test]
fn section_lines_stay_in_their_section() {
    let parsed = parse_gui_probe(">>> ffmpeg-encoders\nuid=0\n<<< ffmpeg-encoders\n");
    assert_eq!(parsed.uid, None);
    assert_eq!(parsed.ffmpeg_encoders, "uid=0");
}

/// the box status follows the host's rules
#[test]
fn status_follows_the_host_rules() {
    let installed = || parse_gui_probe(INSTALLED);
    let DesktopHostEvaluation { status, missing_packages } = evaluate_box_desktop(&installed());
    assert!(status.available);
    assert!(status.audio_available);
    assert!(status.tmux_usable);
    assert!(missing_packages.is_empty());
    assert!(status.warnings.is_empty());

    let mut fresh = evaluate_box_desktop(&parse_gui_probe(FRESH));
    assert!(!fresh.status.available);
    fresh.missing_packages.sort();
    assert_eq!(
        fresh.missing_packages,
        ["ffmpeg", "libgl1-mesa-dri", "openbox", "pulseaudio", "pulseaudio-utils", "tigervnc-standalone-server", "xcompmgr"]
    );

    let old_tmux = evaluate_box_desktop(&BoxGuiFacts { tmux_version: Some("tmux 3.1c".into()), ..installed() });
    assert!(!old_tmux.status.available);
    assert!(old_tmux.status.warnings.iter().any(|warning| warning.starts_with("tmux is older than 3.2")));

    let no_passwd = evaluate_box_desktop(&BoxGuiFacts { passwd_entry: false, machine_id: false, ..installed() });
    assert!(no_passwd.status.warnings.iter().any(|warning| warning == "The box user has no passwd entry; some apps may fail to start."));
    assert!(no_passwd.status.warnings.iter().any(|warning| warning.starts_with("/etc/machine-id")));

    let no_opus = evaluate_box_desktop(&BoxGuiFacts { ffmpeg_encoders: String::new(), ..installed() });
    assert!(!no_opus.status.audio_available);
    assert!(!no_opus.status.ffmpeg_opus);
}

/// the install plan names packages per package manager, plus a terminal and fonts
#[test]
fn install_plan_per_package_manager() {
    let fresh = parse_gui_probe(FRESH);
    let missing = evaluate_box_desktop(&fresh).missing_packages;
    let apt = desktop_install_plan(&fresh, &missing, BoxPackageManager::Apt);
    assert_eq!(apt.required, [["tigervnc-standalone-server"], ["openbox"]]);
    assert_eq!(
        apt.optional,
        [["libgl1-mesa-dri"], ["pulseaudio"], ["pulseaudio-utils"], ["ffmpeg"], ["xcompmgr"], ["xterm"], ["fonts-dejavu-core"]]
    );

    let dnf = desktop_install_plan(&fresh, &missing, BoxPackageManager::Dnf);
    assert_eq!(dnf.required, [["tigervnc-server-minimal"], ["openbox"]]);
    let optional: [&[&str]; 7] =
        [&["mesa-dri-drivers"], &["pulseaudio"], &["pulseaudio-utils"], &["ffmpeg", "ffmpeg-free"], &["xcompmgr"], &["xterm"], &["dejavu-sans-fonts"]];
    assert_eq!(dnf.optional, optional);
    assert_eq!(manual_install_command(BoxPackageManager::Dnf, &dnf.required), "sudo dnf install -y tigervnc-server-minimal openbox");

    assert!(desktop_install_plan(&parse_gui_probe(INSTALLED), &[], BoxPackageManager::Apt).missing.is_empty());
}

/// voxl's missing runtime libraries join the optional packages; an older probe without them installs none
#[test]
fn voxl_libraries_are_optional_packages() {
    let with_libs = parse_gui_probe(&format!("{FRESH}lib:libx264.so.164=0\nlib:libyuv.so.0=0\nlib:libopus.so.0=1\nlib:libpulse-simple.so.0=0\n"));
    let missing = evaluate_box_desktop(&with_libs).missing_packages;
    let last_three = |manager| {
        let optional = desktop_install_plan(&with_libs, &missing, manager).optional;
        optional[optional.len() - 3..].to_vec()
    };
    assert_eq!(last_three(BoxPackageManager::Apt), [["libx264-164"], ["libyuv0"], ["libpulse0"]]);
    assert_eq!(last_three(BoxPackageManager::Dnf), [["x264-libs"], ["libyuv"], ["pulseaudio-libs"]]);
    assert!(desktop_install_plan(&parse_gui_probe(INSTALLED), &[], BoxPackageManager::Apt).missing.is_empty());
}

/// the probe names the optional packages the box's lists lack or that are installed already; the plan leaves them out
#[rt::test]
async fn uninstallable_packages_are_left_out() {
    let bin = rt::testing::temp_dir("orq-gui-probe-");
    let stub = |name: &str, text: &str| {
        let path = bin.write(name, &format!("#!/bin/sh\n{text}\n"));
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    };
    stub("apt-get", "exit 1");
    stub("sudo", "exit 1");
    stub("ffmpeg", "exit 0");
    stub("dpkg-query", r#"for p in "$@"; do :; done; if [ "$p" = xterm ]; then echo installed; else exit 1; fi"#);
    stub(
        "apt-cache",
        r#"shift; for p in "$@"; do case " $LISTED " in *" $p "*) echo "  $p | 1.0 | http://archive.ubuntu.com/ubuntu jammy/universe amd64 Packages" ;; esac; done"#,
    );
    let optional = |listed: &str| {
        let mut env = rt::process::env();
        env.insert("PATH".into(), format!("{}:{}", bin.path(), rt::process::env_var("PATH").unwrap_or_default()));
        env.insert("LISTED".into(), listed.into());
        let script = gui_probe_script(GuiProbeParts { desktop: true, browser: false });
        let output = exec_file_sync("/bin/sh", &["-c", &script], SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap();
        let mut facts = parse_gui_probe(&output);
        facts.tools.insert("xterm".into(), None);
        facts.fonts = true;
        facts.libraries = [("libx264.so.164".to_string(), false), ("libyuv.so.0".into(), false)].into_iter().collect();
        desktop_install_plan(&facts, &["openbox".into(), "pulseaudio".into()], BoxPackageManager::Apt).missing
    };
    assert_eq!(optional("openbox pulseaudio libyuv0"), ["openbox", "pulseaudio", "libyuv0"]);
    assert_eq!(optional("pulseaudio"), ["openbox", "pulseaudio", "libx264-164", "libyuv0"], "incomplete lists prove nothing");
}

/// dnf's lists count only when they offer openbox: an installed one is listed without them
#[rt::test]
async fn dnf_lists_count_only_when_they_offer_openbox() {
    let bin = rt::testing::temp_dir("orq-gui-probe-");
    // Without --showduplicates dnf leaves out the installed version.
    let dnf = r#"printf 'Installed Packages\nopenbox.x86_64 3.6.1-26.fc41 @fedora\n'; case " $* " in *" --showduplicates "*) printf "$OFFERED" ;; esac"#;
    for (name, text) in [("sudo", r#"shift; exec "$@""#), ("ffmpeg", "exit 0"), ("rpm", "exit 1"), ("dnf", dnf)] {
        let path = bin.write(name, &format!("#!/bin/sh\n{text}\n"));
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    // This machine may have apt-get too.
    let script = gui_probe_script(GuiProbeParts { desktop: true, browser: false }).replace("in apt-get dnf", "in dnf");
    let uninstallable = |offered: &str| {
        let mut env = rt::process::env();
        env.insert("PATH".into(), format!("{}:{}", bin.path(), rt::process::env_var("PATH").unwrap_or_default()));
        env.insert("OFFERED".into(), offered.into());
        let output = exec_file_sync("/bin/sh", &["-c", &script], SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap();
        parse_gui_probe(&output).uninstallable
    };
    assert!(uninstallable("").is_empty());
    let offered = uninstallable("Available Packages\\nopenbox.x86_64 3.6.1-26.fc41 fedora\\nxterm.x86_64 390-1.fc41 fedora\\n");
    assert!(offered.iter().any(|name| name == "pulseaudio") && !offered.iter().any(|name| name == "xterm"), "{offered:?}");
}

/// package managers and Chrome architectures
#[test]
fn package_managers_and_chrome_architectures() {
    let manager = |command: Option<&str>| package_manager_of(&BoxGuiFacts { package_command: command.map(str::to_owned), ..Default::default() });
    assert_eq!(manager(Some("apt-get")), Some(BoxPackageManager::Apt));
    assert_eq!(manager(Some("dnf")), Some(BoxPackageManager::Dnf));
    assert_eq!(manager(Some("yum")), Some(BoxPackageManager::Yum));
    assert_eq!(manager(Some("apk")), None);
    assert_eq!(manager(None), None);
    assert!(chrome_supports("x86_64"));
    assert!(chrome_supports("aarch64"));
    assert!(!chrome_supports("armv7l"));
}

/// every probe variant is valid POSIX sh
#[rt::test]
async fn probes_are_valid_sh() {
    for (desktop, browser) in [(true, true), (true, false), (false, true)] {
        syntax_ok(&gui_probe_script(GuiProbeParts { desktop, browser }));
    }
}

/// the browser probe reads the CJK and emoji fonts; only missing ones are installed, per package manager
#[rt::test]
async fn browser_probe_reads_fonts() {
    let facts = parse_gui_probe("uid=0\npm=apt-get\ncjk-fonts=0\nemoji-font=1\n");
    assert!(!facts.cjk_fonts);
    assert!(facts.emoji_font);
    assert_eq!(browser_font_choices(&facts, BoxPackageManager::Apt), [["fonts-noto-cjk"]]);
    assert_eq!(
        browser_font_choices(&BoxGuiFacts::default(), BoxPackageManager::Dnf),
        [
            ["google-noto-sans-cjk-fonts", "google-noto-sans-cjk-ttc-fonts"],
            ["google-noto-color-emoji-fonts", "google-noto-emoji-color-fonts"]
        ]
    );
    let both = BoxGuiFacts { cjk_fonts: true, emoji_font: true, ..Default::default() };
    assert!(browser_font_choices(&both, BoxPackageManager::Apt).is_empty());
    syntax_ok(&gui_probe_script(GuiProbeParts { desktop: false, browser: true }));
}
