//! Port of apps/daemon/src/agent-chat/tool-approvals.test.ts
use super::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::TOOL_APPROVAL_SUMMARY_MAX_BYTES;
use rt::abort::AbortController;
use rt::json::stringify;
use rt::testing::temp_dir;

/// A clock the test advances by hand: no sleeps.
struct FakeClock {
    t: Cell<i64>,
    timers: RefCell<IndexMap<i64, (i64, Box<dyn FnOnce()>)>>,
    next: Cell<i64>,
}
impl FakeClock {
    fn new() -> Rc<Self> {
        Rc::new(Self { t: Cell::new(rt::date::parse_ms("2026-10-15T10:00:00.000Z").unwrap()), timers: RefCell::default(), next: Cell::new(1) })
    }
    fn advance(&self, ms: i64) {
        self.t.set(self.t.get() + ms);
        let due: Vec<i64> = self.timers.borrow().iter().filter(|(_, (at, _))| *at <= self.t.get()).map(|(id, _)| *id).collect();
        for id in due {
            let timer = self.timers.borrow_mut().shift_remove(&id);
            if let Some((_, f)) = timer {
                f();
            }
        }
    }
    fn armed(&self) -> usize {
        self.timers.borrow().len()
    }
}
impl ToolApprovalClock for FakeClock {
    fn now(&self) -> i64 {
        self.t.get()
    }
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> ToolApprovalTimer {
        let id = self.next.replace(self.next.get() + 1);
        self.timers.borrow_mut().insert(id, (self.t.get() + ms, f));
        Rc::new(id)
    }
    fn clear_timer(&self, handle: &ToolApprovalTimer) {
        let timer = self.timers.borrow_mut().shift_remove(handle.downcast_ref::<i64>().unwrap());
        drop(timer);
    }
}

fn code(title: &str, text: impl Into<String>) -> Vec<ApprovalPreviewSection> {
    vec![json::from_value(json!({ "kind": "code", "title": title, "text": text.into() })).unwrap()]
}
fn card() -> ToolApprovalOpenInput {
    ToolApprovalOpenInput {
        thread_id: "t1".into(),
        tool: "edit_agent_profile".into(),
        kind: ApprovalKind::Admin,
        family: ApprovalFamily::AgentProfile,
        title: "Claude wants to add the skill `release-notes` to Claude Code".into(),
        scope: ToolApprovalScope { label: "Global — every Claude Code chat".into(), projects: None },
        reason: Some("The user asked for release notes.".into()),
        sections: code("SKILL.md", "---\nname: release-notes\n---\nWrite notes."),
        secret_fields: vec![],
        grant_options: vec![],
        remember_option: None,
    }
}
fn secret_field(key: &str, label: &str) -> Vec<ToolApprovalSecretField> {
    vec![ToolApprovalSecretField { key: key.into(), label: label.into() }]
}

