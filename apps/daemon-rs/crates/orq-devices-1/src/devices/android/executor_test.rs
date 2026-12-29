//! Port of apps/daemon/src/devices/android/executor.test.ts.
use super::super::emulator::ProcessMarker;
use super::super::procs::{process_matches, wait_for_exit};
use super::*;
use rt::abort::AbortController;
use rt::fs::{WatchOptions, watch_events};
use rt::process::SIGTERM;
use rt::testing::temp_dir;

/// local executor: atomic text files, missing reads, listings
#[rt::test]
async fn text_files_and_listings() {
    let x = local_executor();
    let dir = temp_dir("orq-exec-");
    let file = dir.join("a/b.json");
    assert_eq!(x.read_text(&file).await.unwrap(), None);
    x.write_text(&file, "{}\n", Some(0o600)).await.unwrap();
    assert_eq!(x.read_text(&file).await.unwrap().as_deref(), Some("{}\n"));
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    assert_eq!(x.list(&dir.join("a")).await.unwrap(), ["b.json"]);
    assert!(x.list(&dir.join("missing")).await.unwrap().is_empty());
    assert!(x.exists(&file).await.unwrap());
    x.remove(&dir.join("a")).await.unwrap();
    assert!(!x.exists(&file).await.unwrap());
}

/// Kills what the test started, only while it is still that process.
struct Reap(i64, String);
impl Drop for Reap {
    fn drop(&mut self) {
        if std::fs::read_to_string(format!("/proc/{}/environ", self.0)).is_ok_and(|env| env.split('\0').any(|entry| entry == format!("ANDROID_AVD_HOME={}", self.1))) {
            signal_group(Some(self.0), self.0, rt::process::SIGKILL);
        }
    }
}

/// local executor: a detached process leads its own group and logs to its file; signals never reach kill(-1)
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_detached_process_leads_its_group_and_logs_to_its_file() {
    let x = local_executor();
    let dir = temp_dir("orq-exec-");
    let log = dir.join("out.log");
    let notifications = AbortController::new();
    let started = rt::spawn({
        let (dir, log, signal) = (dir.path().to_owned(), log.clone(), notifications.signal());
        async move {
            let mut events = watch_events(&dir, WatchOptions { signal: Some(signal), ..Default::default() });
            while let Some(event) = events.next().await {
                event.unwrap();
                if fs::read_file_to_string(&log).await.unwrap_or_default().contains("started") {
                    return;
                }
            }
        }
    });
    let env: Env = [("PATH".to_owned(), rt::env::get("PATH").unwrap()), ("ANDROID_AVD_HOME".to_owned(), dir.path().to_owned())].into_iter().collect();
    let script = ["-c", "echo started; exec sleep 30"].map(String::from);
    let pid = x.spawn_detached("/bin/sh", &script, DetachedSpawn { env, cwd: Some(dir.path().to_owned()), log_path: log.clone() }).await.unwrap();
    let _reap = Reap(pid, dir.path().to_owned());
    started.await;
    notifications.abort();
    assert_eq!(x.proc_stat(pid).await.unwrap().unwrap().pgrp, pid);
    let marker = ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: dir.path().to_owned() };
    assert!(process_matches(pid, &marker, &[], None).await.unwrap());
    // Signal 0 (a probe): were the guard missing, `kill(-1)` would answer true and hurt nobody.
    assert!(!x.signal(None, -1, Signal::NONE).await.unwrap());
    assert!(x.signal(Some(pid), -1, SIGTERM).await.unwrap());
    assert!(wait_for_exit(pid, 5_000, Some(50), Some(&*x)).await.unwrap());
    assert!(fs::read_file_to_string(&log).await.unwrap().contains("started"));
    // Another process of a busy host may take a picked port first, so one of a few does.
    let mut free = false;
    for _ in 0..5 {
        free = free || x.is_port_free(x.pick_free_port().await.unwrap()).await.unwrap();
    }
    assert!(free);
}

/// local executor: a detached program that cannot start rejects, with no error left unhandled
#[rt::test]
async fn a_program_that_cannot_start_leaves_no_unhandled_error() {
    let dir = temp_dir("orq-exec-");
    let unhandled = Rc::new(std::cell::Cell::new(0));
    let _handler = rt::tick::on_uncaught({
        let unhandled = unhandled.clone();
        move |_| unhandled.set(unhandled.get() + 1)
    });
    let options = DetachedSpawn { cwd: Some(dir.path().to_owned()), log_path: dir.join("out.log"), ..Default::default() };
    let error = local_executor().spawn_detached(&dir.join("missing"), &[], options).await.unwrap_err();
    assert!(error.message().ends_with("did not start"), "{}", error.message());
    rt::promise::tick().await; // the child's `error` event has fired
    assert_eq!(unhandled.get(), 0);
}
