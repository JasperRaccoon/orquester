//! Port of apps/daemon/src/workflows/nodes/regex-worker.ts
//!
//! The IF / Switch `matches` operator, run OFF the event loop.
//!
//! The pattern guard in `@orquester/api` (`unsafe_regex_reason`) refuses the classic catastrophic shapes, but no heuristic catches
//! every slow pattern: `.*foo.*bar` over 100 KB took seconds, `a*a*a*b` never finished. A regular expression cannot be interrupted in
//! the thread that runs it, so the daemon runs every `matches` search in ONE lazily started worker with a hard deadline: past it the
//! worker is ended (the next search starts a fresh one) and the rule reads false, with a warning on the block. Searches are serialized:
//! one worker, one search at a time.
//!
//! TS's worker is a Node worker thread. Rust cannot end a thread, so here it is a `node` process: it can be killed, and the user's
//! JavaScript pattern still runs on V8, whose speed the deadline was set for. One JSON object per line each way, U+2028 and U+2029 escaped: `readline` ends a
//! line at them too.
use orq_api_5::api_pkg::{RuleMatchAnswer, RuleMatchJob, RuleMatcher};
use rt::json::{self, Value};
use rt::process::{self, ChildProcess, SIGKILL, SpawnOptions, Stdio};
use rt::readline;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Promise, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const RULE_MATCH_TIMEOUT_MS: i64 = 250;

/// The worker's body. It ends with its stdin, so with the daemon; the search's own (long) timeout is for a daemon that dies during one,
/// and has no part in the deadline.
const WORKER_SOURCE: &str = r#"
const { Script } = require("node:vm");
const search = new Script("new RegExp(message.source, message.flags).test(message.text)");
const escapes = { "\u2028": "\\u2028", "\u2029": "\\u2029" };
const post = (message) => process.stdout.write(JSON.stringify(message).replace(/[\u2028\u2029]/g, (end) => escapes[end]) + "\n");
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const message = (globalThis.message = JSON.parse(line));
  let result = false;
  let error;
  try {
    result = search.runInThisContext({ timeout: 10_000 });
  } catch (caught) {
    error = caught instanceof Error ? caught.message : String(caught);
  }
  post({ id: message.id, result, error });
});
post({ online: true });
"#;

struct RegexWorker {
    child: ChildProcess,
    /// Resolves once the worker runs (or ended): its boot never counts against a search's deadline.
    online: Deferred<()>,
}
impl RegexWorker {
    /// Ends it; resolves once it is gone.
    async fn terminate(&self) {
        self.child.kill(SIGKILL);
        let _ = self.child.exited().await;
    }
}

struct Pending {
    id: i64,
    answer: Deferred<RuleMatchAnswer>,
    timer: Option<Timer>,
}

fn unevaluated(reason: &str) -> RuleMatchAnswer {
    RuleMatchAnswer { result: false, warning: Some(format!("Rule \"matches\": the pattern could not be evaluated — {reason}")) }
}

/// Runs `matches` searches one at a time, each under the deadline. Shared as `Rc<RegexMatcher>`.
pub struct RegexMatcher {
    worker: RefCell<Option<Rc<RegexWorker>>>,
    pending: RefCell<Option<Pending>>,
    next_id: Cell<i64>,
    /// The last search asked for.
    chain: RefCell<Option<Promise<RuleMatchAnswer>>>,
}

impl RegexMatcher {
    fn new() -> Rc<Self> {
        Rc::new(Self { worker: RefCell::default(), pending: RefCell::default(), next_id: Cell::new(1), chain: RefCell::default() })
    }

    fn settle(&self, value: RuleMatchAnswer) {
        let current = self.pending.take();
        if let Some(current) = current {
            if let Some(timer) = current.timer {
                timer.clear();
            }
            current.answer.resolve(value);
        }
    }

    fn pending_id(&self) -> Option<i64> {
        self.pending.borrow().as_ref().map(|pending| pending.id)
    }

