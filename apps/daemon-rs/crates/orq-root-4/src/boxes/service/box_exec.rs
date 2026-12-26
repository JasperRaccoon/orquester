//! Port of apps/daemon/src/boxes/service/box-exec.ts
//!
//! Running a setup command in a box through `BoxConnection::exec`, with its output streamed line by line to the setup log, and the
//! setup log itself (`box_setup_log_path`, plain text, no secrets).
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess};
use orq_config_3::config_pkg::box_setup_log_path;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::{Promise, Result};
use std::cell::RefCell;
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
    todo!()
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
    todo!()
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
        todo!()
    }

    /// The box's log with every line queued so far; empty when there is none.
    pub async fn read(&self, box_id: &str) -> Result<String> {
        todo!()
    }

    /// Every line queued so far is written (or failed).
    pub async fn flush(&self) {
        todo!()
    }
}
