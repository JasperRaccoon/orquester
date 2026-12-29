//! Port of apps/daemon/src/workflows/agent/resume.test.ts
//!
//! Resumability: a daemon restart at EVERY phase of the agent block — the executor persisted its `WaitingOn` and died before (or right
//! after) the side effect — resumes correctly with a new executor, and a re-posted command is deduplicated by the host's receipts (same commandId).
use super::*;
use crate::workflows::agent::testing::fake_context::{
    CrashAt, FakeContext, FakePromptsOptions, SimulatedCrash, account, agent_node, fake_prompts, test_workflow,
};
use crate::workflows::agent::testing::scenario::{PickResume, RestartOptions, RestartedRun, RunOptions, Scenario, ScenarioOptions, error_of, output_of};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccount, AgentAccountAgent, Workflow};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatGoalSummary, AgentGoalStatus, ChatBusySwitchGoal, ChatBusySwitchState, ChatBusySwitchStep,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_workflows_1::workflows::contracts::SavedPromptBody;
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{AccountSteps, FakeBehaviour, FakeChatHost, FakeCommand, ProviderStep, by_account};
use std::cell::Cell;

const HOUR: i64 = 60 * 60_000;

fn alpha() -> AgentAccount {
    account(AgentAccountAgent::Claude, "a1", "alpha")
}
fn claude() -> Vec<AgentAccount> {
    vec![alpha(), account(AgentAccountAgent::Claude, "a2", "beta")]
}
fn alpha_and_codex() -> Vec<AgentAccount> {
    vec![alpha(), account(AgentAccountAgent::Codex, "c1", "cx-one")]
}
/// claude/opus, then codex/gpt-5.
fn chain() -> Value {
    json!([
        { "agent": "claude", "model": "opus", "accounts": { "strategy": "fixed" } },
        { "agent": "codex", "model": "gpt-5", "accounts": { "strategy": "fixed" } },
    ])
}
fn scenario(accounts: Vec<AgentAccount>, behaviour: FakeBehaviour) -> Scenario {
    Scenario::new(ScenarioOptions { accounts: Some(accounts), behaviour: Some(behaviour), ..Default::default() })
}
fn always(steps: Vec<ProviderStep>) -> FakeBehaviour {
    Rc::new(move |_| steps.clone())
}
fn by<const N: usize>(map: [(&str, Vec<ProviderStep>); N]) -> FakeBehaviour {
    by_account(map.map(|(key, steps)| (key, AccountSteps::from(steps))), None)
}
fn one(config: Value) -> Rc<Workflow> {
    test_workflow(vec![agent_node("n1", config, None)], Value::Null)
}
async fn execute(sc: &Scenario, fc: &FakeContext) -> Result<NodeResult> {
    let (executor, ctx) = (sc.executor(), fc.ctx.clone());
    sc.clock.drive(async move { executor.execute(ctx).await }).await
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Plain,
    Question,
    Switch,
    Handoff,
    Reset,
}

struct Setup {
    sc: Scenario,
    wf: Rc<Workflow>,
    expect_text: &'static str,
    expect_sessions: usize,
}

fn setup(kind: Kind) -> Setup {
    let done = |text| vec![ProviderStep::say(text)];
    let (sc, wf, expect_text, expect_sessions) = match kind {
        Kind::Plain => {
            let steps = vec![ProviderStep::Wait { ms: 3_000 }, ProviderStep::say("plain done")];
            (scenario(claude(), always(steps)), one(Value::Null), "plain done", 1)
        }
        Kind::Question => {
            let questions =
                json!([{ "id": "q", "header": "Q", "question": "Which?", "options": [{ "label": "x", "description": "" }] }]);
            let ask = ProviderStep::Ask { questions: json::from_value(questions).unwrap(), response_mode: None };
            (scenario(claude(), always(vec![ask, ProviderStep::say("answered")])), one(Value::Null), "answered", 1)
        }
        Kind::Switch => {
            let cut = vec![ProviderStep::say("half"), ProviderStep::Wait { ms: 5_000 }, ProviderStep::limit()];
            (scenario(claude(), by([("a1", cut), ("a2", done("switched done"))])), one(Value::Null), "switched done", 1)
        }
        Kind::Handoff => {
            let behaviour = by([("a1", vec![ProviderStep::limit()]), ("c1", done("codex done"))]);
            (scenario(alpha_and_codex(), behaviour), one(json!({ "chain": chain() })), "codex done", 2)
        }
        Kind::Reset => {
            let sc = scenario(vec![alpha()], always(Vec::new()));
            let resets_at = Date::new(sc.clock.now().get_time() + (2 * HOUR) as f64).to_iso_string().unwrap();
            let limited = Cell::new(false);
            sc.host.set_behaviour(move |_| {
                if limited.replace(true) { done("after reset") } else { vec![ProviderStep::limit_until(resets_at.clone())] }
            });
            (sc, one(json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 4 } })), "after reset", 1)
        }
    };
    Setup { sc, wf, expect_text, expect_sessions }
}

