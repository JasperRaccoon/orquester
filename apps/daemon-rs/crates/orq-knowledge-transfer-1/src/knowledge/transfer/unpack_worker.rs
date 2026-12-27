//! Port of apps/daemon/src/knowledge/transfer/unpack-worker.ts
//!
//! The graph file importer's worker (`graph_file.rs` starts one per job): the jobs that touch every one of a graph file's tens of thousands
//! of files, off the daemon's event loop.
//!
//! - `Extract`: `agent_profile/import/zip.rs` `extract_zip`, with its rules and limits, as is;
//! - `Private`: every directory under `root` to 0700 and every file to 0600 (symlinks untouched).
use orq_agent_profile_import_1::agent_profile::import::zip::{ZipLimits, extract_zip};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_api_5::api_pkg::AgentProfileErrorCode;
use orq_root_5::ts_worker::WorkerPort;
use rt::fs::{chmod, lstat, readdir};
use rt::path::join;
use rt::{LocalBoxFuture, Result};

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

fn make_private(path: String) -> LocalBoxFuture<'static, Result<()>> {
    Box::pin(async move {
        let found = lstat(&path).await?;
        if found.is_directory() {
            chmod(&path, 0o700).await?;
            for name in readdir(&path).await? {
                make_private(join(&[&path, &name])).await?;
            }
        } else if found.is_file() {
            chmod(&path, 0o600).await?;
        }
        Ok(())
    })
}

/// The worker's module, for `start_ts_worker`: answers its one job.
pub async fn unpack_worker(mut port: WorkerPort<UnpackJob, UnpackReply>) -> Result<()> {
    let Some(job) = port.next().await else { return Ok(()) };
    let done = match job {
        UnpackJob::Extract { file, dir, limits } => extract_zip(&file, &dir, limits).await,
        UnpackJob::Private { root } => make_private(root).await,
    };
    port.post_message(match done {
        Ok(()) => UnpackReply::Done,
        Err(error) => UnpackReply::Failed {
            message: error.message().to_owned(),
            errno: error.code().map(str::to_owned),
            profile: error.downcast_ref::<AgentProfileError>().map(|error| UnpackProfileError { status: error.status, code: error.code }),
        },
    });
    Ok(())
}
