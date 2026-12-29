//! Runs the scenarios of `tests/oracle/fs-watch.mjs`, recorded on Linux; macOS tells other events and later, so it has a test of its own.
use super::fs_test::root;
use super::*;
use rt_core::abort::AbortController;
use rt_core::runtime::run_test;
use rt_core::time::sleep;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// Until nothing happens any more: only then does the test's clock move.
async fn settle() {
    sleep(1).await;
}

async fn run(root: &str, ops: &Value) -> Value {
    sync::mkdir(&format!("{root}/d/e"), MkdirOptions::RECURSIVE).unwrap();
    for f in ["a", "d/f", "d/e/x"] {
        sync::write_file(&format!("{root}/{f}"), f).unwrap();
    }
    sync::symlink("d", &format!("{root}/l")).unwrap();
    let log = Rc::new(RefCell::new(Vec::<Value>::new()));
    let say = |line: Value| log.borrow_mut().push(line);
    let _uncaught = {
        let (log, root) = (log.clone(), root.to_owned());
        rt_core::tick::on_uncaught(move |e| log.borrow_mut().push(json!(["uncaught", e.message().replace(&root, "$")])))
    };
    let mut watchers: Vec<Option<FsWatcher>> = Vec::new();
    for op in ops.as_array().unwrap() {
        let (name, x, y) = (op[0].as_str().unwrap(), op[1].as_str().unwrap_or(""), op[2].as_str().unwrap_or(""));
        let full = |p: &str| if p.is_empty() { root.to_owned() } else { format!("{root}/{p}") };
        let f = full(x);
        let done = match name {
            "write" => sync::write_file(&f, "text"),
            "append" => sync::append_file(&f, "more"),
            "unlink" => sync::unlink(&f),
            "mkdir" => sync::mkdir(&f, MkdirOptions::new()).map(drop),
            "mkdirp" => sync::mkdir(&format!("{f}/p/q"), MkdirOptions::RECURSIVE).map(drop),
            "rmdir" => sync::rmdir(&f),
            "rm" => sync::rm(&f, RmOptions::RECURSIVE_FORCE),
            "rename" => sync::rename(&f, &full(y)),
            "symlink" => sync::symlink(y, &f),
            "chmod" => sync::chmod(&f, 0o750),
            "utimes" => sync::utimes(&f, 1, 1),
            "wait" => {
                settle().await;
                Ok(())
            }
            "close" => {
                if let Some(w) = watchers.iter_mut().rev().find_map(Option::take) {
                    w.close();
                }
                Ok(())
            }
            _ => {
                let (n, l) = (watchers.len(), log.clone());
                let options = WatchOptions { recursive: op[2] == true, ..Default::default() };
                watch(&f, options, move |e| l.borrow_mut().push(json!([n, e.event_type, e.filename]))).map(|w| {
                    let l = log.clone();
                    w.on_close(move || l.borrow_mut().push(json!([n, "close"])));
                    let (l, root) = (log.clone(), root.to_owned());
                    w.on_error(move |e| l.borrow_mut().push(json!([n, "error", e.message().replace(&root, "$")])));
                    watchers.push(Some(w));
                })
            }
        };
        let done = match done {
            Err(e) if name == "watch" => {
                let p = |k: &str| e.prop(k).cloned().unwrap_or_default();
                let all = json!([e.code(), e.message(), p("syscall"), p("path"), p("filename"), p("errno")]);
                serde_json::from_str(&all.to_string().replace(root, "$")).unwrap()
            }
            done => json!(done.err().map(|e| e.code().map(str::to_owned))),
        };
        say(json!([format!("{name}:"), done]));
    }
    watchers.into_iter().flatten().for_each(|w| w.close());
    settle().await;
    log.take().into()
}

/// The log with what is told between an `rm` and the next wait's end in one order: `rm` takes a folder's entries as the
/// disk lists them, which differs from one disk to another.
#[cfg(target_os = "linux")]
fn any_order_after_rm(log: &Value) -> Vec<Value> {
    let mut log = log.as_array().unwrap().clone();
    for group in log.split_inclusive_mut(|line| line[0] == "wait:") {
        if let Some(rm) = group.iter().position(|line| line[0] == "rm:") {
            for told in group[rm..].split_mut(|line| line[0].is_string()) {
                told.sort_by_key(Value::to_string);
            }
        }
    }
    log
}

