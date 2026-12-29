//! Port of apps/daemon/src/workflows/agent/failover.test.ts
//!
//! The failover matrix: a usage limit or an auth failure never fails the block while an eligible candidate remains in its chain.
use super::*;
use crate::workflows::agent::testing::fake_context::{MemoryCooldowns, account, agent_node, static_accounts, static_usage, test_workflow};
use crate::workflows::agent::testing::scenario::{RunOptions, Scenario, ScenarioOptions, ScenarioRun, error_of, output_of, run_one};
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountAgent, AgentUsage, UsageAccount, UsageAggregate, UsageAggregateStrategy, UsageResponse, UsageWindow,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, TurnState};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_workflows_agent_1::workflows::agent::failover::empty_memory as new_memory;
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{
    AccountSteps, BackgroundStep, DEFAULT_FAKE_AGENTS, FakeAgent, FakeBehaviour, FakeChatHost, FakeChatHostOptions, FakeModel, LimitStep,
    ProviderStep, by_account,
};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use std::cell::Cell;
use std::collections::BTreeSet;

const HOUR: i64 = 60 * 60_000;

fn alpha() -> AgentAccount {
    account(AgentAccountAgent::Claude, "a1", "alpha")
}
fn claude() -> Vec<AgentAccount> {
    vec![alpha(), account(AgentAccountAgent::Claude, "a2", "beta"), account(AgentAccountAgent::Claude, "a3", "gamma")]
}
fn codex() -> [AgentAccount; 2] {
    [account(AgentAccountAgent::Codex, "c1", "cx-one"), account(AgentAccountAgent::Codex, "c2", "cx-two")]
}
fn chain(entries: &[(&str, &str)]) -> Value {
    let entry = |(agent, model): &(&str, &str)| json!({ "agent": agent, "model": model, "accounts": { "strategy": "fixed" } });
    entries.iter().map(entry).collect()
}
/// claude/opus, then codex/gpt-5.
fn claude_then_codex() -> Value {
    chain(&[("claude", "opus"), ("codex", "gpt-5")])
}
fn scenario(accounts: Vec<AgentAccount>, behaviour: FakeBehaviour) -> Scenario {
    Scenario::new(ScenarioOptions { accounts: Some(accounts), behaviour: Some(behaviour), ..Default::default() })
}
fn by<const N: usize>(map: [(&str, Vec<ProviderStep>); N]) -> FakeBehaviour {
    by_account(map.map(|(key, steps)| (key, AccountSteps::from(steps))), None)
}
fn silent() -> FakeBehaviour {
    Rc::new(|_| Vec::new())
}
/// A limit on each of the first `limits` turns, then `text`; the counter says how many turns ran.
fn limits_then(sc: &Scenario, limits: usize, text: &'static str, limit: impl Fn() -> ProviderStep + 'static) -> Rc<Cell<usize>> {
    let calls = Rc::new(Cell::new(0));
    let counted = calls.clone();
    sc.host.set_behaviour(move |_| {
        counted.set(counted.get() + 1);
        if counted.get() <= limits { vec![limit()] } else { ok(text) }
    });
    calls
}
async fn output(sc: &Scenario, config: Value) -> AgentBlockOutput {
    output_of(&run_one(sc, config, RunOptions::default()).await.result)
}
fn detail_hops(error: &WorkflowBlockError) -> Vec<AgentHop> {
    json::from_ref(&error.detail.as_ref().unwrap()["hops"]).unwrap()
}
fn ok(text: &str) -> Vec<ProviderStep> {
    vec![ProviderStep::say(text)]
}
fn finished() -> Vec<ProviderStep> {
    ok("finished")
}
fn limit_at(sc: &Scenario, in_ms: i64) -> String {
    Date::new(sc.clock.now().get_time() + in_ms as f64).to_iso_string().unwrap()
}
fn hops(out: &AgentBlockOutput) -> Vec<(&str, &str, &str)> {
    out.hops.iter().map(|h| (h.agent.as_str(), h.account_id.as_str(), h.via.as_str())).collect()
}
fn sessions(sc: &Scenario) -> usize {
    sc.host.sessions.borrow().len()
}
/// What the first turn of `ref_id`'s agent was asked.
fn asked(sc: &Scenario, ref_id: &str) -> String {
    sc.host.turn_log.borrow().iter().find(|t| t.ref_id == ref_id).unwrap().input.clone()
}
fn until_of(cooldowns: &MemoryCooldowns, key: &str) -> Option<String> {
    cooldowns.entries.borrow().get(key).map(|cooldown| cooldown.until.clone())
}

