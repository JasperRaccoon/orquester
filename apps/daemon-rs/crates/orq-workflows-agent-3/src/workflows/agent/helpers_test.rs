//! Port of apps/daemon/src/workflows/agent/helpers.test.ts
//!
//! Baseline, text-boundary and wait-budget contracts used by the agent block.
use super::*;
use crate::workflows::agent::testing::fake_context::{account, agent_node, test_workflow};
use crate::workflows::agent::testing::scenario::{RunOptions, Scenario, ScenarioOptions};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccountAgent, ExpressionContext, ExpressionNodeState};
use orq_api_agent_chat_13::api_pkg::agent_chat::{LatestTurnSummary, TurnState};
use orq_chat_client_1::chat_client::TurnBaseline;
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{AccountSteps, ProviderStep, by_account};
use orq_workflows_agent_2::workflows::agent::classify::{activity_line, failure_after_baseline, is_new_turn, items_after_baseline};

fn t(s: u32) -> String {
    format!("2026-09-28T12:00:{s:02}.000Z")
}
fn msg(id: &str, text: &str, created_at: u32) -> Value {
    json!({
        "kind": "message", "id": id, "role": "assistant", "text": text, "turnId": "t1", "streaming": false,
        "createdAt": t(created_at), "updatedAt": t(1),
    })
}
fn act(id: &str, activity_kind: &str, payload: Value, summary: &str, tone: &str) -> Value {
    json!({
        "kind": "activity", "id": id, "tone": tone, "activityKind": activity_kind, "summary": summary, "payload": payload, "turnId": "t1",
        "createdAt": t(2), "updatedAt": t(2),
    })
}
fn turn(turn_id: &str, state: &str) -> Value {
    json!({
        "turnId": turn_id, "state": state, "turnCount": 1, "requestedAt": t(0), "startedAt": t(0),
        "completedAt": if state == "running" { None } else { Some(t(5)) }, "assistantMessageId": null,
    })
}
fn snap(items: Vec<Value>, turns: Vec<Value>) -> ThreadSnapshotPayload {
    let head = json!({
        "id": "s1", "projectPath": "/w/ws/app", "cwd": "/w/ws/app", "title": "t", "adapter": "claude", "refId": "claude", "accountId": "",
        "home": "system", "modelSelection": { "model": "m" }, "runtimeMode": "full-access",
        "session": { "status": "ready", "activeTurnId": null }, "turnCount": turns.len(), "seq": 1, "createdAt": t(0), "updatedAt": t(0),
    });
    json::from_value(json!({
        "head": head, "items": items, "turns": turns, "checkpoints": [], "pending": { "approvals": [], "userInputs": [] }, "roster": [],
        "seq": 1,
    }))
    .unwrap()
}
fn baseline(last_item_id: &str) -> AgentBaseline {
    let turn = TurnBaseline { turn_id: None, completed_at: None, running: false, errored: None };
    AgentBaseline { turn, last_item_id: Some(last_item_id.into()), at: t(1), session_status: None }
}

/// only failures after this block's baseline count
#[test]
fn only_failures_after_the_baseline_count() {
    let old = act("i1", "runtime.error", json!({ "message": "x", "reason": "usage_limit" }), "runtime.error", "error");
    let payload = json!({ "message": "parked", "reason": "usage_limit", "resetsAt": "2026-09-28T15:00:00Z" });
    let warning = act("i2", "runtime.warning", payload, "runtime.warning", "info");
    let baseline = baseline("i1");
    assert_eq!(failure_after_baseline(&snap(vec![old.clone()], vec![]), &baseline), None);
    let failure = failure_after_baseline(&snap(vec![old, warning], vec![]), &baseline).unwrap();
    assert_eq!(failure.resets_at.as_deref(), Some("2026-09-28T15:00:00.000Z"));
}

/// a baseline row that left the window falls back to the time cut
#[test]
fn a_baseline_row_that_left_the_window() {
    let items = snap(vec![msg("m1", "a", 1), msg("m2", "b", 3)], vec![]).items;
    let rows = items_after_baseline(&items, &baseline("gone"));
    assert_eq!(rows.iter().map(|r| r.id()).collect::<Vec<_>>(), ["m2"]);
}

/// the baseline takes the thread's latest turn over a lagging summary
#[test]
fn the_baseline_takes_the_threads_latest_turn() {
    let latest = |turn_id: &str, state, started_at: String, completed_at| LatestTurnSummary {
        turn_id: Some(turn_id.into()),
        state,
        started_at: Some(started_at),
        completed_at,
        origin: rt::Origin::new(),
    };
    let s = snap(vec![], vec![turn("t5", "completed")]);
    let mut summary = SessionSummary::default();
    summary.chat.latest_turn = Some(Some(latest("t5", TurnState::Running, t(0), None)));
    let base = take_baseline(Some(&summary), Some(&s), Date::parse(&t(9)));
    let expected = TurnBaseline { turn_id: Some("t5".into()), completed_at: Some(t(5)), running: false, errored: None };
    assert_eq!(base.turn, expected);
    let caught_up = latest("t5", TurnState::Completed, t(0), Some(t(5)));
    assert!(!is_new_turn(Some(&caught_up), &base.turn), "the lagging summary catching up is no new turn");
    assert!(is_new_turn(Some(&latest("t6", TurnState::Running, t(6), None)), &base.turn));
}

