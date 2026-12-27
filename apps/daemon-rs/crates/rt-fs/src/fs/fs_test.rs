//! Runs the programs of `tests/oracle/fs-programs.mjs`.
use super::*;
use rt_core::runtime::run_test;
use serde_json::{Value, json};

pub(super) fn root(name: &str) -> String {
    // A directory of its own for each test; three levels, as links and `..` may leave the innermost.
    let base = sync::mkdtemp(&path::join(&[&std::env::temp_dir().to_string_lossy(), &format!("rt-fs-{name}-")])).unwrap();
    sync::realpath(&base).unwrap()
}
use crate::path;

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}
fn stats(s: Option<Stats>) -> Value {
    let Some(s) = s else { return Value::Null };
    let kind = match () {
        () if s.is_file() => "isFile",
        () if s.is_directory() => "isDirectory",
        () if s.is_symbolic_link() => "isSymbolicLink",
        () => "other",
    };
    let mode = format!("{:o}", s.mode);
    if s.is_directory() { json!([kind, mode]) } else { json!([kind, mode, if s.is_symbolic_link() { 0 } else { s.size }, s.nlink]) }
}
fn entries(list: Vec<Dirent>) -> Value {
    let kind = |e: &Dirent| {
        if e.is_file() {
            json!("isFile")
        } else if e.is_directory() {
            json!("isDirectory")
        } else if e.is_symbolic_link() {
            json!("isSymbolicLink")
        } else {
            Value::Null
        }
    };
    list.iter().map(|e| json!([e.parent_path, e.name, kind(e)])).collect()
}
fn error(e: &Error) -> Value {
    let p = |k: &str| e.prop(k).cloned().unwrap_or_default();
    json!({ "error": [e.name(), e.code(), e.message(), p("errno"), p("syscall"), p("path"), p("dest")] })
}
fn content(v: &Value) -> Vec<u8> {
    match v.as_str() {
        Some(s) => s.into(),
        None => vec![0xff, 0x00, 0xfe, 0x80, 0xe2, 0x82],
    }
}
fn static_flag(s: &str) -> &'static str {
    ["wx", "a", "r+"].into_iter().find(|f| *f == s).unwrap()
}
fn write_options(v: &Value) -> WriteFileOptions {
    let mut o = WriteFileOptions::new().flush(v["flush"] == true);
    o.mode = v["mode"].as_i64().unwrap_or(o.mode);
    o.flag = v["flag"].as_str().map(static_flag);
    o
}
fn time(v: &Value) -> FileTime {
    match v["date"].as_i64() {
        Some(ms) => FileTime::date(ms),
        None => v.as_f64().unwrap().into(),
    }
}

/// `f(args).await` for `p`, `sync::f(args)` for `s`.
macro_rules! both {
    ($api:expr, $f:ident($($arg:expr),*)) => { if $api == "p" { $f($($arg),*).await } else { sync::$f($($arg),*) } };
}

#[derive(Default)]
struct Files {
    handles: Vec<FileHandle>,
    fds: Vec<Option<i32>>,
}

