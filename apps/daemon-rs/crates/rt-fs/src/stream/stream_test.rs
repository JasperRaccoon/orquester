//! Runs the programs of `tests/oracle/stream-programs.mjs` and the scenarios of `stream-scenarios.mjs`.
use super::*;
use rt_core::abort::AbortController;
use rt_core::promise::tick;
use rt_core::runtime::run_test;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::cell::Cell;
use std::collections::VecDeque;

type Log = Rc<RefCell<Vec<String>>>;
type Pending = Rc<RefCell<VecDeque<Box<dyn FnOnce(Option<Error>)>>>>;

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}
fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u8).collect()
}
fn show(e: Option<&Error>) -> String {
    e.map_or("ok".into(), |e| format!("{}/{}/{}", e.name(), e.code().unwrap_or("-"), e.message()))
}
async fn settle() {
    for _ in 0..6 {
        tick().await;
    }
}

fn answer(mode: &str, pending: &Pending, f: impl FnOnce(Option<Error>) + 'static) {
    match mode {
        "tick" => next_tick(move || f(None)),
        "manual" => pending.borrow_mut().push_back(Box::new(f)),
        _ => f(None),
    }
}

/// Every method the program asks for, over the options type of its stream.
fn build(spec: &Value, i: usize, log: &Log) -> (Stream, Pending) {
    let pending = Pending::default();
    let flag = |k: &str| spec[k] == true;
    let text = |k: &str| spec[k].as_str().map(str::to_owned);
    let hwm = spec["hwm"].as_u64().map(|n| n as usize);
    let write_mode = text("writeMode").unwrap_or_default();
    macro_rules! common {
        ($o:expr) => {{
            let mut o = $o;
            o.high_water_mark = hwm;
            o.object_mode = flag("object");
            o.no_auto_destroy = flag("noAuto");
            o.no_emit_close = flag("noClose");
            if let Some(mode) = text("construct") {
                let (log, pending) = (log.clone(), pending.clone());
                o = o.construct(move |_, done| {
                    log.borrow_mut().push(format!("{i}:construct"));
                    match mode.as_str() {
                        "manual" => pending.borrow_mut().push_back(Box::new(move |e| done.call(e))),
                        "error" => done.err(Error::new("construct")),
                        _ => done.ok(),
                    }
                });
            }
            if let Some(mode) = text("destroy") {
                let log = log.clone();
                o = o.destroy(move |_, e, done| {
                    log.borrow_mut().push(format!("{i}:_destroy {}", show(e.as_ref())));
                    if mode == "swallow" { done.ok() } else { next_tick(move || done.call(e)) }
                });
            }
            o
        }};
    }
    macro_rules! read {
        ($o:expr) => {{
            let auto: Option<Vec<String>> = serde_json::from_value(spec["auto"].clone()).ok();
            let auto = Rc::new(RefCell::new(auto.map(VecDeque::from)));
            let ticks = spec["readMode"] == "tick";
            let log = log.clone();
            $o.read(move |this, n| {
                log.borrow_mut().push(format!("{i}:_read {n}"));
                if auto.borrow().is_none() {
                    return;
                }
                let (this, auto) = (this.clone(), auto.clone());
                let next = move || {
                    let c = auto.borrow_mut().as_mut().and_then(VecDeque::pop_front);
                    match c {
                        Some(c) => {
                            this.push(latin1(&c));
                        }
                        None => this.push_eof(),
                    }
                };
                if ticks { next_tick(next) } else { next() }
            })
        }};
    }
    macro_rules! write {
        ($o:expr) => {{
            let mut o = $o;
            let (l, p, mode) = (log.clone(), pending.clone(), write_mode.clone());
            o = o.write(move |_, chunk, done| {
                l.borrow_mut().push(format!("{i}:_write {}", hex(&chunk)));
                if chunk.contains(&0x21) {
                    return done.err(Error::new("bang"));
                }
                answer(&mode, &p, move |e| done.call(e));
            });
            if flag("writev") {
                let (l, p, mode) = (log.clone(), pending.clone(), write_mode.clone());
                o = o.writev(move |_, chunks, done| {
                    l.borrow_mut().push(format!("{i}:_writev {}", chunks.iter().map(|c| hex(c)).collect::<Vec<_>>().join(",")));
                    answer(&mode, &p, move |e| done.call(e));
                });
            }
            if let Some(kind) = text("final") {
                let (l, p, mode) = (log.clone(), pending.clone(), write_mode.clone());
                o = o.final_(move |_, done| {
                    l.borrow_mut().push(format!("{i}:_final"));
                    if kind == "error" { done.err(Error::new("final")) } else { answer(&mode, &p, move |e| done.call(e)) }
                });
            }
            o
        }};
    }
    let stream = match spec["kind"].as_str().unwrap() {
        "readable" => Readable::new(read!(common!(ReadableOptions::new()))).stream(),
        "writable" => Writable::new(write!(common!(WritableOptions::new()))).stream(),
        "duplex" => {
            let mut o = write!(read!(common!(DuplexOptions::new())));
            o.no_half_open = flag("noHalf");
            Duplex::new(o).stream()
        }
        "pass" => Transform::new(common!(TransformOptions::new())).stream(),
        "transform" => {
            let (l, p, double) = (log.clone(), pending.clone(), flag("double"));
            let (l2, flush_error) = (log.clone(), flag("flushError"));
            let o = common!(TransformOptions::new())
                .transform(move |this, chunk, done| {
                    l.borrow_mut().push(format!("{i}:_transform {}", hex(&chunk)));
                    if chunk.contains(&0x21) {
                        return done.err(Error::new("bang"));
                    }
                    if double {
                        this.push(&chunk);
                        this.push(&chunk);
                        answer(&write_mode, &p, move |e| match e {
                            Some(e) => done.err(e),
                            None => done.ok(),
                        });
                    } else {
                        answer(&write_mode, &p, move |_| done.push(chunk));
                    }
                })
                .flush(move |_, done| {
                    l2.borrow_mut().push(format!("{i}:_flush"));
                    if flush_error { done.err(Error::new("flush")) } else { done.push("F") }
                });
            Transform::new(o).stream()
        }
        kind => panic!("{kind}"),
    };
    (stream, pending)
}

