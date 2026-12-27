//! Port of apps/daemon/src/knowledge/linking/inbox.test.ts
use super::*;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async};
use rt::testing::{TempDir, temp_dir};

use super::super::testing::mykg_task_id as task_id;

const RUN_FINISHED: KnowledgeWorkerNextResponse = KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::RunFinished };
const SESSION_BUDGET: KnowledgeWorkerNextResponse = KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::SessionBudget };

struct Harness {
    dir: TempDir,
    inbox: String,
    outbox: String,
    clock: Rc<FakeClock>,
    broker: Rc<InboxBroker>,
    ops: Rc<RefCell<Vec<String>>>,
    added: Cell<usize>,
}

/// The real files; writes and renames are recorded.
struct RecordingFiles {
    outbox: String,
    ops: Rc<RefCell<Vec<String>>>,
}
#[async_trait(?Send)]
impl InboxFiles for RecordingFiles {
    async fn readdir(&self, dir: &str) -> Result<Vec<String>> {
        NodeInboxFiles.readdir(dir).await
    }
    async fn read_file(&self, path: &str) -> Result<String> {
        NodeInboxFiles.read_file(path).await
    }
    async fn write_file(&self, path: &str, text: &str) -> Result<()> {
        let name = re!(r"\.[0-9a-f-]{36}\.tmp$").replace(&path[self.outbox.len() + 1..], ".tmp");
        self.ops.borrow_mut().push(format!("write {name}"));
        NodeInboxFiles.write_file(path, text).await
    }
    async fn append_file(&self, path: &str, text: &str) -> Result<()> {
        NodeInboxFiles.append_file(path, text).await
    }
    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.ops.borrow_mut().push(format!("rename {}", &to[self.outbox.len() + 1..]));
        NodeInboxFiles.rename(from, to).await
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        NodeInboxFiles.exists(path).await
    }
    async fn mkdir(&self, dir: &str) -> Result<()> {
        NodeInboxFiles.mkdir(dir).await
    }
}

async fn harness() -> Harness {
    harness_with(|_| {}).await
}

async fn harness_with(options: impl FnOnce(&mut InboxBrokerOptions)) -> Harness {
    let dir = temp_dir("orq-inbox-");
    let (inbox, outbox) = (dir.join("agent_inbox"), dir.join("agent_outbox"));
    let ops: Rc<RefCell<Vec<String>>> = Rc::default();
    let clock = FakeClock::starting_at("2026-10-23T10:00:00.000Z");
    let mut broker_options = unwatched(&clock);
    broker_options.files = Some(Rc::new(RecordingFiles { outbox: outbox.clone(), ops: ops.clone() }));
    options(&mut broker_options);
    let broker = InboxBroker::new(broker_options);
    broker.attach(dir.path()).await.unwrap();
    Harness { dir, inbox, outbox, clock, broker, ops, added: Cell::new(0) }
}

fn unwatched(clock: &Rc<FakeClock>) -> InboxBrokerOptions {
    InboxBrokerOptions { watch: Some(None), ..InboxBrokerOptions::new(clock.clone()) }
}

impl Harness {
    /// Writes a task the way myKG does (temp + rename).
    async fn add_task(&self, system: &str, user: &str) -> String {
        self.add_step_task(system, user, "pass2").await
    }
    async fn add_step_task(&self, system: &str, user: &str, step: &str) -> String {
        let n = self.added.replace(self.added.get() + 1);
        let context = format!("{step} {n}");
        let id = task_id(system, user, &context);
        let envelope = json!({
            "task_id": id,
            "step": step,
            "context_label": context,
            "system": system,
            "user": user,
            "max_tokens": 32000,
            "timeout_seconds": 172800,
            "created_at": format!("2026-10-23T10:00:{n:02}.000Z"),
        });
        let path = format!("{}/{id}.task.json", self.inbox);
        fs::write_file(&format!("{path}.tmp"), stringify(&envelope)).await.unwrap();
        fs::rename(&format!("{path}.tmp"), &path).await.unwrap();
        id
    }
    async fn next(&self, chat: &str) -> KnowledgeWorkerNextResponse {
        self.broker.next(chat, None).await.unwrap()
    }
    async fn submit(&self, chat: &str, task_id: &str, answer: &str) -> KnowledgeWorkerSubmitResponse {
        self.broker.submit(chat, task_id, answer, None).await.unwrap()
    }
    /// Submits, and ends the run once the call is parked waiting for the next task (a submit's answer long-polls).
    async fn submit_last(&self, chat: &str, task_id: &str, answer: &str) -> KnowledgeWorkerSubmitResponse {
        let (broker, chat, task_id, answer) = (self.broker.clone(), chat.to_owned(), task_id.to_owned(), answer.to_owned());
        let submitting = rt::spawn(async move { broker.submit(&chat, &task_id, &answer, None).await });
        flush_async().await;
        self.broker.finish(KnowledgeWorkerDoneReason::RunFinished);
        submitting.await.unwrap()
    }
    async fn answer_of(&self, id: &str) -> Value {
        parse(&fs::read_file_to_string(&format!("{}/{id}.answer.json", self.outbox)).await.unwrap()).unwrap()
    }
    /// An answer from an earlier myKG process, its `.done` written.
    async fn write_answer(&self, id: &str, answer: &str) {
        fs::write_file(&format!("{}/{id}.answer.json", self.outbox), stringify(&json!({ "task_id": id, "answer": answer }))).await.unwrap();
        fs::write_file(&format!("{}/{id}.done", self.outbox), "").await.unwrap();
    }
    async fn answers(&self) -> Vec<String> {
        fs::readdir(&self.outbox).await.unwrap()
    }
}

