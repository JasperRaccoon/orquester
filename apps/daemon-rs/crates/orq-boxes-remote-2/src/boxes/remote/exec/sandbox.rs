//! Port of apps/daemon/src/boxes/remote/exec/sandbox.ts
//!
//! Workflow `shell` and `code` blocks in box projects.
//!
//! [`create_box_aware_sandbox_runner`] wraps the host's `SandboxRunner` (workflows/sandbox/sandbox.rs) and keeps its contract: a
//! request whose project lives in a box runs THERE, everything else goes to the host runner untouched. For a box attempt:
//!
//! - The work is a DETACHED `orq-agent` process (procId `wf-<uuid>`), so it survives a daemon restart in the box's process table, not
//!   through the host's `/proc` re-adoption. After a restart `wait()` reattaches with `attach(proc_id, offset)` from the last byte it
//!   recorded.
//! - The attempt directory stays ON THE HOST, laid out as the host runner lays it out where the executors read it:
//!   `stdout.log`/`stderr.log` (capped the same way, redacted at read time as always), `result.json`, `exit.json`, `handle.json`, plus
//!   `box.json` ({boxId, procId, nonce, offsets}) written BEFORE the process starts (persist before the side effect).
//! - Secrets reach the box only through env (shell blocks, by the user's choice) and stdin: a code block's input, secrets included,
//!   and its module source go over stdin to `box-code-host.mjs`, which writes nothing in the box; its result comes back as a
//!   nonce-tagged last line of stdout that is cut out of the kept log.
//! - The deadline and cancel are enforced from here (SIGTERM, SIGKILL after the same grace as the host runner); a box that stays away
//!   past the deadline is given up as interrupted, and its process killed when the box returns.
//! - Env: the box's own, the block's env, the workflow ids and launch marker, and the tooling contribution (git uses the box user's
//!   config and `orq-agent`'s `SSH_AUTH_SOCK`). Never the host's env.
use crate::boxes::remote::exec::env::{box_tooling_env, tooling_for};
use crate::boxes::remote::exec::run::{is_link_lost, wait_spawned};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_support_2::agent_host::support::leftover_processes::AGENT_LAUNCH_ENV_VAR;
use orq_api_5::api_pkg::{BoxDetachSpec, BoxNoParams, BoxProcReleaseParams, BoxProcSignalParams, WORKFLOW_LIMITS, box_methods, host_to_box_path};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxExit, BoxHub, BoxProcess, BoxProcessExt, BoxRegistry, BoxRequestOptions, BoxToolingProvisioner,
    ProjectLocation,
};
use orq_config_3::config_pkg::{ShellKind, append_node_require_option};
use orq_html_preview_1::workflows::sandbox::sandbox::{DetailedSandboxRunner, SandboxExitDetail, clamp_memory_mb, parse_result};
use orq_workflows_1::workflows::clock::real_clock;
use orq_workflows_1::workflows::contracts::{
    Clock, ClockTimer, SandboxExit, SandboxHandle, SandboxKind, SandboxRunner, SandboxSpawnRequest, SandboxWaitOptions, WorkflowLogger,
};
use rt::date::now_iso;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::json::{self, Value};
use rt::path::join;
use rt::process::{self, SIGKILL, SIGTERM, Signal};
use rt::stream::{Bytes, FinishedOptions, finished_with};
use rt::{Deferred, Error, Promise, Result, base64, buffer, crypto, num};
use serde::Serialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// SIGTERM → SIGKILL grace, as the host runner's.
const KILL_GRACE_MS: i64 = 5_000;
/// How far past the deadline + grace a box that stays away is given up.
const DEADLINE_BACKSTOP_MS: i64 = 10_000;
/// The box keeps this much output for a reattach while the daemon is away.
const DETACH_BUFFER_BYTES: i64 = 8 * 1024 * 1024;
/// `handle.json` starttime of a box attempt: never a host process identity.
const BOX_SANDBOX_STARTTIME: i64 = -1;
const STATE_FILE: &str = "box.json";

static CODE_HOST_PATH: LazyLock<String> = LazyLock::new(|| rt::assets::path("boxes/remote/exec/box-code-host.mjs"));
fn box_code_host_source() -> Result<String> {
    thread_local! {
        static SOURCE: RefCell<Option<String>> = const { RefCell::new(None) };
    }
    if let Some(source) = SOURCE.with_borrow(Clone::clone) {
        return Ok(source);
    }
    let source = fs::sync::read_file_to_string(&CODE_HOST_PATH)?;
    SOURCE.set(Some(source.clone()));
    Ok(source)
}

/// What [`create_box_aware_sandbox_runner`] uses: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxSandboxDeps {
    /// `locate`, `get`, `require_connected` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// `contribution` is used.
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    /// Default: [`real_clock`].
    pub clock: Option<Rc<dyn Clock>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}
impl BoxSandboxDeps {
    /// The required ones; every other field is `None`.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>) -> Self {
        Self { registry, hub, tooling: None, clock: None, logger: None }
    }
}

/// What `box.json` records about a box attempt (host-side; nothing secret).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BoxAttemptState {
    version: i64,
    box_id: String,
    proc_id: String,
    kind: SandboxKind,
    /// Code: tags the result line; `None` for shell.
    nonce: Option<String>,
    /// Output offset to reattach from: the first byte that is neither in a log nor done with.
    resume_offset: i64,
    /// Stderr bytes from `resume_offset` on that are already in the log (stdout before them is held).
    stderr_ahead: i64,
    stdout_written: i64,
    stderr_written: i64,
    stdout_produced: i64,
    stderr_produced: i64,
    stdout_capped: bool,
    stderr_capped: bool,
    /// Whether the process was given its stdin (which is kept nowhere); absent in older records: taken as given.
    #[serde(skip_serializing_if = "Option::is_none")]
    input_sent: Option<bool>,
    /// Set when the daemon gave the attempt up; its process is killed when the box returns.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    abandoned: bool,
}

async fn write_json_atomic(path: &str, value: &impl Serialize) -> Result<()> {
    write_json_atomic_raw(path, json::stringify(value)).await
}

async fn write_json_atomic_raw(path: &str, json: String) -> Result<()> {
    let tmp = format!("{path}.{}.{}.tmp", process::pid(), crypto::random_uuid());
    fs::write_file_with(&tmp, json, WriteFileOptions::new().mode(0o600)).await?;
    fs::rename(&tmp, path).await
}

