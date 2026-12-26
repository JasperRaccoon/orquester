//! Port of apps/daemon/src/devices/hosts/box/android-executor-darwin.ts: the [`DeviceExecutor`] of an Apple Silicon Mac running Android
//! emulators (tailnet machines spec §4.4 item 2). The Linux box executor (`android_executor.rs`) for programs, files and signals, with
//! what macOS lacks replaced: there is no `/proc`, no `setsid` and no `sha256sum` before macOS 26.
//!
//! - `spawn_detached` starts the program through Node (`detached: true` makes it lead its own session, as `setsid` does), output
//!   appended to a 0600 log file; its pid is its process group. Node is on every Mac Android host (the probe requires 22 or newer) and
//!   on the tools' PATH.
//! - Process reads are `ps` (stat, CPU time, start time, process group), `ps -E` for a process's environment (macOS shows it for the
//!   account's own processes, which every one we check is), and `netstat` for listening sockets; free memory is `vm_stat`.
//! - Downloads run `curl` and check the pinned SHA-256 with `shasum -a 256`.
//!
//! Start times are seconds since the epoch (`ps -o lstart` in UTC) where Linux records clock ticks after boot: both are only ever
//! compared with what the same host recorded. CPU time is in hundredths of a second, the Linux tick the golden snapshot's settle check
//! divides by. Like the Linux executor, reads fail when the Mac cannot be reached, so an unreachable machine never reads as "the process
//! is gone".
use super::android_executor::{BoxLinkFn, box_executor};
use async_trait::async_trait;
use orq_devices_1::devices::android::exec::{ExecFn, ExecResult};
use orq_devices_1::devices::android::executor::{DetachedSpawn, DeviceExecutor};
use orq_devices_1::devices::android::procs::{ProcSource, ProcStat, TcpRow};
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::Env;
use rt::process::Signal;
use std::rc::Rc;

const PROC_READ_MS: i64 = 20_000;
/// Ports the hub may take on the Mac (as in a Linux box).
const HUB_PORT_MIN: i64 = 20_000;
const HUB_PORT_SPAN: i64 = 10_000;

/// Node starts `$2 $3…` in its own session (`detached: true`: setsid) with output appended to `$1` (0600), prints its pid once it runs
/// and exits; the child outlives the exec, the Mac's link and this daemon. Constant text (the JavaScript holds no single quote).
pub const DARWIN_DETACH_SCRIPT: &str = r#"log=$1; shift
umask 077
mkdir -p "$(dirname "$log")"
if ! command -v node > /dev/null 2>&1; then echo "node is not on PATH" >&2; exit 127; fi
exec node -e '
const { spawn } = require("node:child_process");
const { closeSync, openSync } = require("node:fs");
const [log, command, ...args] = process.argv.slice(1);
const fd = openSync(log, "a", 0o600);
const child = spawn(command, args, { detached: true, stdio: ["ignore", fd, fd] });
child.once("error", (error) => { process.stderr.write(String(error.message) + "\n"); process.exit(1); });
child.once("spawn", () => { closeSync(fd); process.stdout.write(String(child.pid) + "\n"); child.unref(); process.exit(0); });
' -- "$log" "$@"
"#;

/// `curl` a pinned file to `$2` unless it is already there with SHA-256 `$3` (`shasum`, else `sha256sum`). Constant text.
pub const DARWIN_DOWNLOAD_SCRIPT: &str = r#"set -eu
url=$1; dest=$2; sha=$3
digest() { if command -v shasum > /dev/null 2>&1; then shasum -a 256 "$1" | awk '{ print $1 }'; else sha256sum "$1" | awk '{ print $1 }'; fi; }
mkdir -p "$(dirname "$dest")"
if [ -f "$dest" ] && [ "$(digest "$dest")" = "$sha" ]; then exit 0; fi
curl -fsSL --retry 3 -o "$dest.part" "$url"
if [ "$(digest "$dest.part")" != "$sha" ]; then rm -f "$dest.part"; echo "the download of $url did not match its pinned checksum" >&2; exit 1; fi
mv "$dest.part" "$dest"
"#;

