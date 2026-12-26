//! Port of apps/daemon/src/boxes/remote/desktop/host.ts
//!
//! Where a VM desktop runs: the desktop manager's [`DesktopHost`] over a box link (Ephemeral AI VMs; Linux boxes only).
//!
//! - Its directory is `~/.orquester/desktops/<id>` of the box's working user (the socket fallback, when that is too long for sun_path, is in the box's
//!   `/tmp` under that user's uid: the same rule as on the host).
//! - The shipped scripts (`desktops/assets/`) are copied into `~/.orquester/desktop-assets/<content hash>/` before the first desktop starts and whenever
//!   they change; they run from there unchanged. The host's voxl binary (spec 2026-11-10 §5) goes the same way, into
//!   `desktop-assets/voxl-<content hash>/voxl`, when a `voxl` desktop first starts; it is used once `voxl --version` runs there (its libraries come with
//!   the GUI installer's packages), else that VM's desktops use RFB.
//! - tmux: a private server in the box ([`BoxDesktopTmux`]). Files: `fs.*` requests and the file channels. Watches: `fs.watch` + `fs.change` events,
//!   re-established after every reconnect (a watch belongs to one link) and reported as "anything may have changed" once in place. Signals and the
//!   `/proc` reads: small commands in the box, as its working user (the user the desktop's processes run as). Sockets: `unix` channels.
//!
//! Nothing here logs a command line, an env value or file contents.
use super::tmux::BoxDesktopTmux;
use async_trait::async_trait;
use orq_api_5::api_pkg::DesktopVoxlStatus;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxToolingProvisioner};
use orq_desktops_1::desktops::audio::{DesktopAudioEncoderProcess, DesktopAudioSpawn};
use orq_desktops_1::desktops::desktop_host::{
    ConnectUnix, DesktopAppEnvOptions, DesktopGroupOwner, DesktopHost, DesktopRmOptions, DesktopScripts, DesktopVoxlOptions, DesktopWatch,
    DesktopWatchChange, DesktopWatchError,
};
use orq_desktops_1::desktops::manager::DesktopTmux;
use orq_desktops_1::desktops::voxl::ReadVoxlStatus;
use orq_desktops_x11_1::desktops::windows::DesktopWindowTrackerOptions;
use rt::env::Env;
use rt::process::Signal;
use rt::stream::Duplex;
use rt::{Error, Promise, Result};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const APP_SCRIPT: &str = "app-run.sh";
const VOXL_SCRIPT: &str = "voxl-run.sh";
/// `desktop-assets/<this><hash>/voxl`: the voxl copies (the scripts' cleanup leaves them alone).
const VOXL_COPY_PREFIX: &str = "voxl-";
/// Written last into an assets copy: the copy is complete.
const ASSETS_COMPLETE: &str = ".complete";

/// Status files, logs' tails and the authority file are small; a read never takes more.
const MAX_TEXT_BYTES: i64 = 1024 * 1024;
const COMMAND_TIMEOUT_MS: i64 = 15_000;

/// `prepare_dirs` in the box (`sh -c <this> sh <dir>…`): each dir created 0700 (umask 077 makes the parents 0700 too, as `mkdir -p` with mode 0700 on
/// the host), then refused unless it is a real directory owned by this user.
const PREPARE_DIRS_SCRIPT: &str = r#"umask 077
for d do
  mkdir -p -- "$d" || exit 1
  if [ -L "$d" ] || [ ! -d "$d" ] || [ ! -O "$d" ]; then
    echo "$d is not a directory owned by the VM's user" >&2
    exit 1
  fi
  chmod 700 -- "$d" || exit 1
done"#;