fn read_state(attempt_dir: &str) -> Option<BoxAttemptState> {
    let value = json::parse(&fs::sync::read_file_to_string(&join(&[attempt_dir, STATE_FILE])).ok()?).ok()?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let count = |key: &str| value.get(key).map_or(0, |count| num::number_value(count) as i64);
    let is_true = |key: &str| value.get(key) == Some(&Value::Bool(true));
    if value.get("version").and_then(json::num) != Some(1.0) {
        return None;
    }
    Some(BoxAttemptState {
        version: 1,
        box_id: text("boxId")?,
        proc_id: text("procId")?,
        kind: if text("kind").as_deref() == Some("code") { SandboxKind::Code } else { SandboxKind::Shell },
        nonce: text("nonce"),
        resume_offset: count("resumeOffset"),
        stderr_ahead: count("stderrAhead"),
        stdout_written: count("stdoutWritten"),
        stderr_written: count("stderrWritten"),
        stdout_produced: count("stdoutProduced"),
        stderr_produced: count("stderrProduced"),
        stdout_capped: is_true("stdoutCapped"),
        stderr_capped: is_true("stderrCapped"),
        input_sent: value.get("inputSent").and_then(Value::as_bool),
        abandoned: is_true("abandoned"),
    })
}

/// A log file capped like the host runner's sinks (one notice line, then everything dropped).
struct CappedLog {
    path: String,
    label: &'static str,
    max_bytes: i64,
    written: Cell<i64>,
    produced: Cell<i64>,
    capped: Cell<bool>,
}
impl CappedLog {
    /// The bytes to append for `chunk` (counts updated); empty once capped.
    fn take(&self, chunk: Bytes) -> Bytes {
        let length = chunk.len() as i64;
        self.produced.set(self.produced.get() + length);
        if self.capped.get() || chunk.is_empty() {
            return Bytes::new();
        }
        let room = self.max_bytes - self.written.get();
        if length <= room {
            self.written.set(self.written.get() + length);
            return chunk;
        }
        // Cut at a UTF-8 boundary so the notice never lands inside a character.
        let mut cut = room.max(0) as usize;
        while cut > 0 && chunk[cut] & 0xc0 == 0x80 {
            cut -= 1;
        }
        let notice = format!("\n[orquester] {} passed {} bytes; the rest of it was dropped.\n", self.label, self.max_bytes);
        self.written.set(self.written.get() + (cut + notice.len()) as i64);
        self.capped.set(true);
        [&chunk[..cut], notice.as_bytes()].concat().into()
    }

