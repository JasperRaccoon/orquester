//! Port of apps/daemon/src/devices/hosts/box/android-executor-darwin.ts: the [`DeviceExecutor`] of an Apple Silicon Mac running Android
//! emulators. The Linux box executor (`android_executor.rs`) for programs, files and signals, with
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
use super::android_executor::{BoxLinkFn, box_executor, detached_pid, listening, or, pick_hub_port, require_connected, script_download, strings, why};
use async_trait::async_trait;
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult};
use orq_devices_1::devices::android::executor::{DetachedSpawn, DeviceExecutor};
use orq_devices_1::devices::android::procs::{ProcSource, ProcStat, TcpRow};
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::path::basename;
use rt::process::Signal;
use rt::{Env, Error, num, str16};
use std::rc::Rc;

const PROC_READ_MS: i64 = 20_000;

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

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `ps -o time` (`[[dd-]hh:]mm:ss.cc`) in hundredths of a second; `None` when unreadable.
pub fn parse_ps_cpu_time(text: &str) -> Option<i64> {
    let found = rt::re!(r"^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)$").exec(str16::trim(text))?;
    let part = |at: usize| found.get(at).map_or(0.0, num::number);
    let total = part(1) * 86_400.0 + part(2) * 3_600.0 + part(3) * 60.0 + part(4);
    total.is_finite().then(|| num::round_i64(total * 100.0))
}

/// `ps -o lstart` in UTC (`Sun Nov 22 06:15:23 2026`), split at its spaces, as seconds since the epoch; `None` when unreadable.
pub fn parse_ps_start(tokens: &[impl AsRef<str>]) -> Option<i64> {
    let token = |at: usize| tokens.get(at).map_or("", AsRef::as_ref);
    let (month, day, time, year) = (token(1), token(2), token(3), token(4));
    let index = MONTHS.iter().position(|name| *name == month)?;
    let clock = rt::re!(r"^(\d{1,2}):(\d{2}):(\d{2})$").exec(time)?;
    if !rt::re!(r"^\d{1,2}$").test(day) || !rt::re!(r"^\d{4}$").test(year) {
        return None;
    }
    let int = |text: &str| num::number(text) as i64;
    Some(rt::date::utc(int(year), index as i64, int(day), int(clock.str(1)), int(clock.str(2)), int(clock.str(3)), 0) / 1000)
}

/// `ps -o` [`DARWIN_PS_COLUMNS`] lines → stats: `comm` is the executable's name (as `ucomm` gives it; a path's last part otherwise),
/// `state` the first letter of `stat`, `cpu_ticks` hundredths of a second, `start_ticks` the start in epoch seconds. Unreadable lines
/// are skipped.
pub fn parse_darwin_ps(text: &str) -> Vec<ProcStat> {
    let mut stats = Vec::new();
    for line in rt::re!(r"\r?\n").split(text) {
        let fields = rt::re!(r"\s+").split(str16::trim(line));
        if fields.len() < 11 {
            continue;
        }
        let [pid, ppid, pgrp] = [0, 1, 2].map(|at: usize| Some(num::number(fields[at])).filter(|n| num::is_integer(*n)).map(|n| n as i64));
        let (Some(pid), Some(ppid), Some(pgrp), Some(cpu_ticks)) = (pid, ppid, pgrp, parse_ps_cpu_time(fields[4])) else { continue };
        stats.push(ProcStat {
            pid,
            comm: basename(&fields[10..].join(" ")),
            state: str16::char_at(fields[3], 0),
            ppid,
            pgrp,
            cpu_ticks,
            start_ticks: parse_ps_start(&fields[5..10]),
        });
    }
    stats
}

/// `ps -E -ww -o command= -p <pid>`: the command line, then the environment, space-separated. Every `NAME=` token starts a variable (a
/// later one wins, so the environment beats the arguments); words that follow without one belong to the value before (values with
/// spaces). `None` for empty output.
pub fn parse_darwin_environ(text: &str) -> Option<Env> {
    let line = str16::trim(text);
    if line.is_empty() {
        return None;
    }
    let mut env = Env::new();
    let mut key: Option<&str> = None;
    for token in line.split(' ') {
        if rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*=").test(token)
            && let Some((name, value)) = token.split_once('=')
        {
            key = Some(name);
            env.insert(name.to_owned(), value.to_owned());
        } else if let Some(value) = key.and_then(|key| env.get_mut(key)) {
            value.push(' ');
            value.push_str(token);
        }
    }
    Some(env)
}

/// `netstat -an -p tcp` → rows in the Linux `/proc/net/tcp` shape (`0A` LISTEN, `01` ESTABLISHED; the port after an address's last `.`).
pub fn parse_netstat_tcp(text: &str) -> Vec<TcpRow> {
    let mut rows = Vec::new();
    for line in rt::re!(r"\r?\n").split(text) {
        let fields = rt::re!(r"\s+").split(str16::trim(line));
        let [proto, _, _, local, remote, state, ..] = fields[..] else { continue };
        if !proto.starts_with("tcp") {
            continue;
        }
        let (Some((local_address, local_port)), Some((remote_address, remote_port))) = (split_address(local), split_address(remote)) else { continue };
        let state = match state {
            "LISTEN" => "0A",
            "ESTABLISHED" => "01",
            other => other,
        };
        rows.push(TcpRow { local_address, local_port, remote_address, remote_port, state: state.to_owned() });
    }
    rows
}

