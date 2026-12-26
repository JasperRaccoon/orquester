//! `FakeCli`: a CLI for tests, on the other end of `spawn_claude_code_process`.
use crate::process::{OnExit, SpawnClaudeCodeProcess, SpawnOptions, SpawnedProcess};
use rt::events::{Emitter, Subscription};
use rt::json::{self, Value};
use rt::process::Signal;
use rt::stream::{Readable, Writable, WritableOptions};
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

type OnFrame = dyn Fn(&Rc<FakeCli>, &Value);

/// A CLI that does as it is told: it records what it is started with and written, and says what a test makes it say.
pub struct FakeCli {
    /// What it was started with.
    pub options: SpawnOptions,
    stdin: Writable,
    stdout: Readable,
    frames: RefCell<Vec<Value>>,
    lines: RefCell<Vec<String>>,
    kills: RefCell<Vec<Signal>>,
    killed: Cell<bool>,
    code: Cell<Option<i64>>,
    signal: Cell<Option<Signal>>,
    broken: Cell<bool>,
    /// Its stdin was closed.
    pub stdin_end: Emitter<()>,
    /// It was sent a signal.
    pub on_kill: Emitter<Signal>,
    exit: Emitter<(Option<i64>, Option<Signal>)>,
    error: Emitter<Error>,
}
impl FakeCli {
    /// One that calls `on_frame` with each line written to its stdin, at once.
    pub fn new(options: SpawnOptions, on_frame: impl Fn(&Rc<FakeCli>, &Value) + 'static) -> Rc<Self> {
        let on_frame: Rc<OnFrame> = Rc::new(on_frame);
        Rc::new_cyclic(|me: &Weak<Self>| {
            let (writes, ends) = (me.clone(), me.clone());
            let rest = RefCell::new(String::new());
            let stdin = Writable::new(
                WritableOptions::new()
                    .write(move |_, chunk, done| {
                        let Some(me) = writes.upgrade() else { return done.ok() };
                        if me.broken.get() {
                            return done.err(Error::new("write EPIPE").with_code("EPIPE"));
                        }
                        let text = rest.take() + &String::from_utf8_lossy(&chunk);
                        let (whole, left) = text.rsplit_once('\n').unwrap_or(("", &text));
                        rest.replace(left.into());
                        for line in whole.lines() {
                            let frame = json::parse(line).unwrap_or_default();
                            me.lines.borrow_mut().push(line.into());
                            me.frames.borrow_mut().push(frame.clone());
                            on_frame(&me, &frame);
                        }
                        done.ok();
                    })
                    .final_(move |_, done| {
                        if let Some(me) = ends.upgrade() {
                            me.stdin_end.emit(&());
                        }
                        done.ok();
                    }),
            );
            Self {
                options,
                stdin,
                stdout: Readable::manual(),
                frames: RefCell::default(),
                lines: RefCell::default(),
                kills: RefCell::default(),
                killed: Cell::new(false),
                code: Cell::new(None),
                signal: Cell::new(None),
                broken: Cell::new(false),
                stdin_end: Emitter::new(),
                on_kill: Emitter::new(),
                exit: Emitter::new(),
                error: Emitter::new(),
            }
        })
    }
    /// An `Options::spawn_claude_code_process` whose CLIs run `on_frame`; each is given to `started` first.
    pub fn spawner(started: impl Fn(&Rc<FakeCli>) + 'static, on_frame: impl Fn(&Rc<FakeCli>, &Value) + 'static) -> SpawnClaudeCodeProcess {
        let on_frame: Rc<OnFrame> = Rc::new(on_frame);
        Rc::new(move |options| {
            let on_frame = on_frame.clone();
            let cli = Self::new(options, move |cli, frame| on_frame(cli, frame));
            started(&cli);
            Ok(cli as Rc<dyn SpawnedProcess>)
        })
    }
    /// An `on_frame` that answers `initialize` with `init`, and any other request with `{}`.
    pub fn agreeable(init: Value) -> impl Fn(&Rc<FakeCli>, &Value) + 'static {
        move |cli, frame| {
            if json::get_str(frame, &["type"]) == Some("control_request") {
                let first = json::get_str(frame, &["request", "subtype"]) == Some("initialize");
                cli.answer(frame, if first { init.clone() } else { serde_json::json!({}) });
            }
        }
    }
    /// The lines written to its stdin so far, parsed.
    pub fn frames(&self) -> Vec<Value> {
        self.frames.borrow().clone()
    }
    /// The same, as written.
    pub fn lines(&self) -> Vec<String> {
        self.lines.borrow().clone()
    }
    /// The signals it was sent.
    pub fn kills(&self) -> Vec<Signal> {
        self.kills.borrow().clone()
    }
    /// Says one line.
    pub fn send(&self, frame: &Value) {
        self.write(json::stringify(frame) + "\n");
    }
    /// Writes to stdout as is.
    pub fn write(&self, bytes: impl AsRef<[u8]>) {
        self.stdout.push(bytes.as_ref().to_vec());
    }
    /// Answers a `control_request`.
    pub fn answer(&self, request: &Value, response: Value) {
        self.send(&serde_json::json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request["request_id"], "response": response } }));
    }
    /// Refuses a `control_request`.
    pub fn refuse(&self, request: &Value, error: &str) {
        self.send(&serde_json::json!({ "type": "control_response", "response": { "subtype": "error", "request_id": request["request_id"], "error": error } }));
    }
    /// Closes stdout.
    pub fn end_stdout(&self) {
        self.stdout.push_eof();
    }
    /// Ends: closes stdout and tells `exit`. Nothing, if it already had.
    pub fn exit(&self, code: Option<i64>, signal: Option<Signal>) {
        if self.code.get().is_none() && self.signal.get().is_none() {
            self.end_stdout();
            self.emit_exit(code, signal);
        }
    }
    /// Tells `exit`, stdout staying open.
    pub fn emit_exit(&self, code: Option<i64>, signal: Option<Signal>) {
        self.set_exit(code, signal);
        self.exit.emit(&(code, signal));
    }
    /// Sets `exitCode` and `signalCode`, and tells nobody.
    pub fn set_exit(&self, code: Option<i64>, signal: Option<Signal>) {
        self.code.set(code);
        self.signal.set(signal);
    }
    pub fn set_killed(&self, killed: bool) {
        self.killed.set(killed);
    }
    /// Tells `error`.
    pub fn emit_error(&self, error: Error) {
        self.error.emit(&error);
    }
    /// From now on a write to its stdin fails with `EPIPE`.
    pub fn break_stdin(&self) {
        self.broken.set(true);
    }
}
impl SpawnedProcess for FakeCli {
    fn stdin(&self) -> Writable {
        self.stdin.clone()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone()
    }
    fn killed(&self) -> bool {
        self.killed.get()
    }
    fn exit_code(&self) -> Option<i64> {
        self.code.get()
    }
    fn signal_code(&self) -> Option<Signal> {
        self.signal.get()
    }
    /// Only records it: it does not end by itself.
    fn kill(&self, signal: Signal) -> bool {
        self.kills.borrow_mut().push(signal);
        self.on_kill.emit(&signal);
        let running = self.code.get().is_none() && self.signal.get().is_none();
        if running {
            self.killed.set(true);
        }
        running
    }
    fn on_exit(&self, f: OnExit) -> Subscription {
        self.exit.on(move |(code, signal)| f(*code, *signal))
    }
    fn on_error(&self, f: Box<dyn Fn(&Error)>) -> Subscription {
        self.error.on(f)
    }
}

/// What `options` make of the CLI's start: a query is begun on a [`FakeCli`] and closed again.
pub fn launched(mut options: crate::Options) -> Result<Rc<FakeCli>> {
    let cli: Rc<RefCell<Option<Rc<FakeCli>>>> = Rc::default();
    let started = cli.clone();
    options.spawn_claude_code_process = Some(FakeCli::spawner(move |cli| *started.borrow_mut() = Some(cli.clone()), |_, _| {}));
    crate::query(crate::QueryParams { prompt: crate::Prompt::never(), options })?.close();
    let cli = cli.borrow_mut().take();
    cli.ok_or_else(|| Error::new("no CLI was started"))
}
