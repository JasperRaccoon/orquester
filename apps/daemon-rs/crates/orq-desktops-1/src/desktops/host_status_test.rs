//! Port of apps/daemon/src/desktops/host-status.test.ts
use super::*;
use rt::fs::WriteFileOptions;
use rt::testing::temp_dir;

// Captured from ffmpeg 6.1.1 on Ubuntu 24.04 (trimmed).
const DEVICES: &str = "Devices:
 D. = Demuxing supported
 .E = Muxing supported
 --
 DE alsa            ALSA audio output
  E caca            caca (color ASCII art) output device
 D  lavfi           Libavfilter virtual input device
 DE pulse           Pulse audio output
  E sdl,sdl2        SDL2 output device
 D  x11grab         X11 screen capture, using XCB
";

const ENCODERS: &str = "Encoders:
 V..... = Video
 A..... = Audio
 ------
 A....D aac                  AAC (Advanced Audio Coding)
 A..X.D opus                 Opus
 A....D libopus              libopus Opus (codec opus)
";

/// "ffmpeg pulse input: needs the D flag on the pulse row"
#[test]
fn ffmpeg_pulse_input_needs_the_d_flag_on_the_pulse_row() {
    assert!(parse_ffmpeg_pulse_input(DEVICES));
    assert!(!parse_ffmpeg_pulse_input(&DEVICES.replace(" DE pulse", "  E pulse")));
    assert!(!parse_ffmpeg_pulse_input(&DEVICES.replace(" DE pulse", " DE alsa2")));
    assert!(parse_ffmpeg_pulse_input(" D  jack,pulse   list\n"));
    // The legend lines never count.
    assert!(!parse_ffmpeg_pulse_input(" D. = Demuxing supported\n"));
    assert!(!parse_ffmpeg_pulse_input(""));
}

/// "ffmpeg libopus encoder: the native opus encoder is not enough"
#[test]
fn ffmpeg_libopus_encoder_the_native_one_is_not_enough() {
    assert!(parse_ffmpeg_opus_encoder(ENCODERS));
    assert!(!parse_ffmpeg_opus_encoder(&rt::re!("^ A....D libopus.*$", "m").replace(ENCODERS, "")));
    assert!(!parse_ffmpeg_opus_encoder(""));
}

/// "install hint lists only the missing packages, in list order"
#[test]
fn install_hint_lists_only_the_missing_packages_in_order() {
    assert_eq!(build_install_hint(&[] as &[&str]), None);
    assert_eq!(
        build_install_hint(&["ffmpeg", "openbox", "tigervnc-standalone-server"]).unwrap(),
        "sudo apt-get install -y tigervnc-standalone-server openbox ffmpeg"
    );
    assert_eq!(
        build_install_hint(&["tmux", "dbus-x11", "libgl1-mesa-dri", "pulseaudio-utils", "pulseaudio"]).unwrap(),
        "sudo apt-get install -y pulseaudio pulseaudio-utils dbus-x11 libgl1-mesa-dri tmux"
    );
}

/// "resolveTool finds executables on the given PATH only"
#[test]
fn resolve_tool_finds_executables_on_the_given_path_only() {
    let dir = temp_dir("orq-desktop-tools-");
    sync::write_file_with(&dir.join("Xvnc"), "#!/bin/sh\n", WriteFileOptions::new().mode(0o755)).unwrap();
    sync::write_file_with(&dir.join("openbox"), "not executable", WriteFileOptions::new().mode(0o644)).unwrap();
    assert_eq!(resolve_tool("Xvnc", Some(&dir)), Some(dir.join("Xvnc")));
    assert_eq!(resolve_tool("openbox", Some(&dir)), None);
    assert_eq!(resolve_tool("tmux", Some(&dir)), None);
}

/// apt-get as root, faked: `install` puts every desktop tool on `dir` unless it is told to fail first.
struct FakeApt {
    dir: String,
    available: bool,
    failing: Cell<usize>,
    calls: RefCell<Vec<Vec<String>>>,
}
#[async_trait(?Send)]
impl HostAptGet for FakeApt {
    async fn available(&self) -> Result<bool> {
        Ok(self.available)
    }
    async fn run(&self, args: &[String]) -> Result<HostAptGetResult> {
        self.calls.borrow_mut().push(args.to_vec());
        if !args.iter().any(|arg| arg == "install") {
            return Ok(HostAptGetResult { code: 0, output: "Reading package lists...\n".to_owned() });
        }
        if self.failing.get() > 0 {
            self.failing.set(self.failing.get() - 1);
            return Ok(HostAptGetResult { code: 100, output: "Reading package lists...\nE: Unable to locate package openbox\n".to_owned() });
        }
        for tool in DESKTOP_TOOLS {
            rt::fs::write_file_with(&path::join(&[&self.dir, tool.name]), "#!/bin/sh\n", WriteFileOptions::new().mode(0o755)).await?;
        }
        Ok(HostAptGetResult::default())
    }
}
impl FakeApt {
    fn new(dir: &str, available: bool, failing_installs: usize) -> Rc<Self> {
        Rc::new(Self { dir: dir.to_owned(), available, failing: Cell::new(failing_installs), calls: RefCell::default() })
    }
    fn verbs(&self) -> Vec<&'static str> {
        self.calls.borrow().iter().map(|args| if args.iter().any(|arg| arg == "install") { "install" } else { "update" }).collect()
    }
}
fn probe(dir: &str, apt: &Rc<FakeApt>, voxl: Option<ReadVoxlStatus>) -> Rc<DesktopHostProbe> {
    let dir = dir.to_owned();
    DesktopHostProbe::new(DesktopHostProbeOptions { path: Some(Rc::new(move || dir.clone())), apt: Some(apt.clone()), voxl })
}