struct Harness {
    registry: Rc<ToolApprovalRegistry>,
    clock: Rc<FakeClock>,
    events: Rc<RefCell<Vec<AgentChatToolApprovalEventPayload>>>,
    logs: Rc<RefCell<Vec<String>>>,
    changes: Rc<RefCell<Vec<String>>>,
}
fn harness() -> Harness {
    harness_with(None)
}
fn harness_with(journal_file: Option<&str>) -> Harness {
    let clock = FakeClock::new();
    let events: Rc<RefCell<Vec<_>>> = Rc::default();
    let logs: Rc<RefCell<Vec<String>>> = Rc::default();
    let changes: Rc<RefCell<Vec<String>>> = Rc::default();
    let mut opts = {
        let events = events.clone();
        ToolApprovalRegistryOptions::new(move |payload| events.borrow_mut().push(payload))
    };
    opts.on_change = Some({
        let changes = changes.clone();
        Rc::new(move |thread_id| changes.borrow_mut().push(thread_id.into()))
    });
    opts.log = Some({
        let logs = logs.clone();
        Rc::new(move |line| logs.borrow_mut().push(line.into()))
    });
    opts.clock = Some(clock.clone());
    let n = Cell::new(0);
    opts.new_id = Some(Rc::new(move || {
        n.set(n.get() + 1);
        format!("a{}", n.get())
    }));
    opts.journal_file = journal_file.map(str::to_owned);
    Harness { registry: ToolApprovalRegistry::new(opts), clock, events, logs, changes }
}
impl Harness {
    fn open(&self, input: ToolApprovalOpenInput) -> Promise<rt::Result<ApprovalOutcome>> {
        self.registry.open(input, AbortSignal::never(), ToolApprovalHooks::default())
    }
    async fn answer(&self, thread: &str, id: &str, body: Value) -> ToolApprovalAnswerResult {
        self.registry.answer(thread, id, &body).await
    }
    fn pending(&self, thread: &str) -> usize {
        self.registry.list(thread).len()
    }
    fn opened(&self) -> usize {
        self.events.borrow().iter().filter(|event| event.opened.is_some()).count()
    }
    fn last_event(&self) -> AgentChatToolApprovalEventPayload {
        self.events.borrow().last().cloned().unwrap()
    }
    fn last_log(&self) -> String {
        self.logs.borrow().last().cloned().unwrap()
    }
}
fn closed(thread_id: &str, approval_id: &str, outcome: ToolApprovalOutcome) -> AgentChatToolApprovalEventPayload {
    let closed = Some(ToolApprovalClosed { approval_id: approval_id.into(), outcome });
    AgentChatToolApprovalEventPayload { thread_id: thread_id.into(), opened: None, closed }
}
fn answered(outcome: ToolApprovalAnswerOutcome) -> ToolApprovalAnswerResult {
    Ok(ToolApprovalAnswerResponse { ok: true, outcome, grant_id: None })
}
/// `[status, code]` of a refused answer.
fn refused(result: ToolApprovalAnswerResult) -> (i64, &'static str) {
    let failure = result.expect_err("the answer is refused");
    (failure.status, failure.code.as_str())
}
fn error_code(result: rt::Result<ApprovalOutcome>) -> String {
    result.expect_err("no card").code().unwrap().to_owned()
}

#[rt::test]
async fn approve_the_waiting_call_gets_the_outcome_opened_closed_events_attention_changes_and_one_log_line() {
    let h = harness();
    let waiting = h.open(card());
    assert_eq!(h.events.borrow().len(), 1);
    let opened = h.events.borrow()[0].opened.clone().unwrap();
    assert_eq!(opened.approval_id, "a1");
    assert_eq!(opened.expires_at, rt::date::iso(h.clock.now() + ADMIN_APPROVAL_TIMEOUT_MS));
    assert_eq!(h.registry.list("t1").iter().map(|c| c.approval_id.as_str()).collect::<Vec<_>>(), ["a1"]);
    assert_eq!(
        h.registry.pending_titles("t1"),
        [PendingToolApprovalTitle { approval_id: "a1".into(), title: "Claude wants to add the skill `release-notes` to Claude Code".into() }]
    );
    assert_eq!(*h.changes.borrow(), ["t1"]);

    assert_eq!(h.answer("t1", "a1", json!({ "decision": "approve" })).await, answered(ToolApprovalAnswerOutcome::Approved));
    assert_eq!(waiting.await.unwrap(), ApprovalOutcome::approved("a1"));
    assert_eq!(h.events.borrow()[1], closed("t1", "a1", ToolApprovalOutcome::Approved));
    assert_eq!(*h.changes.borrow(), ["t1", "t1"]);
    assert_eq!(h.pending("t1"), 0);
    assert_eq!(h.logs.borrow().len(), 1);
    assert!(h.last_log().contains("thread=t1 approval=a1 tool=edit_agent_profile kind=admin family=agent-profile outcome=approved"));
    assert!(!h.last_log().contains("release-notes"), "no argument or title in the log");
    assert_eq!(h.clock.armed(), 0, "the deadline timer is cleared");
}

