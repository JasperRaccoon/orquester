//! Port of packages/config/src/workflows-config.test.ts
use super::*;

const STAMP: &str = "2026-10-18T00:00:00.000Z";

/// `{ ...a, ...b }`.
fn with(mut a: Value, b: Value) -> Value {
    json::spread(a.as_object_mut().unwrap(), &b);
    a
}
fn agent_node(config: Value) -> Value {
    json!({ "id": "n1", "type": "agent", "name": "Fix", "position": { "x": 0, "y": 0 }, "config": config })
}
fn record(nodes: Value) -> Value {
    json!({
        "id": "wf_1",
        "name": "Nightly",
        "project": { "kind": "existing", "projectPath": "/w/acme/api" },
        "nodes": nodes,
        "createdAt": STAMP,
        "updatedAt": STAMP
    })
}
fn base() -> Value {
    json!({ "prompt": { "kind": "text", "text": "Fix it" }, "chain": [{ "agent": "claude", "model": "default" }] })
}
fn agent(extra: Value) -> rt::Result<AgentBlockConfig> {
    AGENT_CONFIG_SCHEMA.parse_as(&with(base(), extra))
}
fn gate(config: Value) -> rt::Result<GateBlockConfig> {
    GATE_CONFIG_SCHEMA.parse_as(&config)
}
/// `key in value`, on what `value` is written as.
fn has(value: &impl Serialize, key: &str) -> bool {
    json::to_value(value).get(key).is_some()
}

/// agent block profileId (Agent Profiles §5.5): kept by id, absent = Global, unknown fields survive
#[test]
fn agent_profile_id_is_kept_and_unknown_fields_survive() {
    let with_profile = agent(json!({ "profileId": "prof-1", "futureField": { "a": 1 } })).unwrap();
    assert_eq!(with_profile.profile_id.as_deref(), Some("prof-1"));
    assert_eq!(with_profile.extra["futureField"], json!({ "a": 1 }));
    assert!(!has(&agent(json!({})).unwrap(), "profileId"), "no profile is written for a Global block");
}

/// agent block profileId: a blank or non-string id fails the block, so the record is set aside verbatim — never run as Global
#[test]
fn a_bad_agent_profile_id_sets_the_record_aside() {
    assert!(agent(json!({ "profileId": "" })).is_err());
    assert!(agent(json!({ "profileId": 7 })).is_err());
    let bad = record(json!([agent_node(with(base(), json!({ "profileId": "" })))]));
    let good = with(record(json!([agent_node(with(base(), json!({ "profileId": "prof-1" })))])), json!({ "id": "wf_2" }));
    let file = parse_workflows_file(&json!({ "version": 1, "workflows": [bad, good] })).unwrap();
    assert_eq!(file.rejected, [bad]);
    assert_eq!(file.workflows.len(), 1);
    let config = file.workflows[0].nodes[0].config_of::<AgentBlockConfig>().unwrap();
    assert_eq!(config.profile_id.as_deref(), Some("prof-1"));
}

/// manual trigger inputs (§4.1): typed declarations parse in order; absent = untyped, as before
#[test]
fn manual_trigger_inputs_parse_in_order() {
    let parse = |config: Value| TRIGGER_MANUAL_CONFIG_SCHEMA.parse_as::<TriggerManualConfig>(&config).unwrap();
    let config = parse(json!({
        "inputExample": "{\"env\":\"stg\"}",
        "inputs": [
            { "name": "env", "type": "enum", "values": ["stg", "prd"], "required": true, "default": "stg", "description": "Target" },
            { "name": "notes", "type": "string", "multiline": true },
            { "name": "count", "type": "number", "default": 3 },
            { "name": "dry_run", "type": "boolean", "default": false, "futureField": 1 }
        ]
    }));
    let inputs = config.inputs.unwrap();
    assert_eq!(inputs.iter().map(|input| input.name.as_str()).collect::<Vec<_>>(), ["env", "notes", "count", "dry_run"]);
    assert_eq!(inputs[1].required, None, "absent required reads as absent (= false)");
    assert_eq!(inputs[3].extra["futureField"], 1);
    assert!(!has(&parse(json!({ "inputExample": "{}" })), "inputs"));
}