/// The same-family switch of step 3: interrupt, idle, `/account`, the continue message; the session kept.
fn assert_switched(sc: &Scenario, out: &AgentBlockOutput, accounts: &[&str]) {
    assert_eq!(sessions(sc), 1, "the session is kept");
    let expected: Vec<_> =
        accounts.iter().enumerate().map(|(i, id)| ("claude", *id, if i == 0 { "initial" } else { "switched" })).collect();
    assert_eq!(hops(out), expected);
    let session = sc.host.session(&out.session_id);
    let session = session.borrow();
    let switches: Vec<&Value> =
        session.commands.iter().filter(|c| c.name == "account" && !c.deduped).map(|c| &c.body["accountId"]).collect();
    assert_eq!(switches, accounts[1..]);
    for hop in &out.hops[..out.hops.len() - 1] {
        assert_eq!(hop.reason, Some(AgentFailureReason::UsageLimit));
    }
}

/// limit at create (the provider never starts): switch account in the same session
#[rt::test]
async fn limit_at_create() {
    let limit = ProviderStep::Limit(LimitStep { at_start: true, ..Default::default() });
    let sc = scenario(claude(), by([("a1", vec![limit]), ("a2", ok("done on beta"))]));
    let out = output(&sc, Value::Null).await;
    assert_eq!(out.text, "done on beta");
    assert_eq!(out.account_id, "a2");
    assert_switched(&sc, &out, &["a1", "a2"]);
}

/// limit mid-turn: the partial work stays in the session and the new account continues it
#[rt::test]
async fn limit_mid_turn() {
    let partial = vec![ProviderStep::say("half done"), ProviderStep::Wait { ms: 30_000 }, ProviderStep::limit()];
    let sc = scenario(claude(), by([("a1", partial), ("a2", ok("rest done"))]));
    let out = output(&sc, Value::Null).await;
    assert_eq!(out.text, "rest done");
    assert_switched(&sc, &out, &["a1", "a2"]);
}

/// limit while parked (Claude's warning, turn still running): cooled until resetsAt, interrupted, switched
#[rt::test]
async fn limit_while_parked() {
    let sc = scenario(claude(), silent());
    let resets_at = limit_at(&sc, 3 * HOUR);
    let parked = ProviderStep::Limit(LimitStep { parked: true, resets_at: Some(resets_at.clone()), ..Default::default() });
    *sc.host.behaviour.borrow_mut() = by([("a1", vec![ProviderStep::say("working"), parked]), ("a2", finished())]);
    let out = output(&sc, Value::Null).await;
    assert_switched(&sc, &out, &["a1", "a2"]);
    assert_eq!(out.hops[0].resets_at.as_ref(), Some(&resets_at));
    let cooldown = sc.cooldowns.entries.borrow()["claude:a1"].clone();
    assert_eq!(cooldown.until, resets_at);
    assert_eq!(cooldown.reason, AccountCooldownReason::UsageLimit);
    let first = sc.host.session(&out.session_id).borrow().turns[0].state;
    assert_eq!(first, TurnState::Interrupted, "the parked turn was interrupted");
}

