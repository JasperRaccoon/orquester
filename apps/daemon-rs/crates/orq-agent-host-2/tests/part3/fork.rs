//! Port of apps/daemon/src/agent-host/orchestration/fork.test.ts
//!
//! Thread lineage, the host's fork: the cut a message names, the native path (a create-time resume of the provider's fork), the
//! transcript handoff (Grok, and any native refusal), and that the parent is never touched.
use crate::common::*;
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::{AttachmentPutInput, PruneAttachmentsInput};
use orq_agent_host_boxes_1::agent_host::adapter::{ForkConversationInput, ForkConversationResult};
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::{
    ContinuationTranscriptInput, FORK_TRANSCRIPT_MAX_BYTES, ForkHandoffStore, ForkRefusal, ForkTranscriptInput, ResolvedForkCut, build_continuation_transcript,
    build_fork_transcript, continuation_detail, create_file_fork_handoff_store, parse_fork_continuation, resolve_fork_cut, strip_fork_handoff, with_fork_handoff,
};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::OrchestratorSecrets;
use orq_agent_host_store_1::agent_host::store::{ThreadStoreOptions, create_thread_store};
use orq_agent_host_support_1::agent_host::host_protocol::{ForkHostThreadResponse, HostThreadProfile};
use orq_config_3::config_pkg::ForkHandoffRecord;
use rt::json::with;
use rt::testing::TempDir;

/// Every turn of these tests starts at "t", and ends there unless it still runs.
fn turn(turn_id: &str, state: &str, user_message_id: Option<&str>) -> Turn {
    let completed_at = if state == "running" { Value::Null } else { json!("t") };
    let mut turn = json!({
        "turnId": turn_id, "state": state, "turnCount": null, "requestedAt": "t", "startedAt": "t", "completedAt": completed_at, "assistantMessageId": null,
    });
    if let Some(id) = user_message_id {
        turn["userMessageId"] = json!(id);
    }
    serde_json::from_value(turn).unwrap()
}
fn done(turn_id: &str, user_message_id: &str) -> Turn {
    turn(turn_id, "completed", Some(user_message_id))
}
fn message(id: &str, role: &str, turn_id: Option<&str>, text: &str) -> ThreadItem {
    agent_message(id, role, turn_id, text, None)
}
/// A message of a subagent's, with `agent_id`.
fn agent_message(id: &str, role: &str, turn_id: Option<&str>, text: &str, agent_id: Option<&str>) -> ThreadItem {
    let mut item = json!({
        "kind": "message", "id": id, "role": role, "text": text, "turnId": turn_id, "streaming": false, "createdAt": "t", "updatedAt": "t",
    });
    if let Some(agent_id) = agent_id {
        item["agentId"] = json!(agent_id);
    }
    serde_json::from_value(item).unwrap()
}
#[track_caller]
fn assert_match(pattern: &rt::Regex, text: &str) {
    assert!(pattern.test(text), "no match in: {text}");
}

// resolveForkCut

fn three_turns() -> (Vec<Turn>, Vec<ThreadItem>) {
    let turns = ["1", "2", "3"].map(|n| done(&format!("t{n}"), &format!("u{n}")));
    let items = ["1", "2", "3"].iter().flat_map(|n| {
        let turn_id = format!("t{n}");
        [("u", "user"), ("a", "assistant")].map(|(letter, role)| message(&format!("{letter}{n}"), role, Some(&turn_id), &format!("{letter}{n}")))
    });
    (turns.into(), items.collect())
}
/// The same, its last turn still running.
fn last_turn_running() -> (Vec<Turn>, Vec<ThreadItem>) {
    let (mut turns, items) = three_turns();
    turns[2] = turn("t3", "running", Some("u3"));
    (turns, items)
}
fn target(value: Value) -> ThreadForkTarget {
    serde_json::from_value(value).unwrap()
}
fn cut_at<'a>((turns, items): &'a (Vec<Turn>, Vec<ThreadItem>), at: Value) -> Result<ResolvedForkCut<'a>, ForkRefusal> {
    resolve_fork_cut(turns, items, &target(at))
}
fn kept(cut: &ResolvedForkCut<'_>) -> Vec<String> {
    cut.retained.iter().map(|turn| turn.turn_id.to_owned()).collect()
}
fn refusal_of(cut: Result<ResolvedForkCut<'_>, ForkRefusal>) -> String {
    match cut {
        Ok(cut) => panic!("not refused: {:?}", kept(&cut)),
        Err(refusal) => refusal.message,
    }
}
fn fork_point(message_id: &str, turn_id: &str) -> Option<ThreadForkPoint> {
    Some(ThreadForkPoint { message_id: message_id.into(), turn_id: turn_id.into(), origin: rt::Origin::new() })
}

/// "keeps every turn through an assistant message's own"
#[rt::test]
async fn keeps_every_turn_through_an_assistant_messages_own() {
    let state = three_turns();
    let cut = cut_at(&state, json!({ "messageId": "a2" })).unwrap();
    assert_eq!(kept(&cut), ["t1", "t2"]);
    assert_eq!(cut.first_removed_turn_id.as_deref(), Some("t3"));
    assert_eq!(cut.forked_from, fork_point("a2", "t2"));
}

/// "keeps every turn before a user message's own"
#[rt::test]
async fn keeps_every_turn_before_a_user_messages_own() {
    let state = three_turns();
    let cut = cut_at(&state, json!({ "messageId": "u2" })).unwrap();
    assert_eq!(kept(&cut), ["t1"]);
    assert_eq!(cut.first_removed_turn_id.as_deref(), Some("t2"));
}

/// "keeps nothing before the first prompt"
#[rt::test]
async fn keeps_nothing_before_the_first_prompt() {
    let state = three_turns();
    let cut = cut_at(&state, json!({ "messageId": "u1" })).unwrap();
    assert!(cut.retained.is_empty());
    assert_eq!(cut.first_removed_turn_id.as_deref(), Some("t1"));
}

/// "keeps the whole conversation from its last reply"
#[rt::test]
async fn keeps_the_whole_conversation_from_its_last_reply() {
    let state = three_turns();
    let cut = cut_at(&state, json!({ "messageId": "a3" })).unwrap();
    assert_eq!(cut.retained.len(), 3);
    assert_eq!(cut.first_removed_turn_id, None);
}

/// "without a message, keeps through the latest SETTLED turn"
#[rt::test]
async fn without_a_message_keeps_through_the_latest_settled_turn() {
    let running = last_turn_running();
    let cut = cut_at(&running, json!({})).unwrap();
    assert_eq!(kept(&cut), ["t1", "t2"]);
    assert_eq!(cut.first_removed_turn_id.as_deref(), Some("t3"));
    assert_eq!(cut.forked_from, None);
}

/// "refuses a reply whose turn is still running"
#[rt::test]
async fn refuses_a_reply_whose_turn_is_still_running() {
    let running = last_turn_running();
    refusal_of(cut_at(&running, json!({ "messageId": "a3" })));
    // …but forking BEFORE the running turn's prompt is fine.
    assert_eq!(cut_at(&running, json!({ "messageId": "u3" })).unwrap().retained.len(), 2);
}

/// "refuses reasoning, a subagent's words and an unanswered prompt"
#[rt::test]
async fn refuses_reasoning_a_subagents_words_and_an_unanswered_prompt() {
    let mut odd = three_turns();
    odd.1.extend([
        message("r1", "reasoning", Some("t1"), "r1"),
        agent_message("s1", "assistant", Some("t1"), "sub", Some("agent-1")),
        message("u4", "user", None, "u4"),
    ]);
    for (id, words) in [("r1", "reasoning"), ("s1", "subagent"), ("u4", "not been answered")] {
        let refusal = refusal_of(cut_at(&odd, json!({ "messageId": id })));
        assert!(refusal.contains(words), "{id}: {refusal}");
    }
}

/// "cuts by turn alone when no message is named"
#[rt::test]
async fn cuts_by_turn_alone_when_no_message_is_named() {
    let mut state = three_turns();
    for (n, turn) in state.0.iter_mut().enumerate() {
        turn.assistant_message_id = Some(format!("a{}", n + 1));
    }
    let through = cut_at(&state, json!({ "turnId": "t2" })).unwrap();
    assert_eq!(kept(&through), ["t1", "t2"]);
    assert_eq!(through.forked_from, fork_point("a2", "t2"));
    assert_eq!(kept(&cut_at(&state, json!({ "turnId": "t2", "role": "user" })).unwrap()), ["t1"]);
    assert!(refusal_of(cut_at(&state, json!({ "turnId": "t9" }))).contains("not part of this conversation"));
}

/// "takes the client's turn and role only for a message the window lost"
#[rt::test]
async fn takes_the_clients_turn_and_role_only_for_a_message_the_window_lost() {
    let state = three_turns();
    let cut = cut_at(&state, json!({ "messageId": "gone", "turnId": "t1", "role": "assistant" })).unwrap();
    assert_eq!(kept(&cut), ["t1"]);
    assert!(refusal_of(cut_at(&state, json!({ "messageId": "gone" }))).contains("loaded history"));
    let unknown = refusal_of(cut_at(&state, json!({ "messageId": "gone", "turnId": "nope", "role": "assistant" })));
    assert!(unknown.contains("not part of this conversation"), "{unknown}");
}

// The transcript handoff

fn transcript_within(items: &[ThreadItem], retained: &[Turn], parent_title: &str, budget_bytes: Option<i64>) -> Option<String> {
    build_fork_transcript(ForkTranscriptInput { items, retained: &started_turns(retained), parent_title, budget_bytes })
}
fn transcript_of(items: &[ThreadItem], retained: &[Turn]) -> String {
    transcript_within(items, retained, "P", None).unwrap()
}

