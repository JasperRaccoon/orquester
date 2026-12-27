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
use orq_api_5::api_pkg::{BoxChannelSpec, BoxFsUnwatchParams, BoxFsWatchParams, BoxNoParams, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxExecOptions, BoxProcess, BoxProcessExt, BoxRequestOptions, BoxToolingProvisioner};
use orq_boxes_remote_1::boxes::remote::fs::errors::errno_of;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsEntryKind, ProjectFsRmOptions, ProjectFsStatOptions, ProjectFsWriteOptions,
};
use orq_boxes_remote_2::boxes::remote::exec::env::{box_tooling_env, tooling_for};
use orq_boxes_remote_2::boxes::remote::exec::run::{BoxRunError, BoxRunOptions, BoxRunResult, run_in_box};
use orq_desktops_1::desktops::audio::{DesktopAudioEncoderProcess, DesktopAudioSpawn};
use orq_desktops_1::desktops::desktop_host::{
    ConnectUnix, DesktopAppEnvOptions, DesktopGroupOwner, DesktopHost, DesktopRmOptions, DesktopScripts, DesktopVoxlOptions, DesktopWatch,
    DesktopWatchChange, DesktopWatchError,
};
use orq_desktops_1::desktops::host_env::{AppEnvOptions, DESKTOP_HOST_SCRIPT, FallbackSocketHost, build_app_env, fallback_socket_dir};
use orq_desktops_1::desktops::manager::DesktopTmux;
use orq_desktops_1::desktops::voxl::{ReadVoxlStatus, parse_voxl_version, random_voxl_port};
use orq_desktops_x11_1::desktops::windows::{DesktopWindowTrackerOptions, DesktopWindowTrackerRemote, ProcStat, parse_proc_stat};
use orq_desktops_x11_1::desktops::x11::connection::x11_socket_path;
use rt::env::Env;
use rt::events::Subscription;
use rt::process::{ChildParts, ChildProcess, Signal};
use rt::stream::{Bytes, Duplex, PassThrough};
use rt::{Error, LocalBoxFuture, Promise, Result, crypto, fs, intl, num, path, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const APP_SCRIPT: &str = "app-run.sh";
const VOXL_SCRIPT: &str = "voxl-run.sh";
/// `desktop-assets/<this><hash>/voxl`: the voxl copies (the scripts' cleanup leaves them alone).
const VOXL_COPY_PREFIX: &str = "voxl-";
/// Written last into an assets copy: the copy is complete.
const ASSETS_COMPLETE: &str = ".complete";

/// Status files, logs' tails and the authority file are small; a read never takes more.
const MAX_TEXT_BYTES: usize = 1024 * 1024;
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
const SMALL_OUTPUT_BYTES: usize = 64 * 1024;

/// One file of the shipped assets: its path relative to the assets dir, its bytes and mode.
struct AssetFile {
    path: String,
    data: Bytes,
    mode: i64,
}
/// The shipped desktop scripts and their content hash.
struct Assets {
    hash: String,
    files: Vec<AssetFile>,
}
/// The host's voxl binary and its content hash.
struct VoxlBinary {
    hash: String,
    data: Bytes,
}

thread_local! {
    static ASSETS_ON_HOST: RefCell<Option<Promise<Result<Rc<Assets>>>>> = const { RefCell::new(None) };
    /// With its path, modification time and size: what it was read for.
    static VOXL_ON_HOST: RefCell<Option<(String, Promise<Result<Rc<VoxlBinary>>>)>> = const { RefCell::new(None) };
}

fn walk_assets<'a>(root: &'a str, dir: String, files: &'a mut Vec<AssetFile>) -> LocalBoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let mut entries = fs::readdir_types(&dir).await?;
        entries.sort_by(|a, b| intl::locale_compare(&a.name, &b.name));
        for entry in entries {
            let full = path::join(&[&dir, &entry.name]);
            if entry.is_directory() {
                walk_assets(root, full, files).await?;
            } else if entry.is_file() {
                let data = fs::read_file(&full).await?.into();
                files.push(AssetFile { path: path::relative(root, &full), data, mode: fs::stat(&full).await?.mode & 0o777 });
            }
        }
        Ok(())
    })
}

