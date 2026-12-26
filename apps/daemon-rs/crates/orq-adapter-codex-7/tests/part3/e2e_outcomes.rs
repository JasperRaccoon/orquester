//! Port of apps/daemon/src/workflows/e2e-outcomes.test.ts
//!
//! Typed outcomes through the whole chain: the agent's `report_step_result` call runs through THE catalog executor (thread caller, agent
//! principal), the daemon's own client and the real route into the real engine, while the real agent executor watches the [`FakeChatHost`] session.
use crate::assert_match;
use crate::support::*;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use rt::abort::AbortSignal;

const START: &str = "2026-11-10T12:00:00.000Z";

fn outcomes() -> Value {
    json!([{ "id": "approved", "label": "Approved", "description": "Ready to ship." }, { "id": "changes_requested", "label": "Changes requested" }])
}

/// The daemon of the moment, for the agents' calls (TS's `let h`).
type Now = Rc<RefCell<Option<Rc<Booted>>>>;

async fn tool(h: &Booted, caller: ToolCaller, name: &str, args: Value) -> CallToolResult {
    let env = CallEnv { caller, api: h.api.clone(), signal: AbortSignal::never(), principal: None };
    execute_tool_call(&ExecutorDeps { approvals: Some(None), ..Default::default() }, ToolCall::new(name, args), env).await
}
/// The agent's tool call, as a chat makes it: through the catalog executor with its thread caller.
async fn report_via(now: &Now, thread_id: &str, args: Value) -> CallToolResult {
    let h = now.borrow().clone().unwrap();
    let caller = ThreadCaller { workflow_owned: true, ..thread_caller(thread_id, "Review", "full-access") };
    tool(&h, caller.into(), "report_step_result", args).await
}
/// A step that reports, and what the tool answered goes to `results`.
fn report(now: &Now, results: &Rc<RefCell<Vec<CallToolResult>>>, args: Value) -> ProviderStep {
    let (now, results) = (now.clone(), results.clone());
    ProviderStep::call(move |session_id| {
        let (now, results, session_id, args) = (now.clone(), results.clone(), session_id.to_owned(), args.clone());
        Box::pin(async move {
            let result = report_via(&now, &session_id, args).await;
            results.borrow_mut().push(result);
            Ok(())
        })
    })
}
fn answer(result: &CallToolResult) -> Value {
    rt::json::to_value(&result.structured_content)
}

async fn boot_now(chats: &Chats, now: &Now) -> Rc<Booted> {
    let h = chats.boot().await;
    now.replace(Some(h.clone()));
    h
}
async fn close(chats: Chats, now: Now, h: Rc<Booted>) {
    h.close().await.unwrap();
    now.take();
    chats.dir.cleanup().await.unwrap();
}

async fn create_review_workflow(h: &Booted, project_path: &str) -> String {
    let created = create(h, json!({
        "name": "Review flow",
        "project": { "kind": "existing", "projectPath": project_path },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "review", "type": "agent", "name": "Review", "config": {
                "prompt": { "kind": "text", "text": "Review the change." }, "chain": chain(), "outcomes": outcomes(), "outputs": [{ "name": "pr_url", "type": "string" }],
            } },
            { "id": "ship", "type": "stop", "name": "Ship", "config": { "as": "success", "message": "shipped {{ nodes.Review.output.outputs.pr_url }}" } },
            { "id": "fix", "type": "stop", "name": "Fix", "config": { "as": "failure", "message": "fix it" } },
        ],
        "edges": [
            { "source": "Start", "target": "Review" },
            { "source": "Review", "sourceHandle": "outcome:approved", "target": "Ship" },
            { "source": "Review", "sourceHandle": "outcome:changes_requested", "target": "Fix" },
        ],
    }))
    .await;
    string(&created["workflow"]["id"])
}

