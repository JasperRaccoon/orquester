//! `node:readline` over a stream that is no terminal: the lines of its text.
use crate::stream::Readable;
use crate::string_decoder::StringDecoder;
use rt_core::abort::AbortSignal;
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::{Deferred, Promise};
use rt_core::{Error, Result, next_tick, tick, time};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use tokio::sync::Notify;

/// Options of `createInterface`, besides its `input`.
#[derive(Clone, Default)]
pub struct InterfaceOptions {
    /// Milliseconds within which a `\n` after a chunk ending in `\r` belongs to the same line end; at least 100, the
    /// default. `i64::MAX` is `Infinity`.
    pub crlf_delay: Option<i64>,
    /// An abort closes the interface.
    pub signal: Option<AbortSignal>,
}
struct Inner {
    input: Readable,
    crlf_delay: i64,
    decoder: RefCell<StringDecoder>,
    /// The start of a line that has not ended yet.
    buffer: RefCell<String>,
    saw_return_at: Cell<Option<i64>>,
    paused: Cell<bool>,
    closed: Cell<bool>,
    line: Emitter<String>,
    error: Emitter<Error>,
    close: Emitter<()>,
    from_input: RefCell<Vec<Subscription>>,
    lines: RefCell<Option<Rc<Queue>>>,
}
/// `readline.Interface`. Clones are the same one; it lives as long as its input, or until `close`.
#[derive(Clone)]
pub struct Interface(Rc<Inner>);
impl std::fmt::Debug for Interface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Interface {{ closed: {} }}", self.closed())
    }
}

/// `createInterface({ input })`. The input flows from now on: listen for lines, or iterate, before the next `await`.
pub fn create_interface(input: &Readable) -> Interface {
    create_interface_with(input, InterfaceOptions::default())
}
/// `createInterface({ input, crlfDelay, signal })`.
pub fn create_interface_with(input: &Readable, options: InterfaceOptions) -> Interface {
    let this = Interface(Rc::new(Inner {
        input: input.clone(),
        crlf_delay: options.crlf_delay.unwrap_or(100).max(100),
        decoder: RefCell::new(StringDecoder::new()),
        buffer: RefCell::default(),
        saw_return_at: Cell::new(None),
        paused: Cell::new(false),
        closed: Cell::new(false),
        line: Emitter::new(),
        error: Emitter::new(),
        close: Emitter::new(),
        from_input: RefCell::default(),
        lines: RefCell::default(),
    }));
    let [failed, data, end] = [(); 3].map(|()| this.clone());
    let listening = vec![
        input.on_error(move |e| {
            if !failed.0.error.emit(e) {
                tick::uncaught(e);
            }
        }),
        input.on_data(move |chunk| data.take(chunk)),
        input.on_end(move || {
            let last = end.0.buffer.borrow().clone();
            if !last.is_empty() {
                end.0.line.emit(&last);
            }
            end.close();
        }),
    ];
    *this.0.from_input.borrow_mut() = listening;
    if let Some(signal) = options.signal {
        let rl = this.clone();
        if signal.aborted() {
            next_tick(move || rl.close());
        } else {
            let id = signal.on_abort(move |_| rl.close());
            this.0.close.once(move |()| signal.off(id));
        }
    }
    input.resume();
    this
}
impl Interface {
    /// `on("line", (line) => …)`: without its line end.
    pub fn on_line(&self, f: impl Fn(&str) + 'static) -> Subscription {
        self.0.line.on(move |line| f(line))
    }
    /// `once("line", f)`.
    pub fn once_line_fn(&self, f: impl Fn(&str) + 'static) -> Subscription {
        self.0.line.once(move |line| f(line))
    }
    /// `(await events.once(rl, "line"))[0]`; Err: the input failed first.
    pub fn once_line(&self) -> Promise<Result<String>> {
        let line = Deferred::new();
        let (got, failed) = (line.clone(), line.clone());
        let error = self.0.error.once(move |e| {
            failed.resolve(Err(e.clone()));
        });
        self.0.line.once(move |line| {
            error.off();
            got.resolve(Ok(line.clone()));
        });
        line.promise()
    }
    /// `on("close", f)`: the input ended, or `close` was called.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.close.on(move |()| f())
    }
    /// `once("close", f)`.
    pub fn once_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.close.once(move |()| f())
    }
    /// `on("error", f)`: an error of the input, which is uncaught when nobody listens.
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.0.error.on(f)
    }
    /// `rl.closed`.
    pub fn closed(&self) -> bool {
        self.0.closed.get()
    }
    /// `rl.pause()`: pauses the input; lines of the chunk at hand still come.
    pub fn pause(&self) {
        if !self.closed() && !self.0.paused.replace(true) {
            self.0.input.pause();
        }
    }
    /// `rl.resume()`.
    pub fn resume(&self) {
        if !self.closed() && self.0.paused.replace(false) {
            self.0.input.resume();
        }
    }
    /// `rl.close()`: pauses the input, which is still its owner's to destroy.
    pub fn close(&self) {
        if self.closed() {
            return;
        }
        self.pause();
        self.0.closed.set(true);
        for listening in self.0.from_input.take() {
            listening.off();
        }
        self.0.close.emit(&());
    }
    /// `rl[Symbol.asyncIterator]()`: `while let Some(line) = lines.next().await` is `for await`.
    /// It holds the lines told from its first call on; every call gives the same one.
    pub fn lines(&self) -> Lines {
        let made = self.0.lines.borrow().clone();
        let queue = made.unwrap_or_else(|| {
            let queue = Queue::listen(self);
            *self.0.lines.borrow_mut() = Some(queue.clone());
            queue
        });
        Lines { rl: self.clone(), queue }
    }
    fn take(&self, chunk: &[u8]) {
        let mut text = self.0.decoder.borrow_mut().write(chunk);
        if self.0.saw_return_at.get().is_some_and(|at| time::now_ms() - at <= self.0.crlf_delay) {
            if text.starts_with('\n') {
                text.remove(0);
            }
            self.0.saw_return_at.set(None);
        }
        if text.is_empty() {
            return;
        }
        let mut lines = split(&text);
        let Some(rest) = lines.pop() else { return };
        if lines.is_empty() {
            self.0.buffer.borrow_mut().push_str(rest);
            return;
        }
        self.0.saw_return_at.set(text.ends_with('\r').then(time::now_ms));
        let first = self.0.buffer.replace(rest.to_owned()) + lines[0];
        self.0.line.emit(&first);
        for line in &lines[1..] {
            self.0.line.emit(&(*line).to_owned());
        }
    }
}
/// `text.split(/\r?\n|\r(?!\n)|\u2028|\u2029/)`.
fn split(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let (mut lines, mut start, mut at) = (Vec::new(), 0, 0);
    while at < bytes.len() {
        let length = match bytes[at..] {
            [b'\r', b'\n', ..] => 2,
            [b'\n' | b'\r', ..] => 1,
            [0xE2, 0x80, 0xA8 | 0xA9, ..] => 3,
            _ => {
                at += 1;
                continue;
            }
        };
        lines.push(&text[start..at]);
        at += length;
        start = at;
    }
    lines.push(&text[start..]);
    lines
}