fn listen(slots: &Rc<Vec<Stream>>, i: usize, ev: &str, log: &Log) -> Subscription {
    let s = &slots[i];
    let (l, name) = (log.clone(), ev.to_owned());
    let plain = move || l.borrow_mut().push(format!("{i}:{name}"));
    let r = || s.as_readable().unwrap();
    let w = || s.as_writable().unwrap();
    let index = {
        let slots = Rc::downgrade(slots);
        move |src: &Readable| slots.upgrade().and_then(|s| s.iter().position(|x| x.ptr_eq(src))).map_or(-1, |n| n as i64)
    };
    let l = log.clone();
    match ev {
        "data" => r().on_data(move |c| l.borrow_mut().push(format!("{i}:data {}", hex(c)))),
        "error" => s.on_error(move |e| l.borrow_mut().push(format!("{i}:error {}", show(Some(e))))),
        "pipe" => w().on_pipe(move |src| l.borrow_mut().push(format!("{i}:pipe {}", index(src)))),
        "unpipe" => w().on_unpipe(move |src| l.borrow_mut().push(format!("{i}:unpipe {}", index(src)))),
        "end" => r().on_end(plain),
        "readable" => r().on_readable(plain),
        "pause" => r().on_pause(plain),
        "resume" => r().on_resume(plain),
        "drain" => w().on_drain(plain),
        "finish" => w().on_finish(plain),
        "close" => s.on_close(plain),
        _ => panic!("{ev}"),
    }
}

