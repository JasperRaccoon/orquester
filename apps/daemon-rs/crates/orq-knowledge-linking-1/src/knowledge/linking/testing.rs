//! Port of apps/daemon/src/knowledge/linking/testing.ts
//!
//! Test doubles for the linking module: a fake worker-chat port whose "chats" work the inbox the way a real worker does (next → answer → submit … until done),
//! with per-account behaviour (a usage limit after N tasks, an invalid first answer), and helpers to write myKG-style task files.
use super::inbox::InboxBroker;
use super::runner::SpawnMykg;
use super::workers::{WorkerCandidate, WorkerLimit, WorkerOutcome, WorkerPause, WorkerPauseReason, WorkerPick, WorkerSessionPort};
use crate::knowledge::ports::KnowledgeRuntime;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeTokenCount, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, KnowledgeWorkerTask};
use orq_config_3::config_pkg::AccountCooldownReason;
use orq_workflows_agent_1::workflows::agent::failover::FailoverMemory;
use rt::abort::AbortSignal;
use rt::date::{self, Date};
use rt::{Deferred, Error, Promise, Result, crypto, fs, json, path, re, tick};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// How the chats of one account behave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeAccountBehaviour {
    /// After this many accepted answers the chat reports a usage limit (resetting at `resets_at`).
    pub limit_after: Option<usize>,
    pub resets_at: Option<String>,
    /// The chat's first answer is prose (refused), then it answers properly.
    pub invalid_first: bool,
}

/// A task's `input` as a chat was shown it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeWorkerInput {
    pub step: String,
    pub input: String,
}

/// One fake chat.
pub struct FakeWorkerSession {
    pub id: String,
    pub account_id: String,
    pub run_id: String,
    pub answered: RefCell<Vec<String>>,
    pub refused: Cell<i64>,
    pub seen_instructions: RefCell<Vec<Option<String>>>,
    /// Every task's input, in order.
    pub inputs: RefCell<Vec<FakeWorkerInput>>,
    /// `Some`: closed; true: its turn was interrupted first.
    pub stopped: Cell<Option<bool>>,
    /// The usage of the turn still running: reported (by `usage`) only once that turn ends.
    pub running_turn: Cell<Option<KnowledgeTokenCount>>,
    /// Usage of turns that ended beside the answers (an interrupted turn's).
    pub ended_turns: Cell<KnowledgeTokenCount>,
    pub interrupted: Cell<bool>,
    on_end: Rc<dyn Fn(WorkerOutcome)>,
}
impl FakeWorkerSession {
    /// The chat's work ends with `outcome` (the first one counts).
    pub fn end(&self, outcome: WorkerOutcome) {
        (self.on_end)(outcome)
    }
}

/// What a fake chat answers a task with.
pub type AnswerFor = Rc<dyn Fn(&KnowledgeWorkerTask) -> String>;

/// A plausible myKG answer: Pass 2 extractions name the entry file of the task input; a pair check is consistent.
pub fn default_answer(task: &KnowledgeWorkerTask) -> String {
    let answer = match task.step.as_str() {
        "pair-check" => json!({ "verdict": "consistent", "note": "Both say the same." }),
        "concept-check" => json!({ "same": false, "keep": "a", "reason": "Different things." }),
        "cluster-name" => json!({ "label": "Test topic" }),
        "concept-summary" => json!({ "text": "A test concept.", "positions": [] }),
        "family-summary" => json!({ "name": "A test question here", "text": "A test family.", "positions": [] }),
        "round-test" => json!({ "ok": true }),
        step => match re!(r"^FILE (\S+)", "m").exec(&task.input).filter(|_| step == "pass2") {
            Some(found) => {
                let file = found.str(1);
                let stem = file.strip_suffix(".md").unwrap_or(file);
                let node = json!({ "id": format!("concept-{stem}"), "type": "Concept", "name": format!("Concept {stem}"), "source_files": [file] });
                json!({ "nodes": [node], "edges": [] })
            }
            None => json!({ "concepts": [], "properties": [] }),
        },
    };
    json::stringify(&answer)
}

/// Calls a chat's tools go through (the service's worker methods, or a broker).
#[async_trait(?Send)]
pub trait FakeWorkerTools {
    async fn next(&self, session_id: &str) -> Result<KnowledgeWorkerNextResponse>;
    async fn submit(&self, session_id: &str, task_id: &str, answer: &str) -> Result<KnowledgeWorkerSubmitResponse>;
}