/// The `ps` columns [`parse_darwin_ps`] reads (UTC and the C locale make `lstart` parseable). `ucomm` is the executable's own name (16
/// characters at most: `qemu-system-aarc`), whatever the process made of its argv\[0\] (`comm` prints that).
pub const DARWIN_PS_COLUMNS: &str = "pid=,ppid=,pgid=,stat=,time=,lstart=,ucomm=";

/// `ps -o time` (`[[dd-]hh:]mm:ss.cc`) in hundredths of a second; `None` when unreadable.
pub fn parse_ps_cpu_time(text: &str) -> Option<i64> {
    todo!()
}

/// `ps -o lstart` in UTC (`Sun Nov 22 06:15:23 2026`), split at its spaces, as seconds since the epoch; `None` when unreadable.
pub fn parse_ps_start(tokens: &[impl AsRef<str>]) -> Option<i64> {
    todo!()
}

/// `ps -o` [`DARWIN_PS_COLUMNS`] lines → stats: `comm` is the executable's name (as `ucomm` gives it; a path's last part otherwise),
/// `state` the first letter of `stat`, `cpu_ticks` hundredths of a second, `start_ticks` the start in epoch seconds. Unreadable lines
/// are skipped.
pub fn parse_darwin_ps(text: &str) -> Vec<ProcStat> {
    todo!()
}

/// `ps -E -ww -o command= -p <pid>`: the command line, then the environment, space-separated. Every `NAME=` token starts a variable (a
/// later one wins, so the environment beats the arguments); words that follow without one belong to the value before (values with
/// spaces). `None` for empty output.
pub fn parse_darwin_environ(text: &str) -> Option<Env> {
    todo!()
}

/// `netstat -an -p tcp` → rows in the Linux `/proc/net/tcp` shape (`0A` LISTEN, `01` ESTABLISHED; the port after an address's last `.`).
pub fn parse_netstat_tcp(text: &str) -> Vec<TcpRow> {
    todo!()
}

/// Free memory from `vm_stat`: free + inactive + speculative pages (what can be had without swapping), in bytes; `None` when unreadable.
pub fn parse_vm_stat(text: &str) -> Option<i64> {
    todo!()
}

/// The executor of the Mac behind `link`.
pub fn box_darwin_executor(link: BoxLinkFn) -> Rc<dyn DeviceExecutor> {
    Rc::new(DarwinBoxExecutor { base: box_executor(link.clone()), link })
}

struct DarwinBoxExecutor {
    /// Programs, files and signals.
    base: Rc<dyn DeviceExecutor>,
    link: BoxLinkFn,
}
#[async_trait(?Send)]
impl ProcSource for DarwinBoxExecutor {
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
impl DeviceExecutor for DarwinBoxExecutor {
    fn r#where(&self) -> &str {
        self.base.r#where()
    }
    fn exec(&self) -> ExecFn {
        self.base.exec()
    }
    async fn spawn_detached(&self, command: &str, args: &[String], options: DetachedSpawn) -> rt::Result<i64> {
        todo!()
    }
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>> {
        self.base.read_text(path).await
    }
    async fn write_text(&self, path: &str, text: &str, mode: Option<u32>) -> rt::Result<()> {
        self.base.write_text(path, text, mode).await
    }
    async fn exists(&self, path: &str) -> rt::Result<bool> {
        self.base.exists(path).await
    }
    async fn mkdir(&self, path: &str, mode: Option<u32>) -> rt::Result<()> {
        self.base.mkdir(path, mode).await
    }
    async fn remove(&self, path: &str) -> rt::Result<()> {
        self.base.remove(path).await
    }
    async fn rename(&self, from: &str, to: &str) -> rt::Result<()> {
        self.base.rename(from, to).await
    }
    async fn list(&self, path: &str) -> rt::Result<Vec<String>> {
        self.base.list(path).await
    }
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>> {
        todo!()
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        self.base.signal(pgid, pid, signal).await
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