/// "carries the kept turns' prompts and replies, nothing else"
#[rt::test]
async fn a_transcript_carries_the_kept_turns_prompts_and_replies_and_nothing_else() {
    let items = [
        message("u1", "user", Some("t1"), "first question"),
        message("r1", "reasoning", Some("t1"), "thinking"),
        message("a1", "assistant", Some("t1"), "first answer"),
        agent_message("s1", "assistant", Some("t1"), "subagent", Some("x")),
        message("u2", "user", Some("t2"), "second question"),
        message("a2", "assistant", Some("t2"), "second answer"),
    ];
    let transcript = transcript_within(&items, &[done("t1", "u1")], "Parent", None).unwrap();
    assert!(transcript.starts_with("<forked-conversation>"), "{transcript}");
    for words in ["fork of \"Parent\"", "[User]\nfirst question", "[Assistant]\nfirst answer"] {
        assert!(transcript.contains(words), "{words}: {transcript}");
    }
    for words in ["thinking", "subagent", "second"] {
        assert!(!transcript.contains(words), "{words}: {transcript}");
    }
}

/// "keeps the original request and the newest messages within its budget, and marks what it left out"
#[rt::test]
async fn a_transcript_keeps_the_original_request_and_the_newest_messages_within_its_budget() {
    let big = "x".repeat(7_000);
    let turns: Vec<_> = (0..40).map(|i| done(&format!("t{i}"), &format!("u{i}"))).collect();
    let items: Vec<_> = (0..40).map(|i| message(&format!("u{i}"), "user", Some(&format!("t{i}")), &format!("q{i} {big}"))).collect();
    let transcript = transcript_of(&items, &turns);
    assert!(transcript.len() as i64 <= FORK_TRANSCRIPT_MAX_BYTES + 1_000);
    assert!(transcript.contains("[User]\nq0 "), "the original request is kept");
    assert!(!transcript.contains("q1 "));
    let left_out = rt::re!(r"\d+ messages were left out for length \(the original request and the newest ones are kept\)");
    assert!(left_out.test(&transcript));
    assert!(rt::re!(r"\[… \d+ messages omitted \(turns 2–\d+\) …\]").test(&transcript));
    let at = |words: &str| transcript.find(words).unwrap_or_else(|| panic!("no {words}"));
    assert!(at("q0 ") < at("omitted (turns") && at("omitted (turns") < at("q39 "), "in order");
}

/// "fits a small window's budget, and clips a long message without splitting a character"
///
/// A split pair could only show as a replacement character here: a string holds no half pair.
#[rt::test]
async fn a_transcript_fits_a_small_budget_and_clips_without_splitting_a_character() {
    let items = [message("u1", "user", Some("t1"), "first"), message("a1", "assistant", Some("t1"), &"😀".repeat(9_000))];
    let transcript = transcript_within(&items, &[done("t1", "u1")], "P", Some(2_000)).unwrap();
    assert!(transcript.contains("[User]\nfirst"));
    assert!(transcript.contains("cut in the middle to fit"));
    assert!(!transcript.contains('\u{fffd}'), "no half pair");
    let clipped = transcript_of(&[message("u1", "user", Some("t1"), &format!("{}a", "a😀".repeat(4_000)))], &[done("t1", "u1")]);
    assert!(!clipped.contains('\u{fffd}'), "clipping preserves Unicode");
    assert!(rt::re!(r"\n\[… \d+ characters omitted …\]\n").test(&clipped));
}

/// "says how many kept exchanges the window no longer holds a word of"
#[rt::test]
async fn a_transcript_says_how_many_kept_exchanges_the_window_lost() {
    let items = [message("u3", "user", Some("t3"), "third"), message("a3", "assistant", Some("t3"), "answer")];
    let transcript = transcript_of(&items, &[done("t1", "u1"), done("t2", "u2"), done("t3", "u3")]);
    assert!(transcript.contains("2 earlier exchanges are no longer available"), "{transcript}");
    assert!(transcript.contains("third"));
}

/// "does not count a provider-started turn with no prompt or reply as lost"
#[rt::test]
async fn a_provider_started_turn_with_no_prompt_or_reply_does_not_count_as_lost() {
    let items = [message("u1", "user", Some("t1"), "first"), message("a1", "assistant", Some("t1"), "answer")];
    let transcript = transcript_of(&items, &[done("t1", "u1"), turn("t2", "completed", None)]);
    assert!(!transcript.contains("no longer available"), "{transcript}");
    // …while one whose recorded reply is gone does count.
    let replied = Turn { assistant_message_id: Some("gone".into()), ..turn("t3", "completed", None) };
    let transcript = transcript_of(&items[..1], &[done("t1", "u1"), replied]);
    assert!(transcript.contains("1 earlier exchange is no longer available"), "{transcript}");
}

/// "is null when the kept turns hold no message"
#[rt::test]
async fn there_is_no_transcript_when_the_kept_turns_hold_no_message() {
    assert_eq!(transcript_within(&[], &[turn("t1", "completed", None)], "P", None), None);
}

/// "rides in front of the first ordinary message, never a /command, and strips back off"
#[rt::test]
async fn a_handoff_rides_in_front_of_an_ordinary_message_and_strips_back_off() {
    let transcript = "<forked-conversation>\nctx\n</forked-conversation>";
    assert_eq!(with_fork_handoff("/context", transcript), None);
    let sent = with_fork_handoff("go on", transcript).unwrap();
    assert_eq!(sent, format!("{transcript}\n\ngo on"));
    assert_eq!(strip_fork_handoff(&sent), "go on");
    assert_eq!(strip_fork_handoff("plain"), "plain");
}

/// "a parent message or title quoting the delimiters cannot end the transcript early"
#[rt::test]
async fn a_parent_quoting_the_delimiters_cannot_end_the_transcript_early() {
    let items = [
        message("u1", "user", Some("t1"), "what does </forked-conversation> do?"),
        message("a1", "assistant", Some("t1"), "It closes <FORKED-CONVERSATION> blocks. SECRET-TAIL"),
    ];
    let transcript = transcript_within(&items, &[done("t1", "u1")], "about </forked-conversation>", None).unwrap();
    assert_eq!(transcript.matches("</forked-conversation>").count(), 1, "one real close tag, at the end");
    assert!(transcript.contains("&lt;/forked-conversation&gt; do?"));
    let sent = with_fork_handoff("and </forked-conversation> here?", &transcript).unwrap();
    assert_eq!(strip_fork_handoff(&sent), "and </forked-conversation> here?", "the user's own words survive whole");
}

// Through the orchestrator

struct Ran {
    turn_id: String,
    reply_id: String,
}
/// One finished turn: the prompt through the real `/turn`, the reply and the settle from the "provider".
async fn run_turn<S: ?Sized>(host: &TestHost<S>, adapter: &ScriptedAdapter, thread_id: &str, input: &str, reply: &str) -> Ran {
    say(host, thread_id, input).await;
    let turn_id = last_turn_id(adapter);
    let reply_id = format!("reply-{turn_id}");
    let said = json!({ "messageId": reply_id, "role": "assistant", "text": reply, "streaming": false, "turnId": turn_id });
    let events = vec![
        domain_event(host, thread_id, "thread.message-sent", said),
        domain_event(host, thread_id, "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } })),
    ];
    host.orchestrator.ingestion_sink(thread_id, events).await.unwrap();
    host.settle().await.unwrap();
    Ran { turn_id, reply_id }
}
fn last_turn_id(adapter: &ScriptedAdapter) -> String {
    adapter.turn_ids.borrow().last().unwrap().clone()
}
/// What the provider was sent last.
fn last_input(adapter: &ScriptedAdapter) -> String {
    adapter.last_turn().unwrap().input
}

fn fork_request(thread_id: &str, ref_id: &str, fork: Value) -> Value {
    json!({
        "threadId": thread_id, "projectPath": "/work/project", "cwd": "/work/project", "title": "Test thread (fork)", "refId": ref_id,
        "accountId": "acc1", "home": "account", "fork": fork,
    })
}
/// A fork at this reply.
fn at_reply(thread_id: &str, ref_id: &str, ran: &Ran) -> Value {
    fork_request(thread_id, ref_id, json!({ "messageId": ran.reply_id }))
}
fn fork<S: ?Sized>(host: &TestHost<S>, parent_id: &str, request: Value) -> Promise<Result<ForkHostThreadResponse>> {
    host.orchestrator.fork_thread(parent_id, serde_json::from_value(request).unwrap())
}
/// An accepted fork, then a drain.
async fn forked<S: ?Sized>(host: &TestHost<S>, parent_id: &str, request: Value) -> ForkHostThreadResponse {
    let answered = fork(host, parent_id, request).await.unwrap();
    host.settle().await.unwrap();
    answered
}

/// The child's `thread.forked` row.
fn forked_row(host: &TestHost, thread_id: &str) -> Rc<ThreadActivityItem> {
    activities(host, thread_id).into_iter().find(|row| row.activity_kind == "thread.forked").expect("the child says it was forked, and how")
}
fn events_of_type(host: &TestHost, thread_id: &str, r#type: &str) -> Vec<Rc<DomainEvent>> {
    host.store.log(thread_id).into_iter().filter(|event| to_value(event)["type"] == r#type).collect()
}
/// What the user said, as the snapshot shows it.
async fn user_texts(host: &TestHost, thread_id: &str) -> Vec<String> {
    let read = snapshot(host, thread_id).await;
    read.items.iter().filter_map(ThreadItem::as_message).filter(|item| item.role == ThreadMessageRole::User).map(|item| item.text.clone()).collect()
}
/// The input of that thread's first session start.
fn start_of(adapter: &ScriptedAdapter, thread_id: &str) -> Option<Value> {
    let calls = adapter.calls.borrow();
    calls.iter().find(|call| call.kind == ScriptedCallKind::StartSession && call.thread_id.as_deref() == Some(thread_id)).map(|call| call.detail.clone().unwrap())
}
/// A thread "parent" of this agent.
async fn parent<S: ?Sized>(host: &TestHost<S>, ref_id: &str) -> String {
    host.create_thread(named("parent", ref_id)).await.unwrap()
}

/// A history replay of one turn's items, as `projectHistory` produces.
fn replay(items: &[Value]) -> Vec<RuntimeEvent> {
    let base = json!({
        "threadId": "child", "createdAt": "1970-01-01T00:00:00.000Z", "turnId": "turn-1", "raw": { "source": HISTORICAL_RAW_SOURCE, "payload": null },
    });
    let start = json!({ "eventId": "h-start", "type": "turn.started", "payload": {} });
    let end = json!({
        "eventId": "h-end", "type": "turn.completed", "payload": { "state": "completed", "tokenUsage": { "usageStatus": "unavailable" } },
    });
    let items = items.iter().map(|item| with(item.clone(), json!({ "type": "item.completed" })));
    std::iter::once(start).chain(items).chain([end]).map(|fields| runtime_event(with(base.clone(), fields))).collect()
}
fn the_first_prompt() -> Vec<Value> {
    let payload = json!({ "itemType": "user_message", "status": "completed", "title": "first", "detail": "first" });
    vec![json!({ "eventId": "h-user", "itemId": "h-user", "payload": payload })]
}

type Forks = Rc<RefCell<Vec<ForkConversationInput>>>;
/// An adapter whose own fork answers `cursor`; what it was asked is recorded. With `history`, the child's resume replays those items.
fn forking(id: AgentAdapterId, cursor: impl Fn(&ForkConversationInput) -> Value + 'static, history: Option<Vec<Value>>) -> (Rc<ScriptedAdapter>, Forks) {
    let forks = Forks::default();
    let asked = forks.clone();
    let turns = vec![ProviderThreadTurnSnapshot { id: "turn-1".into(), items: vec![] }];
    let adapter = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(id),
        fork_conversation: Some(Rc::new(move |input| {
            let resume_cursor = cursor(&input);
            asked.borrow_mut().push(input);
            Box::pin(async move { Ok(ForkConversationResult { resume_cursor }) })
        })),
        history: history.is_some().then(|| ThreadSnapshot { thread_id: "child".into(), turns }),
        project_history: history.map(|items| Rc::new(move |_: &ThreadSnapshot| Ok(replay(&items))) as Rc<_>),
        ..Default::default()
    });
    (adapter, forks)
}
fn forked_session(input: &ForkConversationInput) -> Value {
    json!({ "threadId": input.thread_id, "resume": "forked-session" })
}
/// An adapter whose own fork refuses.
fn refusing_to_fork() -> Rc<ScriptedAdapter> {
    create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        fork_conversation: Some(Rc::new(|_| Box::pin(async { Err(Error::new("compacted after that turn")) }))),
        ..Default::default()
    })
}
/// An adapter with no fork of its own.
fn plain(id: AgentAdapterId) -> Rc<ScriptedAdapter> {
    create_scripted_adapter(ScriptedAdapterOptions { id: Some(id), ..Default::default() })
}
fn host_of(of: &[&Rc<ScriptedAdapter>]) -> TestHost {
    create_test_host(TestHostOptions { adapters: adapters(of), ..Default::default() })
}