async fn step(root: &str, op: &[Value], files: &mut Files) -> Result<Value> {
    let full = |v: &Value| {
        let s = v.as_str().unwrap();
        s.strip_prefix('!').map_or_else(|| format!("{root}/{s}"), str::to_owned)
    };
    let (api, name) = (op[0].as_str().unwrap(), op[1].as_str().unwrap());
    let null = Value::Null;
    let at = |i: usize| op.get(i).unwrap_or(&null);
    let int = |i: usize| at(i).as_i64().unwrap();
    let flag = |i: usize, k: &str| at(i)[k] == true;
    let done = |()| Value::Null;
    if let Some(h) = name.strip_prefix('h') {
        return on_file(api, h, files, int(2) as usize, int(3), at(4).as_i64(), at(5).as_str().unwrap()).await;
    }
    let a = || full(at(2));
    let b = || full(at(3));
    Ok(match name {
        "writeFile" => both!(api, write_file_with(&a(), content(at(3)), write_options(at(4)))).map(done)?,
        "appendFile" => both!(api, append_file_with(&a(), content(at(3)), write_options(at(4)))).map(done)?,
        "readFile" => match at(3).as_str() {
            None => json!(hex(&both!(api, read_file(&a()))?)),
            Some("utf8") => json!(both!(api, read_file_to_string(&a()))?),
            Some("latin1") => json!(both!(api, read_file_encoded(&a(), Encoding::Latin1))?),
            Some("base64") => json!(both!(api, read_file_encoded(&a(), Encoding::Base64))?),
            Some(_) => json!(both!(api, read_file_encoded(&a(), Encoding::Hex))?),
        },
        "mkdir" => {
            let o = MkdirOptions { recursive: flag(3, "recursive"), mode: at(3)["mode"].as_i64().unwrap_or(0o777) };
            json!(both!(api, mkdir(&a(), o))?)
        }
        "rm" => {
            let mut o = RmOptions::new().recursive(flag(3, "recursive")).force(flag(3, "force"));
            if let Some(n) = at(3)["maxRetries"].as_i64() {
                o = o.max_retries(n).retry_delay(1);
            }
            both!(api, rm(&a(), o)).map(done)?
        }
        "rmdir" => both!(api, rmdir(&a())).map(done)?,
        "unlink" => both!(api, unlink(&a())).map(done)?,
        "rename" => both!(api, rename(&a(), &b())).map(done)?,
        "link" => both!(api, link(&a(), &b())).map(done)?,
        "copyFile" => both!(api, copy_file(&a(), &b(), int(4))).map(done)?,
        "cp" => {
            let o = CpOptions::new()
                .recursive(flag(4, "recursive"))
                .force(at(4)["force"] != false)
                .error_on_exist(flag(4, "errorOnExist"))
                .verbatim_symlinks(flag(4, "verbatimSymlinks"))
                .dereference(flag(4, "dereference"))
                .preserve_timestamps(flag(4, "preserveTimestamps"));
            cp(&a(), &b(), o).await.map(done)?
        }
        "stat" => stats(Some(both!(api, stat(&a()))?)),
        "lstat" => stats(Some(both!(api, lstat(&a()))?)),
        "statOpt" => stats(both!(api, stat_opt(&a()))?),
        "lstatOpt" => stats(both!(api, lstat_opt(&a()))?),
        "exists" => json!(both!(api, exists(&a()))),
        "access" => both!(api, access(&a(), int(3))).map(done)?,
        "chmod" => both!(api, chmod(&a(), int(3))).map(done)?,
        "truncate" => both!(api, truncate(&a(), int(3))).map(done)?,
        "readdir" => match (at(3) == true, at(4) == true) {
            (false, false) => json!(both!(api, readdir(&a()))?),
            (true, false) => entries(both!(api, readdir_types(&a()))?),
            (false, true) => json!(both!(api, readdir_recursive(&a()))?),
            (true, true) => entries(both!(api, readdir_types_recursive(&a()))?),
        },
        "realpath" => json!(both!(api, realpath(&a()))?),
        "readlink" => json!(both!(api, readlink(&a()))?),
        "symlink" => both!(api, symlink(at(2).as_str().unwrap(), &b())).map(done)?,
        "utimes" | "lutimes" => {
            let t = time(at(3));
            if name == "utimes" { both!(api, utimes(&a(), t, t))? } else { both!(api, lutimes(&a(), t, t))? };
            let s = if name == "utimes" { sync::stat(&a())? } else { sync::lstat(&a())? };
            json!([s.mtime_ms(), s.atime_ms(), s.mtime.date()])
        }
        "mkdtemp" => {
            let made = both!(api, mkdtemp(&a()))?;
            sync::rmdir(&made)?;
            json!([made[..made.len() - 6], made.len() - a().len()])
        }
        "opendir" => {
            let mut dir = opendir(&a()).await?;
            let mut all = Vec::new();
            while let Some(e) = dir.read().await? {
                all.push(e.name);
            }
            dir.close().await?;
            let e = dir.close().await.unwrap_err();
            all.push(format!("~{}: {}", e.code().unwrap(), e.message()));
            all.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            json!(all)
        }
        "open" => {
            let flags = at(3).as_str().map_or_else(|| OpenFlags::Bits(int(3)), OpenFlags::Text);
            if api == "p" {
                files.handles.push(open_with_mode(&a(), flags, int(4)).await?);
                json!("object")
            } else {
                files.fds.push(Some(sync::open_with_mode(&a(), flags, int(4))?));
                json!("number")
            }
        }
        _ => panic!("{name}"),
    })
}
async fn on_file(api: &str, op: &str, files: &mut Files, x: usize, len: i64, pos: Option<i64>, text: &str) -> Result<Value> {
    let mut buffer = vec![0; len as usize];
    let done = |()| Value::Null;
    if api == "p" {
        let Some(h) = files.handles.get(x) else { return Ok(json!("none")) };
        return Ok(match op {
            "Read" => json!([h.read(&mut buffer, pos).await?, hex(&buffer)]),
            "Write" => json!(h.write(text, pos).await?),
            "ReadFile" => json!(hex(&h.read_file().await?)),
            "WriteFile" => h.write_file(text).await.map(done)?,
            "Stat" => stats(Some(h.stat().await?)),
            "Truncate" => h.truncate(len).await.map(done)?,
            "Chmod" => h.chmod(0o640).await.map(done)?,
            "Utimes" => {
                h.utimes(len, len).await?;
                json!(h.stat().await?.mtime_ms())
            }
            "Sync" => h.sync().await.map(done)?,
            _ => h.close().await.map(done)?,
        });
    }
    let Some(fd) = files.fds.get(x).copied().flatten() else { return Ok(json!("none")) };
    Ok(match op {
        "Read" => json!([sync::read(fd, &mut buffer, pos)?, hex(&buffer)]),
        "Write" => json!(sync::write(fd, text, pos)?),
        "ReadFile" => json!(hex(&sync::read_file_fd(fd)?)),
        "WriteFile" => sync::write_all(fd, text.as_bytes(), &|| Ok(())).map(done)?,
        "Stat" => stats(Some(sync::fstat(fd)?)),
        "Truncate" => sync::ftruncate(fd, len).map(done)?,
        "Chmod" => sync::fchmod(fd, 0o640).map(done)?,
        "Utimes" => {
            sync::futimes(fd, len, len)?;
            json!(sync::fstat(fd)?.mtime_ms())
        }
        "Sync" => sync::fdatasync(fd).map(done)?,
        _ => {
            files.fds[x] = None;
            sync::close(fd).map(done)?
        }
    })
}