#[rt::test]
async fn deny_the_users_reason_reaches_the_call_sanitised_a_grant_on_a_deny_is_refused() {
    let h = harness();
    let waiting = h.open(card());
    assert!(h.answer("t1", "a1", json!({ "decision": "deny", "grant": "chat" })).await.is_err());
    let denied = h.answer("t1", "a1", json!({ "decision": "deny", "reason": "Not now\u{202e} please" })).await;
    assert_eq!(denied, answered(ToolApprovalAnswerOutcome::Denied));
    assert_eq!(waiting.await.unwrap(), ApprovalOutcome::Denied { approval_id: "a1".into(), reason: Some("Not now please".into()) });
}

#[rt::test]
async fn timeout_the_deadline_injected_clock_ends_the_wait_as_timed_out_a_late_answer_is_409() {
    let h = harness();
    let waiting = h.open(card());
    h.clock.advance(ADMIN_APPROVAL_TIMEOUT_MS - 1);
    assert_eq!(h.pending("t1"), 1);
    h.clock.advance(1);
    assert_eq!(waiting.await.unwrap(), ApprovalOutcome::TimedOut { approval_id: "a1".into() });
    let late = h.answer("t1", "a1", json!({ "decision": "approve" })).await;
    assert_eq!(refused(late), (409, "APPROVAL_NOT_PENDING"));
    assert!(h.last_log().contains("outcome=timed_out"));
}

#[rt::test]
async fn cancel_the_calls_signal_abort_stop_session_end_ends_the_wait_as_cancelled() {
    let h = harness();
    let controller = AbortController::new();
    let waiting = h.registry.open(card(), controller.signal(), ToolApprovalHooks::default());
    controller.abort();
    assert_eq!(waiting.await.unwrap(), cancelled("a1", ApprovalCancelReason::Aborted));
    assert_eq!(h.last_event(), closed("t1", "a1", ToolApprovalOutcome::Cancelled));
    assert_eq!(h.clock.armed(), 0);
    // An already-aborted signal opens no card.
    let pre = AbortController::new();
    pre.abort();
    let outcome = h.registry.open(card(), pre.signal(), ToolApprovalHooks::default()).await.unwrap();
    assert_eq!(outcome, cancelled("a2", ApprovalCancelReason::Aborted));
    assert_eq!(h.opened(), 1);
}

#[rt::test]
async fn a_closed_chat_cancels_its_cards_shutdown_cancels_every_card() {
    let h = harness();
    let a = h.open(card());
    let b = h.open(ToolApprovalOpenInput { thread_id: "t2".into(), ..card() });
    h.registry.cancel_thread("t1");
    assert_eq!(a.await.unwrap(), cancelled("a1", ApprovalCancelReason::Closed));
    assert_eq!(h.pending("t2"), 1);
    h.registry.shutdown().await;
    assert_eq!(b.await.unwrap(), cancelled("a2", ApprovalCancelReason::Restarting));
    // After shutdown no card opens: a late request is cancelled as restarting, never shown.
    let opened = h.opened();
    assert_eq!(h.open(card()).await.unwrap(), cancelled("a3", ApprovalCancelReason::Restarting));
    assert_eq!(h.opened(), opened);
    assert_eq!(h.pending("t1"), 0);
}

