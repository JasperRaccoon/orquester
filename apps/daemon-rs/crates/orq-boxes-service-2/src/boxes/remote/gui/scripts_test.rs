//! Port of apps/daemon/src/boxes/remote/gui/scripts.test.ts
use super::*;
use rt::process::{ExecException, ExecFileOptions, SIGTERM, SpawnOptions, SpawnSyncOptions, Stdio, exec_file, exec_file_sync, getuid, spawn};
use rt::re;
use rt::testing::{TempDir, temp_dir};
use std::os::unix::fs::PermissionsExt;

fn syntax_ok(script: &str) {
    exec_file_sync("/bin/sh", &["-n", "-c", script], SpawnSyncOptions::default()).unwrap();
}

/// Run `script` with stub commands first on PATH: the exit code and output.
async fn run_with_stubs(script: &str, bin: &str, env: &[(&str, &str)], args: &[&str]) -> (i64, String) {
    let mut all = rt::process::env();
    let path = format!("{bin}:{}", rt::process::env_var("PATH").unwrap_or_default());
    all.insert("PATH".into(), path);
    all.extend(env.iter().map(|(key, value)| (key.to_string(), value.to_string())));
    let argv: Vec<&str> = ["-c", script, "sh"].into_iter().chain(args.iter().copied()).collect();
    match exec_file("/bin/sh", &argv, ExecFileOptions { env: Some(all), ..Default::default() }).await {
        Ok(output) => (0, format!("{}{}", output.stdout, output.stderr)),
        Err(error) => {
            let failed = error.downcast_ref::<ExecException>().unwrap();
            (failed.exit_code.unwrap_or(1), format!("{}{}", failed.stdout, failed.stderr))
        }
    }
}