/// (scenario, phase, occurrence, `lost_ack`: resume from the entry BEFORE the crashed one: the crash lost the persist that followed the side effect).
const CASES: [(Kind, AgentPhase, usize, Option<AgentPhase>); 22] = [
    (Kind::Plain, AgentPhase::Selecting, 1, None),
    (Kind::Plain, AgentPhase::Creating, 1, None),
    (Kind::Plain, AgentPhase::Sending, 1, None),
    (Kind::Plain, AgentPhase::Watching, 1, None),
    (Kind::Plain, AgentPhase::Output, 1, None),
    // The create's answer is lost: the session exists, the persist naming it never landed.
    (Kind::Plain, AgentPhase::Sending, 1, Some(AgentPhase::Creating)),
    // The turn was posted, the persist of `watching` never landed: the re-post is deduplicated.
    (Kind::Plain, AgentPhase::Watching, 1, Some(AgentPhase::Sending)),
    (Kind::Question, AgentPhase::Answering, 1, None),
    (Kind::Question, AgentPhase::Watching, 2, Some(AgentPhase::Answering)),
    (Kind::Switch, AgentPhase::Interrupting, 1, None),
    (Kind::Switch, AgentPhase::WaitingIdle, 1, None),
    (Kind::Switch, AgentPhase::FailingOver, 1, None),
    (Kind::Switch, AgentPhase::Switching, 1, None),
    (Kind::Switch, AgentPhase::Sending, 2, Some(AgentPhase::Switching)),
    (Kind::Switch, AgentPhase::Sending, 2, None),
    (Kind::Switch, AgentPhase::Watching, 2, None),
    (Kind::Handoff, AgentPhase::HandingOff, 1, None),
    (Kind::Handoff, AgentPhase::Creating, 2, None),
    (Kind::Handoff, AgentPhase::Sending, 2, Some(AgentPhase::Creating)),
    (Kind::Reset, AgentPhase::WaitingReset, 1, None),
    (Kind::Reset, AgentPhase::FailingOver, 2, None),
    (Kind::Reset, AgentPhase::Sending, 2, None),
];

/// The newest persisted wait of `phase`.
fn pick_phase(phase: AgentPhase) -> PickResume {
    let is = move |wait: &WaitingOn| wait.as_agent().is_some_and(|wait| wait.phase == phase.as_str());
    Rc::new(move |persisted, _| persisted.iter().rev().flatten().find(|wait| is(wait)).cloned())
}

