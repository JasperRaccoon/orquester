//! Port of apps/daemon/src/workflows/engine-parked.test.ts
//!
//! Parked runs (spec 2026-11-10 §6.2): a run whose every active block waits on a gate, a timer or a parked child frees the global run cap (and is
//! held when it would come back over it), its parked time does not count toward `runTimeoutMinutes` (also across a restart), and it still counts
//! for its own workflow's overlap policy, whose skip or queue then says why.
use super::test_kit::*;
use super::testing::fakes::{controlled_executor, edge, edge_on, flush, node, workflow};
use super::testing::harness::{Harness, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowRunStatus};
use orq_workflows_1::workflows::contracts::{ListRunsOptions, RunStore, WorkflowEngine};
use rt::json::Value;
use serde_json::json;
use std::rc::Rc;

const MIN: i64 = 60_000;

fn gated(id: &str, settings: Value) -> Rc<Workflow> {
    workflow(
        id,
        vec![t(), node("G", Gate, json!({ "question": format!("Ship {id}?") })), code_node("After")],
        vec![edge("T", "G"), edge_on("G", "After", "choice:approve")],
        json!({ "settings": settings }),
    )
}
fn working(id: &str) -> Rc<Workflow> {
    workflow(id, vec![t(), code_node("Work")], vec![edge("T", "Work")], None)
}
fn boot(workflows: Vec<Rc<Workflow>>) -> Env {
    Env::new(workflows, "id")
}
/// Approves the run's gate, as the person.
async fn approve(h: &Harness, run_id: &str) {
    let gate = gate_id_of(h, run_id).await;
    h.decide(run_id, &gate, json!({ "choice": "approve" })).await.unwrap();
}

/// runs waiting on gates (and timers) do not count toward the run cap
#[rt::test]
async fn parked_runs_do_not_count_toward_the_run_cap() {
    let wait = node("W", Wait, json!({ "kind": "duration", "minutes": 60 }));
    let waiting = workflow("wt", vec![t(), wait, code_node("After")], vec![edge("T", "W"), edge("W", "After")], None);
    let env = boot(vec![gated("g1", json!({})), gated("g2", json!({})), gated("g3", json!({})), waiting, working("c1")]);
    let code = controlled_executor(Code);
    let h = env.boot(execs![code]);
    let mut runs = Vec::new();
    for id in ["g1", "g2", "g3", "wt"] {
        runs.push(h.begin(id, json!({})).await);
    }
    flush().await;
    for run_id in &runs {
        assert_eq!(h.seen(run_id).await["parked"], true, "{run_id}");
    }
    let fifth = h.begin("c1", json!({})).await;
    flush().await;
    assert_eq!(h.seen(&fifth).await["status"], "running", "four parked runs leave the cap free");
    assert_eq!(code.count(), 1);
    for run_id in runs.iter().chain([&fifth]) {
        h.cancel(run_id).await;
    }
}

/// a parked run that would come back over the cap is held — still parked — until a run ends
#[rt::test]
async fn a_parked_run_that_would_come_back_over_the_cap_is_held() {
    let env = boot(vec![gated("g1", json!({})), working("c1"), working("c2"), working("c3"), working("c4")]);
    let code = controlled_executor(Code);
    let h = env.boot(execs![code]);
    let parked_run = h.begin("g1", json!({})).await;
    flush().await;
    let mut busy = Vec::new();
    for id in ["c1", "c2", "c3", "c4"] {
        busy.push(h.begin(id, json!({})).await);
    }
    flush().await;
    assert_eq!(code.count(), 4, "the cap is full of working runs");
    approve(&h, &parked_run).await;
    flush().await;
    let held = h.seen(&parked_run).await;
    assert_eq!(held["blocks"]["G"]["status"], "succeeded");
    assert_eq!(held["blocks"]["After"]["status"], "pending", "held: its next block waits for the cap");
    assert_eq!(held["parked"], true);
    assert_eq!(code.count(), 4);
    // One working run ends: the held run goes first.
    code.call(0).resolve(ok(1));
    flush().await;
    assert_eq!(code.count(), 5);
    assert_eq!(code.call(4).ctx.run_id, parked_run);
    assert_eq!(h.seen(&parked_run).await.get("parked"), None);
    for index in 1..5 {
        code.call(index).resolve(ok(1));
    }
    assert_eq!(h.ended(&parked_run).await["status"], "succeeded");
    for run_id in &busy {
        h.ended(run_id).await;
    }
}

/// parked time is excluded from the run timeout
#[rt::test]
async fn parked_time_is_excluded_from_the_run_timeout() {
    let env = boot(vec![gated("g1", json!({ "runTimeoutMinutes": 10 }))]);
    let h = env.boot(execs![controlled_executor(Code)]);
    let run_id = h.begin("g1", json!({})).await;
    flush().await;
    h.clock.advance(30 * MIN).await;
    assert_eq!(h.seen(&run_id).await["status"], "running", "30 minutes waiting on the gate do not count");
    approve(&h, &run_id).await;
    flush().await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["parkedMs"], 30 * MIN);
    assert_eq!(run.get("parkedSince"), None);
    h.clock.advance(9 * MIN).await;
    assert_eq!(h.seen(&run_id).await["status"], "running");
    h.clock.advance(2 * MIN).await;
    let result = h.ended(&run_id).await;
    assert_eq!(result["status"], "failed");
    assert!(has(&result["error"], "timed out after 10 minutes"));
}