fn executable(dir: &TempDir, name: &str, text: &str) -> String {
    let path = dir.write(name, text);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Stubs {
    dir: TempDir,
    log: String,
}
impl Stubs {
    /// A fake package manager `name`: logs each call to $LOG; `update` marks the lists fresh; an install fails until then (apt only, like stale
    /// lists), or when it names a package in $FAIL.
    fn new(manager: &str) -> Self {
        let dir = temp_dir("orq-gui-stubs-");
        let needs_update = if manager == "apt-get" { 1 } else { 0 };
        let stub = [
            "#!/bin/sh".to_string(),
            format!(r#"echo "{manager} $*" >> "$LOG""#),
            r#"echo "noninteractive=$DEBIAN_FRONTEND" >> "$LOG""#.into(),
            r#"cmd=; for a in "$@"; do case $a in update | install) cmd=$a ;; esac; done"#.into(),
            r#"if [ "$cmd" = update ]; then : > "$STATE/updated"; exit 0; fi"#.into(),
            format!(r#"if [ {needs_update} = 1 ] && [ ! -f "$STATE/updated" ]; then echo "E: Unable to locate package"; exit 100; fi"#),
            r#"for a in "$@"; do case " $FAIL " in *" $a "*) echo "E: Unable to locate package $a"; exit 100 ;; esac; done"#.into(),
            "exit 0".into(),
        ];
        executable(&dir, manager, &stub.join("\n"));
        executable(&dir, "dpkg", "#!/bin/sh\necho \"dpkg $*\" >> \"$LOG\"\n[ \"$1\" = --print-architecture ] && echo amd64\nexit 0\n");
        executable(&dir, "dbus-uuidgen", "#!/bin/sh\necho \"dbus-uuidgen $*\" >> \"$LOG\"\nexit 0\n");
        let log = dir.join("calls.log");
        Self { dir, log }
    }
    async fn run(&self, script: &str, fail: &str) -> (i64, String) {
        run_with_stubs(script, self.dir.path(), &[("LOG", &self.log), ("STATE", self.dir.path()), ("FAIL", fail)], &[]).await
    }
    fn calls(&self) -> String {
        rt::fs::sync::read_file_to_string(&self.log).unwrap()
    }
}

fn plan_script(manager: BoxPackageManager) -> String {
    desktop_install_script(
        manager,
        &[vec!["tigervnc-standalone-server"], vec!["openbox"]],
        &[vec!["pulseaudio"], vec!["ffmpeg"], vec!["xterm"]],
    )
}

/// generated scripts are valid POSIX sh for every package manager
#[rt::test]
async fn scripts_are_valid_sh() {
    for manager in BoxPackageManager::ALL.iter().copied() {
        syntax_ok(&plan_script(manager));
        syntax_ok(&desktop_install_script(manager, &[], &[]));
        syntax_ok(&browser_install_script(manager));
    }
    syntax_ok(&chrome_start_script());
}

/// the Chrome install names Google's signed repository and distro keyring paths
#[test]
fn chrome_install_names_the_signed_repository() {
    let apt = browser_install_script(BoxPackageManager::Apt);
    assert!(apt.contains("https://dl.google.com/linux/linux_signing_key.pub"));
    assert!(apt.contains("'/etc/apt/sources.list.d/google-chrome.list'"));
    assert!(apt.contains("--proto '=https'"));
    assert!(apt.contains("google-chrome-stable"));
    // Chrome's postinst takes the repository over; a later run reuses it, and our key goes once unused.
    assert!(apt.contains("/etc/apt/sources.list.d/google-chrome.sources"));
    assert!(apt.contains("/usr/share/keyrings/google-chrome.gpg"));
    let rpm = browser_install_script(BoxPackageManager::Dnf);
    assert!(rpm.contains("gpgcheck=1"));
    assert!(rpm.contains("baseurl=https://dl.google.com/linux/chrome/rpm/stable/$basearch"));
    assert!(rpm.contains("gpgkey=https://dl.google.com/linux/linux_signing_key.pub"));
}

/// apt: stale lists are refreshed and the install retried; a missing optional package is skipped alone
#[rt::test]
async fn apt_refreshes_stale_lists_and_skips_alone() {
    let stubs = Stubs::new("apt-get");
    let (code, out) = stubs.run(&plan_script(BoxPackageManager::Apt), "ffmpeg").await;
    assert_eq!(code, 0, "{out}");
    let calls = stubs.calls();
    assert!(re!(r"^noninteractive=noninteractive$", "m").test(&calls));
    assert!(re!(r"^apt-get .* -o DPkg::Lock::Timeout=600 ", "m").test(&calls));
    assert!(re!(r"^dpkg --configure -a$", "m").test(&calls));
    assert!(re!(r"apt-get .* update").test(&calls));
    assert!(re!(r"apt-get .*install --no-install-recommends tigervnc-standalone-server openbox$", "m").test(&calls));
    // The optional batch failed on ffmpeg, so each package went on its own.
    assert!(re!(r"install --no-install-recommends pulseaudio$", "m").test(&calls));
    assert!(re!(r"install --no-install-recommends xterm$", "m").test(&calls));
    assert!(out.contains("Skipped ffmpeg: it cannot be installed here."));
    assert!(out.contains("Desktop packages are installed."));
}

/// apt: a required package that cannot be installed fails the script with exit 3
#[rt::test]
async fn apt_required_failure_exits_3() {
    let stubs = Stubs::new("apt-get");
    let (code, out) = stubs.run(&plan_script(BoxPackageManager::Apt), "openbox").await;
    assert_eq!(code, 3);
    assert!(out.contains("Could not install the desktop packages."));
    assert!(!out.contains("Desktop packages are installed"));
}

/// dnf: an optional package falls back to its alternative name
#[rt::test]
async fn dnf_falls_back_to_the_alternative_name() {
    let stubs = Stubs::new("dnf");
    let script = desktop_install_script(BoxPackageManager::Dnf, &[vec!["openbox"]], &[vec!["ffmpeg", "ffmpeg-free"], vec!["xterm"]]);
    let (code, out) = stubs.run(&script, "ffmpeg").await;
    assert_eq!(code, 0, "{out}");
    assert!(re!(r"dnf install -y --setopt=install_weak_deps=False ffmpeg-free$", "m").test(&stubs.calls()));
    assert!(!out.contains("Skipped"));
}

/// a script run through sudo ends with everything it started when its runner is told to stop
#[rt::test]
async fn a_stopped_sudo_runner_ends_what_it_started() {
    let dir = temp_dir("orq-gui-sudo-");
    executable(&dir, "sudo", "#!/bin/sh\nshift\nexec \"$@\"\n");
    let run = |script: &str| {
        let mut env = rt::process::env();
        env.insert("PATH".into(), format!("{}:{}", dir.path(), rt::process::env_var("PATH").unwrap_or_default()));
        let stdio = [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into();
        let options = SpawnOptions { env: Some(env), detached: true, stdio, ..Default::default() };
        spawn("/bin/sh", &["-c", &sudo_runner_script(), "sh", "-c", script, "sh", "arg"], options).unwrap()
    };

    let status = run(r#"[ "$1" = arg ] && exit 3"#).close_event().await.unwrap();
    assert_eq!(status.code, Some(3), "arguments and exit status pass through");

    let child = run("echo started; (sleep 3; echo survived); exit 0");
    let closed = child.close_event();
    let output = rt::readline::create_interface(&child.stdout());
    let mut lines = output.lines();
    assert_eq!(lines.next().await.unwrap().unwrap(), "started");
    child.kill(SIGTERM);
    // stdout closes only once nothing the script started holds it: a surviving subshell would have printed by then.
    closed.await.unwrap();
    assert!(lines.next().await.is_none());
}

/// Chrome start check: sandbox first for a normal user, --no-sandbox when it fails
#[rt::test]
async fn chrome_start_tries_the_sandbox_first() {
    let dir = temp_dir("orq-gui-chrome-");
    // Starts only with --no-sandbox; otherwise fails the way a blocked sandbox does.
    let stub = [
        "#!/bin/sh",
        r#"for a in "$@"; do [ "$a" = --no-sandbox ] && { echo "<html><body><p>orq-gui-ok</p></body></html>"; exit 0; }; done"#,
        r#"echo "FATAL:zygote_host_impl_linux.cc No usable sandbox!" >&2"#,
        "exit 1",
    ];
    let chrome = executable(&dir, "chrome", &stub.join("\n"));
    let (_, out) = run_with_stubs(&chrome_start_script(), dir.path(), &[], &[&chrome, "1"]).await;
    let parsed = parse_chrome_start(&out);
    if getuid() == 0 {
        assert_eq!(parsed.sandbox, None, "root never tries the sandbox");
    } else {
        assert_eq!(parsed.sandbox, Some(false));
        assert!(parsed.log.iter().any(|line| line.contains("No usable sandbox")), "{out}");
    }
    assert_eq!(parsed.no_sandbox, Some(true));

    let (_, out) = run_with_stubs(&chrome_start_script(), dir.path(), &[], &[&chrome, "0"]).await;
    assert_eq!(parse_chrome_start(&out), ChromeStartResult { sandbox: None, no_sandbox: Some(true), log: vec![] });
}

/// parseChromeStart reads both attempts and their logs
#[test]
fn parse_chrome_start_reads_both_attempts() {
    assert_eq!(parse_chrome_start("sandbox=ok\n"), ChromeStartResult { sandbox: Some(true), no_sandbox: None, log: vec![] });
    assert_eq!(
        parse_chrome_start("sandbox=fail\nsandbox-log: boom\nnosandbox=fail\nnosandbox-log: bang\nnoise\n"),
        ChromeStartResult {
            sandbox: Some(false),
            no_sandbox: Some(false),
            log: vec!["sandbox-log: boom".into(), "nosandbox-log: bang".into()]
        }
    );
}

/// browser fonts: a font the distro lacks is skipped alone and the script still succeeds
#[rt::test]
async fn a_missing_font_is_skipped_alone() {
    let script = browser_fonts_script(BoxPackageManager::Apt, &[vec!["fonts-noto-cjk"], vec!["fonts-noto-color-emoji"]]);
    syntax_ok(&script);
    let stubs = Stubs::new("apt-get");
    let (code, out) = stubs.run(&script, "fonts-noto-cjk").await;
    assert_eq!(code, 0, "{out}");
    assert!(re!(r"install --no-install-recommends fonts-noto-color-emoji$", "m").test(&stubs.calls()));
    assert!(out.contains("Skipped fonts-noto-cjk: it cannot be installed here."));
    assert!(out.contains("Fonts are installed."));
}