/// limit during background work: the whole thread is interrupted, then switched
#[rt::test]
async fn limit_during_background_work() {
    let helpers = BackgroundStep { steps: vec![ProviderStep::Wait { ms: 40_000 }, ProviderStep::limit()], ..Default::default() };
    let spawned = vec![ProviderStep::say("spawned helpers"), ProviderStep::Background(helpers)];
    let sc = scenario(claude(), by([("a1", spawned), ("a2", ok("helpers redone"))]));
    let out = output(&sc, Value::Null).await;
    assert_eq!(out.text, "helpers redone");
    assert_switched(&sc, &out, &["a1", "a2"]);
    let session = sc.host.session(&out.session_id);
    let names_a_turn = session.borrow().commands.iter().any(|c| c.name == "interrupt" && c.body.contains_key("turnId"));
    assert!(!names_a_turn, "the interrupt never names a turn");
}

/// a switch refused once (something still in flight) waits for idle again, then switches
#[rt::test]
async fn a_switch_refused_once() {
    let sc = scenario(claude(), by([("a1", vec![ProviderStep::limit()]), ("a2", finished())]));
    sc.host.refuse_account_switches.set(1);
    let out = output(&sc, Value::Null).await;
    assert_eq!(sessions(&sc), 1);
    assert_eq!(out.account_id, "a2");
}

/// a switch the host keeps refusing hands off to a NEW session on the same agent's next account
#[rt::test]
async fn a_switch_the_host_keeps_refusing() {
    let sc = scenario(claude(), by([("a1", vec![ProviderStep::say("partial"), ProviderStep::limit()]), ("a2", ok("new session done"))]));
    sc.host.refuse_account_switches.set(10);
    let out = output(&sc, Value::Null).await;
    assert_eq!(out.text, "new session done");
    assert_eq!(sessions(&sc), 2);
    assert_eq!(hops(&out), [("claude", "a1", "initial"), ("claude", "a2", "handoff")]);
}

fn alpha_and_codex() -> Vec<AgentAccount> {
    [alpha()].into_iter().chain(codex()).collect()
}

/// cross-family handoff: a new session with the handoff prompt (original prompt, notice, last messages, git status)
#[rt::test]
async fn cross_family_handoff() {
    let cut = vec![ProviderStep::say("I changed src/app.ts"), ProviderStep::say("Next: tests"), ProviderStep::limit()];
    let sc = scenario(alpha_and_codex(), by([("a1", cut), ("c1", ok("codex finished"))]));
    let config = json!({ "chain": claude_then_codex(), "prompt": { "kind": "text", "text": "Fix issue #7." } });
    let extra = RunOptions { git_status: Some(" M src/app.ts\n?? src/new.ts\n".into()), ..Default::default() };
    let out = output_of(&run_one(&sc, config, extra).await.result);
    assert_eq!((out.text.as_str(), out.agent.as_str(), out.account_id.as_str()), ("codex finished", "codex", "c1"));
    assert_eq!(sessions(&sc), 2);
    assert_eq!(hops(&out), [("claude", "a1", "initial"), ("codex", "c1", "handoff")]);
    let handoff = asked(&sc, "codex");
    assert!(handoff.starts_with("Fix issue #7.\n\n"), "the original prompt first");
    assert!(handoff.contains("A previous agent (claude) was cut off by a usage limit."));
    assert!(handoff.contains("I changed src/app.ts\n\nNext: tests"), "the previous agent's messages");
    assert!(handoff.contains(" M src/app.ts\n?? src/new.ts"), "git status --short");
    let calls = sc.host.calls.borrow();
    let create = calls.iter().filter(|c| c.method == DaemonMethod::Post && c.path == "/api/sessions").nth(1).unwrap();
    let create = create.body.as_ref().unwrap();
    assert_eq!(create["owner"], json!({ "kind": "workflow", "workflowId": "wf-1", "runId": "run-1", "nodeId": "n1" }), "the same owner");
    assert_eq!(create["accountId"], "c1");
}

