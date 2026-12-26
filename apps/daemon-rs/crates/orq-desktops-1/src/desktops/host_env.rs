//! Port of apps/daemon/src/desktops/host-env.ts
//!
//! Pure builders for a desktop's on-disk layout, its host script arguments and its apps' environment (desktop spec §5.3, §5.5). No I/O here.
use orq_config_3::config_pkg::DesktopSize;
use rt::env::Env;
use rt::path;
use std::sync::LazyLock;

/// The shipped POSIX scripts, run with `/bin/sh <script>` (no exec bit needed).
pub static DESKTOP_HOST_SCRIPT: LazyLock<String> = LazyLock::new(|| rt::assets::path("desktops/assets/desktop-host.sh"));
pub static DESKTOP_APP_SCRIPT: LazyLock<String> = LazyLock::new(|| rt::assets::path("desktops/assets/app-run.sh"));

/// Every desktop's tmux service session is `orqsvc-desktop-<id>` (outside the reaped `orq-` names).
pub const DESKTOP_SESSION_PREFIX: &str = "orqsvc-desktop-";
/// The service session's window running desktop-host.sh.
pub const DESKTOP_HOST_WINDOW: &str = "host";

/// `orqsvc-desktop-<id>`.
pub fn desktop_session_name(desktop_id: &str) -> String {
    format!("{DESKTOP_SESSION_PREFIX}{desktop_id}")
}

/// `app-<appId>`: the window running an app's app-run.sh.
pub fn app_window_name(app_id: &str) -> String {
    format!("app-{app_id}")
}

/// `sun_path` holds 108 bytes; stay well under it. The longest socket is `<socket dir>/pulse/native`, so that is the path measured.
pub const SOCKET_PATH_LIMIT: usize = 100;

/// The machine whose tmp dir holds a fallback socket dir ([`fallback_socket_dir`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackSocketHost {
    pub tmp_dir: String,
    pub uid: i64,
}

/// The short fallback socket dir for a desktop whose `<dir>/pulse/native` would be longer than [`SOCKET_PATH_LIMIT`] bytes, or `None` when
/// the desktop dir itself fits. The caller creates it 0700 and records it as `socket_dir`.
pub fn fallback_socket_dir(dir: &str, desktop_id: &str, host: &FallbackSocketHost) -> Option<String> {
    todo!()
}

/// Every path of one desktop (§5.3). Sockets live in `socket_dir` when the fallback is used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopLayout {
    pub dir: String,
    /// Where the Unix sockets live: `dir`, or the short tmp fallback.
    pub socket_dir: String,
    pub xauthority: String,
    pub vnc_socket: String,
    pub pulse_dir: String,
    pub pulse_socket: String,
    pub bus: String,
    /// The desktop's XDG_RUNTIME_DIR (0700).
    pub run_dir: String,
    pub default_pa: String,
    pub client_conf: String,
    pub ready: String,
    pub host_exit: String,
    pub host_log: String,
    pub apps_dir: String,
}

/// The paths of the desktop in `dir`; its sockets in `socket_dir` when it needs the fallback.
pub fn desktop_layout(dir: &str, socket_dir: Option<&str>) -> DesktopLayout {
    todo!()
}

rt::string_enum! {
    /// The files app-run.sh and the manager exchange per app ([`app_file`]).
    pub enum AppFileExt { Env = "env", Pgid = "pgid", Exit = "exit", Log = "log" }
}

/// `<dir>/apps/<appId>.<ext>`: the app's env file, pgid, exit status and log.
pub fn app_file(layout: &DesktopLayout, app_id: &str, ext: AppFileExt) -> String {
    path::join(&[layout.apps_dir.as_str(), &format!("{app_id}.{}", ext.as_str())])
}

/// The desktop's PulseAudio script: one native socket, one null sink `orq` as the default. Anonymous auth on purpose: the socket's 0700
/// directory is the access control; a per-desktop cookie would add nothing against same-uid processes, which could read the cookie file just
/// as well.
pub fn default_pa_content(layout: &DesktopLayout) -> String {
    todo!()
}

/// Apps must never autospawn a pulseaudio of their own when the desktop's is missing.
pub const CLIENT_CONF_CONTENT: &str = "autospawn = no\n";

/// `desktop-host.sh <dir> <width> <height> <audio 0|1> <socket dir>` (none of it secret). `script`: a VM desktop runs the box's copy
/// (default [`DESKTOP_HOST_SCRIPT`]).
pub fn host_script_args(layout: &DesktopLayout, size: &DesktopSize, audio: bool, script: Option<&str>) -> Vec<String> {
    todo!()
}

/// [`build_app_env`]'s options.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppEnvOptions {
    /// The session base env (`session_env_base()` plus the session PATH).
    pub base: Env,
    pub layout: DesktopLayout,
    pub display: i64,
    /// A `/dev/dri/renderD*` node exists (else software GL is forced).
    pub render_node: bool,
    pub render_threads: i64,
    /// The user's variables, applied last.
    pub user: Env,
}

/// An app's full environment (§5.5): the scrubbed session base, the desktop's display/audio/bus wiring, the GL rules, then the user's
/// variables last so an app can override anything (`LP_NUM_THREADS` included). `WAYLAND_DISPLAY` is dropped so toolkits pick X11.
pub fn build_app_env(options: &AppEnvOptions) -> Env {
    todo!()
}

/// The `<appId>.env` file app-run.sh sources with `set -a`: one `KEY='value'` line per variable (keys that are not valid shell names are
/// skipped: they could not be assigned anyway), then ORQ_APP_CWD and ORQ_APP_COMMAND. Written 0600 and deleted by the script once read.
pub fn app_env_file_content(env: &Env, cwd: &str, command: &str) -> String {
    todo!()
}

/// Names app-run.sh uses for itself: a launch env must not set them.
pub fn is_reserved_app_env_key(key: &str) -> bool {
    key.starts_with("__orq_") || key.starts_with("ORQ_APP_")
}

/// Read-only in bash (when /bin/sh is bash, assigning one aborts the `.`): never written.
const SHELL_READONLY_VARS: [&str; 6] = ["BASHOPTS", "BASH_VERSINFO", "EUID", "PPID", "SHELLOPTS", "UID"];