async fn run(program: Value) -> Vec<String> {
    let log = Log::default();
    let (mut slots, mut pendings) = (Vec::new(), Vec::new());
    for (i, spec) in program["streams"].as_array().unwrap().iter().enumerate() {
        if spec["kind"] == "pair" {
            let mut o = DuplexOptions::new();
            o.high_water_mark = spec["hwm"].as_u64().map(|n| n as usize);
            let (a, b) = Duplex::pair_with(o);
            slots.extend([a.stream(), b.stream()]);
            pendings.extend([Pending::default(), Pending::default()]);
        } else {
            let (s, p) = build(spec, i, &log);
            slots.push(s);
            pendings.push(p);
        }
    }
    let slots = Rc::new(slots);
    let mut listeners: HashMap<(usize, String), Vec<Subscription>> = HashMap::new();
    let mut on = |i: usize, ev: &str, listeners: &mut HashMap<_, Vec<Subscription>>| {
        listeners.entry((i, ev.to_owned())).or_default().push(listen(&slots, i, ev, &log));
    };
    for i in 0..slots.len() {
        on(i, "error", &mut listeners);
    }
    for op in program["ops"].as_array().unwrap() {
        let (name, a, b) = (op[0].as_str().unwrap(), &op[2], &op[3]);
        let i = op[1].as_u64().unwrap_or(0) as usize;
        let s = &slots[i];
        let r = || s.as_readable().unwrap();
        let w = || s.as_writable().unwrap();
        let chunk = || a.as_str().map(latin1);
        let optional = |e: Option<Bytes>| e.map_or("null".into(), |c| hex(&c));
        let error = || a.as_str().map(Error::new);
        let called = |what: &'static str| {
            let log = log.clone();
            move |r: Result<()>| log.borrow_mut().push(format!("{i}:{what} {}", show(r.err().as_ref())))
        };
        let mut ret = None;
        match name {
            "on" => on(i, a.as_str().unwrap(), &mut listeners),
            "off" => {
                if let Some(s) = listeners.get_mut(&(i, a.as_str().unwrap().to_owned())).and_then(Vec::pop) {
                    s.off();
                }
            }
            "push" => {
                ret = Some(match chunk() {
                    Some(c) => r().push(c),
                    None => {
                        r().push_eof();
                        false
                    }
                }
                .to_string())
            }
            "unshift" => ret = Some(r().unshift(chunk().unwrap()).to_string()),
            "read" => ret = Some(optional(a.as_u64().map_or_else(|| r().read(), |n| r().read_n(n as usize)))),
            "pause" => r().pause(),
            "resume" => r().resume(),
            "encoding" => {
                r().set_encoding_utf8();
            }
            "write" if b == true => ret = Some(w().write_cb(chunk().unwrap(), called("cb")).to_string()),
            "write" => ret = Some(w().write(chunk().unwrap()).to_string()),
            "end" => match (chunk(), b == true) {
                (Some(c), true) => w().end_with_cb(c, called("endcb")),
                (Some(c), false) => w().end_with(c),
                (None, true) => w().end_cb(called("endcb")),
                (None, false) => w().end(),
            },
            "cork" => w().cork(),
            "uncork" => w().uncork(),
            "destroy" => match error() {
                Some(e) => s.destroy_with(e),
                None => s.destroy(),
            },
            "ack" => {
                let cb = pendings[i].borrow_mut().pop_front();
                if let Some(cb) = cb {
                    cb(error());
                }
            }
            "pipe" => {
                let dest = &slots[a.as_u64().unwrap() as usize];
                if b == true { r().pipe(dest) } else { r().pipe_no_end(dest) };
            }
            "unpipe" => r().unpipe(&slots[a.as_u64().unwrap() as usize]),
            "finished" => {
                let options = FinishedOptions { readable: a.as_bool(), writable: b.as_bool(), ..Default::default() };
                let log = log.clone();
                pipeline::eos(&s.0, &options, Box::new(move |e| log.borrow_mut().push(format!("{i}:finished {}", show(e.as_ref())))));
            }
            "pipeline" => {
                let all: Vec<&dyn AnyStream> = op[1].as_array().unwrap().iter().map(|n| &slots[n.as_u64().unwrap() as usize] as _).collect();
                let l = log.clone();
                let started = pipeline::start(&all, &PipelineOptions::default(), Box::new(move |e| l.borrow_mut().push(format!("pipeline {}", show(e.as_ref())))));
                if let Err(e) = started {
                    log.borrow_mut().push(format!("pipeline threw {}", show(Some(&e))));
                }
            }
            "tick" => settle().await,
            "props" => {
                let r = s.as_readable().map(|r| {
                    json!([r.readable(), r.readable_ended(), r.readable_flowing(), r.readable_length(), r.is_paused(), r.readable_aborted(), r.readable_did_read()])
                });
                let w = s
                    .as_writable()
                    .map(|w| json!([w.writable(), w.writable_ended(), w.writable_finished(), w.writable_length(), w.writable_need_drain()]));
                ret = Some(json!([s.destroyed(), s.closed(), show(s.errored().as_ref()), r, w]).to_string());
            }
            _ => panic!("{name}"),
        }
        if let Some(ret) = ret {
            log.borrow_mut().push(format!("{name}={ret}"));
        }
    }
    settle().await;
    log.take()
}

