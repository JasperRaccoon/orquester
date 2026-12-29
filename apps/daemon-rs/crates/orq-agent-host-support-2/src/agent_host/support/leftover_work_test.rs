//! Port of apps/daemon/src/agent-host/support/leftover-work.test.ts
use super::super::leftover_processes_testing::{KernelProcess, drain, mock_proc};
use super::*;
use rt::Deferred;
use rt::process::SIGTERM;
use rt::testing::{TempDir, temp_dir};
use rt::time::{advance, mock_now};
use serde_json::json;

fn scratch() -> (TempDir, String) {
    let dir = temp_dir("leftover-work-");
    let path = dir.join("leftover-work.json");
    (dir, path)
}

fn launch(launch_id: &str, recorded_at: &str, sessions: &[(i64, i64)]) -> LeftoverLaunch {
    let sessions = sessions.iter().map(|(sid, leader_starttime)| RecordedSession { sid: *sid, leader_starttime: *leader_starttime }).collect();
    LeftoverLaunch { launch_id: launch_id.into(), recorded_at: recorded_at.into(), sessions }
}

fn swept(found: i64, terminated: i64, killed: i64) -> LeftoverSweepResult {
    LeftoverSweepResult { found, terminated, killed }
}

/// a thread's leftover work is kept per launch, merged by launch, the newest launches only, 0600
#[rt::test]
async fn leftover_work_is_kept_per_launch() {
    let (_dir, path) = scratch();
    record_leftover_work(&path, launch("l1", "t1", &[(10, 100)])).await.unwrap();
    record_leftover_work(&path, launch("l1", "t2", &[(10, 100), (11, 110)])).await.unwrap();
    assert_eq!(read_leftover_work(&path).await, [launch("l1", "t2", &[(10, 100), (11, 110)])]);
    assert_eq!(
        fs::read_file_to_string(&path).await.unwrap(),
        "{\"version\":1,\"launches\":[{\"launchId\":\"l1\",\"recordedAt\":\"t2\",\"sessions\":[{\"sid\":10,\"leaderStarttime\":100},{\"sid\":11,\"leaderStarttime\":110}]}]}\n"
    );
    assert_eq!(fs::stat(&path).await.unwrap().mode & 0o777, 0o600, "as sensitive as the thread dir it lives in");

    for index in 2..=8 + 2 {
        record_leftover_work(&path, launch(&format!("l{index}"), &format!("t{index}"), &[(index * 100, index)])).await.unwrap();
    }
    let kept = read_leftover_work(&path).await;
    assert_eq!(kept.len(), 8, "the last few launches only");
    assert_eq!(kept.last().unwrap().launch_id, "l10", "newest last");
    assert!(!kept.iter().any(|launch| launch.launch_id == "l1"), "the oldest dropped first");
}

/// a launch keeps its newest sessions only
#[rt::test]
async fn a_launch_keeps_its_newest_sessions_only() {
    let (_dir, path) = scratch();
    let many: Vec<_> = (0..64 + 10).map(|index| (index + 2, index)).collect();
    record_leftover_work(&path, launch("l1", "t1", &many)).await.unwrap();
    let launches = read_leftover_work(&path).await;
    assert_eq!(launches[0].sessions.len(), 64);
    assert_eq!(launches[0].sessions.last().unwrap().sid, 64 + 11, "the newest sessions kept");
}