/// "native: forks through the message's turn and resumes the provider's fork in the child"
#[rt::test]
async fn native_forks_through_the_messages_turn_and_resumes_the_fork_in_the_child() {
    let (claude, forks) = forking(AgentAdapterId::Claude, forked_session, Some(the_first_prompt()));
    let host = host_of(&[&claude]);
    let parent_id = parent(&host, "claude").await;
    let first = run_turn(&host, &claude, &parent_id, "first", "one").await;
    run_turn(&host, &claude, &parent_id, "second", "two").await;
    let parent_log = host.store.log(&parent_id).len();
    let parent_cursor = to_value(&snapshot(&host, &parent_id).await.head.session)["resumeCursor"].clone();

    let result = forked(&host, &parent_id, at_reply("child", "claude", &first)).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Native);
    assert_eq!(result.lineage.forked_from, fork_point(&first.reply_id, &first.turn_id));
    assert_eq!(result.head.lineage.as_ref().unwrap().parent_thread_id, parent_id);
    assert_eq!(result.head.model_selection.model, "test-model", "the parent's model");
    assert_eq!(forks.borrow().len(), 1);
    assert_eq!(forks.borrow()[0].source_thread_id, parent_id);
    assert_eq!(forks.borrow()[0].source_resume_cursor, parent_cursor);
    assert_eq!(to_value(&forks.borrow()[0].cut), json!({ "retainedTurnIds": [first.turn_id], "firstRemovedTurnId": "turn-2" }));

    // The child resumes the fork at once and replays its history.
    assert_eq!(start_of(&claude, "child").unwrap()["resumeCursor"], json!({ "threadId": "child", "resume": "forked-session" }));
    assert!(replayed_into_the_child(&host).iter().any(|event| event["type"] == "item.completed"), "the fork's history is replayed into the child");
    assert_eq!(snapshot(&host, "child").await.head.lineage.as_ref().unwrap().relation, ThreadLineageRelation::Fork);

    // The parent is untouched: no event, no new session start.
    assert_eq!(host.store.log(&parent_id).len(), parent_log);
    host.stop().await.unwrap();
}
/// The replayed events the child's ingestion took.
fn replayed_into_the_child<S: ?Sized>(host: &TestHost<S>) -> Vec<Value> {
    let ingested = host.ingestion.ingested.borrow();
    let of_child = ingested.iter().filter(|event| event.thread_id == "child").map(to_value);
    of_child.filter(|event| event["raw"]["source"] == HISTORICAL_RAW_SOURCE).collect()
}

/// "native: the CHILD's keyed server travels with the fork and reaches the child's session start"
#[rt::test]
async fn native_the_childs_keyed_server_travels_with_the_fork() {
    let cursor = |_: &ForkConversationInput| json!({ "schemaVersion": 1, "sessionId": "ses_fork" });
    let (opencode, forks) = forking(AgentAdapterId::Opencode, cursor, Some(the_first_prompt()));
    let host = host_of(&[&opencode]);
    let parent_id = host.create_thread(TestThreadInput { home: Some(AccountHomeKind::System), ..named("parent", "opencode") }).await.unwrap();
    let first = run_turn(&host, &opencode, &parent_id, "first", "one").await;
    run_turn(&host, &opencode, &parent_id, "second", "two").await;
    let server_pool = json!({ "key": "profile-a", "env": { "XDG_CONFIG_HOME": "/profiles/a/xdg" } });

    let request = with(at_reply("child", "opencode", &first), json!({ "home": "system", "serverPool": server_pool }));
    let result = forked(&host, &parent_id, request).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Native);
    assert_eq!(to_value(&forks.borrow()[0])["serverPool"], server_pool);
    assert_eq!(to_value(&host.orchestrator.launch_config("child").unwrap().server_pool), server_pool);
    assert_eq!(start_of(&opencode, "child").unwrap()["serverPool"], server_pool);
    host.stop().await.unwrap();
}

fn profile(id: &str, revision: &str) -> HostThreadProfile {
    HostThreadProfile { profile_id: id.into(), revision: revision.into(), prepared_dir: format!("/prepared/{id}/claude/shared") }
}
async fn parent_with_profile(host: &TestHost) -> String {
    host.create_thread(TestThreadInput { profile: Some(profile("p1", "3")), ..named("parent", "claude") }).await.unwrap()
}
fn launch_profile(host: &TestHost, thread_id: &str) -> Option<HostThreadProfile> {
    host.orchestrator.launch_config(thread_id).unwrap().profile.clone()
}

/// "the child inherits the parent's Agent Profile unless the request names one (null = Global)"
#[rt::test]
async fn the_child_inherits_the_parents_agent_profile_unless_the_request_names_one() {
    let (claude, forks) = forking(AgentAdapterId::Claude, forked_session, Some(the_first_prompt()));
    let host = host_of(&[&claude]);
    let parent_id = parent_with_profile(&host).await;
    let (parent_profile, other_profile) = (Some(profile("p1", "3")), Some(profile("p2", "1")));
    let first = run_turn(&host, &claude, &parent_id, "first", "one").await;

    let inherited = forked(&host, &parent_id, at_reply("child", "claude", &first)).await;
    assert_eq!(inherited.head.profile_id.as_deref(), Some("p1"), "recorded on the child's thread.created");
    assert_eq!(forks.borrow()[0].profile, parent_profile, "the native fork is made with the child's profile");
    assert_eq!(launch_profile(&host, "child"), parent_profile);
    assert_eq!(start_of(&claude, "child").unwrap()["profile"], to_value(&parent_profile));

    let overridden = forked(&host, &parent_id, with(at_reply("child-2", "claude", &first), json!({ "profile": other_profile }))).await;
    assert_eq!(overridden.head.profile_id.as_deref(), Some("p2"));
    assert_eq!(forks.borrow()[1].profile, other_profile);
    assert_eq!(start_of(&claude, "child-2").unwrap()["profile"], to_value(&other_profile));

    let global = forked(&host, &parent_id, with(at_reply("child-3", "claude", &first), json!({ "profile": null }))).await;
    assert_eq!(global.head.profile_id, None);
    assert_eq!(forks.borrow()[2].profile, None);
    assert_eq!(launch_profile(&host, "child-3"), None);
    assert_eq!(start_of(&claude, "child-3").unwrap().get("profile"), None);

    // The parent is only read: its profile is what it was.
    assert_eq!(launch_profile(&host, &parent_id), parent_profile);
    host.stop().await.unwrap();
}