rt::string_enum! {
    /// `Auto`: chats work the inbox; `Manual`: the test drives them (`end`).
    pub enum FakeWorkerMode { Auto = "auto", Manual = "manual" }
}

/// `port.coolDowns[i]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeCoolDown {
    pub account_id: String,
    pub resets_at: Option<String>,
}

/// The optional arguments of TS's `new FakeWorkerPort(…)`.
#[derive(Clone, Default)]
pub struct FakeWorkerPortOptions {
    pub behaviour: IndexMap<String, FakeAccountBehaviour>,
    /// [`default_answer`] by default.
    pub answer_for: Option<AnswerFor>,
}

/// The fake worker chats. The fields are the test's to read and change.
pub struct FakeWorkerPort {
    pub accounts: Vec<String>,
    pub now: Rc<dyn Fn() -> Date>,
    pub behaviour: RefCell<IndexMap<String, FakeAccountBehaviour>>,
    pub answer_for: AnswerFor,
    /// `broker`'s own calls while `None`.
    pub tools: RefCell<Option<Rc<dyn FakeWorkerTools>>>,
    pub sessions: RefCell<Vec<Rc<FakeWorkerSession>>>,
    pub cool_downs: RefCell<Vec<FakeCoolDown>>,
    /// Account id → until when it is limited (ms).
    pub limited: RefCell<IndexMap<String, i64>>,
    /// Starts that fail (non-fatal) before one succeeds.
    pub fail_starts: Cell<i64>,
    /// `is_running` fails: the chats cannot be read.
    pub unreadable: Cell<bool>,
    /// Every `start` fails with this error (TS tests replace `port.start`).
    pub start_error: RefCell<Option<Error>>,
    /// Every `start` waits for it first.
    pub start_gate: RefCell<Option<Deferred<()>>>,
    /// Every `interrupt` waits for it first.
    pub interrupt_gate: RefCell<Option<Deferred<()>>>,
    pub mode: Cell<FakeWorkerMode>,
    pub broker: RefCell<Option<Rc<dyn Fn() -> Option<Rc<InboxBroker>>>>>,
    pub running: RefCell<IndexSet<String>>,
    /// The pool's chats by account that each pick was given.
    pub busy_seen: RefCell<Vec<IndexMap<String, i64>>>,
    /// `interrupt`, `usage` and `stop` calls in order (`interrupt:<id>`, `usage:<id>`, `stop:<id>`).
    pub calls: RefCell<Vec<String>>,
    /// Usage of chats this port did not start (a previous daemon's), until they are stopped.
    pub foreign_usage: RefCell<IndexMap<String, KnowledgeTokenCount>>,
    started: Cell<i64>,
    /// Session id → how its chat's work ended.
    watches: RefCell<IndexMap<String, Deferred<WorkerOutcome>>>,
    /// The chats work on their own (`rt::spawn`).
    this: Weak<Self>,
}
impl FakeWorkerPort {
    /// `new FakeWorkerPort(accounts, now, behaviour, answerFor)`.
    pub fn new(accounts: Vec<String>, now: Rc<dyn Fn() -> Date>, options: FakeWorkerPortOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            accounts,
            now,
            behaviour: RefCell::new(options.behaviour),
            answer_for: options.answer_for.unwrap_or_else(|| Rc::new(default_answer)),
            tools: RefCell::default(),
            sessions: RefCell::default(),
            cool_downs: RefCell::default(),
            limited: RefCell::default(),
            fail_starts: Cell::new(0),
            unreadable: Cell::default(),
            start_error: RefCell::default(),
            start_gate: RefCell::default(),
            interrupt_gate: RefCell::default(),
            mode: Cell::new(FakeWorkerMode::Auto),
            broker: RefCell::default(),
            running: RefCell::default(),
            busy_seen: RefCell::default(),
            calls: RefCell::default(),
            foreign_usage: RefCell::default(),
            started: Cell::new(0),
            watches: RefCell::default(),
            this: this.clone(),
        })
    }

    fn session(&self, session_id: &str) -> Option<Rc<FakeWorkerSession>> {
        self.sessions.borrow().iter().find(|session| session.id == session_id).cloned()
    }

    /// A new chat, not yet working; its outcome.
    fn add_session(&self, id: &str, account_id: &str, run_id: &str) -> (Rc<FakeWorkerSession>, Promise<WorkerOutcome>) {
        let outcome = Deferred::new();
        let on_end: Rc<dyn Fn(WorkerOutcome)> = {
            let (this, id, outcome) = (self.this.clone(), id.to_owned(), outcome.clone());
            Rc::new(move |ended| {
                if let Some(port) = this.upgrade() {
                    port.running.borrow_mut().shift_remove(&id);
                }
                outcome.resolve(ended);
            })
        };
        let session = Rc::new(FakeWorkerSession {
            id: id.to_owned(),
            account_id: account_id.to_owned(),
            run_id: run_id.to_owned(),
            answered: RefCell::default(),
            refused: Cell::new(0),
            seen_instructions: RefCell::default(),
            inputs: RefCell::default(),
            stopped: Cell::new(None),
            running_turn: Cell::new(None),
            ended_turns: Cell::default(),
            interrupted: Cell::new(false),
            on_end,
        });
        let promise = outcome.promise();
        self.watches.borrow_mut().insert(id.to_owned(), outcome);
        self.sessions.borrow_mut().push(session.clone());
        (session, promise)
    }

    /// `void this.work(session)`: what it fails with is nobody's.
    fn start_work(&self, session: Rc<FakeWorkerSession>) {
        let Some(this) = self.this.upgrade().filter(|_| self.mode.get() == FakeWorkerMode::Auto) else { return };
        rt::spawn(async move {
            if let Err(error) = this.work(&session).await {
                tick::uncaught(&error);
            }
        })
        .detach();
    }

    fn tools_for(&self) -> Result<Rc<dyn FakeWorkerTools>> {
        let tools = self.tools.borrow().clone();
        if let Some(tools) = tools {
            return Ok(tools);
        }
        let broker = self.broker.borrow().clone();
        match broker.and_then(|broker| broker()) {
            Some(broker) => Ok(Rc::new(BrokerTools(broker))),
            None => Err(Error::new("FakeWorkerPort: no broker to work")),
        }
    }

    /// The chat's one turn: next → answer → submit … until done (or its account's limit).
    async fn work(&self, session: &FakeWorkerSession) -> Result<()> {
        let behaviour = self.behaviour.borrow().get(&session.account_id).cloned().unwrap_or_default();
        let tools = self.tools_for()?;
        let mut reply = tools.next(&session.id).await?;
        let mut refused_once = false;
        while let KnowledgeWorkerNextResponse::Task { task } = reply {
            if session.stopped.get().is_some() {
                return Ok(());
            }
            session.seen_instructions.borrow_mut().push(task.instructions.clone());
            session.inputs.borrow_mut().push(FakeWorkerInput { step: task.step.clone(), input: task.input.clone() });
            if behaviour.limit_after.is_some_and(|limit| session.answered.borrow().len() >= limit) {
                session.end(WorkerOutcome::Limit(WorkerLimit {
                    reason: AccountCooldownReason::UsageLimit,
                    resets_at: behaviour.resets_at.clone(),
                    message: "You've hit your limit".to_owned(),
                }));
                return Ok(());
            }
            let answer = if behaviour.invalid_first && !refused_once { "Sure! Here is what I found.".to_owned() } else { (self.answer_for)(&task) };
            match tools.submit(&session.id, &task.task_id, &answer).await? {
                KnowledgeWorkerSubmitResponse::Refused { error } => {
                    // Told to stop (it refused too often: the task goes to another chat), it ends its turn.
                    if error.contains("end your turn now") {
                        break;
                    }
                    refused_once = true;
                    session.refused.set(session.refused.get() + 1);
                    reply = KnowledgeWorkerNextResponse::Task { task: KnowledgeWorkerTask { instructions: None, ..task } };
                }
                KnowledgeWorkerSubmitResponse::Accepted { next } => {
                    session.answered.borrow_mut().push(task.task_id);
                    reply = next;
                }
            }
        }
        session.end(WorkerOutcome::Done);
        Ok(())
    }
}

