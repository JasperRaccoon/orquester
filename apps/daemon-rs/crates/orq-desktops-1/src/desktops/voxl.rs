//! Port of apps/daemon/src/desktops/voxl.ts
//!
//! voxl as a desktop's optional H.264 video backend: the pure builders for its command line, its environment file and
//! its log, the relay's filter for what a viewer sends it, and how the daemon finds the binary and talks to it (port, /healthz). The process
//! lifecycle is `voxl_streams.rs`.
//!
//! voxl listens on 127.0.0.1 only, with its login on and a random per-desktop password that reaches it through `VOXL_PASSWORD` in a 0600 env
//! file in the desktop dir: never an argv, a log line or an API response. File transfer and audio are off (Orquester's own audio path stays
//! the only one).
use super::host_status::resolve_tool;
use orq_api_5::api_pkg::DesktopVoxlStatus;
use orq_config_3::config_pkg::{DESKTOP_MAX_HEIGHT, DESKTOP_MAX_WIDTH, DESKTOP_MIN_HEIGHT, DESKTOP_MIN_WIDTH, voxl_binary_path};
use rt::env::Env;
use rt::fs::{constants, sync};
use rt::path;
use rt::process::{ExecException, ExecFileOptions, exec_file};
use rt::stream::Duplex;
use rt::time::set_timeout;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;

/// Reads a machine's voxl status (`() => Promise<DesktopVoxlStatus>`).
pub type ReadVoxlStatus = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<DesktopVoxlStatus>>>;

/// The shipped runner, run with `/bin/sh` as the desktop session's `voxl` window.
pub static VOXL_SCRIPT: LazyLock<String> = LazyLock::new(|| rt::assets::path("desktops/assets/voxl-run.sh"));
/// The service session's window running voxl-run.sh.
pub const VOXL_WINDOW: &str = "voxl";

/// voxl's files in a desktop dir: its environment (the password: 0600), its output and its exit status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoxlFiles {
    pub env: String,
    pub log: String,
    pub exit: String,
}

/// voxl's files in the desktop dir `dir`.
pub fn voxl_files(dir: &str) -> VoxlFiles {
    VoxlFiles { env: path::join(&[dir, "voxl.env"]), log: path::join(&[dir, "voxl.log"]), exit: path::join(&[dir, "voxl.exit"]) }
}

/// voxl's arguments (none of them secret). Every default that matters is spelled out: the listen address (voxl's is 0.0.0.0), file transfer
/// (on by default, under $HOME) and audio.
pub fn voxl_args(port: u16) -> Vec<String> {
    [
        "--addr=127.0.0.1",
        &format!("--port={port}"),
        "--enable-basic-auth=true",
        "--file-transfers=none",
        "--audio-enabled=false",
        "--microphone-enabled=false",
        "--enable-clipboard=true",
        "--enable-resize=true",
    ]
    .map(str::to_owned)
    .to_vec()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoxlEnvOptions {
    pub display: i64,
    pub xauthority: String,
    /// The desktop's XDG_RUNTIME_DIR: voxl keeps its scratch-keymap note there.
    pub run_dir: String,
    pub password: String,
    pub port: u16,
}

/// POSIX single-quoting: `'` becomes `'\''`.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `voxl.env`, which voxl-run.sh sources with `set -a`. `ORQ_VOXL_PORT` is the daemon's own note of the port (read back after a daemon
/// restart, with the password). `RUST_LOG=info`: the listen line the daemon waits for is an info line, whatever RUST_LOG the tmux server has.
pub fn voxl_env_file_content(options: &VoxlEnvOptions) -> String {
    [
        ("DISPLAY", format!(":{}", options.display).as_str()),
        ("XAUTHORITY", &options.xauthority),
        ("XDG_RUNTIME_DIR", &options.run_dir),
        ("VOXL_PASSWORD", &options.password),
        ("RUST_LOG", "info"),
        ("ORQ_VOXL_PORT", &options.port.to_string()),
    ]
    .iter()
    .map(|(key, value)| format!("{key}={}\n", shell_quote(value)))
    .collect()
}

/// Where a voxl started before a daemon restart listens, and its password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoxlEnvFile {
    pub port: u16,
    pub password: String,
}