/// "a host without the tools is unavailable with an install hint"
#[rt::test]
async fn a_host_without_the_tools_is_unavailable_with_an_install_hint() {
    let dir = temp_dir("orq-desktop-empty-");
    let status = probe(&dir, &FakeApt::new(&dir, false, 0), None).status().await.unwrap();
    assert!(!status.available);
    assert!(!status.audio_available);
    assert!(!status.tmux_usable);
    assert!(status.tools.iter().all(|tool| tool.path.is_none()));
    assert!(status.install_hint.unwrap().starts_with("sudo apt-get install -y tigervnc-standalone-server openbox pulseaudio "));
    let required: Vec<_> = status.tools.iter().filter(|tool| tool.required).map(|tool| tool.name.as_str()).collect();
    assert_eq!(required, ["Xvnc", "openbox", "dbus-daemon", "tmux"]);
}

/// "a tmux installed by hand counts at the next status"
#[rt::test]
async fn a_tmux_installed_by_hand_counts_at_the_next_status() {
    let dir = temp_dir("orq-desktop-tmux-");
    // `process.env` is this test's own.
    rt::env::set("PATH", dir.path());
    let probe = probe(&dir, &FakeApt::new(&dir, false, 0), None);
    assert!(!probe.status().await.unwrap().tmux_usable);
    sync::write_file_with(&dir.join("tmux"), "#!/bin/sh\necho tmux 3.4\n", WriteFileOptions::new().mode(0o755)).unwrap();
    let status = probe.status().await.unwrap();
    assert!(status.tmux_usable);
    assert!(!status.warnings.iter().any(|warning| warning.contains("tmux")));
}

/// "voxl is reported as an optional tool: a voxl that cannot be checked never makes desktops unavailable"
#[rt::test]
async fn voxl_is_reported_as_an_optional_tool() {
    let dir = temp_dir("orq-desktop-voxl-");
    let apt = FakeApt::new(&dir, false, 0);
    let voxl = DesktopVoxlStatus { available: true, version: Some("0.3.4".into()), path: Some("/usr/local/bin/voxl".into()), reason: None };
    let there = voxl.clone();
    let read: ReadVoxlStatus = Rc::new(move || {
        let there = there.clone();
        Box::pin(async move { Ok(there) })
    });
    assert_eq!(probe(&dir, &apt, Some(read)).status().await.unwrap().voxl, Some(voxl));
    let fails: ReadVoxlStatus = Rc::new(|| Box::pin(async { Err(Error::new("EACCES")) }));
    let failing = probe(&dir, &apt, Some(fails)).status().await.unwrap().voxl.unwrap();
    assert!(!failing.available);
    assert!(failing.reason.unwrap().contains("EACCES"));
}

/// "install: apt-get installs the missing packages, refreshing the lists once when it fails"
#[rt::test]
async fn install_refreshes_the_lists_once_when_it_fails() {
    let dir = temp_dir("orq-desktop-install-");
    let fake = FakeApt::new(&dir, true, 1);
    let probe = probe(&dir, &fake, None);
    assert_eq!(probe.status().await.unwrap().can_install, Some(true));

    let status = probe.install().await.unwrap();
    assert_eq!(fake.verbs(), ["install", "update", "install"]);
    let first = fake.calls.borrow()[0].clone();
    let installed = &first[first.iter().position(|arg| arg == "--no-install-recommends").unwrap() + 1..];
    assert_eq!(installed[..2], ["tigervnc-standalone-server", "openbox"]);
    assert!(status.tools.iter().all(|tool| tool.path.is_some()));
}

/// "install: a failure after the refresh rejects with apt-get's output"
#[rt::test]
async fn install_a_failure_after_the_refresh_rejects_with_the_output() {
    let dir = temp_dir("orq-desktop-install-");
    let fake = FakeApt::new(&dir, true, 2);
    let error = probe(&dir, &fake, None).install().await.unwrap_err();
    let error = error.downcast_ref::<DesktopHostInstallError>().unwrap();
    assert_eq!(error.reason, DesktopHostInstallErrorReason::Failed);
    assert!(error.message.contains("Unable to locate package openbox"));
    assert_eq!(fake.verbs(), ["install", "update", "install"]);
}

/// "install: without apt-get as root nothing runs and the hint comes back"
#[rt::test]
async fn install_without_apt_get_as_root_nothing_runs() {
    let dir = temp_dir("orq-desktop-install-");
    let fake = FakeApt::new(&dir, false, 0);
    let probe = probe(&dir, &fake, None);
    assert_eq!(probe.status().await.unwrap().can_install, None);
    let error = probe.install().await.unwrap_err();
    let error = error.downcast_ref::<DesktopHostInstallError>().unwrap();
    assert_eq!(error.reason, DesktopHostInstallErrorReason::Unavailable);
    assert!(error.hint.as_ref().unwrap().starts_with("sudo apt-get install -y tigervnc-standalone-server "));
    assert!(fake.calls.borrow().is_empty());
}