#[rt::test]
async fn two_clients_the_first_answer_wins_the_second_is_409_unknown_cards_are_404_another_threads_card_is_404() {
    let h = harness();
    let waiting = h.open(card());
    let first = h.registry.answer("t1", "a1", &json!({ "decision": "approve" }));
    let second = h.registry.answer("t1", "a1", &json!({ "decision": "deny" }));
    assert!(first.await.is_ok());
    assert_eq!(refused(second.await), (409, "APPROVAL_NOT_PENDING"));
    assert_eq!(waiting.await.unwrap().outcome(), ToolApprovalOutcome::Approved);
    let unknown = h.answer("t1", "nope", json!({ "decision": "approve" })).await;
    assert_eq!(refused(unknown), (404, "APPROVAL_NOT_FOUND"));
    h.open(card()).detach();
    let other = h.answer("t2", "a2", json!({ "decision": "approve" })).await;
    assert_eq!(refused(other).0, 404);
}

#[rt::test]
async fn a_grant_outside_grant_options_is_400_and_the_card_stays_pending_an_offered_grant_is_accepted() {
    let h = harness();
    let committed = Rc::new(Cell::new(None));
    let hooks = ToolApprovalHooks {
        commit_approval: Some({
            let committed = committed.clone();
            Rc::new(move |answer| {
                committed.set(answer.grant);
                Ok(ToolApprovalCommit { grant_id: Some("g1".into()), grant_scope: None })
            })
        }),
        ..Default::default()
    };
    let input = ToolApprovalOpenInput {
        family: ApprovalFamily::Desktops,
        tool: "control_desktop".into(),
        grant_options: vec![ToolApprovalGrantScope::Chat],
        ..card()
    };
    let waiting = h.registry.open(input, AbortSignal::never(), hooks);
    let bad = h.answer("t1", "a1", json!({ "decision": "approve", "grant": "project" })).await;
    assert_eq!(refused(bad), (400, "INVALID_ARGUMENT"));
    assert_eq!(h.pending("t1"), 1);
    let ok = h.answer("t1", "a1", json!({ "decision": "approve", "grant": "chat" })).await;
    let outcome = ToolApprovalAnswerOutcome::Approved;
    assert_eq!(ok, Ok(ToolApprovalAnswerResponse { ok: true, outcome, grant_id: Some("g1".into()) }));
    assert_eq!(committed.get(), Some(ToolApprovalGrantScope::Chat));
    let approved = ApprovedOutcome {
        approval_id: "a1".into(),
        grant_id: Some("g1".into()),
        grant_chosen: Some(ToolApprovalGrantScope::Chat),
        ..Default::default()
    };
    assert_eq!(waiting.await.unwrap(), approved.into());
    assert!(h.last_log().contains("outcome=approved (grant=chat)"));
}

#[rt::test]
async fn a_refused_preparation_keeps_the_card_pending_the_deadline_winning_during_preparation_makes_the_answer_409() {
    const NOT_FULL: &str = "This chat is no longer in Full access: approve without a grant.";
    let h = harness();
    let refuse = Rc::new(Cell::new(true));
    let hooks = ToolApprovalHooks {
        prepare_approval: Some({
            let (refuse, clock) = (refuse.clone(), h.clock.clone());
            Rc::new(move |_| {
                let (refuse, clock) = (refuse.clone(), clock.clone());
                Box::pin(async move {
                    if refuse.get() {
                        return Err(ToolApprovalAnswerRefusal::new(ToolApprovalErrorCode::InvalidArgument, NOT_FULL).into());
                    }
                    clock.advance(ADMIN_APPROVAL_TIMEOUT_MS);
                    Ok(())
                })
            })
        }),
        ..Default::default()
    };
    let input = ToolApprovalOpenInput { family: ApprovalFamily::Desktops, grant_options: vec![ToolApprovalGrantScope::Chat], ..card() };
    let waiting = h.registry.open(input, AbortSignal::never(), hooks);
    let first = h.answer("t1", "a1", json!({ "decision": "approve", "grant": "chat" })).await.unwrap_err();
    assert_eq!((first.status, first.message.as_str()), (400, NOT_FULL));
    assert_eq!(h.pending("t1"), 1);
    refuse.set(false);
    let late = h.answer("t1", "a1", json!({ "decision": "approve", "grant": "chat" })).await;
    assert_eq!(refused(late).0, 409);
    assert_eq!(waiting.await.unwrap().outcome(), ToolApprovalOutcome::TimedOut);
}