/// The port and password in a `voxl.env` this daemon wrote, or `None` when it is not one.
pub fn parse_voxl_env_file(text: Option<&str>) -> Option<VoxlEnvFile> {
    let (mut port, mut password) = (f64::NAN, String::new());
    for line in text?.split('\n') {
        let Some(m) = rt::re!(r"^([A-Z_]+)='([^']*)'$").exec(line) else { continue };
        match m.str(1) {
            "ORQ_VOXL_PORT" => port = rt::num::number(m.str(2)),
            "VOXL_PASSWORD" => password = m.str(2).to_owned(),
            _ => {}
        }
    }
    if !rt::num::is_integer(port) || !(1.0..=65535.0).contains(&port) || password.is_empty() {
        return None;
    }
    Some(VoxlEnvFile { port: port as u16, password })
}

/// A fresh per-start password (hex: never needs quoting).
pub fn new_voxl_password() -> String {
    rt::crypto::random_hex(24)
}

/// voxl's log says it listens on `port` (`… INFO voxl] listening on http://127.0.0.1:<port>`).
pub fn voxl_listening(log: &str, port: u16) -> bool {
    let listening = format!("listening on http://127.0.0.1:{port}");
    log.split('\n').any(|line| rt::str16::trim_end(line).ends_with(&listening))
}

/// voxl could not bind its port (it panics on `bind`: exit 134).
pub fn voxl_bind_failed(log: &str) -> bool {
    log.contains("AddrInUse") || log.contains("Address already in use")
}

const MAX_REASON: i64 = 300;

/// The line of voxl's log that best says why it stopped (the last error-looking one, else the last one), or "".
pub fn voxl_failure_line(log: &str) -> String {
    // Noise voxl prints with Xvnc (it captures with GetImage instead of Xvfb's framebuffer): never a reason.
    let harmless = rt::re!("framebuffer not found|falling back to GetImage", "i");
    let lines: Vec<&str> = log.split('\n').map(rt::str16::trim).filter(|line| !line.is_empty() && !harmless.test(line)).collect();
    let error = lines.iter().rev().find(|line| rt::re!("error|panicked|failed|refused|cannot|can't", "i").test(line));
    rt::str16::slice(error.or(lines.last()).copied().unwrap_or_default(), 0, MAX_REASON).into_owned()
}

/// A viewer's text frame, as the relay passes it on to voxl: `sz,w,h` (the viewer's window size, which voxl applies to the display) is
/// clamped to the desktop size limits (voxl itself accepts up to 32768×32768) and dropped (`None`) when it is not two integers. Everything
/// else is unchanged.
pub fn filter_voxl_client_text(text: &str) -> Option<String> {
    if !text.starts_with("sz,") && text != "sz" {
        return Some(text.to_owned());
    }
    let m = rt::re!(r"^sz,(\d{1,6}),(\d{1,6})$").exec(text)?;
    let clamp = |digits: &str, min: i64, max: i64| digits.parse::<i64>().unwrap_or(min).clamp(min, max);
    let width = clamp(m.str(1), DESKTOP_MIN_WIDTH, DESKTOP_MAX_WIDTH);
    Some(format!("sz,{width},{}", clamp(m.str(2), DESKTOP_MIN_HEIGHT, DESKTOP_MAX_HEIGHT)))
}

/// A free 127.0.0.1 port, as the OS hands one out (bound, read, closed; the caller passes it on).
pub async fn allocate_loopback_port() -> Result<u16> {
    let server = rt::net::create_server(rt::net::ServerOptions::default(), |_| {});
    server.listen((0, "127.0.0.1")).await?;
    let port = server.port();
    // Only a server that is not listening fails to close.
    _ = server.close().await;
    if port > 0 { Ok(port) } else { Err(Error::new("no port was allocated")) }
}

/// A port for voxl in a VM, where the daemon cannot bind one first: random, below Linux's ephemeral range (32768+) so no outgoing connection
/// holds it. A taken one fails voxl's bind, and the start retries with another.
pub fn random_voxl_port() -> u16 {
    rt::crypto::random_int(20_000, 32_768) as u16
}

