//! Port of apps/daemon/src/workflows/e2e-agent.test.ts
//!
//! Agent blocks THROUGH THE ENGINE: the runtime as the daemon wires it on real stores in a temp appdir, driven over the real routes, with the
//! [`FakeChatHost`] standing in for the daemon's chat routes and a fake clock for everything the agent block times.
use crate::support::*;

/// "a restart while the agent works resumes the watcher and never sends the turn twice"
#[rt::test]
async fn a_restart_while_the_agent_works_never_sends_the_turn_twice() {
    let chats = Chats::new(
        "2026-09-28T12:00:00.000Z",
        Rc::new(|_| vec![ProviderStep::say("working on it"), ProviderStep::Wait { ms: 10 * 60_000 }, ProviderStep::say("all done")]),
    )
    .await;
    let h = chats.boot().await;
    let created = create(&h, json!({
        "name": "Long agent",
        "project": { "kind": "existing", "projectPath": chats.project_path() },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "work", "type": "agent", "name": "Work", "config": {
                "prompt": { "kind": "text", "text": "Run {{ workflow.name }} ({{ workflow.id }})." },
                "chain": chain(),
                "autonomyNote": true,
                "session": { "kind": "new", "title": "{{ workflow.name }} · chat" },
            } },
        ],
        "edges": [{ "source": "Start", "target": "Work" }],
    }))
    .await;
    let workflow_id = string(&created["workflow"]["id"]);
    let run_id = start_run(&h, &workflow_id, json!({})).await;

    // Until the turn is running at the provider and the block's WaitingOn says so on disk.
    drive_until(&h, &chats.clock, async || chats.turn_runs("work"), "the turn to start").await;
    let persisted = persisted_run(&h, &run_id, |run| run["blocks"]["work"]["waitingOn"]["phase"] == "watching").await;
    let waiting_on = &persisted["blocks"]["work"]["waitingOn"];
    assert_eq!(waiting_on["kind"], "agent");
    assert_eq!(waiting_on["phase"], "watching", "{waiting_on}");

    h.close().await.unwrap();
    let h = chats.boot().await;
    drive_until(&h, &chats.clock, async || finished_in(&h, &run_id), "the resumed run").await;
    let run = get_run(&h, &run_id).await;
    let work = &run["blocks"]["work"];
    assert_eq!(run["status"], "succeeded", "{work}");
    assert_eq!(work["output"]["text"], "working on it\n\nall done", "the turn's whole answer");
    assert_eq!(work["attempt"], 1, "resumed, not retried");
    assert_eq!(chats.host.command_count("turn"), 1, "the turn was sent once");
    let warnings = work.get("warnings").cloned().unwrap_or(json!([]));
    assert_eq!(warnings, json!([]), "workflow expressions resolve without missing-data warnings");
    let input = chats.inputs()[0].clone();
    assert!(input.starts_with(&format!("Run Long agent ({workflow_id}).")), "{input}");
    let sessions = chats.host.sessions_owned_by("work");
    assert_eq!(sessions[0].borrow().title, "Long agent · chat");
    assert_eq!(sessions.len(), 1, "one session");
    h.close().await.unwrap();
    chats.dir.cleanup().await.unwrap();
}