fn task_of(reply: KnowledgeWorkerNextResponse) -> KnowledgeWorkerTask {
    match reply {
        KnowledgeWorkerNextResponse::Task { task } => task,
        done => panic!("expected a task, got {done:?}"),
    }
}
fn next_of(submitted: KnowledgeWorkerSubmitResponse) -> KnowledgeWorkerNextResponse {
    match submitted {
        KnowledgeWorkerSubmitResponse::Accepted { next } => next,
        refused => panic!("expected an accepted answer, got {refused:?}"),
    }
}
fn refusal_of(submitted: KnowledgeWorkerSubmitResponse) -> String {
    match submitted {
        KnowledgeWorkerSubmitResponse::Refused { error } => error,
        accepted => panic!("expected a refusal, got {accepted:?}"),
    }
}

/// Resolves once `count` chats are parked in `next` (the broker announces every wait).
async fn until_waiting(broker: &Rc<InboxBroker>, count: i64) {
    let parked = Deferred::new();
    let check = {
        let (broker, parked) = (Rc::downgrade(broker), parked.clone());
        move || {
            if broker.upgrade().is_some_and(|broker| broker.counts().waiting >= count) {
                parked.resolve(());
            }
        }
    };
    let listening = broker.events.change.on({
        let check = check.clone();
        move |()| check()
    });
    check();
    parked.promise().await;
    listening.off();
}

