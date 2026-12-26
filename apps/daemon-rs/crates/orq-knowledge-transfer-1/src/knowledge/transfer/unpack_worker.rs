//! Port of apps/daemon/src/knowledge/transfer/unpack-worker.ts
//!
//! The graph file importer's worker (`graph_file.rs` starts one per job): the jobs that touch every one of a graph file's tens of thousands
//! of files, off the daemon's event loop.
//!
//! - `Extract`: `agent_profile/import/zip.rs` `extract_zip`, with its rules and limits, as is;
//! - `Private`: every directory under `root` to 0700 and every file to 0600 (symlinks untouched).
use orq_agent_profile_import_1::agent_profile::import::zip::ZipLimits;
use orq_api_5::api_pkg::AgentProfileErrorCode;
use orq_root_5::ts_worker::WorkerPort;
use rt::Result;

/// Main thread -> worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnpackJob {
    Extract { file: String, dir: String, limits: ZipLimits },
    Private { root: String },
}

/// The status and code of an `AgentProfileError` on its way back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnpackProfileError {
    pub status: i64,
    pub code: AgentProfileErrorCode,
}

/// Worker -> main thread: done, or the error as thrown (an `AgentProfileError` keeps its status and code).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnpackReply {
    /// `{ ok: true }`.
    Done,
    /// `{ ok: false }`.
    Failed { message: String, errno: Option<String>, profile: Option<UnpackProfileError> },
}

/// The worker's module, for `start_ts_worker`: answers its one job.
pub async fn unpack_worker(port: WorkerPort<UnpackJob, UnpackReply>) -> Result<()> {
    todo!()
}