/// an auth handoff says the login failed and never passes the provider's error text as the agent's messages
#[rt::test]
async fn an_auth_handoff() {
    let refused = vec![
        ProviderStep::say("I changed src/app.ts"),
        ProviderStep::say("Invalid API key · Please run /login"),
        ProviderStep::Auth { message: None },
    ];
    let sc = scenario(alpha_and_codex(), by([("a1", refused), ("c1", ok("codex finished"))]));
    let out = output(&sc, json!({ "chain": claude_then_codex(), "prompt": { "kind": "text", "text": "Fix issue #7." } })).await;
    assert_eq!(out.agent, "codex");
    let handoff = asked(&sc, "codex");
    assert_eq!(out.hops[0].reason, Some(AgentFailureReason::Auth));
    assert!(handoff.contains("login failed"));
    assert!(!handoff.contains("usage limit"));
    assert!(handoff.contains("I changed src/app.ts"), "the real assistant message is kept");
    assert!(!handoff.contains("Invalid API key"), "the provider's auth error is not a message of the agent");
}

/// the handoff caps the previous messages at 32 KiB (newest kept) and git status at 8 KiB
#[rt::test]
async fn the_handoff_caps_its_parts() {
    let big = format!("old {}", "x".repeat(40 * 1024));
    let cut = vec![ProviderStep::say(big), ProviderStep::say("NEWEST"), ProviderStep::limit()];
    let sc = scenario(alpha_and_codex(), by([("a1", cut), ("c1", finished())]));
    let extra = RunOptions { git_status: Some("M f\n".repeat(4 * 1024)), ..Default::default() };
    run_one(&sc, json!({ "chain": claude_then_codex() }), extra).await;
    let handoff = asked(&sc, "codex");
    assert!(handoff.contains("NEWEST"));
    assert!(handoff.len() < 32 * 1024 + 8 * 1024 + 2 * 1024);
}

/// the handoff carries less into a small context window: what the window leaves after the prompt (newest kept)
#[rt::test]
async fn the_handoff_carries_less_into_a_small_window() {
    let small = FakeModel { is_default: true, context_window: Some(30_000), ..FakeModel::new("oc/small", "Small") };
    let mut agents: Vec<FakeAgent> = DEFAULT_FAKE_AGENTS.iter().filter(|a| a.id != "opencode").cloned().collect();
    agents.push(FakeAgent::new("opencode", "OpenCode", AgentAdapterId::Opencode, vec![small]));
    let cut = vec![ProviderStep::say(format!("old {}", "x".repeat(20 * 1024))), ProviderStep::say("NEWEST"), ProviderStep::limit()];
    let sc = Scenario::new(ScenarioOptions {
        agents: Some(agents),
        accounts: Some(vec![alpha()]),
        behaviour: Some(by([("a1", cut), ("opencode", finished())])),
        ..Default::default()
    });
    let prompt = "Fix issue #7.";
    let config = json!({ "chain": chain(&[("claude", "opus"), ("opencode", "oc/small")]), "prompt": { "kind": "text", "text": prompt } });
    run_one(&sc, config, RunOptions::default()).await;
    let handoff = asked(&sc, "opencode");
    assert!(handoff.starts_with(&format!("{prompt}\n\n")) && handoff.contains("NEWEST"));
    // 30k model window, with its reply reserve, prompt, preamble and git section kept free.
    let budget = 3_747;
    let carried = rt::re!(r"The previous agent's last messages \(the oldest part cut\):\n\n([\s\S]*?)\n\n`git status").exec(&handoff);
    let carried = carried.unwrap_or_else(|| panic!("{handoff}")).str(1);
    assert!(carried.ends_with("NEWEST") && carried.len() <= budget, "only the window's share, newest kept");
}

/// OpenCode has no accounts: a limit goes to the next chain entry
#[rt::test]
async fn opencode_has_no_accounts() {
    let sc = scenario(claude(), by([("opencode", vec![ProviderStep::limit()]), ("a1", ok("claude took over"))]));
    let out = output(&sc, json!({ "chain": chain(&[("opencode", "oc/model"), ("claude", "opus")]) })).await;
    assert_eq!(out.text, "claude took over");
    assert_eq!(sc.host.command_count("account"), 0, "no account switch on OpenCode");
    assert!(until_of(&sc.cooldowns, "opencode:provider:oc").is_some(), "the answering provider owns the cooldown");
    assert_eq!(until_of(&sc.cooldowns, "opencode:system"), None, "other OpenCode providers stay eligible");
    assert_eq!(hops(&out), [("opencode", "system", "initial"), ("claude", "a1", "handoff")]);
}