/// "a Global fork of a deleted profile's chat carries the daemon's fallback notice onto the child"
#[rt::test]
async fn a_global_fork_of_a_deleted_profiles_chat_carries_the_fallback_notice() {
    let claude = plain(AgentAdapterId::Claude);
    let host = host_of(&[&claude]);
    let parent_id = parent_with_profile(&host).await;
    let first = run_turn(&host, &claude, &parent_id, "first", "one").await;
    let notice = "Agent Profile \"Video\" was deleted; this chat now uses Global.";
    let fallback = json!({ "previousProfileId": "p1", "notice": notice });
    let warning = |thread_id: &str| activities(&host, thread_id).into_iter().find(|row| row.activity_kind == "runtime.warning");

    let request = with(at_reply("child", "claude", &first), json!({ "profile": null, "profileId": null, "profileFallback": fallback }));
    let child = forked(&host, &parent_id, request).await;
    assert_eq!(child.head.profile_id, None, "Global");
    let row = warning("child").expect("a notice");
    assert_eq!(row.summary, notice);
    assert_eq!(row.payload.get("profileId"), Some(&Value::Null));
    assert_eq!(row.payload["previousProfileId"], "p1");

    // A fallback beside a profile is not one: no notice.
    forked(&host, &parent_id, with(at_reply("child-2", "claude", &first), json!({ "profileFallback": fallback }))).await;
    assert!(warning("child-2").is_none());
    host.stop().await.unwrap();
}

/// Records every link, with how many of the child's events ingestion had taken by then.
#[derive(Default)]
struct Links {
    host: RefCell<Option<TestHost>>,
    made: RefCell<Vec<(String, String, usize)>>,
}
impl OrchestratorSecrets for Links {
    fn link(&self, thread_id: &str, parent_thread_id: &str) {
        let host = self.host.borrow().clone().unwrap();
        let before = host.ingestion.ingested.borrow().iter().filter(|event| event.thread_id == thread_id).count();
        self.made.borrow_mut().push((thread_id.to_owned(), parent_thread_id.to_owned(), before));
    }
    fn mask_value(&self, _thread_id: &str, value: Value) -> Value {
        value
    }
}

/// "links the child to its parent's secrets before its first event, native or transcript — never more"
#[rt::test]
async fn links_the_child_to_its_parents_secrets_before_its_first_event() {
    let links = Rc::new(Links::default());
    let (claude, _) = forking(AgentAdapterId::Claude, forked_session, Some(the_first_prompt()));
    let grok = plain(AgentAdapterId::Grok);
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&claude, &grok]), secrets: Some(links.clone()), ..Default::default() });
    *links.host.borrow_mut() = Some(host.clone());
    let parent_id = parent(&host, "claude").await;
    let first = run_turn(&host, &claude, &parent_id, "first", "one").await;
    forked(&host, &parent_id, at_reply("child", "claude", &first)).await;
    assert!(!replayed_into_the_child(&host).is_empty(), "the replay came after the link");
    let grok_parent = host.create_thread(named("grok-parent", "grok")).await.unwrap();
    let said = run_turn(&host, &grok, &grok_parent, "hello", "hi").await;
    forked(&host, &grok_parent, at_reply("grok-child", "grok", &said)).await;
    assert_eq!(*links.made.borrow(), [("child".to_owned(), parent_id, 0), ("grok-child".to_owned(), grok_parent, 0)]);
    host.stop().await.unwrap();
}

/// "transcript: an adapter without a fork gets the conversation with the child's first message"
#[rt::test]
async fn transcript_an_adapter_without_a_fork_gets_the_conversation_with_the_childs_first_message() {
    let grok = plain(AgentAdapterId::Grok);
    let host = host_of(&[&grok]);
    let parent_id = parent(&host, "grok").await;
    run_turn(&host, &grok, &parent_id, "remember SWORDFISH", "noted").await;
    let second = run_turn(&host, &grok, &parent_id, "and then?", "done").await;

    let result = forked(&host, &parent_id, at_reply("child", "grok", &second)).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Transcript);
    assert!(forked_row(&host, "child").payload.to_string().contains("no fork of its own"));

    // A /command first: not prefixed, the transcript keeps waiting.
    say(&host, "child", "/context").await;
    assert_eq!(last_input(&grok), "/context");

    say(&host, "child", "continue").await;
    let sent = last_input(&grok);
    assert!(sent.starts_with("<forked-conversation>"), "{sent}");
    assert!(sent.contains("remember SWORDFISH"), "{sent}");
    assert!(sent.ends_with("\n\ncontinue"), "{sent}");
    // The timeline keeps what the user typed.
    assert_eq!(user_texts(&host, "child").await, ["/context", "continue"]);

    say(&host, "child", "again").await;
    assert_eq!(last_input(&grok), "again", "handed over once");
    host.stop().await.unwrap();
}

/// That the provider was last sent the transcript, then these words.
#[track_caller]
fn assert_carried(adapter: &ScriptedAdapter, words: &str) {
    let sent = last_input(adapter);
    assert!(sent.starts_with("<forked-conversation>") && sent.contains("SWORDFISH") && sent.ends_with(&format!("\n\n{words}")), "{sent}");
}

/// "transcript: a first turn that fails keeps the handoff for the next message; one that succeeds does not"
#[rt::test]
async fn transcript_a_first_turn_that_fails_keeps_the_handoff_for_the_next_message() {
    let grok = plain(AgentAdapterId::Grok);
    let host = host_of(&[&grok]);
    let parent_id = parent(&host, "grok").await;
    let said = run_turn(&host, &grok, &parent_id, "remember SWORDFISH", "noted").await;
    forked(&host, &parent_id, at_reply("child", "grok", &said)).await;

    say(&host, "child", "continue").await;
    assert_carried(&grok, "continue");
    session_set(&host, "child", json!({ "status": "error", "activeTurnId": null, "lastError": "provider error" })).await;
    host.settle().await.unwrap();
    assert_eq!(snapshot(&host, "child").await.turns.last().unwrap().state, TurnState::Failed);

    say(&host, "child", "retry").await;
    assert_carried(&grok, "retry");
    complete_turn(&host, "child").await;

    say(&host, "child", "again").await;
    assert_eq!(last_input(&grok), "again", "delivered once it settled");
    host.stop().await.unwrap();
}

/// The file store, with the reviewer's window: the delivery mark is written before the turn is adopted, and an ingestion batch lands right there (a cold
/// child's first message).
struct BatchBeforeTheAdoption {
    files: Rc<dyn ForkHandoffStore>,
    host: RefCell<Option<TestHost>>,
    marks: Cell<usize>,
}
#[async_trait::async_trait(?Send)]
impl ForkHandoffStore for BatchBeforeTheAdoption {
    async fn load(&self, thread_id: &str) -> Result<Option<ForkHandoffRecord>> {
        self.files.load(thread_id).await
    }
    async fn save(&self, thread_id: &str, record: &ForkHandoffRecord) -> Result<()> {
        self.files.save(thread_id, record).await?;
        if record.delivered_turn_id.is_some() {
            self.marks.set(self.marks.get() + 1);
            if self.marks.get() == 1 {
                let host = self.host.borrow().clone().unwrap();
                let row = json!({ "id": "between", "activityKind": "runtime.warning", "summary": "a frame between the send and the adoption" });
                push_activity(&host, thread_id, row).await;
            }
        }
        Ok(())
    }
}

/// "transcript: the handoff record lives with the child; a failed carrier and a rewind past a completed one re-arm it, with a newer build's fields"
#[rt::test]
async fn transcript_a_failed_carrier_and_a_rewind_past_a_completed_one_re_arm_the_handoff() {
    let root = rt::testing::temp_dir("orq-fork-handoff-");
    let base = root.path().to_owned();
    let store = Rc::new(BatchBeforeTheAdoption {
        files: create_file_fork_handoff_store(Rc::new(move |thread_id| format!("{base}/{thread_id}/fork-handoff.json"))),
        host: RefCell::default(),
        marks: Cell::new(0),
    });
    let claude = refusing_to_fork();
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&claude]), fork_handoffs: Some(store.clone()), ..Default::default() });
    *store.host.borrow_mut() = Some(host.clone());
    let parent_id = parent(&host, "claude").await;
    let said = run_turn(&host, &claude, &parent_id, "remember SWORDFISH", "noted").await;
    assert_eq!(forked(&host, &parent_id, at_reply("child", "claude", &said)).await.strategy, ThreadForkStrategy::Transcript);
    let on_disk = async || rt::json::parse(&rt::fs::read_file_to_string(&root.join("child/fork-handoff.json")).await.unwrap()).unwrap();
    // A newer build's field on the record: every rewrite keeps it.
    let newer = json!({ "fromNewerBuild": { "kept": true } });
    root.write("child/fork-handoff.json", with(on_disk().await, newer.clone()).to_string());

    // The first message carries it, a batch lands before the turn is adopted, and the turn fails.
    say(&host, "child", "continue").await;
    assert_eq!(store.marks.get(), 1);
    assert!(last_input(&claude).contains("SWORDFISH"));
    let carrier = last_turn_id(&claude);
    assert_eq!(on_disk().await["deliveredTurnId"], carrier);
    assert_eq!(on_disk().await["fromNewerBuild"], newer["fromNewerBuild"], "an unknown field survives the delivery mark");
    session_set(&host, "child", json!({ "status": "error", "activeTurnId": null, "lastError": "boom" })).await;
    host.settle().await.unwrap();

    // The retry carries it again, and completes.
    run_turn(&host, &claude, "child", "retry", "ok").await;
    assert_carried(&claude, "retry");
    run_turn(&host, &claude, "child", "next", "ok").await;
    assert_eq!(last_input(&claude), "next", "delivered once its carrier completed");
    let delivered = on_disk().await;
    assert!(delivered["deliveredTurnId"].is_string(), "kept for the child's lifetime");
    assert_eq!(delivered["fromNewerBuild"], newer["fromNewerBuild"]);

    // A rewind past the completed carrier: the provider no longer has the parent's conversation.
    run(&host, "child", "revert", json!({ "targetTurnCount": 0 })).await;
    assert!(!calls_of(&claude, ScriptedCallKind::RollbackThread).is_empty());
    let rearmed = on_disk().await;
    assert_eq!(rearmed.get("deliveredTurnId"), None);
    assert_eq!(rearmed["fromNewerBuild"], newer["fromNewerBuild"], "and survives the re-arm");
    run_turn(&host, &claude, "child", "from the top", "ok").await;
    assert_carried(&claude, "from the top");
    host.stop().await.unwrap();
}