/// More lines than this waiting pause the input until they are taken.
const HIGH_WATER_MARK: usize = 1024;
#[derive(Default)]
struct Queue {
    lines: RefCell<VecDeque<String>>,
    error: RefCell<Option<Error>>,
    paused: Cell<bool>,
    finished: Cell<bool>,
    waiting: Cell<bool>,
    /// The end was told to a waiting `next`, before a line of the same `line` event.
    over: Cell<bool>,
    listening: RefCell<Vec<Subscription>>,
    more: Notify,
}
impl Queue {
    fn listen(rl: &Interface) -> Rc<Self> {
        let this = Rc::new(Self::default());
        // Node waits forever for a line of an interface that closed before it was asked.
        this.finished.set(rl.closed());
        let [lines, failed, closed] = [(); 3].map(|()| this.clone());
        // Weak: the interface holds the queue, and with it these.
        let weak = Rc::downgrade(&rl.0);
        let listening = vec![
            rl.0.line.on(move |line| {
                lines.lines.borrow_mut().push_back(line.clone());
                lines.more.notify_waiters();
                if lines.lines.borrow().len() > HIGH_WATER_MARK
                    && !lines.paused.replace(true)
                    && let Some(rl) = weak.upgrade()
                {
                    Interface(rl).pause();
                }
            }),
            rl.0.error.on(move |e| {
                *failed.error.borrow_mut() = Some(e.clone());
                failed.finish();
            }),
            rl.0.close.on(move |()| closed.finish()),
        ];
        *this.listening.borrow_mut() = listening;
        this
    }
    fn finish(&self) {
        for listening in self.listening.take() {
            listening.off();
        }
        self.finished.set(true);
        self.paused.set(false);
        if self.waiting.get() && self.lines.borrow().is_empty() && self.error.borrow().is_none() {
            self.over.set(true);
        }
        self.more.notify_waiters();
    }
}
/// The lines of an `Interface`, from `lines()`.
pub struct Lines {
    rl: Interface,
    queue: Rc<Queue>,
}
impl Lines {
    /// The next line, `None` after the last. An error of the input comes after the lines read before it.
    pub async fn next(&mut self) -> Option<Result<String>> {
        loop {
            let more = self.queue.more.notified();
            self.queue.waiting.set(false);
            if self.queue.over.get() {
                return None;
            }
            let line = self.queue.lines.borrow_mut().pop_front();
            if let Some(line) = line {
                if self.queue.lines.borrow().is_empty() && self.queue.paused.replace(false) {
                    self.rl.resume();
                }
                return Some(Ok(line));
            }
            if let Some(e) = self.queue.error.take() {
                return Some(Err(e));
            }
            if self.queue.finished.get() {
                return None;
            }
            self.queue.waiting.set(true);
            more.await;
        }
    }
    /// `iterator.return()`, as `break` out of `for await` does: stops listening, and leaves the interface open.
    pub fn stop(&self) {
        self.queue.finish();
    }
}

