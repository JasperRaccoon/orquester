//! Port of apps/daemon/src/boxes/remote/gui/scripts.ts
//!
//! The POSIX shell scripts that install the desktop stack and Google Chrome in a Linux box, and the one that checks whether Chrome's sandbox starts
//! there. The install scripts expect to run as root (the installer runs them through [`sudo_runner_script`] for a sudoer); every line they print is
//! a progress line for the tab, so they `say` what they are about to do. Exit codes: 0 done, 3 a required step failed, 4 the box cannot have it
//! (architecture). Pure: the installer runs them.
use super::probe::{BoxPackageManager, PROBE_PATH, PackageChoice};
use orq_root_4::boxes::service::box_exec::sh_quote;

/// Google's Linux package signing key.
pub const GOOGLE_SIGNING_KEY_URL: &str = "https://dl.google.com/linux/linux_signing_key.pub";
/// The fingerprint of its primary key (stable since 2016; subkeys rotate).
const GOOGLE_SIGNING_KEY_FINGERPRINT: &str = "EB4C1BFD4F042F6DDDCCEC917721F63BD38B4796";
pub const GOOGLE_CHROME_DEB_REPO: &str = "https://dl.google.com/linux/chrome/deb/";
pub const GOOGLE_CHROME_RPM_REPO: &str = "https://dl.google.com/linux/chrome/rpm/stable/$basearch";
const APT_KEYRING: &str = "/etc/apt/keyrings/google-chrome.asc";
/// The file name Chrome's own postinst manages, so it never adds a second, conflicting entry.
const APT_SOURCE: &str = "/etc/apt/sources.list.d/google-chrome.list";
/// What Chrome's postinst (`/opt/google/chrome/cron/google-chrome`) turns it into.
const CHROME_OWN_SOURCE: &str = "/etc/apt/sources.list.d/google-chrome.sources";
const CHROME_OWN_KEYRING: &str = "/usr/share/keyrings/google-chrome.gpg";
const RPM_REPO_FILE: &str = "/etc/yum.repos.d/google-chrome.repo";

/// A script's exit code: a required step failed.
pub const EXIT_REQUIRED_FAILED: i64 = 3;
/// A script's exit code: the box cannot have it (architecture).
pub const EXIT_UNSUPPORTED: i64 = 4;

fn push(lines: &mut Vec<String>, more: &[&str]) {
    lines.extend(more.iter().map(|line| line.to_string()));
}

