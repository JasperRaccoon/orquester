//! Port of apps/daemon/src/workflows/agent/step-report.test.ts
//!
//! The agent block's reporting protocol (spec 2026-11-10 §5.3, §5.4): the protocol block, the one reminder turn, `no_report`, the output's report
//! fields and handle — and a daemon restart at every step of the reminder, which resumes with the same command ids and never sends a second
//! reminder.
use super::*;
use crate::workflows::agent::executor::AgentBlockOutput;
use crate::workflows::agent::testing::fake_context::{CrashAt, ReportHolder, account, agent_node, test_workflow};
use crate::workflows::agent::testing::scenario::{
    PickResume, RestartOptions, RestartedRun, RunOptions, Scenario, ScenarioOptions, ScenarioRun,
};
use orq_api_5::api_pkg::{AgentAccountAgent, WorkflowBlockError, WorkflowBlockErrorKind};
use orq_config_3::config_pkg::{WorkflowOutcomeDecl, WorkflowOutputDecl};
use orq_workflows_1::workflows::contracts::NodeResult;
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{AccountSteps, FakeBehaviour, FakeTurnInfo, ProviderStep, by_account};
use rt::json;
use serde_json::json;
use std::rc::Rc;

fn outcomes() -> Value {
    json!([
        { "id": "approved", "label": "Approved", "description": "The change is ready." },
        { "id": "changes_requested", "description": "Something must be fixed." },
    ])
}
fn outputs() -> Value {
    json!([
        { "name": "pr_url", "type": "string", "description": "The pull request." },
        { "name": "env", "type": "enum", "values": ["stg", "prd"], "required": false },
    ])
}
/// `outcomes` / `outputs` as a block's config declares them; `null` = not declared.
fn decl(outcomes: Value, outputs: Value) -> StepReportDecl<'static> {
    let outcomes: Option<Vec<WorkflowOutcomeDecl>> = json::from_value(outcomes).unwrap();
    let outputs: Option<Vec<WorkflowOutputDecl>> = json::from_value(outputs).unwrap();
    StepReportDecl { outcomes: outcomes.map(Into::into), outputs: outputs.map(Into::into) }
}

fn scenario(behaviour: impl Fn(&FakeTurnInfo) -> Vec<ProviderStep> + 'static) -> Scenario {
    Scenario::new(ScenarioOptions {
        accounts: Some(vec![account(AgentAccountAgent::Claude, "a1", "alpha")]),
        behaviour: Some(Rc::new(behaviour)),
        ..Default::default()
    })
}
/// Runs a workflow of the one block `n1`, named `name`.
async fn run_one(sc: &Scenario, config: Value, name: &str, report: ReportHolder) -> ScenarioRun {
    let wf = test_workflow(vec![agent_node("n1", config, name)], Value::Null);
    sc.run(&wf, "n1", RunOptions { report: Some(report), ..Default::default() }).await.unwrap()
}
/// The block's output and the handle it finished on.
fn succeeded(result: &NodeResult) -> (Value, Option<&str>) {
    match result {
        NodeResult::Succeeded { output: Some(output), handle, .. } => (json::to_value(output), handle.as_deref()),
        other => panic!("{other:?}"),
    }
}
fn output_of(result: &NodeResult) -> AgentBlockOutput {
    json::from_value(succeeded(result).0).unwrap()
}
fn error_of(result: &NodeResult) -> &WorkflowBlockError {
    match result {
        NodeResult::Failed { error, .. } => error,
        other => panic!("{other:?}"),
    }
}
fn pr_url() -> Option<Map<String, Value>> {
    json!({ "pr_url": "https://x/1" }).as_object().cloned()
}
fn report(session_id: &str) -> WorkflowStepReport {
    WorkflowStepReport {
        outcome: Some("changes_requested".into()),
        summary: "Two nits.".into(),
        outputs: pr_url(),
        session_id: session_id.into(),
        reported_at: "2026-11-10T10:00:00.000Z".into(),
        origin: rt::Origin::new(),
    }
}
/// A holder the fake context reads as the engine's stored report, and a step that "calls" the tool.
fn reporting(outcome: Option<&'static str>) -> (ReportHolder, ProviderStep) {
    let holder = ReportHolder::default();
    let current = holder.clone();
    let call = ProviderStep::call(move |session_id| {
        *current.borrow_mut() = Some(WorkflowStepReport { outcome: outcome.map(Into::into), ..report(session_id) });
        Box::pin(async { Ok(()) })
    });
    (holder, call)
}
fn sent(sc: &Scenario, turn: usize) -> String {
    sc.host.turn_log.borrow()[turn].input.clone()
}
fn turns(sc: &Scenario) -> usize {
    sc.host.turn_log.borrow().len()
}