/// The broker's own calls.
struct BrokerTools(Rc<InboxBroker>);
#[async_trait(?Send)]
impl FakeWorkerTools for BrokerTools {
    async fn next(&self, session_id: &str) -> Result<KnowledgeWorkerNextResponse> {
        self.0.next(session_id, None).await
    }
    async fn submit(&self, session_id: &str, task_id: &str, answer: &str) -> Result<KnowledgeWorkerSubmitResponse> {
        self.0.submit(session_id, task_id, answer, None).await
    }
}

/// Usage is like the daemon's port: a stopped chat's tab is deleted, and its turns' usage with it; a turn still running has not reported its usage yet.
#[async_trait(?Send)]
impl WorkerSessionPort for FakeWorkerPort {
    async fn pick(&self, _memory: &RefCell<FailoverMemory>, busy: &IndexMap<String, i64>) -> Result<WorkerPick> {
        self.busy_seen.borrow_mut().push(busy.clone());
        let now_ms = (self.now)().get_time() as i64;
        let limited = self.limited.borrow();
        for account_id in &self.accounts {
            if limited.get(account_id).is_none_or(|until| *until <= now_ms) {
                return Ok(WorkerPick::Chosen(WorkerCandidate { account_id: account_id.clone(), model: "sonnet".to_owned(), ..WorkerCandidate::default() }));
            }
        }
        Ok(WorkerPick::None(match self.accounts.iter().filter_map(|id| limited.get(id)).min() {
            None => WorkerPause { reason: WorkerPauseReason::NoAccount, resumes_at: None, message: "No Claude account.".to_owned() },
            Some(earliest) => WorkerPause {
                reason: WorkerPauseReason::UsageLimit,
                resumes_at: Some(date::iso(*earliest)),
                message: "Every account is at its limit.".to_owned(),
            },
        }))
    }
    async fn start(&self, candidate: &WorkerCandidate, run_id: &str, _memory: &RefCell<FailoverMemory>) -> Result<String> {
        let gate = self.start_gate.borrow().as_ref().map(Deferred::promise);
        if let Some(gate) = gate {
            gate.await;
        }
        if let Some(error) = self.start_error.borrow().clone() {
            return Err(error);
        }
        if self.fail_starts.get() > 0 {
            self.fail_starts.set(self.fail_starts.get() - 1);
            return Err(Error::new("create refused"));
        }
        self.started.set(self.started.get() + 1);
        let id = format!("w{}", self.started.get());
        let (session, _) = self.add_session(&id, &candidate.account_id, run_id);
        self.running.borrow_mut().insert(id.clone());
        self.start_work(session);
        Ok(id)
    }
    async fn watch(&self, session_id: &str, signal: AbortSignal) -> Result<WorkerOutcome> {
        let watched = self.watches.borrow().get(session_id).map(Deferred::promise);
        let outcome = watched.unwrap_or_else(|| {
            // An adopted chat (from before a restart): it works too.
            let (session, outcome) = self.add_session(session_id, self.accounts.first().map_or("", String::as_str), "");
            self.start_work(session);
            outcome
        });
        if signal.aborted() {
            return Ok(WorkerOutcome::Cancelled);
        }
        let ended = Deferred::new();
        let promise = ended.promise();
        signal.on_abort({
            let ended = ended.clone();
            move |_| {
                ended.resolve(WorkerOutcome::Cancelled);
            }
        });
        rt::spawn(async move {
            ended.resolve(outcome.await);
        })
        .detach();
        Ok(promise.await)
    }
    async fn cool_down(&self, account_id: &str, _memory: &RefCell<FailoverMemory>, outcome: &WorkerLimit) -> Result<()> {
        let resets_at = outcome.resets_at.clone().filter(|at| !at.is_empty());
        let until = match &resets_at {
            Some(at) => date::parse(at) as i64,
            None => (self.now)().get_time() as i64 + 3_600_000,
        };
        self.cool_downs.borrow_mut().push(FakeCoolDown { account_id: account_id.to_owned(), resets_at });
        self.limited.borrow_mut().insert(account_id.to_owned(), until);
        Ok(())
    }
    async fn usage(&self, session_id: &str) -> Result<KnowledgeTokenCount> {
        self.calls.borrow_mut().push(format!("usage:{session_id}"));
        let Some(session) = self.session(session_id) else {
            return Ok(self.foreign_usage.borrow().get(session_id).copied().unwrap_or_default());
        };
        if session.stopped.get().is_some() {
            return Ok(KnowledgeTokenCount::default());
        }
        let answered = session.answered.borrow().len() as i64;
        let ended = session.ended_turns.get();
        Ok(KnowledgeTokenCount { r#in: 1000 * answered + ended.r#in, out: 100 * answered + ended.out })
    }
    /// The running turn ends (interrupted): its usage is reported from now on.
    async fn interrupt(&self, session_id: &str) {
        let gate = self.interrupt_gate.borrow().as_ref().map(Deferred::promise);
        if let Some(gate) = gate {
            gate.await;
        }
        self.calls.borrow_mut().push(format!("interrupt:{session_id}"));
        let Some(session) = self.session(session_id) else { return };
        session.interrupted.set(true);
        if let Some(turn) = session.running_turn.take() {
            let ended = session.ended_turns.get();
            session.ended_turns.set(KnowledgeTokenCount { r#in: ended.r#in + turn.r#in, out: ended.out + turn.out });
        }
    }
    async fn stop(&self, session_id: &str) {
        self.calls.borrow_mut().push(format!("stop:{session_id}"));
        if let Some(session) = self.session(session_id).filter(|session| session.stopped.get().is_none()) {
            session.stopped.set(Some(session.interrupted.get()));
        }
        self.foreign_usage.borrow_mut().shift_remove(session_id);
        self.running.borrow_mut().shift_remove(session_id);
        let watch = self.watches.borrow().get(session_id).cloned();
        if let Some(watch) = watch {
            watch.resolve(WorkerOutcome::Closed);
        }
    }
    async fn is_running(&self, session_id: &str) -> Result<bool> {
        if self.unreadable.get() {
            return Err(Error::new("The agent host is not running."));
        }
        Ok(self.running.borrow().contains(session_id))
    }
}

/// myKG's task id (`AgentAdapter._make_task_id`).
pub fn mykg_task_id(system: &str, user: &str, context: &str) -> String {
    crypto::sha256_hex(format!("{system}\n--user--\n{user}\n--ctx--\n{context}"))
}

/// The task [`write_mykg_task`] writes.
#[derive(Clone, Copy, Debug, Default)]
pub struct MykgTaskInput<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub step: &'a str,
    pub context: &'a str,
    pub created_at: &'a str,
}

/// Writes a task envelope into an inbox as myKG does (temp + rename); its id.
pub async fn write_mykg_task(inbox: &str, input: MykgTaskInput<'_>) -> Result<String> {
    let id = mykg_task_id(input.system, input.user, input.context);
    let envelope = json!({
        "task_id": id,
        "step": input.step,
        "context_label": input.context,
        "system": input.system,
        "user": input.user,
        "max_tokens": 32000,
        "timeout_seconds": 172800,
        "created_at": input.created_at,
    });
    let path = path::join(&[inbox, &format!("{id}.task.json")]);
    let tmp = format!("{path}.tmp");
    fs::write_file(&tmp, json::stringify_pretty(&envelope, 2)).await?;
    fs::rename(&tmp, &path).await?;
    Ok(id)
}

/// The fake `mykg extract-graph` (`fixtures/fake-mykg.mjs`).
pub static FAKE_MYKG: LazyLock<String> = LazyLock::new(|| rt::testing::fixture_path("knowledge/linking/fixtures/fake-mykg.mjs"));

/// Runs the fake myKG with Node, whatever binary path the runner was given.
pub fn fake_spawn() -> SpawnMykg {
    Rc::new(|_file, args, options| {
        let args: Vec<&str> = std::iter::once(FAKE_MYKG.as_str()).chain(args.iter().map(String::as_str)).collect();
        rt::process::spawn(&rt::process::node_path(), &args, options)
    })
}

/// A runtime that names no real file.
pub static FAKE_RUNTIME: LazyLock<KnowledgeRuntime> = LazyLock::new(|| KnowledgeRuntime {
    mykg_version: "0.4.10".to_owned(),
    mykg_bin: "/plugin/runtime/versions/0.4.10/venv/bin/mykg".to_owned(),
    python_bin: "/plugin/runtime/versions/0.4.10/venv/bin/python".to_owned(),
    embedding_model_dir: "/plugin/runtime/model".to_owned(),
    embedding_model_id: "Xenova/all-MiniLM-L6-v2".to_owned(),
    embedding_dimensions: 384,
    tiktoken_cache_dir: "/plugin/runtime/versions/0.4.10/tiktoken".to_owned(),
    ..KnowledgeRuntime::default()
});