#[test]
fn programs_log_what_node_logs() {
    let golden = std::env::var("RT_FS_STREAM_PROGRAMS").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/stream-programs.json").into());
    let cases: Vec<(Value, Vec<String>)> = serde_json::from_slice(&std::fs::read(golden).unwrap()).unwrap();
    let total = cases.len();
    let mut wrong = Vec::new();
    for (n, (program, want)) in cases.into_iter().enumerate() {
        let p = program.clone();
        let got = run_test(false, run(p));
        if got != want {
            wrong.push((program["ops"].as_array().unwrap().len(), n, program, want, got));
        }
    }
    wrong.sort_by_key(|w| w.0);
    if let Some((_, n, program, want, got)) = wrong.first() {
        panic!("{} of {total} differ; the shortest is #{n}\n{program}\nnode {want:#?}\nport {got:#?}", wrong.len());
    }
}

type Lines = Rc<dyn Fn(String)>;

fn watch(s: &Readable, log: &Lines) {
    let l = log.clone();
    s.on_error(move |e| l(format!("error {}", show(Some(e)))));
    let l = log.clone();
    s.on_close(move || l("close".into()));
    let l = log.clone();
    s.on_end(move || l("end".into()));
}
fn state(s: &Readable) -> String {
    format!("{} {} {}", s.destroyed(), show(s.errored().as_ref()), s.readable_length())
}
fn bytes() -> FromOptions {
    FromOptions { bytes: true, ..Default::default() }
}
/// `for await`, up to `most` chunks.
async fn each(mut it: ReadableIterator, log: &Lines, most: usize) {
    for _ in 0..most {
        match it.next().await {
            Some(Ok(c)) => log(format!("got {}", text(&c))),
            Some(Err(e)) => return log(format!("threw {}", show(Some(&e)))),
            None => return,
        }
    }
}
fn threw(e: &Error) -> String {
    let cause = e.cause().map(|c| show(Some(c)));
    format!("threw {} {}", show(Some(e)), cause.unwrap_or_default())
}