    fn is_current(&self, worker: &Rc<RegexWorker>) -> bool {
        self.worker.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, worker))
    }

    fn ensure_worker(self: &Rc<Self>) -> Result<Rc<RegexWorker>> {
        let current = self.worker.borrow().clone();
        if let Some(worker) = current {
            return Ok(worker);
        }
        let mut env = rt::env::all();
        // Meant for the daemon's other children: a preload has nothing to do here.
        env.shift_remove("NODE_OPTIONS");
        let options = SpawnOptions { stdio: [Stdio::Pipe, Stdio::Pipe, Stdio::Ignore].into(), env: Some(env), ..SpawnOptions::default() };
        let child = process::spawn(&process::node_path(), &["-e", WORKER_SOURCE], options)?;
        let created = Rc::new(RegexWorker { child: child.clone(), online: Deferred::new() });
        // A worker that is gone refuses the write; its exit follows.
        child.stdin().on_error(|_| {});
        child.stdout().on_error(|_| {});
        let (this, worker) = (Rc::downgrade(self), Rc::downgrade(&created));
        readline::create_interface(&child.stdout()).on_line(move |line| {
            let Ok(message) = json::parse(line) else { return };
            if message.get("online").is_some() {
                if let Some(worker) = worker.upgrade() {
                    worker.online.resolve(());
                }
                return;
            }
            let Some(this) = this.upgrade() else { return };
            if this.pending_id().is_none() || message.get("id").and_then(Value::as_i64) != this.pending_id() {
                return;
            }
            this.settle(match message.get("error") {
                Some(error) => unevaluated(&json::string(error)),
                None => RuleMatchAnswer { result: message.get("result") == Some(&Value::Bool(true)), warning: None },
            });
        });
        let gone = {
            let (this, worker) = (Rc::downgrade(self), Rc::downgrade(&created));
            move || Self::gone(&this, &worker)
        };
        child.on_error({
            let gone = gone.clone();
            move |_| gone()
        });
        child.on_exit(move |_, _| gone());
        *self.worker.borrow_mut() = Some(created.clone());
        Ok(created)
    }

    fn gone(this: &Weak<Self>, worker: &Weak<RegexWorker>) {
        let Some(worker) = worker.upgrade() else { return };
        worker.online.resolve(());
        let Some(this) = this.upgrade() else { return };
        // A worker the timeout already replaced ends quietly: its search was settled then.
        if !this.is_current(&worker) {
            return;
        }
        this.worker.take();
        this.settle(unevaluated("the regex worker stopped"));
    }

    async fn run_one(self: Rc<Self>, job: RuleMatchJob) -> RuleMatchAnswer {
        // Held until it runs or is gone: `online` settles through it, also when `close` lets go of it meanwhile.
        let booting = match self.ensure_worker() {
            Ok(worker) => worker,
            Err(error) => return unevaluated(error.message()),
        };
        booting.online.promise().await;
        drop(booting);
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let answer = Deferred::new();
        *self.pending.borrow_mut() = Some(Pending { id, answer: answer.clone(), timer: None });
        match self.ensure_worker() {
            Ok(target) => self.search(id, &job, target),
            Err(error) => self.settle(unevaluated(error.message())),
        }
        answer.promise().await
    }

    /// Arms the deadline of search `id`, then posts it.
    fn search(self: &Rc<Self>, id: i64, job: &RuleMatchJob, target: Rc<RegexWorker>) {
        let (this, late) = (self.clone(), target.clone());
        let timer = set_timeout(RULE_MATCH_TIMEOUT_MS, move || {
            if this.pending_id() != Some(id) {
                return;
            }
            // The search cannot be interrupted: end the worker; the next search starts a fresh one.
            if this.is_current(&late) {
                this.worker.take();
            }
            this.settle(RuleMatchAnswer {
                result: false,
                warning: Some(format!(
                    "Rule \"matches\": the pattern took longer than {RULE_MATCH_TIMEOUT_MS} ms to search and was stopped; the rule reads false"
                )),
            });
            rt::spawn(async move { late.terminate().await }).detach();
        });
        if let Some(pending) = self.pending.borrow_mut().as_mut() {
            pending.timer = Some(timer);
        }
        let message = json!({ "id": id, "source": job.source, "flags": job.flags, "text": job.text });
        let line = json::stringify(&message).replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
        target.child.stdin().write(format!("{line}\n"));
    }

    /// Queues a search now, behind the ones already asked for. Never fails: a search that cannot be evaluated, or is stopped at the
    /// deadline, reads false with a warning.
    pub fn r#match(self: &Rc<Self>, job: RuleMatchJob) -> Promise<RuleMatchAnswer> {
        let (this, before) = (self.clone(), self.chain.take());
        let next = rt::spawn(async move {
            if let Some(before) = before {
                before.await;
            }
            this.run_one(job).await
        });
        *self.chain.borrow_mut() = Some(next.clone());
        next
    }
    /// [`RegexMatcher::match`] as the function `evaluate_rules_async` and `evaluate_switch_async` take.
    pub fn matcher(self: &Rc<Self>) -> RuleMatcher {
        let this = self.clone();
        Rc::new(move |job| {
            let answer = this.r#match(job);
            Box::pin(async move { Ok(answer.await) })
        })
    }
    /// Terminates the worker (tests); a later search starts a new one. At daemon stop the worker ends with its stdin.
    pub async fn close(&self) {
        let current = self.worker.take();
        if let Some(current) = current {
            current.terminate().await;
        }
    }
}

/// The daemon's one matcher (lazy: no worker exists until a `matches` rule runs).
pub fn shared_regex_matcher() -> Rc<RegexMatcher> {
    thread_local!(static SHARED: Rc<RegexMatcher> = RegexMatcher::new());
    SHARED.with(Rc::clone)
}

#[cfg(test)]
#[path = "regex_worker_test.rs"]
mod regex_worker_test;
