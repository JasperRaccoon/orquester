//! Port of apps/daemon/src/workflows/engine-gates.test.ts
//!
//! The Gate block through the engine: opening (record + WaitingOn in one save, before the push), the person's decision
//! (first wins, comment rules), both phase deadlines, restarts in each phase, escalation, the launcher (queued message, idempotent post,
//! authorization) and the reviewer agent (on a scripted agent executor: decide, reminder, failure, interruption, resume), cancellation, disabled /
//! pinned / retried / test-run gates.
use super::test_kit::*;
use super::testing::fakes::{ControlledExecutor, PendingCall, controlled_executor, edge, edge_on, flush, node, node_with, workflow};
use super::testing::harness::{Harness, HarnessOptions, ScriptedExecutor, answers, create_harness, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{
    DecideWorkflowGateResponse, Workflow, WorkflowBlockErrorKind as Kind, WorkflowGateSource, WorkflowGateState, WorkflowNode, WorkflowNodeType,
    WorkflowRunSummary,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, CallerPrincipal, agent_chat_command_path, agent_chat_routes};
use orq_config_3::config_pkg::{ShellBlockConfig, WorkflowLoopSessionMode};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{chat_summary, snapshot};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_workflows_1::workflows::contracts::{
    NodeExecutor, NodeExecutorRegistry, NodeResult, NodeRunPatch, PersistedRun, RunStore, WaitingOn, WorkflowEngine, WorkflowNotifier,
};
use orq_workflows_2::workflows::gates::state::GateRefusal;
use orq_workflows_gates_1::workflows::gates::host::{OpenPersonGateSpec, PersonGateResult};
use orq_workflows_nodes_1::workflows::nodes::gate::{GateExecutorOptions, create_gate_executor};
use rt::{Deferred, Error, Result};
use rt::abort::AbortSignal;
use rt::json::Value;
use rt::regex::Regex;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;
const USER: CallerPrincipal = CallerPrincipal::User;

/// A gate between a trigger and two branches: approve → Yes, reject → No.
fn gate_flow_with(config: Value, extra: Value, overrides: Value) -> Rc<Workflow> {
    let mut merged = json!({ "question": "Ship {{ trigger.input.v }}?" });
    rt::json::spread(merged.as_object_mut().unwrap(), &config);
    workflow(
        "w1",
        vec![t(), node_with("G", Gate, merged, extra), code_node("Yes"), code_node("No")],
        vec![edge("T", "G"), edge_on("G", "Yes", "choice:approve"), edge_on("G", "No", "choice:reject")],
        overrides,
    )
}
fn gate_flow(config: Value) -> Rc<Workflow> {
    gate_flow_with(config, json!({}), json!({}))
}

/// Engines over the same "disk": stop one, boot the next (a restart). Pushes are collected.
struct GateEnv {
    env: Env,
    pushed: Pushes,
}
fn env(workflows: Vec<Rc<Workflow>>) -> GateEnv {
    let mut env = Env::new(workflows, "id");
    let pushed = Pushes::default();
    env.0.notifier = Some(pushed.notifier());
    GateEnv { env, pushed }
}
impl GateEnv {
    fn boot(&self, executors: NodeExecutorRegistry) -> Harness {
        self.boot_with(executors, None)
    }
    fn boot_with(&self, executors: NodeExecutorRegistry, chat_api: Option<&ChatFake>) -> Harness {
        let mut merged = execs![scripted(Code, [])];
        merged.extend(executors);
        create_harness(HarnessOptions { executors: merged, chat_api: chat_api.map(|chat| chat.api.clone() as _), ..self.env.0.clone() })
    }
    fn pushes(&self) -> usize {
        self.pushed.0.borrow().len()
    }
    /// The run on disk.
    fn on_disk(&self, run_id: &str) -> PersistedRun {
        self.env.runs().runs.borrow()[run_id].clone()
    }
    async fn advance(&self, ms: i64) {
        self.env.clock.as_ref().unwrap().advance(ms).await;
    }
    fn jump(&self, ms: i64) {
        self.env.clock.as_ref().unwrap().jump(ms);
    }
}

async fn gates_of(h: &Harness, run_id: &str) -> Vec<Value> {
    h.seen(run_id).await["gates"].as_object().into_iter().flatten().map(|(_, gate)| gate.clone()).collect()
}
async fn only_gate(h: &Harness, run_id: &str) -> Value {
    let mut gates = gates_of(h, run_id).await;
    assert_eq!(gates.len(), 1, "one gate");
    gates.remove(0)
}
fn id_of(gate: &Value) -> String {
    text(&gate["gateId"])
}

/// The decision is refused, with a `GateRefusal`.
#[track_caller]
fn assert_refused(answer: Result<DecideWorkflowGateResponse>, code: &str, matches: Option<&Regex>) {
    let error = answer.expect_err("it was not refused");
    let error = error.downcast_ref::<GateRefusal>().unwrap_or_else(|| panic!("no GateRefusal: {}", error.message()));
    assert_eq!(error.code.as_str(), code, "{}", error.message);
    if let Some(matches) = matches {
        assert!(matches.test(&error.message), "{}", error.message);
    }
}
fn input(v: &str) -> Value {
    json!({ "input": { "v": v } })
}
/// The gate's wait on disk.
async fn gate_wait(h: &Harness, run_id: &str) -> Value {
    let wait = h.stored(run_id).await["blocks"]["G"]["waitingOn"].take();
    assert_eq!(wait["kind"], "gate");
    wait
}

// gate: the person decides

/// opening persists the record with the wait, before the push; the decision runs the chosen branch only
#[rt::test]
async fn opening_persists_the_record_with_the_wait_before_the_push() {
    let e = env(vec![gate_flow(json!({}))]);
    let code = scripted(Code, []);
    let h2 = e.boot(execs![code]);
    let run_id = h2.begin("w1", input("1.2")).await;
    flush().await;
    let persisted = h2.stored(&run_id).await;
    let block = &persisted["blocks"]["G"];
    assert_eq!(block["status"], "waiting");
    assert_eq!(block["waitingOn"]["kind"], "gate");
    let gate_id = text(&block["gateId"]);
    assert_eq!(block["waitingOn"]["gateId"], gate_id);
    let gate = &persisted["gates"][&gate_id];
    assert_eq!(gate["question"], "Ship 1.2?");
    assert_eq!(gate["phase"], "person");
    assert_eq!(gate["decider"], json!({ "kind": "human", "label": "you" }));
    assert_eq!(gate["phaseDeadlineAt"], later(&gate["openedAt"], 7 * DAY), "the 7-day maximum");
    assert_eq!(pluck(&gate["choices"], "id"), ["approve", "reject"]);
    assert_eq!(pluck(&gate["choices"], "comment"), ["none", "optional"]);
    assert_eq!(e.pushes(), 1, "the person is pushed once");
    assert_eq!(e.pushed.0.borrow()[0].gate_id, gate_id);
    assert_eq!(persisted["gateNotices"][&gate_id], gate["phaseStartedAt"]);
    // Summary counts and the parked state ride the events (published at most every 250 ms).
    e.advance(1_000).await;
    let updates = h2.published("workflowRun.updated");
    let summary = &updates.last().unwrap()["run"];
    assert_eq!(summary["pendingGates"], 1);
    assert_eq!(summary["pendingPersonGates"], 1);
    assert_eq!(summary["parked"], true);
    assert!(updates.iter().any(|payload| pluck(&payload["gates"], "gateId").contains(&json!(gate_id))));

    let decided = h2.decide(&run_id, &gate_id, json!({ "choice": "approve" })).await.unwrap();
    assert!(!decided.already_decided);
    let decided = js(&decided.decision);
    assert_eq!(decided["decidedBy"]["kind"], "human");
    assert_eq!(h2.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["Yes"]);
    let done = h2.stored(&run_id).await;
    assert_eq!(done["blocks"]["G"]["handle"], "choice:approve");
    let you = json!({ "kind": "human", "label": "you" });
    let output = json!({ "choice": "approve", "decidedBy": you, "decidedAt": decided["decidedAt"], "escalated": false });
    assert_eq!(done["blocks"]["G"]["output"], output);
    assert_eq!(done["blocks"]["No"]["status"], "skipped");
    assert_eq!(done.get("pendingGates"), None, "no gate waits any more");
    assert_eq!(done.get("parked"), None);
    // A later decision changes nothing (the run is over: read from disk).
    let late = h2.decide(&run_id, &gate_id, json!({ "choice": "reject" })).await.unwrap();
    assert!(late.already_decided);
    assert_eq!(js(&late.decision)["choice"], "approve");
}

/// Not in TS: a run's keys stand in its record where the engine sets them (TS's own, for this run).
#[rt::test]
async fn a_runs_keys_stand_in_the_order_the_engine_sets_them() {
    let nodes = vec![t(), code_node("Fix"), node_with("G", Gate, json!({ "question": "Ok?" }), json!({})), code_node("Yes")];
    let back = loop_edge("G", "Fix", "choice:reject", 1, WorkflowLoopSessionMode::Continue);
    let edges = vec![edge("T", "Fix"), edge("Fix", "G"), edge_on("G", "Yes", "choice:approve"), back];
    let e = env(vec![workflow("w1", nodes, edges, json!({}))]);
    let mut h = e.boot(execs![]);
    let run_id = h.begin("w1", json!({ "input": {} })).await;
    let settled = async || {
        flush().await;
        e.advance(1_000).await;
        flush().await;
        let keys = e.on_disk(&run_id).keys_in_order().join(",");
        let first = "version,id,workflowId,workflowName,status,trigger,test,queuedAt,definition,triggerPayload,blocks,takenEdges,deadEdges,depth,";
        keys.strip_prefix(first).unwrap_or(&keys).to_owned()
    };
    let decide = async |h: &Harness, choice: &str| {
        let gate = gates_of(h, &run_id).await.into_iter().find(|gate| gate.get("decision").is_none()).unwrap();
        h.decide(&run_id, &id_of(&gate), json!({ "choice": choice })).await.unwrap();
    };
    let opened = "startedBy,startedAt,projectPath,current,parked,parkedSince,gates,pendingGates,pendingPersonGates,gateNotices";
    assert_eq!(settled().await, opened);
    decide(&h, "reject").await;
    let looped = "startedBy,startedAt,projectPath,gates,gateNotices,loopCounters,parkedMs";
    let waits = "current,parked,parkedSince,pendingGates,pendingPersonGates";
    assert_eq!(settled().await, format!("{looped},{waits}"));
    h.engine.stop().await.unwrap();
    h = e.boot(execs![]);
    h.engine.resume().await.unwrap();
    assert_eq!(settled().await, format!("{looped},{waits}"), "restarted");
    decide(&h, "reject").await;
    assert_eq!(settled().await, format!("{looped},{waits}"), "at the loop's limit");
    decide(&h, "allow").await;
    assert_eq!(settled().await, format!("{looped},loopLimits,{waits}"));
    decide(&h, "approve").await;
    assert_eq!(settled().await, format!("{looped},loopLimits,finalOutputNodeId,finalOutput,endedAt,durationMs"));
}

/// the first decision wins: two at once, the second answers alreadyDecided; an external client decides as the person
#[rt::test]
async fn the_first_decision_wins() {
    let e = env(vec![gate_flow(json!({}))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    let external = CallerPrincipal::External { credential_id: Some("cred_x".into()) };
    let first = h.deciding(&run_id, &gate, json!({ "choice": "reject", "comment": " not now " }), external);
    let second = h.deciding(&run_id, &gate, json!({ "choice": "approve" }), USER);
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    assert!(!first.already_decided);
    let decision = js(&first.decision);
    assert_eq!(decision["decidedBy"], json!({ "kind": "external", "label": "you (MCP client)" }));
    assert_eq!(decision["comment"], "not now");
    assert!(second.already_decided);
    assert_eq!(js(&second.decision)["choice"], "reject");
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(h.stored(&run_id).await["blocks"]["No"]["status"], "succeeded");
}

/// a choice that needs a comment refuses a decision without one; an unknown choice lists the allowed ids; escalate is not the person's
#[rt::test]
async fn a_choice_that_needs_a_comment() {
    let choices = json!([{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": "Reject", "comment": "required" }]);
    let e = env(vec![gate_flow(json!({ "choices": choices }))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    assert_refused(h.decide(&run_id, &gate, json!({ "choice": "reject" })).await, "INVALID_REQUEST", Some(rt::re!("needs a comment")));
    assert_refused(h.decide(&run_id, &gate, json!({ "choice": "maybe" })).await, "INVALID_REQUEST", Some(rt::re!("one of: approve, reject")));
    let escalate = json!({ "escalate": true, "comment": "x" });
    assert_refused(h.decide(&run_id, &gate, escalate).await, "INVALID_REQUEST", Some(rt::re!("agent decider")));
    assert_refused(h.decide(&run_id, "nope", json!({ "choice": "approve" })).await, "GATE_NOT_FOUND", None);
    // An in-chat agent is never the decider of a person's gate.
    let by_agent = h.decide_as(&run_id, &gate, json!({ "choice": "approve", "comment": "ok" }), &agent_principal("chat-x")).await;
    assert_refused(by_agent, "GATE_NOT_DECIDER", Some(rt::re!(r"^This chat is not assigned to decide this gate\.")));
    let done = h.decide(&run_id, &gate, json!({ "choice": "reject", "comment": "broken" })).await.unwrap();
    assert_eq!(js(&done.decision)["comment"], "broken");
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

/// the person phase's timeout takes its choice (decidedBy timeout), counted from the phase start
#[rt::test]
async fn the_person_phases_timeout_takes_its_choice() {
    let e = env(vec![gate_flow(json!({ "timeout": { "minutes": 30, "then": { "kind": "choice", "choice": "reject" } } }))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    e.advance(29 * MIN).await;
    assert_eq!(only_gate(&h, &run_id).await.get("decision"), None);
    e.advance(MIN).await;
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    let run = h.stored(&run_id).await;
    assert_eq!(run["blocks"]["G"]["handle"], "choice:reject");
    assert_eq!(run["blocks"]["G"]["output"]["decidedBy"]["kind"], "timeout");
}

/// timeout fail expires the gate (gate_expired) and the block's retry never runs it again
#[rt::test]
async fn timeout_fail_expires_the_gate() {
    let timeout = json!({ "timeout": { "minutes": 10, "then": { "kind": "fail" } } });
    let e = env(vec![gate_flow_with(timeout, json!({ "retry": { "maxTries": 3, "delaySeconds": 1 } }), json!({}))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    e.advance(10 * MIN).await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let run = h.stored(&run_id).await;
    assert_eq!(run["blocks"]["G"]["error"]["kind"], "gate_expired");
    assert_eq!(run["blocks"]["G"]["attempt"], 1, "never retried");
    let gate = only_gate(&h, &run_id).await;
    assert_eq!(gate["expired"], true);
    assert_refused(h.decide(&run_id, &id_of(&gate), json!({ "choice": "approve" })).await, "RUN_NOT_ACTIVE", None);
}

/// without a timeout the person has 7 days, then gate_expired
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "7 days are 8 million turns of the event loop, over 15 minutes on GitHub's Intel Macs")]
async fn without_a_timeout_the_person_has_7_days() {
    let e = env(vec![gate_flow(json!({}))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    e.advance(7 * DAY - MIN).await;
    assert_eq!(h.stored(&run_id).await["status"], "running");
    e.advance(MIN).await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    assert_eq!(h.stored(&run_id).await["blocks"]["G"]["error"]["kind"], "gate_expired");
}

/// a restart while the person decides: the gate resumes, the push is not repeated, and the decision continues the run
#[rt::test]
async fn a_restart_while_the_person_decides() {
    let e = env(vec![gate_flow(json!({}))]);
    let first = e.boot(execs![]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    let gate = only_gate(&first, &run_id).await;
    assert_eq!(e.pushes(), 1);
    first.engine.stop().await.unwrap();
    e.jump(3 * 60 * MIN);

    let code = scripted(Code, []);
    let second = e.boot(execs![code]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(e.pushes(), 1, "the same phase is never pushed twice");
    assert_eq!(only_gate(&second, &run_id).await["phaseDeadlineAt"], gate["phaseDeadlineAt"], "the deadline is the persisted one");
    second.decide(&run_id, &id_of(&gate), json!({ "choice": "approve" })).await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["Yes"]);
}

/// a restart after the person deadline passed while the daemon was down applies the timeout at once
#[rt::test]
async fn a_restart_after_the_person_deadline_passed() {
    let e = env(vec![gate_flow(json!({ "timeout": { "minutes": 30, "then": { "kind": "choice", "choice": "approve" } } }))]);
    let first = e.boot(execs![]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    first.engine.stop().await.unwrap();
    e.jump(45 * MIN);
    let second = e.boot(execs![]);
    second.engine.resume().await.unwrap();
    e.advance(0).await;
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(second.stored(&run_id).await["blocks"]["G"]["handle"], "choice:approve");
}

/// a decision persisted just before a stop is the one the restarted engine continues with
#[rt::test]
async fn a_decision_persisted_just_before_a_stop() {
    let e = env(vec![gate_flow(json!({}))]);
    let first = e.boot(execs![]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&first, &run_id).await);
    let deciding = first.deciding(&run_id, &gate, json!({ "choice": "reject" }), USER);
    first.engine.stop().await.unwrap();
    deciding.await.unwrap();
    let stored = js(&e.on_disk(&run_id));
    assert_eq!(stored["gates"][&gate]["decision"]["choice"], "reject", "on disk before the run moved on");
    let second = e.boot(execs![]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(second.stored(&run_id).await["blocks"]["No"]["status"], "succeeded");
}

/// a decision made while the push is being recorded is never missed
#[rt::test]
async fn a_decision_made_while_the_push_is_being_recorded() {
    /// The push's save waits while the person decides.
    struct Holds(Hold);
    impl WorkflowNotifier for Holds {
        fn run_finished(&self, _run: &WorkflowRunSummary, _workflow: &Workflow) {}
        fn gate_waiting(&self, _gate: &WorkflowGateState, _workflow: &Workflow) {
            self.0.hold();
        }
    }
    let held = Hold::default();
    let mut env = Env::new(vec![gate_flow(json!({}))], "id");
    env.0.notifier = Some(Rc::new(Holds(held.clone())));
    held.hold_saves(&env.runs());
    let h = env.boot(execs![scripted(Code, [])]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    assert!(held.held(), "the push's save is held");
    let gate = gate_id_of(&h, &run_id).await;
    let deciding = h.deciding(&run_id, &gate, json!({ "choice": "approve" }), USER);
    flush().await;
    held.release();
    deciding.await.unwrap();
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

/// a decision that cannot be saved is refused, and the gate waits on until one is
#[rt::test]
async fn a_decision_that_cannot_be_saved_is_refused() {
    let e = env(vec![gate_flow(json!({}))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    h.run_store.on_save.set(|_| async { Err(Error::new("ENOSPC: no space left on device")) });
    let message = rt::re!(r"^The decision could not be saved \(ENOSPC: no space left on device\); send it again\.$");
    let decisions = ["approve", "reject"].map(|choice| h.deciding(&run_id, &gate, json!({ "choice": choice }), USER));
    for decision in decisions {
        assert_refused(decision.await, "WORKFLOWS_UNAVAILABLE", Some(message));
    }
    assert_eq!(only_gate(&h, &run_id).await.get("decision"), None);
    assert_eq!(h.seen(&run_id).await["pendingGates"], 1);
    h.run_store.on_save.clear();
    assert!(!h.decide(&run_id, &gate, json!({ "choice": "reject" })).await.unwrap().already_decided);
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(h.stored(&run_id).await["blocks"]["No"]["status"], "succeeded");
}

/// a decision that was saved stands when the run's next save fails
#[rt::test]
async fn a_saved_decision_stands_when_the_next_save_fails() {
    let mut flow = (*gate_flow(json!({}))).clone();
    flow.nodes.push(code_node("Busy"));
    flow.edges.push(edge("T", "Busy"));
    let e = env(vec![Rc::new(flow)]);
    let busy = controlled_executor(Code);
    let h = e.boot(execs![busy.clone()]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    let (written, saves) = (Deferred::<()>::new(), Rc::new(Cell::new(0)));
    let held = written.promise();
    h.run_store.on_save.set(move |_| {
        saves.set(saves.get() + 1);
        let (save, held) = (saves.get(), held.clone());
        async move {
            if save == 1 {
                held.await;
            }
            if save == 2 { Err(Error::new("ENOSPC: no space left on device")) } else { Ok(None) }
        }
    });
    let deciding = h.deciding(&run_id, &gate, json!({ "choice": "reject" }), USER);
    flush().await;
    // Another block's progress, while the decision is being written: the next save's.
    let ctx = busy.calls.borrow()[0].ctx.clone();
    ctx.update(NodeRunPatch { activity: Some("working".into()), ..Default::default() });
    written.resolve(());
    assert!(!deciding.await.unwrap().already_decided);
    assert_eq!(only_gate(&h, &run_id).await["decision"]["choice"], "reject");
}

/// a secret a filter changed is redacted in the run that renders it, after a restart too
#[rt::test]
async fn a_filtered_secret_is_redacted_in_the_run_that_renders_it() {
    let nodes = vec![
        t(),
        node("S", Shell, json!({ "env": [{ "name": "K", "value": "{{ secrets.KEY | lower }}" }] })),
        node("G", Gate, json!({ "question": "Use {{ secrets.KEY | upper }}?" })),
        code_node("Yes"),
        code_node("No"),
    ];
    let edges = vec![edge("T", "S"), edge("S", "G"), edge_on("G", "Yes", "choice:approve"), edge_on("G", "No", "choice:reject")];
    let e = env(vec![workflow("w1", nodes, edges, json!({}))]);
    let first = e.boot(execs![scripted(Shell, [("S", answers(|ctx| {
        let value = &ctx.config::<ShellBlockConfig>().unwrap().env[0].value;
        NodeResult::succeeded(json!({ "stdout": ctx.render(value).text }))
    }))])]);
    first.secrets.set("KEY", "S3cret-Key", None).await.unwrap();
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let gate = only_gate(&first, &run_id).await;
    assert_eq!(gate["question"], "Use «secret:KEY | upper»?");
    assert_eq!(first.stored(&run_id).await["blocks"]["S"]["output"], json!({ "stdout": "«secret:KEY | lower»" }));
    first.engine.stop().await.unwrap();
    let second = e.boot(execs![]);
    second.engine.resume().await.unwrap();
    second.decide(&run_id, &id_of(&gate), json!({ "choice": "reject", "comment": "S3CRET-KEY is old" })).await.unwrap();
    second.ended(&run_id).await;
    assert_eq!(only_gate(&second, &run_id).await["decision"]["comment"], "«secret:KEY | upper» is old");
}

/// a deadline whose choice cannot be saved fails the block
#[rt::test]
async fn a_deadline_whose_choice_cannot_be_saved() {
    let e = env(vec![gate_flow(json!({ "timeout": { "minutes": 30, "then": { "kind": "choice", "choice": "approve" } } }))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    h.run_store.on_save.set(|run: PersistedRun| async move {
        let decided = run.gates.iter().flat_map(|gates| gates.values()).any(|gate| gate.decision.is_some());
        if decided { Err(Error::new("ENOSPC")) } else { Ok(None) }
    });
    e.advance(30 * MIN).await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let run = h.stored(&run_id).await;
    assert_eq!(run["blocks"]["G"]["error"]["message"], "The block's progress could not be saved: ENOSPC");
    let gate = only_gate(&h, &run_id).await;
    assert_eq!((&gate["cancelled"], gate.get("decision"), run.get("pendingGates")), (&json!(true), None, None));
}

/// cancelling the run cancels the gate
#[rt::test]
async fn cancelling_the_run_cancels_the_gate() {
    let e = env(vec![gate_flow(json!({}))]);
    let h = e.boot(execs![]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    h.cancel(&run_id).await;
    assert_eq!(h.ended(&run_id).await["status"], "cancelled");
    let run = h.stored(&run_id).await;
    assert_eq!(run["gates"][&gate]["cancelled"], true);
    assert_eq!(run.get("pendingGates"), None);
    assert_refused(h.decide(&run_id, &gate, json!({ "choice": "approve" })).await, "RUN_NOT_ACTIVE", None);
    let cancelled = |payload: &Value| pluck(&payload["gates"], "cancelled").contains(&json!(true));
    assert!(h.published("workflowRun.updated").iter().any(cancelled));
}

// gate: the record and its wait reach disk together

/// Waiting Gate-block gates no block (nor a loop's interrupted pass) waits on.
fn orphan_gates(run: &PersistedRun) -> Vec<String> {
    let mut referenced = HashSet::new();
    let gate_of = |wait: &Option<WaitingOn>| wait.as_ref().and_then(WaitingOn::as_gate).map(|gate| gate.gate_id.clone());
    for block in run.blocks.values() {
        referenced.extend(gate_of(&block.waiting_on));
        referenced.extend(block.passes.iter().flatten().filter_map(|pass| gate_of(&pass.interrupted_from)));
    }
    let gates = run.gates.iter().flat_map(|gates| gates.values());
    let waiting = |gate: &&WorkflowGateState| {
        gate.source == WorkflowGateSource::Gate && gate.decision.is_none() && gate.cancelled != Some(true) && gate.expired != Some(true)
    };
    gates.filter(waiting).filter(|gate| !referenced.contains(&gate.gate_id)).map(|gate| gate.gate_id.clone()).collect()
}

/// T → C → G over a store that records every snapshot (and whose saves can be held), where C holds `currentBranch`, the await before an executor
/// starts: G's executor starts once every earlier save has landed.
struct Held {
    e: GateEnv,
    code: Rc<ScriptedExecutor>,
    branch: Hold,
    saves: Hold,
    saved: Rc<RefCell<Vec<PersistedRun>>>,
}
fn held_flow() -> Held {
    let flow = workflow(
        "w1",
        vec![t(), code_node("C"), node("G", Gate, json!({ "question": "Ship?" })), code_node("Yes"), code_node("No")],
        vec![edge("T", "C"), edge("C", "G"), edge_on("G", "Yes", "choice:approve"), edge_on("G", "No", "choice:reject")],
        None,
    );
    let e = env(vec![flow]);
    let (branch, saves, saved) = (Hold::default(), Hold::default(), Rc::<RefCell<Vec<PersistedRun>>>::default());
    let arms = branch.clone();
    let holds = move |_: &_| {
        arms.hold();
        ok(1)
    };
    let code = scripted(Code, [("C", answers(holds))]);
    let waits = branch.clone();
    e.env.projects.as_ref().unwrap().on_current_branch.set(move |_| {
        let waits = waits.clone();
        async move {
            waits.passed().await;
            Ok(None)
        }
    });
    let (held, records) = (saves.clone(), saved.clone());
    e.env.runs().on_save.set(move |run| {
        records.borrow_mut().push(run);
        let held = held.clone();
        async move {
            held.passed().await;
            Ok(None)
        }
    });
    Held { e, code, branch, saves, saved }
}

/// no save holds a waiting gate its block does not wait on
#[rt::test]
async fn no_save_holds_a_waiting_gate_its_block_does_not_wait_on() {
    let Held { e, code, branch, saved, .. } = held_flow();
    let h = e.boot(execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(h.seen(&run_id).await["blocks"]["G"]["status"], "running", "G waits on currentBranch");
    branch.release();
    flush().await;
    assert!(saved.borrow().iter().any(|run| run.gates.as_ref().is_some_and(|gates| !gates.is_empty())), "the gate was saved");
    for run in &*saved.borrow() {
        assert!(orphan_gates(run).is_empty(), "a gate record never reaches disk before its WaitingOn");
    }
    h.cancel(&run_id).await;
}

/// a stop while a gate block starts leaves no orphan gate: the restarted engine asks once
#[rt::test]
async fn a_stop_while_a_gate_block_starts_leaves_no_orphan_gate() {
    let Held { e, code, branch, saves, .. } = held_flow();
    let first = e.boot(execs![code]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(first.seen(&run_id).await["blocks"]["G"]["status"], "running", "G waits on currentBranch");
    // The stop's last save is in flight while G's executor goes on to open its gate.
    saves.hold();
    let stopping = first.engine.clone();
    let stopping = rt::spawn(async move { stopping.stop().await });
    flush().await;
    branch.release();
    flush().await;
    saves.release();
    stopping.await.unwrap();
    assert!(orphan_gates(&e.on_disk(&run_id)).is_empty(), "no gate record without its wait on disk");

    let second = e.boot(execs![]);
    second.engine.resume().await.unwrap();
    flush().await;
    let gates = gates_of(&second, &run_id).await;
    let asking = gates.iter().filter(|gate| gate.get("decision").is_none() && gate["cancelled"] != true).count();
    assert_eq!(asking, 1, "one gate asks");
    e.advance(1_000).await;
    assert_eq!(second.seen(&run_id).await["pendingGates"], 1);
    second.cancel(&run_id).await;
}

/// a waiting gate on disk no block waits on (an older daemon's crash) is cancelled on resume
#[rt::test]
async fn an_orphan_gate_on_disk_is_cancelled_on_resume() {
    let e = env(vec![gate_flow(json!({}))]);
    let first = e.boot(execs![]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    let real = only_gate(&first, &run_id).await;
    first.engine.stop().await.unwrap();
    rewrite_json(&e.env.runs(), &run_id, |stored| {
        let mut orphan = real.clone();
        orphan["gateId"] = "orphan".into();
        stored["gates"]["orphan"] = orphan;
        stored["pendingGates"] = 2.into();
        stored["pendingPersonGates"] = 2.into();
    });

    let code = scripted(Code, []);
    let second = e.boot(execs![code]);
    second.engine.resume().await.unwrap();
    flush().await;
    let run = second.seen(&run_id).await;
    assert_eq!(run["gates"]["orphan"]["cancelled"], true, "the orphan is cancelled");
    assert_eq!(run["pendingGates"], 1);
    assert_eq!(run["pendingPersonGates"], 1);
    assert_refused(second.decide(&run_id, "orphan", json!({ "choice": "reject" })).await, "RUN_NOT_ACTIVE", None);
    second.decide(&run_id, &id_of(&real), json!({ "choice": "approve" })).await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["Yes"]);
}

// gate: disabled, pinned, retried and test runs

/// a disabled gate asks nobody and takes its first choice
#[rt::test]
async fn a_disabled_gate_takes_its_first_choice() {
    let e = env(vec![gate_flow_with(json!({}), json!({ "disabled": true }), json!({}))]);
    let code = scripted(Code, []);
    let h = e.boot(execs![code]);
    let run_id = h.begin("w1", input("1")).await;
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["Yes"]);
    assert_eq!(h.stored(&run_id).await["blocks"]["G"]["handle"], "choice:approve");
    assert_eq!(e.pushes(), 0);
    assert_eq!(gates_of(&h, &run_id).await.len(), 0);
}

/// a pinned gate takes the choice its pin names in a test run
#[rt::test]
async fn a_pinned_gate_takes_the_choice_its_pin_names() {
    let e = env(vec![gate_flow_with(json!({}), json!({}), json!({ "pinned": { "G": { "choice": "reject" } } }))]);
    let code = scripted(Code, []);
    let h = e.boot(execs![code]);
    let run_id = h.begin("w1", json!({ "input": { "v": "1" }, "test": true, "usePinned": true })).await;
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["No"]);
    let block = h.stored(&run_id).await["blocks"]["G"].take();
    assert_eq!(block["handle"], "choice:reject");
    assert_eq!(block["pinned"], true);
}

/// a retry asks the gate again: its decision is never reused
#[rt::test]
async fn a_retry_asks_the_gate_again() {
    let e = env(vec![gate_flow(json!({}))]);
    let h = e.boot(execs![scripted(Code, [("Yes", answers(|_| boom("boom")))])]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    h.decide(&run_id, &gate, json!({ "choice": "approve" })).await.unwrap();
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let retry = h.begin("w1", json!({ "retryOf": run_id })).await;
    flush().await;
    let run = h.stored(&retry).await;
    assert_eq!(run["blocks"]["T"]["status"], "succeeded", "the trigger is reused");
    assert_eq!(run["blocks"]["G"]["status"], "waiting", "the gate asks again");
    assert_eq!(sorted_keys(&run["gates"]).len(), 1);
    h.cancel(&retry).await;
}

fn chain() -> Value {
    json!([{ "agent": "claude", "model": "opus" }])
}
/// The Gate executor, whose reviewer runs on `agent`.
fn gate_with(agent: &Rc<ControlledExecutor>) -> Rc<dyn NodeExecutor> {
    create_gate_executor(GateExecutorOptions { agent: Some(agent.clone()) })
}

/// a test run's gate is the person's in the editor: no agent, no launcher, no push
#[rt::test]
async fn a_test_runs_gate_is_the_persons() {
    let decider = json!({ "kind": "agent", "prompt": { "kind": "text", "text": "Review" }, "chain": chain() });
    let e = env(vec![gate_flow(json!({ "decider": decider }))]);
    let agent = controlled_executor(Agent);
    let h = e.boot(execs![gate_with(&agent)]);
    let run_id = h.begin("w1", json!({ "input": { "v": "1" }, "test": true })).await;
    flush().await;
    let gate = only_gate(&h, &run_id).await;
    assert_eq!(gate["test"], true);
    assert_eq!(gate["phase"], "person");
    assert_eq!(gate["decider"]["label"], "you");
    assert_eq!(agent.count(), 0, "no reviewer agent");
    assert_eq!(e.pushes(), 0, "no push");
    e.advance(1_000).await;
    let summary = h.published("workflowRun.updated").pop().unwrap()["run"].take();
    assert_eq!(summary["pendingGates"], 1);
    assert_eq!(summary.get("pendingPersonGates"), None, "no attention row for a test gate");
    h.decide(&run_id, &id_of(&gate), json!({ "choice": "approve" })).await.unwrap();
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

// The launcher

struct ChatFake {
    api: Rc<FakeDaemonApi>,
    turns: Rc<RefCell<Vec<Value>>>,
    /// What the next turn posts answer.
    answers: Rc<RefCell<VecDeque<DaemonResponse>>>,
}
impl ChatFake {
    fn answer(&self, status: i64, body: Value) {
        self.answers.borrow_mut().push_back(DaemonResponse { status, body });
    }
    fn turns(&self) -> Vec<Value> {
        self.turns.borrow().clone()
    }
}
fn launcher_chat(exists: bool) -> ChatFake {
    let fake = ChatFake { api: FakeDaemonApi::new(), turns: Rc::default(), answers: Rc::default() };
    let mut chat = chat_summary();
    chat.id = "chat-1".into();
    chat.title = "Lead".into();
    let sessions = if exists { json!([js(&chat)]) } else { json!([]) };
    fake.api.on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: sessions });
    let thread = json!({ "kind": "snapshot", "thread": js(&snapshot()) });
    fake.api.on(DaemonMethod::Get, &agent_chat_routes::thread("chat-1"), DaemonResponse { status: 200, body: thread });
    let (turns, answers) = (fake.turns.clone(), fake.answers.clone());
    fake.api.on_fn(DaemonMethod::Post, &agent_chat_command_path("chat-1", AgentChatCommandName::Turn), move |call| {
        turns.borrow_mut().push(call.body.clone().unwrap_or_default());
        Ok(answers.borrow_mut().pop_front().unwrap_or_else(|| DaemonResponse { status: 200, body: json!({ "seq": 1 }) }))
    });
    fake
}
fn launcher(config: Value) -> Rc<Workflow> {
    let mut decider = json!({ "kind": "launcher" });
    rt::json::spread(decider.as_object_mut().unwrap(), &config);
    gate_flow(json!({ "decider": decider }))
}

// gate: the launching chat decides

/// the run records startedBy; the gate queues one message (ifIdle, persisted command id) and only that chat may decide, with a comment
#[rt::test]
async fn the_gate_queues_one_message_and_only_that_chat_may_decide() {
    let e = env(vec![launcher(json!({ "maxMinutes": 20 }))]);
    let chat = launcher_chat(true);
    let code = scripted(Code, []);
    let h = e.boot_with(execs![code], Some(&chat));
    let run_id = h.begin_as("w1", input("2"), thread("chat-1")).await;
    flush().await;
    let run = h.stored(&run_id).await;
    assert_eq!(run["startedBy"], json!({ "kind": "thread", "sessionId": "chat-1" }));
    let gate = only_gate(&h, &run_id).await;
    let gate_id = id_of(&gate);
    assert_eq!(gate["phase"], "agent");
    let lead = json!({ "kind": "launcher", "label": "the launching chat “Lead”", "sessionId": "chat-1" });
    assert_eq!(gate["decider"], lead);
    assert_eq!(gate["phaseDeadlineAt"], later(&gate["openedAt"], 20 * MIN));
    assert_eq!(e.pushes(), 0, "the person is not pushed while the launcher decides");
    assert_eq!(chat.turns().len(), 1);
    let turn = chat.turns().remove(0);
    assert_eq!(turn["ifIdle"], true, "a queued turn, never a steer");
    assert!(has(&turn["input"], "decide_workflow_gate {\"runId\": \""), "{}", turn["input"]);
    assert!(has(&turn["input"], &gate_id) && has(&turn["input"], "Ship 2?"));
    let waiting = gate_wait(&h, &run_id).await;
    assert!(turn["commandId"].is_string());
    assert_eq!(waiting["launcher"]["commandId"], turn["commandId"], "the command id was persisted");

    let approve = json!({ "choice": "approve", "comment": "ok" });
    let other = h.decide_as(&run_id, &gate_id, approve, &agent_principal("chat-2")).await;
    assert_refused(other, "GATE_NOT_DECIDER", Some(rt::re!(r"^This chat is not assigned to decide this gate\.[^“]*$")));
    let bare = h.decide_as(&run_id, &gate_id, json!({ "choice": "approve" }), &agent_principal("chat-1")).await;
    assert_refused(bare, "INVALID_REQUEST", Some(rt::re!("explain")));
    let approve = json!({ "choice": "approve", "comment": "tests pass" });
    let decided = h.decide_as(&run_id, &gate_id, approve, &agent_principal("chat-1")).await.unwrap();
    assert_eq!(js(&decided.decision)["decidedBy"], lead);
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["Yes"]);
}

/// a busy chat gets the message at its next idle point, under the same command id
#[rt::test]
async fn a_busy_chat_gets_the_message_at_its_next_idle_point() {
    let e = env(vec![launcher(json!({}))]);
    let chat = launcher_chat(true);
    chat.answer(409, json!({ "error": { "code": "TURN_NOT_IDLE", "message": "busy" } }));
    let h = e.boot_with(execs![], Some(&chat));
    let run_id = h.begin_as("w1", input("1"), thread("chat-1")).await;
    flush().await;
    e.advance(0).await;
    let turns = chat.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["commandId"], turns[1]["commandId"]);
    assert_eq!(gate_wait(&h, &run_id).await["launcher"]["delivered"], true);
    h.cancel(&run_id).await;
}

/// a restart before the message went out re-posts it under the persisted id; after delivery it is never sent again
#[rt::test]
async fn a_restart_re_posts_the_message_under_the_persisted_id() {
    let e = env(vec![launcher(json!({}))]);
    let down = launcher_chat(true);
    for _ in 0..4 {
        down.answer(503, json!({ "code": "HOST_UNAVAILABLE", "message": "down" }));
    }
    let first = e.boot_with(execs![], Some(&down));
    let run_id = first.begin_as("w1", input("1"), thread("chat-1")).await;
    flush().await;
    let command_id = down.turns()[0]["commandId"].clone();
    first.engine.stop().await.unwrap();

    let up = launcher_chat(true);
    let second = e.boot_with(execs![], Some(&up));
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(up.turns().len(), 1);
    assert_eq!(up.turns()[0]["commandId"], command_id, "the same id: the host's receipt dedupes it");
    second.engine.stop().await.unwrap();

    let again = launcher_chat(true);
    let third = e.boot_with(execs![], Some(&again));
    third.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(again.turns().len(), 0, "delivered: never sent twice");
    let gate = only_gate(&third, &run_id).await;
    assert_eq!(gate["phase"], "agent");
    let reject = json!({ "choice": "reject", "comment": "no" });
    third.decide_as(&run_id, &id_of(&gate), reject, &agent_principal("chat-1")).await.unwrap();
    assert_eq!(third.ended(&run_id).await["status"], "succeeded");
}

/// the launcher not deciding within maxMinutes escalates to the person (push, escalated); the launcher may no longer decide
#[rt::test]
async fn the_launcher_not_deciding_in_time_escalates() {
    let decider = json!({ "kind": "launcher", "maxMinutes": 10 });
    let e = env(vec![gate_flow(json!({ "decider": decider, "timeout": { "minutes": 60, "then": { "kind": "fail" } } }))]);
    let chat = launcher_chat(true);
    let h = e.boot_with(execs![], Some(&chat));
    let run_id = h.begin_as("w1", input("1"), thread("chat-1")).await;
    flush().await;
    e.advance(10 * MIN).await;
    let gate = only_gate(&h, &run_id).await;
    assert_eq!(gate["phase"], "person");
    assert_eq!(gate["escalated"], true);
    assert!(has(&gate["escalationReason"], "did not decide within 10 min"), "{}", gate["escalationReason"]);
    let deadline = later(&gate["phaseStartedAt"], 60 * MIN);
    assert_eq!(gate["phaseDeadlineAt"], deadline, "the timeout counts from the person phase's start");
    assert_eq!(e.pushes(), 1);
    assert!(e.pushed.0.borrow()[0].escalated);
    let late = h.decide_as(&run_id, &id_of(&gate), json!({ "choice": "approve", "comment": "late" }), &agent_principal("chat-1")).await;
    assert_refused(late, "GATE_NOT_DECIDER", Some(rt::re!("handed to the person")));
    // The agent phase never applied `timeout`: it fails only an hour after the escalation.
    e.advance(59 * MIN).await;
    assert_eq!(h.stored(&run_id).await["status"], "running");
    e.advance(MIN).await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
}

/// the launcher escalates itself (comment required); a run not started by a chat asks the person at once
#[rt::test]
async fn the_launcher_escalates_itself() {
    let e = env(vec![launcher(json!({}))]);
    let chat = launcher_chat(true);
    let h = e.boot_with(execs![], Some(&chat));
    let run_id = h.begin_as("w1", input("1"), thread("chat-1")).await;
    flush().await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    let bare = h.decide_as(&run_id, &gate, json!({ "escalate": true }), &agent_principal("chat-1")).await;
    assert_refused(bare, "INVALID_REQUEST", Some(rt::re!("why")));
    let hands_over = json!({ "escalate": true, "comment": "needs a human" });
    h.run_store.on_save.set(|_| async { Err(Error::new("ENOSPC")) });
    let unsaved = h.decide_as(&run_id, &gate, hands_over.clone(), &agent_principal("chat-1")).await;
    assert_refused(unsaved, "WORKFLOWS_UNAVAILABLE", Some(rt::re!(r"^The escalation could not be saved \(ENOSPC\)")));
    h.run_store.on_save.clear();
    assert_eq!(only_gate(&h, &run_id).await["phase"], "agent", "an escalation that was not saved is undone");
    let escalated = h.decide_as(&run_id, &gate, hands_over, &agent_principal("chat-1")).await.unwrap();
    assert!(!escalated.already_decided);
    assert_eq!(escalated.decision, None);
    let handed = js(&escalated.gate);
    assert_eq!(handed["phase"], "person");
    assert!(has(&handed["escalationReason"], "needs a human"));
    assert_eq!(e.pushes(), 1);
    h.cancel(&run_id).await;
    h.ended(&run_id).await;

    let gui = h.begin("w1", input("2")).await;
    flush().await;
    let direct = only_gate(&h, &gui).await;
    assert_eq!(direct["phase"], "person");
    assert_eq!(direct["escalated"], false);
    let stored = h.stored(&gui).await;
    assert_eq!(stored["startedBy"], json!({ "kind": "human" }));
    let warnings = stored["blocks"]["G"]["warnings"].as_array().expect("warnings");
    assert!(warnings.iter().any(|warning| has(warning, "No chat started this run")));
    h.cancel(&gui).await;
}

/// a launcher chat that is gone asks the person; one closed while asked escalates
#[rt::test]
async fn a_launcher_chat_that_is_gone_asks_the_person() {
    let e = env(vec![launcher(json!({}))]);
    let gone = launcher_chat(false);
    let h = e.boot_with(execs![], Some(&gone));
    let run_id = h.begin_as("w1", input("1"), thread("chat-1")).await;
    flush().await;
    assert_eq!(only_gate(&h, &run_id).await["phase"], "person");
    assert_eq!(gone.turns().len(), 0);
    h.cancel(&run_id).await;

    let closing = launcher_chat(true);
    closing.answer(404, json!({ "error": { "code": "SESSION_NOT_FOUND", "message": "gone" } }));
    let h2 = e.boot_with(execs![], Some(&closing));
    let second = h2.begin_as("w1", input("1"), thread("chat-1")).await;
    flush().await;
    let gate = only_gate(&h2, &second).await;
    assert_eq!(gate["phase"], "person");
    assert!(has(&gate["escalationReason"], "closed"), "{}", gate["escalationReason"]);
    h2.cancel(&second).await;
}

/// a sub-workflow's gate asks the top-level run's launcher; the parent counts it and is parked
#[rt::test]
async fn a_sub_workflows_gate_asks_the_top_level_runs_launcher() {
    let gate = node("G", Gate, json!({ "question": "Child?", "decider": { "kind": "launcher" } }));
    let child = workflow("child", vec![t(), gate], vec![edge("T", "G")], json!({ "name": "Child" }));
    let sub = node("Sub", WorkflowNodeType::Workflow, json!({ "workflowId": "child" }));
    let parent = workflow("parent", vec![t(), sub], vec![edge("T", "Sub")], json!({ "name": "Parent" }));
    let e = env(vec![parent, child]);
    let chat = launcher_chat(true);
    let h = e.boot_with(execs![], Some(&chat));
    let run_id = h.begin_as("parent", json!({}), thread("chat-1")).await;
    flush().await;
    let parent_run = h.stored(&run_id).await;
    let child_id = text(&parent_run["blocks"]["Sub"]["childRunId"]);
    let child_run = h.stored(&child_id).await;
    assert_eq!(child_run["startedBy"], json!({ "kind": "thread", "sessionId": "chat-1" }), "inherited");
    let gate = only_gate(&h, &child_id).await;
    assert_eq!(gate["rootRunId"], run_id.as_str());
    assert_eq!(gate["decider"]["sessionId"], "chat-1");
    assert!(has(&chat.turns()[0]["input"], "sub-workflow \"Child\""));
    assert_eq!(parent_run["pendingGates"], 1, "the parent counts its child's gate");
    assert_eq!(parent_run["parked"], true, "parked through its parked child");
    let approve = json!({ "choice": "approve", "comment": "fine" });
    h.decide_as(&child_id, &id_of(&gate), approve, &agent_principal("chat-1")).await.unwrap();
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(h.stored(&run_id).await.get("pendingGates"), None);
}

// The reviewer agent (a scripted agent executor stands in for the agent block's)

fn reviewer_flow(max_minutes: i64) -> Rc<Workflow> {
    let prompt = json!({ "kind": "text", "text": "Review the diff." });
    gate_flow(json!({ "decider": { "kind": "agent", "prompt": prompt, "chain": chain(), "profileId": "prof-1", "maxMinutes": max_minutes } }))
}

async fn reviewer_session(call: &PendingCall, session_id: &str) {
    call.ctx.update(of(json!({ "sessionId": session_id })));
    let waiting_on = json!({
        "kind": "agent",
        "sessionId": session_id,
        "commandId": "cmd-1",
        "command": "turn",
        "baseline": null,
        "deadlineAt": "2026-09-28T11:00:00.000Z",
        "phase": "watching",
        "state": { "v": 1, "marker": session_id },
    });
    call.ctx.set_waiting_on(wait_on(waiting_on)).await.unwrap();
}
/// The config of the block a reviewer runs as.
fn config_of(call: &PendingCall) -> Value {
    js(&call.ctx.node)["config"].take()
}
/// It is the reminder, in the chat the reviewer works in.
fn assert_is_the_reminder(reminder: &PendingCall) {
    assert_eq!(config_of(reminder)["session"], json!({ "kind": "continue", "fromNode": "G" }), "the reminder, into the same chat");
    let gate = reminder.ctx.expression_context().nodes["G"].output.clone();
    assert_eq!(gate, Some(json!({ "sessionId": "rev-1" })));
}

// gate: a reviewer agent decides

/// the reviewer runs on the agent block's machinery under the gate's node, and its own decision is not interrupted
#[rt::test]
async fn the_reviewer_runs_on_the_agent_blocks_machinery() {
    let e = env(vec![reviewer_flow(30)]);
    let agent = controlled_executor(Agent);
    let code = scripted(Code, []);
    let h = e.boot(execs![gate_with(&agent), code]);
    let run_id = h.begin("w1", input("3")).await;
    flush().await;
    assert_eq!(agent.count(), 1);
    let call = agent.call(0);
    let config = config_of(&call);
    assert_eq!(call.ctx.node.id, "G", "its chat's owner names the gate's node");
    assert_eq!(pluck(&config["chain"], "agent"), ["claude"]);
    assert_eq!(config["profileId"], "prof-1");
    assert_eq!(config["maxMinutes"], json!(30));
    assert_eq!(config["session"]["kind"], "new");
    assert_eq!(config["whenAllBurnt"]["kind"], "fail");
    assert_eq!(config["prompt"]["kind"], "text");
    let prompt = text(&config["prompt"]["text"]);
    assert!(prompt.starts_with("Review the diff."));
    assert!(rt::re!(r"<([^>]+)>Ship 3\?<\/\1>").test(&prompt), "the rendered (redacted) question, framed as data: {prompt}");
    assert!(prompt.contains("decide_workflow_gate"));
    let gate = only_gate(&h, &run_id).await;
    let gate_id = id_of(&gate);
    assert_eq!(gate["phase"], "agent");
    assert_eq!(gate["decider"]["label"], "Reviewer agent (claude)");

    reviewer_session(&call, "rev-1").await;
    flush().await;
    assert_eq!(only_gate(&h, &run_id).await["decider"]["sessionId"], "rev-1");
    let stored = gate_wait(&h, &run_id).await;
    assert_eq!(stored["agent"]["sessionId"], "rev-1", "the agent's resume state rides the gate's WaitingOn");

    let bare = h.decide_as(&run_id, &gate_id, json!({ "choice": "approve" }), &agent_principal("rev-1")).await;
    assert_refused(bare, "INVALID_REQUEST", Some(rt::re!("explain")));
    let approve = json!({ "choice": "approve", "comment": "LGTM" });
    let decided = h.decide_as(&run_id, &gate_id, approve, &agent_principal("rev-1")).await.unwrap();
    let reviewer = json!({ "kind": "agent", "label": "Reviewer agent (claude)", "sessionId": "rev-1" });
    assert_eq!(js(&decided.decision)["decidedBy"], reviewer);
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert!(!call.ctx.signal.aborted(), "its turn ends on its own");
    // What it still records is dropped.
    assert!(call.ctx.set_waiting_on(None).await.is_err());
    call.resolve(ok(json!({})));
    assert_eq!(code.seen(), ["Yes"]);
}

/// a turn that settles without a decision gets one reminder in the same chat; a second escalates
#[rt::test]
async fn a_turn_that_settles_without_a_decision_gets_one_reminder() {
    let e = env(vec![reviewer_flow(30)]);
    let agent = controlled_executor(Agent);
    let h = e.boot(execs![gate_with(&agent)]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let first = agent.call(0);
    reviewer_session(&first, "rev-1").await;
    first.ctx.set_waiting_on(None).await.unwrap();
    first.resolve(ok(json!({ "text": "thinking" })));
    flush().await;
    assert_eq!(agent.count(), 2, "the reminder");
    let reminder = agent.call(1);
    assert_is_the_reminder(&reminder);
    assert!(has(&config_of(&reminder)["prompt"]["text"], "only reminder"));
    assert_eq!(gate_wait(&h, &run_id).await["reminders"], 1, "persisted before the reminder");
    reminder.resolve(ok(json!({})));
    flush().await;
    let gate = only_gate(&h, &run_id).await;
    assert_eq!(gate["phase"], "person");
    assert!(has(&gate["escalationReason"], "twice without deciding"), "{}", gate["escalationReason"]);
    assert_eq!(e.pushes(), 1);
    h.decide(&run_id, &id_of(&gate), json!({ "choice": "reject" })).await.unwrap();
    h.ended(&run_id).await;
    assert_eq!(h.stored(&run_id).await["blocks"]["G"]["output"]["escalated"], true);
}

/// a reviewer that fails escalates to the person
#[rt::test]
async fn a_reviewer_that_fails_escalates() {
    let e = env(vec![reviewer_flow(30)]);
    let agent = controlled_executor(Agent);
    let h = e.boot(execs![gate_with(&agent)]);
    let failed = h.begin("w1", input("1")).await;
    flush().await;
    agent.call(0).resolve(fail(Kind::AllBurnt, "Every account is burnt."));
    flush().await;
    let gate = only_gate(&h, &failed).await;
    assert_eq!(gate["phase"], "person");
    assert!(has(&gate["escalationReason"], "failed: Every account is burnt"), "{}", gate["escalationReason"]);
    h.cancel(&failed).await;
}

/// the person decides while the reviewer works: the reviewer is interrupted, the person's decision stands
#[rt::test]
async fn the_person_decides_while_the_reviewer_works() {
    let e = env(vec![reviewer_flow(30)]);
    let agent = controlled_executor(Agent);
    let h = e.boot(execs![gate_with(&agent)]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let call = agent.call(0);
    reviewer_session(&call, "rev-1").await;
    let gate = id_of(&only_gate(&h, &run_id).await);
    h.decide(&run_id, &gate, json!({ "choice": "reject" })).await.unwrap();
    flush().await;
    assert!(call.ctx.signal.aborted(), "interrupted (the agent executor's cancel)");
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    let late = h.decide_as(&run_id, &gate, json!({ "choice": "approve", "comment": "x" }), &agent_principal("someone")).await;
    assert_refused(late, "GATE_NOT_DECIDER", None);
}

/// the agent phase's deadline escalates and interrupts the reviewer
#[rt::test]
async fn the_agent_phases_deadline_escalates() {
    let e = env(vec![reviewer_flow(15)]);
    let agent = controlled_executor(Agent);
    let h = e.boot(execs![gate_with(&agent)]);
    let run_id = h.begin("w1", input("1")).await;
    flush().await;
    let call = agent.call(0);
    e.advance(15 * MIN).await;
    assert!(call.ctx.signal.aborted());
    let gate = only_gate(&h, &run_id).await;
    assert_eq!(gate["phase"], "person");
    assert!(has(&gate["escalationReason"], "did not decide within 15 min"), "{}", gate["escalationReason"]);
    h.cancel(&run_id).await;
}

/// a restart while the reviewer works resumes it from its persisted state (same chat, same deadline)
#[rt::test]
async fn a_restart_while_the_reviewer_works_resumes_it() {
    let e = env(vec![reviewer_flow(30)]);
    let first_agent = controlled_executor(Agent);
    let first = e.boot(execs![gate_with(&first_agent)]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    reviewer_session(&first_agent.call(0), "rev-1").await;
    flush().await;
    let before = only_gate(&first, &run_id).await;
    first.engine.stop().await.unwrap();

    let agent = controlled_executor(Agent);
    let second = e.boot(execs![gate_with(&agent)]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(agent.count(), 1);
    let resumed = agent.call(0);
    let resume_from = resumed.ctx.resume_from.as_ref().and_then(WaitingOn::as_agent).expect("an agent wait");
    assert_eq!(resume_from.session_id, "rev-1");
    let gate = only_gate(&second, &run_id).await;
    assert_eq!(gate["phaseDeadlineAt"], before["phaseDeadlineAt"]);
    let approve = json!({ "choice": "approve", "comment": "ok" });
    second.decide_as(&run_id, &id_of(&gate), approve, &agent_principal("rev-1")).await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
}

/// a restart right after the reviewer's turn ended reminds it in the same chat, never a second chat
#[rt::test]
async fn a_restart_right_after_the_reviewers_turn_ended_reminds_it() {
    let e = env(vec![reviewer_flow(30)]);
    let first_agent = controlled_executor(Agent);
    let first = e.boot(execs![gate_with(&first_agent)]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    let call = first_agent.call(0);
    reviewer_session(&call, "rev-1").await;
    // The turn ended without a decision: the agent executor clears its wait, then the daemon goes down before the gate records the reminder.
    call.ctx.set_waiting_on(None).await.unwrap();
    first.engine.stop().await.unwrap();
    assert_eq!(gate_wait(&first, &run_id).await.get("agent"), None, "the turn's end is on disk");

    let agent = controlled_executor(Agent);
    let second = e.boot(execs![gate_with(&agent)]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(agent.count(), 1);
    let reminder = agent.call(0);
    assert_is_the_reminder(&reminder);
    assert_eq!(gate_wait(&second, &run_id).await["reminders"], 1, "persisted before the reminder");
    reminder.resolve(ok(json!({})));
    flush().await;
    assert!(has(&only_gate(&second, &run_id).await["escalationReason"], "twice without deciding"));
    second.cancel(&run_id).await;
}

/// a restart after the escalation was persisted does not ask the reviewer again
#[rt::test]
async fn a_restart_after_the_escalation_does_not_ask_again() {
    let e = env(vec![reviewer_flow(30)]);
    let first_agent = controlled_executor(Agent);
    let first = e.boot(execs![gate_with(&first_agent)]);
    let run_id = first.begin("w1", input("1")).await;
    flush().await;
    reviewer_session(&first_agent.call(0), "rev-1").await;
    let gate = id_of(&only_gate(&first, &run_id).await);
    first.decide_as(&run_id, &gate, json!({ "escalate": true, "comment": "unsure" }), &agent_principal("rev-1")).await.unwrap();
    first.engine.stop().await.unwrap();
    let agent = controlled_executor(Agent);
    let second = e.boot(execs![gate_with(&agent)]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(agent.count(), 0);
    assert_eq!(only_gate(&second, &run_id).await["phase"], "person");
    second.cancel(&run_id).await;
}

// The engine-internal person gate (what a loop edge at its limit opens)

/// Its code block re-runs after a restart (retries left), so the run outlives the restart.
fn working() -> Rc<Workflow> {
    let work: WorkflowNode = node_with("Work", Code, json!({}), json!({ "retry": { "maxTries": 3, "delaySeconds": 0 } }));
    workflow("w2", vec![t(), work], vec![edge("T", "Work")], json!({ "name": "Looping" }))
}
fn spec(pass: i64) -> OpenPersonGateSpec {
    let choices = json!([
        { "id": "more", "label": "Allow one more loop", "comment": "none" },
        { "id": "stop", "label": "Stop", "color": "danger", "comment": "none" },
    ]);
    OpenPersonGateSpec {
        gate_id: None,
        node_id: "Work".into(),
        pass: Some(pass),
        source: WorkflowGateSource::LoopLimit,
        edge_id: Some("e-loop".into()),
        question: "Work → Fix reached its limit (3).".into(),
        details: None,
        choices: of(choices),
    }
}
/// `engine.gates.awaitGate(…)`, called now and awaited later.
fn awaiting(h: &Harness, run_id: &str, gate_id: &str) -> rt::Promise<Result<PersonGateResult>> {
    let (gates, run_id, gate_id) = (h.engine.gates().clone(), run_id.to_owned(), gate_id.to_owned());
    rt::spawn(async move { gates.await_gate(&run_id, &gate_id, &AbortSignal::never()).await })
}

/// openPersonGate persists and pushes; awaitGate resolves with the person's decision
#[rt::test]
async fn open_person_gate_persists_and_pushes() {
    let e = env(vec![working()]);
    let code = controlled_executor(Code);
    let h = e.boot(execs![code]);
    let run_id = h.begin("w2", json!({})).await;
    flush().await;
    let opened = js(&h.engine.gates().open_person_gate(&run_id, spec(3)).await.unwrap());
    let gate_id = id_of(&opened);
    assert_eq!(opened["source"], "loop_limit");
    assert_eq!(opened["edgeId"], "e-loop");
    assert_eq!(opened["pass"], 3);
    assert_eq!(opened["nodeName"], "Work");
    assert_eq!(opened["decider"], json!({ "kind": "human", "label": "you" }));
    assert_eq!(h.stored(&run_id).await["gates"][&gate_id]["question"], spec(3).question, "on disk");
    assert_eq!(e.pushes(), 1);
    let waiting = awaiting(&h, &run_id, &gate_id);
    h.decide(&run_id, &gate_id, json!({ "choice": "more" })).await.unwrap();
    let PersonGateResult::Decided { decision, .. } = waiting.await.unwrap() else { panic!("not decided") };
    assert_eq!(decision.choice, "more");
    code.call(0).resolve(ok(1));
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

/// awaitGate re-arms after a restart and expires after the 7-day maximum; a run's end cancels it
#[rt::test]
async fn await_gate_re_arms_after_a_restart() {
    let e = env(vec![working()]);
    let first = e.boot(execs![controlled_executor(Code)]);
    let run_id = first.begin("w2", json!({})).await;
    flush().await;
    let opened = first.engine.gates().open_person_gate(&run_id, spec(3)).await.unwrap();
    first.engine.stop().await.unwrap();
    e.jump(7 * DAY + MIN);
    let second = e.boot(execs![controlled_executor(Code)]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(e.pushes(), 1, "pushed once");
    let result = awaiting(&second, &run_id, &opened.gate_id).await.unwrap();
    assert!(matches!(result, PersonGateResult::Expired { .. }), "{result:?}");
    let again = second.engine.gates().open_person_gate(&run_id, spec(4)).await.unwrap();
    let waiting = awaiting(&second, &run_id, &again.gate_id);
    second.cancel(&run_id).await;
    assert_eq!(waiting.await.unwrap(), PersonGateResult::Cancelled);
}