/// the protocol block names the outcomes, the outputs and the call to make, after the prompt and before the autonomy note
#[rt::test]
async fn the_protocol_block() {
    let (holder, call) = reporting(Some("changes_requested"));
    let sc = scenario(move |_| vec![ProviderStep::say("Reviewed."), call.clone()]);
    let config =
        json!({ "outcomes": outcomes(), "outputs": outputs(), "prompt": { "kind": "text", "text": "Review the diff." } });
    output_of(&run_one(&sc, config, "Review", holder).await.result);
    let input = sent(&sc, 0);
    let block = step_protocol_block(&decl(outcomes(), outputs()));
    assert!(input.starts_with(&format!("Review the diff.\n\n{block}\n\nYou are running unattended")), "{input}");
    for part in [
        "- `approved` (Approved): The change is ready.",
        "- `changes_requested`: Something must be fixed.",
        "- `pr_url` (a string, required): The pull request.",
        "- `env` (one of `stg` or `prd`, optional)",
        "Call `report_step_result` once your work is done, as your last action",
        "Do not end your turn to wait on background work",
    ] {
        assert!(block.contains(part), "{part}\n{block}");
    }
}

/// an outcome label in the protocol block is clipped to 80 characters
#[test]
fn an_outcome_label_is_clipped() {
    let text = step_protocol_block(&decl(json!([{ "id": "approved", "label": "L".repeat(400) }, { "id": "changes" }]), Value::Null));
    let line = text.split('\n').find(|candidate| candidate.starts_with("- `approved`")).unwrap();
    assert_eq!(line, format!("- `approved` ({}…)", "L".repeat(79)));
}

/// a reported outcome: the output gains outcome, summary and outputs, and the block takes its outcome handle
#[rt::test]
async fn a_reported_outcome() {
    let (holder, call) = reporting(Some("changes_requested"));
    let sc = scenario(move |_| vec![call.clone(), ProviderStep::say("Done.")]);
    let config = json!({ "outcomes": outcomes(), "outputs": outputs() });
    let ScenarioRun { result, fc } = run_one(&sc, config, "Review", holder).await;
    let out = output_of(&result);
    assert_eq!(succeeded(&result).1, Some("outcome:changes_requested"));
    assert_eq!(out.text, "Done.", "text stays");
    assert_eq!(out.outcome.as_deref(), Some("changes_requested"));
    assert_eq!(out.summary.as_deref(), Some("Two nits."));
    assert_eq!(out.outputs, pr_url());
    assert_eq!(turns(&sc), 1, "no reminder");
    assert_eq!(fc.persisted.borrow().last(), Some(&None));
}

/// outputs only: a report without an outcome, and the block keeps its success handle
#[rt::test]
async fn outputs_only() {
    let (holder, call) = reporting(None);
    let sc = scenario(move |_| vec![call.clone(), ProviderStep::say("ok")]);
    let result = run_one(&sc, json!({ "outputs": outputs() }), "Build", holder).await.result;
    let (out, handle) = succeeded(&result);
    assert_eq!(handle, Some("success"));
    assert!(out.get("outcome").is_none());
    assert_eq!(out["outputs"], json!({ "pr_url": "https://x/1" }));
}

/// no report: exactly one reminder turn in the same session, which then reports
#[rt::test]
async fn one_reminder_turn() {
    let (holder, call) = reporting(Some("changes_requested"));
    let sc = scenario(move |t| {
        if t.turn_number == 1 { vec![ProviderStep::say("Reviewed, forgot.")] } else { vec![call.clone(), ProviderStep::say("Reported.")] }
    });
    let ScenarioRun { result, fc } = run_one(&sc, json!({ "outcomes": outcomes() }), "Review", holder).await;
    let out = output_of(&result);
    assert_eq!(out.outcome.as_deref(), Some("changes_requested"));
    assert_eq!(out.text, "Reported.");
    assert_eq!(sc.host.sessions.borrow().len(), 1);
    assert_eq!(turns(&sc), 2);
    let sessions: Vec<String> = sc.host.turn_log.borrow().iter().map(|t| t.session_id.clone()).collect();
    assert_eq!(sessions[1], sessions[0], "the same session");
    let reminder = sent(&sc, 1);
    assert!(reminder.starts_with(&reminder_message(&decl(outcomes(), Value::Null))), "{reminder}");
    // The reminder's state was persisted (sending, reminderSent) before its turn was posted.
    let persisted = fc.persisted.borrow();
    let mut waits = persisted.iter().flatten().filter_map(|w| w.as_agent());
    assert!(waits.any(|w| w.phase == "sending" && w.state.get("reminderSent") == Some(&json!(true))));
}