async fn scenario(name: &str, log: Lines) {
    let r = Readable::manual();
    let later = |f: Box<dyn FnOnce()>| {
        tokio::task::spawn_local(async move {
            settle().await;
            f();
        });
    };
    match name {
        "iterate" | "iterate_break" => {
            let r = Readable::from_chunks_with(["a", "bc", "def"], bytes());
            watch(&r, &log);
            each(r.iter(), &log, if name == "iterate" { 9 } else { 1 }).await;
            log(state(&r));
        }
        "iterate_keep" => {
            watch(&r, &log);
            r.push("one");
            each(r.iter_keep(), &log, 1).await;
            log(state(&r));
            r.push("two");
            r.push_eof();
            each(r.iter(), &log, 9).await;
            log(state(&r));
        }
        "iterate_error" => {
            watch(&r, &log);
            r.push("one");
            let r2 = r.clone();
            later(Box::new(move || r2.destroy_with(Error::new("boom"))));
            each(r.iter(), &log, 9).await;
        }
        "iterate_closed" => {
            watch(&r, &log);
            r.push("one");
            r.destroy();
            each(r.iter(), &log, 9).await;
        }
        "iterate_after_end" => {
            watch(&r, &log);
            r.push_eof();
            r.resume();
            settle().await;
            each(r.iter(), &log, 9).await;
            log("over".into());
        }
        "from_failing" => {
            let items = [Ok(Bytes::from("a")), Err(Error::new("source"))];
            let r = Readable::from_results(items.into_iter(), bytes());
            watch(&r, &log);
            each(r.iter(), &log, 9).await;
        }
        "pipeline_abort" | "pipeline_aborted_before" => {
            let signal = AbortController::new();
            let b = PassThrough::new();
            watch(&r, &log);
            let l = log.clone();
            b.on_error(move |e| l(format!("b {}", show(Some(e)))));
            let early = name == "pipeline_aborted_before";
            if early {
                signal.abort_with(Error::new("stop"));
            }
            let p = pipeline_with(&[&r, &b], PipelineOptions { signal: Some(signal.signal()) });
            if !early {
                r.push("x");
                settle().await;
                signal.abort_with(Error::new("stop"));
            }
            log(threw(&p.await.unwrap_err()));
        }
        "option_signal" => {
            let signal = AbortController::new();
            let r = Readable::new(ReadableOptions::new().read(|_, _| {}).signal(&signal.signal()));
            watch(&r, &log);
            signal.abort_with(Error::new("stop"));
            settle().await;
            log(format!("{} {}", state(&r), show(r.errored().unwrap().cause())));
        }
        "encoding" => {
            r.push(&[0xe2, 0x82]);
            r.set_encoding_utf8();
            r.on_text(move |s| log(format!("{s} {}", s.encode_utf16().count())));
            for part in [&[0xac, 0x61, 0xf0][..], &[0x9f, 0x98], &[0x80], &[0xc3]] {
                r.push(part);
            }
            r.push_eof();
            settle().await;
        }
        "collect_failing" => {
            r.push("x");
            let r2 = r.clone();
            later(Box::new(move || r2.destroy_with(Error::new("reset").with_code("ECONNRESET"))));
            log(format!("threw {}", show(r.collect_bytes().await.err().as_ref())));
        }
        "pair" => {
            let (a, b) = Duplex::pair();
            b.set_encoding_utf8();
            for (name, s) in [("b", &b), ("a", &a)] {
                let l = log.clone();
                s.on_data(move |d| l(format!("{name} {}", text(d))));
                let l = log.clone();
                s.on_end(move || l(format!("{name} end")));
            }
            for (name, s) in [("a", &a), ("b", &b)] {
                let l = log.clone();
                s.on_close(move || l(format!("{name} close")));
            }
            a.write("hi");
            b.write("yo");
            a.end_with("bye");
            settle().await;
            b.end();
            settle().await;
        }
        "transform_lines" => {
            let held = Rc::new(RefCell::new(String::new()));
            let h = held.clone();
            let lines = Transform::new(
                TransformOptions::new()
                    .transform(move |_, c, done| {
                        let mut h = h.borrow_mut();
                        h.push_str(&text(&c));
                        let Some(at) = h.rfind('\n') else { return done.ok() };
                        let rest = h.split_off(at + 1);
                        let out = std::mem::replace(&mut *h, rest);
                        drop(h);
                        done.push(out);
                    })
                    .flush(move |_, done| {
                        let h = held.take();
                        if h.is_empty() { done.ok() } else { done.push(format!("{h}.")) }
                    }),
            );
            let l = log.clone();
            let sink = Writable::sink(move |c| l(json!(text(c)).to_string()));
            pipeline(&[&Readable::from_chunks_with(["a\nb", "c\nd", "e"], bytes()), &lines, &sink]).await.unwrap();
            log("done".into());
        }
        _ => panic!("{name}"),
    }
}

#[test]
fn scenarios_log_what_node_logs() {
    let cases: indexmap::IndexMap<String, Vec<String>> = serde_json::from_str(include_str!("../../tests/golden/stream-scenarios.json")).unwrap();
    for (name, want) in cases {
        let log = Log::default();
        let l = log.clone();
        run_test(false, async {
            scenario(&name, Rc::new(move |s| l.borrow_mut().push(s))).await;
            settle().await;
        });
        assert_eq!(log.take(), want, "{name}");
    }
}