fn tree(dir: &str, out: &mut Vec<Value>) {
    for name in sync::readdir(dir).unwrap() {
        let file = format!("{dir}/{name}");
        let s = sync::lstat(&file).unwrap();
        let what = match () {
            () if s.is_symbolic_link() => json!(sync::readlink(&file).unwrap()),
            () if s.is_file() => {
                let all = sync::read_file(&file).unwrap();
                json!(hex(&all[..all.len().min(40)]))
            }
            () => Value::Null,
        };
        let mut line = vec![json!(file)];
        line.extend(stats(Some(s)).as_array().unwrap().iter().take(3).cloned());
        line.push(what);
        out.push(line.into());
        if s.is_directory() {
            sync::chmod(&file, 0o755).unwrap();
            tree(&file, out);
        }
    }
}

async fn run(root: String, ops: Value) -> Value {
    let mut files = Files::default();
    let mut log = Vec::new();
    for op in ops.as_array().unwrap() {
        let mut result = step(&root, op.as_array().unwrap(), &mut files).await.unwrap_or_else(|e| error(&e));
        if op[1] == "mkdtemp"
            && let Some(p) = result["error"][5].as_str().map(str::to_owned)
        {
            let template = format!("{}XXXXXX", &p[..p.len() - 6]);
            result = serde_json::from_str(&result.to_string().replace(&p, &template)).unwrap();
        }
        log.push(result);
    }
    for h in files.handles {
        h.close().await.unwrap();
    }
    files.fds.into_iter().flatten().for_each(|fd| sync::close(fd).unwrap());
    let mut left = Vec::new();
    tree(&root, &mut left);
    log.push(left.into());
    serde_json::from_str(&Value::from(log).to_string().replace(&root, "$")).unwrap()
}