/// `restart at <phase> #<occurrence> (<kind>), the ack after <lostAck> lost`: every row of [`CASES`]
#[rt::test]
async fn restart_at_every_phase() {
    for (kind, phase, occurrence, lost_ack) in CASES {
        let name = format!("restart at {} #{occurrence} ({kind:?}), lost ack: {lost_ack:?}", phase.as_str());
        let Setup { sc, wf, expect_text, expect_sessions } = setup(kind);
        let crash_at = CrashAt::Phase { phase: phase.as_str().into(), occurrence };
        let opts = RestartOptions { pick_resume: lost_ack.map(pick_phase), ..Default::default() };
        let run = sc.run_with_restart(&wf, "n1", crash_at, opts).await.unwrap();
        assert!(run.crashed, "{name}: the scenario reached the phase");
        assert_eq!(output_of(&run.result).text, expect_text, "{name}");
        assert_eq!(sc.host.sessions.borrow().len(), expect_sessions, "{name}: no session created twice");
        let is_user = |item: &ThreadItem| matches!(item, ThreadItem::Message(message) if message.role == ThreadMessageRole::User);
        let (mut user_messages, mut commands) = (0, Vec::<FakeCommand>::new());
        for session in sc.host.sessions.borrow().values() {
            let session = session.borrow();
            user_messages += session.items.iter().filter(|item| is_user(item)).count();
            commands.extend(session.commands.iter().cloned());
        }
        let expected = if matches!(kind, Kind::Plain | Kind::Question) { 1 } else { 2 };
        assert_eq!(user_messages, expected, "{name}: restart does not submit another user message");
        if lost_ack.is_some_and(|ack| ack != AgentPhase::Creating) {
            let replay = commands.iter().find(|c| c.deduped).unwrap_or_else(|| panic!("{name}: the lost response causes a repost"));
            let original = commands.iter().find(|c| !c.deduped && c.body["commandId"] == replay.body["commandId"]);
            let original = original.unwrap_or_else(|| panic!("{name}: a repost uses the command ID emitted before the restart"));
            assert_eq!(replay.body, original.body, "{name}: the command payload is unchanged across restart");
        }
        let second = run.second.unwrap();
        assert_eq!(second.persisted.borrow().last(), Some(&None), "{name}: the resumed run clears its waitingOn");
    }
}

/// a persisted state this version cannot read ends the block interrupted
#[rt::test]
async fn an_unreadable_persisted_state() {
    let Setup { sc, wf, .. } = setup(Kind::Plain);
    let resume_from = json::from_value(json!({
        "kind": "agent", "sessionId": "", "commandId": "", "command": "turn", "baseline": null, "deadlineAt": "2026-09-28T12:00:00.000Z",
        "phase": "weird", "state": { "v": 99 },
    }));
    let fc = sc.context(&wf, "n1", RunOptions { resume_from: Some(resume_from.unwrap()), ..Default::default() });
    assert_eq!(error_of(&execute(&sc, &fc).await.unwrap()).kind, WorkflowBlockErrorKind::Interrupted);
}

/// a persisted state another build wrote odd fields into still resumes: TS only casts it, so each costs only itself
#[rt::test]
async fn odd_fields_of_a_persisted_state_cost_only_themselves() {
    let Setup { sc, wf, .. } = setup(Kind::Handoff);
    let first = sc.context(&wf, "n1", RunOptions { crash_at: Some(CrashAt::phase("watching")), ..Default::default() });
    assert!(execute(&sc, &first).await.is_err());
    let mut wait = json::to_value(first.persisted.borrow().last().unwrap());
    let state = &mut wait["state"];
    // Refused whole by the typed entry: it is read field by field and keeps its place, so the next entry is still the second.
    state["chain"][0]["accounts"]["strategy"] = json!("round-robin");
    state["chain"][0]["note"] = json!("kept");
    state["warnings"] = json!([1, "kept"]);
    state["hops"][0]["via"] = json!("teleported");
    state["memory"] = json!([]);
    state["selection"] = json!("none");
    for key in ["hopVia", "interruptFor", "loopMode", "idleSince", "reminderSent", "template"] {
        state[key] = json!({ "odd": true });
    }
    let resume_from: WaitingOn = json::from_value(wait).unwrap();
    let state = parse_state(&resume_from).unwrap();
    let agents: Vec<(&str, &str)> = state.chain.iter().map(|entry| (entry.agent.as_str(), entry.model.as_str())).collect();
    assert_eq!(agents, [("claude", "opus"), ("codex", "gpt-5")]);
    assert_eq!(state.chain[0].extra["note"], "kept");
    assert_eq!(state.warnings, ["kept"]);

    let resumed = sc.context(&wf, "n1", RunOptions { resume_from: Some(resume_from), ..Default::default() });
    let out = output_of(&execute(&sc, &resumed).await.unwrap());
    assert_eq!(out.text, "codex done");
    assert_eq!(out.hops.iter().map(|hop| hop.agent.as_str()).collect::<Vec<_>>(), ["claude", "codex"]);
}