#[rt::test]
async fn card_secrets_go_to_the_waiting_call_only_never_in_events_summaries_details_logs_or_the_journal() {
    let dir = temp_dir("orq-approvals-");
    let journal_file = dir.join("agent-tool-approvals.json");
    let h = harness_with(Some(&journal_file));
    let secret = "sk-live-VERY-SECRET-0123456789";
    let waiting = h.open(ToolApprovalOpenInput {
        tool: "set_workflow_secret".into(),
        family: ApprovalFamily::WorkflowSecrets,
        secret_fields: secret_field("value", "Secret value"),
        ..card()
    });
    assert!(h.answer("t1", "a1", json!({ "decision": "approve" })).await.is_err(), "every secret field needs a value");
    let response = h.answer("t1", "a1", json!({ "decision": "approve", "secrets": { "value": secret } })).await.unwrap();
    assert!(!stringify(&response).contains(secret), "the response never echoes it");
    let secrets = Some(IndexMap::from([("value".to_owned(), secret.to_owned())]));
    assert_eq!(waiting.await.unwrap(), ApprovedOutcome { approval_id: "a1".into(), secrets, ..Default::default() }.into());
    h.registry.shutdown().await;
    let journal = fs::read_file_to_string(&journal_file).await.unwrap();
    let everything = stringify(&(&*h.events.borrow(), &*h.logs.borrow(), h.registry.list("t1"), journal));
    assert!(!everything.contains(secret));
}

#[rt::test]
async fn agent_derived_text_is_sanitised_bidi_control_zero_width_stripped_from_labels_escaped_in_code() {
    let h = harness();
    h.open(ToolApprovalOpenInput {
        title: "Claude wants\nto add \u{202e}evil\u{200b}".into(),
        reason: Some("because\u{2066} hidden\u{7}".into()),
        scope: ToolApprovalScope { label: "Project\u{202e} ws/p".into(), projects: None },
        sections: code("run.sh", "echo hi\u{202e}"),
        secret_fields: secret_field("k", "Token\u{200b}"),
        ..card()
    })
    .detach();
    let summary = h.registry.list("t1").remove(0);
    assert_eq!(summary.title, "Claude wants to add evil");
    assert_eq!(summary.reason.as_deref(), Some("because hidden"));
    assert_eq!(summary.scope.label, "Project ws/p");
    assert_eq!(summary.sections, code("run.sh", "echo hi<U+202E>"));
    assert_eq!(summary.secret_fields, secret_field("k", "Token"));
    h.registry.shutdown().await;
}

/// "long previews: the summary is cut to 64 KiB and marked fullPreview; the detail has it all; over 1 MiB is PREVIEW_TOO_LARGE"
#[rt::test]
async fn long_previews_the_summary_is_cut_to_64_kib_and_marked_full_preview_the_detail_has_it_all_over_1_mib_is_too_large() {
    let h = harness();
    let text = "x".repeat(200 * 1024);
    h.open(ToolApprovalOpenInput { sections: code("big", text.as_str()), ..card() }).detach();
    let summary = h.registry.list("t1").remove(0);
    assert!(summary.full_preview);
    assert!(stringify(&summary.sections).len() <= TOOL_APPROVAL_SUMMARY_MAX_BYTES);
    let opened = h.events.borrow()[0].opened.clone().unwrap();
    assert_eq!(opened.sections, summary.sections, "the bus carries the summary");
    let detail = h.registry.detail("t1", "a1").unwrap();
    assert!(!detail.full_preview);
    assert_eq!(detail.sections, code("big", text.as_str()));
    assert_eq!(h.registry.detail("t2", "a1"), None);
    let huge = h.open(ToolApprovalOpenInput { sections: code("huge", "y".repeat(1024 * 1024 + 1)), ..card() });
    assert_eq!(h.pending("t1"), 1, "no card for a too-large preview");
    assert_eq!(error_code(huge.await), "PREVIEW_TOO_LARGE");
    h.registry.shutdown().await;
}

