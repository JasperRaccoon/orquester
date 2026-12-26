//! Port of apps/daemon/src/knowledge/linking/inbox.pages.test.ts
//!
//! Worker tasks in parts, end to end: a real `InboxBroker` (with the run's real neighbour-context provider) behind the worker tools as an in-chat call
//! reaches them (`execute_tool_call`). Claude Code hides a tool result above about 49.5 KB from the model (a file path and a 2 KB preview), so no result may
//! exceed `KNOWLEDGE_WORKER_RESULT_MAX`: a larger task is read part by part from the task the chat holds, with no new lease, and answered once.
use indexmap::IndexMap;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_5::api_pkg::{
    KNOWLEDGE_WORKER_PART_MAX, KNOWLEDGE_WORKER_RESULT_MAX, KnowledgeConceptRef, KnowledgeEntryMeta, KnowledgeWorkerDoneReason, knowledge_routes,
    knowledge_worker_text_size,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_knowledge_linking_1::knowledge::linking::context::{CONTEXT_CONCEPTS_MAX, CONTEXT_HEADING, KnowledgeLinkGraphView, link_context_provider};
use orq_knowledge_linking_1::knowledge::linking::inbox::{InboxBroker, InboxBrokerOptions, SessionBudget};
use orq_knowledge_linking_1::knowledge::linking::testing::{MykgTaskInput, write_mykg_task};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryMirror, KnowledgeVectorIndex};
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{FakeVectorIndex, around, axis};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, FakeDaemonApiOverrides};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::abort::AbortController;
use rt::promise::Deferred;
use rt::testing::temp_dir;
use rt::{fs, json, path, re};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// The worker routes as `KnowledgeLinkingService::worker_next` / `worker_submit` answer them, over one broker.
fn broker_api(broker: &Rc<InboxBroker>) -> Rc<FakeDaemonApi> {
    let api = FakeDaemonApi::new();
    let (broker, inner) = (broker.clone(), Rc::downgrade(&api));
    let request = move |method: DaemonMethod, path: String, opts: DaemonRequestOptions| -> rt::LocalBoxFuture<'static, rt::Result<DaemonResponse>> {
        let (broker, inner) = (broker.clone(), inner.clone());
        Box::pin(async move {
            let body = opts.body.clone().unwrap_or_default();
            let text = |key: &str| body[key].as_str().unwrap_or_default().to_owned();
            if method == DaemonMethod::Post && path == knowledge_routes::WORKER_NEXT {
                if body.get("taskId").is_none() {
                    return Ok(DaemonResponse { status: 200, body: json::to_value(&broker.next(&text("sessionId"), None).await?) });
                }
                return Ok(match broker.held(&text("sessionId"), &text("taskId")) {
                    Err(error) => DaemonResponse { status: 400, body: json!({ "code": "KNOWLEDGE_INVALID", "message": error }) },
                    Ok(held) => DaemonResponse { status: 200, body: json::to_value(&held) },
                });
            }
            if method == DaemonMethod::Post && path == knowledge_routes::WORKER_SUBMIT {
                let answered = broker.submit(&text("sessionId"), &text("taskId"), &text("answer"), None).await?;
                return Ok(DaemonResponse { status: 200, body: json::to_value(&answered) });
            }
            inner.upgrade().unwrap().default_request(method, &path, opts).await
        })
    };
    api.overrides.replace(FakeDaemonApiOverrides { request: Some(Rc::new(request)), ..Default::default() });
    api
}

pub(crate) fn chat(thread_id: &str) -> ToolCaller {
    ToolCaller::Thread(ThreadCaller {
        thread_id: thread_id.into(),
        title: "Knowledge indexer".into(),
        project_path: "/w".into(),
        workspace: "w".into(),
        cwd: "/w".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "c1".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    })
}
pub(crate) fn text_of(result: &CallToolResult) -> String {
    let text = |part: &ContentBlock| if let ContentBlock::Text(text) = part { text.text.clone() } else { String::new() };
    result.content.iter().map(text).collect()
}

