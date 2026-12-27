//! Port of apps/daemon/src/agent-host/support/process-still-running.test.ts
use super::process_still_running;
use indexmap::IndexMap;
use rt::process::{self, SpawnOptions, Stdio};

/// processStillRunning: a live process runs, an exited one is gone, a recycled pid is not it
#[cfg(target_os = "linux")]
#[rt::test]
async fn a_live_process_runs_an_exited_or_recycled_one_does_not() {
    let own = process::pid();
    let mut seen = IndexMap::new();
    assert_eq!(process_still_running(own, &mut seen, "self"), Some(true));
    assert_eq!(process_still_running(own, &mut seen, "self"), Some(true), "the same process at the second look");
    seen.insert("self".into(), -1);
    assert_eq!(process_still_running(own, &mut seen, "self"), Some(false), "another starttime: the pid was recycled");

    let options = SpawnOptions { stdio: [Stdio::Ignore; 3].into(), ..Default::default() };
    let child = process::spawn(&process::node_path(), &["-e", ""], options).unwrap();
    child.exited().await.unwrap();
    let gone = process_still_running(child.pid.unwrap(), &mut IndexMap::new(), "child");
    assert_eq!(gone, Some(false), "an exited (reaped) child is gone");
}