#[rt::test]
async fn an_approved_call_whose_result_never_reached_the_host_closes_again_as_not_delivered() {
    let h = harness();
    let deliver = Deferred::<bool>::new();
    let delivered = deliver.promise();
    let hooks = ToolApprovalHooks { delivered: Some(delivered.clone()), ..Default::default() };
    let waiting = h.registry.open(card(), AbortSignal::never(), hooks);
    h.answer("t1", "a1", json!({ "decision": "approve" })).await.unwrap();
    waiting.await.unwrap();
    deliver.resolve(false);
    // The registry's own listener was attached first, so it has run once this await resumes.
    delivered.await;
    rt::promise::tick().await;
    assert_eq!(h.last_event(), closed("t1", "a1", ToolApprovalOutcome::NotDelivered));
}

#[rt::test]
async fn a_daemon_that_died_with_cards_open_resolves_them_as_cancelled_at_the_next_boot_never_approved() {
    let dir = temp_dir("orq-approvals-");
    let journal_file = dir.join("agent-tool-approvals.json");
    // Observe the persisted journal before simulating a crash; no shutdown flush.
    let written = {
        let journal_file = journal_file.clone();
        let mut changes = fs::watch_events(dir.path(), Default::default());
        rt::spawn(async move {
            while let Some(change) = changes.next().await {
                if change.unwrap().filename != "agent-tool-approvals.json" {
                    continue;
                }
                let raw = match fs::read_file_to_string(&journal_file).await {
                    Ok(raw) => raw,
                    Err(error) if error.code() == Some("ENOENT") => continue,
                    Err(error) => panic!("{error:?}"),
                };
                let journal = json::parse(&raw).unwrap();
                if journal["open"].as_array().unwrap().len() == 2 {
                    return journal;
                }
            }
            panic!("The approval journal closed before both cards were persisted.");
        })
    };
    let before = harness_with(Some(&journal_file));
    before.open(card()).detach();
    let second = ToolApprovalOpenInput { thread_id: "t2".into(), tool: "run_workflow".into(), family: ApprovalFamily::Workflows, ..card() };
    before.open(second).detach();
    let journal = written.await;
    // The first card's write already holds both; the second card's own write is still queued. A dead daemon writes nothing after
    // the next one recovered, so it must not land then (TS's test leaves this race open).
    let queued = before.registry.journal_writes.borrow().clone();
    queued.await;
    assert_eq!(journal["open"].as_array().unwrap().len(), 2);
    assert!(!stringify(&journal).contains("release-notes"), "ids and kinds only");

    let after = harness_with(Some(&journal_file));
    after.registry.recover().await;
    let cancelled = ToolApprovalOutcome::Cancelled;
    assert_eq!(*after.events.borrow(), [closed("t1", "a1", cancelled), closed("t2", "a2", cancelled)]);
    assert_eq!(after.logs.borrow().len(), 2);
    assert!(after.logs.borrow().iter().all(|line| rt::re!(r"outcome=cancelled\b").test(line)));
    let late = after.answer("t1", "a1", json!({ "decision": "approve" })).await;
    assert_eq!(refused(late), (404, "APPROVAL_NOT_FOUND"), "the old card is gone (spec §13) and can never be approved");
    let cleared = json::parse(&fs::read_file_to_string(&journal_file).await.unwrap()).unwrap();
    assert_eq!(cleared["open"], json!([]));
    // A garbled journal is ignored.
    fs::write_file(&journal_file, "{not json").await.unwrap();
    let third = harness_with(Some(&journal_file));
    third.registry.recover().await;
    assert_eq!(third.events.borrow().len(), 0);
}