#[cfg(test)]
mod tests {
    //! Runs the scenarios of `tests/oracle/readline.mjs`.
    use super::*;
    use crate::stream::PassThrough;
    use rt_core::runtime::run_test;
    use serde_json::{Value, json};

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
    }
    async fn run(s: &Value) -> Value {
        let input = PassThrough::new();
        input.on_error(|_| {});
        let crlf_delay = if s["crlfDelay"] == "Infinity" { Some(i64::MAX) } else { s["crlfDelay"].as_i64() };
        let rl = create_interface_with(input.as_readable(), InterfaceOptions { crlf_delay, signal: None });
        let act = {
            let (rl, input) = (rl.clone(), input.clone());
            move |what: &str| match what {
                "close" => rl.close(),
                "pause" => {
                    rl.pause();
                    let rl = rl.clone();
                    rt_core::time::set_timeout(20, move || rl.resume());
                }
                "destroy" => input.destroy(),
                "fail" => input.destroy_with(Error::new("broken")),
                _ => input.end(),
            }
        };
        let log = Rc::new(RefCell::new(Vec::<Value>::new()));
        let (l, a, on, n) = (log.clone(), act.clone(), s["act"].clone(), Cell::new(0));
        rl.on_line(move |line| {
            l.borrow_mut().push(json!(line));
            n.set(n.get() + 1);
            if on[0] == n.get() - 1 {
                a(on[1].as_str().unwrap());
            }
        });
        let l = log.clone();
        rl.on_close(move || l.borrow_mut().push(json!(["close"])));
        let l = log.clone();
        rl.on_error(move |e| l.borrow_mut().push(json!(["error", e.message()])));
        let got = Rc::new(RefCell::new(Vec::<Value>::new()));
        let over = Rc::new(Cell::new(true));
        if s["iterate"] == true {
            over.set(false);
            let (mut lines, got, over) = (rl.lines(), got.clone(), over.clone());
            tokio::task::spawn_local(async move {
                loop {
                    let next = match lines.next().await {
                        Some(Ok(line)) => json!(line),
                        Some(Err(e)) => json!(["error", e.message()]),
                        None => json!(["done"]),
                    };
                    let last = next.is_array();
                    got.borrow_mut().push(next);
                    if last {
                        return over.set(true);
                    }
                }
            });
            // An async function of JS runs up to its first `await` at once.
            tokio::task::yield_now().await;
        }
        for step in s["steps"].as_array().unwrap() {
            if let Some(ms) = step.as_i64() {
                rt_core::time::sleep(ms).await;
                continue;
            }
            if !input.writable_ended() && !input.destroyed() {
                input.write(bytes(step.as_str().unwrap()));
            }
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        }
        act(s["last"].as_str().unwrap());
        rt_core::time::sleep(60).await;
        json!([log.take(), got.take(), over.get(), rl.closed()])
    }

    #[test]
    fn lines_are_those_of_node() {
        let golden = std::env::var("RT_FS_READLINE").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/readline.json").into());
        let cases: Vec<(Value, Value)> = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
        let mut wrong = Vec::new();
        run_test(true, async {
            time::mock_now(1_700_000_000_000);
            for (scenario, want) in &cases {
                let got = run(scenario).await;
                if got != *want {
                    wrong.push(format!("{scenario}\n  node {want}\n  port {got}"));
                }
            }
        });
        wrong.sort_by_key(String::len);
        assert!(wrong.is_empty(), "{} of {} differ\n{}", wrong.len(), cases.len(), wrong[..wrong.len().min(10)].join("\n"));
    }

    #[test]
    fn many_waiting_lines_hold_the_input_back() {
        run_test(true, async {
            let input = PassThrough::new();
            let rl = create_interface(input.as_readable());
            let mut lines = rl.lines();
            input.end_with("x\n".repeat(5000));
            rt_core::time::sleep(1).await;
            assert!(input.is_paused());
            let mut n = 0;
            while let Some(line) = lines.next().await {
                assert_eq!(line.unwrap(), "x");
                n += 1;
            }
            assert_eq!(n, 5000);
            assert!(rl.closed());
        });
    }
}
