//! Port of apps/daemon/src/boxes/remote/exec/run.ts
//!
//! Run one command in a box and collect its output: the box twin of a promisified `execFile`. Callers that shell out on the host
//! (GitService's runner, the workflow project helpers) get the same contract back, so their parsing and error handling stay
//! unchanged:
//!
//! - `{ stdout, stderr }` on exit 0;
//! - a non-zero exit is a [`BoxRunError`] carrying the exit code, stdout and stderr;
//! - `timeout` kills the process (SIGTERM) and fails with `killed`;
//! - `max_buffer` (bytes, per stream, like execFile) kills the process once a stream passes it and fails with the code
//!   `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`, carrying the output cut at the cap;
//! - a link drop ends a non-detached process with `SIGHUP` and fails the same way as a signal death.
//!
//! Paths: `cwd` is a HOST path (the box mirrors host paths) and is mapped with `host_to_box_path` here. Arguments are passed through
//! unchanged. Nothing about the command's env or output is logged.
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxProcess};
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use rt::stream::Bytes;
use rt::{ErrorClass, Result};
use std::borrow::Cow;

/// Options of [`run_in_box`].
#[derive(Clone, Default)]
pub struct BoxRunOptions {
    /// Host path of the working directory; mapped to the box path.
    pub cwd: Option<String>,
    /// Merged over `orq-agent`'s own environment.
    pub env: Option<IndexMap<String, String>>,
    pub env_unset: Option<Vec<String>>,
    /// Kill the process after this many ms (SIGTERM), like execFile's `timeout`. 0 = none.
    pub timeout: Option<i64>,
    /// Per-stream output cap in bytes (default 64 MiB).
    pub max_buffer: Option<usize>,
    /// Written to stdin, which is then closed. Without it stdin is closed at once.
    pub input: Option<Bytes>,
    pub signal: Option<AbortSignal>,
}

/// What [`run_in_box`] answers. The same struct as the host's `execFile`, so a `GitRunner` can return it.
pub type BoxRunResult = rt::process::ExecOutput;

/// [`BoxRunError::code`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoxRunErrorCode {
    /// The exit code.
    Exit(i64),
    /// A system or link code: `ENOENT`, `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`, `BOX_NOT_CONNECTED`.
    Name(String),
}

/// The failure of [`run_in_box`]: what `execFile` rejects with. `error.code()` is a [`BoxRunErrorCode::Name`]; the numeric code is
/// `error.prop("code")`, as on an `rt::process::ExecException`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxRunError {
    pub message: String,
    pub code: Option<BoxRunErrorCode>,
    pub signal: Option<String>,
    pub killed: bool,
    pub stdout: String,
    pub stderr: String,
}
impl ErrorClass for BoxRunError {
    fn name(&self) -> Cow<'static, str> {
        "BoxRunError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        match &self.code {
            Some(BoxRunErrorCode::Name(name)) => Some(name.clone()),
            _ => None,
        }
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        match &self.code {
            Some(BoxRunErrorCode::Exit(code)) => {
                props.insert("code".into(), (*code).into());
            }
            Some(BoxRunErrorCode::Name(_)) => {}
            None => {
                props.insert("code".into(), Value::Null);
            }
        }
        props.insert("signal".into(), self.signal.clone().into());
        props.insert("killed".into(), self.killed.into());
        props.insert("stdout".into(), self.stdout.clone().into());
        props.insert("stderr".into(), self.stderr.clone().into());
        props
    }
}

/// Returns once a box process is running; fails with its spawn error (or an exit before it ran). Await it before anything else
/// awaits: its listeners are attached on the first poll.
pub async fn wait_spawned(proc: &dyn BoxProcess) -> Result<()> {
    todo!()
}

/// Run `file args…` in the box and collect stdout/stderr (see the module doc). Its own failure is a [`BoxRunError`]; what
/// `connection.exec` throws passes through.
pub async fn run_in_box(connection: &dyn BoxConnection, file: &str, args: &[impl AsRef<str>], options: BoxRunOptions) -> Result<BoxRunResult> {
    todo!()
}