async fn read_assets() -> Result<Rc<Assets>> {
    // Every file under it is copied.
    let root = path::dirname(&DESKTOP_HOST_SCRIPT);
    let mut files = vec![];
    walk_assets(&root, root.clone(), &mut files).await?;
    let mut hash = crypto::sha256();
    for file in &files {
        hash = hash.update(format!("{}\0{}\0{}\0", file.path, file.mode, file.data.len())).update(&file.data);
    }
    Ok(Rc::new(Assets { hash: content_hash(&hash.digest_hex()), files }))
}

/// Every file under the assets dir, and their content hash (read once per daemon run).
fn shipped_assets() -> Promise<Result<Rc<Assets>>> {
    if let Some(assets) = ASSETS_ON_HOST.with_borrow(Clone::clone) {
        return assets;
    }
    let assets = rt::spawn(async {
        let assets = read_assets().await;
        if assets.is_err() {
            ASSETS_ON_HOST.set(None);
        }
        assets
    });
    ASSETS_ON_HOST.set(Some(assets.clone()));
    assets
}

/// What names a copy: the start of its SHA-256.
fn content_hash(hex: &str) -> String {
    hex.chars().take(16).collect()
}

/// The host's voxl binary and its content hash (read once per path and modification time).
async fn host_voxl_binary(path: &str) -> Result<Rc<VoxlBinary>> {
    let info = fs::stat(path).await?;
    let key = format!("{path}\0{}\0{}", info.mtime_ms(), info.size);
    if let Some(binary) = VOXL_ON_HOST.with_borrow(|known| known.as_ref().filter(|(known, _)| *known == key).map(|(_, binary)| binary.clone())) {
        return binary.await;
    }
    let (file, read_for) = (path.to_owned(), key.clone());
    let binary = rt::spawn(async move {
        let binary = fs::read_file(&file).await;
        if binary.is_err() {
            VOXL_ON_HOST.with_borrow_mut(|known| drop(known.take_if(|(known, _)| *known == read_for)));
        }
        binary.map(|data| Rc::new(VoxlBinary { hash: content_hash(&crypto::sha256_hex(&data)), data: data.into() }))
    });
    VOXL_ON_HOST.set(Some((key, binary.clone())));
    binary.await
}

/// What a box command wrote to stderr, trimmed, when it wrote anything.
fn box_stderr(error: &Error) -> Option<&str> {
    error.downcast_ref::<BoxRunError>().map(|error| str16::trim(&error.stderr)).filter(|stderr| !stderr.is_empty())
}

/// A small command in the box: its output capped at `max_buffer`, killed after [`COMMAND_TIMEOUT_MS`].
async fn run_small(connection: &dyn BoxConnection, file: &str, args: &[&str], max_buffer: usize) -> Result<BoxRunResult> {
    run_in_box(connection, file, args, BoxRunOptions { timeout: Some(COMMAND_TIMEOUT_MS), max_buffer: Some(max_buffer), ..Default::default() }).await
}

fn same_connection(a: &Rc<dyn BoxConnection>, b: &Rc<dyn BoxConnection>) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

/// `~/.orquester/desktop-assets` of the box's working user.
fn assets_root(connection: &dyn BoxConnection) -> String {
    path::posix::join(&[&connection.sys().home, ".orquester", "desktop-assets"])
}