/// myKG's Pass 2 prompt: the document comes last (`context.rs` finds the entry by it).
fn pass2_prompt(document: &str) -> String {
    format!("SCHEMA\n======\n- Tactic\n- Tool\n\nNODES ALREADY EXTRACTED\n========================\n(none)\n\nDOCUMENT\n========\n{document}")
}
/// A document of about `bytes`, in paragraphs (every line unique).
fn document_of(tag: &str, bytes: usize) -> String {
    let mut lines = vec!["Author: Om Patel".to_owned(), String::new(), format!("# {tag}")];
    let (mut i, mut size) = (0, 0);
    while size < bytes {
        let line = format!("Paragraph {i} of {tag}: warm the account up for {} hours, then post — “café” rules ≤ 3 a day.", i % 72);
        size += line.len() + 2;
        i += 1;
        lines.extend([line, String::new()]);
    }
    lines.join("\n").trim().to_owned()
}
/// Name-normalization input: one name per line (`normalize_names batch i/n`).
fn name_list(bytes: usize) -> String {
    let mut lines = vec!["TYPE: Tactic".to_owned(), "NAMES:".to_owned()];
    let (mut i, mut size) = (0, 0);
    while size < bytes {
        let line = format!("- \"Warm-up routine {i} for a fresh TikTok account (48 h, “no likes”)\"");
        size += line.len() + 1;
        i += 1;
        lines.push(line);
    }
    lines.join("\n")
}

struct Mirrors {
    dir: String,
    ids: Vec<&'static str>,
}
impl KnowledgeEntryMirror for Mirrors {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        self.ids.iter().map(|id| Rc::new(KnowledgeEntryMeta { id: (*id).into(), ..Default::default() })).collect()
    }
    fn mykg_input_dir(&self) -> &str {
        &self.dir
    }
}
struct View {
    index: Rc<FakeVectorIndex>,
    concepts: HashMap<String, Rc<[KnowledgeConceptRef]>>,
}
impl KnowledgeLinkGraphView for View {
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.index.clone()
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]> {
        self.concepts.get(entry_id).cloned().unwrap_or_default()
    }
    fn contradicting(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
}

struct Task {
    id: String,
    user: String,
}
/// What the worker read of a task.
struct Seen {
    parts: usize,
    body: String,
}

