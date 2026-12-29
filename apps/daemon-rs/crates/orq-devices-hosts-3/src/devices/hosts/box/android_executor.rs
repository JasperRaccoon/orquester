//! Port of apps/daemon/src/devices/hosts/box/android-executor.ts: the [`DeviceExecutor`] of a Linux box host. The Android tooling's
//! programs, files and `/proc` reads go over the box's `BoxConnection` (exec, `fs.*`, `read_file`/`write_file`; never SSH).
//!
//! - `exec` runs a program to completion (no shell), with stdin input, line callbacks, a timeout and an abort (SIGTERM → SIGKILL);
//!   like the local runner it answers `-1` when the program could not start (the box link down included).
//! - `spawn_detached` starts a program with `setsid` in its own session (it outlives the exec, the box link and this daemon), output
//!   appended to a 0600 log file in the box; its pid is its group.
//! - `/proc` reads, signals and port checks are small `cat`/`kill` execs. Unlike `exec`, they and the file reads fail when the box
//!   cannot be reached, so an unreachable box never reads as "the process is gone" or "there is no such file".
//! - Downloads run `curl` in the box and check the pinned SHA-256 there (`sha256sum`).
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxFsMkdirParams, BoxFsRenameParams, BoxFsRmParams, BoxFsStatParams, BoxPathParams, box_methods};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxExit, BoxProcess, BoxProcessExt, BoxReadFileOptions, BoxRequestOptions, BoxWriteFileOptions,
};
use orq_boxes_client_1::boxes::client::mux::BOX_DISCONNECTED;
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult, split_lines};
use orq_devices_1::devices::android::executor::{DetachedSpawn, DeviceExecutor};
use orq_devices_1::devices::android::procs::{ProcSource, ProcStat, TcpRow, parse_mem_available, parse_proc_net_tcp, parse_proc_stat};
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::abort::AbortSignal;
use rt::path::basename;
use rt::process::{SIGKILL, SIGTERM, Signal};
use rt::stream::Readable;
use rt::string_decoder::StringDecoder;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Env, Error, num, str16};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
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
impl BoxExecutor {
    /// A small read-only command whose failure to run (the box unreachable) is an error; so is an end by a signal: a link lost while it runs reads as SIGHUP.
    async fn read(&self, command: &str, args: &[&str]) -> rt::Result<ExecResult> {
        require_connected(&self.link)?;
        let result = run_in_box(&self.link, command, &strings(args), ExecOptions { timeout_ms: Some(PROC_READ_MS), ..Default::default() }).await;
        if result.exit_code == -1 || result.exit_code >= 128 || result.timed_out {
            return Err(Error::new(format!("reading the box failed: {}", or(str16::trim(&result.stderr), "no answer"))));
        }
        Ok(result)
    }
    async fn kill(&self, target: &str, signal: Signal) -> rt::Result<bool> {
        let name = signal.name();
        let args = ["-c", r#"kill -s "$1" -- "$2" 2> /dev/null"#, "orq-kill", name.strip_prefix("SIG").unwrap_or(name), target];
        Ok(self.read("/bin/sh", &args).await?.exit_code == 0)
    }
}
#[async_trait(?Send)]
impl ProcSource for BoxExecutor {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        if pid <= 0 {
            return Ok(None);
        }
        let result = self.read("cat", &[&format!("/proc/{pid}/stat")]).await?;
        Ok(if result.exit_code == 0 { parse_proc_stat(str16::trim(&result.stdout)) } else { None })
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        let result = self.read("cat", &[&format!("/proc/{pid}/environ")]).await?;
        if result.exit_code != 0 {
            return Ok(None);
        }
        let entries = result.stdout.split('\0').filter_map(|entry| entry.split_once('=')).filter(|(key, _)| !key.is_empty());
        Ok(Some(entries.map(|(key, value)| (key.to_owned(), value.to_owned())).collect()))
    }
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>> {
        let result = self.read("cat", &[&format!("/proc/{pid}/cmdline")]).await?;
        if result.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(result.stdout.split('\0').filter(|arg| !arg.is_empty()).map(str::to_owned).collect())
    }
}
#[async_trait(?Send)]
impl DeviceExecutor for BoxExecutor {
    fn r#where(&self) -> &str {
        if let Some(location) = self.location.get() {
            return location;
        }
        match (self.link)() {
            Ok(link) => self.location.get_or_init(|| format!("box:{}", link.box_id())),
            Err(_) => "box",
        }
    }
    fn exec(&self) -> ExecFn {
        let link = self.link.clone();
        Rc::new(move |command, args, options| {
            let link = link.clone();
            Box::pin(async move { Ok(run_in_box(&link, &command, &args, options).await) })
        })
    }
    async fn spawn_detached(&self, command: &str, args: &[String], options: DetachedSpawn) -> rt::Result<i64> {
        let cwd = options.cwd.or_else(|| options.env.get("HOME").cloned());
        let mut own = strings(&["-c", DETACH_SCRIPT, "orq-detach", &options.log_path, command]);
        own.extend_from_slice(args);
        let run = ExecOptions { env: Some(options.env), cwd, timeout_ms: Some(PROC_READ_MS), ..Default::default() };
        let result = run_in_box(&self.link, "/bin/sh", &own, run).await;
        detached_pid(&result).ok_or_else(|| Error::new(format!("{} did not start in the box: {}", basename(command), why(&result))))
    }
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>> {
        let read = async {
            let options = BoxReadFileOptions { length: Some(4 * 1024 * 1024), ..Default::default() };
            let mut chunks = (self.link)()?.read_file(path, options).await?.iter();
            let mut text = String::new();
            while let Some(chunk) = chunks.next().await {
                text.push_str(&rt::buffer::to_utf8(&chunk?));
            }
            rt::Result::<String>::Ok(text)
        };
        match read.await {
            Ok(text) => Ok(Some(text)),
            // The link may be back already: its loss is no answer about the file.
            Err(error) if error.code() == Some(BOX_DISCONNECTED) || !(self.link)()?.connected() => Err(error),
            Err(_) => Ok(None),
        }
    }
    async fn write_text(&self, path: &str, text: &str, mode: Option<u32>) -> rt::Result<()> {
        (self.link)()?.write_file(path, text.into(), BoxWriteFileOptions { mode: mode.map(i64::from), mkdirs: Some(true) }).await
    }
    async fn exists(&self, path: &str) -> rt::Result<bool> {
        let params = BoxFsStatParams { path: path.to_owned(), ..Default::default() };
        Ok((self.link)()?.request(box_methods::FsStat, params, BoxRequestOptions::default()).await?.is_some())
    }
    async fn mkdir(&self, path: &str, mode: Option<u32>) -> rt::Result<()> {
        let params = BoxFsMkdirParams { path: path.to_owned(), recursive: Some(true), mode: mode.map(i64::from) };
        (self.link)()?.request(box_methods::FsMkdir, params, BoxRequestOptions::default()).await
    }
    async fn remove(&self, path: &str) -> rt::Result<()> {
        let params = BoxFsRmParams { path: path.to_owned(), recursive: Some(true), force: Some(true) };
        (self.link)()?.request(box_methods::FsRm, params, BoxRequestOptions::default()).await
    }
    async fn rename(&self, from: &str, to: &str) -> rt::Result<()> {
        let params = BoxFsRenameParams { from: from.to_owned(), to: to.to_owned(), ..Default::default() };
        (self.link)()?.request(box_methods::FsRename, params, BoxRequestOptions::default()).await
    }
    async fn list(&self, path: &str) -> rt::Result<Vec<String>> {
        let listed = async {
            let params = BoxPathParams { path: path.to_owned() };
            (self.link)()?.request(box_methods::FsReaddir, params, BoxRequestOptions::default()).await
        };
        match listed.await {
            Ok(entries) => Ok(entries.into_iter().map(|entry| entry.name).collect()),
            Err(error) if !(self.link)()?.connected() => Err(Error::new(error.message())),
            Err(_) => Ok(Vec::new()),
        }
    }
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>> {
        let result = self.read("/bin/sh", &["-c", "cat /proc/[0-9]*/stat 2> /dev/null; true"]).await?;
        Ok(result.stdout.split('\n').filter_map(|line| parse_proc_stat(str16::trim(line))).filter(|stat| stat.state != "Z").collect())
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        if let Some(pgid) = pgid
            && pgid > 1
            && self.kill(&format!("-{pgid}"), signal).await?
        {
            return Ok(true);
        }
        if pid > 1 { self.kill(&pid.to_string(), signal).await } else { Ok(false) }
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        Ok(parse_proc_net_tcp(&self.read("/bin/sh", &["-c", "cat /proc/net/tcp /proc/net/tcp6 2> /dev/null; true"]).await?.stdout))
    }
    async fn is_port_free(&self, port: i64) -> rt::Result<bool> {
        Ok(!listening(self).await?.contains(&port))
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        pick_hub_port(self, "no free port in the box").await
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        Ok(parse_mem_available(&self.read("cat", &["/proc/meminfo"]).await?.stdout))
    }
    fn download(&self) -> DownloadFn {
        script_download(self.exec(), DOWNLOAD_SCRIPT, "in the box")
    }
}

