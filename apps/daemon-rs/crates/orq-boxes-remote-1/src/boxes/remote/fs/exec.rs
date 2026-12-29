//! Port of apps/daemon/src/boxes/remote/fs/exec.ts
//!
//! Processes the file features run in a box (rg, git, archive and zip tools) and the probe of which of those tools the box has.
//!
//! Every command is an argument array (no shell parsing of request data): the only shell scripts are the fixed probe.
use super::project_fs::BoxProjectFs;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxOs, BoxPathMap};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess, BoxProcessExt};
use orq_root_2::search::{SearchProcess, SearchSpawn};
use rt::abort::{AbortSignal, abort_error};
use rt::events::{Emitter, Subscription};
use rt::stream::{Bytes, Readable};
use rt::time::{now_ms, set_timeout};
use rt::{Deferred, Error, Promise, Result, str16};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

/// What the listeners of a [`SearchProcessAdapter`] share.
struct SearchProcessState {
    /// `None`: not exited yet.
    exit_code: Cell<Option<Option<i64>>>,
    open_streams: Cell<u8>,
    closed: Cell<bool>,
    close: Emitter<Option<i64>>,
    error: Emitter<Error>,
}
impl SearchProcessState {
    fn maybe_close(&self) {
        let Some(code) = self.exit_code.get() else { return };
        if self.closed.get() || self.open_streams.get() > 0 {
            return;
        }
        self.closed.set(true);
        self.close.emit(&code);
        // It fires once: let go of what its listeners hold.
        self.close.remove_all();
    }
}

struct SearchProcessAdapter {
    proc: Rc<dyn BoxProcess>,
    state: Rc<SearchProcessState>,
}
impl SearchProcessAdapter {
    fn new(proc: Rc<dyn BoxProcess>) -> Self {
        let state = Rc::new(SearchProcessState {
            exit_code: Cell::new(None),
            open_streams: Cell::new(2),
            closed: Cell::new(false),
            close: Emitter::new(),
            error: Emitter::new(),
        });
        for stream in [proc.stdout(), proc.stderr()] {
            let (state, done) = (state.clone(), Cell::new(false));
            let once = Rc::new(move || {
                if done.replace(true) {
                    return;
                }
                state.open_streams.set(state.open_streams.get() - 1);
                state.maybe_close();
            });
            let (on_end, on_close) = (once.clone(), once.clone());
            stream.once_end(move || on_end());
            stream.once_close(move || on_close());
            stream.once_error(move |_| once());
        }
        let exited = state.clone();
        proc.once_exit(move |code, _| {
            exited.exit_code.set(Some(code));
            exited.maybe_close();
        });
        let failed = state.clone();
        // A process that never started (no such command) never exits.
        proc.once_error(move |error| {
            if !failed.error.emit(error) {
                rt::tick::uncaught(error);
            }
        });
        // Never detached: a link that drops ends the process with `exit` (null, SIGHUP).
        Self { proc, state }
    }
}
impl SearchProcess for SearchProcessAdapter {
    fn stdout(&self) -> Readable {
        self.proc.stdout()
    }
    fn stderr(&self) -> Readable {
        self.proc.stderr()
    }
    fn kill(&self) -> bool {
        self.proc.kill(None)
    }
    fn on_error(&self, listener: Box<dyn Fn(&Error)>) -> Subscription {
        self.state.error.on(listener)
    }
    fn on_close(&self, listener: Box<dyn Fn(Option<i64>)>) -> Subscription {
        self.state.close.on(move |code| listener(*code))
    }
}

/// A [`BoxProcess`] shaped like the `ChildProcess` parts `search.rs` uses: `close` fires once the process exited AND both its output
/// streams ended (a box sends `exit` after all output, but the stream ends can arrive a tick later).
pub fn as_search_process(proc: Rc<dyn BoxProcess>) -> Rc<dyn SearchProcess> {
    Rc::new(SearchProcessAdapter::new(proc))
}

/// A [`SearchSpawn`] that runs in the box (`cwd` is a host path). Windows boxes print `/` separators too.
pub fn box_search_spawn(fs: &BoxProjectFs) -> SearchSpawn {
    let fs = fs.clone();
    let windows = fs.connection.sys().os == BoxOs::Win32 || matches!(fs.connection.paths(), BoxPathMap::WindowsPrefix { .. });
    Rc::new(move |command, args, cwd| {
        let args = if windows && command == "rg" { ["--path-separator".to_owned(), "/".to_owned()].into_iter().chain(args).collect() } else { args };
        let proc = fs.exec(BoxExecOptions { command: command.to_owned(), args, cwd: Some(cwd.to_owned()), ..Default::default() })?;
        // Like the host's `stdio: "ignore"`: the listers and rg never read stdin.
        proc.stdin().end();
        Ok(as_search_process(proc))
    })
}