/// worker tasks in parts, through the worker tools and the broker: a 75 KB name-normalization task and a 50 KB Pass 2 task never make a result over the
/// budget; the parts come from the held task without a lease; the context only goes where it fits and only those entries count as linked with it
#[rt::test]
async fn large_tasks_come_in_parts_and_no_result_is_over_the_budget() {
    let pass2_system = format!("You extract a knowledge graph from one document.\n{}", "Rules: name each concept for what the document claims. ".repeat(60));
    let normalize_system = format!("You merge names that mean the same thing.\n{}", "Group only exact synonyms; keep numbers distinct. ".repeat(50));
    let dir = temp_dir("orq-inbox-pages-");
    let mirrors = dir.join("mirrors");
    let inbox = dir.join("agent_inbox");
    fs::mkdir(&mirrors, fs::MkdirOptions::RECURSIVE).await.unwrap();

    // Entries: three targets (no concepts yet) and five neighbours with 12 concepts each.
    let mid_base =
        KNOWLEDGE_WORKER_PART_MAX - 1_400 - knowledge_worker_text_size(&format!("Instructions:\n{pass2_system}\n\nInput:\n{}", pass2_prompt("")));
    let mut mid = document_of("mid", mid_base - 200);
    while knowledge_worker_text_size(&mid) > mid_base {
        mid.truncate(mid.rfind("\n\n").unwrap());
    }
    let docs = [("ke_small", document_of("small", 2_000)), ("ke_mid", mid), ("ke_big", document_of("big", 50_000))];
    let index = Rc::new(FakeVectorIndex::new());
    let mut concepts = HashMap::new();
    for (id, _) in &docs {
        index.set(id, [axis(16, 0)]);
    }
    for i in 1..=5 {
        index.set(&format!("ke_n{i}"), [around(16, 0, i, 0.95)]);
        let concept =
            |j| KnowledgeConceptRef { id: format!("tactic-n{i}-{j}"), r#type: "Tactic".into(), name: format!("Neighbour {i} tactic {j}") };
        concepts.insert(format!("ke_n{i}"), (0..12).map(concept).collect());
    }
    for (id, text) in &docs {
        fs::write_file(&path::join(&[&mirrors, &format!("{id}.md")]), format!("{text}\n")).await.unwrap();
    }
    let shown: Rc<RefCell<Vec<String>>> = Rc::default();
    let log = shown.clone();
    let context_for = link_context_provider(
        Rc::new(Mirrors { dir: mirrors, ids: docs.iter().map(|(id, _)| *id).collect() }),
        Rc::new(View { index, concepts }),
        Some(Rc::new(move |entry_id: &str| log.borrow_mut().push(entry_id.to_owned()))),
    );
    let broker = InboxBroker::new(InboxBrokerOptions {
        watch: Some(None),
        budget: Some(SessionBudget { tasks: 12, tokens: 1_000_000 }),
        context_for: Some(context_for),
        ..InboxBrokerOptions::new(FakeClock::starting_at("2026-10-28T10:00:00.000Z"))
    });
    broker.attach(dir.path()).await.unwrap();

    let add_task = async |n: usize, step: &str, system: &str, user: String| {
        let input = MykgTaskInput { system, user: &user, step, context: &format!("{step} {n}"), created_at: &format!("2026-10-28T10:00:{n:02}.000Z") };
        Task { id: write_mykg_task(&inbox, input).await.unwrap(), user }
    };
    let [small_doc, mid_doc, big_doc] = docs.each_ref().map(|(_, text)| pass2_prompt(text));
    let normalize = add_task(0, "normalize_names", &normalize_system, name_list(75_000)).await;
    let big = add_task(1, "pass2", &pass2_system, big_doc).await;
    let mid = add_task(2, "pass2", &pass2_system, mid_doc).await;
    let small = add_task(3, "pass2", &pass2_system, small_doc).await;
    let both = format!("A: {}\n\nB: {}", document_of("pair a", 30_000), document_of("pair b", 30_000));
    let pair = add_task(4, "pair-check", "Say whether two claims contradict.", both).await;
    broker.rescan().await.unwrap();

    let api = broker_api(&broker);
    let call = |thread_id: &str, name: &'static str, args: Value| {
        let env = CallEnv { caller: chat(thread_id), api: api.clone(), signal: AbortController::new().signal(), principal: None };
        async move {
            let deps = ExecutorDeps { approvals: Some(None), ..Default::default() };
            let shown = args.to_string().chars().take(80).collect::<String>();
            let result = execute_tool_call(&deps, ToolCall::new(name, args), env).await;
            let size = knowledge_worker_text_size(&text_of(&result));
            assert!(size <= KNOWLEDGE_WORKER_RESULT_MAX, "{name} {shown}: {size}");
            result
        }
    };

    // The worker: read a task (every part of it), answer it once, until told to stop.
    let mut seen: IndexMap<String, Seen> = IndexMap::new();
    let mut out = text_of(&call("w1", "knowledge_worker_next_task", json!({})).await);
    while let Some(head) = re!(r"^(?:Accepted\.\n)?Task (\S+) · step (\S+)").exec(&out) {
        let task_id = head.str(1).to_owned();
        let parts = re!(r"\nThis task is in (\d+) parts\. Part 1 of \1:\n\n").exec(&out).map_or(1, |paged| paged.str(1).parse().unwrap());
        let mut texts = vec![out.clone()];
        let before = broker.counts();
        for part in 2..=parts {
            let r = call("w1", "knowledge_worker_next_task", json!({ "taskId": task_id, "part": part })).await;
            assert_eq!(r.is_error, None, "{}", text_of(&r));
            texts.push(text_of(&r));
            // Another chat can read none of it, and takes nothing.
            let other = call("w2", "knowledge_worker_next_task", json!({ "taskId": task_id, "part": part })).await;
            assert_eq!(other.structured_content.as_ref().unwrap()["code"], "KNOWLEDGE_INVALID");
            assert!(text_of(&other).contains("You do not hold task"));
        }
        assert_eq!(broker.counts(), before, "reading the parts leases, releases and counts nothing");
        seen.insert(task_id.clone(), Seen { parts, body: if parts == 1 { body_of_whole(&out) } else { body_of_parts(&texts, parts) } });
        let answer = json!({ "taskId": task_id, "answer": "{}" });
        if task_id == pair.id {
            // The last task: its answer's long-poll ends with the run.
            let submitted = rt::spawn(call("w1", "knowledge_worker_submit", answer));
            until(&broker, |broker| broker.counts().waiting == 1).await;
            broker.finish(KnowledgeWorkerDoneReason::RunFinished);
            out = text_of(&submitted.await);
            break;
        }
        out = text_of(&call("w1", "knowledge_worker_submit", answer).await);
        assert!(out.starts_with("Accepted.\n"), "{out}");
    }
    assert_eq!(out, "Accepted.\nNo task (run-finished). End your turn now.");
    assert_eq!(seen.keys().collect::<Vec<_>>(), [&normalize.id, &big.id, &mid.id, &small.id, &pair.id], "every task once, in order");
    assert_eq!(broker.counts().answered, 5);
    assert_eq!(broker.tasks_of("w1"), 5);
    assert!(!broker.knows("w2"), "the refused reads registered no chat");

    // Large tasks came in parts and were rebuilt exactly; the others came whole.
    assert!(seen[&normalize.id].parts >= 2);
    assert_eq!(seen[&normalize.id].body, format!("Instructions:\n{normalize_system}\n\nInput:\n{}", normalize.user));
    assert!(seen[&big.id].parts >= 2);
    assert!(
        seen[&big.id].body.starts_with(&format!("Instructions:\n{pass2_system}\n\nInput:\n{}\n\n{CONTEXT_HEADING}", big.user)),
        "a task already in parts gets its context in its parts"
    );
    assert!(seen[&pair.id].parts >= 2, "a round task gets the same parts");
    assert_eq!(seen[&mid.id].parts, 1, "the context never puts a task in parts");
    assert_eq!(seen[&small.id].parts, 1);
    let listed = |task: &Task| {
        let body = &seen[&task.id].body;
        body.find(CONTEXT_HEADING).map_or(0, |at| body[at..].split('\n').filter(|line| line.starts_with("- ")).count())
    };
    assert!(seen[&mid.id].body.contains(&format!("{}\n\n{CONTEXT_HEADING}", mid.user)), "the mid task keeps a context");
    assert!(listed(&mid) > 0 && listed(&mid) < CONTEXT_CONCEPTS_MAX, "shortened: {} concepts", listed(&mid));
    assert_eq!(listed(&small), CONTEXT_CONCEPTS_MAX);
    assert_eq!(listed(&big), CONTEXT_CONCEPTS_MAX);
    let mut shown = shown.take();
    shown.sort();
    assert_eq!(shown, ["ke_big", "ke_mid", "ke_small"], "only the entries whose task showed a block are linked with context");
    broker.dispose();
}