async fn copy_scripts(connection: Rc<dyn BoxConnection>) -> Result<DesktopScripts> {
    let assets = shipped_assets().await?;
    let root = assets_root(&*connection);
    let fs = BoxProjectFs::new(connection);
    let dir = path::posix::join(&[&root, &assets.hash]);
    let complete = path::posix::join(&[&dir, ASSETS_COMPLETE]);
    if fs.stat(&complete, ProjectFsStatOptions::default()).await?.is_none() {
        for file in &assets.files {
            let options = ProjectFsWriteOptions { mode: Some(file.mode), mkdirs: true };
            fs.write_file(&path::posix::join(&[&dir, &file.path]), file.data.clone().into(), options).await?;
        }
        fs.write_file(&complete, format!("{}\n", assets.hash).into(), ProjectFsWriteOptions { mode: Some(0o644), mkdirs: true }).await?;
        // Older copies go; a running host keeps the script it already has open. (voxl's copies are its own.)
        for entry in fs.readdir(&root).await? {
            if entry.name != assets.hash && entry.kind == ProjectFsEntryKind::Dir && !entry.name.starts_with(VOXL_COPY_PREFIX) {
                fs.rm(&path::posix::join(&[&root, &entry.name]), ProjectFsRmOptions { recursive: true, force: true }).await?;
            }
        }
    }
    let script = |name: &str| path::posix::join(&[&dir, name]);
    Ok(DesktopScripts { host: script(&path::basename(&DESKTOP_HOST_SCRIPT)), app: script(APP_SCRIPT), voxl: script(VOXL_SCRIPT) })
}

/// Puts the host's voxl at `<dir>/voxl` and drops the older copies.
async fn copy_voxl(connection: Rc<dyn BoxConnection>, binary: Rc<VoxlBinary>, dir: String) -> Result<()> {
    let root = assets_root(&*connection);
    let fs = BoxProjectFs::new(connection);
    let voxl = path::posix::join(&[&dir, "voxl"]);
    fs.write_file(&voxl, binary.data.clone().into(), ProjectFsWriteOptions { mode: Some(0o755), mkdirs: true }).await?;
    let options = ProjectFsWriteOptions { mode: Some(0o644), mkdirs: true };
    fs.write_file(&path::posix::join(&[&dir, ASSETS_COMPLETE]), format!("{}\n", binary.hash).into(), options).await?;
    let own = format!("{VOXL_COPY_PREFIX}{}", binary.hash);
    for entry in fs.readdir(&root).await? {
        if entry.kind == ProjectFsEntryKind::Dir && entry.name.starts_with(VOXL_COPY_PREFIX) && entry.name != own {
            fs.rm(&path::posix::join(&[&root, &entry.name]), ProjectFsRmOptions { recursive: true, force: true }).await?;
        }
    }
    Ok(())
}

async fn read_uid(connection: Rc<dyn BoxConnection>) -> Result<i64> {
    let output = run_small(&*connection, "id", &["-u"], SMALL_OUTPUT_BYTES).await?;
    num::safe_int(num::number(str16::trim(&output.stdout))).filter(|uid| *uid >= 0).ok_or_else(|| Error::new("The VM did not report its user id."))
}

async fn read_render_node(connection: Rc<dyn BoxConnection>) -> Result<bool> {
    let entries = BoxProjectFs::new(connection).readdir("/dev/dri").await;
    Ok(entries.is_ok_and(|entries| entries.iter().any(|entry| entry.name.starts_with("renderD"))))
}

