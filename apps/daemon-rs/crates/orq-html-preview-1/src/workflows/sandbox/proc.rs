//! Port of apps/daemon/src/workflows/sandbox/proc.ts
//!
//! Automated workflows: process identity for the sandbox (spec §5.6, §5.8).
//!
//! A sandbox attempt is identified by (pid, starttime): the pid alone is recycled, `/proc/<pid>/stat` field 22 is invariant for the life of a process, the
//! kill guard's rule (`system_status.rs`). Linux-only by construction; elsewhere the starttime is 0 and liveness falls back to `kill(pid, 0)`, which cannot
//! tell a recycled pid from ours.
use orq_agent_host_support_2::agent_host::support::leftover_processes::{ProcStat, parse_stat};
use rt::process::{Signal, kill};

const HAS_PROC: bool = cfg!(target_os = "linux");

/// State and starttime of a pid off `/proc/<pid>/stat`, or `None` when it is gone or unreadable.
fn read_proc_stat(pid: i64) -> Option<ProcStat> {
    if !HAS_PROC || pid <= 0 {
        return None;
    }
    parse_stat(&rt::fs::sync::read_file_to_string(&format!("/proc/{pid}/stat")).ok()?)
}

/// Field 22 of `/proc/<pid>/stat`; 0 off Linux or when unreadable.
pub fn read_starttime(pid: i64) -> i64 {
    read_proc_stat(pid).map_or(0, |stat| stat.starttime)
}

fn gone(state: &str) -> bool {
    matches!(state, "Z" | "X" | "x")
}

/// Is (pid, starttime) still the same, running process? A zombie is gone.
pub fn is_same_process_alive(pid: i64, starttime: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    if HAS_PROC && starttime > 0 {
        return read_proc_stat(pid).is_some_and(|stat| !gone(&stat.state) && stat.starttime == starttime);
    }
    match kill(pid, Signal::NONE) {
        Ok(()) => true,
        Err(error) => error.code() == Some("EPERM"),
    }
}

/// Signal the process GROUP led by `pgid`, but only while it can still be ours: the leader is the recorded (pid, starttime), or the leader is gone (a pid that
/// still names a live process group is never handed to a new process, so an empty `/proc/<pgid>` means no other group can hold that id). A leader whose
/// starttime moved is somebody else's and is left alone. Returns whether a signal was delivered.
pub fn signal_group_if_ours(pgid: i64, starttime: i64, signal: Signal) -> bool {
    if pgid <= 1 {
        return false;
    }
    if HAS_PROC && starttime > 0 && read_proc_stat(pgid).is_some_and(|stat| stat.starttime != starttime) {
        return false;
    }
    kill(-pgid, signal).is_ok()
}
