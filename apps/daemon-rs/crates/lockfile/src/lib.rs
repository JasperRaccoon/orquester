//! `proper-lockfile` 4.1.2 (MIT, see LICENSE): locks on files that processes share, held as `<file>.lock` directories
//! whose mtime the holder keeps fresh. Same directory, same times: a holder in Node and one here shut each other out.
//!
//! As in Node, dropping a [`Release`] does not unlock; what is still held goes when the process exits
//! (`rt::process::exit`) or dies of a signal nobody else listens to.
mod fs;
mod lockfile;
mod options;
mod retry;
pub mod testing;

pub use fs::{Callback, LockFs, NodeFs};
pub use lockfile::{Release, check, check_sync, lock, lock_sync, unlock, unlock_sync};
pub use options::{CheckOptions, LockOptions, OnCompromised, UnlockOptions};
pub use retry::{Retries, RetryOptions, timeouts};
