//! Port of apps/daemon/src/desktops/host-env.ts
//!
//! Pure builders for a desktop's on-disk layout, its host script arguments and its apps' environment (desktop spec §5.3, §5.5). No I/O here.
use orq_api_5::api_pkg::DESKTOP_ENV_KEY_PATTERN;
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
    if path::join(&[dir, "pulse", "native"]).len() <= SOCKET_PATH_LIMIT {
        return None;
    }
    Some(path::join(&[&host.tmp_dir, &format!("orqd-{}-{desktop_id}", host.uid)]))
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
    let sockets = socket_dir.unwrap_or(dir);
    DesktopLayout {
        dir: dir.to_owned(),
        socket_dir: sockets.to_owned(),
        xauthority: path::join(&[dir, "Xauthority"]),
        vnc_socket: path::join(&[sockets, "vnc.sock"]),
        pulse_dir: path::join(&[sockets, "pulse"]),
        pulse_socket: path::join(&[sockets, "pulse", "native"]),
        bus: path::join(&[sockets, "bus"]),
        run_dir: path::join(&[dir, "run"]),
        default_pa: path::join(&[dir, "default.pa"]),
        client_conf: path::join(&[dir, "client.conf"]),
        ready: path::join(&[dir, "ready"]),
        host_exit: path::join(&[dir, "host.exit"]),
        host_log: path::join(&[dir, "host.log"]),
        apps_dir: path::join(&[dir, "apps"]),
    }
}

rt::string_enum! {
    /// The files app-run.sh and the manager exchange per app ([`app_file`]).
    pub enum AppFileExt { Env = "env", Pgid = "pgid", Exit = "exit", Log = "log" }
}

/// `<dir>/apps/<appId>.<ext>`: the app's env file, pgid, exit status and log.
pub fn app_file(layout: &DesktopLayout, app_id: &str, ext: AppFileExt) -> String {
    path::join(&[layout.apps_dir.as_str(), &format!("{app_id}.{}", ext.as_str())])
}

/// A PulseAudio modarg value, double-quoted (the paths are ours, but may hold spaces).
fn pa_arg(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The desktop's PulseAudio script: one native socket, one null sink `orq` as the default. Anonymous auth on purpose: the socket's 0700
/// directory is the access control; a per-desktop cookie would add nothing against same-uid processes, which could read the cookie file just
/// as well.
pub fn default_pa_content(layout: &DesktopLayout) -> String {
    format!(
        "load-module module-native-protocol-unix socket={} auth-anonymous=1\nload-module module-null-sink sink_name=orq\nset-default-sink orq\n",
        pa_arg(&layout.pulse_socket)
    )
}

/// Apps must never autospawn a pulseaudio of their own when the desktop's is missing.
pub const CLIENT_CONF_CONTENT: &str = "autospawn = no\n";

/// `desktop-host.sh <dir> <width> <height> <audio 0|1> <socket dir>` (none of it secret). `script`: a VM desktop runs the box's copy
/// (default [`DESKTOP_HOST_SCRIPT`]).
pub fn host_script_args(layout: &DesktopLayout, size: &DesktopSize, audio: bool, script: Option<&str>) -> Vec<String> {
    vec![
        script.unwrap_or(&DESKTOP_HOST_SCRIPT).to_owned(),
        layout.dir.clone(),
        size.width.to_string(),
        size.height.to_string(),
        if audio { "1" } else { "0" }.to_owned(),
        layout.socket_dir.clone(),
    ]
}

/// Variables an app must never inherit: tmux's own, the daemon's ORQUESTER_* configuration, Wayland.
fn scrubbed(key: &str) -> bool {
    key == "TMUX" || key == "TMUX_PANE" || key.starts_with("ORQUESTER_") || key == "WAYLAND_DISPLAY"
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
    let mut env: Env = options.base.iter().filter(|(key, _)| !scrubbed(key)).map(|(key, value)| (key.clone(), value.clone())).collect();
    let layout = &options.layout;
    let mut set = |key: &str, value: String| _ = env.insert(key.to_owned(), value);
    set("DISPLAY", format!(":{}", options.display));
    set("XAUTHORITY", layout.xauthority.clone());
    set("XDG_SESSION_TYPE", "x11".to_owned());
    set("PULSE_SERVER", format!("unix:{}", layout.pulse_socket));
    set("PULSE_CLIENTCONFIG", layout.client_conf.clone());
    set("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", layout.bus));
    set("XDG_RUNTIME_DIR", layout.run_dir.clone());
    if options.render_node {
        env.shift_remove("LIBGL_ALWAYS_SOFTWARE");
    } else {
        env.insert("LIBGL_ALWAYS_SOFTWARE".to_owned(), "1".to_owned());
    }
    env.insert("LP_NUM_THREADS".to_owned(), options.render_threads.to_string());
    env.extend(options.user.clone());
    env
}

/// POSIX single-quoting: `'` becomes `'\''`. Safe for any value without NUL.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The `<appId>.env` file app-run.sh sources with `set -a`: one `KEY='value'` line per variable (keys that are not valid shell names are
/// skipped: they could not be assigned anyway), then ORQ_APP_CWD and ORQ_APP_COMMAND. Written 0600 and deleted by the script once read.
pub fn app_env_file_content(env: &Env, cwd: &str, command: &str) -> String {
    let mut lines = Vec::new();
    for (key, value) in env {
        if is_reserved_app_env_key(key) || SHELL_READONLY_VARS.contains(&key.as_str()) {
            continue;
        }
        if !DESKTOP_ENV_KEY_PATTERN.test(key) || value.contains('\0') {
            continue;
        }
        lines.push(format!("{key}={}", shell_quote(value)));
    }
    lines.push(format!("ORQ_APP_CWD={}", shell_quote(cwd)));
    lines.push(format!("ORQ_APP_COMMAND={}", shell_quote(command)));
    format!("{}\n", lines.join("\n"))
}

/// Names app-run.sh uses for itself: a launch env must not set them.
pub fn is_reserved_app_env_key(key: &str) -> bool {
    key.starts_with("__orq_") || key.starts_with("ORQ_APP_")
}

/// Read-only in bash (when /bin/sh is bash, assigning one aborts the `.`): never written.
const SHELL_READONLY_VARS: [&str; 6] = ["BASHOPTS", "BASH_VERSINFO", "EUID", "PPID", "SHELLOPTS", "UID"];

#[cfg(test)]
#[path = "host_env_test.rs"]
mod host_env_test;