#[test]
fn a_decoder_splits_text_where_node_does() {
    let cases: Vec<(Vec<String>, Vec<String>)> = serde_json::from_str(include_str!("../../tests/golden/string-decoder.json")).unwrap();
    let unhex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<_>>();
    for (parts, want) in cases {
        let mut d = crate::string_decoder::StringDecoder::new();
        let mut got: Vec<String> = parts.iter().map(|p| d.write(&unhex(p))).collect();
        got.push(d.end());
        assert_eq!(got, want, "{parts:?}");
    }
}

#[test]
fn tokio_io_is_read_and_written_and_pushes_back() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    run_test(false, async {
        let (near, far) = tokio::io::duplex(16);
        let (reader, writer) = tokio::io::split(near);
        let (input, output) = (Readable::from_async_read(reader), Writable::from_async_write(writer));
        let mut far = far;
        let big = "0123456789".repeat(10_000);
        assert!(!output.write(&*big), "more than the high water mark asks to wait");
        let drained = output.once(Event::Drain);
        let mut buf = vec![0; big.len()];
        far.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, big.as_bytes());
        drained.await.unwrap();
        far.write_all(b"back").await.unwrap();
        far.shutdown().await.unwrap();
        assert_eq!(input.collect_text().await.unwrap(), "back");
        output.end();
        assert_eq!(far.read(&mut buf).await.unwrap(), 0);
    });
}

/// A stream that aborts the pipeline's signal as it is destroyed ends the pipeline a second time, within the first.
#[test]
fn a_pipeline_ended_again_by_its_own_stream_keeps_its_error() {
    run_test(false, async {
        let controller = Rc::new(AbortController::new());
        let abort = controller.clone();
        let source = Readable::new(ReadableOptions::new().read(|_, _| {}).destroy(move |_, error, done| {
            abort.abort();
            done.call(error);
        }));
        let sink = PassThrough::new();
        let piped = pipeline_with(&[&source, &sink], PipelineOptions { signal: Some(controller.signal()) });
        sink.destroy_with(Error::new("boom"));
        assert_eq!(piped.await.unwrap_err().message(), "boom");
        assert!(source.destroyed());
    });
}

#[test]
fn a_generator_stops_with_its_stream() {
    let dropped = Rc::new(Cell::new(false));
    struct Guard(Rc<Cell<bool>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    let guard = Guard(dropped.clone());
    run_test(false, async {
        let source = generator::generator(|y| async move {
            let _guard = guard;
            for n in 0.. {
                y.put(Bytes::from(format!("{n}"))).await;
            }
            Ok(())
        });
        let r = Readable::from_stream(source);
        let mut it = r.iter();
        assert_eq!(it.next().await.unwrap().unwrap(), "0");
        assert_eq!(it.next().await.unwrap().unwrap(), "1");
        drop(it);
        r.on_error(|_| {});
        settle().await;
        assert!(r.closed());
    });
    assert!(dropped.get());
}

#[test]
fn a_panic_in_a_listener_or_a_source_does_not_keep_the_end_of_the_stream_waiting() {
    run_test(true, async {
        let read = crate::fs::create_read_stream(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"), Default::default());
        read.on_data(|_| panic!("a listener"));
        let source = Readable::from_stream(generator::generator(|_| async {
            tick().await;
            panic!("a source")
        }));
        source.on_data(|_| {});
        for stream in [read.stream(), source.stream()] {
            let over = tokio::time::timeout(std::time::Duration::from_secs(60), finished(&stream)).await;
            assert_eq!(over.expect("the end is told").unwrap_err().code(), Some("ERR_STREAM_PREMATURE_CLOSE"));
        }
        // The listeners after it are told, and 'close' follows the 'error'.
        let failing = PassThrough::new();
        failing.on_error(|_| panic!("a listener"));
        failing.on_close(|| panic!("a listener"));
        let (told, closed) = (finished(&failing.stream()), rt_core::Deferred::new());
        let done = closed.clone();
        failing.on_close(move || _ = done.resolve(()));
        failing.destroy_with(Error::new("failed"));
        let both = async { (told.await, closed.promise().await) };
        let (over, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), both).await.expect("both are told");
        assert_eq!(over.unwrap_err().message(), "failed");
    });
}