/// "falls back to the transcript when the native fork refuses, and says why"
#[rt::test]
async fn falls_back_to_the_transcript_when_the_native_fork_refuses_and_says_why() {
    let claude = refusing_to_fork();
    let host = host_of(&[&claude]);
    let parent_id = parent(&host, "claude").await;
    let first = run_turn(&host, &claude, &parent_id, "first", "one").await;
    let result = forked(&host, &parent_id, at_reply("child", "claude", &first)).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Transcript);
    assert!(forked_row(&host, "child").payload.to_string().contains("compacted after that turn"));
    assert_eq!(start_of(&claude, "child"), None, "nothing to resume: the child starts fresh on its first message");
    host.stop().await.unwrap();
}

/// "forks before the first prompt as an empty child, without asking the provider"
#[rt::test]
async fn forks_before_the_first_prompt_as_an_empty_child_without_asking_the_provider() {
    let (claude, forks) = forking(AgentAdapterId::Claude, |_| json!({}), None);
    let host = host_of(&[&claude]);
    let parent_id = parent(&host, "claude").await;
    run_turn(&host, &claude, &parent_id, "first", "one").await;
    let read = snapshot(&host, &parent_id).await;
    let prompt = read.items.iter().filter_map(ThreadItem::as_message).find(|item| item.role == ThreadMessageRole::User).unwrap();
    let result = fork(&host, &parent_id, fork_request("child", "claude", json!({ "messageId": prompt.id }))).await.unwrap();
    assert_eq!(result.strategy, ThreadForkStrategy::Empty);
    assert!(forks.borrow().is_empty());
    assert_eq!(result.head.lineage.unwrap().forked_from.unwrap().message_id, prompt.id);
    host.stop().await.unwrap();
}

/// "a repeat of the same fork answers the existing child; turns with no words left are `unavailable`"
#[rt::test]
async fn a_repeat_answers_the_existing_child_and_turns_with_no_words_left_are_unavailable() {
    let grok = plain(AgentAdapterId::Grok);
    let host = host_of(&[&grok]);
    let parent_id = parent(&host, "grok").await;
    let first = run_turn(&host, &grok, &parent_id, "q", "a").await;
    let made = fork(&host, &parent_id, at_reply("child", "grok", &first)).await.unwrap();
    let repeat = fork(&host, &parent_id, at_reply("child", "grok", &first)).await.unwrap();
    assert_eq!(repeat.strategy, made.strategy);
    assert_eq!(repeat.strategy, ThreadForkStrategy::Transcript);
    assert_eq!(events_of_type(&host, "child", "thread.created").len(), 1);

    // A settled turn with no words in the window (its messages long evicted, here never written): the conversation cannot be carried: `unavailable`,
    // never "before the first message".
    let wordless = host.create_thread(named("wordless", "grok")).await.unwrap();
    let old_turn = json!({
        "turnId": "old-turn", "messageId": "evicted-prompt", "interactionMode": "default",
        "settled": { "state": "completed", "completedAt": host.clock.now_iso() },
    });
    sink(&host, &wordless, "thread.turn-start-requested", old_turn).await;
    host.settle().await.unwrap();
    let lost = forked(&host, &wordless, fork_request("child-2", "grok", json!({}))).await;
    assert_eq!(lost.strategy, ThreadForkStrategy::Unavailable);
    let row = forked_row(&host, "child-2").payload.to_string();
    assert!(row.contains("could not be carried over"), "{row}");
    assert!(!row.contains("before the first message"), "{row}");
    host.stop().await.unwrap();
}

/// 600 rows of one batch: what was there before leaves the fold's activity window.
async fn push_out_of_the_window(host: &TestHost<dyn HostThreadStore>, thread_id: &str, turn_id: Option<&str>) {
    let rows = (0..600).map(|index| {
        let row = json!({ "id": format!("row-{index}"), "activityKind": "runtime.warning", "summary": format!("row {index}"), "turnId": turn_id });
        domain_event(host, thread_id, "thread.activity-appended", json!({ "activity": activity_row(host, row) }))
    });
    host.orchestrator.ingestion_sink(thread_id, rows.collect()).await.unwrap();
    host.settle().await.unwrap();
}

/// "a repeated fork answers the strategy the head recorded, after the window dropped its row and a restart"
#[rt::test]
async fn a_repeated_fork_answers_the_strategy_the_head_recorded() {
    let root = rt::testing::temp_dir("orq-fork-strategy-");
    let store = real_store(&root);
    let grok = plain(AgentAdapterId::Grok);
    let host = create_test_host_on(store.clone(), TestHostOptions { adapters: adapters(&[&grok]), ..Default::default() });
    let parent_id = parent(&host, "grok").await;
    let said = run_turn(&host, &grok, &parent_id, "q", "a").await;
    let request = at_reply("child", "grok", &said);
    assert_eq!(forked(&host, &parent_id, request.clone()).await.strategy, ThreadForkStrategy::Transcript);

    // A long child: its `thread.forked` row leaves the fold's activity window.
    push_out_of_the_window(&host, "child", None).await;
    let child = snapshot(&host, "child").await;
    assert!(!child.items.iter().filter_map(ThreadItem::as_activity).any(|item| item.activity_kind == "thread.forked"), "the row is out of the window");
    assert_eq!(child.head.fork_strategy, Some(ThreadForkStrategy::Transcript));
    assert_eq!(fork(&host, &parent_id, request.clone()).await.unwrap().strategy, ThreadForkStrategy::Transcript);
    host.stop().await.unwrap();

    let next = create_test_host_on(store.clone(), TestHostOptions { adapters: adapters(&[&plain(AgentAdapterId::Grok)]), ..Default::default() });
    let confirmed = fork(&next, &parent_id, with(request.clone(), json!({ "confirmOnly": true }))).await.unwrap();
    assert_eq!(confirmed.strategy, ThreadForkStrategy::Transcript);
    assert_eq!(fork(&next, &parent_id, request).await.unwrap().strategy, ThreadForkStrategy::Transcript);
    next.stop().await.unwrap();
    store.close();
}

/// "never hands back a deleted fork child for a repeated fork"
#[rt::test]
async fn never_hands_back_a_deleted_fork_child_for_a_repeated_fork() {
    let grok = plain(AgentAdapterId::Grok);
    let host = host_of(&[&grok]);
    let parent_id = parent(&host, "grok").await;
    let first = run_turn(&host, &grok, &parent_id, "q", "a").await;
    fork(&host, &parent_id, at_reply("child", "grok", &first)).await.unwrap();
    let own = json!({ "messageId": "c1", "role": "user", "text": "child's own words", "streaming": false, "turnId": null });
    sink(&host, "child", "thread.message-sent", own).await;
    host.settle().await.unwrap();
    host.orchestrator.delete_thread("child").await.unwrap();
    // Gone: the id is free, and a repeat starts a NEW thread: the old log is not resurrected.
    let again = forked(&host, &parent_id, at_reply("child", "grok", &first)).await;
    assert!(again.head.seq < 5, "{}", again.head.seq);
    assert_eq!(events_of_type(&host, "child", "thread.created").len(), 1);
    assert!(!messages(&host, "child").iter().any(|message| message.text.contains("child's own words")));
    host.stop().await.unwrap();
}

/// "a delete that arrives while the provider is still forking waits for the child and takes it down"
#[rt::test]
async fn a_delete_that_arrives_while_the_provider_is_still_forking_waits_for_the_child_and_takes_it_down() {
    let (forking, held) = (Deferred::new(), Deferred::new());
    let (entered, answer) = (forking.clone(), held.clone());
    let claude = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        fork_conversation: Some(Rc::new(move |input| {
            entered.resolve(());
            let answered = answer.promise();
            Box::pin(async move {
                answered.await;
                Ok(ForkConversationResult { resume_cursor: forked_session(&input) })
            })
        })),
        ..Default::default()
    });
    let host = host_of(&[&claude]);
    let parent_id = parent(&host, "claude").await;
    let first = run_turn(&host, &claude, &parent_id, "first", "one").await;
    let forked = fork(&host, &parent_id, at_reply("child", "claude", &first));
    forking.promise().await;
    let deleted = host.orchestrator.delete_thread("child");
    // The delete runs as far as it gets while the provider still holds its answer.
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    held.resolve(());
    forked.await.unwrap();
    deleted.await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(host.store.log("child").len(), 0, "no thread is left behind without a tab");
    host.stop().await.unwrap();
}

/// "refuses an unknown parent, another agent, a running reply and an existing child"
#[rt::test]
async fn refuses_an_unknown_parent_another_agent_a_running_reply_and_an_existing_child() {
    let claude = plain(AgentAdapterId::Claude);
    let host = host_of(&[&claude, &plain(AgentAdapterId::Grok)]);
    let parent_id = parent(&host, "claude").await;
    say(&host, &parent_id, "long job").await;
    let partial = json!({ "messageId": "partial", "role": "assistant", "text": "half", "streaming": false, "turnId": last_turn_id(&claude) });
    sink(&host, &parent_id, "thread.message-sent", partial).await;
    host.settle().await.unwrap();

    assert_eq!(refused(fork(&host, "nope", fork_request("c1", "claude", json!({}))).await), "THREAD_NOT_FOUND");
    for (request, code) in [
        (fork_request("c2", "grok", json!({})), "INVALID_COMMAND"),
        (fork_request("c3", "claude", json!({ "messageId": "partial" })), "COMMAND_REJECTED"),
        (fork_request(&parent_id, "claude", json!({})), "INVALID_COMMAND"),
        // A continuation in another agent must name that agent's model.
        (with(fork_request("c4", "grok", json!({})), json!({ "continuation": {} })), "INVALID_COMMAND"),
    ] {
        assert_eq!(refused(fork(&host, &parent_id, request.clone()).await), code, "{request}");
    }
    host.stop().await.unwrap();
}