// Shared with the Mac's and the Windows machine's executors

/// `[..]` as owned strings.
pub(super) fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `text || other`.
pub(super) fn or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() { other } else { text }
}

/// Fails while the box behind `link` is not connected.
pub(super) fn require_connected(link: &BoxLinkFn) -> rt::Result<()> {
    let connection = link()?;
    if connection.connected() { Ok(()) } else { Err(Error::new(format!("the box {} is not connected", connection.box_id()))) }
}

/// The pid a detach script printed last; `None` when it failed.
pub(super) fn detached_pid(result: &ExecResult) -> Option<i64> {
    let pid = num::number(str16::trim(&result.stdout).rsplit('\n').next().unwrap_or_default());
    (result.exit_code == 0 && num::is_integer(pid) && pid > 1.0).then_some(pid as i64)
}

/// `stderr`, else the exit code.
pub(super) fn why(result: &ExecResult) -> String {
    or(str16::trim(&result.stderr), &format!("exit {}", result.exit_code)).to_owned()
}

/// The ports something listens on there now.
pub(super) async fn listening(x: &dyn DeviceExecutor) -> rt::Result<HashSet<i64>> {
    Ok(x.tcp_rows().await?.into_iter().filter(|row| row.state == "0A").map(|row| row.local_port).collect())
}