/// chain exhausted: fails all_burnt with every hop and skip
#[rt::test]
async fn chain_exhausted() {
    let accounts = [alpha(), account(AgentAccountAgent::Claude, "a2", "beta")].into_iter().chain(codex()).collect();
    let sc = scenario(accounts, Rc::new(|_| vec![ProviderStep::limit()]));
    let result = run_one(&sc, json!({ "chain": claude_then_codex() }), RunOptions::default()).await.result;
    let error = error_of(&result);
    assert_eq!(error.kind, WorkflowBlockErrorKind::AllBurnt);
    let hops = detail_hops(error);
    assert_eq!(hops.iter().map(|h| h.account_id.as_str()).collect::<Vec<_>>(), ["a1", "a2", "c1", "c2"]);
    assert!(hops.iter().all(|h| h.reason == Some(AgentFailureReason::UsageLimit)));
    let skipped: Vec<AccountSkip> = json::from_ref(&error.detail.as_ref().unwrap()["skipped"]).unwrap();
    let skipped: BTreeSet<&str> = skipped.iter().map(|s| s.account_id.as_str()).collect();
    assert_eq!(skipped, BTreeSet::from(["a1", "a2", "c1", "c2"]));
}

/// wait-for-reset: waits until the earliest reset, then resumes in the same session on that account
#[rt::test]
async fn wait_for_reset() {
    let sc = scenario(vec![alpha()], silent());
    let resets_at = limit_at(&sc, 2 * HOUR);
    let limit = ProviderStep::limit_until(resets_at.clone());
    limits_then(&sc, 1, "after the reset", move || limit.clone());
    let config = json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 5 }, "maxMinutes": 60 });
    let ScenarioRun { result, fc } = run_one(&sc, config, RunOptions::default()).await;
    let out = output_of(&result);
    assert_eq!(out.text, "after the reset");
    assert_eq!(sessions(&sc), 1);
    assert_eq!(hops(&out), [("claude", "a1", "initial"), ("claude", "a1", "resumed")]);
    let session = sc.host.session(&out.session_id);
    let resumed = session.borrow().commands.iter().rfind(|c| c.name == "turn").unwrap().body["input"].as_str().unwrap().to_owned();
    assert!(resumed.contains("reset"), "the resume says the limit reset");
    assert!(!resumed.contains("another account"), "the account never moved");
    assert!(sc.clock.now().get_time() >= date::parse(&resets_at));
    let shown = Some(Some(resets_at));
    assert!(fc.updates.borrow().iter().any(|u| u.waiting_until == shown), "the block shows what it waits for");
    let waits = |p: &Option<WaitingOn>| p.as_ref().and_then(WaitingOn::as_agent).is_some_and(|wait| wait.phase == "waiting-reset");
    assert!(fc.persisted.borrow().iter().any(waits), "the wait is persisted");
}

/// a user who moves the chat during a wait for a reset is not moved away again
#[rt::test]
async fn a_user_who_moves_the_chat_during_a_wait() {
    let sc = scenario(claude()[..2].to_vec(), silent());
    let limits = RefCell::new([2, 3].map(|hours| ProviderStep::limit_until(limit_at(&sc, hours * HOUR))).to_vec());
    sc.host.set_behaviour(move |_| limits.borrow_mut().pop().map_or_else(|| ok("on the user's account"), |limit| vec![limit]));
    let host = sc.host.clone();
    let moves = move || {
        rt::spawn(async move {
            let id = host.sessions_owned_by("n1")[0].borrow().id.clone();
            let body = Some(json!({ "commandId": "user-account", "accountId": "a1" }));
            let opts = DaemonRequestOptions { body, ..Default::default() };
            host.request(DaemonMethod::Post, &format!("/api/sessions/{id}/account"), opts).await.unwrap();
        });
    };
    sc.clock.set_timeout(Box::new(moves), HOUR);
    let out = output(&sc, json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 5 } })).await;
    assert_eq!(out.text, "on the user's account");
    assert_eq!(hops(&out), [("claude", "a1", "initial"), ("claude", "a2", "switched"), ("claude", "a1", "switched")]);
}