/// no report after the reminder either: the block fails no_report (retryable), with no third turn
#[rt::test]
async fn no_report_after_the_reminder() {
    let sc = scenario(|_| vec![ProviderStep::say("I am done.")]);
    let ScenarioRun { result, fc } = run_one(&sc, json!({ "outcomes": outcomes() }), "Review", ReportHolder::default()).await;
    let error = error_of(&result);
    assert_eq!(error.kind, WorkflowBlockErrorKind::NoReport);
    assert!(error.message.contains("without calling report_step_result"), "{}", error.message);
    assert_eq!(turns(&sc), 2);
    assert_eq!(fc.persisted.borrow().last(), Some(&None), "the wait is cleared");
}

/// a block without outcomes or outputs is unchanged: no protocol, no reminder, success
#[rt::test]
async fn a_block_without_outcomes_or_outputs() {
    let sc = scenario(|_| vec![ProviderStep::say("plain")]);
    let wf = test_workflow(vec![agent_node("n1", Value::Null, None)], Value::Null);
    let result = sc.run(&wf, "n1", RunOptions { report: Some(ReportHolder::default()), ..Default::default() }).await.unwrap().result;
    let (out, handle) = succeeded(&result);
    assert_eq!(handle, None);
    assert!(out.get("outcome").is_none() && out.get("summary").is_none());
    assert_eq!(turns(&sc), 1);
    assert!(!sent(&sc, 0).contains("report_step_result"));
}

/// a continued session gets the protocol on its follow-up turn
#[rt::test]
async fn a_continued_session_gets_the_protocol() {
    let (holder, call) = reporting(Some("changes_requested"));
    let sc = scenario(move |t| if t.turn_number == 1 { vec![ProviderStep::say("written")] } else { vec![call.clone()] });
    let review = json!({
        "session": { "kind": "continue", "fromNode": "Writer" }, "prompt": { "kind": "text", "text": "Review your work." },
        "outcomes": outcomes(),
    });
    let wf = test_workflow(vec![agent_node("n1", Value::Null, "Writer"), agent_node("n2", review, "Review")], Value::Null);
    let first = output_of(&sc.run(&wf, "n1", RunOptions::default()).await.unwrap().result);
    let upstream = [("Writer".to_owned(), json::to_value(&first))].into();
    let extra = RunOptions { upstream, report: Some(holder), ..Default::default() };
    let out = output_of(&sc.run(&wf, "n2", extra).await.unwrap().result);
    assert_eq!(out.outcome.as_deref(), Some("changes_requested"));
    assert!(sent(&sc, 1).starts_with(&with_step_protocol("Review your work.", &decl(outcomes(), Value::Null))));
}

/// a handoff to another agent carries the protocol into the new session
#[rt::test]
async fn a_handoff_carries_the_protocol() {
    let (holder, call) = reporting(Some("changes_requested"));
    let chain = json!([
        { "agent": "claude", "model": "opus", "accounts": { "strategy": "fixed" } },
        { "agent": "codex", "model": "gpt-5", "accounts": { "strategy": "fixed" } },
    ]);
    let behaviour: FakeBehaviour = by_account(
        [("a1", AccountSteps::from(vec![ProviderStep::limit()])), ("c1", vec![call, ProviderStep::say("codex done")].into())],
        None,
    );
    let sc = Scenario::new(ScenarioOptions {
        accounts: Some(vec![account(AgentAccountAgent::Claude, "a1", "alpha"), account(AgentAccountAgent::Codex, "c1", None)]),
        behaviour: Some(behaviour),
        ..Default::default()
    });
    let out = output_of(&run_one(&sc, json!({ "chain": chain, "outcomes": outcomes() }), "Review", holder).await.result);
    assert_eq!(out.agent, "codex");
    assert_eq!(out.outcome.as_deref(), Some("changes_requested"));
    let handoff = sc.host.turn_log.borrow().last().unwrap().input.clone();
    assert!(handoff.contains(&step_protocol_block(&decl(outcomes(), Value::Null))), "{handoff}");
}

