//! Port of apps/daemon/src/boxes/service/box-exec.ts
//!
//! Running a setup command in a box through `BoxConnection::exec`, with its output streamed line by line to the setup log, and the
//! setup log itself (`box_setup_log_path`, plain text, no secrets).
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess, BoxProcessExt};
use orq_config_3::config_pkg::box_setup_log_path;
use orq_root_3::workflows::git_remote::redact_url_userinfo;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::promise::Deferred;
use rt::stream::Readable;
use rt::string_decoder::StringDecoder;
use rt::{Promise, Result, date, path, re, str16};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// TS `Pick<BoxConnection, "exec">`: every [`BoxConnection`] is one, and a test double can be just this.
pub trait BoxExecLink {
    /// [`BoxConnection::exec`].
    fn exec_in_box(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>>;
}
impl<T: BoxConnection + ?Sized> BoxExecLink for T {
    fn exec_in_box(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        self.exec(options)
    }
}

/// How a [`run_box_command`] ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxCommandResult {
    pub code: Option<i64>,
    pub signal: Option<String>,
    /// The last few KB of stdout+stderr, for the failure message.
    pub tail: String,
    /// The whole stdout, for commands whose answer is read (bounded at 1 MiB).
    pub stdout: String,
}

/// What [`run_box_command`] runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxCommandSpec {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Option<IndexMap<String, String>>,
    pub shell: bool,
}

/// Options of [`run_box_command`].
#[derive(Clone)]
pub struct RunBoxCommandOptions {
    pub signal: AbortSignal,
    /// Each line of stdout and stderr.
    pub on_line: Option<Rc<dyn Fn(&str)>>,
}

const TAIL_BYTES: usize = 4096;
const STDOUT_MAX: usize = 1024 * 1024;

/// Run a command in the box to completion. Resolves with its exit status; fails only when it could not start or was aborted.
pub async fn run_box_command(connection: &(impl BoxExecLink + ?Sized), spec: BoxCommandSpec, options: RunBoxCommandOptions) -> Result<BoxCommandResult> {
    options.signal.throw_if_aborted()?;
    let exec = BoxExecOptions {
        command: spec.command,
        args: spec.args,
        cwd: spec.cwd.filter(|cwd| !cwd.is_empty()),
        env: spec.env,
        shell: spec.shell.then_some(true),
        signal: Some(options.signal.clone()),
        ..Default::default()
    };
    let proc = connection.exec_in_box(exec)?;
    proc.stdin().end();
    let tail = Rc::new(RefCell::new(String::new()));
    let stdout = Rc::new(RefCell::new(String::new()));
    let stdout_length = Cell::new(0);
    let sink = stdout.clone();
    let outputs = [
        lines(&proc.stdout(), &tail, options.on_line.clone(), move |text| {
            if stdout_length.get() < STDOUT_MAX {
                sink.borrow_mut().push_str(text);
                stdout_length.set(stdout_length.get() + str16::len(text));
            }
        }),
        lines(&proc.stderr(), &tail, options.on_line.clone(), |_| {}),
    ];
    let exit = Deferred::<Result<(Option<i64>, Option<String>)>>::new();
    let (exited, failed) = (exit.clone(), exit.clone());
    proc.once_exit(move |code, signal| {
        exited.resolve(Ok((code, signal.map(str::to_owned))));
    });
    proc.once_error(move |error| {
        failed.reject(error.clone());
    });
    let aborted = proc.clone();
    options.signal.on_abort(move |_| {
        aborted.kill(Some(rt::process::SIGTERM));
    });
    let (code, signal) = exit.promise().await?;
    for output in outputs {
        output.await;
    }
    options.signal.throw_if_aborted()?;
    let tail = redact_setup_text(&tail.borrow());
    let stdout = stdout.borrow().clone();
    Ok(BoxCommandResult { code, signal, tail, stdout })
}

