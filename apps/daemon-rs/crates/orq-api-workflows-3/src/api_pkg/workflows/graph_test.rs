use super::*;
use serde_json::json;

use WorkflowNodeType::{
    Agent, Code, Gate, Http, If, Merge, Note, Shell, Stop, Switch, TriggerManual as Manual, TriggerSchedule as Schedule, Wait,
};

struct TestGraph {
    nodes: Vec<RawNode>,
    edges: Vec<WorkflowEdge>,
}
impl GraphLike for TestGraph {
    type Node = RawNode;
    type Edge = WorkflowEdge;
    fn nodes(&self) -> &[RawNode] {
        &self.nodes
    }
    fn edges(&self) -> &[WorkflowEdge] {
        &self.edges
    }
}

fn node(id: &str, r#type: WorkflowNodeType) -> RawNode {
    RawNode::new(id, r#type, json!({}))
}
fn edge(id: &str, source: &str, source_handle: &str, target: &str) -> WorkflowEdge {
    WorkflowEdge {
        id: id.into(),
        source: source.into(),
        source_handle: source_handle.into(),
        target: target.into(),
        ..Default::default()
    }
}
fn loop_edge(id: &str, source: &str, source_handle: &str, target: &str, r#loop: Value) -> WorkflowEdge {
    WorkflowEdge { r#loop: Some(rt::json::from_value(r#loop).unwrap()), ..edge(id, source, source_handle, target) }
}

/// The ids are `e<index>:<source>-><target>`.
fn graph_of(nodes: Vec<RawNode>, edges: &[(&str, &str, &str)]) -> TestGraph {
    let edges = edges.iter().enumerate();
    let edges = edges.map(|(i, (source, target, handle))| edge(&format!("e{i}:{source}->{target}"), source, handle, target)).collect();
    TestGraph { nodes, edges }
}
fn graph(nodes: &[(&str, WorkflowNodeType)], edges: &[(&str, &str, &str)]) -> TestGraph {
    graph_of(nodes.iter().map(|(id, r#type)| node(id, *r#type)).collect(), edges)
}

/// Statuses and handles, each a JSON object.
fn state(status: Value, handle: Value) -> ReadinessState {
    ReadinessState { status: rt::json::from_value(status).unwrap(), handle: rt::json::from_value(handle).unwrap() }
}
fn readiness(g: &TestGraph, status: Value) -> Readiness {
    compute_readiness(g, &state(status, json!({})))
}
fn readiness_with(g: &TestGraph, status: Value, handle: Value) -> Readiness {
    compute_readiness(g, &state(status, handle))
}

fn sorted(set: IndexSet<String>) -> Vec<String> {
    let mut list: Vec<String> = set.into_iter().collect();
    list.sort();
    list
}
fn list(set: IndexSet<String>) -> Vec<String> {
    set.into_iter().collect()
}
const NONE: [&str; 0] = [];

/// "upstream / downstream / reachable"
#[test]
fn upstream_downstream_reachable() {
    let g = graph(
        &[("n", Note), ("c", Code), ("t", Manual), ("a", Agent), ("b", Shell), ("m", Merge), ("x", Code)],
        &[("t", "a", "success"), ("t", "b", "success"), ("a", "m", "success"), ("b", "m", "success"), ("m", "c", "success")],
    );
    assert_eq!(sorted(upstream_of(&g, "c")), ["a", "b", "m", "t"]);
    assert_eq!(sorted(downstream_of(&g, "t")), ["a", "b", "c", "m"]);
    assert_eq!(list(upstream_of(&g, "t")), NONE);
    assert_eq!(sorted(reachable_from_triggers(&g)), ["a", "b", "c", "m", "t"]);
}

/// "a straight line: the next block is ready once the previous finished"
#[test]
fn a_straight_line() {
    let g = graph(&[("t", Manual), ("a", Code), ("b", Code)], &[("t", "a", "success"), ("a", "b", "success")]);
    assert_eq!(readiness(&g, json!({ "t": "succeeded" })).ready, ["a"]);
    let running = readiness(&g, json!({ "t": "succeeded", "a": "running" }));
    assert_eq!(running.ready, NONE);
    assert_eq!(running.skip, NONE);
    assert_eq!(running.edge_states["e1:a->b"], EdgeState::Pending);
    assert_eq!(readiness(&g, json!({ "t": "succeeded", "a": "succeeded" })).ready, ["b"]);
}

/// "triggers that did not fire are skipped: their paths die"
#[test]
fn triggers_that_did_not_fire_are_skipped() {
    let g = graph(
        &[("manual", Manual), ("sched", Schedule), ("onlySched", Code), ("both", Code)],
        &[("sched", "onlySched", "success"), ("manual", "both", "success"), ("sched", "both", "success")],
    );
    let r = readiness(&g, json!({ "manual": "succeeded", "sched": "skipped" }));
    assert_eq!(r.ready, ["both"]);
    assert_eq!(r.skip, ["onlySched"]);
    assert_eq!(r.edge_states["e0:sched->onlySched"], EdgeState::Dead);
    assert_eq!(r.edge_states["e1:manual->both"], EdgeState::Live);
}

/// "IF: the untaken branch is skipped, transitively"
#[test]
fn if_the_untaken_branch_is_skipped() {
    let g = graph(
        &[("t", Manual), ("if", If), ("yes", Code), ("yes2", Code), ("no", Code), ("no2", Shell)],
        &[("t", "if", "success"), ("if", "yes", "true"), ("yes", "yes2", "success"), ("if", "no", "false"), ("no", "no2", "success")],
    );
    let r = readiness_with(&g, json!({ "t": "succeeded", "if": "succeeded" }), json!({ "if": "true" }));
    assert_eq!(r.ready, ["yes"]);
    assert_eq!(r.skip, ["no", "no2"]);
    assert_eq!(r.edge_states["e4:no->no2"], EdgeState::Dead);
}

/// "diamond: the join waits for both branches"
#[test]
fn diamond_the_join_waits_for_both() {
    let g = graph(
        &[("t", Manual), ("a", Code), ("b", Code), ("j", Code)],
        &[("t", "a", "success"), ("t", "b", "success"), ("a", "j", "success"), ("b", "j", "success")],
    );
    assert_eq!(readiness(&g, json!({ "t": "succeeded" })).ready, ["a", "b"]);
    assert_eq!(readiness(&g, json!({ "t": "succeeded", "a": "succeeded", "b": "running" })).ready, NONE);
    assert_eq!(readiness(&g, json!({ "t": "succeeded", "a": "succeeded", "b": "succeeded" })).ready, ["j"]);
}

/// "diamond after an IF: the join runs on the one live branch"
#[test]
fn diamond_after_an_if() {
    let g = graph(
        &[("t", Manual), ("if", If), ("a", Code), ("b", Code), ("m", Merge)],
        &[("t", "if", "success"), ("if", "a", "true"), ("if", "b", "false"), ("a", "m", "success"), ("b", "m", "success")],
    );
    let took = json!({ "if": "false" });
    let after_if = readiness_with(&g, json!({ "t": "succeeded", "if": "succeeded" }), took.clone());
    assert_eq!(after_if.ready, ["b"]);
    assert_eq!(after_if.skip, ["a"]);
    let skipped = readiness_with(&g, json!({ "t": "succeeded", "if": "succeeded", "a": "skipped" }), took.clone());
    assert_eq!(skipped.ready, ["b"]);
    let done = readiness_with(&g, json!({ "t": "succeeded", "if": "succeeded", "a": "skipped", "b": "succeeded" }), took);
    assert_eq!(done.ready, ["m"]);
}

/// "error routes: a failure takes the error edge; success kills it"
#[test]
fn error_routes() {
    let g = graph(
        &[("t", Manual), ("a", Agent), ("ok", Code), ("fail", Stop)],
        &[("t", "a", "success"), ("a", "ok", "success"), ("a", "fail", "error")],
    );
    let failed = readiness(&g, json!({ "t": "succeeded", "a": "failed" }));
    assert_eq!(failed.ready, ["fail"]);
    assert_eq!(failed.skip, ["ok"]);
    let succeeded = readiness(&g, json!({ "t": "succeeded", "a": "succeeded" }));
    assert_eq!(succeeded.ready, ["ok"]);
    assert_eq!(succeeded.skip, ["fail"]);
    let explicit = readiness_with(&g, json!({ "t": "succeeded", "a": "failed" }), json!({ "a": "error" }));
    assert_eq!(explicit.ready, ["fail"]);
}

/// "one stop fed by several error edges runs on whichever fired"
#[test]
fn one_stop_fed_by_several_error_edges() {
    let g = graph(
        &[("t", Schedule), ("fetch", Code), ("fix", Agent), ("done", Code), ("stop", Stop)],
        &[
            ("t", "fetch", "success"),
            ("fetch", "fix", "success"),
            ("fix", "done", "success"),
            ("fetch", "stop", "error"),
            ("fix", "stop", "error"),
            ("done", "stop", "error"),
        ],
    );
    let early = readiness(&g, json!({ "t": "succeeded", "fetch": "failed" }));
    assert_eq!(early.skip, ["fix", "done"]);
    assert_eq!(early.ready, ["stop"]);
    let all_good = readiness(&g, json!({ "t": "succeeded", "fetch": "succeeded", "fix": "succeeded", "done": "succeeded" }));
    assert_eq!(all_good.ready, NONE);
    assert_eq!(all_good.skip, ["stop"]);
}

/// "merge in first mode starts on the first live input"
#[test]
fn merge_in_first_mode() {
    let g = graph_of(
        vec![
            node("t", Manual),
            node("a", Code),
            node("b", Code),
            RawNode::new("first", Merge, json!({ "mode": "first" })),
            RawNode::new("all", Merge, json!({ "mode": "all" })),
        ],
        &[
            ("t", "a", "success"),
            ("t", "b", "success"),
            ("a", "first", "success"),
            ("b", "first", "success"),
            ("a", "all", "success"),
            ("b", "all", "success"),
        ],
    );
    let one_in = readiness(&g, json!({ "t": "succeeded", "a": "succeeded", "b": "running" }));
    assert_eq!(one_in.ready, ["first"]);
    let later = readiness(&g, json!({ "t": "succeeded", "a": "succeeded", "b": "succeeded", "first": "succeeded" }));
    assert_eq!(later.ready, ["all"], "a merge that already ran ignores later arrivals");
    let all_dead = readiness(&g, json!({ "t": "succeeded", "a": "skipped", "b": "skipped" }));
    assert_eq!(all_dead.skip, ["first", "all"]);
}

/// "switch: the taken case lives; a switch that matched nothing kills every output"
#[test]
fn switch_the_taken_case_lives() {
    let g = graph_of(
        vec![
            node("t", Manual),
            RawNode::new("sw", Switch, json!({ "cases": [{}, {}], "fallback": false })),
            node("c0", Code),
            node("c1", Code),
        ],
        &[("t", "sw", "success"), ("sw", "c0", "case:0"), ("sw", "c1", "case:1")],
    );
    let case1 = readiness_with(&g, json!({ "t": "succeeded", "sw": "succeeded" }), json!({ "sw": "case:1" }));
    assert_eq!(case1.ready, ["c1"]);
    assert_eq!(case1.skip, ["c0"]);
    // No handle recorded: the default "success" handle matches no switch edge.
    let none = readiness(&g, json!({ "t": "succeeded", "sw": "succeeded" }));
    assert_eq!(none.skip, ["c0", "c1"]);
}

/// "a cancelled source kills its edges; an unconnected block is skipped"
#[test]
fn a_cancelled_source_kills_its_edges() {
    let g = graph(&[("t", Manual), ("a", Code), ("b", Code), ("orphan", Code)], &[("t", "a", "success"), ("a", "b", "success")]);
    let r = readiness(&g, json!({ "t": "succeeded", "a": "cancelled" }));
    assert_eq!(r.skip, ["b", "orphan"]);
    assert_eq!(r.ready, NONE);
}

/// "finished, running and waiting blocks are neither ready nor skipped; triggers never are"
#[test]
fn finished_running_and_waiting_blocks() {
    let g = graph(&[("t", Manual), ("a", Code), ("w", Wait)], &[("t", "a", "success"), ("t", "w", "success")]);
    let r = readiness(&g, json!({ "t": "succeeded", "a": "succeeded", "w": "waiting" }));
    assert_eq!(rt::json::to_value(&r), json!({ "ready": [], "skip": [], "edgeStates": { "e0:t->a": "live", "e1:t->w": "live" } }));
    let before = readiness(&g, json!({}));
    assert_eq!(before.ready, NONE);
    assert_eq!(before.skip, NONE);
}

// outcome and choice handles (spec 2026-11-10 §5.1, §6.1)

/// A block read raw and, its config being complete, as the typed block of a definition: both give the same answers.
fn typed(raw: &RawNode) -> WorkflowNode {
    super::super::testing::test_node(&raw.id, raw.r#type, raw.config.clone(), Value::Null)
}

/// "an agent block without outcomes keeps success and error"
#[test]
fn an_agent_block_without_outcomes() {
    // Outputs alone keep the handles (a report is required, with no outcome).
    for config in [json!({}), json!({ "outcomes": [] }), json!({ "outputs": [{ "name": "pr_url", "type": "string" }] })] {
        let agent = RawNode::new("a", Agent, config);
        assert_eq!(output_handles(&agent), ["success", "error"]);
        assert_eq!(output_handles(&typed(&agent)), ["success", "error"]);
    }
}

/// "declared outcomes replace success, in declared order, plus error"
#[test]
fn declared_outcomes_replace_success() {
    let raw = RawNode::new("a", Agent, json!({ "outcomes": [{ "id": "approved", "label": "Approved" }, { "id": "changes_requested" }] }));
    fn check(node: &dyn NodeLike) {
        assert_eq!(output_handles(node), ["outcome:approved", "outcome:changes_requested", "error"]);
        assert_eq!(agent_outcome_ids(node), ["approved", "changes_requested"]);
        assert_eq!(workflow_handle_label(node, "outcome:approved"), "Approved");
        assert_eq!(workflow_handle_label(node, "outcome:changes_requested"), "changes_requested");
    }
    check(&raw);
    check(&typed(&raw));
}

/// "a gate exposes one choice handle per choice, plus error"
#[test]
fn a_gate_exposes_one_handle_per_choice() {
    let gate = RawNode::new(
        "g",
        Gate,
        json!({ "question": "Ship?", "choices": [{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": " Reject " }] }),
    );
    assert_eq!(output_handles(&gate), ["choice:approve", "choice:reject", "error"]);
    assert_eq!(gate_choice_ids(&gate), ["approve", "reject"]);
    assert_eq!(workflow_handle_label(&gate, "choice:reject"), "Reject");
    assert_eq!(output_handles(&node("g", Gate)), ["error"]);
}

/// "malformed declarations are left out, never thrown on"
#[test]
fn malformed_declarations_are_left_out() {
    let agent = RawNode::new("a", Agent, json!({ "outcomes": [null, { "id": 3 }, { "id": "ok" }, "x"] }));
    assert_eq!(output_handles(&agent), ["outcome:ok", "error"]);
    assert_eq!(outcome_handle("ok"), "outcome:ok");
    assert_eq!(choice_handle("go"), "choice:go");
}

/// The switch's handles and labels, which no TS test covers and where this port reads two forms of config.
#[test]
fn switch_handles_and_labels() {
    let rule = json!({ "left": "{{ input }}", "op": "isNotEmpty" });
    let case = |label: &str| json!({ "label": label, "combine": "all", "rules": [rule] });
    let raw = RawNode::new("s", Switch, json!({ "cases": [case(" Bug "), case(" ")], "fallback": true }));
    fn check(node: &dyn NodeLike) {
        assert_eq!(output_handles(node), ["case:0", "case:1", "default", "error"]);
        let labels = ["case:0", "case:1", "case:7", "default", "error"].map(|handle| workflow_handle_label(node, handle));
        assert_eq!(labels, ["Bug", "case 2", "case 8", "default", "failure"]);
    }
    check(&raw);
    check(&typed(&raw));
}

// loop edges (spec 2026-11-10 §7.1)

fn looped() -> TestGraph {
    TestGraph {
        nodes: vec![
            node("t", Manual),
            node("fix", Agent),
            RawNode::new("review", Agent, json!({ "outcomes": [{ "id": "approved" }, { "id": "changes" }] })),
        ],
        edges: vec![
            edge("e1", "t", "success", "fix"),
            edge("e2", "fix", "success", "review"),
            loop_edge("back", "review", "outcome:changes", "fix", json!({ "maxLoops": 3, "session": "continue" })),
        ],
    }
}
fn ids<'a>(edges: impl IntoIterator<Item = &'a WorkflowEdge>) -> Vec<&'a str> {
    edges.into_iter().map(|edge| edge.id.as_str()).collect()
}

/// "isLoopEdge tells a loop edge by its settings"
#[test]
fn is_loop_edge_reads_the_settings() {
    let g = looped();
    assert!(is_loop_edge(&g.edges[2]));
    assert!(!is_loop_edge(&g.edges[0]));
    let null = json!({ "id": "e", "source": "a", "sourceHandle": "success", "target": "b", "loop": null });
    assert!(!is_loop_edge(&rt::json::from_value::<WorkflowEdge>(null).unwrap()));
}

/// "withoutLoopEdges drops only loop edges, and returns the same graph when there are none"
#[test]
fn without_loop_edges_drops_only_loop_edges() {
    let g = looped();
    let forward = without_loop_edges(&g);
    assert_eq!(ids(forward.edges()), ["e1", "e2"]);
    assert!(std::ptr::eq(forward.nodes, g.nodes.as_slice()));
    assert_eq!(ids(loop_edges(&g)), ["back"]);
    let plain = GraphView::new(&g.nodes, &g.edges[..2]);
    let same = without_loop_edges(&plain);
    assert!(std::ptr::eq(same.nodes, plain.nodes));
    assert!(matches!(same.edges, Cow::Borrowed(edges) if std::ptr::eq(edges, &g.edges[..2])));
    assert!(topological_order(&forward).is_some());
}

/// "order, cycles and up/downstream read the forward graph only"
#[test]
fn order_and_cycles_read_the_forward_graph() {
    let g = looped();
    assert_eq!(topological_order(&g).unwrap(), ["t", "fix", "review"]);
    assert!(find_cycles(&g).is_empty());
    assert_eq!(list(upstream_of(&g, "fix")), ["t"], "the loop source is not an input of its target");
    assert_eq!(list(downstream_of(&g, "review")), NONE, "the loop target is not after its source");
    assert_eq!(list(downstream_of(&g, "fix")), ["review"]);
    assert_eq!(sorted(reachable_from_triggers(&g)), ["fix", "review", "t"]);
}

/// Cycles of the forward graph: here TS relies on `validate.test.ts`, a crate further on.
#[test]
fn cycles_of_the_forward_graph() {
    let g = graph(
        &[("t", Manual), ("a", Code), ("b", Code), ("c", Code), ("d", Code)],
        &[("t", "a", "success"), ("a", "b", "success"), ("b", "c", "success"), ("c", "a", "error"), ("c", "d", "success"), ("d", "d", "error")],
    );
    assert_eq!(find_cycles(&g), [vec!["d"], vec!["a", "b", "c"]]);
    assert_eq!(topological_order(&g), None);
}

/// "a loop edge is never a pending incoming edge; its own state is still reported"
#[test]
fn a_loop_edge_is_never_a_pending_incoming_edge() {
    let g = looped();
    // Pass 1: the target is ready as soon as its forward input finished, though the loop's source is pending.
    let r = readiness(&g, json!({ "t": "succeeded" }));
    assert_eq!(r.ready, ["fix"]);
    assert_eq!(r.edge_states["back"], EdgeState::Pending);
    // The source finishing on another handle kills the loop edge and skips nothing.
    let status = json!({ "t": "succeeded", "fix": "succeeded", "review": "succeeded" });
    let r = readiness_with(&g, status, json!({ "review": "outcome:approved" }));
    assert_eq!(r.ready, NONE);
    assert_eq!(r.skip, NONE);
    assert_eq!(r.edge_states["back"], EdgeState::Dead);
    // A reset pass: the target is ready again from its forward inputs alone.
    let r = readiness(&g, json!({ "t": "succeeded", "fix": "pending", "review": "pending" }));
    assert_eq!(r.ready, ["fix"]);
}

/// "a loop target with no forward input is skipped like any unconnected block (the engine forces roots)"
#[test]
fn a_loop_target_with_no_forward_input_is_skipped() {
    let g = looped();
    let rootless = GraphView::new(&g.nodes[1..], &g.edges[1..]);
    assert_eq!(compute_readiness(&rootless, &ReadinessState::default()).skip, ["fix", "review"]);
}

/// "loopEdgeFrom finds the loop edge of a handle; loopResetSet is the target and its forward downstream"
#[test]
fn loop_edge_from_and_loop_reset_set() {
    let g = looped();
    assert_eq!(loop_edge_from(&g, "review", "outcome:changes").map(|edge| edge.id.as_str()), Some("back"));
    assert_eq!(loop_edge_from(&g, "review", "outcome:approved"), None);
    assert_eq!(loop_edge_from(&g, "fix", "success"), None, "an ordinary edge is not a loop edge");
    assert_eq!(sorted(loop_reset_set(&g, &g.edges[2].target)), ["fix", "review"]);
}

/// "reset sets cover parallel branches and merges, never what comes before the target"
#[test]
fn reset_sets_cover_parallel_branches_and_merges() {
    let types = [
        ("t", Manual),
        ("prep", Code),
        ("a", Agent),
        ("b", Shell),
        ("m", Merge),
        ("check", If),
        ("side", Http),
        ("note", Note),
    ];
    let wide = TestGraph {
        nodes: types.map(|(id, r#type)| node(id, r#type)).into(),
        edges: vec![
            edge("1", "t", "success", "prep"),
            edge("2", "prep", "success", "a"),
            edge("3", "prep", "success", "b"),
            edge("4", "a", "success", "m"),
            edge("5", "b", "success", "m"),
            edge("6", "m", "success", "check"),
            edge("7", "a", "success", "side"),
            loop_edge("back", "check", "false", "a", json!({ "maxLoops": 2, "session": "new" })),
        ],
    };
    assert_eq!(sorted(loop_reset_set(&wide, "a")), ["a", "check", "m", "side"], "b is not after a: it keeps its result");
    assert_eq!(sorted(loop_reset_set(&wide, "prep")), ["a", "b", "check", "m", "prep", "side"]);
    assert_eq!(list(loop_reset_set(&wide, "note")), NONE, "a note is never in a reset set");
}