    async fn append(&self, bytes: Bytes) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        fs::append_file_with(&self.path, bytes, WriteFileOptions::new().mode(0o600)).await
    }

    /// A diagnostic line (not counted as the work's output).
    async fn note(&self, line: &str) -> Result<()> {
        let bytes = format!("[orquester] {line}\n");
        self.written.set(self.written.get() + bytes.len() as i64);
        fs::append_file_with(&self.path, bytes, WriteFileOptions::new().mode(0o600)).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterPhase {
    Scan,
    Payload,
    Done,
}

/// Cuts the code host's result line (`\x1eORQ-RESULT:<nonce>:<base64>\n`) out of stdout. Bytes that may start the marker are held
/// until they can be told apart; [`Self::held`] says how many, so the persisted reattach offset never skips them.
pub struct ResultLineFilter {
    marker: Vec<u8>,
    max_payload_bytes: usize,
    pending: Vec<u8>,
    phase: FilterPhase,
    payload: Vec<u8>,
    /// Counted past the cap too, when nothing more is kept.
    payload_bytes: usize,
    /// The result JSON, once its line is complete.
    pub result: Option<String>,
}
impl ResultLineFilter {
    pub fn new(nonce: &str, max_payload_bytes: usize) -> Self {
        Self {
            marker: format!("\x1eORQ-RESULT:{nonce}:").into_bytes(),
            max_payload_bytes,
            pending: Vec::new(),
            phase: FilterPhase::Scan,
            payload: Vec::new(),
            payload_bytes: 0,
            result: None,
        }
    }
    /// How many of the bytes pushed are neither in the log nor done with.
    pub fn held(&self) -> usize {
        self.pending.len() + if self.phase == FilterPhase::Payload { self.marker.len() + self.payload_bytes } else { 0 }
    }
    /// The bytes of `chunk` that belong in the log.
    pub fn push(&mut self, chunk: &[u8]) -> Bytes {
        let mut held = std::mem::take(&mut self.pending);
        held.extend_from_slice(chunk);
        let mut data = held.as_slice();
        let mut out = Vec::new();
        while !data.is_empty() {
            match self.phase {
                FilterPhase::Scan => {
                    if let Some(at) = buffer::index_of(data, &self.marker, 0) {
                        out.extend_from_slice(&data[..at]);
                        data = &data[at + self.marker.len()..];
                        self.phase = FilterPhase::Payload;
                        continue;
                    }
                    let (kept, pending) = data.split_at(data.len() - self.partial_marker_suffix(data));
                    out.extend_from_slice(kept);
                    self.pending = pending.to_vec();
                    break;
                }
                FilterPhase::Payload => {
                    let newline = data.iter().position(|byte| *byte == b'\n');
                    let part = &data[..newline.unwrap_or(data.len())];
                    if self.payload_bytes + part.len() <= self.max_payload_bytes {
                        self.payload.extend_from_slice(part);
                    }
                    self.payload_bytes += part.len();
                    let Some(newline) = newline else { break };
                    self.complete();
                    data = &data[newline + 1..];
                }
                FilterPhase::Done => {
                    out.extend_from_slice(data);
                    break;
                }
            }
        }
        out.into()
    }
    /// End of stream: what is still held goes to the log; a result line cut short is still read.
    pub fn flush(&mut self) -> Bytes {
        if self.phase == FilterPhase::Payload {
            self.complete();
        }
        std::mem::take(&mut self.pending).into()
    }

    fn complete(&mut self) {
        self.phase = FilterPhase::Done;
        let failed = |message: &str| json::stringify(&json!({ "ok": false, "error": { "message": message } }));
        self.result = Some(if self.payload_bytes > self.max_payload_bytes {
            failed("The code block's result was too large to keep.")
        } else {
            let json = buffer::to_utf8(&base64::decode(&self.payload));
            if json::parse(&json).is_ok() { json } else { failed("The code block's result could not be read.") }
        });
    }

    /// Length of the longest tail of `data` that is a proper prefix of the marker.
    fn partial_marker_suffix(&self, data: &[u8]) -> usize {
        (1..=data.len().min(self.marker.len() - 1)).rev().find(|k| data.ends_with(&self.marker[..*k])).unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminateReason {
    Timeout,
    Cancel,
}

/// `(stdout, stderr)`: how many bytes each log holds now.
type LogListener = Rc<dyn Fn(i64, i64)>;

/// One box attempt the daemon is tracking (from its spawn, or adopted after a restart).
struct BoxAttempt {
    attempt_dir: String,
    state: RefCell<BoxAttemptState>,
    /// Told of an attempt given up while its box was away: its process is owed a SIGKILL and a release.
    runner: Weak<BoxRunner>,
    hub: Rc<dyn BoxHub>,
    logger: Option<Rc<dyn WorkflowLogger>>,
    proc: RefCell<Option<Rc<dyn BoxProcess>>>,
    /// Bytes consumed from the stream in this daemon run (held bytes included).
    offset: Cell<i64>,
    finished_detail: RefCell<Option<SandboxExitDetail>>,
    timed_out: Cell<bool>,
    cancelled: Cell<bool>,
    /// A SIGTERM/SIGKILL owed to the process once the box is reachable again.
    owed_signal: Cell<Option<Signal>>,
    stdout: CappedLog,
    stderr: CappedLog,
    filter: Option<RefCell<ResultLineFilter>>,
    /// The process's stdin, held until its stream is followed for the first time; `None` once sent, and after a restart.
    input: RefCell<Option<String>>,
    /// Offset of the first stdout byte the filter holds; `None` while it holds none.
    held_start: Cell<Option<i64>>,
    /// Stderr bytes consumed since `held_start`.
    stderr_since_held: Cell<i64>,
    /// Stderr bytes still to come that an earlier daemon run already logged.
    stderr_replay: Cell<i64>,
    queue: RefCell<Promise<()>>,
    result_written: Cell<bool>,
    exit_status: RefCell<Option<BoxExit>>,
    /// Its exec or an attach awaits the box's answer: a reconnect opens no second stream meanwhile.
    opening: Cell<bool>,
    finishing: Cell<bool>,
    log_listeners: RefCell<Vec<LogListener>>,
    grace_timer: RefCell<Option<ClockTimer>>,
    done: Deferred<SandboxExitDetail>,
}
impl BoxAttempt {
    fn new(attempt_dir: &str, state: BoxAttemptState, runner: &Rc<BoxRunner>) -> Rc<Self> {
        let log = |label: &'static str, written: i64, produced: i64, capped: bool| CappedLog {
            path: join(&[attempt_dir, &format!("{label}.log")]),
            label,
            max_bytes: WORKFLOW_LIMITS.max_log_bytes as i64,
            written: Cell::new(written),
            produced: Cell::new(produced),
            capped: Cell::new(capped),
        };
        // The payload is base64 of at most max_output_bytes of JSON, plus room for an error result.
        let max_payload_bytes = (WORKFLOW_LIMITS.max_output_bytes * 4).div_ceil(3) + 4096;
        Rc::new(Self {
            attempt_dir: attempt_dir.to_owned(),
            runner: Rc::downgrade(runner),
            hub: runner.deps.hub.clone(),
            logger: runner.deps.logger.clone(),
            proc: RefCell::default(),
            offset: Cell::new(state.resume_offset),
            finished_detail: RefCell::default(),
            timed_out: Cell::default(),
            cancelled: Cell::default(),
            owed_signal: Cell::default(),
            stdout: log("stdout", state.stdout_written, state.stdout_produced, state.stdout_capped),
            stderr: log("stderr", state.stderr_written, state.stderr_produced, state.stderr_capped),
            filter: state.nonce.as_deref().filter(|nonce| !nonce.is_empty()).map(|nonce| RefCell::new(ResultLineFilter::new(nonce, max_payload_bytes))),
            input: RefCell::default(),
            held_start: Cell::default(),
            stderr_since_held: Cell::default(),
            stderr_replay: Cell::new(state.stderr_ahead),
            queue: RefCell::new(Promise::resolved(())),
            result_written: Cell::default(),
            exit_status: RefCell::default(),
            opening: Cell::default(),
            finishing: Cell::default(),
            log_listeners: RefCell::default(),
            grace_timer: RefCell::default(),
            done: Deferred::new(),
            state: RefCell::new(state),
        })
    }

    fn finished(&self) -> bool {
        self.finished_detail.borrow().is_some()
    }
    fn box_id(&self) -> String {
        self.state.borrow().box_id.clone()
    }
    fn proc_id(&self) -> String {
        self.state.borrow().proc_id.clone()
    }
    fn at(&self, name: &str) -> String {
        join(&[&self.attempt_dir, name])
    }
    fn warn(&self, message: &str, error: String) {
        if let Some(logger) = &self.logger {
            logger.warn(message, json!({ "attemptDir": self.attempt_dir, "error": error }));
        }
    }

    fn connection(&self) -> Option<Rc<dyn BoxConnection>> {
        self.hub.get(&self.box_id()).filter(|connection| connection.connected())
    }

    /// `this.proc === proc`.
    fn runs(&self, proc: &Weak<dyn BoxProcess>) -> bool {
        self.proc.borrow().as_ref().is_some_and(|own| std::ptr::addr_eq(Rc::as_ptr(own), proc.as_ptr()))
    }
    fn set_proc(&self, proc: Option<Rc<dyn BoxProcess>>) {
        let before = self.proc.replace(proc);
        drop(before);
    }

    /// Consume a live stream (`start_offset` = the stream's first byte).
    fn pump(self: &Rc<Self>, proc: &Rc<dyn BoxProcess>, start_offset: i64) {
        self.set_proc(Some(proc.clone()));
        let lost = start_offset - self.offset.get();
        if lost > 0 {
            self.stderr_replay.set((self.stderr_replay.get() - lost).max(0));
            let this = self.clone();
            self.enqueue(async move { this.stderr.note(&format!("{lost} bytes of output were lost while the daemon was away.")).await });
        }
        self.offset.set(start_offset);
        // The process holds its listeners, and the attempt the process.
        let weak = || (Rc::downgrade(self), Rc::downgrade(proc));
        let (stdout, stderr) = (proc.stdout(), proc.stderr());
        for (stream, which) in [(&stdout, OutputStream::Stdout), (&stderr, OutputStream::Stderr)] {
            let (me, own) = weak();
            stream.on_data(move |chunk| {
                if let Some(this) = me.upgrade().filter(|this| this.runs(&own)) {
                    this.consume(which, chunk);
                }
            });
        }
        proc.stdin().on_error(|_| ());
        let ended = [&stdout, &stderr].map(|stream| finished_with(stream, FinishedOptions { writable: Some(false), ..Default::default() }));
        let streams_done = rt::spawn(async move {
            for stream in ended {
                let _ = stream.await;
            }
        });
        let (me, own) = weak();
        proc.on_exit(move |code, signal| {
            let Some(this) = me.upgrade().filter(|this| this.runs(&own)) else { return };
            this.exit_status.replace(Some(BoxExit { code, signal: signal.map(str::to_owned) }));
            let streams_done = streams_done.clone();
            rt::spawn(async move {
                streams_done.await;
                this.finish().await;
            })
            .detach();
        });
        let (me, own) = weak();
        proc.on_detached(move || {
            if let Some(this) = me.upgrade().filter(|this| this.runs(&own)) {
                this.set_proc(None);
            }
        });
        let (me, own) = weak();
        proc.on_error(move |error| {
            let Some(this) = me.upgrade().filter(|this| this.runs(&own)) else { return };
            this.set_proc(None);
            this.warn("box sandbox stream failed", error.message().to_owned());
            this.reattach();
        });
        self.send_input(proc);
        if let Some(signal) = self.owed_signal.get() {
            self.signal(signal);
        }
    }

    /// Give the process its stdin, once `box.json` says so: a restart after that never takes it for unsent.
    fn send_input(self: &Rc<Self>, proc: &Rc<dyn BoxProcess>) {
        if self.input.borrow().is_none() {
            return;
        }
        let (this, proc) = (self.clone(), proc.clone());
        self.enqueue(async move {
            let own = Rc::downgrade(&proc);
            if this.input.borrow().is_none() || !this.runs(&own) {
                return Ok(());
            }
            this.state.borrow_mut().input_sent = Some(true);
            let saved = this.save_state().await;
            // (A stream that ended meanwhile leaves the input for the next one.)
            if this.runs(&own) {
                match this.input.take() {
                    Some(input) if !input.is_empty() => proc.stdin().end_with(input),
                    Some(_) => proc.stdin().end(),
                    None => {}
                }
            }
            saved
        });
    }

    fn consume(self: &Rc<Self>, which: OutputStream, chunk: &Bytes) {
        self.offset.set(self.offset.get() + chunk.len() as i64);
        let length = chunk.len() as i64;
        let kept = match (&self.filter, which) {
            (_, OutputStream::Stderr) => {
                let replayed = self.stderr_replay.get().min(length);
                self.stderr_replay.set(self.stderr_replay.get() - replayed);
                if self.held_start.get().is_some() {
                    self.stderr_since_held.set(self.stderr_since_held.get() + length);
                }
                chunk.slice(replayed as usize..)
            }
            (Some(filter), OutputStream::Stdout) => {
                let mut filter = filter.borrow_mut();
                let kept = filter.push(chunk);
                let held = filter.held() as i64;
                // Held bytes that began in an earlier chunk keep their start: stderr may lie between them.
                if held <= length {
                    self.held_start.set((held > 0).then(|| self.offset.get() - held));
                    self.stderr_since_held.set(0);
                }
                kept
            }
            (None, OutputStream::Stdout) => chunk.clone(),
        };
        let resume_offset = self.held_start.get().unwrap_or(self.offset.get());
        let stderr_ahead = self.stderr_since_held.get() + self.stderr_replay.get();
        let bytes = self.log(which).take(kept);
        let result = self.result();
        let this = self.clone();
        self.enqueue(async move {
            this.log(which).append(bytes).await?;
            // The result is on disk before the offset moves past its line: a restart then finds it.
            this.write_result(result).await?;
            {
                let mut state = this.state.borrow_mut();
                state.resume_offset = resume_offset;
                state.stderr_ahead = stderr_ahead;
            }
            this.save_state().await?;
            this.report_logs();
            Ok(())
        });
    }
    fn log(&self, which: OutputStream) -> &CappedLog {
        if which == OutputStream::Stdout { &self.stdout } else { &self.stderr }
    }
    fn result(&self) -> Option<String> {
        self.filter.as_ref().and_then(|filter| filter.borrow().result.clone())
    }
    /// Keeps the result, once.
    async fn write_result(&self, result: Option<String>) -> Result<()> {
        if let Some(result) = result.filter(|_| !self.result_written.get()) {
            write_json_atomic_raw(&self.at("result.json"), result).await?;
            self.result_written.set(true);
        }
        Ok(())
    }

    fn enqueue(self: &Rc<Self>, task: impl Future<Output = Result<()>> + 'static) {
        let (this, before) = (self.clone(), self.drain());
        let queued = rt::spawn(async move {
            before.await;
            if let Err(error) = task.await {
                this.warn("box sandbox log write failed", error.to_string());
            }
        });
        self.queue.replace(queued);
    }

    fn drain(&self) -> Promise<()> {
        self.queue.borrow().clone()
    }

    async fn save_state(&self) -> Result<()> {
        let state = {
            let mut state = self.state.borrow_mut();
            state.stdout_written = self.stdout.written.get();
            state.stderr_written = self.stderr.written.get();
            state.stdout_produced = self.stdout.produced.get();
            state.stderr_produced = self.stderr.produced.get();
            state.stdout_capped = self.stdout.capped.get();
            state.stderr_capped = self.stderr.capped.get();
            state.clone()
        };
        write_json_atomic(&self.at(STATE_FILE), &state).await
    }

    fn report_logs(&self) {
        let listeners = self.log_listeners.borrow().clone();
        for listener in listeners {
            listener(self.stdout.written.get(), self.stderr.written.get());
        }
    }

    /// Signal the process now, or as soon as the box is reachable.
    fn signal(self: &Rc<Self>, signal: Signal) {
        if self.finished() {
            return;
        }
        let proc = self.proc.borrow().clone();
        if let Some(proc) = proc {
            self.owed_signal.set(None);
            proc.kill(Some(signal));
            return;
        }
        let Some(connection) = self.connection() else {
            self.owed_signal.set(Some(signal));
            return;
        };
        self.owed_signal.set(None);
        let this = self.clone();
        rt::spawn(async move {
            let params = BoxProcSignalParams { proc_id: this.proc_id(), signal: signal.name().to_owned() };
            if connection.request(box_methods::ProcSignal, params, BoxRequestOptions::default()).await.is_err() {
                this.owed_signal.set(Some(signal));
            }
        })
        .detach();
    }

    /// SIGTERM, then SIGKILL after the grace (the host runner's cancel and timeout).
    fn terminate(self: &Rc<Self>, reason: TerminateReason, clock: &Rc<dyn Clock>) {
        if self.finished() {
            return;
        }
        match reason {
            TerminateReason::Timeout => self.timed_out.set(true),
            TerminateReason::Cancel => self.cancelled.set(true),
        }
        self.signal(SIGTERM);
        if self.grace_timer.borrow().is_some() {
            return;
        }
        let this = self.clone();
        let timer = clock.set_timeout(
            Box::new(move || {
                if !this.finished() {
                    this.signal(SIGKILL);
                }
            }),
            KILL_GRACE_MS,
        );
        self.grace_timer.replace(Some(timer));
    }

    /// Re-establish the stream after a reconnect or a restart.
    fn reattach(self: &Rc<Self>) {
        if self.finished() || self.proc.borrow().is_some() || self.opening.get() {
            return;
        }
        let Some(connection) = self.connection() else { return };
        self.opening.set(true);
        let this = self.clone();
        rt::spawn(async move {
            let mut link_lost = false;
            match this.reattach_to(&connection).await {
                // Over since the stream is followed: another reattach may run by now.
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => {
                    link_lost = is_link_lost(&error);
                    this.warn("box sandbox reattach failed", error.to_string());
                }
            }
            this.opening.set(false);
            // A link that is already back announced itself while this one was failing.
            if link_lost {
                this.reattach();
            }
        })
        .detach();
    }
    /// True once the stream is followed again.
    async fn reattach_to(self: &Rc<Self>, connection: &Rc<dyn BoxConnection>) -> Result<bool> {
        let procs = connection.request(box_methods::ProcList, BoxNoParams {}, BoxRequestOptions::default()).await?;
        let proc_id = self.proc_id();
        let Some(info) = procs.into_iter().find(|entry| entry.proc_id == proc_id) else {
            // Gone from the box without a stream to tell the end: what the daemon kept is all there is.
            self.finish_lost().await;
            return Ok(false);
        };
        if self.state.borrow().abandoned {
            // Given up before (an earlier daemon run): nothing more to read; its process is reaped.
            self.on_abandoned();
            self.finish_lost().await;
            return Ok(false);
        }
        let unsent = info.running && self.input.borrow().is_none() && self.state.borrow().input_sent == Some(false);
        if unsent {
            if self.state.borrow().kind == SandboxKind::Code {
                // Its input went with the daemon run that started it, and it would wait for it until its deadline.
                self.abandon().await;
                return Ok(false);
            }
            self.input.replace(Some(String::new()));
        }
        let start = self.offset.get().max(info.buffer_start);
        let proc = connection.attach(&proc_id, start)?;
        let (this, running) = (self.clone(), proc.clone());
        let followed = wait_spawned(&*proc, move || {
            this.opening.set(false);
            this.pump(&running, start);
        });
        if let Err(error) = followed.await {
            if is_link_lost(&error) {
                return Err(error);
            }
            // The box no longer has the process: what the daemon kept is all there is.
            self.finish_lost().await;
            return Ok(false);
        }
        Ok(true)
    }
    fn on_abandoned(&self) {
        if let Some(runner) = self.runner.upgrade() {
            runner.on_abandoned(&self.box_id(), self.proc_id());
        }
    }

    /// The process ended and its streams are drained: record the end like the host runner does.
    async fn finish(self: &Rc<Self>) {
        if self.finished() || self.finishing.replace(true) {
            return;
        }
        let rest = self.filter.as_ref().map(|filter| filter.borrow_mut().flush()).unwrap_or_default();
        if !rest.is_empty() {
            let (bytes, this) = (self.stdout.take(rest), self.clone());
            self.enqueue(async move { this.stdout.append(bytes).await });
        }
        let result = self.result();
        self.drain().await;
        let status = self.exit_status.borrow().clone().unwrap_or_default();
        let exit = SandboxExitDetail {
            code: status.code,
            signal: status.signal,
            timed_out: self.timed_out.get(),
            cancelled: Some(self.cancelled.get()),
            ended_at: Some(now_iso()),
            stdout_bytes: self.stdout.written.get(),
            stderr_bytes: self.stderr.written.get(),
            stdout_capped: Some(self.stdout.capped.get()),
            stderr_capped: Some(self.stderr.capped.get()),
            ..Default::default()
        };
        let record = json!({
            "code": exit.code,
            "signal": exit.signal,
            "timedOut": exit.timed_out,
            "cancelled": exit.cancelled,
            "endedAt": exit.ended_at,
            "stdoutBytes": exit.stdout_bytes,
            "stderrBytes": exit.stderr_bytes,
            "stdoutProduced": self.stdout.produced.get(),
            "stderrProduced": self.stderr.produced.get(),
            "stdoutCapped": exit.stdout_capped,
            "stderrCapped": exit.stderr_capped,
        });
        let recorded = async {
            self.write_result(result).await?;
            {
                let mut state = self.state.borrow_mut();
                state.resume_offset = self.offset.get();
                state.stderr_ahead = 0;
            }
            let _ = self.save_state().await;
            write_json_atomic(&self.at("exit.json"), &record).await
        };
        if let Err(error) = recorded.await {
            // Its end is known all the same: whoever waits is told.
            self.warn("box sandbox exit could not be recorded", error.to_string());
        }
        if let Some(connection) = self.connection() {
            let params = BoxProcReleaseParams { proc_id: self.proc_id() };
            rt::spawn(async move { _ = connection.request(box_methods::ProcRelease, params, BoxRequestOptions::default()).await }).detach();
        }
        let detail = self.with_result(exit).await;
        self.settle(detail);
    }

    /// The process is gone and left nothing to read: interrupted, as a host runner that vanished.
    async fn finish_lost(&self) {
        if self.finished() || self.finishing.replace(true) {
            return;
        }
        self.drain().await;
        let exit = SandboxExitDetail {
            signal: Some("SIGKILL".to_owned()),
            timed_out: self.timed_out.get(),
            stdout_bytes: self.stdout.written.get(),
            stderr_bytes: self.stderr.written.get(),
            interrupted: Some(true),
            cancelled: self.cancelled.get().then_some(true),
            ..Default::default()
        };
        let detail = self.with_result(exit).await;
        self.settle(detail);
    }

    /// Give up on a box that stays away: interrupted now, its process killed when it returns.
    async fn abandon(&self) {
        if self.finished() {
            return;
        }
        self.state.borrow_mut().abandoned = true;
        let _ = self.save_state().await;
        self.on_abandoned();
        self.finish_lost().await;
    }

    async fn with_result(&self, exit: SandboxExitDetail) -> SandboxExitDetail {
        // None for a shell block, or a code block that never reported one.
        let stored = match self.result() {
            Some(result) => Some(result),
            None => fs::read_file_to_string(&self.at("result.json")).await.ok(),
        };
        SandboxExitDetail { result: parse_result(stored.and_then(|text| json::parse(&text).ok()).as_ref()), ..exit }
    }

    fn settle(&self, detail: SandboxExitDetail) {
        self.finished_detail.replace(Some(detail.clone()));
        let grace = self.grace_timer.borrow().clone();
        if let Some(grace) = grace {
            grace.cancel();
        }
        self.set_proc(None);
        self.done.resolve(detail);
    }
}

/// The attempt's env in the box (see the module doc). Fails on a name or value no process can take.
async fn box_sandbox_env(
    request: &SandboxSpawnRequest,
    connection: &Rc<dyn BoxConnection>,
    deps: &BoxSandboxDeps,
    box_id: &str,
) -> Result<IndexMap<String, String>> {
    let contribution = tooling_for(deps.tooling.as_deref(), box_id);
    let mut env = IndexMap::from([("TERM".to_owned(), "dumb".to_owned())]);
    env.extend(box_tooling_env(connection, &contribution).await?);
    for (name, value) in &request.env {
        if !rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(name) {
            return Err(Error::new(format!("Invalid environment variable name: {}", json::stringify(name))));
        }
        if value.contains('\0') {
            return Err(Error::new(format!("The environment variable {name} holds a value that cannot be passed to a process.")));
        }
        env.insert(name.clone(), value.clone());
    }
    // The block's own NODE_OPTIONS keeps the box tooling's `--require` files (never the host preload).
    if let Some(own) = request.env.get("NODE_OPTIONS") {
        let options = contribution.node_require.iter().fold(own.clone(), |options, file| append_node_require_option(Some(&options), file));
        env.insert("NODE_OPTIONS".to_owned(), options);
    }
    env.insert("ORQUESTER_WORKFLOW_RUN_ID".to_owned(), request.run_id.clone());
    env.insert("ORQUESTER_WORKFLOW_ID".to_owned(), request.workflow_id.clone());
    env.insert(AGENT_LAUNCH_ENV_VAR.to_owned(), crypto::random_uuid());
    Ok(env)
}

fn is_box_attempt(attempt_dir: &str) -> bool {
    fs::sync::exists(&join(&[attempt_dir, STATE_FILE]))
}

/// The runner's state, shared by its handle and the work it started.
struct BoxRunner {
    host: Rc<dyn DetailedSandboxRunner>,
    deps: BoxSandboxDeps,
    clock: Rc<dyn Clock>,
    attempts: RefCell<IndexMap<String, Rc<BoxAttempt>>>,
    /// Processes of attempts given up while their box was away (box id → proc ids). An abandoned attempt is settled at once, so it
    /// leaves `attempts`; its process stays here until the box is back and it is SIGKILLed, seen to exit and released, or the box is
    /// destroyed.
    abandoned: RefCell<HashMap<String, Rc<RefCell<IndexSet<String>>>>>,
    /// The reap running per box, and the boxes asked again meanwhile (a reconnect during one).
    reaping: RefCell<HashMap<String, Promise<()>>>,
    reap_again: RefCell<HashSet<String>>,
}
impl BoxRunner {
    /// SIGKILL a detached process, wait for its exit, release it. True once nothing of it is left.
    async fn kill_and_release(&self, connection: &Rc<dyn BoxConnection>, proc_id: &str) -> bool {
        let ended = async {
            let procs = connection.request(box_methods::ProcList, BoxNoParams {}, BoxRequestOptions::default()).await?;
            let Some(info) = procs.into_iter().find(|entry| entry.proc_id == proc_id) else { return Ok(true) };
            if info.running {
                // Attached at the end of its output: only its exit is wanted.
                let proc = connection.attach(proc_id, info.output_bytes)?;
                let exited: Deferred<bool> = Deferred::new();
                let (exit, detached, failed) = (exited.clone(), exited.clone(), exited.clone());
                proc.once_exit(move |_, _| _ = exit.resolve(true));
                proc.on_detached(move || _ = detached.resolve(false));
                proc.once_error(move |_| _ = failed.resolve(false));
                proc.stdout().resume();
                proc.stderr().resume();
                proc.stdin().on_error(|_| ());
                proc.kill(Some(SIGKILL));
                if !exited.promise().await {
                    return Ok(false);
                }
            }
            connection.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id: proc_id.to_owned() }, BoxRequestOptions::default()).await?;
            Ok::<_, Error>(true)
        };
        ended.await.unwrap_or_else(|error| {
            if let Some(logger) = &self.deps.logger {
                logger.warn("box sandbox could not end an abandoned attempt", json!({ "procId": proc_id, "error": error.message() }));
            }
            false
        })
    }

    /// End the abandoned processes of a connected box; what fails stays owed for its next connect. One reap per box at a time: asked
    /// again while one runs (the link dropped and came back mid-kill), it runs once more after it.
    fn reap(self: &Rc<Self>, box_id: &str) {
        if self.reaping.borrow().contains_key(box_id) {
            self.reap_again.borrow_mut().insert(box_id.to_owned());
            return;
        }
        let (this, id) = (self.clone(), box_id.to_owned());
        let run = rt::spawn(async move {
            this.reap_now(&id).await;
            rt::promise::tick().await;
            this.reaping.borrow_mut().remove(&id);
            let again = this.reap_again.borrow_mut().remove(&id);
            if again {
                this.reap(&id);
            }
        });
        self.reaping.borrow_mut().insert(box_id.to_owned(), run);
    }
    async fn reap_now(self: &Rc<Self>, box_id: &str) {
        let owed = self.abandoned.borrow().get(box_id).cloned();
        let (Some(owed), Some(connection)) = (owed, self.deps.hub.get(box_id).filter(|connection| connection.connected())) else { return };
        let proc_ids: Vec<String> = owed.borrow().iter().cloned().collect();
        let ending = proc_ids.into_iter().map(|proc_id| {
            let (this, connection, owed) = (self.clone(), connection.clone(), owed.clone());
            rt::spawn(async move {
                if this.kill_and_release(&connection, &proc_id).await {
                    owed.borrow_mut().shift_remove(&proc_id);
                }
            })
        });
        for ended in ending.collect::<Vec<_>>() {
            ended.await;
        }
        let mut abandoned = self.abandoned.borrow_mut();
        if owed.borrow().is_empty() && abandoned.get(box_id).is_some_and(|own| Rc::ptr_eq(own, &owed)) {
            abandoned.remove(box_id);
        }
    }

    fn on_abandoned(self: &Rc<Self>, box_id: &str, proc_id: String) {
        self.abandoned.borrow_mut().entry(box_id.to_owned()).or_default().borrow_mut().insert(proc_id);
        self.reap(box_id);
    }

    fn for_box(&self, box_id: &str) -> Vec<Rc<BoxAttempt>> {
        self.attempts.borrow().values().filter(|attempt| attempt.state.borrow().box_id == box_id).cloned().collect()
    }

    /// Follows an attempt until it is done.
    fn track(self: &Rc<Self>, attempt: &Rc<BoxAttempt>) {
        let attempt_dir = attempt.attempt_dir.clone();
        self.attempts.borrow_mut().insert(attempt_dir.clone(), attempt.clone());
        let (me, done) = (Rc::downgrade(self), attempt.done.promise());
        rt::spawn(async move {
            done.await;
            if let Some(this) = me.upgrade() {
                this.untrack(&attempt_dir);
            }
        })
        .detach();
    }
    fn untrack(&self, attempt_dir: &str) {
        let gone = self.attempts.borrow_mut().shift_remove(attempt_dir);
        drop(gone);
    }

    /// The in-memory attempt for a box attempt dir, adopting it from `box.json` after a restart.
    fn attempt_for(self: &Rc<Self>, attempt_dir: &str) -> Option<Rc<BoxAttempt>> {
        let known = self.attempts.borrow().get(attempt_dir).cloned();
        if known.is_some() {
            return known;
        }
        let attempt = BoxAttempt::new(attempt_dir, read_state(attempt_dir)?, self);
        self.track(&attempt);
        Some(attempt)
    }

    async fn spawn_in_box(self: &Rc<Self>, request: SandboxSpawnRequest, connection: Rc<dyn BoxConnection>, box_id: String) -> Result<SandboxHandle> {
        let attempt_dir = request.attempt_dir.clone();
        let at = |name: &str| join(&[&attempt_dir, name]);
        let remove = |names: &[&str]| {
            let removing: Vec<_> = names.iter().map(|name| at(name)).map(|path| async move { fs::rm(&path, RmOptions::FORCE).await }).collect();
            rt::promise::all(removing)
        };
        fs::mkdir(&attempt_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        // A reused directory must not hand a new wait an old ending.
        remove(&["exit.json", "result.json", "child.json", "handle.json", "runner.json", STATE_FILE]).await?;
        let env = box_sandbox_env(&request, &connection, &self.deps, &box_id).await?;
        let deadline_at = self.clock.now().get_time() + num::max(0.0, request.timeout_ms);
        let code = request.kind == SandboxKind::Code;
        let mut state = BoxAttemptState {
            version: 1,
            box_id: box_id.clone(),
            proc_id: format!("wf-{}", crypto::random_uuid()),
            kind: request.kind,
            nonce: code.then(|| base64::encode_url(crypto::random_bytes(18))),
            resume_offset: 0,
            stderr_ahead: 0,
            stdout_written: 0,
            stderr_written: 0,
            stdout_produced: 0,
            stderr_produced: 0,
            stdout_capped: false,
            stderr_capped: false,
            input_sent: Some(false),
            abandoned: false,
        };
        let [stdout_size, stderr_size] = ["stdout.log", "stderr.log"].map(|name| {
            let path = at(name);
            rt::spawn(async move { fs::stat(&path).await.map_or(0, |stats| stats.size) })
        });
        state.stdout_written = stdout_size.await;
        state.stderr_written = stderr_size.await;
        // On disk BEFORE the process exists: a restart in between finds the attempt by its procId (`handle.json` too, which a resume in
        // the `spawning` window reads; its pid is a placeholder until the box reports one, since a box attempt is never identified by a
        // host pid).
        write_json_atomic(&at(STATE_FILE), &state).await?;
        let handle = |pid: i64| SandboxHandle { pid, starttime: BOX_SANDBOX_STARTTIME, attempt_dir: attempt_dir.clone() };
        write_json_atomic(&at("handle.json"), &handle(1)).await?;

        let cwd = host_to_box_path(&connection.paths(), &request.cwd)?;
        let (command, args, input) = if code {
            let args = vec![
                format!("--max-old-space-size={}", clamp_memory_mb(request.memory_mb)),
                "--input-type=module".to_owned(),
                "-e".to_owned(),
                box_code_host_source()?,
            ];
            // Secrets and the module travel on stdin only: nothing of them is written in the box.
            let input = json::stringify(&json!({
                "nonce": state.nonce,
                "source": request.source,
                "context": request.input.unwrap_or_default(),
                "projectPath": host_to_box_path(&connection.paths(), &request.project_path)?,
                "maxOutputBytes": WORKFLOW_LIMITS.max_output_bytes,
                "deadlineAt": json::number(deadline_at),
            }));
            ("node", args, input)
        } else {
            (if request.shell == Some(ShellKind::Sh) { "sh" } else { "bash" }, vec!["-c".to_owned(), request.source], String::new())
        };

        let detach = BoxDetachSpec { proc_id: state.proc_id.clone(), buffer_bytes: Some(DETACH_BUFFER_BYTES) };
        let attempt = BoxAttempt::new(&attempt_dir, state, self);
        attempt.input.replace(Some(input));
        attempt.opening.set(true);
        self.track(&attempt);
        let spawned = async {
            let options = BoxExecOptions { command: command.to_owned(), args, cwd: Some(cwd), env: Some(env), detach: Some(detach), ..Default::default() };
            let proc = connection.exec(options)?;
            let (following, running) = (attempt.clone(), proc.clone());
            let listen = move || {
                following.opening.set(false);
                following.pump(&running, 0);
            };
            wait_spawned(&*proc, listen).await?;
            Ok::<_, Error>(proc)
        };
        let pid = match spawned.await {
            Ok(proc) => proc.pid().filter(|pid| *pid > 0),
            // It may be running in the box: the reconnect follows it, or finds it never started.
            Err(error) if is_link_lost(&error) => {
                attempt.opening.set(false);
                None
            }
            Err(error) => {
                self.untrack(&attempt_dir);
                remove(&[STATE_FILE, "handle.json"]).await?;
                return Err(match error.code() {
                    Some("ENOENT") if code => Error::new("Node.js is not installed in the box (code blocks run with `node` there)."),
                    Some("ENOENT") => Error::new(format!("`{command}` is not installed in the box.")),
                    _ => error,
                });
            }
        };

        let handle = handle(pid.unwrap_or(1));
        write_json_atomic(&at("handle.json"), &handle).await?;
        if let Some(logger) = &self.deps.logger {
            logger.debug("box sandbox attempt started", json!({ "boxId": box_id, "attemptDir": attempt_dir, "kind": request.kind.as_str() }));
        }
        Ok(handle)
    }

    async fn wait_box(&self, attempt: Rc<BoxAttempt>, opts: SandboxWaitOptions) -> SandboxExitDetail {
        if let Some(detail) = attempt.finished_detail.borrow().clone() {
            return detail;
        }
        let is_own = |listener: &LogListener| opts.on_logs.as_ref().is_some_and(|own| Rc::ptr_eq(own, listener));
        if let Some(on_logs) = &opts.on_logs {
            let mut listeners = attempt.log_listeners.borrow_mut();
            if !listeners.iter().any(is_own) {
                listeners.push(on_logs.clone());
            }
        }
        let mut on_abort = None;
        if opts.signal.aborted() {
            attempt.terminate(TerminateReason::Cancel, &self.clock);
        } else {
            let (cancelled, clock) = (Rc::downgrade(&attempt), self.clock.clone());
            on_abort = Some(opts.signal.on_abort(move |_| {
                if let Some(attempt) = cancelled.upgrade() {
                    attempt.terminate(TerminateReason::Cancel, &clock);
                }
            }));
        }
        let until_deadline = num::max(0.0, opts.deadline_at.get_time() - self.clock.now().get_time()) as i64;
        let (late, clock) = (attempt.clone(), self.clock.clone());
        let deadline = self.clock.set_timeout(Box::new(move || late.terminate(TerminateReason::Timeout, &clock)), until_deadline);
        // A box that stays away cannot be signalled: past the deadline and the grace, give it up.
        let away = attempt.clone();
        let backstop = self.clock.set_timeout(
            Box::new(move || {
                if !away.finished() && away.proc.borrow().is_none() {
                    rt::spawn(async move { away.abandon().await }).detach();
                }
            }),
            until_deadline + KILL_GRACE_MS + DEADLINE_BACKSTOP_MS,
        );
        attempt.reattach();
        let detail = attempt.done.promise().await;
        deadline.cancel();
        backstop.cancel();
        if let Some(id) = on_abort {
            opts.signal.off(id);
        }
        attempt.log_listeners.borrow_mut().retain(|listener| !is_own(listener));
        detail
    }

    async fn spawn(self: &Rc<Self>, request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        let ProjectLocation::Box { box_id, .. } = self.deps.registry.locate(&request.project_path) else { return self.host.spawn(request).await };
        // Fails with the registry's BOX_NOT_READY while the box is away: the block fails to start.
        match self.deps.registry.require_connected(&request.project_path).await? {
            Some(connection) => self.spawn_in_box(request, connection, box_id).await,
            None => self.host.spawn(request).await,
        }
    }

    async fn wait(self: &Rc<Self>, handle: &SandboxHandle, opts: SandboxWaitOptions) -> Result<SandboxExitDetail> {
        if !is_box_attempt(&handle.attempt_dir) {
            return self.host.wait(handle, opts).await;
        }
        let live = self.attempts.borrow().get(&handle.attempt_dir).cloned();
        // Ended (while the daemon was down, or before this wait), its record written: nothing to wait for.
        if live.is_none()
            && fs::sync::exists(&join(&[&handle.attempt_dir, "exit.json"]))
            && let Some(exit) = self.host.read_exit(&handle.attempt_dir).await?
        {
            return Ok(exit);
        }
        match live.or_else(|| self.attempt_for(&handle.attempt_dir)) {
            Some(attempt) => Ok(self.wait_box(attempt, opts).await),
            None => self.host.wait(handle, opts).await,
        }
    }

    fn is_alive(&self, handle: &SandboxHandle) -> bool {
        if !is_box_attempt(&handle.attempt_dir) {
            return self.host.is_alive(handle);
        }
        if let Some(attempt) = self.attempts.borrow().get(&handle.attempt_dir) {
            return !attempt.finished();
        }
        if fs::sync::exists(&join(&[&handle.attempt_dir, "exit.json"])) {
            return false;
        }
        let Some(state) = read_state(&handle.attempt_dir).filter(|state| !state.abandoned) else { return false };
        // Unknown until the box answers: `wait` reattaches (or gives up at the deadline).
        self.deps.registry.get(&state.box_id).is_some_and(|record| record.state != "destroyed")
    }

    async fn kill(self: &Rc<Self>, handle: &SandboxHandle) -> Result<()> {
        if !is_box_attempt(&handle.attempt_dir) {
            return self.host.kill(handle).await;
        }
        let Some(attempt) = self.attempt_for(&handle.attempt_dir).filter(|attempt| !attempt.finished()) else { return Ok(()) };
        attempt.terminate(TerminateReason::Cancel, &self.clock);
        attempt.reattach();
        // Bounded like the host runner's kill: the grace, then a moment for the SIGKILL.
        let waited = Deferred::new();
        let (done, bound) = (attempt.done.promise(), waited.promise());
        self.clock.set_timeout(Box::new(move || _ = waited.resolve(())), KILL_GRACE_MS + 2_000);
        rt::promise::race([rt::spawn(async move { _ = done.await }), bound]).await;
        Ok(())
    }
}

/// What [`create_box_aware_sandbox_runner`] answers. A started call runs to its end, awaited or not.
struct BoxRunnerHandle(Rc<BoxRunner>);
#[async_trait(?Send)]
impl SandboxRunner for BoxRunnerHandle {
    async fn spawn(&self, request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        let runner = self.0.clone();
        rt::spawn(async move { runner.spawn(request).await }).await
    }
    async fn wait(&self, handle: &SandboxHandle, opts: SandboxWaitOptions) -> Result<SandboxExit> {
        let (runner, handle) = (self.0.clone(), handle.clone());
        rt::spawn(async move { runner.wait(&handle, opts).await }).await
    }
    fn is_alive(&self, handle: &SandboxHandle) -> bool {
        self.0.is_alive(handle)
    }
    async fn read_handle(&self, attempt_dir: &str) -> Result<Option<SandboxHandle>> {
        self.0.host.read_handle(attempt_dir).await
    }
    async fn read_exit(&self, attempt_dir: &str) -> Result<Option<SandboxExit>> {
        self.0.host.read_exit(attempt_dir).await
    }
    async fn kill(&self, handle: &SandboxHandle) -> Result<()> {
        let (runner, handle) = (self.0.clone(), handle.clone());
        rt::spawn(async move { runner.kill(&handle).await }).await
    }
}

/// The host runner, with box projects' attempts run in their box (see the module doc).
pub fn create_box_aware_sandbox_runner(host: Rc<dyn DetailedSandboxRunner>, deps: BoxSandboxDeps) -> Rc<dyn DetailedSandboxRunner> {
    let runner = Rc::new(BoxRunner {
        host,
        clock: deps.clock.clone().unwrap_or_else(real_clock),
        deps,
        attempts: RefCell::default(),
        abandoned: RefCell::default(),
        reaping: RefCell::default(),
        reap_again: RefCell::default(),
    });
    let me = Rc::downgrade(&runner);
    runner.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
        let Some(this) = me.upgrade() else { return };
        if connected {
            this.reap(box_id);
        }
        for attempt in this.for_box(box_id) {
            if connected {
                attempt.reattach();
            } else {
                attempt.set_proc(None);
            }
        }
    }));
    let me = Rc::downgrade(&runner);
    runner.deps.registry.on_change(Rc::new(move |box_id| {
        let Some(this) = me.upgrade() else { return };
        if this.deps.registry.get(box_id).is_some_and(|record| record.state != "destroyed") {
            return;
        }
        // A destroyed box took its processes with it.
        this.abandoned.borrow_mut().remove(box_id);
        for attempt in this.for_box(box_id) {
            rt::spawn(async move { attempt.finish_lost().await }).detach();
        }
    }));
    Rc::new(BoxRunnerHandle(runner))
}

#[cfg(test)]
#[path = "sandbox_test.rs"]
mod sandbox_test;