/// a persisted state whose session had no turn keeps saying so on a rewrite: its `sessionStartTurnId` stays null
#[test]
fn a_null_session_start_turn_stays_null() {
    let mut state = json!({
        "v": 1, "phase": "watching", "startedAt": "2026-09-28T12:00:00.000Z", "deadlineAt": "2026-09-28T16:00:00.000Z", "chain": [],
        "sessionStartTurnId": null,
    });
    let read = |state: &Value| json::from_ref::<AgentBlockState>(state);
    assert_eq!(json::to_value(&read(&state).unwrap())["sessionStartTurnId"], Value::Null);
    assert_eq!(read(&state).unwrap().session_start_turn_id, Some(None));
    state["sessionStartTurnId"] = json!("t1");
    assert_eq!(read(&state).unwrap().session_start_turn_id, Some(Some("t1".into())));
    // What TS checks is still refused.
    for (key, odd) in [("startedAt", json!(5)), ("deadlineAt", Value::Null), ("chain", json!({})), ("baseline", Value::Null)] {
        let mut refused = state.clone();
        refused[key] = odd;
        assert!(read(&refused).is_err(), "{key}");
    }
}

/// the deadline is wall-clock: a resumed block does not get its maxMinutes again
#[rt::test]
async fn the_deadline_is_wall_clock() {
    let sc = scenario(claude(), always(vec![ProviderStep::Hang]));
    let wf = one(json!({ "maxMinutes": 30 }));
    let start = sc.clock.now().get_time();
    let first = sc.context(&wf, "n1", RunOptions { crash_at: Some(CrashAt::phase("watching")), ..Default::default() });
    let error = execute(&sc, &first).await.unwrap_err();
    assert!(error.downcast_ref::<SimulatedCrash>().is_some(), "{}", error.message());
    sc.clock.advance(10 * 60_000).await;
    let resume_from = first.persisted.borrow().last().unwrap().clone();
    let resumed = sc.context(&wf, "n1", RunOptions { resume_from, ..Default::default() });
    assert_eq!(error_of(&execute(&sc, &resumed).await.unwrap()).kind, WorkflowBlockErrorKind::Timeout);
    assert_eq!(sc.clock.now().get_time() - start, 30.0 * 60_000.0);
}

/// a restart while a switched chat's paused goal is to go on keeps waiting for it
#[rt::test]
async fn a_restart_while_a_switched_chats_goal_is_to_go_on() {
    let behaviour: FakeBehaviour =
        Rc::new(|turn| vec![if turn.turn_number == 1 { ProviderStep::Hang } else { ProviderStep::say("goal reached") }]);
    let sc = scenario(claude(), behaviour);
    let post = |host: Rc<FakeChatHost>, name: &'static str, mut body: Value| async move {
        let id = host.sessions_owned_by("n1")[0].borrow().id.clone();
        body["commandId"] = json!(format!("switch-{name}"));
        let opts = DaemonRequestOptions { body: Some(body), ..Default::default() };
        host.request(DaemonMethod::Post, &format!("/api/sessions/{id}/{name}"), opts).await.unwrap();
    };
    let host = sc.host.clone();
    let switches = move || {
        let session = host.sessions_owned_by("n1")[0].clone();
        session.borrow_mut().account_switch = Some(ChatBusySwitchState {
            command_id: "sw-1".into(),
            from_account_id: "a1".into(),
            to_account_id: "a2".into(),
            started_at: "2026-09-28T12:00:01.000Z".into(),
            step: ChatBusySwitchStep::Settling,
            goal: Some(ChatBusySwitchGoal::Continuing),
        });
        session.borrow_mut().goal = Some(AgentChatGoalSummary { objective: "ship".into(), status: AgentGoalStatus::Paused, continuing: false });
        rt::spawn(async move {
            post(host.clone(), "interrupt", json!({})).await;
            post(host, "account", json!({ "accountId": "a2" })).await;
        });
    };
    sc.clock.set_timeout(Box::new(switches), 1_000);
    let host = sc.host.clone();
    // The goal's minute runs from the switch's end: it goes on 50 s after that, over a minute after the switch began.
    sc.clock.set_timeout(Box::new(move || host.sessions_owned_by("n1")[0].borrow_mut().account_switch = None), 50_000);
    let host = sc.host.clone();
    let goes_on = move || {
        host.sessions_owned_by("n1")[0].borrow_mut().goal = None;
        rt::spawn(post(host, "turn", json!({ "input": "go on" })));
    };
    sc.clock.set_timeout(Box::new(goes_on), 100_000);
    // The switch is over (its last wait is the third time the block persists that it watches), the goal still paused.
    let crash_at = CrashAt::Phase { phase: "watching".into(), occurrence: 3 };
    let run = sc.run_with_restart(&one(Value::Null), "n1", crash_at, RestartOptions::default()).await.unwrap();
    assert!(run.crashed);
    assert_eq!(sc.host.sessions_owned_by("n1")[0].borrow().account_switch, None);
    let out = output_of(&run.result);
    assert_eq!((out.text.as_str(), out.account_id.as_str()), ("goal reached", "a2"));
}