async fn probe_unix_channels(connection: Rc<dyn BoxConnection>) -> Result<bool> {
    match connection.open_channel(BoxChannelSpec::Unix { path: UNIX_PROBE_PATH.into() }).await {
        Ok(stream) => {
            stream.destroy();
            Ok(true)
        }
        Err(error) if errno_of(&error) == Some("UNKNOWN_CHANNEL") => Ok(false),
        Err(error) if !connection.connected() => Err(error),
        Err(_) => Ok(true),
    }
}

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
    /// The box's files, when it is connected.
    fn fs(&self) -> Result<BoxProjectFs> {
        Ok(BoxProjectFs::new(self.link()?))
    }
    /// The memo's value for this connection and key, or `read` started now. A failed one is forgotten, so the next call reads again.
    fn once_per_connection<T: Clone + 'static>(
        &self,
        memo: fn(&Self) -> &ConnectionMemo<T>,
        connection: &Rc<dyn BoxConnection>,
        key: &str,
        read: impl Future<Output = Result<T>> + 'static,
    ) -> Promise<Result<T>> {
        let known = memo(self).borrow().as_ref().filter(|known| same_connection(&known.connection, connection) && known.key == key).map(|known| known.value.clone());
        if let Some(value) = known {
            return value;
        }
        let value = rt::spawn(read);
        drop(memo(self).replace(Some(PerConnection { connection: connection.clone(), key: key.to_owned(), value: value.clone() })));
        let (this, watched) = (self.this.clone(), value.clone());
        rt::spawn(async move {
            if watched.clone().await.is_ok() {
                return;
            }
            let Some(this) = this.upgrade() else { return };
            drop(memo(&this).borrow_mut().take_if(|known| known.value.ptr_eq(&watched)));
        })
        .detach();
        value
    }
    async fn uid(&self) -> Result<i64> {
        let connection = self.link()?;
        self.once_per_connection(|host| &host.uid_read, &connection, "", read_uid(connection.clone())).await
    }
    async fn proc_chain(&self, pid: i64) -> Result<Vec<ProcStat>> {
        let output = run_small(&*self.link()?, "/bin/sh", &["-c", PROC_CHAIN_SCRIPT, "sh", &pid.to_string()], MAX_TEXT_BYTES).await?;
        Ok(output.stdout.split('\n').filter(|line| !line.is_empty()).filter_map(parse_proc_stat).collect())
    }
    /// Whether this box's `orq-agent` opens `unix` channels (the VNC, X11 and PulseAudio sockets go through them); an older one answers
    /// UNKNOWN_CHANNEL. Asked once per connection and agent version, by opening one to a path that is not there. Fails when the box cannot be asked
    /// (the link dropped).
    pub async fn unix_channels(&self) -> Result<bool> {
        let connection = self.link()?;
        let version = connection.agent_version();
        self.once_per_connection(|host| &host.unix_probe, &connection, &version, probe_unix_channels(connection.clone())).await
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
    /// The box's home is read from the connection object, up or not: TypeScript throws while the link is down, which this trait cannot say, so
    /// `socket_fallback` does (the manager asks it right after, before it writes a record or touches the box).
    fn desktop_dir(&self, desktop_id: &str) -> String {
        let home = (self.options.connection)().map(|connection| connection.sys().home.clone()).unwrap_or_default();
        path::posix::join(&[&home, ".orquester", "desktops", desktop_id])
    }
    async fn socket_fallback(&self, dir: &str, desktop_id: &str) -> Result<Option<String>> {
        // The refusal of a dropped link that TypeScript's `desktopDir` makes (see `desktop_dir`).
        self.link()?;
        // The uid is only asked for when the dir is too long (the fallback is then named after it).
        if fallback_socket_dir(dir, desktop_id, &FallbackSocketHost { tmp_dir: "/tmp".into(), uid: 0 }).is_none() {
            return Ok(None);
        }
        Ok(fallback_socket_dir(dir, desktop_id, &FallbackSocketHost { tmp_dir: "/tmp".into(), uid: self.uid().await? }))
    }
    /// The scripts' copy in the box for the current assets (copied once per connection and content).
    async fn scripts(&self) -> Result<DesktopScripts> {
        let connection = self.link()?;
        self.once_per_connection(|host| &host.scripts_copied, &connection, "", copy_scripts(connection.clone())).await
    }
    async fn prepare_dirs(&self, dirs: &[String]) -> Result<()> {
        let args: Vec<&str> = ["-c", PREPARE_DIRS_SCRIPT, "sh"].into_iter().chain(dirs.iter().map(String::as_str)).collect();
        let prepared = async { run_small(&*self.link()?, "/bin/sh", &args, SMALL_OUTPUT_BYTES).await }.await;
        prepared.map(drop).map_err(|error| Error::new(box_stderr(&error).map_or_else(|| error.message().to_string(), str::to_owned)))
    }
    async fn read_text(&self, path: &str) -> Result<Option<String>> {
        match self.fs()?.read(path, ProjectFsBoundedReadOptions::new(MAX_TEXT_BYTES as i64)).await {
            Ok(data) => Ok(Some(String::from_utf8_lossy(&data).into_owned())),
            Err(error) if errno_of(&error) == Some("ENOENT") => Ok(None),
            Err(error) => Err(error),
        }
    }
    async fn read_tail(&self, path: &str, bytes: i64) -> Result<String> {
        let fs = self.fs()?;
        let Some(info) = fs.stat(path, ProjectFsStatOptions::default()).await?.filter(|info| info.kind == ProjectFsEntryKind::File) else {
            return Ok(String::new());
        };
        let length = info.size.min(bytes);
        if length == 0 {
            return Ok(String::new());
        }
        match fs.read(path, ProjectFsBoundedReadOptions { offset: Some(info.size - length), ..ProjectFsBoundedReadOptions::new(length) }).await {
            Ok(data) => Ok(String::from_utf8_lossy(&data).into_owned()),
            Err(error) if errno_of(&error) == Some("ENOENT") => Ok(String::new()),
            Err(error) => Err(error),
        }
    }
    async fn write_file(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        self.fs()?.write_file(path, data.into(), ProjectFsWriteOptions { mode: Some(mode.into()), mkdirs: false }).await
    }
    async fn rm(&self, path: &str, options: DesktopRmOptions) -> Result<()> {
        self.fs()?.rm(path, ProjectFsRmOptions { recursive: options.recursive, force: true }).await
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        Ok(self.fs()?.stat(path, ProjectFsStatOptions::default()).await?.is_some())
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        match self.fs()?.readdir(path).await {
            Ok(entries) => Ok(entries.into_iter().map(|entry| entry.name).collect()),
            Err(error) if errno_of(&error) == Some("ENOENT") => Ok(vec![]),
            Err(error) => Err(error),
        }
    }
    fn watch(&self, dir: &str, on_change: DesktopWatchChange, on_error: DesktopWatchError) -> Result<Rc<dyn DesktopWatch>> {
        let watch = Rc::new(BoxDirWatch {
            watch_id: format!("desktop-{}", crypto::random_uuid()),
            dir: dir.to_owned(),
            connection: (self.options.connection)(),
            on_change,
            on_error,
            closed: Cell::new(false),
            listening: RefCell::default(),
        });
        if let Some(connection) = &watch.connection {
            let (changed, status) = (watch.clone(), watch.clone());
            let events = connection.on_event("fs.change", Rc::new(move |data| changed.changed(data)));
            // A watch ends with its link: put it back on every reconnect.
            let link = connection.on_status(Rc::new(move |up| {
                if up {
                    status.start();
                }
            }));
            *watch.listening.borrow_mut() = vec![events, link];
        }
        watch.start();
        Ok(watch)
    }
    async fn signal_group(&self, pgid: i64, signal: Signal, owner: Option<DesktopGroupOwner>) -> Result<()> {
        // > 1: never a caller's own group (0) or init's.
        if pgid <= 1 {
            return Ok(());
        }
        let name = signal.name().trim_start_matches("SIG");
        // No link: the next connect reaps or reattaches.
        let Ok(connection) = self.link() else { return Ok(()) };
        // A failure: already gone, or the link dropped.
        _ = match &owner {
            // The check and the kill in one command: no round trip between them.
            Some(owner) => {
                let (file, marker) = match owner {
                    DesktopGroupOwner::Environ(marker) => ("environ", marker),
                    DesktopGroupOwner::Argument(marker) => ("cmdline", marker),
                };
                let args = ["-c", SIGNAL_OWNED_GROUP_SCRIPT, "sh", &pgid.to_string(), name, file, marker];
                run_small(&*connection, "/bin/sh", &args, SMALL_OUTPUT_BYTES).await
            }
            None => run_small(&*connection, "kill", &["-s", name, "--", &format!("-{pgid}")], SMALL_OUTPUT_BYTES).await,
        };
        Ok(())
    }
    async fn leader_belongs_to(&self, pid: i64, xauthority: &str) -> Result<bool> {
        if pid <= 1 {
            return Ok(false);
        }
        let Ok(connection) = self.link() else { return Ok(false) };
        let environ = run_small(&*connection, "cat", &[&format!("/proc/{pid}/environ")], MAX_TEXT_BYTES).await;
        Ok(environ.is_ok_and(|output| output.stdout.split('\0').any(|entry| entry.strip_prefix("XAUTHORITY=") == Some(xauthority))))
    }
    /// The box's processes start from `orq-agent`'s own environment (the tmux server's, there), never the host's: the env file carries only the
    /// desktop's wiring, the tooling plugins' contribution and the user's variables. No host NODE_OPTIONS preload (its path is the host's).
    async fn app_env(&self, options: DesktopAppEnvOptions) -> Result<Env> {
        let connection = self.link()?;
        let base = box_tooling_env(&connection, &tooling_for(self.options.tooling.as_deref(), &self.options.box_id)).await?;
        let render_node = self.once_per_connection(|host| &host.render_node_read, &connection, "", read_render_node(connection.clone())).await?;
        Ok(build_app_env(&AppEnvOptions {
            base,
            layout: options.layout,
            display: options.display,
            render_node,
            render_threads: options.render_threads,
            user: options.user,
        }))
    }
    fn tracker_options(&self, options: DesktopWindowTrackerOptions) -> DesktopWindowTrackerOptions {
        let remote = self.this.upgrade().map(|host| {
            let (display, xauthority_path) = (options.display, options.xauthority_path.clone());
            Rc::new(BoxTrackerRemote { host, display, xauthority_path }) as Rc<dyn DesktopWindowTrackerRemote>
        });
        DesktopWindowTrackerOptions { remote, ..options }
    }
    fn connect_unix(&self) -> Option<ConnectUnix> {
        let connection = self.options.connection.clone();
        Some(Rc::new(move |path| {
            let connection = link_of(connection());
            Box::pin(async move { connection?.open_channel(BoxChannelSpec::Unix { path }).await })
        }))
    }
    /// ffmpeg in the box: the same arguments as the host's, its Ogg/Opus stream on stdout.
    fn audio_spawn(&self) -> Option<DesktopAudioSpawn> {
        let connection = self.options.connection.clone();
        Some(Rc::new(move |args| box_audio_encoder(connection(), args)))
    }
    /// voxl in the VM: the host's binary, copied in (once per content), that runs there. `probe_only` (status reads): an existing copy is checked,
    /// none is made.
    async fn voxl(&self, options: DesktopVoxlOptions) -> Result<DesktopVoxlStatus> {
        let unavailable = |path: Option<&str>, reason: String| DesktopVoxlStatus { available: false, version: None, path: path.map(str::to_owned), reason: Some(reason) };
        let host = match &self.options.host_voxl {
            Some(host_voxl) => Some(host_voxl().await?),
            None => None,
        };
        let Some(host_path) = host.as_ref().filter(|host| host.available).and_then(|host| host.path.as_deref()).filter(|path| !path.is_empty()) else {
            return Ok(unavailable(None, host.and_then(|host| host.reason).unwrap_or_else(|| VOXL_NOT_ON_HOST.into())));
        };
        let connection = self.link()?;
        let binary = host_voxl_binary(host_path).await?;
        let dir = path::posix::join(&[&assets_root(&*connection), &format!("{VOXL_COPY_PREFIX}{}", binary.hash)]);
        let path = path::posix::join(&[&dir, "voxl"]);
        let ran = self.voxl_ran.borrow().as_ref().filter(|(known, ran, _)| same_connection(known, &connection) && *ran == path).map(|(.., status)| status.clone());
        if let Some(status) = ran {
            return Ok(status);
        }
        let fs = BoxProjectFs::new(connection.clone());
        if fs.stat(&path::posix::join(&[&dir, ASSETS_COMPLETE]), ProjectFsStatOptions::default()).await?.is_none() {
            if options.probe_only {
                return Ok(unavailable(None, VOXL_NOT_COPIED.into()));
            }
            self.once_per_connection(|host| &host.voxl_copying, &connection, &path, copy_voxl(connection.clone(), binary, dir)).await?;
        }
        match run_small(&*connection, &path, &["--version"], SMALL_OUTPUT_BYTES).await {
            Ok(output) => {
                let Some(version) = parse_voxl_version(&output.stdout) else {
                    return Ok(unavailable(Some(&path), "voxl in the VM printed no version.".into()));
                };
                let status = DesktopVoxlStatus { available: true, version: Some(version), path: Some(path.clone()), reason: None };
                drop(self.voxl_ran.replace(Some((connection, path, status.clone()))));
                Ok(status)
            }
            Err(error) => {
                let detail = box_stderr(&error).and_then(|stderr| stderr.split('\n').next_back()).map_or_else(|| error.message().to_string(), str::to_owned);
                Ok(unavailable(Some(&path), format!("voxl does not run in the VM: {}", str16::slice(&detail, 0, 300))))
            }
        }
    }
    async fn allocate_port(&self) -> Result<u16> {
        Ok(random_voxl_port())
    }
    async fn connect_tcp(&self, port: u16) -> Result<Duplex> {
        self.link()?.open_tcp(port, None).await
    }
}

