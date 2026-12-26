//! Port of apps/daemon/src/agent-host/session-tools/denials-unknown.test.ts
//!
//! §12.1 at the orchestrator (unified MCP design 2026-10-15; final-review ruling F1): a chat whose MCP denials are unknown (a cold host, and a daemon
//! that cannot answer its manifest) never starts its provider session without them. The turn fails with a retryable row on the thread; the next
//! message, once the daemon answers, starts the session with the denials.
//!
//! The REAL session-tools host, its manifest client replaced by a switch; the provider is the scripted adapter, entered through the same
//! `issue_session_tools_grant` every endpoint provider uses.
use crate::common::*;
use orq_agent_host_session_tools_2::agent_host::session_tools::forwarder::ManifestAnswer;
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    CreateSessionToolsHostOptions, DENIALS_UNKNOWN_MESSAGE, SessionToolsGrantContext, SessionToolsHost, SessionToolsLaunch, create_session_tools_host,
    issue_session_tools_grant, launch_home_key,
};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;

struct Context(Rc<dyn SessionToolsHost>);
impl SessionToolsGrantContext for Context {
    fn session_tools(&self) -> Option<Rc<dyn SessionToolsHost>> {
        Some(self.0.clone())
    }
    fn warn(&self, _: &str, _: Option<&Value>) {}
}

/// a cold host with no manifest refuses the session (retryable row), then starts it with the denials
#[rt::test]
async fn a_cold_host_with_no_manifest_refuses_the_session_retryable_row_then_starts_it_with_the_denials() {
    let up = Rc::new(Cell::new(false));
    let answers = up.clone();
    let session_tools = create_session_tools_host(CreateSessionToolsHostOptions {
        // The bounded wait is the behaviour under test; its bound is kept short.
        denials_wait_ms: Some(20),
        ..CreateSessionToolsHostOptions::new(
            Rc::new(|_, _| Box::pin(async { Default::default() })),
            Rc::new(move |_| {
                let up = answers.get();
                Box::pin(async move {
                    if !up {
                        return ManifestAnswer::Unavailable;
                    }
                    let manifest = json!({ "tools": [], "instructions": "", "deny": ["orquester_remote"] });
                    serde_json::from_value::<SessionToolsManifest>(manifest).unwrap().into()
                })
            }),
        )
    });

    let adapter = scripted(AgentAdapterId::Claude);
    let launched_with = Rc::<RefCell<Vec<Vec<String>>>>::default();
    let (scripted_start, launches, context) = (adapter.original(), launched_with.clone(), Rc::new(Context(session_tools.clone())));
    adapter.overrides.start_session.set(Rc::new(move |input| {
        let (scripted_start, launches, context) = (scripted_start.clone(), launches.clone(), context.clone());
        rt::spawn(async move {
            let launch = SessionToolsLaunch {
                agent: AgentAdapterId::Claude,
                home: launch_home_key(&input.home),
                project: input.project_path.clone().unwrap_or_else(|| input.cwd.clone()),
            };
            let tools = issue_session_tools_grant(&*context, &input.thread_id, &launch).await?;
            launches.borrow_mut().push(tools.prepared.map(|prepared| prepared.deny.clone()).unwrap_or_default());
            if let Some(grant) = tools.grant {
                (grant.revoke)();
            }
            scripted_start.start_session(input).await
        })
    }));
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&adapter]), ..Default::default() });
    let thread_id = host.create_thread(Default::default()).await.unwrap();

    command(&host, &thread_id, "turn", json!({ "commandId": "cmd-denials-1", "input": "hello" })).await.unwrap();
    host.settle().await.unwrap();
    assert!(launched_with.borrow().is_empty(), "no provider session started without its denials");
    let rows = activities(&log(&host, &thread_id));
    let failure = rows.iter().find(|row| row.activity_kind == "provider.turn.start.failed").expect("the refusal is a row on the thread");
    assert_eq!(to_value(&failure.payload)["detail"], DENIALS_UNKNOWN_MESSAGE);

    // The daemon answers now: the next message starts the session, with the denials.
    up.set(true);
    command(&host, &thread_id, "turn", json!({ "commandId": "cmd-denials-2", "input": "again" })).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(*launched_with.borrow(), [["orquester_remote"]]);
    let sent = adapter.calls.borrow().iter().filter(|call| call.kind == ScriptedCallKind::SendTurn).count();
    assert_eq!(sent, 1, "the retry's turn was sent");
    host.stop().await.unwrap();
    session_tools.stop().await;
}
