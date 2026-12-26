//! Port of apps/daemon/src/devices/hosts/box/android-executor.ts: the [`DeviceExecutor`] of a Linux box host. The Android tooling's
//! programs, files and `/proc` reads go over the box's `BoxConnection` (exec, `fs.*`, `read_file`/`write_file`; never SSH).
//!
//! - `exec` runs a program to completion (no shell), with stdin input, line callbacks, a timeout and an abort (SIGTERM → SIGKILL);
//!   like the local runner it answers `-1` when the program could not start (the box link down included).
//! - `spawn_detached` starts a program with `setsid` in its own session (it outlives the exec, the box link and this daemon), output
//!   appended to a 0600 log file in the box; its pid is its group.
//! - `/proc` reads, signals and port checks are small `cat`/`kill` execs. Unlike `exec`, they fail when the box cannot be reached, so
//!   an unreachable box never reads as "the process is gone".
//! - Downloads run `curl` in the box and check the pinned SHA-256 there (`sha256sum`).
use async_trait::async_trait;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult};
use orq_devices_1::devices::android::executor::{DetachedSpawn, DeviceExecutor};
use orq_devices_1::devices::android::procs::{ProcSource, ProcStat, TcpRow};
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::Env;
use rt::process::Signal;
use std::cell::OnceCell;
use std::rc::Rc;

/// The box's connection object, read per use (it stays valid across reconnects); an error while the box has never connected.
pub type BoxLinkFn = Rc<dyn Fn() -> rt::Result<Rc<dyn BoxConnection>>>;

const OUTPUT_CAP: usize = 1024 * 1024;
const KILL_GRACE_MS: i64 = 5_000;
const PROC_READ_MS: i64 = 20_000;
/// Ports the hub may take in a box.
const HUB_PORT_MIN: i64 = 20_000;
const HUB_PORT_SPAN: i64 = 10_000;

/// Start `$@` in its own session with output appended to `$1` (0600); prints its pid once the child leads its session (≤ 2 s): until
/// `setsid` ran it is in this exec's process group, which orq-agent hangs up when the exec's channel closes or the link drops. Constant
/// text.
pub const DETACH_SCRIPT: &str = r#"log=$1; shift
umask 077
mkdir -p "$(dirname "$log")"
setsid "$@" >> "$log" 2>&1 < /dev/null &
pid=$!
i=0
while [ "$i" -lt 100 ] && kill -0 "$pid" 2> /dev/null && [ "$(awk '{ sub(/^.*\) /, ""); print $4 }' "/proc/$pid/stat" 2> /dev/null)" != "$pid" ]; do
  sleep 0.02
  i=$((i + 1))
done
echo "$pid"
"#;

/// `curl` a pinned file to `$2` unless it is already there with SHA-256 `$3`. Constant text.
pub const DOWNLOAD_SCRIPT: &str = r#"set -eu
url=$1; dest=$2; sha=$3
mkdir -p "$(dirname "$dest")"
if [ -f "$dest" ] && printf '%s  %s\n' "$sha" "$dest" | sha256sum -c --status - 2> /dev/null; then exit 0; fi
curl -fsSL --retry 3 -o "$dest.part" "$url"
if ! printf '%s  %s\n' "$sha" "$dest.part" | sha256sum -c --status -; then rm -f "$dest.part"; echo "the download of $url did not match its pinned checksum" >&2; exit 1; fi
mv "$dest.part" "$dest"
"#;

/// The executor of the box behind `link`.
pub fn box_executor(link: BoxLinkFn) -> Rc<dyn DeviceExecutor> {
    Rc::new(BoxExecutor { link, location: OnceCell::new() })
}

struct BoxExecutor {
    link: BoxLinkFn,
    /// `box:<boxId>`.
    location: OnceCell<String>,
}
#[async_trait(?Send)]
impl ProcSource for BoxExecutor {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        todo!()
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        todo!()
    }
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>> {
        todo!()
    }
}
#[async_trait(?Send)]
impl DeviceExecutor for BoxExecutor {
    fn r#where(&self) -> &str {
        self.location.get_or_init(|| (self.link)().map_or_else(|_| "box".to_owned(), |link| format!("box:{}", link.box_id())))
    }
    fn exec(&self) -> ExecFn {
        let link = self.link.clone();
        Rc::new(move |command, args, options| {
            let link = link.clone();
            Box::pin(async move { Ok(run_in_box(&link, &command, &args, options).await) })
        })
    }
    async fn spawn_detached(&self, command: &str, args: &[String], options: DetachedSpawn) -> rt::Result<i64> {
        todo!()
    }
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>> {
        todo!()
    }
    async fn write_text(&self, path: &str, text: &str, mode: Option<u32>) -> rt::Result<()> {
        todo!()
    }
    async fn exists(&self, path: &str) -> rt::Result<bool> {
        todo!()
    }
    async fn mkdir(&self, path: &str, mode: Option<u32>) -> rt::Result<()> {
        todo!()
    }
    async fn remove(&self, path: &str) -> rt::Result<()> {
        todo!()
    }
    async fn rename(&self, from: &str, to: &str) -> rt::Result<()> {
        todo!()
    }
    async fn list(&self, path: &str) -> rt::Result<Vec<String>> {
        todo!()
    }
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>> {
        todo!()
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        todo!()
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        todo!()
    }
    async fn is_port_free(&self, port: i64) -> rt::Result<bool> {
        todo!()
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        todo!()
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        todo!()
    }
    fn download(&self) -> DownloadFn {
        todo!()
    }
}

/// Run one program in the box to completion; answers like the local runner (`-1`: it did not start). It runs to its end even if the
/// future is dropped.
async fn run_in_box(link: &BoxLinkFn, command: &str, args: &[String], options: ExecOptions) -> ExecResult {
    todo!()
}