/// One [`DesktopHost::watch`] in the box.
struct BoxDirWatch {
    watch_id: String,
    dir: String,
    /// The box's connection object when the watch was asked for.
    connection: Option<Rc<dyn BoxConnection>>,
    on_change: DesktopWatchChange,
    on_error: DesktopWatchError,
    closed: Cell<bool>,
    listening: RefCell<Vec<Subscription>>,
}
impl BoxDirWatch {
    fn start(self: &Rc<Self>) {
        let Some(connection) = self.connection.clone().filter(|connection| !self.closed.get() && connection.connected()) else { return };
        let watch = self.clone();
        rt::spawn(async move {
            let params = BoxFsWatchParams { watch_id: watch.watch_id.clone(), path: watch.dir.clone(), recursive: false, ignore: None };
            let watching = connection.request(box_methods::FsWatch, params, BoxRequestOptions::default()).await;
            // Never told before `watch` has returned.
            rt::promise::after_microtasks(1).await;
            match watching {
                _ if watch.closed.get() => {}
                // In place: whatever happened before (or while the link was down) is checked again.
                Ok(_) => (watch.on_change)(None),
                Err(error) if connection.connected() => (watch.on_error)(&error),
                Err(_) => {}
            }
        })
        .detach();
    }
    /// An `fs.change` event, of any watch.
    fn changed(&self, event: &Value) {
        if self.closed.get() || event.get("watchId").and_then(Value::as_str) != Some(&self.watch_id) {
            return;
        }
        for change in event.get("changes").and_then(Value::as_array).into_iter().flatten() {
            let Some(changed) = change.get("path").and_then(Value::as_str) else { continue };
            if changed == self.dir {
                (self.on_change)(None);
            } else if path::posix::dirname(changed) == self.dir {
                (self.on_change)(Some(&path::posix::basename(changed)));
            }
        }
    }
}
impl DesktopWatch for BoxDirWatch {
    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.listening.take().iter().for_each(Subscription::off);
        // Always asked, also while the link is down: a connection that replays watches on reconnect forgets this one at once, and the box ends it once
        // the request gets there.
        let Some(connection) = self.connection.clone() else { return };
        let params = BoxFsUnwatchParams { watch_id: self.watch_id.clone() };
        rt::spawn(async move { drop(connection.request(box_methods::FsUnwatch, params, BoxRequestOptions::default()).await) }).detach();
    }
}