/// How a [`run_box_command`] ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxCommandResult {
    pub code: Option<i64>,
    pub stdout: Bytes,
    /// At most 8 KiB.
    pub stderr: String,
    /// Output went past `max_stdout_bytes` (the process was killed).
    pub overflow: bool,
    pub timed_out: bool,
}

/// What [`run_box_command`] runs.
#[derive(Clone, Default)]
pub struct BoxCommandOptions {
    pub command: String,
    pub args: Vec<String>,
    /// A host path.
    pub cwd: Option<String>,
    pub env: Option<IndexMap<String, String>>,
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<i64>,
    /// Default 32 MiB.
    pub max_stdout_bytes: Option<usize>,
}

/// Run one command in the box to completion, collecting stdout (bounded) and the start of stderr. A spawn failure is an `Err`; a
/// non-zero exit is not, nor is a process killed by `signal`, `timeout_ms` or a lost link (`code` is `None`).
pub async fn run_box_command(fs: &BoxProjectFs, options: BoxCommandOptions) -> Result<BoxCommandResult> {
    if let Some(signal) = &options.signal
        && signal.aborted()
    {
        return Err(signal.reason().unwrap_or_else(abort_error));
    }
    let proc = fs.exec(BoxExecOptions { command: options.command, args: options.args, cwd: options.cwd, env: options.env, ..Default::default() })?;
    let child = as_search_process(proc.clone());
    let stdin = proc.stdin();
    let max = options.max_stdout_bytes.unwrap_or(32 * 1024 * 1024);
    let output = Rc::new(CommandOutput::default());
    let settled: Deferred<Result<BoxCommandResult>> = Deferred::new();
    // The process, until the command settled.
    let running = Rc::new(RefCell::new(Some(proc)));
    let kill = {
        let running = running.clone();
        Rc::new(move || {
            let proc = running.borrow().clone();
            if let Some(proc) = proc {
                proc.kill(None);
            }
        })
    };
    let timer = options.timeout_ms.filter(|ms| *ms != 0).map(|ms| {
        let (output, kill) = (output.clone(), kill.clone());
        set_timeout(ms, move || {
            output.timed_out.set(true);
            kill();
        })
    });
    let abort = options.signal.map(|signal| {
        let kill = kill.clone();
        let id = signal.on_abort(move |_| kill());
        (signal, id)
    });
    let cleanup = Rc::new(move || {
        if let Some(timer) = &timer {
            timer.clear();
        }
        if let Some((signal, id)) = &abort {
            signal.off(*id);
        }
    });
    let out = output.clone();
    child.stdout().on_data(move |chunk| {
        if out.overflow.get() {
            return;
        }
        out.size.set(out.size.get() + chunk.len());
        if out.size.get() > max {
            out.overflow.set(true);
            kill();
            return;
        }
        out.chunks.borrow_mut().push(chunk.clone());
    });
    child.stderr().set_encoding_utf8();
    let out = output.clone();
    child.stderr().on_text(move |chunk| {
        let mut stderr = out.stderr.borrow_mut();
        if str16::len(&stderr) < 8192 {
            stderr.push_str(chunk);
        }
    });
    let (failed, clean, ended) = (settled.clone(), cleanup.clone(), running.clone());
    child.on_error(Box::new(move |error| {
        if failed.is_settled() {
            return;
        }
        clean();
        ended.borrow_mut().take();
        failed.reject(error.clone());
    }));
    let closed = settled.clone();
    child.on_close(Box::new(move |code| {
        if closed.is_settled() {
            return;
        }
        cleanup();
        running.take();
        closed.resolve(Ok(BoxCommandResult {
            code,
            stdout: output.chunks.borrow().concat().into(),
            stderr: str16::slice(&output.stderr.borrow(), 0, 8192).into_owned(),
            overflow: output.overflow.get(),
            timed_out: output.timed_out.get(),
        }));
    }));
    stdin.end();
    settled.promise().await
}

/// What [`run_box_command`] collects.
#[derive(Default)]
struct CommandOutput {
    chunks: RefCell<Vec<Bytes>>,
    size: Cell<usize>,
    stderr: RefCell<String>,
    overflow: Cell<bool>,
    timed_out: Cell<bool>,
}

// Which tools the box has

/// Which tools a box has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxTools {
    pub rg: bool,
    pub git: bool,
    /// libarchive's bsdtar (macOS and Windows ship it as `tar`), or `None`.
    pub bsdtar: Option<String>,
    /// GNU tar, as `tar` (Linux).
    pub gnu_tar: bool,
    pub zip: bool,
    /// `7z`, `7zz` or `7za`, or `None`.
    pub seven_zip: Option<String>,
}