/// a file that is not what this host writes reads as nothing, entry by entry
#[rt::test]
async fn a_foreign_file_reads_as_nothing_entry_by_entry() {
    let (_dir, path) = scratch();
    assert_eq!(read_leftover_work(&path).await, []);
    for contents in ["not json".to_owned(), json!({ "version": 99, "launches": [] }).to_string()] {
        fs::write_file(&path, contents).await.unwrap();
        assert_eq!(read_leftover_work(&path).await, []);
    }
    let mixed = json!({
        "version": 1,
        "launches": [
            { "launchId": "", "recordedAt": "t", "sessions": [] },
            { "launchId": "ok", "recordedAt": "t", "sessions": [{ "sid": 5, "leaderStarttime": 1 }, { "sid": "x" }, { "sid": 1, "leaderStarttime": 2 }] },
            "junk"
        ]
    });
    fs::write_file(&path, mixed.to_string()).await.unwrap();
    let ok = [launch("ok", "t", &[(5, 1)])];
    assert_eq!(read_leftover_work(&path).await, ok, "a session id is a pid above 1, a launch names itself");
    fs::write_file(&path, "{ torn").await.unwrap();
    assert_eq!(read_leftover_work(&path).await, []);
    record_leftover_work(&path, launch("l1", "t", &[(7, 3)])).await.unwrap();
    assert_eq!(read_leftover_work(&path).await.len(), 1, "and is replaced by the next record");
}

/// Not in the TS suite: as there, a recorded starttime that is no whole number matches no live leader.
#[rt::test]
async fn a_fractional_starttime_matches_no_live_leader() {
    let (_dir, path) = scratch();
    let file = json!({ "version": 1, "launches": [{ "launchId": "l", "sessions": [{ "sid": 200, "leaderStarttime": 20.5 }] }] });
    fs::write_file(&path, file.to_string()).await.unwrap();
    let environ = "ORQUESTER_AGENT_LAUNCH=l\0".to_owned();
    let proc = mock_proc([(200, KernelProcess { environ, starttime: 20, sid: 200, ..Default::default() })]);
    assert_eq!(sweep_leftover_work(&path, SweepLeftoverWorkOptions::default()).await, swept(0, 0, 0));
    assert!(proc.signals.borrow().is_empty());
}

/// a record never recreates a thread directory that is gone — no ghost thread at the next boot
#[rt::test]
async fn a_record_never_recreates_a_thread_directory() {
    let (dir, path) = scratch();
    fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await.unwrap();
    record_leftover_work(&path, launch("late", "t", &[(9, 1)])).await.unwrap();
    assert!(!fs::exists(&dir).await, "the store deleted the thread: a late record writes nothing");
    assert_eq!(read_leftover_work(&path).await, []);
}