/// A box desktop's display, authority file and processes, as the window tracker reads them.
struct BoxTrackerRemote {
    host: Rc<BoxDesktopHost>,
    display: i64,
    xauthority_path: String,
}
#[async_trait(?Send)]
impl DesktopWindowTrackerRemote for BoxTrackerRemote {
    async fn connect(&self) -> Result<Duplex> {
        self.host.link()?.open_channel(BoxChannelSpec::Unix { path: x11_socket_path(self.display) }).await
    }
    async fn read_authority(&self) -> Result<Vec<u8>> {
        Ok(self.host.fs()?.read(&self.xauthority_path, ProjectFsBoundedReadOptions::new(64 * 1024)).await?.to_vec())
    }
    async fn proc_chain(&self, pid: i64) -> Result<Vec<ProcStat>> {
        self.host.proc_chain(pid).await
    }
}

/// How a box's encoder is getting on: it is `close`d once it exited and its stdout ended.
#[derive(Default)]
struct EncoderEnd {
    exit: Cell<Option<(Option<i64>, Option<Signal>)>>,
    drained: Cell<bool>,
}
impl EncoderEnd {
    fn maybe_close(&self, child: &DesktopAudioEncoderProcess) {
        if let Some((code, signal)) = self.exit.get().filter(|_| self.drained.get() && !child.closed()) {
            child.emit_close(code, signal);
        }
    }
}
/// An encoder process in the box, shaped as the audio hub reads it (`close` after stdout ended and the exit). Without a live link: one that gives
/// `error` on the next turn, its streams ended.
pub fn box_audio_encoder(connection: Option<Rc<dyn BoxConnection>>, args: Vec<String>) -> DesktopAudioEncoderProcess {
    // The pulse server is explicit (`-server unix:…`): no PULSE_SERVER from the box's own env.
    let started = link_of(connection).and_then(|connection| {
        connection.exec(BoxExecOptions {
            command: "ffmpeg".into(),
            args,
            env: Some([("LANG".to_owned(), "C.UTF-8".to_owned())].into()),
            env_unset: Some(vec!["PULSE_SERVER".into()]),
            ..Default::default()
        })
    });
    let proc = match started {
        Ok(proc) => proc,
        Err(error) => {
            let (stdout, stderr) = (PassThrough::new(), PassThrough::new());
            stdout.end();
            stderr.end();
            let child = ChildProcess::from_parts(ChildParts {
                stdout: Some(stdout.as_readable().clone()),
                stderr: Some(stderr.as_readable().clone()),
                kill: Some(Rc::new(|_| false)),
                ..Default::default()
            });
            let failing = child.clone();
            rt::time::set_timeout(0, move || failing.emit_error(error));
            return child;
        }
    };
    let (stdout, killed) = (proc.stdout(), proc.clone());
    let child = ChildProcess::from_parts(ChildParts {
        pid: proc.pid(),
        stdout: Some(stdout.clone()),
        stderr: Some(proc.stderr()),
        kill: Some(Rc::new(move |signal| killed.kill(Some(signal)))),
        ..Default::default()
    });
    let end = Rc::new(EncoderEnd::default());
    let on_drained = {
        let (end, child) = (end.clone(), child.clone());
        move || {
            end.drained.set(true);
            end.maybe_close(&child);
        }
    };
    stdout.once_end(on_drained.clone());
    stdout.once_close(on_drained);
    let (failed, ended) = (child.clone(), child.clone());
    proc.once_exit(move |code, signal| {
        end.exit.set(Some((code, signal.and_then(Signal::from_name))));
        if stdout.readable_ended() || stdout.destroyed() {
            end.drained.set(true);
        }
        end.maybe_close(&ended);
    });
    proc.once_error(move |error| failed.emit_error(error.clone()));
    child
}
