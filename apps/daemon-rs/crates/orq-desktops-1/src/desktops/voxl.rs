//! Port of apps/daemon/src/desktops/voxl.ts
//!
//! voxl as a desktop's optional H.264 video backend (spec 2026-11-10 §5): the pure builders for its command line, its environment file and
//! its log, the relay's filter for what a viewer sends it, and how the daemon finds the binary and talks to it (port, /healthz). The process
//! lifecycle is `voxl_streams.rs`.
//!
//! voxl listens on 127.0.0.1 only, with its login on and a random per-desktop password that reaches it through `VOXL_PASSWORD` in a 0600 env
//! file in the desktop dir: never an argv, a log line or an API response. File transfer and audio are off (Orquester's own audio path stays
//! the only one).
use orq_api_5::api_pkg::DesktopVoxlStatus;
use rt::env::Env;
use rt::path;
use rt::stream::Duplex;
use rt::{LocalBoxFuture, Promise, Result};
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
    todo!()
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

/// `voxl.env`, which voxl-run.sh sources with `set -a`. `ORQ_VOXL_PORT` is the daemon's own note of the port (read back after a daemon
/// restart, with the password). `RUST_LOG=info`: the listen line the daemon waits for is an info line, whatever RUST_LOG the tmux server has.
pub fn voxl_env_file_content(options: &VoxlEnvOptions) -> String {
    todo!()
}

/// Where a voxl started before a daemon restart listens, and its password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoxlEnvFile {
    pub port: u16,
    pub password: String,
}

/// The port and password in a `voxl.env` this daemon wrote, or `None` when it is not one.
pub fn parse_voxl_env_file(text: Option<&str>) -> Option<VoxlEnvFile> {
    todo!()
}

/// A fresh per-start password (hex: never needs quoting).
pub fn new_voxl_password() -> String {
    todo!()
}

/// voxl's log says it listens on `port` (`… INFO voxl] listening on http://127.0.0.1:<port>`).
pub fn voxl_listening(log: &str, port: u16) -> bool {
    todo!()
}

/// voxl could not bind its port (it panics on `bind`: exit 134).
pub fn voxl_bind_failed(log: &str) -> bool {
    log.contains("AddrInUse") || log.contains("Address already in use")
}

const MAX_REASON: i64 = 300;

/// The line of voxl's log that best says why it stopped (the last error-looking one, else the last one), or "".
pub fn voxl_failure_line(log: &str) -> String {
    todo!()
}

/// A viewer's text frame, as the relay passes it on to voxl: `sz,w,h` (the viewer's window size, which voxl applies to the display) is
/// clamped to the desktop size limits (voxl itself accepts up to 32768×32768) and dropped (`None`) when it is not two integers. Everything
/// else is unchanged.
pub fn filter_voxl_client_text(text: &str) -> Option<String> {
    todo!()
}

/// A free 127.0.0.1 port, as the OS hands one out (bound, read, closed; the caller passes it on).
pub async fn allocate_loopback_port() -> Result<u16> {
    todo!()
}

/// A port for voxl in a VM, where the daemon cannot bind one first: random, below Linux's ephemeral range (32768+) so no outgoing connection
/// holds it. A taken one fails voxl's bind, and the start retries with another.
pub fn random_voxl_port() -> u16 {
    todo!()
}

/// One `GET /healthz` over `stream` (voxl answers it without the login): true on a 200. The stream is ended either way.
pub fn voxl_healthz(stream: Duplex, port: u16, timeout_ms: i64) -> Promise<bool> {
    todo!()
}

// The binary

/// Where `/usr/local/bin` is not on the sessions' PATH, deploy's symlink is still found.
const DEPLOY_LINK: &str = "/usr/local/bin/voxl";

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
    todo!()
}

/// `voxl 0.3.4` → `0.3.4`; `None` for anything else.
pub fn parse_voxl_version(stdout: &str) -> Option<String> {
    todo!()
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
    todo!()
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

/// This host's voxl (R4.7): resolved on every call (installing it lights it up without a restart), `--version` run once per path and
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
        todo!()
    }
}
