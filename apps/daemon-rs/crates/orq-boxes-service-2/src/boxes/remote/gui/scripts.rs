//! Port of apps/daemon/src/boxes/remote/gui/scripts.ts
//!
//! The POSIX shell scripts that install the desktop stack and Google Chrome in a Linux box, and the one that checks whether Chrome's sandbox starts
//! there. The install scripts expect to run as root (the installer wraps them in `sudo -n` for a sudoer); every line they print is a progress line for
//! the tab, so they `say` what they are about to do. Exit codes: 0 done, 3 a required step failed, 4 the box cannot have it (architecture). Pure: the
//! installer runs them.
use super::probe::{BoxPackageManager, PackageChoice};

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

/// Install the desktop packages: the required set in one transaction (failure exits 3), then the optional set (sound, OpenGL, a compositor, a terminal,
/// fonts), in one go, else one package at a time, trying each alternative name, so a package the distro lacks costs only that feature. Finally create
/// `/etc/machine-id` where it is missing (containers): D-Bus and PulseAudio refuse to start without.
pub fn desktop_install_script(manager: BoxPackageManager, required: &[PackageChoice], optional: &[PackageChoice]) -> String {
    todo!()
}

/// Install fonts the in-box browser lacks (CJK, color emoji): together, else one at a time trying each alternative name. A font that cannot be
/// installed is reported and skipped; the script exits 0 either way, except when the package manager cannot run at all.
pub fn browser_fonts_script(manager: BoxPackageManager, fonts: &[PackageChoice]) -> String {
    todo!()
}

/// Install `google-chrome-stable` from Google's signed repository (amd64 and arm64). apt: the signing key is fetched over HTTPS, its primary
/// fingerprint checked against the pinned one when gpg is available, and apt verifies the repository's signature with it (`signed-by`). Chrome's
/// postinst then takes the repository over (its own `.sources` file and keyring) and drops our list, so a later run finds that and reuses it. dnf/yum:
/// the repository file names the same key, and rpm checks every package's signature with it.
pub fn browser_install_script(manager: BoxPackageManager) -> String {
    todo!()
}

/// Start Chrome headless (as the box user, never through sudo) and dump a data: page, with the sandbox (`sandbox=ok|fail`; skipped when `try_sandbox`
/// is false or the user is root, which Chrome refuses to sandbox) and, when that fails or was skipped, without it (`nosandbox=ok|fail`). A failed
/// attempt prints its log's last lines as `<label>-log: …`. Arguments: `$1` = Chrome's path, `$2` = `1` to try the sandbox.
pub fn chrome_start_script() -> String {
    todo!()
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
    todo!()
}