#[rt::test]
async fn a_journal_entry_that_is_no_card_record_is_skipped_and_the_others_are_still_closed() {
    let dir = temp_dir("orq-tool-approvals-");
    let good = json!({ "approvalId": "a7", "threadId": "t1", "tool": "x", "kind": "admin", "family": "agent-profile", "requestedAt": "now", "later": 1 });
    let mut long = good.clone();
    long["tool"] = json!("x".repeat(513));
    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("kind");
    let open = json!([["a1", "t1", "x", "admin", "agent-profile", "now"], null, "a2", long, missing, good]);
    let journal_file = dir.write("open.json", stringify(&json!({ "version": 1, "open": open })));
    let h = harness_with(Some(&journal_file));
    h.registry.recover().await;
    assert_eq!(*h.events.borrow(), [closed("t1", "a7", ToolApprovalOutcome::Cancelled)]);
}

#[rt::test]
async fn routes_list_detail_answer_only_a_person_answers_agent_and_external_principals_403_unknown_chat_404() {
    let h = harness();
    let app = Fastify::new(FastifyOptions::default());
    let principal: Rc<RefCell<Option<CallerPrincipal>>> = Rc::default();
    {
        let principal = principal.clone();
        app.on_request(move |request, _reply| {
            if let Some(principal) = principal.borrow().clone() {
                request.set("principal", principal);
            }
            async { Ok(Payload::Undefined) }
        });
    }
    let deps = ToolApprovalRouteDeps { registry: h.registry.clone(), is_chat_session: Rc::new(|id| id == "t1") };
    register_tool_approval_routes(&app, deps);
    let send = async |inject: Inject| -> InjectResponse { app.inject(inject).await.unwrap() };
    let post = |body: Value| Inject::post("/api/sessions/t1/tool-approvals/a1").json(&body);

    let waiting = h.open(ToolApprovalOpenInput { secret_fields: secret_field("v", "Value"), ..card() });
    let list = send(Inject::get("/api/sessions/t1/tool-approvals")).await;
    assert_eq!(list.status_code, 200);
    let approvals = list.json().unwrap()["approvals"].as_array().unwrap().clone();
    assert_eq!(approvals.iter().map(|a| &a["approvalId"]).collect::<Vec<_>>(), ["a1"]);
    assert_eq!(send(Inject::get("/api/sessions/zz/tool-approvals")).await.status_code, 404);
    assert_eq!(send(Inject::get("/api/sessions/t1/tool-approvals/a1")).await.status_code, 200);
    assert_eq!(send(Inject::get("/api/sessions/t1/tool-approvals/nope")).await.status_code, 404);
    for caller in [
        json!({ "kind": "agent", "threadId": "t1", "projectPath": "/w/p" }),
        json!({ "kind": "external", "credentialId": "c" }),
    ] {
        *principal.borrow_mut() = Some(json::from_value(caller).unwrap());
        let refused = send(post(json!({ "decision": "approve", "secrets": { "v": "agent-typed-value" } }))).await;
        assert_eq!(refused.status_code, 403);
        assert_eq!(refused.json().unwrap()["error"]["code"], "PERMISSION_DENIED");
        assert!(!refused.body().contains("agent-typed-value"));
    }
    *principal.borrow_mut() = None;
    assert_eq!(h.pending("t1"), 1, "the refused answers changed nothing");
    let bad = send(post(json!({ "decision": "approve", "grant": "chat", "secrets": { "v": "x1234" } }))).await;
    assert_eq!(bad.status_code, 400);
    assert!(!bad.body().contains("x1234"));
    let ok = send(post(json!({ "decision": "approve", "secrets": { "v": "the-typed-value" } }))).await;
    assert_eq!(ok.status_code, 200);
    assert_eq!(ok.json().unwrap(), json!({ "ok": true, "outcome": "approved" }));
    assert_eq!(waiting.await.unwrap().outcome(), ToolApprovalOutcome::Approved);
    assert_eq!(send(post(json!({ "decision": "deny" }))).await.status_code, 409);
    app.close().await.unwrap();
}

