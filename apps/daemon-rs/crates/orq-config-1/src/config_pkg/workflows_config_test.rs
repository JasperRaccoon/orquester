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

/// Not in the TS suite: TS compares a run's loop count with the `maxLoops` its definition holds, and no count reaches one that is not there.
#[test]
fn a_loop_without_a_limit_has_none() {
    let read = |r#loop: Value| {
        let mut edge = json!({ "id": "e", "source": "a", "sourceHandle": "outcome:changes", "target": "b" });
        edge["loop"] = r#loop;
        json::from_value::<WorkflowEdge>(edge).unwrap()
    };
    let max_loops = |r#loop| read(r#loop).r#loop.unwrap().max_loops;
    for none in [json!({ "until": "done" }), json!(true), json!({ "maxLoops": { "count": 3 } })] {
        assert_eq!(max_loops(none), NO_LOOP_LIMIT);
    }
    assert_eq!((max_loops(json!({ "maxLoops": 2.5 })), max_loops(json!({ "maxLoops": null }))), (3, 0));
    let kept = json!({ "session": "new", "until": "done" });
    assert_eq!(json::to_value(&read(kept.clone()))["loop"], kept);
}

/// Not in the TS suite: one setting written differently costs that setting, not the others.
#[test]
fn an_odd_setting_leaves_the_others() {
    let record = json!({ "id": "w", "settings": { "maxConcurrent": "many", "timezone": "Europe/Madrid", "keepFailedTempDays": 9, "notify": { "onFailure": false } } });
    let settings = json::from_value::<WorkflowRecord>(record).unwrap().settings;
    assert_eq!((settings.max_concurrent, settings.timezone.as_str(), settings.keep_failed_temp_days), (2, "Europe/Madrid", 9));
    assert!(!settings.notify.on_failure);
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

// Not in the TS suite.

/// Every block type with every field, unknown keys at each level: a rewrite has the same text, key order included (the text
/// is the TS build's own output for this record).
const FULL_RECORD: &str = r##"{"id":"wf","name":"Full","description":"d","enabled":true,"revision":7,"project":{"kind":"temp","workspace":"acme","source":{"kind":"clone","url":"u","ref":"main","x":1},"x":null},"settings":{"overlap":"queue","maxConcurrent":3,"timezone":"Europe/Madrid","runTimeoutMinutes":0.5,"notify":{"onFailure":false,"onSuccess":true,"x":1},"keepFailedTempDays":0,"x":null},"nodes":[{"id":"n1","name":"A","position":{"x":-1.5,"y":2,"z":3},"disabled":false,"notes":"n","retry":{"maxTries":2,"delaySeconds":0.5,"x":1},"timeoutMinutes":1.5,"projectOverride":"/p","type":"trigger.manual","config":{"inputExample":"{}","inputs":[{"name":"a","type":"number","values":[],"required":false,"default":1.5,"description":"","multiline":false,"x":1}],"x":1},"x":null},{"id":"n2","name":"A","position":{"x":0,"y":0},"type":"trigger.schedule","config":{"preset":{"kind":"hours","every":2,"atMinute":5,"x":1},"cron":"5 */2 * * *","x":1}},{"id":"n3","name":"A","position":{"x":0,"y":0},"type":"trigger.schedule","config":{"preset":{"kind":"weekly","days":[1,0],"time":"09:30","x":1},"cron":"c"}},{"id":"n4","name":"A","position":{"x":0,"y":0},"type":"trigger.git","config":{"repo":{"kind":"url","url":"u","accountId":"a","x":1},"event":{"kind":"pull_request","actions":["merged","opened"],"baseBranches":["main"],"x":1},"x":1}},{"id":"n5","name":"A","position":{"x":0,"y":0},"type":"agent","config":{"prompt":{"kind":"saved","promptId":"p","append":"a","x":1},"session":{"kind":"continue","fromNode":"B","x":1},"profileId":"p","chain":[{"agent":"claude","model":"m","options":[{"id":"effort","value":"high","x":1},{"id":"fast","value":true}],"accounts":{"strategy":"fixed","accounts":["a"],"includeSystem":true,"maxSessionPct":80,"maxWeeklyPct":90.5,"scoped":[{"label":"Fable","maxPct":50,"onlyForModels":["m"],"x":1}],"soonestResetWindow":"session","leastUsedMetric":"weekly","unknownUsage":"exclude","x":1},"x":1}],"autonomyNote":false,"whenOnlyWatchLoopsRemain":"wait","whenAllBurnt":{"kind":"wait-for-reset","maxWaitHours":1.5,"x":1},"maxMinutes":10,"outcomes":[{"id":"ok","label":"OK","description":"d","x":1}],"outputs":[{"name":"o","type":"json","values":["v"],"required":false,"description":"d","x":1}],"x":1}},{"id":"n6","name":"A","position":{"x":0,"y":0},"type":"code","config":{"source":"s","timeoutMinutes":2,"memoryMb":64,"x":1}},{"id":"n7","name":"A","position":{"x":0,"y":0},"type":"shell","config":{"script":"s","shell":"sh","env":[{"name":"n","value":"v","x":1}],"timeoutMinutes":2,"x":1}},{"id":"n8","name":"A","position":{"x":0,"y":0},"type":"http","config":{"method":"PATCH","url":"u","headers":[{"name":"n","value":"v"}],"query":[],"body":{"kind":"text","value":"v","contentType":"c","x":1},"timeoutSeconds":2,"successStatuses":[200,404],"followRedirects":false,"x":1}},{"id":"n9","name":"A","position":{"x":0,"y":0},"type":"if","config":{"combine":"any","rules":[{"left":"l","op":"isNotEmpty","right":"r","x":1}],"x":1}},{"id":"n10","name":"A","position":{"x":0,"y":0},"type":"switch","config":{"cases":[{"label":"l","combine":"any","rules":[{"left":"l","op":"gte"}],"x":1}],"fallback":false,"x":1}},{"id":"n11","name":"A","position":{"x":0,"y":0},"type":"merge","config":{"mode":"first","x":1}},{"id":"n12","name":"A","position":{"x":0,"y":0},"type":"stop","config":{"as":"failure","message":"m","value":"v","x":1}},{"id":"n13","name":"A","position":{"x":0,"y":0},"type":"wait","config":{"kind":"until","time":"23:59","timezone":"UTC","x":1}},{"id":"n14","name":"A","position":{"x":0,"y":0},"type":"gate","config":{"question":"q","details":"d","choices":[{"id":"a","label":"A","color":"primary","comment":"required","x":1}],"decider":{"kind":"agent","prompt":{"kind":"text","text":"t","x":1},"chain":[{"agent":"codex","model":"m","accounts":{"strategy":"least-used","includeSystem":false,"soonestResetWindow":"weekly","leastUsedMetric":"max","unknownUsage":"last"}}],"profileId":"p","maxMinutes":5,"x":1},"timeout":{"minutes":0.5,"then":{"kind":"fail","x":1},"x":1},"x":1}},{"id":"n15","name":"A","position":{"x":0,"y":0},"type":"workflow","config":{"workflowId":"w","input":"i","x":1}},{"id":"n16","name":"A","position":{"x":0,"y":0},"type":"note","config":{"text":"","color":"neutral","x":1}}],"edges":[{"id":"e","source":"n1","sourceHandle":"case:3","target":"n2","loop":{"maxLoops":20,"session":"new","x":1},"x":null}],"pinned":{"3":null,"n1":{"b":1,"a":2}},"createdAt":"2026-10-18T00:00:00.000Z","updatedAt":"2026-10-18T00:00:00+02:00","9":"index keys come last here","zNew":null}"##;

#[test]
fn a_full_record_is_written_back_word_for_word() {
    // JS puts an index-like key first, whatever its place in the text.
    let text = FULL_RECORD.replacen(r#","9":"index keys come last here""#, "", 1);
    let expected = format!(r#"{{"9":"index keys come last here",{}"#, &text[1..]);
    let raw = json::parse(&format!(r#"{{"zzz":{{"b":1,"a":2}},"workflows":[{FULL_RECORD}],"version":1}}"#)).unwrap();
    let file = parse_workflows_file(&raw).unwrap();
    assert_eq!((file.workflows.len(), file.rejected.len()), (1, 0));
    assert_eq!(json::stringify(&file.workflows[0]), expected);
    assert_eq!(json::stringify(&file.extra), r#"{"zzz":{"b":1,"a":2}}"#);
}

/// A definition frozen in a run by an older build is only cast in TS: a field the schema has a default for may be missing.
#[test]
fn a_cast_record_reads_without_the_fields_that_have_defaults() {
    let gate_config = json!({ "question": "q", "choices": [{ "id": "a", "label": "A" }], "decider": { "kind": "launcher" } });
    let node = |r#type: &str, config: Value| with(agent_node(config), json!({ "type": r#type }));
    let bare = record(json!([
        node("agent", base()),
        node("trigger.schedule", json!({ "preset": { "kind": "hours", "every": 1 }, "cron": "c" })),
        node("trigger.git", json!({ "repo": { "kind": "project" }, "event": { "kind": "push" } })),
        node("trigger.git", json!({ "repo": { "kind": "project" }, "event": { "kind": "release" } })),
        node("shell", json!({ "script": "s" })),
        node("http", json!({ "url": "u" })),
        node("if", json!({ "rules": [{ "left": "l", "op": "exists" }] })),
        node("switch", json!({ "cases": [{ "label": "l", "rules": [{ "left": "l", "op": "exists" }] }] })),
        node("merge", json!({})),
        node("stop", json!({})),
        node("gate", gate_config),
        node("note", json!({})),
    ]));
    let edge = json!({ "id": "e", "source": "a", "sourceHandle": "success", "target": "b", "loop": { "maxLoops": 2 } });
    let bare = with(bare, json!({ "edges": [edge] }));
    let parsed: WorkflowRecord = WORKFLOW_RECORD_SCHEMA.parse_as(&bare).unwrap();
    assert_eq!(json::from_value::<WorkflowRecord>(bare).unwrap(), parsed);
    let mut head = record(json!([]));
    head.as_object_mut().unwrap().remove("nodes");
    assert_eq!(json::from_ref::<WorkflowRecord>(&head).unwrap(), WORKFLOW_RECORD_SCHEMA.parse_as(&head).unwrap());
}

/// readAccountPolicy: what does not parse reads as absent, item by item; unknown keys are kept.
#[test]
fn an_account_policy_is_read_field_by_field() {
    let read = |value: Value| read_account_policy(Some(&value)).map(|policy| json::stringify(&policy));
    let defaults = r#""soonestResetWindow":"weekly","leastUsedMetric":"max","unknownUsage":"last""#;
    assert_eq!(
        read(json!({
            "later": [1], "strategy": "cheapest", "accounts": ["a", "", 3, "b"], "includeSystem": true, "maxSessionPct": 101, "maxWeeklyPct": 0,
            "scoped": [{ "label": "", "maxPct": 1 }, { "label": "Fable", "maxPct": 50, "x": 1 }, null]
        })),
        Some(format!(
            r#"{{"strategy":"least-used","accounts":["a","b"],"includeSystem":true,"maxWeeklyPct":0,"scoped":[{{"label":"Fable","maxPct":50,"x":1}}],{defaults},"later":[1]}}"#
        ))
    );
    assert_eq!(read(json!({ "accounts": "a", "scoped": null })), Some(format!(r#"{{"strategy":"least-used","includeSystem":false,{defaults}}}"#)));
    assert_eq!(read(json!([])), None);
    assert_eq!(read_account_policy(None), None);
}

/// workflow-state.json: entries that do not parse are dropped, the rest keep their nulls and unknown keys.
#[test]
fn the_state_file_drops_only_bad_entries() {
    let cursor = r#"{"cron":"c","timezone":"UTC","nextRunAt":null,"lastFiredAt":null,"x":1}"#;
    let git = r#"{"repoKey":"r","eventKey":"e","baselined":false,"seen":{},"fired":[],"lastPollAt":null,"lastError":null,"failures":0,"x":1}"#;
    let raw = json::parse(&format!(
        r#"{{"version":9,"x":1,"schedules":{{"a:b":{cursor},"bad":{{"cron":"c","timezone":"UTC"}}}},"git":{{"g":{{"x":1,"eventKey":"e","repoKey":"r"}}}},"cooldowns":[1],"etags":{{"u":{{"etag":"e","x":1}},"v":{{"body":null,"etag":"f"}},"w":{{}}}}}}"#
    ));
    assert_eq!(
        json::stringify(&parse_workflow_state_file(&raw.unwrap())),
        format!(r#"{{"version":1,"schedules":{{"a:b":{cursor}}},"git":{{"g":{git}}},"cooldowns":{{}},"etags":{{"u":{{"etag":"e"}},"v":{{"etag":"f","body":null}}}}}}"#)
    );
    assert_eq!(parse_workflow_state_file(&json!([])), create_default_workflow_state_file());
}

/// workflow-secrets.json: what this build cannot read is written back verbatim, under the accepted entries.
#[test]
fn the_secrets_file_keeps_what_it_cannot_read() {
    let entry = json!({ "value": "v", "updatedAt": STAMP, "x": 1 });
    let raw = json!({
        "newer": [1],
        "workflows": { "w": { "lower": 1, "OK": entry }, "empty": {}, "odd": 5, "": { "A": entry }, "aside": { "A": null } },
        "global": { "bad name": entry, "GOOD": entry, "NO_DATE": { "value": "v" } }
    });
    let file = parse_workflow_secrets_file(&raw).unwrap();
    assert_eq!(file.global.keys().collect::<Vec<_>>(), ["GOOD"]);
    assert_eq!(file.workflows.keys().collect::<Vec<_>>(), ["w"]);
    let e = json::stringify(&entry);
    assert_eq!(
        json::stringify(&serialize_workflow_secrets_file(&file)),
        format!(
            r#"{{"newer":[1],"version":1,"global":{{"bad name":{e},"NO_DATE":{{"value":"v"}},"GOOD":{e}}},"workflows":{{"w":{{"lower":1,"OK":{e}}},"odd":5,"":{{"A":{e}}},"aside":{{"A":null}}}}}}"#
        )
    );
    for bad in [json!(null), json!([]), json!({ "version": 2 }), json!({ "global": null }), json!({ "workflows": [] })] {
        assert_eq!(parse_workflow_secrets_file(&bad).unwrap_err().message(), "Not a version-1 workflow secrets file", "{bad}");
    }
    assert!(parse_workflow_secrets_file(&json!({})).is_ok());
}