/// wait-for-reset refuses a reset beyond maxWaitHours measured from the first wait
#[rt::test]
async fn wait_for_reset_is_bounded_from_the_first_wait() {
    let sc = scenario(vec![account(AgentAccountAgent::Claude, "a1", None)], silent());
    let started_at = sc.clock.now().get_time();
    let clock = sc.clock.clone();
    let calls = limits_then(&sc, 2, "must not get another wait budget", move || {
        ProviderStep::limit_until(Date::new(clock.now().get_time() + (3 * HOUR) as f64).to_iso_string().unwrap())
    });
    let config = json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 5 } });
    let result = run_one(&sc, config, RunOptions::default()).await.result;
    assert_eq!(error_of(&result).kind, WorkflowBlockErrorKind::AllBurnt);
    assert_eq!(calls.get(), 2);
    let elapsed = (sc.clock.now().get_time() - started_at) as i64;
    assert!((3 * HOUR..4 * HOUR).contains(&elapsed), "waited {elapsed} ms");
}

/// an auth failure skips the account (1 h cooldown, unusable for the run) and fails over
#[rt::test]
async fn an_auth_failure_skips_the_account() {
    let sc = scenario(claude(), by([("a1", vec![ProviderStep::Auth { message: None }]), ("a2", finished())]));
    let out = output(&sc, Value::Null).await;
    assert_eq!(out.account_id, "a2");
    assert_eq!(out.hops[0].reason, Some(AgentFailureReason::Auth));
    let continued = sc.host.turn_log.borrow().last().unwrap().input.clone();
    assert!(continued.contains("login failed"));
    assert!(!continued.contains("usage limit"));
    let cooldown = sc.cooldowns.entries.borrow()["claude:a1"].clone();
    assert_eq!(cooldown.reason, AccountCooldownReason::Auth);
    assert_eq!(date::parse(&cooldown.until), date::parse(&cooldown.set_at) + HOUR as f64);
}

/// wait-for-reset never waits for an account whose login was refused: the block fails at once
#[rt::test]
async fn wait_for_reset_never_waits_for_a_refused_login() {
    let sc = scenario(vec![alpha()], by([("a1", vec![ProviderStep::Auth { message: None }])]));
    let start = sc.clock.now().get_time();
    let config = json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 5 } });
    let result = run_one(&sc, config, RunOptions::default()).await.result;
    assert_eq!(error_of(&result).kind, WorkflowBlockErrorKind::AllBurnt);
    assert!(sc.clock.now().get_time() - start < HOUR as f64);
}

/// an account whose limit was reset early is tried again in the same block, once
#[rt::test]
async fn an_early_reset_lets_an_account_be_tried_again_once() {
    let sc = scenario(claude().into_iter().take(2).collect(), silent());
    let resets_at = limit_at(&sc, 5 * HOUR);
    // Every limit names a reset 5 h away, while each usage reading (a minute into the turn) says 3 %.
    let (clock, usage) = (sc.clock.clone(), sc.usage.clone());
    sc.host.set_behaviour(move |_| {
        let (now, usage, session_reset) = (clock.now().get_time() as i64 + 60_000, usage.clone(), resets_at.clone());
        let read = move || {
            let as_of = Some(date::iso(now));
            let row = |id: &str| UsageAccount {
                id: id.into(),
                available: true,
                session: Some(UsageWindow { percent: 3.0, resets_at: Some(session_reset.clone()), ..Default::default() }),
                as_of: as_of.clone(),
                ..Default::default()
            };
            let accounts = Some(vec![row("a1"), row("a2")]);
            let agent = AgentUsage { id: "claude".into(), available: true, as_of: as_of.clone(), accounts, ..Default::default() };
            *usage.current.borrow_mut() = UsageResponse { agents: vec![agent] };
        };
        clock.set_timeout(Box::new(read), 60_000);
        vec![ProviderStep::Wait { ms: 3 * 60_000 }, ProviderStep::limit_until(resets_at.clone())]
    });
    let result = run_one(&sc, json!({ "chain": chain(&[("claude", "opus")]) }), RunOptions::default()).await.result;
    let error = error_of(&result);
    assert_eq!(error.kind, WorkflowBlockErrorKind::AllBurnt);
    let hops = detail_hops(error);
    assert_eq!(hops.iter().map(|h| h.account_id.as_str()).collect::<Vec<_>>(), ["a1", "a2", "a1", "a2"]);
}