/// "at most MAX_PENDING_TOOL_APPROVALS_PER_THREAD cards wait per chat (APPROVAL_LIMIT); other chats are not affected"
#[rt::test]
async fn at_most_max_pending_tool_approvals_per_thread_cards_wait_per_chat_other_chats_are_not_affected() {
    let h = harness();
    for _ in 0..MAX_PENDING_TOOL_APPROVALS_PER_THREAD {
        h.open(card()).detach();
    }
    let refused = h.open(card());
    assert_eq!(h.pending("t1"), MAX_PENDING_TOOL_APPROVALS_PER_THREAD);
    assert_eq!(error_code(refused.await), TOOL_APPROVAL_LIMIT);
    h.open(ToolApprovalOpenInput { thread_id: "t2".into(), ..card() }).detach();
    assert_eq!(h.pending("t2"), 1);
    // One answered frees a slot.
    h.answer("t1", "a1", json!({ "decision": "deny" })).await.unwrap();
    h.open(card()).detach();
    assert_eq!(h.pending("t1"), MAX_PENDING_TOOL_APPROVALS_PER_THREAD);
    h.registry.shutdown().await;
}

#[rt::test]
async fn a_read_only_store_refusing_the_approvals_write_answers_503_agent_tools_unavailable_and_keeps_the_card() {
    let h = harness();
    let read_only = Rc::new(Cell::new(true));
    let hooks = ToolApprovalHooks {
        commit_approval: Some({
            let read_only = read_only.clone();
            Rc::new(move |_| match read_only.get() {
                true => Err(Error::new("read-only").with_prop("status", 503).with_code("AGENT_TOOLS_UNAVAILABLE")),
                false => Ok(ToolApprovalCommit::default()),
            })
        }),
        ..Default::default()
    };
    let waiting = h.registry.open(card(), AbortSignal::never(), hooks);
    let refusal = h.answer("t1", "a1", json!({ "decision": "approve" })).await.unwrap_err();
    assert_eq!((refusal.status, refusal.code.as_str()), (503, "AGENT_TOOLS_UNAVAILABLE"));
    assert!(refusal.message.contains("read-only"));
    assert_eq!(h.pending("t1"), 1);
    read_only.set(false);
    assert!(h.answer("t1", "a1", json!({ "decision": "approve" })).await.is_ok());
    assert_eq!(waiting.await.unwrap().outcome(), ToolApprovalOutcome::Approved);
}

#[rt::test]
async fn remember_a_card_that_offers_it_shows_it_and_hands_the_choice_to_the_waiting_call_a_card_without_one_refuses_it() {
    let h = harness();
    let hint = "Adds the command to the secret's allowed commands.";
    let remember_option = Some(ToolApprovalRememberOption { label: "Always allow".into(), hint: hint.into() });
    let input = ToolApprovalOpenInput {
        tool: "run_with_secrets".into(),
        family: ApprovalFamily::Secrets,
        remember_option: remember_option.clone(),
        ..card()
    };
    let waiting = h.open(input);
    assert_eq!(h.registry.list("t1")[0].remember_option, remember_option);
    let response = h.answer("t1", "a1", json!({ "decision": "approve", "remember": true })).await;
    assert_eq!(response, answered(ToolApprovalAnswerOutcome::Approved));
    assert_eq!(waiting.await.unwrap(), ApprovedOutcome { approval_id: "a1".into(), remember: true, ..Default::default() }.into());

    let plain = h.open(card());
    assert!(h.answer("t1", "a2", json!({ "decision": "approve", "remember": true })).await.is_err());
    assert!(h.registry.is_pending("a2"));
    h.answer("t1", "a2", json!({ "decision": "approve" })).await.unwrap();
    assert_eq!(plain.await.unwrap(), ApprovalOutcome::approved("a2"));
}