/// A hub port nothing listens on there; fails with `none`.
pub(super) async fn pick_hub_port(x: &dyn DeviceExecutor, none: &str) -> rt::Result<i64> {
    let taken = listening(x).await?;
    let mut ports = (0..200).map(|_| HUB_PORT_MIN + (num::random() * HUB_PORT_SPAN as f64).floor() as i64);
    ports.find(|port| !taken.contains(port)).ok_or_else(|| Error::new(none))
}

/// A [`DownloadFn`] that runs `script` with the url, the destination and the SHA-256; `place` ("in the box") is for its error.
pub(super) fn script_download(exec: ExecFn, script: &'static str, place: &'static str) -> DownloadFn {
    Rc::new(move |file, dest, options| {
        let exec = exec.clone();
        Box::pin(async move {
            let args = strings(&["-c", script, "orq-download", &file.url, &dest, &file.sha256]);
            let result = exec("/bin/sh".to_owned(), args, ExecOptions { signal: Some(options.signal.clone()), timeout_ms: Some(30 * 60_000), ..Default::default() }).await?;
            options.signal.throw_if_aborted()?;
            if result.exit_code != 0 {
                let last = str16::trim(&result.stderr).rsplit('\n').next().unwrap_or_default();
                return Err(Error::new(format!("Downloading {} {place} failed: {}", file.url, or(last, &format!("exit {}", result.exit_code)))));
            }
            if let (Some(size), Some(on_progress)) = (file.size.filter(|size| *size != 0), &options.on_progress) {
                on_progress(size, Some(size));
            }
            Ok(())
        })
    })
}

