//! Runs `oracle/process-scenarios.json` and compares with what Node did (`golden/process.json`).
use futures::FutureExt;
use rt_core::abort::AbortController;
use rt_core::runtime::run_test;
use rt_core::time::set_timeout;
use rt_core::{Env, Error};
use rt_process::process::*;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn fill(v: &Value) -> String {
    match v.get("repeat") {
        Some(r) => r[0].as_str().unwrap().repeat(r[1].as_u64().unwrap() as usize),
        None => v.as_str().unwrap().to_string(),
    }
}
fn args(s: &Value) -> Vec<String> {
    s["args"].as_array().map(|a| a.iter().map(fill).collect()).unwrap_or_default()
}
fn environment(o: &Value) -> Option<Env> {
    Some(o["env"].as_object()?.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect())
}
fn stdio(o: &Value) -> StdioOptions {
    let one = |v: &Value| match v.as_str() {
        Some("ignore") => Stdio::Ignore,
        _ => Stdio::Pipe,
    };
    match &o["stdio"] {
        Value::Array(a) => a.iter().map(one).collect::<Vec<_>>().into(),
        Value::Null => StdioOptions::default(),
        v => one(v).into(),
    }
}
fn shell(o: &Value) -> Shell {
    match &o["shell"] {
        Value::String(p) => Shell::Path(p.clone()),
        Value::Bool(true) => Shell::Default,
        _ => Shell::No,
    }
}
fn text(v: &Value) -> Option<String> {
    v.as_str().map(Into::into)
}
fn signal(v: &Value) -> Option<Signal> {
    v.as_str().map(|s| Signal::parse(s).unwrap())
}
fn id(v: &Value) -> Option<u32> {
    v.as_u64().map(|v| v as u32)
}
/// Long texts as the oracle prints them.
fn cut(s: &str) -> Value {
    let units = s.encode_utf16().count();
    if units > 2000 { format!("{units}:{}", s.chars().take(20).collect::<String>()).into() } else { s.into() }
}

fn shown(e: &Error) -> Value {
    let mut out = Map::new();
    out.insert("name".into(), e.name().into());
    out.insert("message".into(), e.message().into());
    out.insert("code".into(), e.code().map(Value::from).or_else(|| e.prop("code").cloned()).unwrap_or(Value::Null));
    for k in ["errno", "syscall", "path", "spawnargs", "killed", "signal", "cmd", "stdout", "stderr", "status"] {
        if let Some(v) = e.prop(k) {
            out.insert(k.into(), v.as_str().map_or_else(|| v.clone(), cut));
        }
    }
    if let Some(c) = e.cause() {
        out.insert("cause".into(), c.to_string().into());
    }
    Value::Object(out)
}