/// a record whose write fails leaves no temp file behind (the disk is full past one block: this test runs itself again in a
/// process whose files may not grow further)
#[rt::test]
async fn a_record_whose_write_fails_leaves_no_temp_file_behind() {
    const LIMITED: &str = "ORQ_LEFTOVER_WORK_TEST_LIMITED";
    let mut env = rt::process::env();
    if env.insert(LIMITED.into(), "1".into()).is_none() {
        let this = format!("{}::a_record_whose_write_fails_leaves_no_temp_file_behind", module_path!().split_once("::").unwrap().1);
        let args = ["-c", r#"trap "" XFSZ; ulimit -f 1; exec "$0" --exact "$1""#, &rt::process::exec_path(), &this];
        let ran = rt::process::exec_file_sync("sh", &args, rt::process::SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap();
        assert!(ran.contains("1 passed"), "{ran}");
        return;
    }
    let (dir, path) = scratch();
    let error = record_leftover_work(&path, launch(&"l".repeat(4096), "t", &[(9, 1)])).await.unwrap_err();
    assert_eq!(error.code(), Some("EFBIG"));
    assert!(fs::readdir(&dir).await.unwrap().is_empty());
}

/// concurrent records of one thread are serialised: none is lost
#[rt::test]
async fn concurrent_records_are_serialised() {
    let (_dir, path) = scratch();
    let records = (0..6).map(|index| {
        let path = path.clone();
        async move { record_leftover_work(&path, launch(&format!("l{index}"), &format!("t{index}"), &[(100 + index, index)])).await }
    });
    rt::promise::all(records).await.unwrap();
    assert_eq!(read_leftover_work(&path).await.len(), 6);
    assert!(WRITES.with(|writes| writes.pending().is_empty()));
}

/// the sweep stops each launch's work by its own marker and sessions — nothing else — then forgets it
#[rt::test]
async fn the_sweep_stops_each_launchs_work_then_forgets_it() {
    let (_dir, path) = scratch();
    record_leftover_work(&path, launch("old", "t1", &[(200, 20)])).await.unwrap();
    record_leftover_work(&path, launch("newer", "t2", &[(300, 30)])).await.unwrap();
    let marked = |launch: &str, starttime, sid| KernelProcess {
        environ: format!("PATH=/bin\0ORQUESTER_AGENT_LAUNCH={launch}\0"),
        starttime,
        sid,
        ..Default::default()
    };
    let dying = |row| KernelProcess { dies_on: Some(SIGTERM), ..row };
    let proc = mock_proc([
        (200, dying(marked("old", 20, 200))),
        (201, dying(marked("old", 21, 200))),
        (300, dying(marked("newer", 30, 300))),
        (250, marked("old", 25, 250)),
        (202, marked("someone-else", 22, 200)),
    ]);
    let result = sweep_leftover_work(&path, SweepLeftoverWorkOptions::default()).await;
    let mut signalled: Vec<_> = proc.signals.borrow().iter().map(|(pid, _)| *pid).collect();
    signalled.sort();
    assert_eq!(signalled, [200, 201, 300]);
    assert_eq!(result, swept(3, 3, 0));
    assert!(proc.table.borrow().contains_key(&250) && proc.table.borrow().contains_key(&202));
    assert_eq!(read_leftover_work(&path).await, []);
    assert_eq!(fs::read_file(&path).await.unwrap_err().code(), Some("ENOENT"));
}

/// a close sweeps every remembered launch at once: one grace window, not one per launch
#[rt::test(paused)]
async fn a_close_sweeps_every_launch_at_once() {
    let (_dir, path) = scratch();
    let launches = 8;
    for index in 0..launches {
        record_leftover_work(&path, launch(&format!("l{index}"), &format!("t{index}"), &[(100 + index, index)])).await.unwrap();
    }
    let proc = mock_proc((0..launches).map(|index| {
        let environ = format!("ORQUESTER_AGENT_LAUNCH=l{index}\0");
        (100 + index, KernelProcess { environ, starttime: index, sid: 100 + index, ..Default::default() })
    }));
    let started = Deferred::new();
    let first_signal = started.promise();
    proc.hooks.on_signal(move |_, _| {
        started.resolve(());
    });
    mock_now(0);
    let file = path.clone();
    let running = rt::spawn(async move { sweep_leftover_work(&file, SweepLeftoverWorkOptions { grace_ms: Some(2_000), ..Default::default() }).await });
    first_signal.await;
    drain().await;
    assert_eq!(proc.signals.borrow().iter().filter(|(_, signal)| *signal == SIGTERM).count() as i64, launches);
    advance(2_000).await;
    assert_eq!(running.await, swept(launches, launches, launches));
    assert!(proc.table.borrow().is_empty());
    assert!((2_000..4_000).contains(&rt::time::now_ms()), "one grace window");
}

/// a thread with nothing remembered sweeps nothing, and off Linux nothing is read
#[rt::test]
async fn nothing_remembered_sweeps_nothing() {
    let (_dir, path) = scratch();
    assert_eq!(sweep_leftover_work(&path, SweepLeftoverWorkOptions::default()).await, swept(0, 0, 0));
    record_leftover_work(&path, launch("l", "t", &[(9, 1)])).await.unwrap();
    let proc = mock_proc([]);
    proc.set_platform("darwin");
    assert_eq!(sweep_leftover_work(&path, SweepLeftoverWorkOptions::default()).await, swept(0, 0, 0));
    assert!(proc.reads.borrow().is_empty());
    assert!(proc.signals.borrow().is_empty());
}