#[cfg(target_os = "linux")]
#[test]
fn watchers_tell_what_node_does() {
    // SAFETY: the mask the golden scenarios ran under; every test here sets the same.
    unsafe { libc::umask(0o022) };
    let golden = std::env::var("RT_FS_WATCH").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/fs-watch.json").into());
    let cases: Vec<(Value, Value)> = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    let base = root("watch");
    let mut wrong = Vec::new();
    run_test(true, async {
        for (n, (ops, want)) in cases.iter().enumerate() {
            let got = run(&format!("{base}/{n}"), ops).await;
            if any_order_after_rm(&got) != any_order_after_rm(want) {
                wrong.push(format!("{ops}\n  node {want}\n  port {got}"));
            }
        }
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
    wrong.sort_by_key(String::len);
    let shown = wrong[..wrong.len().min(12)].join("\n");
    assert!(wrong.is_empty(), "{} of {} differ\n{shown}", wrong.len(), cases.len());
}

#[cfg(target_os = "linux")]
#[test]
fn watching_ends_with_its_signal() {
    let base = root("watching");
    run_test(true, async {
        let abort = AbortController::new();
        let mut events = watch_events(&base, WatchOptions { signal: Some(abort.signal()), ..Default::default() });
        let (first, ()) = tokio::join!(events.next(), async { sync::write_file(&format!("{base}/a"), "").unwrap() });
        assert_eq!(first.unwrap().unwrap(), FsEvent { event_type: "rename", filename: "a".into() });
        let (second, ()) = tokio::join!(events.next(), async { abort.abort() });
        let e = second.unwrap().unwrap_err();
        assert_eq!((e.name(), e.code()), ("AbortError", Some("ABORT_ERR")));
        assert!(events.next().await.is_none());

        let mut none = watch_events(&format!("{base}/none"), WatchOptions::default());
        let e = none.next().await.unwrap().unwrap_err();
        assert_eq!(e.message(), format!("ENOENT: no such file or directory, watch '{base}/none'"));

        let abort = AbortController::new();
        let told = Rc::new(RefCell::new(Vec::new()));
        let t = told.clone();
        let options = WatchOptions { signal: Some(abort.signal()), recursive: true };
        let watcher = watch(&base, options, move |e| t.borrow_mut().push(e.filename.clone())).unwrap();
        let t = told.clone();
        watcher.on_close(move || t.borrow_mut().push("closed".into()));
        abort.abort();
        sync::write_file(&format!("{base}/b"), "").unwrap();
        settle().await;
        assert_eq!(*told.borrow(), ["closed"]);
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}

/// Real files and the real clock: FSEvents comes from another process, about 50 ms later.
#[cfg(target_os = "macos")]
#[test]
fn directories_trees_and_files_are_watched() {
    async fn until(events: &mut WatchEvents, event_type: &str, filename: &str) {
        loop {
            let e = events.next().await.unwrap().unwrap();
            if (e.event_type, e.filename.as_str()) == (event_type, filename) {
                return;
            }
            // Never from below a directory watched without `recursive`.
            assert!(!e.filename.contains('/') || filename.contains('/'), "{e:?}");
        }
    }
    let base = root("watched");
    run_test(false, async {
        sync::mkdir(&format!("{base}/d"), MkdirOptions::new()).unwrap();
        sync::write_file(&format!("{base}/d/f"), "f").unwrap();
        let abort = AbortController::new();
        let options = |recursive| WatchOptions { signal: Some(abort.signal()), recursive };
        let mut plain = watch_events(&base, options(false));
        let mut tree = watch_events(&base, options(true));
        let mut file = watch_events(&format!("{base}/d/f"), options(false));
        let write = async {
            // Past what the stream still tells of the files made before it.
            sleep(500).await;
            sync::write_file(&format!("{base}/d/new"), "x").unwrap();
            sync::append_file(&format!("{base}/d/f"), "more").unwrap();
            sync::write_file(&format!("{base}/a"), "x").unwrap();
        };
        tokio::join!(until(&mut plain, "rename", "a"), until(&mut tree, "rename", "d/new"), until(&mut file, "change", "f"), write);
        let gone = async { sync::unlink(&format!("{base}/d/f")).unwrap() };
        tokio::join!(until(&mut file, "rename", "f"), until(&mut tree, "rename", "d/f"), gone);
        abort.abort();
        for events in [&mut plain, &mut tree, &mut file] {
            while let Some(e) = events.next().await {
                assert!(e.is_ok() || e.unwrap_err().code() == Some("ABORT_ERR"));
            }
        }
        let mut none = watch_events(&format!("{base}/none"), WatchOptions::default());
        let e = none.next().await.unwrap().unwrap_err();
        assert_eq!(e.message(), format!("ENOENT: no such file or directory, watch '{base}/none'"));
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}

/// Whether it is made right after `watch` returned, or while the stream is made anew for another directory.
#[cfg(target_os = "macos")]
#[test]
fn no_change_is_missed_while_a_watch_begins() {
    let base = root("at-once");
    run_test(false, async {
        let missing = Rc::new(RefCell::new(std::collections::BTreeSet::new()));
        let all_told = Rc::new(tokio::sync::Notify::new());
        let mut watchers = Vec::new();
        for n in 0..20 {
            let dir = format!("{base}/{n}");
            sync::mkdir(&dir, MkdirOptions::new()).unwrap();
            let (m, a) = (missing.clone(), all_told.clone());
            let told = move |e: &FsEvent| {
                m.borrow_mut().remove(&(n, e.filename.clone()));
                if m.borrow().is_empty() {
                    a.notify_one();
                }
            };
            watchers.push(watch(&dir, WatchOptions::default(), told).unwrap());
            for watched in 0..=n {
                missing.borrow_mut().insert((watched, n.to_string()));
                sync::write_file(&format!("{base}/{watched}/{n}"), "x").unwrap();
            }
        }
        tokio::select! {
            () = all_told.notified() => {}
            () = sleep(30_000) => panic!("not told: {:?}", missing.borrow()),
        }
        for w in &watchers {
            w.close();
        }
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}