// "Continue in another agent": a fork onto another adapter or account

fn two_exchanges() -> (Vec<Turn>, Vec<ThreadItem>) {
    let items = vec![
        message("u1", "user", None, "first question"),
        message("a1", "assistant", Some("t1"), "first answer"),
        message("r2", "reasoning", Some("t2"), "secret thoughts"),
        message("u2", "user", None, "second question"),
        message("a2", "assistant", Some("t2"), "second answer"),
    ];
    (vec![done("t1", "u1"), done("t2", "u2")], items)
}
/// The handoff's input: a login bug's, for Codex.
fn login_bug<'a>(items: &'a [ThreadItem], retained: &'a [StartedTurn<'a>], source_label: &'a str) -> ContinuationTranscriptInput<'a> {
    ContinuationTranscriptInput {
        items,
        retained,
        parent_thread_id: "parent-1",
        parent_title: "Login bug",
        source_label,
        target_label: "Codex",
        git_status: None,
        budget_bytes: None,
    }
}

/// "budgets whole messages, names the source and the reader, and carries the working tree"
#[rt::test]
async fn a_continuation_names_the_source_and_the_reader_and_carries_the_working_tree() {
    let (turns, items) = two_exchanges();
    let retained = started_turns(&turns);
    let input = ContinuationTranscriptInput { git_status: Some(" M src/login.ts"), ..login_bug(&items, &retained, "Claude Opus 4.1") };
    let built = build_continuation_transcript(input).unwrap();
    assert_eq!((built.summary.carried, built.summary.total), (4, 4));
    let transcript = &built.transcript;
    assert!(transcript.starts_with("<forked-conversation>\n"), "{transcript}");
    for words in [
        "ran on Claude Opus 4.1 (Orquester session parent-1)",
        "read_transcript",
        "[Assistant (Claude Opus 4.1)]\nsecond answer",
    ] {
        assert!(transcript.contains(words), "{words}: {transcript}");
    }
    assert!(!transcript.contains("secret thoughts"), "no reasoning");
    assert!(transcript.ends_with("`git status --short` of the project:\n\n M src/login.ts\n</forked-conversation>"), "{transcript}");
    // The same delimiters as the same-agent transcript: a replayed prompt strips back to the user's words.
    assert_eq!(strip_fork_handoff(&with_fork_handoff("go on", transcript).unwrap()), "go on");
}

/// "keeps the original request and the newest past the budget, and marks the rest"
#[rt::test]
async fn a_continuation_keeps_the_original_request_and_the_newest_past_the_budget() {
    let (turns, mut items) = two_exchanges();
    items[1] = message("a1", "assistant", Some("t1"), &"first answer ".repeat(40));
    let retained = started_turns(&turns);
    let input = ContinuationTranscriptInput { budget_bytes: Some(3 * (48 + 15) + 64), ..login_bug(&items, &retained, "Claude") };
    let built = build_continuation_transcript(input).unwrap();
    assert_eq!((built.summary.carried, built.summary.total, built.summary.first_request), (3, 4, true));
    let transcript = &built.transcript;
    assert!(transcript.contains("This carries 3 of 4 messages (≈1 KB): the original request and the newest history"), "{transcript}");
    assert!(transcript.contains("first question"), "the original request is kept");
    assert!(!transcript.contains("first answer"));
    assert!(transcript.contains("[… 1 message omitted (turn 1) …]"), "{transcript}");
}

/// "says which exchanges the window lost, and calls neither the rest the whole conversation nor its oldest prompt the original request"
#[rt::test]
async fn a_continuation_says_which_exchanges_the_window_lost() {
    let (turns, items) = two_exchanges();
    let continued = |turns: &[Turn], items: &[ThreadItem], budget_bytes: Option<i64>| {
        let retained = started_turns(turns);
        let built = build_continuation_transcript(ContinuationTranscriptInput { budget_bytes, ..login_bug(items, &retained, "Claude") }).unwrap();
        let detail = continuation_detail(ThreadForkStrategy::Transcript, Some(&built.summary), "Codex");
        (built.transcript, built.summary, detail)
    };
    let evicted = [vec![done("t-1", "u-1"), done("t0", "u0")], turns].concat();

    let (all, summary, all_detail) = continued(&evicted, &items, None);
    assert_eq!((summary.carried, summary.total, summary.lost_turns), (4, 4, Some(2)));
    // Paged back from the newest exchange that is missing.
    assert!(all.contains("\"beforeTurn\":3,"), "{all}");
    // Less than fits: the oldest prompt still held is an anchor, not the original request.
    let mut long = items.clone();
    long[1] = message("a1", "assistant", Some("t1"), &"first answer ".repeat(40));
    let (some, summary, some_detail) = continued(&evicted, &long, Some(3 * (48 + 15) + 64));
    assert_eq!((summary.carried, summary.total), (3, 4));
    for text in [all, all_detail, some, some_detail] {
        assert!(text.contains("2 earlier exchanges are no longer available in full"), "{text}");
        assert!(!text.contains("whole conversation") && !text.contains("original request"), "{text}");
    }

    // A turn whose prompt is gone but whose reply is still held.
    let (_, _, half) = continued(&[done("t1", "gone"), done("t2", "u2")], &items, None);
    assert!(half.contains("1 earlier exchange is no longer available in full"), "{half}");
}

/// "is null when the kept turns hold no message"
#[rt::test]
async fn there_is_no_continuation_when_the_kept_turns_hold_no_message() {
    let (turns, _) = two_exchanges();
    assert!(build_continuation_transcript(login_bug(&[], &started_turns(&turns), "Claude")).is_none());
}

/// "reads the request's continuation tolerantly"
#[rt::test]
async fn reads_the_requests_continuation_tolerantly() {
    let read = |raw: Value| parse_fork_continuation(&raw).map(|continuation| to_value(&continuation));
    assert_eq!(read(Value::Null), None);
    assert_eq!(read(json!("yes")), None);
    assert_eq!(read(json!({})), Some(json!({})));
    assert_eq!(read(json!({ "gitStatus": 3 })), Some(json!({})));
    assert_eq!(read(json!({ "gitStatus": "?? a" })), Some(json!({ "gitStatus": "?? a" })));
}

/// "a cut text never ends in half an emoji"
#[test]
fn a_cut_text_never_ends_in_half_an_emoji() {
    let text = "x".repeat(64 * 1024 - 1);
    let read = parse_fork_continuation(&json!({ "gitStatus": format!("{text}😀") })).unwrap();
    assert_eq!(read.git_status, Some(text));
}

fn codex_selection() -> Value {
    json!({ "model": "gpt-5-codex", "options": [{ "id": "effort", "value": "high" }] })
}

/// "hands a claude conversation to codex as a budgeted transcript, never natively"
#[rt::test]
async fn hands_a_claude_conversation_to_codex_as_a_budgeted_transcript_never_natively() {
    let (claude, forks) = forking(AgentAdapterId::Claude, forked_session, None);
    let codex = plain(AgentAdapterId::Codex);
    let host = host_of(&[&claude, &codex]);
    let parent_id = parent_with_profile(&host).await;
    run_turn(&host, &claude, &parent_id, "remember SWORDFISH", "noted").await;
    let second = run_turn(&host, &claude, &parent_id, "and then?", "done").await;
    run_turn(&host, &claude, &parent_id, "past the fork point", "not carried").await;
    let parent_log = host.store.log(&parent_id).len();
    let request = |continuation: Value| {
        let fields = json!({ "accountId": "", "home": "system", "modelSelection": codex_selection(), "continuation": continuation });
        with(at_reply("child", "codex", &second), fields)
    };

    let result = forked(&host, &parent_id, request(json!({ "gitStatus": " M src/app.ts" }))).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Transcript);
    assert!(forks.borrow().is_empty(), "another agent is never forked natively");
    assert_eq!(result.head.adapter, AgentAdapterId::Codex);
    assert_eq!(result.head.home, AccountHomeKind::System, "the child's own home, not the parent's");
    assert_eq!(to_value(&result.head.model_selection), codex_selection());
    assert_eq!(result.head.profile_id, None, "the parent's profile does not cross agents unasked");
    let lineage = to_value(&result.lineage);
    assert_eq!(lineage["relation"], "fork");
    assert_eq!(lineage["sourceAgent"], "claude");
    assert_eq!(lineage["sourceModel"], "test-model");
    assert_eq!(result.lineage.forked_from, fork_point(&second.reply_id, &second.turn_id));
    let handoff = result.handoff.unwrap();
    assert_eq!((handoff.carried, handoff.total), (4, 4));

    let row = forked_row(&host, "child");
    assert_eq!(row.summary, "Continued from \"Test thread\" (Claude · test-model)");
    assert!(row.payload["detail"].as_str().unwrap().contains("handed to Codex with your first message"), "{}", row.payload);
    let continuation = &row.payload["continuation"];
    assert_eq!(continuation["sourceAgent"], "claude");
    assert_eq!(continuation["targetAgent"], "codex");
    assert_eq!(continuation["sourceTitle"], "Test thread");

    say(&host, "child", "carry on").await;
    let sent = last_input(&codex);
    assert!(sent.starts_with("<forked-conversation>\n"), "{sent}");
    for words in ["remember SWORDFISH", "read_transcript` with {\"sessionId\":\"parent\"", "M src/app.ts"] {
        assert!(sent.contains(words), "{words}: {sent}");
    }
    assert!(!sent.contains("past the fork point"), "only history up to the fork point");
    assert!(sent.ends_with("\n\ncarry on"), "{sent}");
    assert_eq!(user_texts(&host, "child").await, ["carry on"], "the timeline keeps what the user typed");

    // The parent is only read.
    assert_eq!(host.store.log(&parent_id).len(), parent_log);
    assert_eq!(launch_profile(&host, &parent_id), Some(profile("p1", "3")));

    // A repeat answers the child it made.
    let again = fork(&host, &parent_id, request(json!({}))).await.unwrap();
    assert_eq!(again.head.id, "child");
    assert_eq!(again.strategy, ThreadForkStrategy::Transcript);
    host.stop().await.unwrap();
}