/// One output of a command: its text goes to `tail` and `sink`, its lines to `on_line`. Settles when it ended.
fn lines(stream: &Readable, tail: &Rc<RefCell<String>>, on_line: Option<Rc<dyn Fn(&str)>>, sink: impl Fn(&str) + 'static) -> Promise<()> {
    let ended = Deferred::new();
    let decoder = Rc::new(RefCell::new(StringDecoder::new()));
    let pending = RefCell::new(String::new());
    let flush = Rc::new(move |text: &str, last: bool| {
        let whole = std::mem::take(&mut *pending.borrow_mut()) + text;
        let mut parts = re!(r"\r?\n|\r").split(&whole);
        let rest = parts.pop().unwrap_or("");
        if last && !rest.is_empty() {
            parts.push(rest);
        } else {
            *pending.borrow_mut() = rest.to_owned();
        }
        if let Some(on_line) = &on_line {
            parts.into_iter().for_each(|line| on_line(line));
        }
    });
    let (tail, decode, write) = (tail.clone(), decoder.clone(), flush.clone());
    stream.on_data(move |chunk| {
        let text = decode.borrow_mut().write(chunk);
        let kept = str16::slice_from(&(std::mem::take(&mut *tail.borrow_mut()) + &text), -(TAIL_BYTES as i64)).into_owned();
        *tail.borrow_mut() = kept;
        sink(&text);
        write(&text, false);
    });
    let settled = ended.clone();
    let done = Rc::new(move || {
        let text = decoder.borrow_mut().end();
        flush(&text, true);
        settled.resolve(());
    });
    let (end, close, error) = (done.clone(), done.clone(), done);
    stream.once_end(move || end());
    stream.once_close(move || close());
    stream.once_error(move |_| error());
    ended.promise()
}

/// One shell-safe single-quoted POSIX word.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// One PowerShell single-quoted string.
pub fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Strip what looks like a credential from text bound for the setup log: URL userinfo, bearer tokens, and the token shapes of the
/// services boxes touch (GitHub, Tailscale).
pub fn redact_setup_text(text: &str) -> String {
    let text = redact_url_userinfo(text);
    let text = re!(r"\b(Bearer|token)\s+[A-Za-z0-9._~+/=-]{12,}", "gi").replace(&text, "$1 ***");
    re!(r"\b(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|tskey-[A-Za-z0-9-]{10,})\b", "g").replace(&text, "***")
}

/// Appends timestamped lines to each box's setup log, one write chain per box.
pub struct BoxSetupLog {
    base_dir: String,
    logger: Rc<dyn Logger>,
    /// Box id → the tail of its writes, dropped once it is the last. Shared with the writes.
    chains: Rc<RefCell<IndexMap<String, Promise<()>>>>,
}
impl BoxSetupLog {
    /// `logger`: the console when `None`.
    pub fn new(base_dir: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Self {
        Self { base_dir: base_dir.into(), logger: logger.unwrap_or_else(rt::console::console), chains: Rc::default() }
    }

    /// The log file of a box.
    pub fn path(&self, box_id: &str) -> String {
        box_setup_log_path(&self.base_dir, box_id)
    }

    /// Appends one line. Queued now, whether or not the promise is awaited; a failed write is logged.
    pub fn append(&self, box_id: &str, line: &str) -> Promise<()> {
        let text = format!("{} {}\n", date::now_iso(), re!(r"[\r\n]+", "g").replace(&redact_setup_text(line), " "));
        let previous = self.chains.borrow().get(box_id).cloned();
        let (file, logger, id) = (self.path(box_id), self.logger.clone(), box_id.to_owned());
        let next = rt::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let written = async {
                fs::mkdir(&path::dirname(&file), MkdirOptions::new().recursive(true).mode(0o700)).await?;
                fs::append_file_with(&file, &text, WriteFileOptions::new().mode(0o600)).await
            };
            if let Err(error) = written.await {
                logger.warn(&format!("Could not write the setup log of box {id} ({})", error.code().unwrap_or("error")));
            }
        });
        self.chains.borrow_mut().insert(box_id.to_owned(), next.clone());
        let (chains, last, id) = (self.chains.clone(), next.clone(), box_id.to_owned());
        rt::spawn(async move {
            last.clone().await;
            let mut chains = chains.borrow_mut();
            if chains.get(&id).is_some_and(|chain| chain.ptr_eq(&last)) {
                chains.shift_remove(&id);
            }
        })
        .detach();
        next
    }

    /// The box's log with every line queued so far; empty when there is none.
    pub async fn read(&self, box_id: &str) -> Result<String> {
        let writing = self.chains.borrow().get(box_id).cloned();
        if let Some(writing) = writing {
            writing.await;
        }
        match fs::read_file_to_string(&self.path(box_id)).await {
            Err(error) if error.code() == Some("ENOENT") => Ok(String::new()),
            read => read,
        }
    }

    /// Every line queued so far is written (or failed).
    pub async fn flush(&self) {
        let writing: Vec<_> = self.chains.borrow().values().cloned().collect();
        for write in writing {
            write.await;
        }
    }
}
