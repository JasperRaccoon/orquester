//! Runs the scenarios of `tests/oracle/fs-watch.mjs`.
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
            if got != *want {
                wrong.push(format!("{ops}\n  node {want}\n  port {got}"));
            }
        }
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
    wrong.sort_by_key(String::len);
    let shown = wrong[..wrong.len().min(12)].join("\n");
    assert!(wrong.is_empty(), "{} of {} differ\n{shown}", wrong.len(), cases.len());
}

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