/// Every number as f64: Node has only one kind.
fn plain(v: Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64()),
        Value::Array(a) => a.into_iter().map(plain).collect(),
        Value::Object(o) => o.into_iter().map(|(k, v)| (k, plain(v))).collect::<serde_json::Map<_, _>>().into(),
        v => v,
    }
}

#[test]
fn programs_answer_and_leave_what_node_does() {
    // SAFETY: the mask the golden programs ran under; every test here sets the same.
    unsafe { libc::umask(0o022) };
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root is never refused anything");
        return;
    }
    if cfg!(target_os = "macos") && std::env::var_os("RT_FS_PROGRAMS").is_none() {
        eprintln!("skipped: recorded on Linux, whose error numbers and refusals are others; record one here with tests/oracle/fs-programs.mjs");
        return;
    }
    let golden = std::env::var("RT_FS_PROGRAMS").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/fs-programs.json").into());
    let text = std::fs::read_to_string(golden).unwrap();
    let text = text.replace("@Z", &"z".repeat(70000)).replace("@H", &"7a".repeat(70000)).replace("@B", &"enp6".repeat(23333)).replace("@N", &"n".repeat(300));
    let cases: Vec<(Value, Value)> = serde_json::from_str(&text).unwrap();
    let base = root("programs");
    let total = cases.len();
    let mut wrong = Vec::new();
    run_test(false, async {
        for (n, (ops, want)) in cases.into_iter().enumerate() {
            let dir = format!("{base}/{n}");
            sync::mkdir(&format!("{dir}/x/y"), MkdirOptions::RECURSIVE).unwrap();
            let got = run(format!("{dir}/x/y"), ops.clone()).await;
            let (got, want) = (plain(got), plain(want));
            if got != want {
                let at = got.as_array().unwrap().iter().zip(want.as_array().unwrap()).position(|(a, b)| a != b).unwrap_or(0);
                wrong.push((at, n, ops, want[at].to_string(), got[at].to_string()));
            }
            // Not with `chmod`: a fork holds the descriptors of the other tests for a while, and with them their events.
            crate::testing::open_up(&dir);
            sync::rm(&dir, RmOptions::RECURSIVE_FORCE).unwrap();
        }
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
    wrong.sort_by_key(|w| w.0);
    let lines: Vec<String> = wrong
        .iter()
        .map(|(at, n, ops, want, got)| {
            let ops = &ops.as_array().unwrap()[..(at + 1).min(ops.as_array().unwrap().len())];
            let cut = |s: &str| s.chars().take(600).collect::<String>();
            format!("#{n} {}\n  node {}\n  port {}", cut(&serde_json::to_string(ops).unwrap()), cut(want), cut(got))
        })
        .take(12)
        .collect();
    assert!(wrong.is_empty(), "{} of {total} differ\n{}", wrong.len(), lines.join("\n"));
}

fn told(e: &Error) -> String {
    format!("{:?} {} {:?} {:?}", e.code(), e.message(), e.prop("errno"), e.prop("syscall").and_then(Value::as_str))
}

#[test]
fn a_handle_closes_when_nothing_uses_it_and_is_then_refused() {
    let base = root("handle");
    let file = format!("{base}/f");
    sync::write_file(&file, "0123456789").unwrap();
    run_test(false, async {
        let h = open(&file, "r+").await.unwrap();
        let order = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let say = |what: &'static str| {
            let order = order.clone();
            move || order.borrow_mut().push(what)
        };
        h.on_close(say("event"));
        let read = async {
            assert_eq!(h.read_up_to(4, Some(0)).await.unwrap(), b"0123");
            say("read")();
        };
        let close = async {
            let (one, other) = (h.close(), h.close());
            say("asked")();
            assert!(h.fd() >= 0, "the read is still on it");
            one.await.unwrap();
            other.await.unwrap();
            say("closed")();
        };
        tokio::join!(read, close);
        assert_eq!(*order.borrow(), ["event", "asked", "read", "closed"]);
        assert_eq!(h.fd(), -1);
        let refused = |syscall: &str| format!("Some(\"EBADF\") file closed None Some({syscall:?})");
        assert_eq!(told(&h.read(&mut [0], Some(0)).await.unwrap_err()), refused("read"));
        assert_eq!(told(&h.stat().await.unwrap_err()), refused("fstat"));
        assert_eq!(told(&h.write_file("x").await.unwrap_err()), refused("writeFile"));
        h.close().await.unwrap();
        // An operation nobody waits for any more keeps the descriptor its own to the end.
        let h = open(&file, "r+").await.unwrap();
        drop(tokio::time::timeout(std::time::Duration::ZERO, h.write("abc", Some(0))).await);
        h.close().await.unwrap();
        let dir = open(&base, "r").await.unwrap();
        let e = dir.read_file().await.unwrap_err();
        assert_eq!(told(&e), "Some(\"EISDIR\") EISDIR: illegal operation on a directory, read Some(Number(-21)) Some(\"read\")");
        dir.close().await.unwrap();
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}

#[test]
fn an_abort_stops_reading_and_writing_a_file() {
    let base = root("abort");
    let file = format!("{base}/f");
    let big = vec![7; 40 << 20];
    run_test(false, async {
        let abort = rt_core::abort::AbortController::new();
        let options = || WriteFileOptions { signal: Some(abort.signal()), ..WriteFileOptions::new() };
        let write = write_file_with(&file, &big, options());
        let (wrote, ()) = tokio::join!(write, async { abort.abort() });
        let e = wrote.unwrap_err();
        assert_eq!((e.name(), e.code(), e.message()), ("AbortError", Some("ABORT_ERR"), "The operation was aborted"));
        assert_eq!(e.cause().unwrap().message(), "This operation was aborted");
        assert!(sync::stat_opt(&file).unwrap().is_none_or(|s| s.size < big.len() as i64));
        let read = read_file_with(&file, ReadFileOptions { signal: Some(abort.signal()), ..ReadFileOptions::new() });
        assert_eq!(read.await.unwrap_err().name(), "AbortError");
        sync::rm(&file, RmOptions::FORCE).unwrap();
        assert_eq!(write_file_with(&file, "x", options()).await.unwrap_err().name(), "AbortError");
        assert!(!sync::exists(&file), "nothing is opened for a signal that has gone off");
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}

#[test]
fn cp_refuses_sockets_and_pipes_and_statfs_names_what_is_missing() {
    let base = root("special");
    let at = |name: &str| format!("{base}/{name}");
    let _listener = std::os::unix::net::UnixListener::bind(at("s")).unwrap();
    let pipe = std::ffi::CString::new(at("p")).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    run_test(false, async {
        for (from, code, what) in [("s", "ERR_FS_CP_SOCKET", "socket file"), ("p", "ERR_FS_CP_FIFO_PIPE", "FIFO pipe")] {
            let e = cp(&at(from), &at("to"), CpOptions::default()).await.unwrap_err();
            let to = at("to");
            assert_eq!(e.message(), format!("Cannot copy a {what}: cp returned EINVAL (cannot copy a {what}: {to}) {to}"));
            assert_eq!((e.code(), e.name()), (Some(code), "SystemError"));
        }
        cp("/dev/null", &at("to"), CpOptions::default()).await.unwrap();
        assert_eq!(sync::stat(&at("to")).unwrap().size, 0);
        let e = statfs(&at("none")).await.unwrap_err();
        assert_eq!(e.message(), format!("ENOENT: no such file or directory, statfs '{}'", at("none")));
        let s = statfs(&base).await.unwrap();
        assert!(s.blocks >= s.bfree && s.bfree >= s.bavail && s.bsize >= 512 && s.type_ != 0);
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}
