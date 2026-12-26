//! Port of apps/daemon/src/workflows/e2e-gates-agent.test.ts
//!
//! A gate's reviewer agent on the REAL agent executor, through the engine and the real routes, with the [`FakeChatHost`] for the chat routes and a
//! fake clock. The reviewer's chat is owned by the gate's node and gets the gate section; a turn that ends without a decision gets ONE reminder
//! in the same chat, a second escalates.
use crate::assert_match;
use crate::support::*;
use orq_api_5::api_pkg::workflow_routes;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentPrincipal;
use orq_mcp_6::mcp::daemon_api::{DaemonApi, DaemonMethod, DaemonRequestOptions};

/// A started run of one gate: "Review", decided by an agent.
async fn setup(behaviour: FakeBehaviour) -> (Chats, Rc<Booted>, String) {
    let chats = Chats::new("2026-11-10T12:00:00.000Z", behaviour).await;
    let h = chats.boot().await;
    let created = create(&h, json!({
        "name": "Reviewed",
        "project": { "kind": "existing", "projectPath": chats.project_path() },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "g", "type": "gate", "name": "Review", "config": {
                "question": "Merge {{ workflow.name }}?",
                "decider": { "kind": "agent", "prompt": { "kind": "text", "text": "You review merges." }, "chain": chain(), "maxMinutes": 60 },
            } },
        ],
        "edges": [{ "source": "Start", "target": "Review" }],
    }))
    .await;
    let run_id = start_run(&h, created["workflow"]["id"].as_str().unwrap(), json!({})).await;
    (chats, h, run_id)
}

/// "a reviewer that ends its turns without deciding is reminded once in the same chat, then the person is asked"
#[rt::test]
async fn a_silent_reviewer_is_reminded_once_then_the_person_is_asked() {
    let (chats, h, run_id) = setup(Rc::new(|_| vec![ProviderStep::say("I need to think.")])).await;
    let escalated = async || first_gate(&get_run(&h, &run_id).await).is_some_and(|gate| gate["phase"] == "person");
    drive_until(&h, &chats.clock, escalated, "the escalation").await;
    let sessions = chats.sessions_of("g");
    assert_eq!(sessions.len(), 1, "one reviewer chat, owned by the gate's node");
    let turns = chats.host.turn_log.borrow().clone();
    assert_eq!(turns.len(), 2, "the turn and one reminder");
    assert!(turns.iter().all(|turn| turn.session_id == sessions[0]), "the reminder continues the same chat");
    assert_match!(turns[0].input, r"^You review merges\.");
    assert_match!(turns[0].input, r"Merge Reviewed\?");
    assert_match!(turns[0].input, r#"decide_workflow_gate \{"runId": "#);
    assert_match!(turns[1].input, r"only reminder");
    let run = get_run(&h, &run_id).await;
    let gate = first_gate(&run).unwrap();
    assert_eq!(gate["escalated"], true);
    assert_match!(gate["escalationReason"], r"twice without deciding");
    post(&h, &workflow_routes::gate_decide(&run_id, gate["gateId"].as_str().unwrap()), json!({ "choice": "approve" })).await;
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the run's end").await;
    assert_eq!(get_run(&h, &run_id).await["status"], "succeeded");
    h.close().await.unwrap();
    chats.dir.cleanup().await.unwrap();
}

/// "a restart while the reviewer works resumes it without resending, and it decides with its own chat"
#[rt::test]
async fn a_restart_resumes_the_reviewer_without_resending() {
    let steps = |_: &_| vec![ProviderStep::say("Reading the diff"), ProviderStep::Wait { ms: 10 * 60_000 }, ProviderStep::say("Looks good.")];
    let (chats, h, run_id) = setup(Rc::new(steps)).await;
    drive_until(&h, &chats.clock, async || chats.turn_runs("g"), "the reviewer's turn").await;
    persisted_run(&h, &run_id, |run| {
        let waiting_on = &run["blocks"]["g"]["waitingOn"];
        waiting_on["kind"] == "gate" && waiting_on["agent"]["phase"] == "watching"
    })
    .await;
    h.close().await.unwrap();
    let h = chats.boot().await;
    let session_id = chats.sessions_of("g")[0].clone();
    drive_until(&h, &chats.clock, async || chats.inputs().len() == 2, "the reminder after the resumed turn settled").await;
    assert_eq!(chats.host.command_count("turn"), 2, "the first turn was sent once, then the reminder");
    assert_eq!(chats.host.turn_log.borrow()[1].session_id, session_id);
    let run = get_run(&h, &run_id).await;
    let gate = first_gate(&run).unwrap();
    assert_eq!(gate["decider"]["sessionId"], session_id.as_str());
    let options = DaemonRequestOptions {
        body: Some(json!({ "choice": "approve", "comment": "The diff is fine." })),
        principal: Some(AgentPrincipal { thread_id: session_id.clone(), ..Default::default() }.into()),
        ..Default::default()
    };
    let path = workflow_routes::gate_decide(&run_id, gate["gateId"].as_str().unwrap());
    let res = h.api.request(DaemonMethod::Post, &path, options).await.unwrap();
    assert_eq!(res.status, 200, "{}", res.body);
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the run's end").await;
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["status"], "succeeded");
    let decided_by = &run["blocks"]["g"]["output"]["decidedBy"];
    assert_eq!(*decided_by, json!({ "kind": "agent", "label": "Reviewer agent (claude)", "sessionId": session_id }));
    h.close().await.unwrap();
    chats.dir.cleanup().await.unwrap();
}