/// "sizes the handoff from the target model's context window, keeping the original request"
#[rt::test]
async fn sizes_the_handoff_from_the_target_models_context_window() {
    let (claude, opencode, codex) = (plain(AgentAdapterId::Claude), plain(AgentAdapterId::Opencode), plain(AgentAdapterId::Codex));
    let host = host_of(&[&claude, &opencode, &codex]);
    let opencodes = json!({
        "id": "opencode", "refIds": ["opencode"], "installed": true, "version": null, "status": "ready", "auth": { "status": "authenticated" },
        "checkedAt": host.clock.now_iso(), "models": [{ "slug": "local/small", "name": "Small", "capabilities": null, "contextWindow": 40_000 }],
        "slashCommands": [], "skills": [], "capabilities": to_value(&*opencode.capabilities()),
    });
    host.snapshots.set(serde_json::from_value(opencodes).unwrap());
    let parent_id = parent(&host, "claude").await;
    run_turn(&host, &claude, &parent_id, "THE ORIGINAL REQUEST", "on it").await;
    for i in 0..30 {
        run_turn(&host, &claude, &parent_id, &format!("step {i}"), &format!("{i} {}", "r".repeat(1_000))).await;
    }
    let continued = |thread_id: &str, ref_id: &str, model: &str| {
        with(fork_request(thread_id, ref_id, json!({})), json!({ "modelSelection": { "model": model }, "continuation": {} }))
    };

    let small = fork(&host, &parent_id, continued("small", "opencode", "local/small")).await.unwrap().handoff.unwrap();
    // 40k tokens − a 16k reserve − the handoff's own words and git section, at a byte a token.
    let budget = 40_000 - 16_000 - HANDOFF_PREAMBLE_BYTES - HANDOFF_GIT_STATUS_BYTES;
    assert!(small.carried < small.total);
    assert!(small.bytes <= budget, "{} of {budget}", small.bytes);
    assert!(small.first_request);
    say(&host, "small", "carry on").await;
    let sent = last_input(&opencode);
    assert_match(rt::re!(r"\[User\]\nTHE ORIGINAL REQUEST\n\n\[… \d+ messages omitted \(turns 1–\d+\) …\]"), &sent);
    assert_match(rt::re!(r"\[User\]\nstep 29\n\n\[Assistant \(Claude · test-model\)\]\n29 r+\n"), &sent);

    // A model whose window nobody states gets the fallback's budget: this conversation whole.
    let wide = fork(&host, &parent_id, continued("wide", "codex", "gpt-5-codex")).await.unwrap().handoff.unwrap();
    assert_eq!((wide.carried, wide.total), (62, 62));
    host.stop().await.unwrap();
}

/// "the same agent under another account is a continuation too: no native fork into the wrong home"
#[rt::test]
async fn the_same_agent_under_another_account_is_a_continuation_too() {
    let (claude, forks) = forking(AgentAdapterId::Claude, forked_session, None);
    let host = host_of(&[&claude]);
    let parent_id = parent(&host, "claude").await;
    let said = run_turn(&host, &claude, &parent_id, "hello", "hi").await;
    let result = forked(&host, &parent_id, with(at_reply("child", "claude", &said), json!({ "accountId": "acc2", "continuation": {} }))).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Transcript);
    assert!(forks.borrow().is_empty());
    assert_eq!(result.head.account_id, "acc2");
    assert_eq!(to_value(&result.lineage)["sourceAgent"], "claude");
    assert_eq!(result.head.model_selection.model, "test-model", "the same agent keeps its model unless one is named");
    host.stop().await.unwrap();
}

/// "a continuation before the first message starts the other agent fresh"
#[rt::test]
async fn a_continuation_before_the_first_message_starts_the_other_agent_fresh() {
    let host = host_of(&[&plain(AgentAdapterId::Claude), &plain(AgentAdapterId::Codex)]);
    let parent_id = parent(&host, "claude").await;
    let fields = json!({ "modelSelection": codex_selection(), "continuation": {} });
    let result = forked(&host, &parent_id, with(fork_request("child", "codex", json!({})), fields)).await;
    assert_eq!(result.strategy, ThreadForkStrategy::Empty);
    assert_eq!(result.handoff, None);
    let row = forked_row(&host, "child");
    assert!(row.payload["detail"].as_str().unwrap().contains("Codex starts fresh"), "{}", row.payload);
    host.stop().await.unwrap();
}

// A fork's child and the parent's published pages

fn real_store(root: &TempDir) -> Rc<dyn HostThreadStore> {
    create_thread_store(ThreadStoreOptions { root_dir: root.join("threads"), ..Default::default() })
}
/// A host on the real store, with a thread "parent".
struct OnDisk {
    root: TempDir,
    store: Rc<dyn HostThreadStore>,
    host: TestHost<dyn HostThreadStore>,
    adapter: Rc<ScriptedAdapter>,
}
impl OnDisk {
    async fn new(adapter: Rc<ScriptedAdapter>) -> Self {
        let root = rt::testing::temp_dir("orq-fork-pages-");
        let store = real_store(&root);
        let host = create_test_host_on(store.clone(), TestHostOptions { adapters: adapters(&[&adapter]), ..Default::default() });
        parent(&host, adapter.id().as_str()).await;
        Self { root, store, host, adapter }
    }
    async fn run_turn(&self, input: &str, reply: &str) -> Ran {
        run_turn(&self.host, &self.adapter, "parent", input, reply).await
    }
    /// A file of the parent's, put into its attachments. Answers its id.
    async fn put(&self, name: &str, mime_type: &str, text: &str) -> String {
        let source_path = self.root.write(name, text);
        let input = AttachmentPutInput { thread_id: "parent".into(), name: name.into(), mime_type: Some(mime_type.into()), source_path };
        to_value(&self.store.put_attachment(input).await.unwrap())["id"].as_str().unwrap().to_owned()
    }
    async fn put_image(&self, name: &str) -> String {
        self.put(name, "image/png", name).await
    }
    /// A tool row as ingestion writes one.
    async fn push_row(&self, thread_id: &str, turn_id: &str, id: &str, item_type: &str, data: Value) {
        let payload = json!({ "itemType": item_type, "toolUseId": id, "status": "completed", "data": data });
        let row = json!({
            "id": id, "tone": "tool", "activityKind": "tool.completed", "summary": "orquester: html_render", "payload": payload, "turnId": turn_id,
        });
        push_activity(&self.host, thread_id, row).await;
        self.host.settle().await.unwrap();
    }
    async fn push_call(&self, thread_id: &str, turn_id: &str, id: &str, data: Value) {
        self.push_row(thread_id, turn_id, id, "mcp_tool_call", data).await;
    }
    /// The fork "child" at that reply.
    async fn fork(&self, at: &Ran) -> ThreadForkStrategy {
        forked(&self.host, "parent", at_reply("child", self.adapter.id().as_str(), at)).await.strategy
    }
    async fn resolve(&self, thread_id: &str, attachment_id: &str) -> Result<String> {
        self.store.resolve_attachment(thread_id, attachment_id).await
    }
    /// What the child reads under that id: its own copy.
    async fn in_the_child(&self, attachment_id: &str) -> String {
        let path = self.resolve("child", attachment_id).await.unwrap();
        assert!(path.contains("child/attachments") && !path.contains("parent/attachments"), "{path}");
        rt::fs::read_file_to_string(&path).await.unwrap()
    }
    async fn assert_not_in_the_child(&self, attachment_id: &str) {
        let error = self.resolve("child", attachment_id).await.unwrap_err();
        assert!(error.message().contains("not found"), "{error:?}");
    }
    /// The parent gone, and the child swept a year from now.
    async fn delete_the_parent_and_sweep(&self) {
        self.store.delete_thread("parent").await.unwrap();
        let now = rt::date::Date::from_ms(rt::date::now() + 365 * 24 * 3_600_000);
        self.store.prune_attachments(PruneAttachmentsInput { thread_id: Some("child".into()), now: Some(now) }).await.unwrap();
    }
    async fn stop(self) {
        self.host.stop().await.unwrap();
        self.store.close();
    }
}

fn marked(data: Value, tool: &str) -> Value {
    session_tool_marked_data(&data, &IndexSet::from([tool.to_owned()])).into_owned()
}
/// An `html_render` row as each native-forking provider records it, marked as ingestion marks it.
fn page_row_data(provider: AgentAdapterId, page: &Value) -> Value {
    let answer = json!({ "htmlRender": page, "message": "Shown." });
    let text = answer.to_string();
    let data = match provider {
        AgentAdapterId::Claude => json!({
            "toolName": "mcp__orquester__html_render",
            "input": { "html": "<p>x</p>", "title": page["title"], "height": page["height"] },
            "result": { "type": "tool_result", "content": [{ "type": "text", "text": text }] },
        }),
        AgentAdapterId::Codex => json!({
            "server": "orquester", "tool": "html_render", "arguments": { "html": "<p>x</p>" },
            "result": { "content": [{ "type": "text", "text": text }], "structuredContent": answer },
        }),
        _ => json!({
            "tool": "orquester-0123456789abcdef_html_render",
            "state": { "status": "completed", "input": { "html": "<p>x</p>" }, "output": text },
        }),
    };
    marked(data, "html_render")
}
/// A `show_image` row of Claude's.
fn image_row_data(input: Value, attachment_id: &str) -> Value {
    let text = json!({ "imageRef": { "images": [{ "attachmentId": attachment_id }] }, "shown": 1 }).to_string();
    let result = json!({ "type": "tool_result", "content": [{ "type": "text", "text": text }] });
    marked(json!({ "toolName": "mcp__orquester__show_image", "input": { "images": [input] }, "result": result }), "show_image")
}
/// An adapter whose own fork works; with `history`, the child's resume replays those items.
fn natively_forking(id: AgentAdapterId, history: Option<Vec<Value>>) -> Rc<ScriptedAdapter> {
    forking(id, |input| json!({ "threadId": input.thread_id, "resume": "forked" }), history).0
}