/// manual trigger inputs: a bad name or type fails the shape
#[test]
fn a_bad_manual_trigger_input_fails() {
    for input in [
        json!({ "name": "1env", "type": "string" }),
        json!({ "name": "env", "type": "date" }),
        json!({ "name": "env", "type": "string", "default": { "a": 1 } }),
    ] {
        assert!(WORKFLOW_INPUT_DECL_SCHEMA.safe_parse(&input).is_err(), "{input}");
    }
}

/// agent outcomes and outputs (§5.1): parse, keep unknown fields, absent on old blocks
#[test]
fn agent_outcomes_and_outputs() {
    let config = agent(json!({
        "outcomes": [{ "id": "approved", "label": "Approved", "description": "Ready to merge" }, { "id": "changes_requested", "x": 1 }],
        "outputs": [
            { "name": "pr_url", "type": "string" },
            { "name": "risk", "type": "enum", "values": ["low", "high"], "required": false },
            { "name": "data", "type": "json" }
        ]
    }))
    .unwrap();
    let outcomes = config.outcomes.unwrap();
    assert_eq!(outcomes.iter().map(|outcome| outcome.id.as_str()).collect::<Vec<_>>(), ["approved", "changes_requested"]);
    assert_eq!(outcomes[1].extra["x"], 1);
    assert_eq!(config.outputs.unwrap()[0].required, None, "absent required reads as absent (= true for outputs)");
    let old = agent(json!({})).unwrap();
    assert!(!has(&old, "outcomes"));
    assert!(!has(&old, "outputs"));
    assert!(agent(json!({ "outcomes": [{ "id": "Approved" }] })).is_err(), "outcome ids are lowercase");
    assert!(agent(json!({ "outputs": [{ "name": "x", "type": "date" }] })).is_err());
}

