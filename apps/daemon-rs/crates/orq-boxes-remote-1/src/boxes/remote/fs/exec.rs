//! Port of apps/daemon/src/boxes/remote/fs/exec.ts
//!
//! Processes the file features run in a box (rg, git, archive and zip tools) and the probe of which of those tools the box has.
//!
//! Every command is an argument array (no shell parsing of request data): the only shell scripts are the fixed probe.
use super::project_fs::BoxProjectFs;
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::BoxProcess;
use orq_root_2::search::{SearchProcess, SearchSpawn};
use rt::Result;
use rt::abort::AbortSignal;
use rt::stream::Bytes;
use std::rc::Rc;

/// A [`BoxProcess`] shaped like the `ChildProcess` parts `search.rs` uses: `close` fires once the process exited AND both its output
/// streams ended (a box sends `exit` after all output, but the stream ends can arrive a tick later).
pub fn as_search_process(proc: Rc<dyn BoxProcess>) -> Rc<dyn SearchProcess> {
    todo!()
}

/// A [`SearchSpawn`] that runs in the box (`cwd` is a host path). Windows boxes print `/` separators too.
pub fn box_search_spawn(fs: &BoxProjectFs) -> SearchSpawn {
    todo!()
}

/// How a [`run_box_command`] ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxCommandResult {
    pub code: Option<i64>,
    pub signal: Option<String>,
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
    pub stdin: Option<String>,
}

/// Run one command in the box to completion, collecting stdout (bounded) and the start of stderr. A spawn failure is an `Err`; a
/// non-zero exit is not. `signal` and `timeout_ms` kill the process (and it ends with `signal` set).
pub async fn run_box_command(fs: &BoxProjectFs, options: BoxCommandOptions) -> Result<BoxCommandResult> {
    todo!()
}

/// Which tools a box has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxTools {
    pub rg: bool,
    pub git: bool,
    /// libarchive's bsdtar (macOS and Windows ship it as `tar`), or `None`.
    pub bsdtar: Option<String>,
    pub zip: bool,
    /// `7z`, `7zz` or `7za`, or `None`.
    pub seven_zip: Option<String>,
}

/// The tools the box has, probed once per link (misses re-probed after 30 s).
pub async fn box_tools(fs: &BoxProjectFs) -> Result<BoxTools> {
    todo!()
}