// Secrets: the state the block persists (WaitingOn → run.json, unredacted) never holds a secret's value — only its marker; the POSTed body
// carries the real value, a resumed send too.
const SECRET: &str = "tok-9f8e7d6c5b4a";

fn secrets(map: &[(&str, &str)]) -> IndexMap<String, String> {
    map.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}
fn assert_never_persisted(run: &RestartedRun) {
    for fc in [&run.first, run.second.as_ref().unwrap()] {
        for persisted in fc.persisted.borrow().iter() {
            let persisted = json::stringify(&json::to_value(persisted));
            assert!(!persisted.to_lowercase().contains(SECRET), "persisted state holds the secret: {persisted}");
        }
    }
}

/// `a secret in the prompt is never persisted, and a restart at <phase> still sends the real value`: at creating and at sending
#[rt::test]
async fn a_secret_in_the_prompt_is_never_persisted() {
    for phase in [AgentPhase::Creating, AgentPhase::Sending] {
        let sc = scenario(claude(), always(vec![ProviderStep::say("deployed")]));
        let prompt = "Deploy with token {{ secrets.API_TOKEN }} under API_TOKEN now.";
        let wf = one(json!({ "prompt": { "kind": "text", "text": prompt } }));
        // A secret value equal to another secret's name must not corrupt its persisted marker.
        let extra = RunOptions { secrets: secrets(&[("API_TOKEN", SECRET), ("NAME", "API_TOKEN")]), ..Default::default() };
        let opts = RestartOptions { extra, pick_resume: None };
        let run = sc.run_with_restart(&wf, "n1", CrashAt::phase(phase.as_str()), opts).await.unwrap();
        assert!(run.crashed);
        assert_eq!(output_of(&run.result).text, "deployed");
        assert_never_persisted(&run);
        let log = sc.host.turn_log.borrow();
        assert_eq!(log.len(), 1);
        let sent = &log[0].input;
        assert!(sent.starts_with(&format!("Deploy with token {SECRET} under API_TOKEN now.")), "{sent}");
        assert!(!sent.contains('\u{e000}'), "no marker reaches the agent");
    }
}