/// accepts JSON, trimmed, with or without a ```json fence
#[test]
fn parse_accepts_json_with_or_without_a_fence() {
    assert_eq!(parse_worker_answer("  {\"nodes\":[],\"edges\":[]}\n"), Ok(r#"{"nodes":[],"edges":[]}"#.to_owned()));
    assert_eq!(parse_worker_answer("```json\n{\"a\":1}\n```"), Ok(r#"{"a":1}"#.to_owned()));
    assert_eq!(parse_worker_answer("```\n[1, 2]\n```"), Ok("[1, 2]".to_owned()));
}

/// refuses prose, half JSON and bare values with the parse error
#[test]
fn parse_refuses_prose_half_json_and_bare_values() {
    let prose = parse_worker_answer("Here is the JSON: {\"a\": 1}").unwrap_err();
    assert!(prose.contains("not valid JSON"), "{prose}");
    assert!(parse_worker_answer("{\"a\": ").is_err());
    assert!(parse_worker_answer("\"just a string\"").is_err());
    assert!(parse_worker_answer("   ").is_err());
}

/// sends a step's instructions once per chat, then points at the task they came with
#[rt::test]
async fn sends_instructions_once_per_chat() {
    let h = harness().await;
    let a = h.add_task("SYSTEM-PASS2", "entry A").await;
    let b = h.add_task("SYSTEM-PASS2", "entry B").await;
    let first = task_of(h.next("w1").await);
    assert_eq!(first.task_id, a);
    assert_eq!(first.instructions.as_deref(), Some("SYSTEM-PASS2"));
    assert_eq!(first.same_instructions_as, None);
    assert_eq!(first.input, "entry A");
    let second = task_of(next_of(h.submit("w1", &a, r#"{"nodes":[],"edges":[]}"#).await));
    assert_eq!(second.task_id, b);
    assert_eq!(second.instructions, None);
    assert_eq!(second.same_instructions_as.as_deref(), Some(a.as_str()));
    // Another chat gets the instructions in full the first time it sees them.
    let c = h.add_task("SYSTEM-PASS2", "entry C").await;
    let other = task_of(h.next("w2").await);
    assert_eq!(other.task_id, c);
    assert_eq!(other.instructions.as_deref(), Some("SYSTEM-PASS2"));
    // Different instructions are sent in full.
    let d = h.add_step_task("SYSTEM-NORMALIZE", "names", "normalize_names").await;
    let next = task_of(next_of(h.submit("w1", &b, "{}").await));
    assert_eq!(next.task_id, d);
    assert_eq!(next.instructions.as_deref(), Some("SYSTEM-NORMALIZE"));
}

/// shows chats the graph's own prompt in place of myKG's (systemPromptFor), sent once like any instructions; the task file is untouched
#[rt::test]
async fn shows_the_graphs_own_prompt() {
    let h = harness_with(|o| {
        o.system_prompt_for = Some(Rc::new(|system| Ok(system.replacen("ROOT PROMPT", "NEUTRAL PROMPT about contracts", 1))));
    })
    .await;
    let a = h.add_task("ROOT PROMPT\n## SCHEMA", "entry A").await;
    let b = h.add_task("ROOT PROMPT\n## SCHEMA", "entry B").await;
    let first = task_of(h.next("w1").await);
    assert_eq!(first.instructions.as_deref(), Some("NEUTRAL PROMPT about contracts\n## SCHEMA"));
    let second = task_of(next_of(h.submit("w1", &a, "{}").await));
    assert_eq!(second.task_id, b);
    assert_eq!(second.instructions, None, "the prompt shown is not sent twice to a chat");
    assert_eq!(second.same_instructions_as.as_deref(), Some(a.as_str()));
    let task_file = fs::read_file_to_string(&format!("{}/{a}.task.json", h.inbox)).await.unwrap();
    assert!(task_file.contains("ROOT PROMPT"), "what myKG wrote is what myKG reads back");
    // A swap that fails costs only the swap: the task is shown with myKG's prompt.
    let broken = harness_with(|o| o.system_prompt_for = Some(Rc::new(|_| Err(rt::Error::new("no prompts on disk"))))).await;
    broken.add_task("ROOT PROMPT", "entry").await;
    assert_eq!(task_of(broken.next("w1").await).instructions.as_deref(), Some("ROOT PROMPT"));
}

/// refuses an answer that does not parse and keeps the task with the chat to redo it
#[rt::test]
async fn refuses_an_answer_that_does_not_parse() {
    let h = harness().await;
    let a = h.add_task("S", "A").await;
    h.next("w1").await;
    let refused = refusal_of(h.submit("w1", &a, "I could not find any concepts.").await);
    assert!(re!(r"not valid JSON.*submit it again", "s").test(&refused), "{refused}");
    assert!(h.answers().await.is_empty(), "nothing reached myKG");
    assert_eq!(task_of(h.next("w1").await).task_id, a, "the same task comes back");
    let ok = h.submit_last("w1", &a, "```json\n{\"nodes\":[]}\n```").await;
    assert_eq!(ok, KnowledgeWorkerSubmitResponse::Accepted { next: RUN_FINISHED });
    assert_eq!(h.answer_of(&a).await, json!({ "task_id": a, "answer": "{\"nodes\":[]}" }));
}

/// repeated invalid answers retire the chat and hand its task to another chat
#[rt::test]
async fn repeated_invalid_answers_retire_the_chat() {
    let h = harness().await;
    let id = h.add_task("S", "A").await;
    h.next("w1").await;
    for _ in 0..3 {
        refusal_of(h.submit("w1", &id, "not JSON").await);
    }
    assert_eq!(h.next("w1").await, SESSION_BUDGET);
    assert_eq!(task_of(h.next("w2").await).task_id, id);
    assert!(h.answers().await.is_empty(), "invalid answers never reach myKG");
}

/// a task chats keep giving up on is handed out no more (maxGiveUpsPerTask); the others go on; a limit or a stop is not the task's fault
#[rt::test]
async fn a_task_chats_keep_giving_up_on_is_abandoned() {
    let h = harness_with(|o| o.max_give_ups_per_task = Some(2)).await;
    let bad = h.add_task("S", "BAD").await;
    let good = h.add_task("S", "GOOD").await;
    let abandoned: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = abandoned.clone();
    h.broker.events.abandoned.on(move |event| seen.borrow_mut().push(event.task_id.clone()));
    // w1 refuses three times, w2 ends holding it: two chats gave up.
    assert_eq!(task_of(h.next("w1").await).task_id, bad);
    for _ in 0..3 {
        h.submit("w1", &bad, "not JSON").await;
    }
    assert_eq!(task_of(h.next("w2").await).task_id, bad);
    assert_eq!(h.broker.give_ups_of(&bad), 1);
    // A usage limit took w3's chat away from it: not counted.
    h.broker.release("w2", false);
    assert_eq!(h.broker.give_ups_of(&bad), 1);
    assert_eq!(task_of(h.next("w3").await).task_id, bad);
    h.broker.release("w3", true);
    assert_eq!(h.broker.give_ups_of(&bad), 2);
    assert_eq!(*abandoned.borrow(), [bad]);
    let counts = h.broker.counts();
    assert_eq!((counts.pending, counts.leased), (1, 0), "an abandoned task is neither pending nor leased");
    assert_eq!(task_of(h.next("w4").await).task_id, good, "the round goes on with the other tasks");
    // Without the option (a linking run: myKG waits for every task) a task is never abandoned.
    let run = harness().await;
    run.add_task("S", "ONLY").await;
    for chat in ["c1", "c2", "c3", "c4"] {
        run.next(chat).await;
        run.broker.release(chat, true);
    }
    assert_eq!(run.broker.counts().pending, 1);
}

/// writes the answer (temp + rename) strictly before the .done marker
#[rt::test]
async fn writes_the_answer_before_the_done_marker() {
    let h = harness().await;
    let a = h.add_task("S", "A").await;
    h.next("w1").await;
    h.submit_last("w1", &a, r#"{"x":1}"#).await;
    let expected =
        [format!("write {a}.answer.json.tmp"), format!("rename {a}.answer.json"), format!("write {a}.done.tmp"), format!("rename {a}.done")];
    assert_eq!(*h.ops.borrow(), expected);
    assert_eq!(fs::read_file_to_string(&format!("{}/{a}.done", h.outbox)).await.unwrap(), "");
}

/// leases a task to one chat and hands a released chat's task to the next asker
#[rt::test]
async fn leases_a_task_to_one_chat() {
    let h = harness().await;
    let a = h.add_task("S", "A").await;
    let b = h.add_task("S", "B").await;
    assert_eq!(task_of(h.next("w1").await).task_id, a);
    assert_eq!(task_of(h.next("w2").await).task_id, b);
    // Asking again re-serves the lease rather than taking another task.
    assert_eq!(task_of(h.next("w1").await).task_id, a);
    h.broker.release("w1", true);
    assert_eq!(task_of(h.next("w3").await).task_id, a, "the dead chat's task goes to the next one");
    assert_eq!(h.next("w1").await, SESSION_BUDGET, "a released chat gets no more work");
}

/// reads the task a chat holds again (a later part) without leasing, re-leasing or counting anything; a task it does not hold is refused with no side
/// effect
#[rt::test]
async fn reads_a_held_task_again_with_no_side_effect() {
    let h = harness_with(|o| o.budget = Some(SessionBudget { tasks: 2, tokens: 1_000_000 })).await;
    let a = h.add_task("S", "A").await;
    let b = h.add_task("S", "B").await;
    let c = h.add_task("S", "C").await;
    let first = h.next("w1").await;
    assert_eq!(task_of(first.clone()).task_id, a);
    let before = h.broker.counts();
    for _ in 0..5 {
        assert_eq!(h.broker.held("w1", &a), Ok(first.clone()), "the same view, every time");
    }
    assert_eq!(h.broker.counts(), before, "no lease taken or dropped");
    assert_eq!(h.broker.tasks_of("w1"), 0);

    // Another chat cannot read it, and reading it takes nothing from w1.
    assert_eq!(task_of(h.next("w2").await).task_id, b);
    let refused = h.broker.held("w2", &a).unwrap_err();
    assert!(refused.contains(&a) && refused.contains(&format!("Your task is {b}")), "{refused}");
    assert!(h.broker.held("w1", "no-such-task").is_err());
    assert!(h.broker.held("stranger", &a).is_err());
    assert!(!h.broker.knows("stranger"), "an unknown chat is not registered by a refused read");
    assert_eq!(h.broker.counts(), InboxCounts { pending: before.pending - 1, leased: before.leased + 1, ..before });
    assert!(!h.broker.gave_up("w2"));
    assert_eq!(task_of(h.next("w1").await).task_id, a, "w1 still holds its task");

    // Answering after the reads works as ever; the answered task is no longer held.
    assert_eq!(task_of(next_of(h.submit("w1", &a, "{}").await)).task_id, c);
    assert_eq!(h.broker.tasks_of("w1"), 1, "one task counted, not one per read");
    assert!(h.broker.held("w1", &a).is_err());
    // A chat released while holding a task gave up once, however often it read it.
    for _ in 0..3 {
        let _ = h.broker.held("w1", &c);
    }
    h.broker.release("w1", true);
    assert_eq!(h.broker.give_ups_of(&c), 1);
    assert_eq!(h.broker.held("w1", &c), Ok(SESSION_BUDGET), "a retired chat is told to stop");
    h.broker.finish(KnowledgeWorkerDoneReason::RunFinished);
    assert_eq!(h.broker.held("w2", &b), Ok(RUN_FINISHED));
}

/// an answer already given (by another chat) is accepted without a second write
#[rt::test]
async fn an_answer_already_given_is_accepted_without_a_write() {
    let h = harness().await;
    let a = h.add_task("S", "A").await;
    h.next("w1").await;
    h.broker.release("w1", true);
    h.next("w2").await;
    h.submit_last("w2", &a, "{}").await;
    next_of(h.submit("w1", &a, r#"{"late":true}"#).await);
    assert_eq!(h.answer_of(&a).await["answer"], "{}");
}

/// skips tasks myKG already has answers for (a resumed run)
#[rt::test]
async fn skips_tasks_already_answered() {
    let h = harness().await;
    let a = h.add_task("S", "A").await;
    let b = h.add_task("S", "B").await;
    h.write_answer(&a, "{}").await;
    let fresh = InboxBroker::new(unwatched(&h.clock));
    fresh.attach(h.dir.path()).await.unwrap();
    assert_eq!(task_of(fresh.next("w1", None).await.unwrap()).task_id, b);
}

/// answers a name-normalization task from an earlier answer to the very same prompt, whatever its batch label
#[rt::test]
async fn reuses_a_name_normalization_answer() {
    let h = harness().await;
    let system = "NORMALIZE-SYSTEM";
    let names = r#"{"Person":["Alice","Alice Smith"]}"#;
    let first = h.add_step_task(system, names, "normalize_names").await;
    assert_eq!(task_of(h.next("w1").await).task_id, first);
    let answer = r#"{"Person":{"Alice":"Alice Smith"}}"#;
    h.submit_last("w1", &first, answer).await;

    // The next run: the same names, but the batch moved (`normalize_names batch 2/3`): no chat is asked.
    let run2 = InboxBroker::new(unwatched(&h.clock));
    run2.attach(h.dir.path()).await.unwrap();
    let moved = h.add_step_task(system, names, "normalize_names").await;
    let other = h.add_step_task(system, r#"{"Tool":["Notion","notion.so"]}"#, "normalize_names").await;
    let pass2 = h.add_step_task(system, names, "pass2").await;
    run2.rescan().await.unwrap();
    assert_eq!(h.answer_of(&moved).await, json!({ "task_id": moved, "answer": answer }));
    assert!(h.answers().await.contains(&format!("{moved}.done")));
    assert_eq!(run2.counts().pending, 2, "a changed name list, and any other step, still go to a chat");
    let next = task_of(run2.next("w2", None).await.unwrap());
    assert!([other, pass2].contains(&next.task_id));
    assert_eq!(run2.counts().answered, 0, "a reused answer is no chat's work");
}

/// answers a Pass 2 task from the answer an earlier myKG process got for the same prompt under another batch label
#[rt::test]
async fn reuses_a_pass2_answer_of_an_earlier_process() {
    let h = harness().await;
    let system = "PASS2-SYSTEM";
    let document = "Contract between Newry and Acme, signed 2026-01-05.";
    // Answered before this broker existed (an interrupted run's earlier process), never indexed.
    let earlier = h.add_task(system, document).await;
    h.write_answer(&earlier, r#"{"nodes":[],"edges":[]}"#).await;

    // The run starts again: myKG numbers its batches in another order, so the same prompt has a new label.
    let resumed = InboxBroker::new(unwatched(&h.clock));
    resumed.attach(h.dir.path()).await.unwrap();
    let moved = h.add_task(system, document).await;
    let edited = h.add_task(system, &format!("{document} Amended.")).await;
    resumed.rescan().await.unwrap();
    assert_ne!(moved, earlier);
    assert_eq!(h.answer_of(&moved).await, json!({ "task_id": moved, "answer": "{\"nodes\":[],\"edges\":[]}" }));
    assert_eq!(task_of(resumed.next("w1", None).await.unwrap()).task_id, edited, "a changed document still goes to a chat");
    assert_eq!(resumed.counts().pending, 0);
}

/// never reuses an earlier answer its step's check now refuses: the task goes to a chat
#[rt::test]
async fn never_reuses_an_answer_its_check_refuses() {
    let h = harness().await;
    let (system, document) = ("PASS2-SYSTEM", "Contract between Newry and Acme.");
    let earlier = h.add_task(system, document).await;
    h.write_answer(&earlier, r#"{"nodes":[],"edges":[{"type":"bound_by","from":"x"}]}"#).await;

    let mut options = unwatched(&h.clock);
    options.validate = Some(Rc::new(|step, value, _| if step == "pass2" { pass2_answer_problem(value) } else { None }));
    let resumed = InboxBroker::new(options);
    resumed.attach(h.dir.path()).await.unwrap();
    let moved = h.add_task(system, document).await;
    resumed.rescan().await.unwrap();
    assert!(!h.answers().await.contains(&format!("{moved}.done")));
    assert_eq!(task_of(resumed.next("w1", None).await.unwrap()).task_id, moved);
}

/// retires a chat at its task budget
#[rt::test]
async fn retires_a_chat_at_its_task_budget() {
    let h = harness_with(|o| o.budget = Some(SessionBudget { tasks: 2, tokens: 1_000_000 })).await;
    let ids = [h.add_task("S", "A").await, h.add_task("S", "B").await, h.add_task("S", "C").await];
    h.next("w1").await;
    h.submit("w1", &ids[0], "{}").await;
    assert_eq!(h.submit("w1", &ids[1], "{}").await, KnowledgeWorkerSubmitResponse::Accepted { next: SESSION_BUDGET });
    assert_eq!(h.broker.tasks_of("w1"), 2);
    assert_eq!(task_of(h.next("w2").await).task_id, ids[2]);
}

/// retires a chat whose context estimate passed the token budget
#[rt::test]
async fn retires_a_chat_at_its_token_budget() {
    let h = harness_with(|o| o.budget = Some(SessionBudget { tasks: 100, tokens: 100 })).await;
    let system = "S".repeat(200);
    let a = h.add_task(&system, "A").await;
    h.add_task(&system, "B").await;
    h.next("w1").await;
    let answer = h.submit("w1", &a, &stringify(&json!({ "text": "x".repeat(300) }))).await;
    assert_eq!(answer, KnowledgeWorkerSubmitResponse::Accepted { next: SESSION_BUDGET });
}

/// `broker.next(chat)`, not awaited.
fn asking(broker: &Rc<InboxBroker>, chat: &'static str) -> Promise<Result<KnowledgeWorkerNextResponse>> {
    let broker = broker.clone();
    rt::spawn(async move { broker.next(chat, None).await })
}

/// holds a call until a task appears, and says done when the run ends
#[rt::test]
async fn holds_a_call_until_a_task_appears() {
    let h = harness().await;
    let waiting = asking(&h.broker, "w1");
    until_waiting(&h.broker, 1).await;
    assert_eq!(h.broker.counts().waiting, 1);
    let id = h.add_task("S", "late").await;
    h.broker.rescan().await.unwrap();
    assert_eq!(task_of(waiting.await.unwrap()).task_id, id);
    let parked = asking(&h.broker, "w2");
    flush_async().await;
    h.broker.finish(KnowledgeWorkerDoneReason::RunFinished);
    assert_eq!(parked.await.unwrap(), RUN_FINISHED);
    assert_eq!(h.next("w3").await, RUN_FINISHED);
}

/// wakes a waiting chat from the inbox watcher (fs.watch), no rescan asked
#[rt::test]
async fn wakes_a_waiting_chat_from_the_watcher() {
    let h = harness().await;
    let watched = InboxBroker::new(InboxBrokerOptions::new(h.clock.clone()));
    watched.attach(h.dir.path()).await.unwrap();
    let waiting = asking(&watched, "w1");
    until_waiting(&watched, 1).await;
    let id = h.add_task("S", "seen by the watcher").await;
    assert_eq!(task_of(waiting.await.unwrap()).task_id, id);
    watched.dispose();
}

/// a broker disposed while it is still attaching (the run ended at once) opens no watcher
#[rt::test]
async fn a_broker_disposed_while_attaching_opens_no_watcher() {
    let h = harness().await;
    let open = Rc::new(Cell::new(0));
    let opened = open.clone();
    let mut options = InboxBrokerOptions::new(h.clock.clone());
    options.watch = Some(Some(Rc::new(move |_, _| {
        opened.set(opened.get() + 1);
        let closed = opened.clone();
        Ok(Subscription::new(move || closed.set(closed.get() - 1)))
    })));
    let broker = InboxBroker::new(options);
    let attaching = {
        let (broker, dir) = (broker.clone(), h.dir.join("late"));
        rt::spawn(async move { broker.attach(&dir).await })
    };
    broker.dispose();
    attaching.await.unwrap();
    assert_eq!(open.get(), 0, "no fs watcher outlives the run");
}

/// retires a chat that waited the whole long-poll with nothing to do
#[rt::test]
async fn retires_a_chat_that_waited_the_whole_long_poll() {
    let h = harness_with(|o| o.next_wait_ms = Some(60_000)).await;
    let waiting = asking(&h.broker, "w1");
    until_waiting(&h.broker, 1).await;
    h.clock.advance(60_000).await;
    assert_eq!(waiting.await.unwrap(), SESSION_BUDGET);
    assert_eq!(h.broker.counts().waiting, 0);
}

/// answers run-cancelled once cancelled, and refuses an unknown task
#[rt::test]
async fn answers_run_cancelled_and_refuses_an_unknown_task() {
    let h = harness().await;
    refusal_of(h.submit("w1", "nope", "{}").await);
    h.broker.finish(KnowledgeWorkerDoneReason::RunCancelled);
    assert_eq!(h.next("w1").await, KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::RunCancelled });
}

/// counts demand as the pending tasks no waiting chat will take
#[rt::test]
async fn counts_demand() {
    let h = harness().await;
    h.add_task("S", "A").await;
    h.add_task("S", "B").await;
    h.broker.rescan().await.unwrap();
    assert_eq!(h.broker.demand(), 2);
    h.next("w1").await;
    assert_eq!(h.broker.demand(), 1);
    assert!(h.broker.engaged("w1"));
    assert!(!h.broker.engaged("w9"));
}

/// adds the context after myKG's prompt for the tasks it is given for; the task file, its id and the answer's path stay myKG's
#[rt::test]
async fn adds_the_context_after_mykgs_prompt() {
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let block = "KNOWN CONCEPTS FROM SIMILAR ENTRIES\n===================================\n- Tactic: Alternatives pages";
    let steps = asked.clone();
    let h = harness_with(|o| {
        o.context_for = Some(Rc::new(move |envelope, _| {
            steps.borrow_mut().push(envelope.step.clone());
            Box::pin(async move { Ok((envelope.step == "pass2").then(|| block.to_owned())) })
        }));
    })
    .await;
    let user = "SCHEMA\n======\n...\n\nDOCUMENT\n========\nAlternatives pages convert well.";
    let pass2 = h.add_step_task("PASS2", user, "pass2").await;
    let pass1 = h.add_step_task("PASS1", "corpus", "pass1").await;
    assert_eq!(pass2, task_id("PASS2", user, "pass2 0"), "myKG's task id (prompt + label)");
    let task_path = format!("{}/{pass2}.task.json", h.inbox);
    let task_file = fs::read_file_to_string(&task_path).await.unwrap();

    let first = task_of(h.next("w1").await);
    assert_eq!(first.task_id, pass2);
    assert_eq!(first.input, format!("{user}\n\n{block}"), "the block comes after the document");
    assert_eq!(task_of(h.next("w1").await).input, first.input, "a held task shows the same view");
    let second = task_of(next_of(h.submit("w1", &pass2, r#"{"nodes":[],"edges":[]}"#).await));
    assert_eq!(second.task_id, pass1);
    assert_eq!(second.input, "corpus", "no block for another step");
    assert_eq!(*asked.borrow(), ["pass2", "pass1"], "the context is built once per task");

    assert_eq!(fs::read_file_to_string(&task_path).await.unwrap(), task_file, "the task file is untouched");
    assert_eq!(h.answer_of(&pass2).await["task_id"], pass2.as_str(), "answered under myKG's id: its cache key is unchanged");
    fs::read_file_to_string(&format!("{}/{pass2}.done", h.outbox)).await.unwrap();
    h.submit_last("w1", &pass1, "{}").await;
}

/// gives the context only the room the task leaves in one worker result, and a task already in parts at most one more part
#[rt::test]
async fn gives_the_context_only_the_room_left() {
    const PART: usize = KNOWLEDGE_WORKER_PART_MAX;
    let asked: Rc<RefCell<Vec<(usize, usize)>>> = Rc::default();
    let rooms = asked.clone();
    let h = harness_with(|o| {
        o.context_for = Some(Rc::new(move |envelope, room| {
            rooms.borrow_mut().push((str16::len(&envelope.user), room));
            Box::pin(async move { Ok(Some("x".repeat(room.min(5_000)))) })
        }));
    })
    .await;
    let system = "S".repeat(3_000);
    let small = h.add_task(&system, &"u".repeat(1_000)).await;
    let tight = h.add_task(&system, &"u".repeat(PART - 3_000 - 1_000)).await;
    let over = h.add_task(&system, &"u".repeat(PART)).await;
    let mut views: IndexMap<String, String> = IndexMap::new();
    let first = task_of(h.next("w1").await);
    views.insert(first.task_id, first.input);
    for id in [&small, &tight] {
        let next = task_of(next_of(h.submit("w1", id, "{}").await));
        views.insert(next.task_id, next.input);
    }
    assert!(views.keys().eq([&small, &tight, &over]));
    let asked = asked.borrow().clone();
    assert!(asked.iter().map(|(user, _)| *user).eq([1_000, PART - 4_000, PART]));
    for (user, room) in &asked {
        let envelope = InboxTaskEnvelope { system: system.clone(), user: "u".repeat(*user), ..InboxTaskEnvelope::default() };
        assert_eq!(*room, context_room(&envelope));
    }
    assert!(asked[1].1 > 0 && asked[1].1 < 5_000);
    assert!(asked[2].1 > 5_000 && asked[2].1 <= PART, "one more part at most");
    for id in [&small, &tight] {
        let shown = format!("Instructions:\n{system}\n\nInput:\n{}", views[id]);
        assert!(knowledge_worker_text_size(&shown) <= PART, "the task with its context fits one result");
    }
    assert_eq!(views[&small], format!("{}\n\n{}", "u".repeat(1_000), "x".repeat(5_000)));
    assert_eq!(views[&over], format!("{}\n\n{}", "u".repeat(PART), "x".repeat(5_000)), "a task already in parts gets its context too");
}

/// a context that fails costs only the context
#[rt::test]
async fn a_context_that_fails_costs_only_the_context() {
    let h = harness_with(|o| o.context_for = Some(Rc::new(|_, _| Box::pin(async { Err(rt::Error::new("index gone")) })))).await;
    let id = h.add_task("S", "u").await;
    let task = task_of(h.next("w1").await);
    assert_eq!((task.task_id, task.input), (id, "u".to_owned()));
}

/// a step's own check refuses JSON that does not fit it, like an answer that does not parse
#[rt::test]
async fn a_steps_own_check_refuses_json_that_does_not_fit() {
    let h = harness_with(|o| {
        o.validate = Some(Rc::new(|step, value, _| {
            (step == "pair-check" && value.get("verdict").is_none()).then(|| "\"verdict\" is missing.".to_owned())
        }));
    })
    .await;
    let id = h.add_step_task("S", "u", "pair-check").await;
    h.next("w1").await;
    let answered: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let seen = answered.clone();
    h.broker.events.answered.on(move |event| seen.borrow_mut().push((event.step.clone(), event.answer.clone())));
    let refused = refusal_of(h.submit("w1", &id, r#"{"x":1}"#).await);
    assert!(refused.contains("\"verdict\" is missing."), "{refused}");
    assert!(answered.borrow().is_empty(), "an invalid answer must never be recorded");
    assert!(h.answers().await.is_empty(), "nothing written for a refused answer");
    let answer = r#"{"verdict":"consistent","note":"same"}"#;
    next_of(h.submit_last("w1", &id, answer).await);
    assert_eq!(*answered.borrow(), [("pair-check".to_owned(), answer.to_owned())], "the answer travels with the event");
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    rt::sort::sort(&mut names);
    names
}

/// removes the matching answered tasks (.done first, then answer and task), and nothing else
#[rt::test]
async fn clear_answered_removes_the_matching_tasks() {
    let dir = temp_dir("orq-inbox-clear-");
    let mine = task_id("S", "DOCUMENT mine", "pass2 chunk 1");
    let other = task_id("S", "DOCUMENT other", "pass2 chunk 2");
    for (id, user) in [(&mine, "DOCUMENT mine"), (&other, "DOCUMENT other")] {
        dir.write(&format!("agent_inbox/{id}.task.json"), stringify(&json!({ "task_id": id, "step": "pass2", "system": "S", "user": user })));
        dir.write(&format!("agent_outbox/{id}.answer.json"), stringify(&json!({ "task_id": id, "answer": "{}" })));
        dir.write(&format!("agent_outbox/{id}.done"), "");
    }
    dir.write("agent_inbox/not-a-task.json", "x");
    let removed = clear_answered_tasks(dir.path(), &|envelope| envelope.user.ends_with("mine")).await.unwrap();
    assert_eq!(removed, [mine]);
    let left = |name: &str| fs::sync::readdir(&dir.join(name)).unwrap();
    assert_eq!(sorted(left("agent_inbox")), sorted(vec![format!("{other}.task.json"), "not-a-task.json".to_owned()]));
    assert_eq!(sorted(left("agent_outbox")), [format!("{other}.answer.json"), format!("{other}.done")]);
    assert!(clear_answered_tasks(&dir.join("missing"), &|_| true).await.unwrap().is_empty());
}

/// removes the task files no answer was written for, and keeps every answer (the cache) and answered task
#[rt::test]
async fn clear_unanswered_keeps_every_answer() {
    let dir = temp_dir("orq-inbox-clear-");
    let answered = task_id("S", "answered", "pass2 0");
    let waiting = task_id("S", "waiting", "pass2 1");
    let torn = task_id("S", "torn", "pass2 2");
    for id in [&answered, &waiting, &torn] {
        dir.write(&format!("agent_inbox/{id}.task.json"), stringify(&json!({ "task_id": id, "system": "S", "user": "u" })));
    }
    dir.write(&format!("agent_outbox/{answered}.answer.json"), stringify(&json!({ "task_id": answered, "answer": "{}" })));
    dir.write(&format!("agent_outbox/{answered}.done"), "");
    // An answer written without its `.done` (a crash between the two renames): myKG never read it.
    dir.write(&format!("agent_outbox/{torn}.answer.json"), stringify(&json!({ "task_id": torn, "answer": "{}" })));
    dir.write("orquester-answer-reuse.ndjson", "");

    let removed = clear_unanswered_tasks(dir.path()).await.unwrap();
    assert_eq!(sorted(removed), sorted(vec![waiting, torn.clone()]));
    let left = |name: &str| sorted(fs::sync::readdir(&dir.join(name)).unwrap());
    assert_eq!(left("agent_inbox"), [format!("{answered}.task.json")]);
    let kept = vec![format!("{answered}.answer.json"), format!("{answered}.done"), format!("{torn}.answer.json")];
    assert_eq!(left("agent_outbox"), sorted(kept));
    assert_eq!(left("."), ["agent_inbox", "agent_outbox", "orquester-answer-reuse.ndjson"]);
}

/// a session without an inbox yet clears nothing
#[rt::test]
async fn clear_unanswered_without_an_inbox() {
    let dir = temp_dir("orq-inbox-clear-");
    assert!(clear_unanswered_tasks(&dir.join("missing")).await.unwrap().is_empty());
}
