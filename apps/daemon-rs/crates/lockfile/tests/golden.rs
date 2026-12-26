//! The programs of tests/oracle/programs.mjs, which ran on proper-lockfile itself: the same calls to the file system at
//! the same times, and the same outcomes.
use lockfile::{Callback, CheckOptions, LockFs, LockOptions, Release, Retries, RetryOptions, UnlockOptions};
use rt::fs::Stats;
use rt::time::{mock_now, now_ms, sleep};
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const NOW: i64 = 1_700_000_000_250;

/// Directories on a clock of the test's own, with the program's faults.
struct FakeFs {
    log: Rc<RefCell<Vec<Value>>>,
    dirs: RefCell<HashMap<String, i64>>,
    calls: RefCell<HashMap<&'static str, u64>>,
    faults: Vec<(String, u64, String)>,
    coarse: bool,
    latency: i64,
}
impl FakeFs {
    fn keep(&self, ms: i64) -> i64 {
        if self.coarse { ms.div_euclid(1000) * 1000 } else { ms }
    }
    fn call<T: 'static>(&self, op: &'static str, path: &str, extra: Value, done: Callback<T>, act: impl FnOnce() -> Result<T, &'static str>) {
        let call = {
            let mut calls = self.calls.borrow_mut();
            let n = calls.entry(op).or_default();
            *n += 1;
            *n - 1
        };
        let fault = self.faults.iter().find(|f| f.0 == op && f.1 == call).map(|f| f.2.clone());
        let result = match fault {
            Some(code) => Err(code),
            None => act().map_err(str::to_string),
        };
        note(&self.log, json!([op, path, extra, result.as_ref().err().map_or("ok", |e| e)]));
        let answer = result.map_err(|code| Error::new(format!("{code}: {}, {op} '{path}'", rt::error::uv_message(&code))).with_code(code));
        match self.latency {
            0 => done(answer),
            ms => drop(rt::time::set_timeout(ms, move || done(answer))),
        }
    }
}
impl LockFs for FakeFs {
    fn mkdir(&self, path: &str, done: Callback<()>) {
        self.call("mkdir", path, Value::Null, done, || {
            let mut dirs = self.dirs.borrow_mut();
            if dirs.contains_key(path) {
                return Err("EEXIST");
            }
            dirs.insert(path.into(), self.keep(now_ms()));
            Ok(())
        });
    }
    fn realpath(&self, path: &str, done: Callback<String>) {
        self.call("realpath", path, Value::Null, done, || match path {
            "/w/a" | "/w/link" | "/w/../w/a" => Ok("/w/a".into()),
            "/w/b" | "/w/b/" => Ok("/w/b".into()),
            _ => Err("ENOENT"),
        });
    }
    fn stat(&self, path: &str, done: Callback<Stats>) {
        self.call("stat", path, Value::Null, done, || {
            let ms = *self.dirs.borrow().get(path).ok_or("ENOENT")?;
            Ok(Stats { mtime: (ms / 1000, ms % 1000 * 1_000_000).into(), ..Default::default() })
        });
    }
    fn rmdir(&self, path: &str, done: Callback<()>) {
        self.call("rmdir", path, Value::Null, done, || self.dirs.borrow_mut().remove(path).map(drop).ok_or("ENOENT"));
    }
    fn utimes(&self, path: &str, time_ms: i64, done: Callback<()>) {
        self.call("utimes", path, json!(time_ms - NOW), done, || {
            *self.dirs.borrow_mut().get_mut(path).ok_or("ENOENT")? = self.keep(time_ms);
            Ok(())
        });
    }
}

fn note(log: &RefCell<Vec<Value>>, mut what: Value) {
    what.as_array_mut().unwrap().insert(0, json!(now_ms() - NOW));
    log.borrow_mut().push(what);
}
fn failure(e: &Error) -> Value {
    json!({ "error": [e.name(), e.message(), e.code(), e.prop("file")] })
}
async fn told<T: Into<Value>>(log: Rc<RefCell<Vec<Value>>>, what: String, outcome: impl Future<Output = Result<T>>) {
    let value = outcome.await.map_or_else(|e| failure(&e), Into::into);
    note(&log, json!([what, value]));
}

fn text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_string)
}
fn retries(v: &Value) -> Option<Retries> {
    if let Some(n) = v.as_u64() {
        return Some((n as u32).into());
    }
    v.as_object()?;
    Some(Retries::Options(RetryOptions {
        retries: v["retries"].as_u64().map(|n| n as u32),
        factor: v["factor"].as_f64(),
        min_timeout: v["minTimeout"].as_i64(),
        max_timeout: v["maxTimeout"].as_i64(),
        forever: v["forever"] == true,
        max_retry_time: v["maxRetryTime"].as_i64(),
        ..Default::default()
    }))
}