/// One `GET /healthz` over `stream` (voxl answers it without the login): true on a 200. The stream is ended either way.
pub fn voxl_healthz(stream: Duplex, port: u16, timeout_ms: i64) -> Promise<bool> {
    let done = Deferred::new();
    let answer = done.promise();
    let settle = {
        let stream = stream.clone();
        move |ok: bool| {
            if done.resolve(ok) {
                stream.destroy();
            }
        }
    };
    let expire = settle.clone();
    let timer = set_timeout(timeout_ms, move || expire(false)).unref();
    let finish = Rc::new(move |ok: bool| {
        timer.clear();
        settle(ok);
    });
    let head = RefCell::new(Vec::new());
    let heard = finish.clone();
    stream.on_data(move |chunk| {
        head.borrow_mut().extend_from_slice(chunk);
        let verdict = {
            let head = head.borrow();
            match head.windows(2).position(|pair| pair == b"\r\n") {
                Some(end) => {
                    let line: String = head[..=end].iter().copied().map(char::from).collect();
                    Some(rt::re!(r"^HTTP/1\.[01] 200 ").test(&line))
                }
                None => (head.len() > 4096).then_some(false),
            }
        };
        if let Some(ok) = verdict {
            heard(ok);
        }
    });
    let failed = finish.clone();
    stream.once_error(move |_| failed(false));
    stream.once_close(move || finish(false));
    stream.write(format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"));
    answer
}

// The binary

/// Where `/usr/local/bin` is not on the sessions' PATH, deploy's symlink is still found.
const DEPLOY_LINK: &str = "/usr/local/bin/voxl";

/// Whether `path` is a file this process may execute.
pub fn executable(path: &str) -> bool {
    sync::access(path, constants::X_OK).is_ok() && sync::stat(path).is_ok_and(|stat| stat.is_file())
}

/// [`resolve_voxl_binary`]'s options.
#[derive(Clone, Debug, Default)]
pub struct ResolveVoxlBinaryOptions {
    pub base_dir: String,
    /// Default: the daemon's environment.
    pub env: Option<Env>,
    /// Default: the sessions' PATH.
    pub path: Option<String>,
}

/// [`resolve_voxl_binary`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedVoxlBinary {
    pub path: Option<String>,
    /// Why there is none.
    pub reason: Option<String>,
}

/// The voxl binary to use, in order: `ORQUESTER_VOXL_BIN` (when set it is the only candidate), `<appdir>/bin/voxl`, the sessions' PATH, then
/// `/usr/local/bin/voxl` (install-voxl.sh's link).
pub fn resolve_voxl_binary(options: &ResolveVoxlBinaryOptions) -> ResolvedVoxlBinary {
    let found = |path: String| ResolvedVoxlBinary { path: Some(path), reason: None };
    let none = |reason: String| ResolvedVoxlBinary { path: None, reason: Some(reason) };
    let explicit = match &options.env {
        Some(env) => env.get("ORQUESTER_VOXL_BIN").cloned(),
        None => rt::env::get("ORQUESTER_VOXL_BIN"),
    };
    if let Some(explicit) = explicit.as_deref().map(rt::str16::trim).filter(|explicit| !explicit.is_empty()) {
        return if executable(explicit) {
            found(explicit.to_owned())
        } else {
            none(format!("ORQUESTER_VOXL_BIN ({explicit}) is not an executable file."))
        };
    }
    let in_appdir = voxl_binary_path(&options.base_dir);
    if executable(&in_appdir) {
        return found(in_appdir);
    }
    if let Some(on_path) = resolve_tool("voxl", options.path.as_deref()) {
        return found(on_path);
    }
    if executable(DEPLOY_LINK) {
        return found(DEPLOY_LINK.to_owned());
    }
    none("voxl is not installed on the server (deploy/install-voxl.sh installs it).".to_owned())
}

/// `voxl 0.3.4` → `0.3.4`; `None` for anything else.
pub fn parse_voxl_version(stdout: &str) -> Option<String> {
    rt::re!(r"^voxl (\S+)\s*$", "m").exec(stdout).map(|m| m.str(1).to_owned())
}