/// The `/proc/<pid>/stat` lines of `pid` and its ancestors (`sh -c <this> sh <pid>`), up to pid 1 or 128 deep. `comm` may hold spaces and parentheses:
/// the fields after the last `) ` are split, the second is the ppid.
const PROC_CHAIN_SCRIPT: &str = r#"p=$1
n=0
while [ "$p" -gt 1 ] 2>/dev/null && [ "$n" -lt 128 ]; do
  s=$(cat "/proc/$p/stat" 2>/dev/null) || exit 0
  printf '%s\n' "$s"
  r=${s##*) }
  set -- $r
  p=$2
  n=$((n + 1))
done"#;

/// Signal a group only while its leader is the desktop's (`sh -c <this> sh <pgid> <SIG> <environ|cmdline> <marker>`): one NUL-separated entry of the
/// leader's environment or arguments must be exactly `marker`. A gone leader, or one that is someone else's, is left alone.
const SIGNAL_OWNED_GROUP_SCRIPT: &str = r#"tr "\000" "\n" <"/proc/$1/$3" 2>/dev/null | grep -qxF -- "$4" || exit 0
kill -s "$2" -- "-$1" 2>/dev/null
exit 0"#;

/// Where the `unix` channel probe points: no socket is ever there.
const UNIX_PROBE_PATH: &str = "/nonexistent/.orquester-desktop-probe.sock";

/// Output cap of the small commands (an id, a kill): the box's answer is never trusted to be small.
const SMALL_OUTPUT_BYTES: i64 = 64 * 1024;

const VOXL_NOT_ON_HOST: &str = "voxl is not installed on the server.";
const VOXL_NOT_COPIED: &str = "voxl is copied into the VM when its first desktop with voxl video starts.";

/// The live link or why there is none: "The VM is not connected right now." (`BOX_NOT_CONNECTED`).
fn link_of(connection: Option<Rc<dyn BoxConnection>>) -> Result<Rc<dyn BoxConnection>> {
    connection
        .filter(|connection| connection.connected())
        .ok_or_else(|| Error::new("The VM is not connected right now.").with_code("BOX_NOT_CONNECTED"))
}

/// What [`BoxDesktopHost`] is made of: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxDesktopHostOptions {
    pub box_id: String,
    /// The box's live connection object (`None` until it first connected since the daemon started).
    pub connection: Rc<dyn Fn() -> Option<Rc<dyn BoxConnection>>>,
    /// Only its `contribution` is used.
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    /// The private tmux server in the box (tests use their own).
    pub tmux_server: Option<String>,
    /// The host's voxl, copied into the VM for its desktops (`None`: none).
    pub host_voxl: Option<ReadVoxlStatus>,
}
impl BoxDesktopHostOptions {
    /// Every optional one left out.
    pub fn new(box_id: impl Into<String>, connection: Rc<dyn Fn() -> Option<Rc<dyn BoxConnection>>>) -> Self {
        Self { box_id: box_id.into(), connection, tooling: None, tmux_server: None, host_voxl: None }
    }
}

/// Something read once per connection object: kept while the box still has the same one.
struct PerConnection<T: Clone + 'static> {
    connection: Rc<dyn BoxConnection>,
    /// What else it depends on (the agent's version, voxl's path), "" for nothing.
    key: String,
    value: Promise<Result<T>>,
}
type ConnectionMemo<T> = RefCell<Option<PerConnection<T>>>;