/// a wait for a reset ends on the wall clock when the machine slept through part of it
#[rt::test]
async fn a_wait_for_a_reset_survives_a_suspend() {
    let sc = scenario(vec![alpha()], silent());
    let resets_at = limit_at(&sc, 3 * HOUR);
    let limit = ProviderStep::limit_until(resets_at.clone());
    limits_then(&sc, 1, "finished", move || limit.clone());
    let clock = sc.clock.clone();
    sc.clock.set_timeout(Box::new(move || clock.suspend(2 * HOUR)), HOUR / 2);
    output(&sc, json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 5 } })).await;
    assert!(sc.clock.now().get_time() - date::parse(&resets_at) < 120_000.0);
}

/// at most 12 hops: a chain of 14 burnt accounts gives up with limit_exceeded
#[rt::test]
async fn at_most_12_hops() {
    let many = (0..14).map(|i| account(AgentAccountAgent::Claude, &format!("acc{i}"), None)).collect();
    let sc = scenario(many, Rc::new(|_| vec![ProviderStep::limit()]));
    let result = run_one(&sc, Value::Null, RunOptions::default()).await.result;
    let error = error_of(&result);
    assert_eq!(error.kind, WorkflowBlockErrorKind::LimitExceeded);
    assert_eq!(detail_hops(error).len(), 12);
}

/// the cooldown is shared: the next block skips the burnt account
#[rt::test]
async fn the_cooldown_is_shared() {
    let sc = scenario(claude(), by([("a1", vec![ProviderStep::limit()]), ("a2", finished()), ("a3", finished())]));
    let wf = test_workflow(vec![agent_node("n1", Value::Null, None), agent_node("n2", Value::Null, None)], Value::Null);
    output_of(&sc.run(&wf, "n1", RunOptions::default()).await.unwrap().result);
    let ScenarioRun { result, fc } = sc.run(&wf, "n2", RunOptions::default()).await.unwrap();
    let out = output_of(&result);
    assert_eq!(out.account_id, "a2", "a1 is cooling down");
    assert_eq!(out.hops.len(), 1);
    let skipped = fc.live().selection.unwrap().skipped;
    assert!(skipped.iter().any(|s| s.account_id == "a1" && s.why == AccountSkipReason::Cooldown));
}

/// a model the catalogue does not list skips its chain entry (why: catalog) and the next entry runs
#[rt::test]
async fn an_unknown_model_skips_its_entry() {
    let sc = scenario(claude().into_iter().chain(codex()).collect(), Rc::new(|_| ok("codex ran")));
    let config = json!({ "chain": chain(&[("claude", "no-such-model"), ("codex", "gpt-5")]) });
    let ScenarioRun { result, fc } = run_one(&sc, config, RunOptions::default()).await;
    assert_eq!(output_of(&result).agent, "codex");
    let skipped = fc.live().selection.unwrap().skipped;
    assert!(skipped.iter().any(|s| s.why == AccountSkipReason::Catalog && s.agent == "claude"));
}