fn split_address(text: &str) -> Option<(String, i64)> {
    let (address, port) = text.rsplit_once('.').filter(|(address, _)| !address.is_empty())?;
    Some((address.to_owned(), if port == "*" { 0 } else { num::number(port) as i64 }))
}

/// Free memory from `vm_stat`: free + inactive + speculative pages (what can be had without swapping), in bytes; `None` when unreadable.
pub fn parse_vm_stat(text: &str) -> Option<i64> {
    let size = rt::re!(r"page size of (\d+) bytes").exec(text).map(|found| num::number(found.str(1))).filter(|size| *size > 0.0)?;
    let counts = [rt::re!(r"^Pages free:\s+(\d+)\.?$", "m"), rt::re!(r"^Pages inactive:\s+(\d+)\.?$", "m"), rt::re!(r"^Pages speculative:\s+(\d+)\.?$", "m")];
    let pages = counts.iter().filter_map(|count| count.exec(text)).map(|found| num::number(found.str(1))).reduce(|a, b| a + b)?;
    Some((pages * size) as i64)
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
impl DarwinBoxExecutor {
    /// A small read-only command whose failure to run (the Mac unreachable) is an error; so is an end by a signal: a link lost while it runs reads as SIGHUP.
    async fn read(&self, command: &str, args: &[&str], env: Option<Env>) -> rt::Result<ExecResult> {
        require_connected(&self.link)?;
        let options = ExecOptions { timeout_ms: Some(PROC_READ_MS), env, ..Default::default() };
        let result = self.base.exec()(command.to_owned(), strings(args), options).await?;
        if result.exit_code == -1 || result.exit_code >= 128 || result.timed_out {
            return Err(Error::new(format!("reading the Mac failed: {}", or(str16::trim(&result.stderr), "no answer"))));
        }
        Ok(result)
    }
    /// `ps` in UTC and the C locale (its `lstart`), on the system PATH.
    async fn ps(&self, args: &[&str]) -> rt::Result<ExecResult> {
        let env = [("LC_ALL", "C"), ("TZ", "UTC"), ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")];
        self.read("/bin/ps", args, Some(env.map(|(key, value)| (key.to_owned(), value.to_owned())).into_iter().collect())).await
    }
}
#[async_trait(?Send)]
impl ProcSource for DarwinBoxExecutor {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        if pid <= 0 {
            return Ok(None);
        }
        let result = self.ps(&["-o", DARWIN_PS_COLUMNS, "-p", &pid.to_string()]).await?;
        Ok(if result.exit_code == 0 { parse_darwin_ps(&result.stdout).into_iter().find(|stat| stat.pid == pid) } else { None })
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        if pid <= 0 {
            return Ok(None);
        }
        let result = self.ps(&["-E", "-ww", "-o", "command=", "-p", &pid.to_string()]).await?;
        Ok(if result.exit_code == 0 { parse_darwin_environ(&result.stdout) } else { None })
    }
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>> {
        if pid <= 0 {
            return Ok(Vec::new());
        }
        let result = self.ps(&["-ww", "-o", "command=", "-p", &pid.to_string()]).await?;
        if result.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(rt::re!(r"\s+").split(str16::trim(&result.stdout)).into_iter().filter(|arg| !arg.is_empty()).map(str::to_owned).collect())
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
        let cwd = options.cwd.or_else(|| options.env.get("HOME").cloned());
        let mut own = strings(&["-c", DARWIN_DETACH_SCRIPT, "orq-detach", &options.log_path, command]);
        own.extend_from_slice(args);
        let run = ExecOptions { env: Some(options.env), cwd, timeout_ms: Some(PROC_READ_MS), ..Default::default() };
        let result = self.base.exec()("/bin/sh".to_owned(), own, run).await?;
        detached_pid(&result).ok_or_else(|| Error::new(format!("{} did not start on the Mac: {}", basename(command), why(&result))))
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
        let result = self.ps(&["-A", "-o", DARWIN_PS_COLUMNS]).await?;
        Ok(parse_darwin_ps(&result.stdout).into_iter().filter(|stat| stat.state != "Z").collect())
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        self.base.signal(pgid, pid, signal).await
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        Ok(parse_netstat_tcp(&self.read("/usr/sbin/netstat", &["-an", "-p", "tcp"], None).await?.stdout))
    }
    async fn is_port_free(&self, port: i64) -> rt::Result<bool> {
        Ok(!listening(self).await?.contains(&port))
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        pick_hub_port(self, "no free port on the Mac").await
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        Ok(parse_vm_stat(&self.read("/usr/bin/vm_stat", &[], None).await?.stdout))
    }
    fn download(&self) -> DownloadFn {
        script_download(self.base.exec(), DARWIN_DOWNLOAD_SCRIPT, "on the Mac")
    }
}

#[cfg(test)]
#[path = "android_executor_darwin_test.rs"]
mod android_executor_darwin_test;