/// gate config (§6.1): defaults decider human, comment none, agent-phase maxMinutes 60
#[test]
fn gate_config_defaults() {
    let choices = json!([{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": "Reject", "color": "danger", "comment": "optional" }]);
    let parsed = gate(json!({ "question": "Ship?", "choices": choices })).unwrap();
    assert_eq!(json::to_value(&parsed.decider), json!({ "kind": "human" }));
    assert_eq!(parsed.choices[0].comment, WorkflowGateCommentMode::None);
    assert_eq!(parsed.choices[1].color, Some(WorkflowGateChoiceColor::Danger));
    let launcher = gate(json!({ "question": "q", "choices": [], "decider": { "kind": "launcher" } })).unwrap();
    assert!(matches!(launcher.decider, WorkflowGateDecider::Launcher { max_minutes: 60, .. }));
    let agent = gate(json!({
        "question": "q",
        "choices": [],
        "decider": {
            "kind": "agent",
            "prompt": { "kind": "text", "text": "Review it" },
            "chain": [{ "agent": "claude", "model": "default" }],
            "profileId": "p1"
        },
        "timeout": { "minutes": 120, "then": { "kind": "choice", "choice": "reject" } },
        "later": true
    }))
    .unwrap();
    assert!(matches!(agent.decider, WorkflowGateDecider::Agent { max_minutes: 60, .. }));
    assert_eq!(json::to_value(&agent.timeout), json!({ "minutes": 120, "then": { "kind": "choice", "choice": "reject" } }));
    assert_eq!(agent.extra["later"], true);
    for bad in [
        json!({ "question": "q", "choices": [], "decider": { "kind": "robot" } }),
        json!({ "question": "q", "choices": [{ "id": "ok", "label": "OK", "color": "pink" }] }),
        json!({ "question": "q", "choices": [], "timeout": { "minutes": 5, "then": { "kind": "retry" } } }),
    ] {
        assert!(GATE_CONFIG_SCHEMA.safe_parse(&bad).is_err(), "{bad}");
    }
    let node = json!({ "id": "g", "type": "gate", "name": "Approve", "position": { "x": 0, "y": 0 }, "config": { "question": "q", "choices": [] } });
    assert_eq!(WORKFLOW_NODE_SCHEMA.parse_as::<WorkflowNode>(&node).unwrap().node_type(), WorkflowNodeType::Gate);
}

/// handle pattern (§5.1): widened to outcome:<id> and choice:<id>, old handles unchanged
#[test]
fn handle_pattern() {
    for handle in ["success", "error", "true", "false", "default", "case:0", "case:12", "outcome:approved", "choice:reject", "outcome:a_1"] {
        assert!(WORKFLOW_HANDLE_PATTERN.test(handle), "{handle}");
    }
    let long = format!("outcome:a{}", "b".repeat(40));
    for handle in ["outcome:", "outcome:Approved", "choice:1a", "choice:a-b", "outcomes:x", "case:01", &long] {
        assert!(!WORKFLOW_HANDLE_PATTERN.test(handle), "{handle}");
    }
}

/// loop edges (§7.1): maxLoops 1–20, session defaults to continue, unknown fields kept
#[test]
fn loop_edges() {
    let plain = json!({ "id": "e", "source": "a", "sourceHandle": "success", "target": "b" });
    let edge = json!({ "id": "e", "source": "a", "sourceHandle": "outcome:changes", "target": "b", "loop": { "maxLoops": 3, "extra": 1 } });
    let edge_loop = WORKFLOW_EDGE_SCHEMA.parse_as::<WorkflowEdge>(&edge).unwrap().r#loop.unwrap();
    assert_eq!((edge_loop.max_loops, edge_loop.session), (3, WorkflowLoopSessionMode::Continue));
    assert_eq!(edge_loop.extra["extra"], 1);
    assert_eq!(WORKFLOW_EDGE_SCHEMA.parse_as::<WorkflowEdge>(&plain).unwrap().r#loop, None);
    for bad in [json!({ "maxLoops": 0 }), json!({ "maxLoops": 21 }), json!({ "maxLoops": 1.5 }), json!({ "maxLoops": 2, "session": "fork" })] {
        assert!(WORKFLOW_EDGE_SCHEMA.safe_parse(&with(plain.clone(), json!({ "loop": bad }))).is_err(), "{bad}");
    }
}

/// a workflows file mixing old and new records: both load, and a broken new field sets only its record aside
#[test]
fn a_file_mixing_old_and_new_records() {
    let old = record(json!([agent_node(base())]));
    let fresh = with(
        record(json!([
            { "id": "t", "type": "trigger.manual", "name": "Start", "position": { "x": 0, "y": 0 }, "config": { "inputs": [{ "name": "env", "type": "string" }] } },
            agent_node(with(base(), json!({ "outcomes": [{ "id": "approved" }, { "id": "changes" }] }))),
            { "id": "g", "type": "gate", "name": "Ship", "position": { "x": 0, "y": 0 }, "config": { "question": "Ship?", "choices": [{ "id": "go", "label": "Go" }] } }
        ])),
        json!({
            "id": "wf_2",
            "edges": [
                { "id": "e1", "source": "t", "sourceHandle": "success", "target": "n1" },
                { "id": "e2", "source": "n1", "sourceHandle": "outcome:changes", "target": "n1", "loop": { "maxLoops": 2 } },
                { "id": "e3", "source": "n1", "sourceHandle": "outcome:approved", "target": "g" }
            ],
            "newerTopLevel": { "kept": true }
        }),
    );
    let broken =
        with(record(json!([])), json!({ "id": "wf_3", "edges": [{ "id": "e", "source": "a", "sourceHandle": "outcome:Bad", "target": "b" }] }));
    let file = parse_workflows_file(&json!({ "version": 1, "workflows": [old, fresh, broken] })).unwrap();
    assert_eq!(file.workflows.iter().map(|workflow| workflow.id.as_str()).collect::<Vec<_>>(), ["wf_1", "wf_2"]);
    assert_eq!(file.rejected, [broken]);
    let loaded = &file.workflows[1];
    assert!(loaded.extra.contains_key("newerTopLevel"));
    assert_eq!(loaded.edges[1].r#loop.as_ref().unwrap().session, WorkflowLoopSessionMode::Continue);
    assert_eq!(loaded.nodes[2].node_type(), WorkflowNodeType::Gate);
}
