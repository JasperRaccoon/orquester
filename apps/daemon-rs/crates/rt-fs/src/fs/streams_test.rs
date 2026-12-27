//! Runs the scenarios of `tests/oracle/fs-streams.mjs`.
use super::fs_test::root;
use super::*;
use crate::stream::{AnyStream, Bytes};
use rt_core::abort::AbortController;
use rt_core::runtime::run_test;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

enum File {
    Read(ReadStream),
    Write(WriteStream),
}
macro_rules! either {
    ($file:expr, $s:ident => $e:expr) => {
        match $file {
            File::Read($s) => $e,
            File::Write($s) => $e,
        }
    };
}
struct Run {
    log: RefCell<Vec<Value>>,
    seen: RefCell<HashMap<&'static str, u64>>,
    /// How `handle.close()` ended: before or after the stream's own `close` is no matter.
    closed: RefCell<Value>,
    over: Cell<bool>,
    acts: Vec<Value>,
    dir: String,
    file: RefCell<Option<Rc<File>>>,
    handle: Option<FileHandle>,
    abort: AbortController,
}
impl Run {
    fn say(self: &Rc<Self>, event: &'static str, more: &[Value]) {
        if self.over.get() {
            return;
        }
        let mut line = vec![json!(event)];
        line.extend(more.iter().cloned());
        self.log.borrow_mut().push(line.into());
        let nth = {
            let mut seen = self.seen.borrow_mut();
            let n = seen.entry(event).or_default();
            *n += 1;
            *n - 1
        };
        for act in &self.acts {
            if act[0] == event && act[1] == nth {
                self.act(act[2].as_str().unwrap());
            }
        }
    }
    fn told(&self, r: Option<&Error>) -> Vec<Value> {
        match r {
            None => vec![Value::Null],
            Some(e) => vec![json!(e.name()), json!(e.code()), json!(e.message().replace(&self.dir, "$"))],
        }
    }
    fn act(self: &Rc<Self>, act: &str) {
        self.log.borrow_mut().push(json!([format!("do {act}")]));
        let file = self.file.borrow().clone().unwrap();
        match (act, &*file) {
            ("destroy", f) => either!(f, s => s.destroy()),
            ("destroyErr", f) => either!(f, s => s.destroy_with(Error::new("mine"))),
            ("close", f) => either!(f, s => s.close()),
            ("abort", _) => self.abort.abort(),
            ("handleClose", _) => {
                let Some(closed) = self.handle.as_ref().map(FileHandle::close) else { return };
                let this = self.clone();
                tokio::task::spawn_local(async move {
                    let mut line = vec![json!("closed")];
                    line.extend(closed.await.err().map(|e| this.told(Some(&e))).unwrap_or_default());
                    *this.closed.borrow_mut() = line.into();
                });
            }
            ("pause", File::Read(s)) => {
                s.pause();
                let s = s.clone();
                tokio::task::spawn_local(async move {
                    tokio::task::yield_now().await;
                    s.resume();
                });
            }
            ("write", File::Write(s)) => {
                let this = self.clone();
                s.write_cb("late", move |r| this.say("late", &this.told(r.err().as_ref())));
            }
            (_, File::Read(s)) => drop(s.read_n(3)),
            (_, File::Write(s)) => s.end(),
        }
    }
}

