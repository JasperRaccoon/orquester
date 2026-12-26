//! Port of apps/daemon/src/boxes/tooling/install.ts
//!
//! Installing one verified tooling archive inside a box, over its `BoxConnection` only (spec §10): the same stage → verify → extract →
//! smoke-test → rename steps as the host installer (`plugins/ts_rust/installer.rs`).
//!
//! ```text
//! tooling/<tool>/.tmp/<version>-<uuid>/archive.tgz   streamed from the host cache (binary)
//! tooling/<tool>/.tmp/<version>-<uuid>/extract/      `tar -xzf` in the box (`tar.exe` on Windows)
//! tooling/<tool>/versions/<version>/                 the archive's `strip_prefix` dir, renamed in once its entry binary passed the smoke test
//! ```
//!
//! The version dir carries a marker naming the integrity it was installed from, so a provision that finds it in place installs nothing. Any
//! failure removes the staging dir and leaves `versions/` as it was.
use super::types::{ToolArtifact, ToolingStep, ToolingStepError, ToolingTargetContext};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt};
use rt::Result;
use rt::abort::AbortSignal;
use rt::date::Date;
use std::rc::Rc;

/// Written into each installed version dir: what it was installed from.
pub const TOOLING_INSTALL_MARKER: &str = ".orq-tooling.json";
pub const TOOLING_EXTRACT_TIMEOUT_MS: i64 = 2 * 60_000;
pub const TOOLING_SMOKE_TEST_TIMEOUT_MS: i64 = 30_000;
/// Output kept from a process run in the box (the rest is dropped).
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// How a [`run_in_box`] ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxRunResult {
    /// `None` when killed by a signal, never started, or timed out.
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// Why the process did not start (ENOENT, EACCES, …).
    pub spawn_error: Option<String>,
}

/// What [`run_in_box`] runs.
#[derive(Clone)]
pub struct RunInBoxOptions {
    pub command: String,
    pub args: Vec<String>,
    /// Box path.
    pub cwd: Option<String>,
    pub timeout_ms: i64,
    pub signal: AbortSignal,
}

/// Run a command in the box to completion: no shell, killed at `timeout_ms` or when `signal` aborts (then `timed_out`, or a "cancelled"
/// error).
pub async fn run_in_box(connection: &dyn BoxConnection, options: RunInBoxOptions) -> Result<BoxRunResult> {
    todo!()
}

/// A small text file from the box; `None` when it does not exist or is larger than `max_bytes` (default 64 KiB). `path` is a box path.
pub async fn read_box_text(connection: &dyn BoxConnection, path: &str, max_bytes: Option<i64>) -> Result<Option<String>> {
    todo!()
}

/// Options of [`install_artifact_in_box`].
#[derive(Clone)]
pub struct InstallArtifactOptions {
    /// The verified archive in the host cache.
    pub archive_path: String,
    pub signal: AbortSignal,
    pub now: Rc<dyn Fn() -> Date>,
}

/// Install `artifact` in the box unless its version dir already holds it. Answers whether anything was installed; fails with a
/// [`ToolingStepError`].
pub async fn install_artifact_in_box(
    connection: &dyn BoxConnection,
    context: &ToolingTargetContext,
    artifact: &ToolArtifact,
    options: InstallArtifactOptions,
) -> Result<bool> {
    todo!()
}

/// Delete every installed version of `tool` in the box but `keep`. Best effort: a running binary on Windows cannot go.
pub async fn prune_box_versions(connection: &dyn BoxConnection, context: &ToolingTargetContext, tool: &str, keep: &str) {
    todo!()
}