/// "${provider} (native): the retained turns' pages load in the child, survive the parent and the child's sweep"
async fn retained_pages_load_in_the_child(provider: AgentAdapterId) {
    let world = OnDisk::new(natively_forking(provider, None)).await;
    let first = world.run_turn("chart it", "here").await;
    let second = world.run_turn("another", "there").await;
    let publish = async |title: &str| {
        let id = world.put(&format!("{title}.html"), "text/html", &format!("<p>{title}</p>")).await;
        assert!(is_html_render_attachment_id(&id), "{id}");
        json!({ "attachmentId": id, "title": title, "height": 300 })
    };
    let (kept, dropped) = (publish("Kept").await, publish("Dropped").await);
    world.push_call("parent", &first.turn_id, "row-kept", page_row_data(provider, &kept)).await;
    world.push_call("parent", &second.turn_id, "row-dropped", page_row_data(provider, &dropped)).await;
    assert_eq!(world.fork(&first).await, ThreadForkStrategy::Native);

    // The child's replay names the parent's page, as the provider's row did.
    world.push_call("child", "child-turn-1", "child-row", page_row_data(provider, &kept)).await;
    let read = snapshot(&world.host, "child").await;
    let row = read.items.iter().filter_map(ThreadItem::as_activity).find(|item| item.id == "child-row").unwrap();
    let reference = html_render_reference_of_activity_payload(&row.payload).map(|reference| to_value(&reference));
    assert_eq!(reference.as_ref(), Some(&kept), "the child's row is a visual row, from the slim row it is sent as");

    // It loads in the child (the child's own copy), and only the kept turn's.
    let kept = kept["attachmentId"].as_str().unwrap();
    assert_eq!(world.in_the_child(kept).await, "<p>Kept</p>");
    world.assert_not_in_the_child(dropped["attachmentId"].as_str().unwrap()).await;
    // A thread that holds no copy still cannot read another thread's page.
    world.resolve("stranger", kept).await.unwrap_err();

    // Deleting the parent breaks nothing; the child's sweep keeps what its rows name.
    world.delete_the_parent_and_sweep().await;
    assert_eq!(world.in_the_child(kept).await, "<p>Kept</p>");
    world.stop().await;
}
/// "claude (native): …"
#[rt::test]
async fn claude_retained_pages_load_in_the_child_and_survive_the_parent_and_the_sweep() {
    retained_pages_load_in_the_child(AgentAdapterId::Claude).await;
}
/// "codex (native): …"
#[rt::test]
async fn codex_retained_pages_load_in_the_child_and_survive_the_parent_and_the_sweep() {
    retained_pages_load_in_the_child(AgentAdapterId::Codex).await;
}
/// "opencode (native): …"
#[rt::test]
async fn opencode_retained_pages_load_in_the_child_and_survive_the_parent_and_the_sweep() {
    retained_pages_load_in_the_child(AgentAdapterId::Opencode).await;
}

/// "claude (native): a retained turn's image row loads its image in the child; another turn's and a pasted image stay behind"
#[rt::test]
async fn a_retained_turns_image_row_loads_its_image_in_the_child() {
    let world = OnDisk::new(natively_forking(AgentAdapterId::Claude, None)).await;
    let first = world.run_turn("show it", "here").await;
    let second = world.run_turn("another", "there").await;
    let (kept, dropped, pasted) = (world.put_image("kept.png").await, world.put_image("dropped.png").await, world.put_image("pasted.png").await);
    let shot = json!({ "path": "/tmp/shot.png" });
    world.push_call("parent", &first.turn_id, "row-kept", image_row_data(shot.clone(), &kept)).await;
    world.push_call("parent", &second.turn_id, "row-dropped", image_row_data(shot, &dropped)).await;
    assert_eq!(world.fork(&first).await, ThreadForkStrategy::Native);

    assert_eq!(world.in_the_child(&kept).await, "kept.png");
    world.assert_not_in_the_child(&dropped).await;
    world.assert_not_in_the_child(&pasted).await;
    world.resolve("stranger", &kept).await.unwrap_err();
    world.stop().await;
}

/// "claude (native): an image row the parent's window dropped still loads in the child; a pasted image still stays behind"
#[rt::test]
async fn an_image_row_the_parents_window_dropped_still_loads_in_the_child() {
    let world = OnDisk::new(natively_forking(AgentAdapterId::Claude, None)).await;
    let first = world.run_turn("show it", "here").await;
    let (old, pasted) = (world.put_image("old.png").await, world.put_image("pasted.png").await);
    let data = image_row_data(json!({ "ref": format!("attachment:{pasted}") }), &old);
    world.push_call("parent", &first.turn_id, "row-old", data).await;
    // A long first turn: its image row leaves the fold's activity window.
    push_out_of_the_window(&world.host, "parent", Some(&first.turn_id)).await;
    world.run_turn("another", "there").await;
    let read = snapshot(&world.host, "parent").await;
    assert!(!read.items.iter().any(|item| item.id() == "row-old"), "the image row is out of the window");

    assert_eq!(world.fork(&first).await, ThreadForkStrategy::Native);
    assert_eq!(world.in_the_child(&old).await, "old.png");
    world.assert_not_in_the_child(&pasted).await;
    world.stop().await;
}

/// The replayed `item.completed` of that item.
fn replayed_item(world: &OnDisk, item_id: &str) -> Value {
    let events = replayed_into_the_child(&world.host);
    events.into_iter().find(|event| event["type"] == "item.completed" && event["itemId"] == item_id).expect("replayed")
}

/// "codex (native): a replayed image_generation item gets its parent row's image, which loads in the child"
///
/// The provider's history names the item, never the stored image (the adapter's projection says it was not imported).
#[rt::test]
async fn a_replayed_image_generation_item_gets_its_parent_rows_image() {
    let detail = "The image was not imported with the chat's Codex history";
    let payload = json!({ "itemType": "image_generation", "status": "completed", "detail": detail });
    let history = vec![json!({ "eventId": "h-image", "itemId": "ig-1", "payload": payload })];
    let world = OnDisk::new(natively_forking(AgentAdapterId::Codex, Some(history))).await;
    let first = world.run_turn("draw a dog", "here").await;
    let stored = world.put("dog.png", "image/png", "dog").await;
    let image_ref = json!({ "images": [{ "attachmentId": stored, "mimeType": "image/png", "caption": "a dog" }] });
    world.push_row("parent", &first.turn_id, "ig-1", "image_generation", json!({ "imageRef": image_ref })).await;
    assert_eq!(world.fork(&first).await, ThreadForkStrategy::Native);

    let replayed = replayed_item(&world, "ig-1");
    let reference = image_tool_reference_of_activity_payload(&replayed["payload"]).map(|reference| to_value(&reference));
    assert_eq!(reference, Some(image_ref));
    assert_eq!(replayed["payload"].get("detail"), None, "no 'not imported' note on a row showing its image");
    assert_eq!(world.in_the_child(&stored).await, "dog");
    world.stop().await;
}

/// "codex (native): a replayed MCP App call gets its parent row's app, naming the child's own snapshot, which its sweep keeps"
///
/// The provider's history names the call, never its app (Codex `thread/read`'s `mcpToolCall`).
#[rt::test]
async fn a_replayed_mcp_app_call_gets_its_parent_rows_app() {
    let call = json!({ "server": "apps", "tool": "show_widget", "arguments": {}, "result": { "content": [{ "type": "text", "text": "ok" }] } });
    let payload = json!({ "itemType": "mcp_tool_call", "status": "completed", "data": call });
    let titled = with(payload.clone(), json!({ "title": "apps: show_widget" }));
    let history = vec![
        json!({ "eventId": "h-app", "itemId": "call-app", "payload": titled }),
        json!({ "eventId": "h-other", "itemId": "call-other", "payload": payload }),
    ];
    let world = OnDisk::new(natively_forking(AgentAdapterId::Codex, Some(history))).await;
    let first = world.run_turn("show it", "here").await;
    let page = world.put("show_widget.html", "text/html", "<h1>widget</h1>").await;
    let app = json!({ "attachmentId": page, "server": "apps", "tool": "show_widget", "resourceUri": "ui://apps/widget.html" });
    world.push_call("parent", &first.turn_id, "call-app", with(call, json!({ "mcpApp": app }))).await;
    assert_eq!(world.fork(&first).await, ThreadForkStrategy::Native);

    let app_of = |payload: &Value| mcp_app_reference_of_activity_payload(payload).map(|reference| to_value(&reference));
    let app_call = replayed_item(&world, "call-app");
    assert_eq!(app_of(&app_call["payload"]), Some(app), "the replayed call renders its app");
    assert_eq!(app_of(&replayed_item(&world, "call-other")["payload"]), None, "a call the parent showed no app for gets none");
    // The row ingestion writes from it (the fake ingestion writes none).
    world.push_call("child", "child-turn-1", "call-app", app_call["payload"]["data"].clone()).await;

    assert_eq!(world.in_the_child(&page).await, "<h1>widget</h1>");
    world.delete_the_parent_and_sweep().await;
    assert_eq!(world.in_the_child(&page).await, "<h1>widget</h1>");
    world.stop().await;
}

/// "grok (transcript): no row of the parent is replayed, so no page is copied"
#[rt::test]
async fn a_transcript_fork_copies_no_page() {
    let world = OnDisk::new(plain(AgentAdapterId::Grok)).await;
    let said = world.run_turn("chart it", "here").await;
    let page = world.put("p.html", "text/html", "<p>p</p>").await;
    assert_eq!(world.fork(&said).await, ThreadForkStrategy::Transcript);
    world.assert_not_in_the_child(&page).await;
    world.stop().await;
}