/// The tools the box has, probed once per link (misses re-probed after 30 s). A probe that was cut off is an `Err` and is not kept.
pub async fn box_tools(fs: &BoxProjectFs) -> Result<BoxTools> {
    match PROBES.with_borrow(|probes| probes.iter().find(|(link, _)| is_link(link, &fs.connection)).map(|(_, slot)| slot.clone())) {
        Some(ProbeSlot::Probing(probe)) => return probe.await,
        Some(ProbeSlot::Found { tools, at }) if complete(&tools) || now_ms() - at < NEGATIVE_TTL_MS => return Ok(tools),
        _ => {}
    }
    let probing = fs.clone();
    let probe = rt::spawn(async move {
        let probed = probe_tools(&probing).await;
        set_probe(&probing.connection, probed.as_ref().ok().map(|tools| ProbeSlot::Found { tools: tools.clone(), at: now_ms() }));
        probed
    });
    if !probe.is_settled() {
        set_probe(&fs.connection, Some(ProbeSlot::Probing(probe.clone())));
    }
    probe.await
}

const POSIX_PROBE: &str = r#"for t in rg git bsdtar tar zip 7z 7zz 7za; do command -v "$t" >/dev/null 2>&1 && echo "$t"; done; exit 0"#;
const WINDOWS_PROBE: &str = "foreach ($t in @('rg','git','bsdtar','tar','zip','7z','7zz','7za')) \
    { if (Get-Command $t -CommandType Application -ErrorAction SilentlyContinue) { $t } }";

/// A box whose probe found everything is not asked again; a miss is trusted this long (a tool installed later is picked up).
const NEGATIVE_TTL_MS: i64 = 30_000;

#[derive(Clone)]
enum ProbeSlot {
    Found { tools: BoxTools, at: i64 },
    Probing(Promise<Result<BoxTools>>),
}

type Probe = (Weak<dyn BoxConnection>, ProbeSlot);

thread_local! {
    /// TS's `WeakMap` by connection.
    static PROBES: RefCell<Vec<Probe>> = const { RefCell::new(Vec::new()) };
}

fn is_link(link: &Weak<dyn BoxConnection>, connection: &Rc<dyn BoxConnection>) -> bool {
    std::ptr::addr_eq(link.as_ptr(), Rc::as_ptr(connection))
}

/// `probes.set(connection, slot)`, or `delete` with `None`.
fn set_probe(connection: &Rc<dyn BoxConnection>, slot: Option<ProbeSlot>) {
    let gone: Vec<Probe> = PROBES.with_borrow_mut(|probes| {
        let gone = probes.extract_if(.., |(link, _)| is_link(link, connection) || link.strong_count() == 0).collect();
        probes.extend(slot.map(|slot| (Rc::downgrade(connection), slot)));
        gone
    });
    drop(gone);
}

fn complete(tools: &BoxTools) -> bool {
    tools.rg && tools.git && tools.bsdtar.is_some() && tools.seven_zip.is_some()
}

async fn probe_tools(fs: &BoxProjectFs) -> Result<BoxTools> {
    let os = fs.connection.sys().os;
    let (command, args): (&str, &[&str]) = match os {
        BoxOs::Win32 => ("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", WINDOWS_PROBE]),
        _ => ("/bin/sh", &["-c", POSIX_PROBE]),
    };
    let result = run_box_command(
        fs,
        BoxCommandOptions {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout_ms: Some(15_000),
            max_stdout_bytes: Some(64 * 1024),
            ..Default::default()
        },
    )
    .await?;
    // Its output says nothing about the tools it did not get to.
    if result.code.is_none() || result.timed_out {
        return Err(if fs.connection.connected() {
            Error::new("The tools of the project's box could not be listed. Try again.")
        } else {
            fs.not_connected().into()
        });
    }
    let stdout = rt::stream::text(&result.stdout);
    let found: HashSet<&str> = stdout.split('\n').map(str16::trim).filter(|line| !line.is_empty()).collect();
    let bsdtar = if found.contains("bsdtar") {
        Some("bsdtar")
    } else if os != BoxOs::Linux && found.contains("tar") {
        // GNU tar (Linux) writes no zip; the `tar` of macOS and Windows is bsdtar.
        Some("tar")
    } else {
        None
    };
    let seven_zip = ["7z", "7zz", "7za"].into_iter().find(|bin| found.contains(bin));
    Ok(BoxTools {
        rg: found.contains("rg"),
        git: found.contains("git"),
        bsdtar: bsdtar.map(str::to_owned),
        gnu_tar: os == BoxOs::Linux && found.contains("tar"),
        zip: found.contains("zip"),
        seven_zip: seven_zip.map(str::to_owned),
    })
}