/// wait-for-reset over 48 h with limits that never name a reset: resumed hops are not counted, cooldowns escalate
#[rt::test]
async fn wait_for_reset_over_48_hours() {
    let sc = scenario(vec![alpha()], silent());
    let start = sc.clock.now().get_time();
    // 13 limits in a row (no resetsAt, no usage reading → the 1 h fallback, escalating), then the work.
    limits_then(&sc, 13, "finally done", ProviderStep::limit);
    let out = output(&sc, json!({ "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 48 }, "maxMinutes": 60 })).await;
    assert_eq!(out.text, "finally done");
    assert_eq!(sessions(&sc), 1, "always the same session");
    assert_eq!(out.hops.len(), 14, "more hops than the cap of 12");
    assert!(out.hops[1..].iter().all(|h| h.via == AgentHopVia::Resumed && h.account_id == "a1"));
    let waited = (sc.clock.now().get_time() - start) as i64;
    // 1 h + 2 h + 4 h × 11 = 47 h: escalated, and still inside the 48 h budget.
    assert!((47 * HOUR..48 * HOUR).contains(&waited), "waited {waited} ms");
}

/// coolDown keys accountless launches by provider and never reads another quota's reset
#[rt::test]
async fn cool_down_keys_accountless_launches_by_provider() {
    let clock = FakeClock::new();
    let now = clock.now().get_time() as i64;
    let in_hours = |hours: i64| date::iso(now + hours * HOUR);
    let row = |id: &str, label: &str, days: i64| UsageAccount {
        id: id.into(),
        label: Some(label.into()),
        available: true,
        weekly: Some(UsageWindow { percent: 100.0, resets_at: Some(in_hours(days * 24)), ..Default::default() }),
        as_of: Some(date::iso(now)),
        ..Default::default()
    };
    // The codex system login and a codex account are burnt for days; nothing else has a reading.
    let codex = AgentUsage {
        id: "codex".into(),
        available: true,
        as_of: Some(date::iso(now)),
        system: Some(row("system", "System", 5)),
        accounts: Some(vec![row("c1", "c1", 3)]),
        aggregate: Some(UsageAggregate { strategy: UsageAggregateStrategy::WorstAccount, account_count: 1, stale_account_count: None }),
        ..Default::default()
    };
    let cooldowns = MemoryCooldowns::new(clock.clone());
    let deps = FailoverDeps {
        usage: static_usage(UsageResponse { agents: vec![codex] }),
        accounts: static_accounts(FakeChatHost::new(FakeChatHostOptions::new(clock.clone()))),
        cooldowns: cooldowns.clone(),
        clock,
    };
    let memory = RefCell::new(new_memory());
    let limit = || AccountFailure::new(AccountCooldownReason::UsageLimit);
    let candidate = |agent: &str, model: &str, account_id: &str, cooldown_account: &str| AgentCandidate {
        agent: agent.into(),
        model: model.into(),
        account_id: account_id.into(),
        family: agent.into(),
        cooldown_account: Some(cooldown_account.into()),
        ..Default::default()
    };

    let managed = candidate("codex", "gpt-5", "c1", "c1");
    assert_eq!(candidate_key(&managed), "codex:c1");
    cool_down(&deps, &memory, &managed, limit()).await.unwrap();
    assert_eq!(until_of(&cooldowns, "codex:c1"), Some(in_hours(3 * 24)), "a managed account's burnt window still counts");

    let oc = candidate("opencode", "anthropic/claude-sonnet", "system", "provider:anthropic");
    let key = "opencode:provider:anthropic";
    assert_eq!(candidate_key(&oc), key);
    cool_down(&deps, &memory, &oc, limit()).await.unwrap();
    assert_eq!(until_of(&cooldowns, key), Some(in_hours(1)), "not the codex system row's 5-day reset");
    assert_eq!(until_of(&cooldowns, "codex:system"), None, "the codex system login is untouched");
    // A repeat with no known reset escalates.
    cool_down(&deps, &memory, &oc, limit()).await.unwrap();
    assert_eq!(until_of(&cooldowns, key), Some(in_hours(2)));
}