/// The prelude every install script starts with: environment, `say`, and the package helpers.
fn prelude(manager: BoxPackageManager) -> Vec<String> {
    let mut lines = vec![
        "set -u".to_string(),
        format!("PATH={PROBE_PATH}"),
        // needrestart (Ubuntu) would otherwise ask which services to restart.
        "LC_ALL=C DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a NEEDRESTART_SUSPEND=1".into(),
        "export PATH LC_ALL DEBIAN_FRONTEND NEEDRESTART_MODE NEEDRESTART_SUSPEND".into(),
        r#"say() { printf '%s\n' "$*"; }"#.into(),
    ];
    match manager {
        BoxPackageManager::Apt => push(
            &mut lines,
            &[
                // Wait for another apt (cloud-init, unattended-upgrades) instead of failing on its lock.
                r#"apt_get() { apt-get -q -y -o DPkg::Lock::Timeout=600 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold "$@"; }"#,
                "updated=0",
                r#"refresh() { [ "$updated" = 1 ] && return 0; say 'Refreshing the package lists (apt-get update)'; apt_get update && updated=1; }"#,
                r#"add() { apt_get install --no-install-recommends "$@"; }"#,
                // Stale lists name package versions the mirror no longer has: refresh once and retry.
                r#"install_set() { add "$@" || { refresh && add "$@"; }; }"#,
                // Finish an install an earlier, interrupted run left half-configured.
                "dpkg --configure -a >/dev/null 2>&1 || true",
                // A fresh image often ships without package lists.
                "ls /var/lib/apt/lists/*_Packages >/dev/null 2>&1 || refresh || true",
            ],
        ),
        BoxPackageManager::Dnf => {
            push(&mut lines, &[r#"add() { dnf install -y --setopt=install_weak_deps=False "$@"; }"#, r#"install_set() { add "$@"; }"#])
        }
        BoxPackageManager::Yum => push(&mut lines, &[r#"add() { yum install -y "$@"; }"#, r#"install_set() { add "$@"; }"#]),
    }
    lines
}

/// Runs `sh "$@"` as root through `sudo -n`, for a box user who is not root. A signal sent as that user does not reach what root's shell started (sudo
/// passes it to the shell alone), so on SIGTERM/SIGHUP root signals the whole process group, whose leader this script is.
pub fn sudo_runner_script() -> String {
    [
        r#"trap 'trap "" TERM HUP; sudo -n /bin/sh -c "kill -TERM -$$"; wait; exit 143' TERM HUP"#,
        r#"sudo -n /bin/sh "$@" &"#,
        r#"wait "$!""#,
    ]
    .join("\n")
}

fn first_names(choices: &[PackageChoice]) -> impl Iterator<Item = &'static str> {
    choices.iter().filter_map(|choice| choice.first().copied())
}

fn words(choices: &[PackageChoice]) -> String {
    first_names(choices).map(sh_quote).collect::<Vec<_>>().join(" ")
}

fn label(choices: &[PackageChoice]) -> String {
    first_names(choices).collect::<Vec<_>>().join(" ")
}

/// Install one package under the first of its names the distro has, or say that it was skipped.
fn add_one(choice: &PackageChoice) -> String {
    let attempts = choice.iter().map(|name| format!("add {}", sh_quote(name))).collect::<Vec<_>>().join(" || ");
    format!("  {attempts} || {}", sh_say(&format!("Skipped {}: it cannot be installed here.", choice.join(" / "))))
}
/// Install the desktop packages: the required set in one transaction (failure exits 3), then the optional set (sound, OpenGL, a compositor, a terminal,
/// fonts), in one go, else one package at a time, trying each alternative name, so a package the distro lacks costs only that feature. Finally create
/// `/etc/machine-id` where it is missing (containers): D-Bus and PulseAudio refuse to start without.
pub fn desktop_install_script(manager: BoxPackageManager, required: &[PackageChoice], optional: &[PackageChoice]) -> String {
    let mut lines = prelude(manager);
    if !required.is_empty() {
        lines.push(sh_say(&format!("Installing the desktop packages: {}", label(required))));
        lines.push(format!("install_set {} || {{ say 'Could not install the desktop packages.'; exit {EXIT_REQUIRED_FAILED}; }}", words(required)));
    }
    if !optional.is_empty() {
        lines.push(sh_say(&format!("Installing sound, OpenGL, compositor, terminal, font and video streaming packages: {}", label(optional))));
        lines.push(format!("if ! install_set {}; then", words(optional)));
        push(&mut lines, &["  say 'Installing them one at a time'"]);
        lines.extend(optional.iter().map(add_one));
        push(&mut lines, &["fi"]);
    }
    push(
        &mut lines,
        &[
            "if ! grep -q '[^[:space:]]' /etc/machine-id 2>/dev/null; then",
            "  say 'Creating /etc/machine-id (D-Bus and PulseAudio need one)'",
            "  if command -v dbus-uuidgen >/dev/null 2>&1; then dbus-uuidgen --ensure=/etc/machine-id; else systemd-machine-id-setup; fi || say 'Could not create /etc/machine-id.'",
            "fi",
            "say 'Desktop packages are installed.'",
        ],
    );
    lines.join("\n")
}

/// Install fonts the in-box browser lacks (CJK, color emoji): together, else one at a time trying each alternative name. A font that cannot be
/// installed is reported and skipped; the script exits 0 either way, except when the package manager cannot run at all.
pub fn browser_fonts_script(manager: BoxPackageManager, fonts: &[PackageChoice]) -> String {
    let mut lines = prelude(manager);
    lines.push(sh_say(&format!("Installing fonts: {}", label(fonts))));
    lines.push(format!("if ! install_set {}; then", words(fonts)));
    lines.extend(fonts.iter().map(add_one));
    push(&mut lines, &["fi", "say 'Fonts are installed.'"]);
    lines.join("\n")
}

/// Install `google-chrome-stable` from Google's signed repository (amd64 and arm64). apt: the signing key is fetched over HTTPS, its primary
/// fingerprint checked against the pinned one when gpg is available, and apt verifies the repository's signature with it (`signed-by`). Chrome's
/// postinst then takes the repository over (its own `.sources` file and keyring) and drops our list, so a later run finds that and reuses it. dnf/yum:
/// the repository file names the same key, and rpm checks every package's signature with it.
pub fn browser_install_script(manager: BoxPackageManager) -> String {
    let mut lines = prelude(manager);
    push(
        &mut lines,
        &[
            "fetch() {",
            r#"  if command -v curl >/dev/null 2>&1; then curl -fsSL --proto '=https' --tlsv1.2 -o "$2" "$1""#,
            r#"  elif command -v wget >/dev/null 2>&1; then wget -q --https-only -O "$2" "$1""#,
            "  else return 127; fi",
            "}",
        ],
    );
    if manager == BoxPackageManager::Apt {
        lines.extend([
            "arch=$(dpkg --print-architecture)".to_string(),
            format!(r#"case $arch in amd64 | arm64) ;; *) say "Google Chrome has no Linux build for $arch."; exit {EXIT_UNSUPPORTED} ;; esac"#),
            "if { ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; } || [ ! -s /etc/ssl/certs/ca-certificates.crt ]; then".into(),
            "  say 'Installing curl and the CA certificates'".into(),
            format!("  install_set ca-certificates curl || exit {EXIT_REQUIRED_FAILED}"),
            "fi".into(),
            // Chrome's postinst owns the repository from then on: it rewrites our list as google-chrome.sources signed by its own keyring. Reuse
            // that when it is there.
            format!("if [ -f {} ] && [ -s {} ]; then", sh_quote(CHROME_OWN_SOURCE), sh_quote(CHROME_OWN_KEYRING)),
            r#"  say "Google's Chrome repository is already configured""#.into(),
            format!("  updated=0; refresh || exit {EXIT_REQUIRED_FAILED}"),
            "else".into(),
            r#"  say "Adding Google's signed Chrome repository""#.into(),
            "  install -d -m 0755 /etc/apt/keyrings".into(),
            format!("  key={}", sh_quote(&format!("{APT_KEYRING}.tmp"))),
            format!(
                r#"  fetch {} "$key" || {{ say "Could not download Google's signing key."; exit {EXIT_REQUIRED_FAILED}; }}"#,
                sh_quote(GOOGLE_SIGNING_KEY_URL)
            ),
            format!(
                r#"  grep -q 'BEGIN PGP PUBLIC KEY BLOCK' "$key" || {{ say "Google's signing key download is not a key."; rm -f "$key"; exit {EXIT_REQUIRED_FAILED}; }}"#
            ),
            "  if command -v gpg >/dev/null 2>&1; then".into(),
            "    home=$(mktemp -d)".into(),
            r#"    fpr=$(GNUPGHOME=$home gpg --batch --show-keys --with-colons "$key" 2>/dev/null | awk -F: '$1 == "fpr" { print $10; exit }')"#.into(),
            r#"    rm -rf "$home""#.into(),
            format!(
                r#"    if [ "$fpr" != {} ]; then say "Google's signing key has an unexpected fingerprint ($fpr)."; rm -f "$key"; exit {EXIT_REQUIRED_FAILED}; fi"#,
                sh_quote(GOOGLE_SIGNING_KEY_FINGERPRINT)
            ),
            r#"    say "Google's signing key fingerprint checks out.""#.into(),
            "  fi".into(),
            format!(r#"  chmod 0644 "$key" && mv -f "$key" {}"#, sh_quote(APT_KEYRING)),
            format!(
                r#"  printf 'deb [arch=%s signed-by=%s] %s stable main\n' "$arch" {} {} > {}"#,
                sh_quote(APT_KEYRING),
                sh_quote(GOOGLE_CHROME_DEB_REPO),
                sh_quote(APT_SOURCE)
            ),
            format!("  updated=0; refresh || exit {EXIT_REQUIRED_FAILED}"),
            "fi".into(),
        ]);
    } else {
        lines.extend([
            format!(
                r#"case $(uname -m) in x86_64 | aarch64) ;; *) say "Google Chrome has no Linux build for $(uname -m)."; exit {EXIT_UNSUPPORTED} ;; esac"#
            ),
            r#"say "Adding Google's signed Chrome repository""#.into(),
            format!("cat > {} <<'ORQ_REPO'", sh_quote(RPM_REPO_FILE)),
            "[google-chrome]".into(),
            "name=google-chrome".into(),
            format!("baseurl={GOOGLE_CHROME_RPM_REPO}"),
            "enabled=1".into(),
            "gpgcheck=1".into(),
            format!("gpgkey={GOOGLE_SIGNING_KEY_URL}"),
            "ORQ_REPO".into(),
        ]);
    }
    lines.extend([
        "say 'Installing google-chrome-stable'".to_string(),
        format!("install_set google-chrome-stable || {{ say 'Could not install google-chrome-stable.'; exit {EXIT_REQUIRED_FAILED}; }}"),
    ]);
    if manager == BoxPackageManager::Apt {
        // The postinst migrated our list to its own source and keyring: our key is unused now.
        lines.push(format!("[ -f {} ] || rm -f {}", sh_quote(APT_SOURCE), sh_quote(APT_KEYRING)));
    }
    push(&mut lines, &["say 'Google Chrome is installed.'"]);
    lines.join("\n")
}

/// Start Chrome headless (as the box user, never through sudo) and dump a data: page, with the sandbox (`sandbox=ok|fail`; skipped when `try_sandbox`
/// is false or the user is root, which Chrome refuses to sandbox) and, when that fails or was skipped, without it (`nosandbox=ok|fail`). A failed
/// attempt prints its log's last lines as `<label>-log: …`. Arguments: `$1` = Chrome's path, `$2` = `1` to try the sandbox.
pub fn chrome_start_script() -> String {
    [
        "chrome=$1",
        "try_sandbox=$2",
        "tmp=$(mktemp -d) || exit 1",
        r#"trap 'rm -rf "$tmp"' EXIT"#,
        "limit=; if command -v timeout >/dev/null 2>&1; then limit='timeout -k 5 90'; fi",
        "try() {",
        "  label=$1; shift",
        r#"  out=$($limit "$chrome" "$@" --headless=new --no-first-run --no-default-browser-check --disable-gpu --disable-dev-shm-usage \"#,
        r#"    --user-data-dir="$tmp/$label" --dump-dom 'data:text/html,<p>orq-gui-ok</p>' 2>"$tmp/$label.log" </dev/null)"#,
        r#"  case $out in *orq-gui-ok*) printf '%s=ok\n' "$label"; return 0 ;; esac"#,
        r#"  printf '%s=fail\n' "$label""#,
        r#"  tail -n 8 "$tmp/$label.log" | sed "s/^/$label-log: /""#,
        "  return 1",
        "}",
        r#"if [ "$try_sandbox" = 1 ] && [ "$(id -u)" != 0 ]; then try sandbox && exit 0; fi"#,
        "try nosandbox --no-sandbox",
    ]
    .join("\n")
}

/// What [`chrome_start_script`] printed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChromeStartResult {
    /// Started with the sandbox; `None` when that was not tried.
    pub sandbox: Option<bool>,
    /// Started with --no-sandbox; `None` when that was not needed.
    pub no_sandbox: Option<bool>,
    /// The failed attempts' log lines.
    pub log: Vec<String>,
}

/// Reads [`chrome_start_script`]'s stdout.
pub fn parse_chrome_start(stdout: &str) -> ChromeStartResult {
    let mut result = ChromeStartResult::default();
    for line in rt::re!(r"\r?\n").split(stdout) {
        match line {
            "sandbox=ok" | "sandbox=fail" => result.sandbox = Some(line.ends_with("ok")),
            "nosandbox=ok" | "nosandbox=fail" => result.no_sandbox = Some(line.ends_with("ok")),
            _ if rt::re!(r"^(no)?sandbox-log: ").test(line) => result.log.push(line.to_string()),
            _ => {}
        }
    }
    result
}

/// `say '<text>'`, quoted for the shell.
fn sh_say(text: &str) -> String {
    format!("say {}", sh_quote(text))
}

#[cfg(test)]
#[path = "scripts_test.rs"]
mod scripts_test;