/// a restart while parked carries the parked stretch on (the run timeout re-armed with it)
#[rt::test]
async fn a_restart_while_parked_carries_the_parked_stretch_on() {
    let env = boot(vec![gated("g1", json!({ "runTimeoutMinutes": 10 }))]);
    let first = env.boot(execs![controlled_executor(Code)]);
    let run_id = first.begin("g1", json!({})).await;
    flush().await;
    assert!(env.runs().load(&run_id).await.unwrap().unwrap().parked_since.is_some(), "persisted");
    first.clock.advance(5 * MIN).await;
    first.engine.stop().await.unwrap();
    first.clock.jump(60 * MIN);

    let second = env.boot(execs![controlled_executor(Code)]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(second.seen(&run_id).await["parked"], true);
    approve(&second, &run_id).await;
    flush().await;
    assert_eq!(second.seen(&run_id).await["parkedMs"], 65 * MIN);
    second.clock.advance(9 * MIN).await;
    assert_eq!(second.seen(&run_id).await["status"], "running");
    second.clock.advance(2 * MIN).await;
    assert_eq!(second.ended(&run_id).await["status"], "failed");
}

const WAITS_ON_THE_GATE: &str = "previous run is waiting on gate “Ship g1?”";

/// a parked run still counts for its workflow's overlap: the skip says it waits on a gate
#[rt::test]
async fn a_parked_run_still_counts_for_overlap() {
    let h = boot(vec![gated("g1", json!({}))]).boot(execs![scripted(Code, [])]);
    let run_id = h.begin("g1", json!({})).await;
    flush().await;
    let skipped = h.run("g1", json!({})).await.unwrap();
    assert_eq!(js(&skipped), json!({ "runId": null, "skipped": "overlap", "skipDetail": WAITS_ON_THE_GATE }));
    let runs = h.engine.list_runs("g1", ListRunsOptions { before: None, limit: 5 }).await.unwrap().runs;
    let stub = runs.iter().find(|run| run.status == WorkflowRunStatus::Skipped).expect("a stub");
    assert_eq!(stub.skip_detail.as_deref(), Some(WAITS_ON_THE_GATE));
    h.cancel(&run_id).await;
}

/// a run queued behind a parked one carries the reason until it starts
#[rt::test]
async fn a_run_queued_behind_a_parked_one_carries_the_reason() {
    let h = boot(vec![gated("g1", json!({ "overlap": "queue" }))]).boot(execs![scripted(Code, [])]);
    let run_id = h.begin("g1", json!({})).await;
    flush().await;
    let queued = h.run("g1", json!({})).await.unwrap();
    assert_eq!(queued.skip_detail.as_deref(), Some(WAITS_ON_THE_GATE));
    let queued = queued.run_id.unwrap();
    assert_eq!(h.seen(&queued).await["status"], "queued");
    assert_eq!(h.seen(&queued).await["skipDetail"], WAITS_ON_THE_GATE);
    approve(&h, &run_id).await;
    h.ended(&run_id).await;
    flush().await;
    let started = h.seen(&queued).await;
    assert_eq!(started["status"], "running");
    assert_eq!(started.get("skipDetail"), None);
    h.cancel(&queued).await;
}

/// Not in the TS suite: the run that held it back ends while its record is written, so it starts at once and the answer names no reason.
#[rt::test]
async fn a_run_that_starts_while_it_is_recorded_answers_no_reason() {
    let h = boot(vec![gated("g1", json!({ "overlap": "queue" }))]).boot(execs![scripted(Code, [])]);
    let first = h.begin("g1", json!({})).await;
    flush().await;
    let creates = Hold::default();
    creates.hold();
    let held = creates.clone();
    h.run_store.on_create.set(move |_| {
        let held = held.clone();
        async move {
            held.passed().await;
            Ok(None)
        }
    });
    let caller = h.clone();
    let queued = rt::spawn(async move { caller.run("g1", json!({})).await });
    flush().await;
    assert!(queued.peek().is_none(), "its record is being written");
    h.cancel(&first).await;
    h.ended(&first).await;
    creates.release();
    let queued = js(&queued.await.unwrap());
    assert_eq!(queued.get("skipDetail"), None);
    let run_id = text(&queued["runId"]);
    assert_eq!(h.seen(&run_id).await["status"], "running");
    h.cancel(&run_id).await;
}

/// parallel runs: a parked run counts toward maxConcurrent
#[rt::test]
async fn a_parked_run_counts_toward_max_concurrent() {
    let h = boot(vec![gated("g1", json!({ "overlap": "parallel", "maxConcurrent": 1 }))]).boot(execs![scripted(Code, [])]);
    let run_id = h.begin("g1", json!({})).await;
    flush().await;
    let second = js(&h.run("g1", json!({})).await.unwrap());
    assert_eq!(second["skipped"], "overlap");
    assert!(has(&second["skipDetail"], "waiting on gate"));
    h.cancel(&run_id).await;
}