const VERSION_TIMEOUT_MS: i64 = 10_000;

/// A voxl binary's version, or why it did not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoxlVersion {
    /// `{ version }`.
    Version(String),
    /// `{ reason }`.
    Reason(String),
}

/// `<bin> --version`, bounded (`timeout_ms`: default 10 s): its version, or why it did not run (a missing library, another arch).
pub async fn voxl_version_of(bin: &str, timeout_ms: Option<i64>) -> VoxlVersion {
    let options = ExecFileOptions {
        timeout: timeout_ms.unwrap_or(VERSION_TIMEOUT_MS),
        max_buffer: Some(64 * 1024),
        env: Some(Env::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned()), ("LC_ALL".to_owned(), "C".to_owned())])),
        ..Default::default()
    };
    let (stderr, message) = match exec_file(bin, &["--version"], options).await {
        Ok(output) => match parse_voxl_version(&output.stdout) {
            Some(version) => return VoxlVersion::Version(version),
            None => (output.stderr, "no version printed".to_owned()),
        },
        Err(error) => (error.downcast_ref::<ExecException>().map(|error| error.stderr.clone()).unwrap_or_default(), error.message().to_owned()),
    };
    let last = rt::str16::trim(&stderr).split('\n').next_back().filter(|line| !line.is_empty()).unwrap_or(&message);
    VoxlVersion::Reason(format!("{bin} --version failed: {}", rt::str16::slice(last, 0, MAX_REASON)))
}

/// [`VoxlProbe::new`]'s options.
#[derive(Clone, Default)]
pub struct VoxlProbeOptions {
    pub base_dir: String,
    pub env: Option<Rc<dyn Fn() -> Env>>,
    pub path: Option<Rc<dyn Fn() -> String>>,
    /// Default: [`voxl_version_of`].
    pub version: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<VoxlVersion>>>>,
}

/// This host's voxl: resolved on every call (installing it lights it up without a restart), `--version` run once per path and
/// modification time. Optional: it never makes desktops unavailable.
pub struct VoxlProbe {
    options: VoxlProbeOptions,
    /// By path and modification time.
    cached: RefCell<Option<(String, Promise<Result<VoxlVersion>>)>>,
}
impl VoxlProbe {
    /// A probe that has checked nothing yet.
    pub fn new(options: VoxlProbeOptions) -> Rc<Self> {
        Rc::new(Self { options, cached: RefCell::default() })
    }

    /// The binary as it is now. Fails only when an injected `version` does.
    pub async fn status(&self) -> Result<DesktopVoxlStatus> {
        let options = &self.options;
        let found = resolve_voxl_binary(&ResolveVoxlBinaryOptions {
            base_dir: options.base_dir.clone(),
            env: options.env.as_ref().map(|env| env()),
            path: options.path.as_ref().map(|path| path()),
        });
        let Some(path) = found.path else {
            return Ok(DesktopVoxlStatus { available: false, version: None, path: None, reason: found.reason });
        };
        // 0 when it raced with a removal: the version run says so.
        let mtime = sync::stat(&path).map_or(0.0, |stat| stat.mtime_ms());
        let key = format!("{path}\0{}", rt::num::to_string(mtime));
        let cached = self.cached.borrow().as_ref().filter(|(known, _)| *known == key).map(|(_, result)| result.clone());
        let result = cached.unwrap_or_else(|| {
            let (version, bin) = (options.version.clone(), path.clone());
            let result = rt::spawn(async move {
                match version {
                    Some(version) => version(bin).await,
                    None => Ok(voxl_version_of(&bin, None).await),
                }
            });
            *self.cached.borrow_mut() = Some((key, result.clone()));
            result
        });
        Ok(match result.await? {
            VoxlVersion::Version(version) => DesktopVoxlStatus { available: true, version: Some(version), path: Some(path), reason: None },
            VoxlVersion::Reason(reason) => DesktopVoxlStatus { available: false, version: None, path: Some(path), reason: Some(reason) },
        })
    }
}

#[cfg(test)]
#[path = "voxl_test.rs"]
mod voxl_test;