/// "a refused call names what is allowed; a corrected call replaces the first; the run follows the reported outcome"
#[rt::test]
async fn a_refused_call_names_what_is_allowed_and_a_corrected_one_replaces_the_first() {
    let (now, results) = (Now::default(), Rc::<RefCell<Vec<CallToolResult>>>::default());
    let (h_, results_) = (now.clone(), results.clone());
    let chats = Chats::new(
        START,
        Rc::new(move |_| {
            vec![
                report(&h_, &results_, json!({ "outcome": "lgtm", "summary": "ok" })),
                report(&h_, &results_, json!({ "outcome": "changes_requested", "summary": "nits", "outputs": { "pr_url": "https://x/1" } })),
                report(&h_, &results_, json!({ "outcome": "approved", "summary": "Fixed the nits.", "outputs": { "pr_url": "https://x/2" } })),
                ProviderStep::say("Reported."),
            ]
        }),
    )
    .await;
    let h = boot_now(&chats, &now).await;
    let workflow_id = create_review_workflow(&h, &chats.project_path()).await;
    let run_id = start_run(&h, &workflow_id, json!({})).await;
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the run").await;

    // Someone else's chat is not this step.
    let stranger = report_via(&now, "some-other-chat", json!({ "outcome": "approved", "summary": "x" })).await;
    assert_eq!(answer(&stranger)["message"], "This chat is not a workflow step that reports a result.");

    let results = results.take();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].is_error, Some(true));
    let refusal = answer(&results[0]);
    assert_eq!(refusal["code"], "INVALID_REPORT");
    assert_match!(refusal["message"], r#"outcome "lgtm" is not one of this step's outcomes: use `approved` or `changes_requested`"#);
    assert_match!(refusal["message"], r"outputs\.pr_url is required: a string");
    for ok in &results[1..] {
        let ContentBlock::Text(text) = &ok.content[0] else { panic!("{:?}", ok.content) };
        assert_eq!(text.text, "Recorded. End your turn now.");
    }

    let run = get_run(&h, &run_id).await;
    let review = &run["blocks"]["review"];
    assert_eq!(run["status"], "stopped", "{review}");
    assert_eq!(review["handle"], "outcome:approved");
    assert_eq!(review["output"]["outcome"], "approved");
    assert_eq!(review["output"]["summary"], "Fixed the nits.");
    assert_eq!(review["output"]["outputs"], json!({ "pr_url": "https://x/2" }));
    assert_eq!(review["report"]["outcome"], "approved", "the later valid call replaced the earlier one");
    assert_eq!(run["blocks"]["ship"]["status"], "succeeded");
    assert_eq!(run["blocks"]["fix"]["status"], "skipped");
    assert_eq!(run["error"], "shipped https://x/2", "expressions read nodes.Review.output.outputs");
    assert_eq!(chats.inputs().len(), 1, "no reminder");
    assert_match!(chats.inputs()[0], r"Pick exactly one `outcome`:\n- `approved` \(Approved\): Ready to ship\.");

    // get_workflow_runs shows the report.
    let viewed = answer(&tool(&h, ToolCaller::External, "get_workflow_runs", json!({ "runId": run_id })).await);
    let block = viewed["blocks"].as_array().unwrap().iter().find(|block| block["name"] == "Review").unwrap();
    let reported_at = &review["report"]["reportedAt"];
    assert_eq!(block["report"], json!({ "outcome": "approved", "summary": "Fixed the nits.", "reportedAt": reported_at }));
    assert_eq!(block["output"]["outputs"], json!({ "pr_url": "https://x/2" }), "the outputs are in the block's output");
    close(chats, now, h).await;
}

/// "no report: one reminder in the same chat, then no_report takes the error connection"
#[rt::test]
async fn no_report_gets_one_reminder_then_takes_the_error_connection() {
    let chats = Chats::new(START, Rc::new(|_| vec![ProviderStep::say("Done, I think.")])).await;
    let h = chats.boot().await;
    let created = create(&h, json!({
        "name": "Silent",
        "project": { "kind": "existing", "projectPath": chats.project_path() },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "review", "type": "agent", "name": "Review", "config": { "prompt": { "kind": "text", "text": "Review." }, "chain": chain(), "outcomes": outcomes() } },
            { "id": "alert", "type": "stop", "name": "Alert", "config": { "as": "failure", "message": "{{ nodes.Review.error.kind }}" } },
        ],
        "edges": [{ "source": "Start", "target": "Review" }, { "source": "Review", "sourceHandle": "error", "target": "Alert" }],
    }))
    .await;
    let run_id = start_run(&h, created["workflow"]["id"].as_str().unwrap(), json!({})).await;
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the run").await;
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["blocks"]["review"]["error"]["kind"], "no_report");
    assert_eq!(run["blocks"]["review"]["handle"], "error");
    assert_eq!(run["blocks"]["alert"]["error"]["message"], "no_report", "the error connection ran (a failing Stop)");
    assert_eq!(chats.inputs().len(), 2);
    assert_eq!(chats.host.sessions.borrow().len(), 1, "the reminder went into the same chat");
    assert_match!(chats.inputs()[1], r"^Your turn ended without a report");
    close(chats, Now::default(), h).await;
}

/// "a report recorded before a daemon restart finishes the step after it, with no reminder"
#[rt::test]
async fn a_report_recorded_before_a_restart_finishes_the_step_after_it() {
    let (now, results) = (Now::default(), Rc::default());
    let h_ = now.clone();
    let chats = Chats::new(
        START,
        Rc::new(move |_| {
            vec![
                report(&h_, &results, json!({ "outcome": "changes_requested", "summary": "One bug.", "outputs": { "pr_url": "https://x/3" } })),
                ProviderStep::Wait { ms: 10 * 60_000 },
                ProviderStep::say("done"),
            ]
        }),
    )
    .await;
    let h = boot_now(&chats, &now).await;
    let workflow_id = create_review_workflow(&h, &chats.project_path()).await;
    let run_id = start_run(&h, &workflow_id, json!({})).await;
    drive_until(&h, &chats.clock, async || chats.inputs().len() == 1, "the turn").await;
    let persisted = persisted_run(&h, &run_id, |run| run["blocks"]["review"].get("report").is_some()).await;
    assert_eq!(persisted["blocks"]["review"]["report"]["outcome"], "changes_requested", "on disk before the tool answered");

    h.close().await.unwrap();
    let h = boot_now(&chats, &now).await;
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the resumed run").await;
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["blocks"]["review"]["handle"], "outcome:changes_requested");
    assert_eq!(run["blocks"]["fix"]["error"]["kind"], "stopped", "the changes_requested connection ran");
    assert_eq!(run["blocks"]["ship"]["status"], "skipped");
    assert_eq!(chats.inputs().len(), 1, "no reminder after the restart");
    close(chats, now, h).await;
}