async fn run_spawn(s: &Value) -> Value {
    let o = &s["options"];
    let abort = AbortController::new();
    let options = SpawnOptions {
        cwd: text(&o["cwd"]),
        env: environment(o),
        stdio: stdio(o),
        detached: o["detached"] == true,
        uid: id(&o["uid"]),
        gid: None,
        argv0: text(&o["argv0"]),
        shell: shell(o),
        signal: s["abort"].is_string().then(|| abort.signal()),
        kill_signal: signal(&o["killSignal"]),
        timeout: o["timeout"].as_i64().unwrap_or(0),
    };
    if s["abort"] == "before" {
        abort.abort_with(Error::new("why"));
    }
    let child = match spawn(s["file"].as_str().unwrap(), &args(s), options) {
        Ok(c) => c,
        Err(e) => return json!({ "throws": shown(&e) }),
    };
    let at_once = json!({
        "pid": child.pid.is_some(), "exitCode": child.exit_code(), "signalCode": child.signal_code(), "killed": child.killed(),
        "spawnfile": child.spawnfile, "spawnargs": child.spawnargs, "stdio": child.stdio.iter().map(Option::is_some).collect::<Vec<_>>(),
    });
    let events: Rc<RefCell<Vec<Value>>> = Rc::default();
    let kills: Rc<RefCell<Vec<bool>>> = Rc::default();
    let output: Rc<RefCell<Map<String, Value>>> = Rc::default();
    let log = |v: fn(&Error) -> Value| {
        let events = events.clone();
        move |e: &Error| events.borrow_mut().push(v(e))
    };
    let done: Rc<RefCell<Vec<&str>>> = Rc::default();
    let act = {
        let (kills, child, kill, on) = (kills.clone(), child.clone(), s["kill"].clone(), s["abort"].clone());
        move |when: &'static str| {
            if done.borrow().contains(&when) {
                return;
            }
            done.borrow_mut().push(when);
            if kill["on"] == when {
                let with = signal(&kill["signal"]).unwrap_or(Signal::NONE);
                let sent = child.kill(with);
                kills.borrow_mut().push(sent);
            }
            if on == when {
                abort.abort_with(Error::new("why"));
            }
        }
    };
    let (ev, a) = (events.clone(), act.clone());
    child.on_spawn(move || {
        ev.borrow_mut().push(json!(["spawn"]));
        a("spawn");
    });
    child.on_error(log(|e| json!(["error", shown(e)])));
    let ev = events.clone();
    child.on_exit(move |code, signal| ev.borrow_mut().push(json!(["exit", code, signal])));
    let read = s["read"].as_array().map_or(vec![1, 2], |r| r.iter().map(|i| i.as_u64().unwrap() as usize).collect());
    for i in read {
        let Some(Some(stream)) = child.stdio.get(i) else { continue };
        output.borrow_mut().insert(i.to_string(), "".into());
        stream.set_encoding_utf8();
        let (output, act) = (output.clone(), act.clone());
        stream.on_text(move |d| {
            if let Some(Value::String(o)) = output.borrow_mut().get_mut(&i.to_string()) {
                o.push_str(d);
            }
            act("data");
        });
    }
    if let Some(i) = &child.stdin {
        i.on_error(log(|e| json!(["stdin error", shown(e)])));
        if !s["stdin"].is_null() {
            i.end_with(fill(&s["stdin"]));
        }
    }
    for (i, t) in s["write"].as_object().into_iter().flatten() {
        child.stdio[i.parse::<usize>().unwrap()].as_ref().unwrap().end_with(t.as_str().unwrap());
    }
    let closed = rt_core::Deferred::new();
    let promise = closed.promise();
    let (ev, k, c) = (events.clone(), kills.clone(), child.clone());
    child.on_close(move |code, signal| {
        ev.borrow_mut().push(json!(["close", code, signal]));
        k.borrow_mut().push(c.kill(SIGTERM));
        closed.resolve(());
    });
    promise.await;
    rt_core::promise::tick().await;
    let output: Map<String, Value> = output.borrow().iter().map(|(k, v)| (k.clone(), cut(v.as_str().unwrap()))).collect();
    json!({
        "atOnce": at_once, "events": *events.borrow(), "output": output, "kills": *kills.borrow(), "exitCode": child.exit_code(),
        "signalCode": child.signal_code(), "killed": child.killed(), "stdinDestroyed": child.stdin.as_ref().map(|s| s.destroyed()),
    })
}

async fn run_exec(s: &Value) -> Value {
    let o = &s["options"];
    let abort = AbortController::new();
    let options = ExecFileOptions {
        cwd: text(&o["cwd"]),
        timeout: o["timeout"].as_i64().unwrap_or(0),
        max_buffer: o["maxBuffer"].as_u64().map(|n| n as usize),
        kill_signal: signal(&o["killSignal"]),
        signal: (!s["abort"].is_null()).then(|| abort.signal()),
        shell: shell(o),
        ..Default::default()
    };
    if let Some(ms) = s["abort"].as_i64() {
        set_timeout(ms, move || abort.abort_with(Error::new("why")));
    } else if s["abort"] == "before" {
        abort.abort_with(Error::new("why"));
    }
    let file = s["file"].as_str().unwrap();
    let running = if s["kind"] == "exec" { exec(file, options) } else { exec_file(file, &args(s), options) };
    if !s["stdin"].is_null() {
        running.child.as_ref().unwrap().stdin().end_with(fill(&s["stdin"]));
    }
    match running.await {
        Ok(o) => json!({ "ok": { "stdout": cut(&o.stdout), "stderr": cut(&o.stderr) } }),
        Err(e) => json!({ "error": shown(&e) }),
    }
}