// --- restart safety ---

/// (phase, occurrence, `lost_ack`: the persist after that phase's side effect never landed).
type Crash = (&'static str, usize, Option<&'static str>);

const RESTARTS: [Crash; 5] = [
    // Settled without a report: the output phase persisted; the reminder had not been decided yet.
    ("output", 1, None),
    // The reminder's `sending` (reminderSent: true) persisted, its turn not posted yet.
    ("sending", 2, None),
    // The reminder turn was posted, the `watching` persist after it never landed: re-posted under the same id.
    ("watching", 2, Some("sending")),
    // Watching the reminder turn.
    ("watching", 2, None),
    // The reminder turn settled: its output phase.
    ("output", 2, None),
];

/// A turn that never reports, then a reminder turn that does — crashing at one persist, resuming like the engine.
async fn restart_case((phase, occurrence, lost_ack): Crash, report_on_reminder: bool) -> (Scenario, RestartedRun) {
    let (holder, call) = reporting(Some("changes_requested"));
    let sc = scenario(move |t| {
        if t.turn_number == 1 || !report_on_reminder {
            vec![ProviderStep::say(format!("turn {}", t.turn_number))]
        } else {
            vec![call.clone(), ProviderStep::say("reported")]
        }
    });
    let wf = test_workflow(vec![agent_node("n1", json!({ "outcomes": outcomes() }), "Review")], Value::Null);
    let pick_resume = lost_ack.map(|lost| -> PickResume {
        // The entry of `lost` just before the crashed one: the persist after the side effect never landed.
        Rc::new(move |persisted, _| {
            let (_, before) = persisted.split_last()?;
            before.iter().rev().flatten().find(|w| w.as_agent().is_some_and(|w| w.phase == lost)).cloned()
        })
    });
    let opts = RestartOptions { extra: RunOptions { report: Some(holder), ..Default::default() }, pick_resume };
    let run = sc.run_with_restart(&wf, "n1", CrashAt::Phase { phase: phase.into(), occurrence }, opts).await.unwrap();
    assert!(run.crashed, "crashed at {phase}#{occurrence}");
    (sc, run)
}

/// `restart at <phase>#<occurrence> (lost <lostAck> ack): one reminder, then the report finishes the block`: every row of [`RESTARTS`]
#[rt::test]
async fn a_restart_keeps_one_reminder() {
    for crash in RESTARTS {
        let (sc, run) = restart_case(crash, true).await;
        assert_eq!(output_of(&run.result).outcome.as_deref(), Some("changes_requested"), "{crash:?}");
        assert_eq!(succeeded(&run.result).1, Some("outcome:changes_requested"), "{crash:?}");
        assert_eq!(turns(&sc), 2, "{crash:?}: exactly one reminder turn, never a second");
    }
}

/// `restart at <phase>#<occurrence> (lost <lostAck> ack): still no report fails no_report after the one reminder`: every row of [`RESTARTS`]
#[rt::test]
async fn a_restart_with_no_report_fails_after_one_reminder() {
    for crash in RESTARTS {
        let (sc, run) = restart_case(crash, false).await;
        assert_eq!(error_of(&run.result).kind, WorkflowBlockErrorKind::NoReport, "{crash:?}");
        assert_eq!(turns(&sc), 2, "{crash:?}");
    }
}

/// a report stored before a restart in the output phase finishes the block without a reminder
#[rt::test]
async fn a_report_stored_before_a_restart() {
    let (holder, call) = reporting(Some("approved"));
    let sc = scenario(move |_| vec![call.clone(), ProviderStep::say("ok")]);
    let wf = test_workflow(vec![agent_node("n1", json!({ "outcomes": outcomes() }), "Review")], Value::Null);
    let opts = RestartOptions { extra: RunOptions { report: Some(holder), ..Default::default() }, pick_resume: None };
    let run = sc.run_with_restart(&wf, "n1", CrashAt::phase("output"), opts).await.unwrap();
    assert!(run.crashed);
    assert_eq!(output_of(&run.result).outcome.as_deref(), Some("approved"));
    assert_eq!(turns(&sc), 1);
}
