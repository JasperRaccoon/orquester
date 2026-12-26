//! Port of apps/daemon/src/mcp/reads.test.ts
use super::{SendCommandOptions, read_thread, send_command};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatCommandName;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

const TURN: &str = "/api/sessions/c1/turn";

fn failure(status: i64, code: &str, message: &str) -> DaemonResponse {
    DaemonResponse { status, body: json!({ "error": { "code": code, "message": message } }) }
}

async fn send(api: &Rc<FakeDaemonApi>, opts: SendCommandOptions) -> Result<i64> {
    Ok(send_command(&**api, "c1", AgentChatCommandName::Turn, json!({ "input": "x" }), opts).await?.seq)
}

/// sendCommand retries HOST_UNAVAILABLE with the SAME commandId up to 3 times, then throws; other errors are final
#[rt::test]
async fn send_command_retries_host_unavailable_with_the_same_command_id() {
    let n = Cell::new(0);
    let api = FakeDaemonApi::new().on_fn(DaemonMethod::Post, TURN, move |_| {
        n.set(n.get() + 1);
        Ok(if n.get() < 3 { failure(503, "HOST_UNAVAILABLE", "restarting") } else { DaemonResponse { status: 200, body: json!({ "seq": 5 }) } })
    });
    assert_eq!(send(&api, SendCommandOptions::without_delay()).await.unwrap(), 5);
    let ids: HashSet<String> = api.calls.borrow().iter().map(|c| c.body.as_ref().unwrap()["commandId"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 1);
    assert_eq!(api.calls.borrow().len(), 3);

    let always = FakeDaemonApi::new().on(DaemonMethod::Post, TURN, failure(503, "HOST_UNAVAILABLE", "restarting"));
    assert_eq!(send(&always, SendCommandOptions::without_delay()).await.unwrap_err().code(), Some("HOST_UNAVAILABLE"));
    assert_eq!(always.calls.borrow().len(), 4);

    let rejected = FakeDaemonApi::new().on(DaemonMethod::Post, TURN, failure(409, "COMMAND_REJECTED", "no"));
    assert_eq!(send(&rejected, SendCommandOptions::default()).await.unwrap_err().code(), Some("COMMAND_REJECTED"));
    assert_eq!(rejected.calls.borrow().len(), 1);
}

/// a thrown daemon call surfaces HOST_UNAVAILABLE without its private path
#[rt::test]
async fn a_failed_daemon_call_hides_its_private_path() {
    let api = FakeDaemonApi::new().on_fn(DaemonMethod::Post, TURN, |_| Err(Error::new("EACCES /home/x/secret")));
    let error = send(&api, SendCommandOptions::without_delay()).await.unwrap_err();
    assert_eq!(error.code(), Some("HOST_UNAVAILABLE"));
    assert!(!error.message().contains("/home/x/secret"));
}

/// readThread refuses any answer that is not a snapshot as INTERNAL, an empty one included
#[rt::test]
async fn read_thread_refuses_an_answer_that_is_not_a_snapshot() {
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/sessions/c1/thread", DaemonResponse { status: 200, body: json!({ "kind": "events", "seq": 5, "events": [] }) })
        .on(DaemonMethod::Get, "/api/sessions/c2/thread", DaemonResponse { status: 200, body: Value::Null });
    for id in ["c1", "c2"] {
        let error = read_thread(&*api, id).await.unwrap_err();
        assert_eq!(error.downcast_ref::<ToolError>().map(|e| e.code.as_str()), Some("INTERNAL"), "{id}");
    }
}
