//! `node:child_process` and the `process` object.
//!
//! - `spawn(cmd, args, { stdio: ["ignore", "pipe", "pipe"], detached: true })` →
//!   `spawn(cmd, &args, SpawnOptions { stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(), detached: true, ..Default::default() })?`
//! - `await promisify(execFile)(cmd, args, { timeout })` → `exec_file(cmd, &args, ExecFileOptions { timeout, ..Default::default() }).await?`
//! - `process.kill(-pid, "SIGKILL")` → `kill(-pid, SIGKILL)?`; `process.kill(pid, 0)` → `kill(pid, 0)`.
//! - `process.execPath` that runs a JavaScript file → [`node_path`]; `fork` and IPC → a subcommand of this binary, or a
//!   [`Stdio::Pipe`] at descriptor 3 (duplex).
mod child;
mod exec;
mod info;
mod options;
pub mod signal;
mod startup;
mod sync;
mod sys;

pub use child::{ChildFields, ChildParts, ChildProcess, spawn};
pub use exec::{ExecException, ExecOutput, ExecPromise, exec, exec_file};
pub use info::*;
pub use options::{ExecFileOptions, Shell, SpawnOptions, SpawnSyncOptions, Stdio, StdioOptions};
pub use signal::*;
pub use startup::startup;
pub use sync::{SpawnSyncReturns, exec_file_sync, exec_file_sync_bytes, exec_sync, spawn_sync};
pub use sys::ExitStatus;