fn output_of(result: &NodeResult) -> AgentBlockOutput {
    match result {
        NodeResult::Succeeded { output: Some(output), .. } => json::from_ref(output).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// the output text is capped at 2 MiB
#[rt::test]
async fn the_output_text_is_capped() {
    let sc = Scenario::new(ScenarioOptions {
        accounts: Some(vec![account(AgentAccountAgent::Claude, "a1", None)]),
        behaviour: Some(Rc::new(|_| vec![ProviderStep::say(format!("x{}", "é".repeat(1_200_000)))])),
        ..Default::default()
    });
    let wf = test_workflow(vec![agent_node("n1", Value::Null, None)], Value::Null);
    let out = output_of(&sc.run(&wf, "n1", RunOptions::default()).await.unwrap().result);
    assert_eq!(out.text_truncated, Some(true));
    assert_eq!(out.text.len(), 2 * 1024 * 1024 - 1);
    assert!(!out.text.contains('\u{fffd}'));
}

/// the handoff reads the parent's words since the block began in the session
#[rt::test]
async fn the_handoff_reads_the_parents_words() {
    let sc = Scenario::new(ScenarioOptions {
        accounts: Some(vec![account(AgentAccountAgent::Claude, "a1", None), account(AgentAccountAgent::Codex, "c1", None)]),
        behaviour: Some(Rc::new(|_| vec![ProviderStep::say("earlier block")])),
        ..Default::default()
    });
    let chain = json!([
        { "agent": "claude", "model": "opus", "accounts": { "strategy": "fixed" } },
        { "agent": "codex", "model": "gpt-5", "accounts": { "strategy": "fixed" } },
    ]);
    let wf = test_workflow(
        vec![
            agent_node("first", json!({ "chain": chain }), "Writer"),
            agent_node("next", json!({ "session": { "kind": "continue", "fromNode": "Writer" } }), None),
        ],
        Value::Null,
    );
    let first = output_of(&sc.run(&wf, "first", RunOptions::default()).await.unwrap().result);
    let subagent = ProviderStep::Say { text: "subagent text".into(), message_kind: None, agent_id: Some("sub".into()) };
    let cut = vec![ProviderStep::say("current work"), subagent, ProviderStep::limit()];
    *sc.host.behaviour.borrow_mut() =
        by_account([("a1", AccountSteps::from(cut)), ("c1", vec![ProviderStep::say("finished")].into())], None);
    let upstream = [("Writer".to_owned(), json::to_value(&first))].into();
    output_of(&sc.run(&wf, "next", RunOptions { upstream, ..Default::default() }).await.unwrap().result);
    let handoff = sc.host.turn_log.borrow().iter().find(|turn| turn.ref_id == "codex").unwrap().input.clone();
    assert!(handoff.contains("current work"));
    assert!(!handoff.contains("earlier block") && !handoff.contains("subagent text"));
}

/// the activity line reads tool calls and assistant text, never a provider's stderr or warnings
#[test]
fn the_activity_line() {
    let sandbox = "Linux sandbox uses bubblewrap…";
    let stderr = act("w1", "runtime.warning", json!({ "message": sandbox }), sandbox, "info");
    let error = act("e1", "runtime.error", json!({ "message": "boom" }), "stderr: boom", "error");
    let output = act("o1", "tool.output", json!({ "delta": "raw bytes" }), "raw bytes", "tool");
    let tool = act("c1", "tool.started", json!({}), "Run npm test", "tool");
    let said = msg("m1", "Looking at the tests\nmore", 1);
    let line = |items, state| activity_line(&snap(items, vec![turn("t1", state)]));
    assert_eq!(line(vec![said.clone(), tool, output, stderr.clone(), error], "running").as_deref(), Some("Run npm test"));
    assert_eq!(line(vec![said, stderr.clone()], "running").as_deref(), Some("Looking at the tests"));
    assert_eq!(line(vec![stderr], "completed"), None);
}

/// An expression context with the run and project of every title test.
fn title_context(trigger: Value, nodes: &[(&str, Value)]) -> ExpressionContext {
    let state = |output: &Value| ExpressionNodeState { output: Some(output.clone()), status: "succeeded".into(), error: None };
    ExpressionContext {
        nodes: nodes.iter().map(|(name, output)| ((*name).to_owned(), state(output))).collect(),
        input: Some(Value::Null),
        trigger: Some(trigger),
        run: Some(json!({ "id": "r1", "startedAt": t(0), "workflowId": "w1", "workflowName": "Nightly", "attempt": 1 })),
        project: Some(json!({ "path": "/w/ws/app", "name": "app", "workspace": "ws", "branch": "main" })),
        ..Default::default()
    }
}
fn secrets<const N: usize>(map: [(&str, &str); N]) -> IndexMap<String, String> {
    map.map(|(name, value)| (name.to_owned(), value.to_owned())).into()
}

/// a chat title renders its {{…}} like the prompt, but never a secret's value
#[test]
fn a_chat_title_renders_its_expressions() {
    let secrets = secrets([("TOKEN", "s3cr3t-value"), ("PIN", "12")]);
    let nodes = [("Plan", json!({ "text": "Ship\n  the fix" }))];
    let ctx = title_context(json!({ "kind": "manual", "input": { "ticket": "ABC-1" } }), &nodes);
    let title = |configured: Option<&str>| render_session_title(configured, || Ok(ctx.clone()), &secrets);
    assert_eq!(title(Some("Fix {{ trigger.input.ticket }} on {{ project.branch }}")).as_deref(), Some("Fix ABC-1 on main"));
    assert_eq!(title(Some("{{ nodes.Plan.output.text }}")).as_deref(), Some("Ship the fix"), "whitespace runs become one space");
    // A secret reference renders as its placeholder, even one too short for the redactor.
    assert_eq!(title(Some("key {{ secrets.TOKEN }} / {{ secrets.PIN }}")).as_deref(), Some("key «secret:TOKEN» / «secret:PIN»"));
    // A value that carries a secret in from elsewhere is redacted.
    let leaky = || Ok(title_context(json!({ "kind": "manual", "input": "s3cr3t-value" }), &nodes));
    assert_eq!(render_session_title(Some("got {{ trigger.input }}"), leaky, &secrets).as_deref(), Some("got «secret:TOKEN»"));
    // Plain text passes through; nothing set, blank, or a render that throws → the default.
    assert_eq!(title(Some("Nightly review")).as_deref(), Some("Nightly review"));
    assert_eq!(title(None), None);
    assert_eq!(title(Some("   ")), None);
    assert_eq!(render_session_title(Some("{{ trigger.input }}"), || Err(Error::new("boom")), &secrets), None);
}

/// a chat title never shows a secret the render escaped, transformed or nested
#[test]
fn a_chat_title_never_shows_a_secret() {
    const PW: &str = "p@ss\"w\\rd";
    const PEM: &str = "-----BEGIN KEY-----\nabcd\nefgh\n-----END KEY-----";
    let ctx = title_context(
        json!({ "pw": PW, "key": PEM, PW: "as a key" }),
        &[("Fetch", json!({ "deep": { "list": [{ "token": PW }, format!("x{PEM}y")] } }))],
    );
    let secrets_of = secrets([("PW", PW), ("PEM", PEM)]);
    let title = |template: &str| render_session_title(Some(template), || Ok(ctx.clone()), &secrets_of);
    let escaped = |text: &str| json::stringify(&json!(text)).trim_matches('"').to_owned();
    let parts = [PW.to_owned(), PEM.to_owned(), escaped(PW), escaped(PEM), "p@ss".into(), "abcd".into()];
    for template in [
        "{{ trigger }}",
        "{{ trigger.pw | json }}",
        "{{ trigger.key | json }}",
        "{{ trigger.key }}",
        "{{ trigger.pw | upper }}",
        "{{ trigger | compact }}",
        "{{ nodes.Fetch.output }}",
        "{{ nodes.Fetch.output.deep.list | json }}",
        "{{ nodes }}",
    ] {
        let title = title(template).unwrap_or_else(|| panic!("{template} has no title"));
        assert!(!parts.iter().any(|part| title.contains(part)), "{template} → {title}");
        assert!(rt::re!("«secret:(PW|PEM)»", "i").test(&title), "{template} → {title}");
    }
    assert_eq!(title("{{ trigger.pw | json }}").as_deref(), Some("\"«secret:PW»\""));
    assert_eq!(title("{{ trigger.key }}").as_deref(), Some("«secret:PEM»"), "a multi-line key is one placeholder");
    assert_eq!(title("{{ trigger.pw | upper }}").as_deref(), Some("«SECRET:PW»"));
    // Text the flattening turns into a secret is redacted too.
    let spaced = || Ok(title_context(json!("open\tsesame"), &[]));
    let word = secrets([("WORD", "open sesame")]);
    assert_eq!(render_session_title(Some("{{ trigger }}"), spaced, &word).as_deref(), Some("«secret:WORD»"));
}

/// a chat title drops control and format characters
#[test]
fn a_chat_title_drops_control_characters() {
    let trigger = json!("a\u{1b}[31mred\u{07}b\u{9b}2Jc\u{202e}evil\u{200b}d\u{2066}e\u{feff}f\r\ng");
    let title = |configured: &str| {
        render_session_title(Some(configured), || Ok(title_context(trigger.clone(), &[])), &IndexMap::new())
    };
    let rendered = title("{{ trigger }}").unwrap();
    assert!(!rt::re!(r"[\p{Cc}\p{Cf}]", "u").test(&rendered), "{rendered:?}");
    assert!(rt::re!("red.*evil").test(&rendered), "{rendered:?}");
    assert_eq!(title("\u{202e}\u{200b}\u{07}"), None, "nothing printable left → the default");
}