/// "a review loop: the continued chat learns the protocol again, gets its own reminder, reports for its new pass only"
#[rt::test]
async fn a_review_loops_continued_chat_reports_for_its_new_pass_only() {
    let now = Now::default();
    let (reports, stale_reports) = (Rc::default(), Rc::<RefCell<Vec<CallToolResult>>>::default());
    let review_session: RefCell<Option<String>> = RefCell::default();
    let reviews = Cell::new(0);
    let (h_, stale_) = (now.clone(), stale_reports.clone());
    let chats = Chats::new(
        START,
        Rc::new(move |turn| {
            let reminder = turn.input.starts_with("Your turn ended without a report");
            if turn.input.contains("Review the change.") && !turn.input.starts_with("Your turn ended") {
                review_session.replace(Some(turn.session_id.clone()));
                return vec![ProviderStep::say("Looked at it.")];
            }
            if reminder {
                reviews.set(reviews.get() + 1);
                let (outcome, summary) =
                    if reviews.get() == 1 { ("changes_requested", "Add a test for the empty case.") } else { ("approved", "Good now.") };
                let args = json!({ "outcome": outcome, "summary": summary, "outputs": { "pr_url": "https://x/9" } });
                return vec![report(&h_, &reports, args), ProviderStep::say("Reported.")];
            }
            // The fixer; on its second pass the reviewer's chat tries to report for a pass that is over.
            if let Some(stale) = review_session.borrow().clone() {
                let (h, stale_reports) = (h_.clone(), stale_.clone());
                let call = ProviderStep::call(move |_| {
                    let (h, stale_reports, stale) = (h.clone(), stale_reports.clone(), stale.clone());
                    Box::pin(async move {
                        let result = report_via(&h, &stale, json!({ "outcome": "approved", "summary": "early" })).await;
                        stale_reports.borrow_mut().push(result);
                        Ok(())
                    })
                });
                return vec![call, ProviderStep::say("Fixed again.")];
            }
            vec![ProviderStep::say("Fixed.")]
        }),
    )
    .await;
    let h = boot_now(&chats, &now).await;
    let created = create(&h, json!({
        "name": "Fix and review",
        "project": { "kind": "existing", "projectPath": chats.project_path() },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "fix", "type": "agent", "name": "Fix", "config": { "prompt": { "kind": "text", "text": "Fix the bug." }, "chain": chain() } },
            { "id": "review", "type": "agent", "name": "Review", "config": {
                "prompt": { "kind": "text", "text": "Review the change." }, "chain": chain(), "outcomes": outcomes(), "outputs": [{ "name": "pr_url", "type": "string" }],
            } },
            { "id": "ship", "type": "stop", "name": "Ship", "config": { "as": "success", "message": "shipped" } },
        ],
        "edges": [
            { "source": "Start", "target": "Fix" },
            { "source": "Fix", "target": "Review" },
            { "source": "Review", "sourceHandle": "outcome:approved", "target": "Ship" },
            { "source": "Review", "sourceHandle": "outcome:changes_requested", "target": "Fix", "loop": { "maxLoops": 2, "session": "continue" } },
        ],
    }))
    .await;
    let run_id = start_run(&h, created["workflow"]["id"].as_str().unwrap(), json!({})).await;
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the run").await;
    let run = get_run(&h, &run_id).await;
    let review = &run["blocks"]["review"];
    assert_eq!(run["status"], "stopped", "{review}");
    assert_eq!(chats.host.sessions.borrow().len(), 2, "both blocks continued their own chats");
    // Fix, Review, its reminder, Fix again, Review again, its own reminder.
    let inputs = chats.inputs();
    assert_eq!(inputs.len(), 6, "{inputs:#?}");
    assert_match!(inputs[4], r"^Workflow loop: pass 2 of up to 3\. The earlier steps ran again");
    assert_match!(inputs[4], r"Pick exactly one `outcome`:");
    // The new pass starts with its reminder unsent.
    assert_match!(inputs[5], r"^Your turn ended without a report");
    // The fixer's feedback is the review's report summary.
    assert_match!(inputs[3], r"Feedback from Review:\n<[^>]+>Add a test for the empty case\.<\/");
    let stale = answer(stale_reports.borrow().last().expect("a stale report"));
    assert_eq!(stale["message"], "This chat is not a workflow step that reports a result.", "a pass that is over takes no report");
    assert_eq!(review["pass"], 2);
    assert_eq!(review["report"]["outcome"], "approved");
    assert_eq!(review["handle"], "outcome:approved");
    assert_eq!(review["passes"][0]["report"]["outcome"], "changes_requested", "the earlier report moved into its pass");
    assert_eq!(review["passes"][0]["report"]["summary"], "Add a test for the empty case.");
    close(chats, now, h).await;
}