/// A VM desktop's machine: see the module doc.
pub struct BoxDesktopHost {
    this: Weak<Self>,
    options: BoxDesktopHostOptions,
    tmux: Rc<BoxDesktopTmux>,
    uid_read: ConnectionMemo<i64>,
    render_node_read: ConnectionMemo<bool>,
    scripts_copied: ConnectionMemo<DesktopScripts>,
    unix_probe: ConnectionMemo<bool>,
    /// The voxl copy that ran there (`--version`), per connection: its path and status; a failure is never kept (the libraries may come later).
    voxl_ran: RefCell<Option<(Rc<dyn BoxConnection>, String, DesktopVoxlStatus)>>,
    voxl_copying: ConnectionMemo<()>,
}
impl BoxDesktopHost {
    pub fn new(options: BoxDesktopHostOptions) -> Rc<Self> {
        let connection = options.connection.clone();
        let tmux = BoxDesktopTmux::new(Rc::new(move || link_of(connection())), options.tmux_server.clone());
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            options,
            tmux,
            uid_read: RefCell::default(),
            render_node_read: RefCell::default(),
            scripts_copied: RefCell::default(),
            unix_probe: RefCell::default(),
            voxl_ran: RefCell::default(),
            voxl_copying: RefCell::default(),
        })
    }
    /// The connection, which must be up (every box call refuses at once otherwise).
    fn link(&self) -> Result<Rc<dyn BoxConnection>> {
        link_of((self.options.connection)())
    }
    /// Whether this box's `orq-agent` opens `unix` channels (the VNC, X11 and PulseAudio sockets go through them); an older one answers
    /// UNKNOWN_CHANNEL. Asked once per connection and agent version, by opening one to a path that is not there. Fails when the box cannot be asked
    /// (the link dropped).
    pub async fn unix_channels(&self) -> Result<bool> {
        todo!()
    }
}
#[async_trait(?Send)]
impl DesktopHost for BoxDesktopHost {
    fn box_id(&self) -> Option<&str> {
        Some(&self.options.box_id)
    }
    fn connected(&self) -> bool {
        (self.options.connection)().is_some_and(|connection| connection.connected())
    }
    fn tmux(&self) -> Rc<dyn DesktopTmux> {
        self.tmux.clone()
    }
    fn parallelism(&self) -> i64 {
        (self.options.connection)().map_or(1, |connection| connection.sys().cpus.max(1))
    }
    /// The box's home is read from the connection object, up or not; TypeScript throws while the link is down, which this trait cannot say (the calls
    /// that then use the path do).
    fn desktop_dir(&self, desktop_id: &str) -> String {
        todo!()
    }
    async fn socket_fallback(&self, dir: &str, desktop_id: &str) -> Result<Option<String>> {
        todo!()
    }
    /// The scripts' copy in the box for the current assets (copied once per connection and content).
    async fn scripts(&self) -> Result<DesktopScripts> {
        todo!()
    }
    async fn prepare_dirs(&self, dirs: &[String]) -> Result<()> {
        todo!()
    }
    async fn read_text(&self, path: &str) -> Result<Option<String>> {
        todo!()
    }
    async fn read_tail(&self, path: &str, bytes: i64) -> Result<String> {
        todo!()
    }
    async fn write_file(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        todo!()
    }
    async fn rm(&self, path: &str, options: DesktopRmOptions) -> Result<()> {
        todo!()
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        todo!()
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        todo!()
    }
    fn watch(&self, dir: &str, on_change: DesktopWatchChange, on_error: DesktopWatchError) -> Result<Rc<dyn DesktopWatch>> {
        todo!()
    }
    async fn signal_group(&self, pgid: i64, signal: Signal, owner: Option<DesktopGroupOwner>) -> Result<()> {
        todo!()
    }
    async fn leader_belongs_to(&self, pid: i64, xauthority: &str) -> Result<bool> {
        todo!()
    }
    /// The box's processes start from `orq-agent`'s own environment (the tmux server's, there), never the host's: the env file carries only the
    /// desktop's wiring, the tooling plugins' contribution and the user's variables. No host NODE_OPTIONS preload (its path is the host's).
    async fn app_env(&self, options: DesktopAppEnvOptions) -> Result<Env> {
        todo!()
    }
    fn tracker_options(&self, options: DesktopWindowTrackerOptions) -> DesktopWindowTrackerOptions {
        todo!()
    }
    fn connect_unix(&self) -> Option<ConnectUnix> {
        todo!()
    }
    /// ffmpeg in the box: the same arguments as the host's, its Ogg/Opus stream on stdout.
    fn audio_spawn(&self) -> Option<DesktopAudioSpawn> {
        let connection = self.options.connection.clone();
        Some(Rc::new(move |args| box_audio_encoder(connection(), args)))
    }
    /// voxl in the VM: the host's binary, copied in (once per content), that runs there. `probe_only` (status reads): an existing copy is checked,
    /// none is made.
    async fn voxl(&self, options: DesktopVoxlOptions) -> Result<DesktopVoxlStatus> {
        todo!()
    }
    async fn allocate_port(&self) -> Result<u16> {
        todo!()
    }
    async fn connect_tcp(&self, port: u16) -> Result<Duplex> {
        self.link()?.open_tcp(port, None).await
    }
}

/// An encoder process in the box, shaped as the audio hub reads it (`close` after stdout ended and the exit). Without a live link: one that gives
/// `error` on the next turn, its streams ended.
pub fn box_audio_encoder(connection: Option<Rc<dyn BoxConnection>>, args: Vec<String>) -> DesktopAudioEncoderProcess {
    todo!()
}