/// Run one program in the box to completion; answers like the local runner (`-1`: it did not start). It runs to its end even if the
/// future is dropped.
async fn run_in_box(link: &BoxLinkFn, command: &str, args: &[String], mut options: ExecOptions) -> ExecResult {
    let spec = BoxExecOptions {
        command: command.to_owned(),
        args: args.to_vec(),
        cwd: options.cwd.take().filter(|cwd| !cwd.is_empty()),
        env: options.env.take(),
        ..Default::default()
    };
    let ended = run_box_process(link, spec, options).await;
    let number = match ended.exit.signal.as_deref() {
        None | Some("") => -1,
        Some("SIGKILL") => 128 + 9,
        Some("SIGTERM") => 128 + 15,
        Some(_) => 128,
    };
    ExecResult { exit_code: ended.exit.code.unwrap_or(number), stdout: ended.stdout, stderr: ended.stderr, timed_out: ended.timed_out }
}

/// How a program of [`run_box_process`] ended.
#[derive(Clone, Default)]
pub(super) struct BoxEnd {
    pub exit: BoxExit,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// The code of the error the box refused it with.
    pub error_code: Option<String>,
}
impl BoxEnd {
    fn not_started(stderr: &str) -> Self {
        Self { exit: BoxExit { code: Some(-1), signal: None }, stderr: stderr.to_owned(), ..Default::default() }
    }
}

/// `spec` run in the box to its end with the stdin input, line callbacks, timeout and abort of `options` (its `env` and `cwd` are
/// `spec`'s). It runs to its end even if the future is dropped.
pub(super) async fn run_box_process(link: &BoxLinkFn, spec: BoxExecOptions, options: ExecOptions) -> BoxEnd {
    if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return BoxEnd::not_started("aborted");
    }
    let proc = match link().and_then(|link| link.exec(spec)) {
        Ok(proc) => proc,
        Err(error) => return BoxEnd::not_started(error.message()),
    };
    let run = Rc::new(Run {
        proc: RefCell::new(Some(proc.clone())),
        open: Cell::new(2),
        end: RefCell::default(),
        exited: Cell::new(false),
        pending_out: RefCell::default(),
        pending_err: RefCell::default(),
        timer: RefCell::default(),
        kill_timer: RefCell::default(),
        abort: RefCell::default(),
        on_line: options.on_line,
        done: Deferred::new(),
    });
    if let Some(ms) = options.timeout_ms {
        let this = run.clone();
        let timer = set_timeout(ms, move || {
            this.end.borrow_mut().timed_out = true;
            this.terminate();
        });
        run.timer.replace(Some(timer.unref()));
    }
    if let Some(signal) = options.signal {
        let this = run.clone();
        let id = signal.on_abort(move |_| this.terminate());
        run.abort.replace(Some((signal, id)));
    }
    run.collect(&proc.stdout(), |run| &run.pending_out, |end| &mut end.stdout);
    run.collect(&proc.stderr(), |run| &run.pending_err, |end| &mut end.stderr);
    let stdin = proc.stdin();
    stdin.on_error(|_| {});
    match options.input {
        Some(input) => stdin.end_with(input),
        None => stdin.end(),
    }
    let this = run.clone();
    proc.once_error(move |error| {
        {
            let mut end = this.end.borrow_mut();
            end.exit = BoxExit { code: Some(-1), signal: None };
            end.error_code = error.code().map(str::to_owned);
            if end.stderr.is_empty() {
                end.stderr = error.message().to_owned();
            }
        }
        this.exited.set(true);
        this.open.set(0);
        this.maybe_done();
    });
    let this = run.clone();
    proc.once_exit(move |code, signal| {
        this.end.borrow_mut().exit = BoxExit { code, signal: signal.map(str::to_owned) };
        this.exited.set(true);
        this.maybe_done();
    });
    let done = run.done.promise();
    drop((proc, run));
    done.await
}

