//! Port of apps/daemon/src/agent-tools/testing.ts
//!
//! The approval cards a test opens, and the approvals wired as in production for one chat.
use super::approval_port::{AgentToolsRuntime, AgentToolsRuntimeDeps, AgentToolsTab, connect_executor, create_agent_tools_runtime};
use orq_api_agent_chat_13::api_pkg::agent_chat::TOOL_APPROVAL_EVENT_TYPE;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::executor_ports;
use rt::Promise;
use rt::promise::Deferred;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// The cards opened and not yet taken, and whoever waits for the next one (event-driven, no polling).
#[derive(Default)]
pub struct OpenedCards {
    pub ids: RefCell<VecDeque<String>>,
    pub waiters: RefCell<VecDeque<Deferred<String>>>,
}
impl OpenedCards {
    pub fn push(&self, id: String) {
        let waiter = self.waiters.borrow_mut().pop_front();
        match waiter {
            Some(waiter) => drop(waiter.resolve(id)),
            None => self.ids.borrow_mut().push_back(id),
        }
    }
    pub fn next(&self) -> Promise<String> {
        if let Some(id) = self.ids.borrow_mut().pop_front() {
            return Promise::resolved(id);
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    }
}

/// What the daemon wires, for the Claude chat "me" in `project_path`: the runtime, the cards it opens, and what takes the executor's ports off it.
pub async fn connected_runtime(
    api: &Rc<FakeDaemonApi>,
    base_dir: &str,
    project_path: &str,
) -> (Rc<AgentToolsRuntime>, Rc<OpenedCards>, Box<dyn Fn()>) {
    let opened: Rc<OpenedCards> = Rc::default();
    let (opening, project, serving) = (opened.clone(), project_path.to_owned(), api.clone());
    let runtime = create_agent_tools_runtime(AgentToolsRuntimeDeps {
        base_dir: base_dir.into(),
        publish: Rc::new(move |_, event_type, payload| {
            let id = payload.pointer("/opened/approvalId").and_then(Value::as_str);
            if let Some(id) = id.filter(|_| event_type == TOOL_APPROVAL_EVENT_TYPE) {
                opening.push(id.to_owned());
            }
        }),
        on_approvals_changed: Rc::new(|_| {}),
        tab: Rc::new(move |id| (id == "me").then(|| AgentToolsTab { project_path: project.clone(), ..Default::default() })),
        agent_of: Rc::new(|id| (id == "me").then(|| "claude".to_owned())),
        api: Rc::new(move || Some(serving.clone())),
        project_exists: None,
        logger: Some(rt::console::silent()),
        timeout_ms: None,
    });
    runtime.load().await;
    let disconnect = connect_executor(&runtime, &executor_ports());
    (runtime, opened, disconnect)
}