/// a secret changed by a filter is never persisted either, and is sent as the filter makes it
#[rt::test]
async fn a_filtered_secret_is_never_persisted() {
    let pem = "tok-\"line one\"\nline {branch} two\n";
    let text = r#"{{ secrets.PEM | json }} {{ secrets.PEM | trim | upper }} {{ secrets.PEM }}{{ secrets.GONE | default("none") }}"#;
    let sc = scenario(claude(), always(vec![ProviderStep::say("Done.")]));
    let wf = one(json!({ "prompt": { "kind": "text", "text": text } }));
    let extra = RunOptions { secrets: secrets(&[("PEM", pem)]), ..Default::default() };
    let run = sc.run_with_restart(&wf, "n1", CrashAt::phase("sending"), RestartOptions { extra, pick_resume: None }).await.unwrap();
    output_of(&run.result);
    for persisted in [&run.first, run.second.as_ref().unwrap()].iter().flat_map(|fc| fc.persisted.borrow().clone()) {
        let persisted = json::stringify(&json::to_value(&persisted)).to_lowercase();
        assert!(!persisted.contains("line one") && !persisted.contains("two"), "{persisted}");
    }
    let sent = sc.host.turn_log.borrow()[0].input.clone();
    let expected = format!("{} {} {pem}none\n\n", json::stringify(&json!(pem)), pem.trim().to_uppercase());
    assert!(sent.starts_with(&expected), "{sent}");
}

/// a handoff prompt carrying the secret keeps it out of the state and sends the real value
#[rt::test]
async fn a_handoff_prompt_carrying_the_secret() {
    let used = format!("I used {}", SECRET.to_uppercase());
    let behaviour = by([("a1", vec![ProviderStep::say(used.clone()), ProviderStep::limit()]), ("c1", vec![ProviderStep::say("codex done")])]);
    let sc = scenario(alpha_and_codex(), behaviour);
    let text = "Use {{ secrets.API_TOKEN }}. {{ secrets.API_TOKEN | upper }}";
    let wf = one(json!({ "chain": chain(), "prompt": { "kind": "text", "text": text } }));
    let extra = RunOptions { secrets: secrets(&[("API_TOKEN", SECRET)]), ..Default::default() };
    let crash_at = CrashAt::Phase { phase: "creating".into(), occurrence: 2 };
    let run = sc.run_with_restart(&wf, "n1", crash_at, RestartOptions { extra, pick_resume: None }).await.unwrap();
    assert_eq!(output_of(&run.result).text, "codex done");
    assert_never_persisted(&run);
    let handoff = sc.host.turn_log.borrow().iter().find(|t| t.ref_id == "codex").unwrap().input.clone();
    assert!(handoff.starts_with(&format!("Use {SECRET}. {}\n", SECRET.to_uppercase())), "{handoff}");
    assert!(handoff.contains(&used), "{handoff}");
}

/// a secret filtered inside a saved prompt's body is kept out of a handoff's state too
#[rt::test]
async fn a_secret_filtered_inside_a_saved_prompts_body() {
    let said = format!("I used {}", SECRET.to_uppercase());
    let behaviour = by([("a1", vec![ProviderStep::say(said.clone()), ProviderStep::limit()]), ("c1", vec![ProviderStep::say("codex done")])]);
    let body = SavedPromptBody { title: "Deploy".into(), body: "Use {{ secrets.API_TOKEN | upper }}.".into() };
    let prompts = fake_prompts(FakePromptsOptions { saved: IndexMap::from([("p1".to_owned(), body)]), ..Default::default() });
    let options =
        ScenarioOptions { accounts: Some(alpha_and_codex()), behaviour: Some(behaviour), prompts: Some(prompts), ..Default::default() };
    let sc = Scenario::new(options);
    let wf = one(json!({ "chain": chain(), "prompt": { "kind": "saved", "promptId": "p1" } }));
    let run = sc.run(&wf, "n1", RunOptions { secrets: secrets(&[("API_TOKEN", SECRET)]), ..Default::default() }).await.unwrap();
    assert_eq!(output_of(&run.result).text, "codex done");
    for persisted in run.fc.persisted.borrow().iter() {
        assert!(!json::stringify(&json::to_value(persisted)).to_lowercase().contains(SECRET));
    }
    assert!(sc.host.turn_log.borrow().iter().find(|t| t.ref_id == "codex").unwrap().input.contains(&said));
}

/// a marker for a secret that no longer exists is sent as nothing
#[test]
fn a_marker_for_a_secret_that_no_longer_exists() {
    assert_eq!(reveal_secrets("a \u{e000}GONE\u{e001} b", &IndexMap::new()), "a  b");
}