/// One running program.
struct Run {
    /// Held until it ended.
    proc: RefCell<Option<Rc<dyn BoxProcess>>>,
    /// Output streams that have not ended.
    open: Cell<i32>,
    end: RefCell<BoxEnd>,
    /// It exited, or failed to start.
    exited: Cell<bool>,
    pending_out: RefCell<String>,
    pending_err: RefCell<String>,
    timer: RefCell<Option<Timer>>,
    kill_timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
    on_line: Option<Rc<dyn Fn(&str)>>,
    done: Deferred<BoxEnd>,
}
impl Run {
    fn terminate(self: &Rc<Self>) {
        let proc = self.proc.borrow().clone();
        let Some(proc) = proc.filter(|_| !self.exited.get()) else { return };
        proc.kill(Some(SIGTERM));
        // Killing may have ended it at once.
        if self.done.is_settled() || self.kill_timer.borrow().is_some() {
            return;
        }
        let timer = set_timeout(KILL_GRACE_MS, move || {
            proc.kill(Some(SIGKILL));
        });
        self.kill_timer.replace(Some(timer.unref()));
    }
    fn collect(self: &Rc<Self>, stream: &Readable, pending: fn(&Run) -> &RefCell<String>, kept: fn(&mut BoxEnd) -> &mut String) {
        let ended = Rc::new(Cell::new(false));
        let this = self.clone();
        let end: Rc<dyn Fn()> = Rc::new(move || {
            if ended.replace(true) {
                return;
            }
            this.open.set(this.open.get() - 1);
            this.maybe_done();
        });
        let on_end = end.clone();
        stream.once_end(move || on_end());
        let on_close = end.clone();
        stream.once_close(move || on_close());
        stream.once_error(move |_| end());
        let (this, decoder) = (self.clone(), RefCell::new(StringDecoder::new()));
        stream.on_data(move |chunk| {
            let text = decoder.borrow_mut().write(chunk);
            {
                let mut end = this.end.borrow_mut();
                let kept = kept(&mut end);
                *kept = cap(std::mem::take(kept) + &text);
            }
            if let Some(on_line) = &this.on_line {
                let pending = pending(&this);
                let rest = split_lines(&(pending.take() + &text), &**on_line);
                pending.replace(rest);
            }
        });
    }
    fn maybe_done(&self) {
        if self.done.is_settled() || self.open.get() > 0 || !self.exited.get() {
            return;
        }
        for timer in [&self.timer, &self.kill_timer] {
            if let Some(timer) = timer.take() {
                timer.clear();
            }
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        self.proc.take();
        if let Some(on_line) = &self.on_line {
            for rest in [self.pending_out.take(), self.pending_err.take()] {
                let rest = str16::trim(&rest);
                if !rest.is_empty() {
                    on_line(rest);
                }
            }
        }
        let end = self.end.borrow().clone();
        self.done.resolve(end);
    }
}

/// The tail of a stream's output, in UTF-16 units.
fn cap(text: String) -> String {
    // No more bytes than the cap: no more UTF-16 units either.
    if text.len() <= OUTPUT_CAP || str16::len(&text) <= OUTPUT_CAP {
        return text;
    }
    str16::slice_from(&text, -(OUTPUT_CAP as i64)).into_owned()
}