async fn run(program: Value) -> Vec<Value> {
    mock_now(NOW);
    let log: Rc<RefCell<Vec<Value>>> = Rc::default();
    let uncaught = log.clone();
    let _on = rt::tick::on_uncaught(move |e| note(&uncaught, json!(["uncaught", failure(e)])));
    let list = |key: &str| program[key].as_array().unwrap().clone();
    let fake = Rc::new(FakeFs {
        log: log.clone(),
        dirs: RefCell::default(),
        calls: RefCell::default(),
        faults: list("faults").iter().map(|f| (text(f, "op").unwrap(), f["call"].as_u64().unwrap(), text(f, "code").unwrap())).collect(),
        coarse: program["coarse"] == true,
        latency: program["latency"].as_i64().unwrap(),
    });
    let fs: Option<Rc<dyn LockFs>> = Some(fake.clone());
    let releases: Rc<RefCell<HashMap<i64, Release>>> = Rc::default();
    for step in list("steps") {
        sleep(NOW + step["at"].as_i64().unwrap() - now_ms()).await;
        let (o, id) = (&step["options"], step["id"].as_i64().unwrap_or(-1));
        let (file, path) = (text(&step, "file").unwrap_or_default(), text(&step, "path").unwrap_or_default());
        let (realpath, lockfile_path, stale) = (o["realpath"].as_bool(), text(o, "lockfilePath"), o["stale"].as_i64());
        let log = log.clone();
        match step["do"].as_str().unwrap() {
            "lock" => {
                let lost = log.clone();
                let options = LockOptions {
                    stale,
                    update: o["update"].as_i64(),
                    retries: retries(&o["retries"]),
                    realpath,
                    fs: fs.clone(),
                    on_compromised: (o["quiet"] == true).then(|| Rc::new(move |e: &Error| note(&lost, json!([format!("compromised {id}"), failure(e)]))) as _),
                    lockfile_path,
                };
                let releases = releases.clone();
                let taken = async move {
                    let release = lockfile::lock(&file, options).await?;
                    releases.borrow_mut().insert(id, release);
                    Ok("held")
                };
                rt::spawn(told(log, format!("lock {id}"), taken)).detach();
            }
            "release" => {
                if let Some(release) = releases.borrow().get(&id).cloned() {
                    rt::spawn(told(log, format!("release {id}"), async move { release.release().await })).detach();
                }
            }
            "unlock" => {
                let options = UnlockOptions { realpath, fs: fs.clone(), lockfile_path };
                rt::spawn(told(log, format!("unlock {file}"), async move { lockfile::unlock(&file, options).await })).detach();
            }
            "check" => {
                let options = CheckOptions { stale, realpath, fs: fs.clone(), lockfile_path };
                rt::spawn(told(log, format!("check {file}"), async move { lockfile::check(&file, options).await })).detach();
            }
            other => {
                let aged = fake.keep(now_ms() - step["age"].as_i64().unwrap());
                let mut dirs = fake.dirs.borrow_mut();
                match other {
                    "mkdir" => drop(dirs.insert(path, aged)),
                    "rmdir" => drop(dirs.remove(&path)),
                    _ => drop(dirs.entry(path).and_modify(|ms| *ms = aged)),
                }
            }
        }
    }
    sleep(NOW + program["end"].as_i64().unwrap() - now_ms()).await;
    for _ in 0..20 {
        rt::promise::tick().await;
    }
    log.take()
}

/// By time; a `minTimeout` above `maxTimeout` always fails the lock here, where the original throws it from the
/// callback of an `fs.realpath` that took its time and never answers.
fn comparable(log: Vec<Value>) -> Vec<String> {
    let mut lines: Vec<(i64, String)> = log.iter().map(|l| (l[0].as_i64().unwrap(), l.to_string())).filter(|(_, l)| !l.contains("minTimeout is")).collect();
    lines.sort();
    lines.into_iter().map(|(_, l)| l).collect()
}

#[test]
fn programs_run_as_on_proper_lockfile() {
    let file = std::env::var("LOCKFILE_PROGRAMS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/programs.json").into());
    let programs: Vec<(Value, Vec<Value>)> = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert!(programs.len() >= 200);
    for (i, (program, want)) in programs.into_iter().enumerate() {
        let given = program.clone();
        // A thread each: the locks of one are no business of the next.
        let got = std::thread::spawn(move || rt::runtime::run_test(true, run(given))).join().unwrap();
        let (got, want) = (comparable(got), comparable(want));
        if let Some(at) = (0..got.len().max(want.len())).find(|i| got.get(*i) != want.get(*i)) {
            panic!("program {i} {program:#}\nup to {:#?}\nwant {:?}\n got {:?}", &want[at.saturating_sub(6)..at], want.get(at), got.get(at));
        }
    }
}