async fn run(dir: &str, s: &Value) -> Value {
    let path = format!("{dir}/{}", s["path"].as_str().unwrap());
    let text = "añb€c🙂".repeat(17);
    sync::write_file(&format!("{dir}/text"), text).unwrap();
    sync::write_file(&format!("{dir}/empty"), "").unwrap();
    sync::mkdir(&format!("{dir}/dir"), MkdirOptions::new()).unwrap();
    let (o, via) = (&s["o"], s["via"].as_str().unwrap());
    let flags = if s["path"] == "dir" { "r" } else { "r+" };
    let handle = if via == "handle" { Some(open(&path, flags).await.unwrap()) } else { None };
    let fd = (via == "fd").then(|| sync::open(&path, flags).unwrap());
    let run = Rc::new(Run {
        log: RefCell::default(),
        seen: RefCell::default(),
        closed: RefCell::default(),
        over: Cell::new(false),
        acts: s["acts"].as_array().unwrap().clone(),
        dir: dir.to_owned(),
        file: RefCell::default(),
        handle: handle.clone(),
        abort: AbortController::new(),
    });
    if let Some(h) = &handle {
        let r = run.clone();
        h.on_close(move || r.say("handle", &[]));
    }
    let signal = (o["signal"] == true).then(|| run.abort.signal());
    let high_water_mark = o["highWaterMark"].as_u64().map(|n| n as usize);
    let (no_auto_close, no_emit_close) = (o["autoClose"] == false, o["emitClose"] == false);
    let start = o["start"].as_i64();
    let name = if fd.is_some() { "" } else { &path };
    let file = Rc::new(if s["read"] == true {
        let utf8 = o["encoding"] == "utf8";
        let end = o["end"].as_i64();
        let o = ReadStreamOptions { start, end, high_water_mark, utf8, fd, no_auto_close, no_emit_close, signal, ..Default::default() };
        File::Read(handle.as_ref().map_or_else(|| create_read_stream(name, o.clone()), |h| h.create_read_stream(o.clone())))
    } else {
        let flags = o["flags"].as_str().map(|f| ["w", "a", "wx", "r+"].into_iter().find(|k| *k == f).unwrap());
        let (mode, flush) = (o["mode"].as_i64(), o["flush"] == true);
        let o = WriteStreamOptions { flags, mode, start, high_water_mark, flush, fd, no_auto_close, no_emit_close, signal };
        File::Write(handle.as_ref().map_or_else(|| create_write_stream(name, o.clone()), |h| h.create_write_stream(o.clone())))
    });
    *run.file.borrow_mut() = Some(file.clone());
    either!(&*file, st => {
        let (r, f) = (run.clone(), file.clone());
        st.on_open(move |n| r.say("open", &[json!(Some(n) == either!(&*f, st => st.fd()))]));
        let r = run.clone();
        st.on_ready(move || r.say("ready", &[]));
        let r = run.clone();
        st.on_error(move |e| r.say("error", &r.told(Some(e))));
        let r = run.clone();
        st.on_close(move || r.say("close", &[]));
    });
    match &*file {
        File::Read(st) => {
            let (r, utf8) = (run.clone(), o["encoding"] == "utf8");
            let hex = |d: &Bytes| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
            st.on_data(move |d| r.say("data", &[json!(if utf8 { String::from_utf8_lossy(d).into_owned() } else { hex(d) })]));
            let r = run.clone();
            st.on_end(move || r.say("end", &[]));
            run.say("now", &[]);
        }
        File::Write(st) => {
            let r = run.clone();
            st.on_finish(move || r.say("finish", &[]));
            let r = run.clone();
            st.on_drain(move || r.say("drain", &[]));
            for (letter, n) in ('A'..).zip(s["chunks"].as_array().unwrap()) {
                let r = run.clone();
                let text = letter.to_string().repeat(n.as_u64().unwrap() as usize);
                let more = st.write_cb(text, move |e| r.say("cb", &r.told(e.err().as_ref())));
                run.log.borrow_mut().push(json!(["write", more]));
            }
            run.say("now", &[]);
            match s["last"].as_str().unwrap() {
                "end" => st.end(),
                "endWith" => st.end_with("last"),
                "close" => st.close(),
                _ => {}
            }
        }
    }
    // The clock of the test moves when nothing else does.
    rt_core::time::sleep(1).await;
    let bytes = match &*file {
        File::Read(s) => s.bytes_read(),
        File::Write(s) => s.bytes_written(),
    };
    let handle_gone = handle.as_ref().map(|h| h.fd() == -1);
    let left = either!(&*file, s => json!(["left", s.fd().is_none(), s.pending(), s.destroyed(), s.closed(), bytes, handle_gone, run.closed.take()]));
    run.log.borrow_mut().push(left);
    run.over.set(true);
    if let Some(fd) = fd.filter(|_| either!(&*file, s => s.fd()).is_some()) {
        sync::close(fd).unwrap();
    }
    let stats = sync::stat_opt(&path).unwrap().filter(Stats::is_file);
    let content = stats.map(|f| (format!("{:o}", f.mode & 0o777), sync::read_file(&path).unwrap()));
    let line = content.map_or(json!(["file", null, null, null]), |(mode, d)| {
        let tail: String = d[d.len().saturating_sub(60)..].iter().map(|b| char::from(*b)).collect();
        json!(["file", mode, tail, d.len()])
    });
    run.log.borrow_mut().push(line);
    run.file.take();
    run.log.take().into()
}

#[test]
fn scenarios_tell_what_node_does() {
    // SAFETY: the mask the golden scenarios ran under; every test here sets the same.
    unsafe { libc::umask(0o022) };
    let golden = std::env::var("RT_FS_STREAMS").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/fs-streams.json").into());
    let cases: Vec<(Value, Value)> = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    let base = root("streams");
    let mut wrong = Vec::new();
    run_test(true, async {
        for (n, (scenario, want)) in cases.iter().enumerate() {
            let dir = format!("{base}/{n}");
            sync::mkdir(&dir, MkdirOptions::new()).unwrap();
            let got = run(&dir, scenario).await;
            if got != *want {
                wrong.push(format!("{scenario}\n  node {want}\n  port {got}"));
            }
            sync::rm(&dir, RmOptions::RECURSIVE_FORCE).unwrap();
        }
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
    wrong.sort_by_key(String::len);
    let shown = wrong[..wrong.len().min(12)].join("\n");
    assert!(wrong.is_empty(), "{} of {} differ\n{shown}", wrong.len(), cases.len());
}

#[test]
fn a_dropped_stream_never_keeps_its_handle_from_closing() {
    let base = root("streams-dropped");
    let path = format!("{base}/a.txt");
    sync::write_file(&path, "12345").unwrap();
    run_test(true, async {
        for read in [false, true] {
            let handle = open(&path, "r").await.unwrap();
            let stream = handle.create_read_stream(ReadStreamOptions { no_auto_close: true, ..Default::default() });
            if read {
                assert_eq!(stream.collect_bytes().await.unwrap(), b"12345");
            }
            drop(stream);
            assert!(handle.fd() >= 0, "the handle is not the stream's to close");
            handle.close().await.unwrap();
            assert_eq!(handle.fd(), -1);
        }
    });
    sync::rm(&base, RmOptions::RECURSIVE_FORCE).unwrap();
}