fn run_sync(s: &Value) -> Value {
    let o = &s["options"];
    let options = SpawnSyncOptions {
        cwd: text(&o["cwd"]),
        stdio: stdio(o),
        input: (!o["input"].is_null()).then(|| fill(&o["input"]).into_bytes()),
        timeout: o["timeout"].as_i64().unwrap_or(0),
        max_buffer: if o["maxBuffer"] == "Infinity" { Some(usize::MAX) } else { o["maxBuffer"].as_u64().map(|n| n as usize) },
        shell: shell(o),
        ..Default::default()
    };
    let file = s["file"].as_str().unwrap();
    let done = match s["kind"].as_str().unwrap() {
        "execFileSync" => exec_file_sync(file, &args(s), options),
        _ => match spawn_sync(file, &args(s), options) {
            Ok(r) => {
                return json!({
                    "pid": r.pid > 0, "status": r.status, "signal": r.signal, "stdout": r.stdout_text(), "stderr": r.stderr_text(),
                    "error": r.error.as_ref().map(shown),
                });
            }
            Err(e) => Err(e),
        },
    };
    match done {
        Ok(out) => json!({ "ok": out }),
        Err(e) => json!({ "error": shown(&e) }),
    }
}

#[test]
fn children_behave_as_nodes() {
    let scenarios: Vec<Value> = serde_json::from_str(include_str!("oracle/process-scenarios.json")).unwrap();
    let golden: Value = serde_json::from_str(include_str!("golden/process.json")).unwrap();
    let mut wrong = vec![];
    for s in &scenarios {
        let name = s["name"].as_str().unwrap();
        let mut want = golden[name].clone();
        if name.starts_with("execFileSync missing") {
            // Node leaves them undefined; here they are empty.
            want["error"]["stdout"] = "".into();
            want["error"]["stderr"] = "".into();
        }
        let got = run_test(false, async {
            match s["kind"].as_str().unwrap() {
                "spawn" => run_spawn(s).await,
                "exec" | "execFile" => run_exec(s).await,
                _ => run_sync(s),
            }
        });
        if got != want {
            wrong.push(format!("{name}\n  node: {want}\n  rust: {got}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_group_dies_with_its_negative_pid() {
    run_test(false, async {
        let child = spawn("/bin/sh", &["-c", "sleep 60 & echo $!; wait"], SpawnOptions { detached: true, ..Default::default() }).unwrap();
        let line = child.stdout().once_data().await.unwrap();
        let grandchild: i64 = String::from_utf8_lossy(&line).trim().parse().unwrap();
        kill(grandchild, 0).unwrap();
        kill(-child.pid.unwrap(), SIGKILL).unwrap();
        // The grandchild holds the pipe: `close` proves that it is gone too.
        let end = child.close_event().await.unwrap();
        assert_eq!((end.code, end.signal), (None, Some(SIGKILL)));
        let e = kill(child.pid.unwrap(), 0).unwrap_err();
        assert_eq!((e.message(), e.code()), ("kill ESRCH", Some("ESRCH")));
        // Settled at once afterwards.
        assert!(child.exited().now_or_never().is_some());
    });
}

#[test]
fn a_child_dropped_by_everyone_is_still_reaped() {
    run_test(false, async {
        let ended = Rc::new(RefCell::new(None));
        let pid = {
            let child = spawn("/bin/sh", &["-c", "exit 9"], SpawnOptions { stdio: Stdio::Ignore.into(), ..Default::default() }).unwrap();
            let e = ended.clone();
            child.on_exit(move |code, _| *e.borrow_mut() = code);
            child.pid.unwrap()
        };
        while kill(pid, 0).is_ok() {
            rt_core::time::sleep(1).await;
        }
        rt_core::promise::tick().await;
        assert_eq!(*ended.borrow(), Some(9));
    });
}

#[test]
fn a_fake_child_answers_like_a_real_one() {
    run_test(false, async {
        let killed = Rc::new(RefCell::new(vec![]));
        let k = killed.clone();
        let out = rt_fs::stream::PassThrough::new();
        let child = ChildProcess::from_parts(ChildParts {
            pid: Some(4242),
            stdout: Some(out.clone().into()),
            kill: Some(Rc::new(move |s| {
                k.borrow_mut().push(s);
                true
            })),
            ..Default::default()
        });
        assert!(child.kill(SIGINT) && child.killed() && child.is_running());
        assert_eq!(*killed.borrow(), [SIGINT]);
        let closed = child.close_event();
        out.end_with("text");
        assert_eq!(child.stdout().collect_text().await.unwrap(), "text");
        child.emit_exit(None, Some(SIGINT));
        child.emit_close(None, Some(SIGINT));
        assert_eq!(closed.await.unwrap().signal, Some(SIGINT));
        assert!(child.stderr().destroyed());
    });
}

#[test]
fn an_inherited_descriptor_is_shared_and_stays_open() {
    run_test(false, async {
        let dir = std::env::temp_dir().join(format!("rt-process-{}-fd", std::process::id()));
        let mut file = std::fs::File::create(&dir).unwrap();
        let child = spawn("/bin/echo", &["to the file"], SpawnOptions { stdio: [Stdio::Ignore, Stdio::fd(&file), Stdio::Inherit].into(), ..Default::default() }).unwrap();
        assert!(child.stdout.is_none());
        child.close_event().await.unwrap();
        std::io::Write::write_all(&mut file, b"after").unwrap();
        assert_eq!(std::fs::read_to_string(&dir).unwrap(), "to the file\nafter");
        std::fs::remove_file(&dir).unwrap();
    });
}

#[test]
fn signals_reach_their_listeners_until_off() {
    run_test(false, async {
        let seen = Rc::new(RefCell::new(vec![]));
        let (a, b) = (seen.clone(), seen.clone());
        let first = on_signal(SIGUSR2, move |s| a.borrow_mut().push(format!("a {s}"))).unwrap();
        let d = rt_core::Deferred::new();
        let got = d.promise();
        on_signal(SIGUSR2, move |_| {
            b.borrow_mut().push("b".into());
            if b.borrow().len() == 3 {
                d.resolve(());
            }
        })
        .unwrap();
        kill(pid(), SIGUSR2).unwrap();
        while seen.borrow().len() < 2 {
            rt_core::promise::tick().await;
        }
        first.off();
        kill(pid(), SIGUSR2).unwrap();
        got.await;
        assert_eq!(*seen.borrow(), ["a SIGUSR2", "b", "b"]);
        assert!(on_signal(SIGKILL, |_| ()).is_err());
    });
}

#[test]
fn signal_names_parse_and_print() {
    assert_eq!(Signal::parse("SIGTERM").unwrap(), SIGTERM);
    assert_eq!(serde_json::to_string(&SIGHUP).unwrap(), "\"SIGHUP\"");
    assert_eq!(serde_json::from_str::<Signal>("\"SIGHUP\"").unwrap(), SIGHUP);
    let e = Signal::parse("FOO").unwrap_err();
    assert_eq!((e.name(), e.message(), e.code()), ("TypeError", "Unknown signal: FOO", Some("ERR_UNKNOWN_SIGNAL")));
}

#[test]
fn facts_about_this_process() {
    assert_eq!(pid(), std::process::id() as i64);
    assert!(uptime() >= 0.0 && uptime() < 86400.0);
    let before = cpu_usage(None);
    assert!(cpu_usage(Some(before)).user < before.user + 1_000_000_000);
    assert_eq!(cwd().unwrap(), std::env::current_dir().unwrap().to_string_lossy());
    assert!(node_path().ends_with("node"));
    assert!(node_version().starts_with('v'), "{}", node_version());
}

/// Node 24: `spawn` with `cwd: ""` stays where it is; `spawnSync` fails with ENOENT.
#[test]
fn an_empty_cwd_is_none_for_spawn_only() {
    run_test(false, async {
        let child = spawn("/bin/pwd", &[""; 0], SpawnOptions { cwd: Some(String::new()), ..Default::default() }).unwrap();
        assert_eq!(child.close_event().await.unwrap().code, Some(0));
        let failed = spawn_sync("/bin/pwd", &[""; 0], SpawnSyncOptions { cwd: Some(String::new()), ..Default::default() }).unwrap();
        assert_eq!(failed.error.unwrap().code(), Some("ENOENT"));
    });
}

/// Its own copy of this test binary runs the second half: `process.execPath` stays the path the daemon was started from while an update
/// replaces that file, before the first question and after it.
#[cfg(target_os = "linux")]
#[test]
fn exec_path_outlives_the_file_it_names() {
    const COPY: &str = "RT_PROCESS_EXEC_PATH_COPY";
    if let Ok(copy) = std::env::var(COPY) {
        std::fs::remove_file(&copy).unwrap();
        assert_eq!(exec_path(), copy);
        std::fs::write(&copy, "the next version").unwrap();
        assert_eq!(exec_path(), copy);
        return;
    }
    let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("rt-process-{}-exec-path", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("daemon").to_string_lossy().into_owned();
    // By another process: a child forked meanwhile by another test would hold our own open copy, and running it fails with ETXTBSY.
    let copied = std::process::Command::new("cp").arg(std::env::current_exe().unwrap()).arg(&copy).status().unwrap();
    assert!(copied.success());
    let ran = std::process::Command::new(&copy).args(["--exact", "exec_path_outlives_the_file_it_names"]).env(COPY, &copy).output().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success() && said.contains("1 passed"), "{said}");
}

/// Recorded with `util.inspect` on Node 24.22.1; the line that ends its stack frames is `at <anonymous>` here.
#[test]
fn a_failed_command_prints_as_nodes() {
    run_test(false, async {
        let of = |file: &'static str, args: &[&str]| exec_file(file, args, ExecFileOptions::default());
        let failed = of("sh", &["-c", "echo out; echo no >&2; exit 2"]).await.unwrap_err();
        assert_eq!(
            format!("{failed:?}"),
            "Error: Command failed: sh -c echo out; echo no >&2; exit 2
no

    at <anonymous> {
  code: 2,
  killed: false,
  signal: null,
  cmd: 'sh -c echo out; echo no >&2; exit 2',
  stdout: 'out\\n',
  stderr: 'no\\n'
}"
        );
        let missing = of("nope", &["a b"]).await.unwrap_err();
        assert_eq!(
            format!("{missing:?}"),
            "Error: spawn nope ENOENT
    at <anonymous> {
  errno: -2,
  code: 'ENOENT',
  syscall: 'spawn nope',
  path: 'nope',
  spawnargs: [ 'a b' ],
  cmd: 'nope a b',
  stdout: '',
  stderr: ''
}"
        );
        let cut = exec_file("sh", &["-c", "yes"], ExecFileOptions { max_buffer: Some(4), ..ExecFileOptions::default() }).await.unwrap_err();
        assert_eq!(cut.to_string(), "RangeError [ERR_CHILD_PROCESS_STDIO_MAXBUFFER]: stdout maxBuffer length exceeded");
        assert_eq!(
            format!("{cut:?}"),
            "RangeError [ERR_CHILD_PROCESS_STDIO_MAXBUFFER]: stdout maxBuffer length exceeded
    at <anonymous> {
  code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER',
  cmd: 'sh -c yes',
  stdout: 'y\\ny\\n',
  stderr: ''
}"
        );
    });
}

#[test]
fn a_listener_that_panics_does_not_keep_exit_and_close_waiting() {
    run_test(false, async {
        let child = spawn("sh", &["-c", "echo out; sleep 0.05"], SpawnOptions::default()).unwrap();
        child.stdout().on_data(|_| panic!("on data"));
        child.on_exit(|_, _| panic!("on exit"));
        child.on_close(|_, _| panic!("on close"));
        let (exited, closed) = (child.exited(), child.close_event());
        let both = async { (exited.await, closed.await) };
        let (exited, closed) = tokio::time::timeout(std::time::Duration::from_secs(60), both).await.expect("both are told");
        assert_eq!((exited.unwrap().code, closed.unwrap().code), (Some(0), Some(0)));
    });
}
