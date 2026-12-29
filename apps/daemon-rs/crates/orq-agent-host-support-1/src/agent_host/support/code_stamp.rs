//! Port of apps/daemon/src/agent-host/support/code-stamp.ts
//!
//! The identity of the code the agent host RUNS. The host survives a deploy on purpose, so it reports the stamp it
//! started from in `/health`; the daemon computes its own at boot; a difference drains and replaces the host. A `None` on
//! either side never triggers a restart (the protocol version still does).
//!
//! The host runs the daemon's own binary, so the stamp is the hash of the running executable: its bytes hold the
//! third-party code and the runtime too. The import graph TypeScript's `computeCodeStamp` walks has no counterpart here.

use rt::fs::sync as fs;
use rt::{Result, crypto};

/// The sha256 of a file, read a piece at a time: the daemon's executable takes many megabytes.
fn digest_of(file: &str) -> Result<String> {
    let fd = fs::open(file, "r")?;
    let mut hash = crypto::sha256();
    let mut piece = vec![0; 1024 * 1024];
    let read = loop {
        match fs::read(fd, &mut piece, None) {
            Ok(0) => break Ok(()),
            Ok(n) => hash.push(&piece[..n]),
            Err(error) => break Err(error),
        }
    };
    fs::close(fd)?;
    read.map(|()| hash.digest_hex())
}

/// The running executable, whatever a deploy has put at its path since.
fn hash_executable() -> Result<String> {
    digest_of(&if cfg!(target_os = "linux") { "/proc/self/exe".to_owned() } else { rt::process::exec_path() })
}

/// The stamp of the agent-host code this process runs, or `None` when it cannot be computed.
pub fn read_code_stamp() -> Option<String> {
    hash_executable().ok()
}

/// True when two stamps are both known and differ. Unknown on either side is never a mismatch: the protocol version remains
/// the hard gate.
pub fn code_stamps_differ(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

#[cfg(test)]
#[path = "code_stamp_test.rs"]
mod code_stamp_test;