fn answer_of(out: &str) -> &str {
    out.strip_prefix("Accepted.\n").unwrap_or(out)
}

/// A one-part task's instructions and input (between the header line and the reply line).
fn body_of_whole(out: &str) -> String {
    let text = answer_of(out);
    text[text.find('\n').unwrap() + 1..text.rfind("\n\nReply with knowledge_worker_submit").unwrap()].to_owned()
}

/// The parts of a task joined back: a line break between parts, none after a part that stops mid-line.
fn body_of_parts(texts: &[String], parts: usize) -> String {
    let mut body = String::new();
    for (i, raw) in texts.iter().enumerate() {
        let text = answer_of(raw);
        let marker = format!("Part {} of {parts}:\n\n", i + 1);
        let from = text.find(&marker).unwrap() + marker.len();
        let part = &text[from..text.rfind(&format!("\n\nEnd of part {} of {parts}", i + 1)).unwrap()];
        let mid_line = i > 0 && texts[i - 1].contains(&format!("(it stops mid-line: part {} continues that line)", i + 1));
        if i > 0 && !mid_line {
            body.push('\n');
        }
        body.push_str(part);
    }
    body
}

/// Resolves once `predicate` holds, re-checked on every broker change (never a sleep).
async fn until(broker: &Rc<InboxBroker>, predicate: impl Fn(&InboxBroker) -> bool + 'static) {
    let holds: Deferred<()> = Deferred::new();
    let (seen, found) = (Rc::downgrade(broker), holds.clone());
    let check = move || {
        if seen.upgrade().is_some_and(|broker| predicate(&broker)) {
            found.resolve(());
        }
    };
    let check = Rc::new(check);
    let again = check.clone();
    let changes = broker.events.change.on(move |()| again());
    check();
    holds.promise().await;
    changes.off();
}
