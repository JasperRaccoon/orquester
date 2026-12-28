//! On the real file system, against proper-lockfile in a Node beside this process.
use lockfile::*;
use rt::Error;
use rt::fs::{FileTime, Stats, sync};
use rt::process::{self, Signal};
use rt::testing::temp_dir;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

fn node(file: &str, what: &str) -> Child {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/contend.mjs");
    Command::new(process::node_path()).args([script, file, what]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("node")
}
fn first_line(child: &mut Child) -> String {
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    line.trim().into()
}
fn quickly() -> LockOptions {
    LockOptions { retries: Some(RetryOptions { retries: Some(20_000), min_timeout: Some(1), max_timeout: Some(3), ..Default::default() }.into()), ..Default::default() }
}

#[rt::test]
async fn a_node_process_and_this_one_shut_each_other_out() {
    let dir = temp_dir("lockfile-");
    let file = dir.write("counter", "0");
    let nodes: Vec<Child> = (0..3).map(|_| node(&file, "60")).collect();
    let ours = (0..3).map(|_| {
        let file = file.clone();
        async move {
            for _ in 0..60 {
                let release = lock(&file, quickly()).await.unwrap();
                let n: i64 = rt::fs::read_file_to_string(&file).await.unwrap().parse().unwrap();
                rt::fs::write_file(&file, (n + 1).to_string()).await.unwrap();
                release.release().await.unwrap();
            }
        }
    });
    rt::promise::all_settled(ours).await;
    let ended = rt::blocking(move || Ok(nodes.into_iter().map(|mut c| c.wait().unwrap().success()).collect::<Vec<_>>())).await.unwrap();
    assert_eq!(ended, [true; 3]);
    assert_eq!(sync::read_file_to_string(&file).unwrap(), "360");
    assert!(!sync::exists(&format!("{file}.lock")));
}

#[rt::test]
async fn a_lock_node_holds_is_held_until_it_lets_go_or_is_long_dead() {
    let dir = temp_dir("lockfile-");
    let (file, at) = (dir.write("a", ""), dir.join("a.lock"));
    let mut holder = node(&file, "hold");
    assert_eq!(first_line(&mut holder), "held");
    assert!(check(&file, CheckOptions::default()).await.unwrap());
    let e = lock(&file, LockOptions::default()).await.unwrap_err();
    assert_eq!((e.code(), e.message(), e.prop("file")), (Some("ELOCKED"), "Lock file is already being held", Some(&json!(file))));
    drop(holder.stdin.take());
    holder.wait().unwrap();
    assert!(!check(&file, CheckOptions::default()).await.unwrap());

    let mut dead = node(&file, "hold");
    assert_eq!(first_line(&mut dead), "held");
    dead.kill().unwrap();
    dead.wait().unwrap();
    assert!(check(&file, CheckOptions::default()).await.unwrap());
    let old = FileTime::date(rt::time::now_ms() - 11_000);
    sync::utimes(&at, old, old).unwrap();
    assert!(!check(&file, CheckOptions::default()).await.unwrap());
    let ours = lock(&file, LockOptions::default()).await.unwrap();
    // And Node waits for ours.
    let mut waits = node(&file, "1");
    sync::write_file(&file, "41").unwrap();
    ours.release().await.unwrap();
    assert!(waits.wait().unwrap().success());
    assert_eq!(sync::read_file_to_string(&file).unwrap(), "42");
    assert_eq!(ours.release().await.unwrap_err().code(), Some("ERELEASED"));
}

#[rt::test]
async fn failures_read_as_in_node() {
    let dir = temp_dir("lockfile-");
    let file = dir.write("a", "");
    let want = node(&file, "errors").wait_with_output().unwrap().stdout;
    let want: Value = serde_json::from_slice(&want).unwrap();
    fn told<T>(r: rt::Result<T>, ok: &str) -> Value {
        r.map_or_else(|e| json!([e.message(), e.code(), e.prop("file")]), |_| json!(ok))
    }
    let (none, below) = (format!("{file}.none"), format!("{file}/x"));
    let as_given = || LockOptions { realpath: Some(false), ..Default::default() };
    let got = json!([
        told(lock(&none, LockOptions::default()).await, "function"),
        told(lock(&below, as_given()).await, "function"),
        told(lock(&format!("{none}/x"), as_given()).await, "function"),
        told(unlock(&none, UnlockOptions::default()).await, "undefined"),
        told(unlock(&file, UnlockOptions::default()).await, "undefined"),
        told(check(&none, CheckOptions::default()).await, "boolean"),
        told(check(&below, CheckOptions { realpath: Some(false), ..Default::default() }).await, "boolean"),
        told(check(&file, CheckOptions::default()).await, "boolean"),
        told(lock(&file, LockOptions { lockfile_path: Some(file.clone()), ..Default::default() }).await, "function"),
    ]);
    assert_eq!(got, want);
}

#[rt::test]
async fn the_sync_api() {
    let dir = temp_dir("lockfile-");
    let file = dir.write("a", "");
    let release = lock_sync(&file, LockOptions::default()).unwrap();
    assert!(check_sync(&file, CheckOptions::default()).unwrap());
    assert_eq!(lock_sync(&file, LockOptions::default()).unwrap_err().code(), Some("ELOCKED"));
    assert_eq!(lock_sync(&file, quickly()).unwrap_err().message(), "Cannot use retries with the sync api");
    release.release_sync().unwrap();
    assert!(!check_sync(&file, CheckOptions::default()).unwrap());
    lock_sync(&file, LockOptions { retries: Some(0.into()), ..Default::default() }).unwrap();
    unlock_sync(&file, UnlockOptions::default()).unwrap();
    assert_eq!(unlock_sync(&file, UnlockOptions::default()).unwrap_err().code(), Some("ENOTACQUIRED"));
}

/// The scenario of claude-json.test.ts: another process took the lock over while its holder was busy.
#[rt::test]
async fn a_tick_reports_a_lost_lock_before_it_returns() {
    struct TakenOver(Rc<Cell<bool>>);
    impl LockFs for TakenOver {
        fn stat(&self, path: &str, done: Callback<Stats>) {
            match self.0.get() && path.ends_with(".lock") {
                true => done(Err(Error::new("gone").with_code("ENOENT"))),
                false => NodeFs.stat(path, done),
            }
        }
    }
    let dir = temp_dir("lockfile-");
    let file = dir.join("not-there-yet");
    let (gone, lost) = (Rc::new(Cell::new(false)), Rc::new(RefCell::new(Vec::new())));
    let seen = lost.clone();
    let release = lock(
        &file,
        LockOptions { realpath: Some(false), stale: Some(10_000), ..Default::default() }.merge(LockOptions {
            fs: Some(Rc::new(TakenOver(gone.clone()))),
            on_compromised: Some(Rc::new(move |e| seen.borrow_mut().push((e.message().to_string(), e.code().map(str::to_string))))),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    gone.set(true);
    // The lock is refreshed after 5 s. The time the test itself has taken counts too.
    testing::tick(1_000);
    assert!(lost.borrow().is_empty());
    testing::tick(10_000);
    assert_eq!(*lost.borrow(), [("gone".to_string(), Some("ECOMPROMISED".to_string()))]);
    assert_eq!(release.release().await.unwrap_err().code(), Some("ERELEASED"));
}

/// Not a test of its own: what the next one runs in a process it can end.
#[rt::test]
async fn child_that_holds_a_lock() {
    let (Some(file), Some(end)) = (rt::env::get("LOCKFILE_TEST_FILE"), rt::env::get("LOCKFILE_TEST_END")) else { return };
    let _release = lock(&file, LockOptions::default()).await.unwrap();
    match end.as_str() {
        "exit" => process::exit(7),
        "signal" => process::kill(process::pid(), Signal::parse("SIGHUP").unwrap()).unwrap(),
        // Somebody else handles it, and leaves the lock where it is.
        _ => {
            process::on_signal(Signal::parse("SIGHUP").unwrap(), |_| std::process::exit(9)).unwrap();
            process::kill(process::pid(), Signal::parse("SIGHUP").unwrap()).unwrap();
        }
    }
    std::future::pending::<()>().await;
}

#[test]
fn locks_go_with_the_process() {
    let dir = temp_dir("lockfile-");
    let file = dir.write("a", "");
    let ended = |how: &str| {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "child_that_holds_a_lock"]).envs([("LOCKFILE_TEST_FILE", file.as_str()), ("LOCKFILE_TEST_END", how)]);
        child.stdout(Stdio::null()).status().unwrap()
    };
    assert_eq!(ended("exit").code(), Some(7));
    assert!(!sync::exists(&dir.join("a.lock")));
    assert_eq!(ended("signal").signal(), Some(1));
    assert!(!sync::exists(&dir.join("a.lock")));
    assert_eq!(ended("handled").code(), Some(9));
    assert!(sync::exists(&dir.join("a.lock")));
}
