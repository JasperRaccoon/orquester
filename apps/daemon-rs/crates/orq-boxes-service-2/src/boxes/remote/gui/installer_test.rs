//! Port of apps/daemon/src/boxes/remote/gui/installer.test.ts
use super::*;
use orq_boxes_1::boxes::contracts::{BoxExecOptions, BoxProcess, BoxProcessEvents};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use rt::abort::AbortController;
use rt::process::Signal;
use rt::stream::{PassThrough, Readable, Writable};
use rt::{Deferred, Error, Regex, re};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Probe,
    DesktopInstall,
    BrowserInstall,
    ChromeStart,
    FontsInstall,
}

struct Answer {
    stdout: &'static str,
    code: i64,
    /// Never exits on its own (until killed).
    hang: bool,
}
const HANG: Answer = Answer { stdout: "", code: 0, hang: true };

fn set_immediate(f: impl FnOnce() + 'static) {
    rt::time::set_timeout(0, f);
}

struct FakeProcess {
    this: std::rc::Weak<Self>,
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    exit_code: Cell<Option<i64>>,
    signal_code: RefCell<Option<String>>,
    killed: Cell<bool>,
    events: BoxProcessEvents,
}
impl FakeProcess {
    fn new() -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            exit_code: Cell::default(),
            signal_code: RefCell::default(),
            killed: Cell::default(),
            events: BoxProcessEvents::new(),
        })
    }
    fn finish(&self, stdout: &str, code: Option<i64>, signal: Option<&'static str>) {
        self.stdout.end_with(stdout);
        self.stderr.end();
        let this = self.this.upgrade().unwrap();
        set_immediate(move || {
            this.exit_code.set(code);
            this.signal_code.replace(signal.map(str::to_owned));
            this.events.emit_exit(code, signal);
        });
    }
    fn ended(&self) -> bool {
        self.exit_code.get().is_some() || self.signal_code.borrow().is_some()
    }
}
impl BoxProcess for FakeProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone().into()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        Some(1)
    }
    fn proc_id(&self) -> Option<&str> {
        None
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    fn signal_code(&self) -> Option<String> {
        self.signal_code.borrow().clone()
    }
    fn killed(&self) -> bool {
        self.killed.get()
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        if self.ended() {
            return false;
        }
        self.killed.set(true);
        self.finish("", None, Some(signal.map_or("SIGTERM", Signal::name)));
        true
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

#[derive(Clone)]
struct Call {
    kind: Kind,
    args: Vec<String>,
    proc: Rc<FakeProcess>,
}

struct State {
    desktop: bool,
    /// Where the desktop is installed, voxl's x264 library is missing.
    no_x264: bool,
    chrome: bool,
    /// CJK and emoji fonts are installed (most tests: yes, so their call lists stay short).
    fonts: bool,
    uid: i64,
    sudo: bool,
    pm: &'static str,
    machine: &'static str,
    tmux: &'static str,
    sandbox: bool,
    no_sandbox: bool,
}

type OnInstall = Rc<dyn Fn(&Call)>;

/// A box that answers the installer's scripts from its state: which packages are installed, whether Chrome is there and starts with or without its
/// sandbox.
struct FakeBox {
    link: Rc<LocalBoxConnection>,
    state: RefCell<State>,
    calls: RefCell<Vec<Call>>,
    /// Per-kind overrides, consumed in order.
    answers: RefCell<HashMap<Kind, VecDeque<Answer>>>,
    /// Called when an install starts, before it answers (to hold it open).
    on_install: RefCell<Option<OnInstall>>,
}
impl FakeBox {
    fn connection(&self) -> Rc<dyn BoxConnection> {
        self.link.clone()
    }
    fn count(&self, kind: Kind) -> usize {
        self.calls.borrow().iter().filter(|call| call.kind == kind).count()
    }
    fn find(&self, kind: Kind) -> Call {
        self.calls.borrow().iter().find(|call| call.kind == kind).cloned().unwrap()
    }
    fn answer_with(&self, kind: Kind, answer: Answer) {
        self.answers.borrow_mut().entry(kind).or_default().push_back(answer);
    }
    /// Resolves with the first install's call once it starts.
    fn install_started(&self) -> rt::Promise<Call> {
        let started = Deferred::new();
        let promise = started.promise();
        self.on_install.replace(Some(Rc::new(move |call: &Call| {
            started.resolve(call.clone());
        })));
        promise
    }

    fn exec(self: &Rc<Self>, options: BoxExecOptions) -> Rc<dyn BoxProcess> {
        let proc = FakeProcess::new();
        let script = options.args.join("\n");
        let kind = if script.contains("kv machine") {
            Kind::Probe
        } else if script.contains("google-chrome-stable") {
            Kind::BrowserInstall
        } else if script.contains("fonts-noto-cjk") {
            Kind::FontsInstall
        } else if script.contains("Desktop packages are installed") {
            Kind::DesktopInstall
        } else {
            Kind::ChromeStart
        };
        let call = Call { kind, args: options.args, proc: proc.clone() };
        self.calls.borrow_mut().push(call.clone());
        if let Some(signal) = options.signal {
            let proc = proc.clone();
            signal.on_abort(move |_| {
                proc.kill(None);
            });
        }
        let answer = self.answers.borrow_mut().get_mut(&kind).and_then(VecDeque::pop_front);
        let on_install = self.on_install.borrow().clone();
        if let (Kind::DesktopInstall | Kind::BrowserInstall | Kind::FontsInstall, Some(on_install)) = (kind, on_install) {
            on_install(&call);
        }
        let this = self.clone();
        set_immediate(move || match answer {
            Some(answer) if answer.hang => {}
            Some(answer) => call.proc.finish(answer.stdout, Some(answer.code), None),
            None => this.answer(&call, &script),
        });
        proc
    }

    fn answer(&self, call: &Call, script: &str) {
        if call.proc.ended() {
            return;
        }
        let mut state = self.state.borrow_mut();
        let (stdout, code) = match call.kind {
            Kind::Probe => (state.probe(script), 0),
            Kind::DesktopInstall => {
                state.desktop = true;
                ("Installing the desktop packages: tigervnc-standalone-server openbox\nDesktop packages are installed.\n".into(), 0)
            }
            Kind::BrowserInstall => {
                state.chrome = true;
                ("Adding Google's signed Chrome repository\nGoogle Chrome is installed.\n".into(), 0)
            }
            Kind::FontsInstall => {
                state.fonts = true;
                ("Installing fonts: fonts-noto-cjk fonts-noto-color-emoji\nFonts are installed.\n".into(), 0)
            }
            Kind::ChromeStart => {
                let try_sandbox = call.args.last().is_some_and(|arg| arg == "1") && state.uid != 0;
                if try_sandbox && state.sandbox {
                    ("sandbox=ok\n".into(), 0)
                } else {
                    let mut lines = if try_sandbox { vec!["sandbox=fail", "sandbox-log: No usable sandbox!"] } else { vec![] };
                    lines.push(if state.no_sandbox { "nosandbox=ok" } else { "nosandbox=fail\nnosandbox-log: Trace/breakpoint trap" });
                    (format!("{}\n", lines.join("\n")), if state.no_sandbox { 0 } else { 1 })
                }
            }
        };
        call.proc.finish(&stdout, Some(code), None);
    }
}
impl State {
    fn probe(&self, script: &str) -> String {
        let flag = |on: bool| if on { 1 } else { 0 };
        let mut lines = vec![
            format!("machine={}", self.machine),
            format!("uid={}", self.uid),
            format!("sudo={}", flag(self.sudo)),
            format!("pm={}", self.pm),
            "passwd=1".into(),
        ];
        if script.contains("tool:") {
            let have = |name: &str| if self.desktop { format!("tool:{name}=/usr/bin/{name}") } else { format!("tool:{name}=") };
            lines.extend([
                have("Xvnc"),
                have("openbox"),
                "tool:dbus-daemon=/usr/bin/dbus-daemon".into(),
                "tool:tmux=/usr/bin/tmux".into(),
                have("pulseaudio"),
                have("pactl"),
                have("ffmpeg"),
                have("xcompmgr"),
                have("xterm"),
                format!("tmux-version={}", self.tmux),
                format!("mesa={}", flag(self.desktop)),
                "machine-id=1".into(),
                format!("fonts={}", flag(self.desktop)),
                format!("lib:libx264.so.164={}", flag(!self.no_x264)),
            ]);
            if self.desktop {
                lines.extend(
                    [
                        ">>> ffmpeg-devices",
                        " DE pulse           Pulse audio output",
                        "<<< ffmpeg-devices",
                        ">>> ffmpeg-encoders",
                        " A....D libopus              libopus Opus",
                        "<<< ffmpeg-encoders",
                    ]
                    .map(str::to_owned),
                );
            }
        }
        if script.contains("cjk-fonts") {
            lines.extend([format!("cjk-fonts={}", flag(self.fonts)), format!("emoji-font={}", flag(self.fonts))]);
        }
        if self.chrome {
            lines.extend(["chrome=/opt/google/chrome/chrome".into(), "chrome-version=Google Chrome 156.0.8078.47".into()]);
        }
        format!("{}\n", lines.join("\n"))
    }
}

fn fake_box(sys: BoxSysInfoOverrides) -> Rc<FakeBox> {
    let sys = BoxSysInfoOverrides {
        os: sys.os.or(Some(BoxOs::Linux)),
        user: sys.user.or(Some("root".into())),
        is_root: sys.is_root.or(Some(true)),
        container: sys.container.or(Some(false)),
        ..sys
    };
    let fake = Rc::new(FakeBox {
        link: local_box_connection(LocalBoxConnectionOptions { box_id: Some("box1".into()), sys, ..Default::default() }),
        state: RefCell::new(State {
            desktop: false,
            no_x264: false,
            chrome: false,
            fonts: true,
            uid: 0,
            sudo: false,
            pm: "apt-get",
            machine: "x86_64",
            tmux: "tmux 3.4",
            sandbox: true,
            no_sandbox: true,
        }),
        calls: RefCell::default(),
        answers: RefCell::default(),
        on_install: RefCell::default(),
    });
    let exec = fake.clone();
    fake.link.exec.replace(Rc::new(move |options| Ok(exec.exec(options))));
    fake
}
fn root_box() -> Rc<FakeBox> {
    fake_box(BoxSysInfoOverrides::default())
}
/// A box whose user is `dev` (uid 1000).
fn user_box(sys: BoxSysInfoOverrides) -> Rc<FakeBox> {
    let fake = fake_box(BoxSysInfoOverrides { user: Some("dev".into()), is_root: Some(false), ..sys });
    fake.state.borrow_mut().uid = 1000;
    fake
}

fn installer() -> Rc<dyn BoxGuiInstaller> {
    create_box_gui_installer(BoxGuiInstallerDeps::default())
}
fn with_progress(lines: &Rc<RefCell<Vec<String>>>) -> BoxGuiInstallOptions {
    let lines = lines.clone();
    BoxGuiInstallOptions { on_progress: Some(Rc::new(move |line: &str| lines.borrow_mut().push(line.into()))), ..Default::default() }
}
fn with_signal(signal: AbortSignal) -> BoxGuiInstallOptions {
    BoxGuiInstallOptions { signal: Some(signal), ..Default::default() }
}

#[track_caller]
fn rejects_gui<T: std::fmt::Debug>(result: Result<T>, pattern: &Regex) -> BoxGuiUnavailableError {
    let error = result.unwrap_err();
    assert_eq!(error.code(), Some("BOX_GUI_UNAVAILABLE"), "{error}");
    let refusal = error.downcast_ref::<BoxGuiUnavailableError>().unwrap().clone();
    assert!(pattern.test(&refusal.message), "{}", refusal.message);
    refusal
}

fn chrome_runtime(no_sandbox: bool) -> BoxBrowserRuntime {
    BoxBrowserRuntime {
        chromium_path: "/opt/google/chrome/chrome".into(),
        no_sandbox,
    }
}

/// a non-Linux box: desktopStatus explains, ensure* refuse, nothing runs in the box
#[rt::test]
async fn non_linux_box_is_refused() {
    let fake = fake_box(BoxSysInfoOverrides { os: Some(BoxOs::Darwin), ..Default::default() });
    let installer = installer();
    let status = installer.desktop_status(fake.connection(), Default::default()).await.unwrap();
    assert!(!status.available);
    assert!(status.install_hint.is_some_and(|hint| !hint.is_empty()));
    rejects_gui(installer.ensure_desktop(fake.connection(), Default::default()).await, re!(r"runs? only in Linux VMs"));
    rejects_gui(installer.ensure_browser(fake.connection(), Default::default()).await, re!(r"runs only in Linux VMs"));
    assert!(fake.calls.borrow().is_empty());
}

/// desktopStatus probes without installing and says what will be installed
#[rt::test]
async fn desktop_status_probes_without_installing() {
    let fake = root_box();
    let status = installer().desktop_status(fake.connection(), Default::default()).await.unwrap();
    assert!(!status.available);
    assert!(status.install_hint.is_some_and(|hint| !hint.is_empty()));
    assert_eq!(status.installs_on_open, Some(true), "a root box installs what is missing by itself");
    assert_eq!(fake.count(Kind::DesktopInstall) + fake.count(Kind::BrowserInstall) + fake.count(Kind::FontsInstall), 0);
}

/// ensureDesktop as root installs once, re-probes, streams progress, and is memoized
#[rt::test]
async fn ensure_desktop_installs_once_and_is_memoized() {
    let fake = root_box();
    let installer = installer();
    let lines = Rc::default();
    let status = installer.ensure_desktop(fake.connection(), with_progress(&lines)).await.unwrap();
    assert!(status.available);
    assert!(status.audio_available);
    assert_eq!(status.install_hint, None);
    assert_eq!(status.installs_on_open, None, "nothing left to install");
    assert_eq!(fake.count(Kind::DesktopInstall), 1);
    assert_ne!(fake.find(Kind::DesktopInstall).args[1], sudo_runner_script(), "root runs the script directly");
    assert!(lines.borrow().iter().any(|line| line == "Desktop packages are installed."), "{:?}", lines.borrow());
    let calls_before_memo = fake.calls.borrow().len();
    fake.state.borrow_mut().desktop = false;
    let kept = installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap();
    assert!(kept.available, "the second call keeps the successful result");
    assert_eq!(fake.calls.borrow().len(), calls_before_memo, "a successful memo performs no box work");
    installer.forget("box1");
    assert!(installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap().available);
    assert_eq!(fake.count(Kind::DesktopInstall), 2, "after forget it checks again and repairs the changed box");
}

/// progress drops blank lines and apt's repeated lock-wait line
#[rt::test]
async fn progress_drops_blank_and_repeated_lines() {
    const WAIT: &str = "Waiting for cache lock: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 42 (apt-get)...";
    const OUTPUT: &str = "Waiting for cache lock: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 42 (apt-get)...
Waiting for cache lock: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 42 (apt-get)...

Waiting for cache lock: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 42 (apt-get)...
Setting up openbox
Desktop packages are installed.
";
    let fake = root_box();
    fake.answer_with(Kind::DesktopInstall, Answer { stdout: OUTPUT, code: 0, hang: false });
    let installed = fake.clone();
    fake.on_install.replace(Some(Rc::new(move |_| installed.state.borrow_mut().desktop = true)));
    let lines = Rc::default();
    installer().ensure_desktop(fake.connection(), with_progress(&lines)).await.unwrap();
    let kept: Vec<String> = lines.borrow().iter().filter(|line| *line == WAIT || *line == "Setting up openbox").cloned().collect();
    assert_eq!(kept, [WAIT, "Setting up openbox"]);
}

/// an install that leaves the desktop unusable is refused with the reason
#[rt::test]
async fn an_unusable_desktop_is_refused() {
    let fake = root_box();
    fake.answer_with(Kind::DesktopInstall, Answer { stdout: "Desktop packages are installed.\n", code: 0, hang: false });
    rejects_gui(installer().ensure_desktop(fake.connection(), Default::default()).await, re!(r"Xvnc.*openbox"));
}

/// a desktop stack that installing cannot fix (tmux older than 3.2) is refused, not resolved
#[rt::test]
async fn an_old_tmux_is_refused() {
    let installed = root_box();
    installed.state.borrow_mut().desktop = true;
    installed.state.borrow_mut().tmux = "tmux 3.1c";
    rejects_gui(installer().ensure_desktop(installed.connection(), Default::default()).await, re!(r"tmux.*3\.2"));
    assert_eq!(installed.count(Kind::DesktopInstall), 0);

    let fresh = root_box();
    fresh.state.borrow_mut().tmux = "tmux 3.1c";
    rejects_gui(installer().ensure_desktop(fresh.connection(), Default::default()).await, re!(r"tmux.*3\.2"));
}

/// a sudoer installs through sudo -n; the probe and Chrome check run as the user
#[rt::test]
async fn a_sudoer_installs_through_sudo() {
    let fake = user_box(BoxSysInfoOverrides { can_elevate: Some(true), ..Default::default() });
    fake.state.borrow_mut().sudo = true;
    let installer = installer();
    installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap();
    let install = fake.find(Kind::DesktopInstall);
    assert_eq!(install.args[1], sudo_runner_script());
    let runtime = installer.ensure_browser(fake.connection(), Default::default()).await.unwrap();
    assert_eq!(runtime, chrome_runtime(false));
    for call in fake.calls.borrow().iter().filter(|call| matches!(call.kind, Kind::Probe | Kind::ChromeStart)) {
        assert_ne!(call.args[1], sudo_runner_script());
    }
    assert_eq!(fake.find(Kind::ChromeStart).args.last().unwrap(), "1", "a normal user tries the sandbox");
}

/// no root and no sudo: a refusal naming the packages and the command, nothing installed
#[rt::test]
async fn no_root_and_no_sudo_is_refused() {
    let fake = user_box(BoxSysInfoOverrides::default());
    let installer = installer();
    let refused = installer.ensure_desktop(fake.connection(), Default::default()).await;
    let error = rejects_gui(refused, re!(r"tigervnc-standalone-server.*openbox"));
    assert!(re!(r"sudo apt-get.*tigervnc-standalone-server.*openbox").test(error.hint.as_deref().unwrap_or_default()));
    rejects_gui(installer.ensure_browser(fake.connection(), Default::default()).await, re!(r"Chrome|Chromium"));
    assert_eq!(fake.count(Kind::DesktopInstall) + fake.count(Kind::BrowserInstall), 0);
}

/// an unsupported package manager or architecture is refused clearly
#[rt::test]
async fn unsupported_manager_or_architecture_is_refused() {
    let pacman = root_box();
    pacman.state.borrow_mut().pm = "pacman";
    rejects_gui(installer().ensure_desktop(pacman.connection(), Default::default()).await, re!("pacman"));
    rejects_gui(installer().ensure_browser(pacman.connection(), Default::default()).await, re!("pacman"));
    let arm32 = root_box();
    arm32.state.borrow_mut().machine = "armv7l";
    rejects_gui(installer().ensure_browser(arm32.connection(), Default::default()).await, re!("armv7l"));
}

/// a failed install is reported with its log tail and not memoized
#[rt::test]
async fn a_failed_install_reports_its_log_and_is_retried() {
    const OUTPUT: &str = "Installing the desktop packages: tigervnc-standalone-server openbox\nE: Unable to locate package openbox\nCould not install the desktop packages.\n";
    let fake = root_box();
    fake.answer_with(Kind::DesktopInstall, Answer { stdout: OUTPUT, code: 3, hang: false });
    let installer = installer();
    let refused = installer.ensure_desktop(fake.connection(), Default::default()).await;
    let error = rejects_gui(refused, re!(r"exit 3[\s\S]*E: Unable to locate package openbox"));
    assert!(re!(r"sudo apt-get install -y tigervnc-standalone-server openbox").test(error.hint.as_deref().unwrap_or_default()));
    let status = installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap();
    assert!(status.available, "the next call retries");
    assert_eq!(fake.count(Kind::DesktopInstall), 2);
}

/// `installer.ensure_browser(..)` started now, as calling it in TypeScript does.
fn ensure_browser(installer: &Rc<dyn BoxGuiInstaller>, fake: &Rc<FakeBox>, options: BoxGuiInstallOptions) -> rt::Promise<Result<BoxBrowserRuntime>> {
    let (installer, connection) = (installer.clone(), fake.connection());
    rt::spawn(async move { installer.ensure_browser(connection, options).await })
}
fn ensure_desktop(installer: &Rc<dyn BoxGuiInstaller>, fake: &Rc<FakeBox>, options: BoxGuiInstallOptions) -> rt::Promise<Result<DesktopHostStatus>> {
    let (installer, connection) = (installer.clone(), fake.connection());
    rt::spawn(async move { installer.ensure_desktop(connection, options).await })
}

/// concurrent callers share one run; a late joiner gets the earlier progress lines
#[rt::test]
async fn concurrent_callers_share_one_run() {
    let fake = root_box();
    let held = Deferred::<()>::new();
    let earlier_progress = Deferred::<()>::new();
    fake.answer_with(Kind::BrowserInstall, HANG);
    let (box_, release) = (fake.clone(), held.promise());
    fake.on_install.replace(Some(Rc::new(move |call: &Call| {
        call.proc.stdout.write("install-pending\n");
        let (box_, release, proc) = (box_.clone(), release.clone(), call.proc.clone());
        rt::spawn(async move {
            release.await;
            box_.state.borrow_mut().chrome = true;
            proc.finish("Google Chrome is installed.\n", Some(0), None);
        })
        .detach();
    })));
    let installer = installer();
    let late = Rc::default();
    let seen = earlier_progress.clone();
    let on_progress: BoxGuiProgress = Rc::new(move |line: &str| {
        if line == "install-pending" {
            seen.resolve(());
        }
    });
    let a = ensure_browser(&installer, &fake, BoxGuiInstallOptions { on_progress: Some(on_progress), ..Default::default() });
    earlier_progress.promise().await;
    let b = ensure_browser(&installer, &fake, with_progress(&late));
    held.resolve(());
    for runtime in [a.await, b.await] {
        assert_eq!(runtime.unwrap(), chrome_runtime(true));
    }
    assert_eq!(fake.count(Kind::BrowserInstall), 1);
    let pending = late.borrow().iter().filter(|line| *line == "install-pending").count();
    assert_eq!(pending, 1, "the joiner receives earlier box output once");
}

/// one caller's abort leaves the others waiting; the last waiter's abort stops the run
#[rt::test]
async fn the_last_waiter_leaving_stops_the_run() {
    let fake = root_box();
    fake.answer_with(Kind::DesktopInstall, HANG);
    let install_started = fake.install_started();
    let installer = installer();
    let (one, two) = (AbortController::new(), AbortController::new());
    let a = ensure_desktop(&installer, &fake, with_signal(one.signal()));
    let b = ensure_desktop(&installer, &fake, with_signal(two.signal()));
    let install = install_started.await;
    one.abort_with(Error::new("tab one closed"));
    assert_eq!(a.await.unwrap_err().message(), "tab one closed");
    assert!(!install.proc.killed(), "another caller still waits");
    two.abort_with(Error::new("tab two closed"));
    assert_eq!(b.await.unwrap_err().message(), "tab two closed");
    assert!(install.proc.killed(), "nobody waits any more: the install is stopped");

    // The abandoned run is not memoized: the next caller starts a fresh one.
    let status = installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap();
    assert!(status.available);
    assert_eq!(fake.count(Kind::DesktopInstall), 2);
}

/// an already-aborted signal rejects without starting anything
#[rt::test]
async fn an_aborted_signal_starts_nothing() {
    let fake = root_box();
    let gone = AbortController::new();
    gone.abort_with(Error::new("gone"));
    let refused = installer().ensure_browser(fake.connection(), with_signal(gone.signal())).await;
    assert_eq!(refused.unwrap_err().message(), "gone");
    assert!(fake.calls.borrow().is_empty());
}

/// forget stops a run in flight
#[rt::test]
async fn forget_stops_a_run_in_flight() {
    let fake = root_box();
    fake.answer_with(Kind::BrowserInstall, HANG);
    let install_started = fake.install_started();
    let installer = installer();
    let pending = ensure_browser(&installer, &fake, Default::default());
    let install = install_started.await;
    installer.forget("box1");
    rejects_gui(pending.await, re!("removed"));
    assert!(install.proc.killed());
}

/// a command past its deadline becomes a refusal saying so
#[rt::test(paused)]
async fn a_command_past_its_deadline_is_refused() {
    let fake = root_box();
    fake.answer_with(Kind::DesktopInstall, HANG);
    let install_started = fake.install_started();
    let refused = ensure_desktop(&installer(), &fake, Default::default());
    let install = install_started.await;
    let started = rt::time::monotonic_ms();
    rejects_gui(refused.await, re!(r"did not finish within 15 min"));
    let waited = rt::time::monotonic_ms() - started;
    // The timer, and the fake's own exit: the install command keeps its documented 15 minute deadline.
    assert!((900_000.0..=900_010.0).contains(&waited), "{waited}");
    assert!(install.proc.killed(), "the deadline stops the running install");
}

/// a desktop that already works is not refused when adding optional packages fails or takes too long
#[rt::test(paused)]
async fn a_working_desktop_is_not_refused() {
    let fake = root_box();
    fake.state.borrow_mut().desktop = true;
    fake.state.borrow_mut().no_x264 = true;
    fake.answer_with(Kind::DesktopInstall, Answer { stdout: "E: Unable to fetch some archives\n", code: 100, hang: false });
    fake.answer_with(Kind::DesktopInstall, HANG);
    let installer = installer();
    assert!(installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap().available);

    installer.forget("box1");
    assert!(installer.ensure_desktop(fake.connection(), Default::default()).await.unwrap().available);
    assert_eq!(fake.count(Kind::DesktopInstall), 2);
}

/// a disconnected box is refused before anything runs
#[rt::test]
async fn a_disconnected_box_is_refused() {
    let fake = root_box();
    fake.link.set_connected(false);
    rejects_gui(installer().ensure_desktop(fake.connection(), Default::default()).await, re!("not connected"));
    rejects_gui(installer().desktop_status(fake.connection(), Default::default()).await, re!("not connected"));
    assert!(fake.calls.borrow().is_empty());
}

/// Chrome's sandbox: blocked for a normal user means noSandbox; never trying in a container
#[rt::test]
async fn a_blocked_sandbox_means_no_sandbox() {
    let blocked = user_box(BoxSysInfoOverrides::default());
    blocked.state.borrow_mut().chrome = true;
    blocked.state.borrow_mut().sandbox = false;
    assert!(installer().ensure_browser(blocked.connection(), Default::default()).await.unwrap().no_sandbox);

    let container = user_box(BoxSysInfoOverrides { container: Some(true), ..Default::default() });
    container.state.borrow_mut().chrome = true;
    assert!(installer().ensure_browser(container.connection(), Default::default()).await.unwrap().no_sandbox);
}

/// Chrome that does not start at all is refused with its log
#[rt::test]
async fn chrome_that_does_not_start_is_refused() {
    let fake = root_box();
    fake.state.borrow_mut().chrome = true;
    fake.state.borrow_mut().no_sandbox = false;
    let refused = installer().ensure_browser(fake.connection(), Default::default()).await;
    rejects_gui(refused, re!(r"/opt/google/chrome/chrome[\s\S]*Trace/breakpoint trap"));
}

/// ensureBrowser adds CJK and emoji fonts the box lacks before checking Chrome; never without root
#[rt::test]
async fn ensure_browser_adds_missing_fonts() {
    let fake = root_box();
    fake.state.borrow_mut().chrome = true;
    fake.state.borrow_mut().fonts = false;
    installer().ensure_browser(fake.connection(), Default::default()).await.unwrap();
    assert_eq!(fake.count(Kind::FontsInstall), 1);
    let install = fake.find(Kind::FontsInstall);
    let script = &install.args[install.args.iter().position(|arg| arg == "-c").unwrap() + 1];
    assert!(script.contains("fonts-noto-cjk"));
    assert!(script.contains("fonts-noto-color-emoji"));

    let user = user_box(BoxSysInfoOverrides::default());
    user.state.borrow_mut().chrome = true;
    user.state.borrow_mut().fonts = false;
    installer().ensure_browser(user.connection(), Default::default()).await.unwrap();
    assert_eq!(user.count(Kind::FontsInstall), 0);
}

/// fonts that cannot be installed cost a progress line, not the browser
#[rt::test]
async fn failed_fonts_cost_a_progress_line() {
    let fake = root_box();
    fake.state.borrow_mut().chrome = true;
    fake.state.borrow_mut().fonts = false;
    fake.answer_with(Kind::FontsInstall, Answer { stdout: "E: Unable to locate package fonts-noto-cjk\n", code: 100, hang: false });
    let lines = Rc::default();
    let runtime = installer().ensure_browser(fake.connection(), with_progress(&lines)).await.unwrap();
    assert_eq!(runtime.chromium_path, "/opt/google/chrome/chrome");
    assert!(lines.borrow().iter().any(|line| line == "E: Unable to locate package fonts-noto-cjk"), "{:?}", lines.borrow());
}
