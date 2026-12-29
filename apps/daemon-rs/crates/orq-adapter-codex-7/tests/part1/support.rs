//! What the Codex files share: a test's teardown, the mock server and an adapter over it, and one session over a mock (`rig`).
use orq_adapter_codex_5::agent_host::adapters::codex::session::CodexSessionOptions;
use orq_adapter_codex_6::agent_host::adapters::codex::create_codex_adapter;
use orq_adapter_codex_7::agent_host::adapters::codex::seam_testing::Cleanup;
use orq_adapter_codex_7::agent_host::adapters::codex::session_testing::{CodexSessionRig, codex_session_rig};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{
    FakeContext, MockCodexServer, MockConfig, MockReceived, write_mock_codex_server,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, ResolveBin, StartSessionInput};
use orq_agent_host_index_1::agent_host::boxes::testing::write_executable;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, ModelSelection, RuntimeEvent, RuntimeMode};
use rt::fs::{RmOptions, sync};
use rt::{Env, Result};
use serde_json::Value;
use std::ops::Deref;
use std::rc::Rc;

/// `process.cwd()`.
pub fn cwd() -> String {
    rt::process::cwd().unwrap()
}

/// `{ PATH, HOME }` of this process.
pub fn process_env() -> Env {
    let path = rt::env::get("PATH").unwrap_or_default();
    let home = rt::env::get("HOME").unwrap_or_else(|| "/tmp".to_owned());
    [("PATH".to_owned(), path), ("HOME".to_owned(), home)].into_iter().collect()
}

/// `{ model: "gpt-5.5" }`.
pub fn gpt() -> ModelSelection {
    ModelSelection { model: "gpt-5.5".to_owned(), ..Default::default() }
}

/// `{ kind: "system", path }`.
pub fn system_home(path: &str) -> AccountHome {
    AccountHome { kind: AccountHomeKind::System, account_id: None, path: path.to_owned() }
}

/// `{ kind: "account", accountId, path }`.
pub fn account_home(account_id: &str, path: &str) -> AccountHome {
    AccountHome { kind: AccountHomeKind::Account, account_id: Some(account_id.to_owned()), path: path.to_owned() }
}

/// A start in this directory, `gpt-5.5`, `approval-required`.
pub fn start_input(thread_id: &str, home: AccountHome) -> StartSessionInput {
    StartSessionInput::new(thread_id, cwd(), home, gpt(), RuntimeMode::ApprovalRequired)
}

/// `() => Promise.resolve(bin)`.
pub fn resolve_bin(bin: &str) -> ResolveBin {
    let bin = bin.to_owned();
    Rc::new(move |_| {
        let bin = bin.clone();
        Box::pin(async move { Ok(Some(bin)) })
    })
}

/// The first frame of this method the mock received.
pub fn frame(server: &MockCodexServer, method: &str) -> Option<MockReceived> {
    server.received().unwrap().into_iter().find(|frame| frame.method.as_deref() == Some(method))
}

/// Its `params`; null when there is no such frame.
pub fn params(server: &MockCodexServer, method: &str) -> Value {
    frame(server, method).and_then(|frame| frame.params).unwrap_or_default()
}

/// Every method the mock received, in order.
pub fn methods(server: &MockCodexServer) -> Vec<String> {
    server.received().unwrap().into_iter().filter_map(|frame| frame.method).collect()
}

/// An executable shell script beside the mock.
pub fn write_script(path: &str, body: &str) {
    write_executable(path, &format!("#!/bin/sh\n{body}\n"));
}

/// A test's teardown list, run last first.
#[derive(Default)]
pub struct Cleanups(pub Vec<Cleanup>);
impl Cleanups {
    pub fn push(&mut self, step: impl Future<Output = Result<()>> + 'static) {
        self.0.push(Box::new(move || Box::pin(step)));
    }
    /// A mock on disk, removed at the end.
    pub fn server(&mut self, config: MockConfig) -> MockCodexServer {
        let server = write_mock_codex_server(config).unwrap();
        let dir = server.dir.clone();
        self.push(async move { sync::rm(&dir, RmOptions::RECURSIVE_FORCE) });
        server
    }
    /// The real adapter in this context, stopped at the end.
    pub async fn adapter(&mut self, fake: &FakeContext) -> Rc<dyn AgentAdapter> {
        let adapter = create_codex_adapter(fake.context.clone()).await.unwrap();
        let (stopping, abort) = (adapter.clone(), fake.abort.clone());
        self.push(async move {
            stopping.stop_all().await?;
            abort.abort();
            Ok(())
        });
        adapter
    }
    pub async fn run(self) {
        for cleanup in self.0.into_iter().rev() {
            cleanup().await.unwrap();
        }
    }
}

/// One session over a mock, its attachments stored as `stored_id`.
pub struct Rig {
    rig: CodexSessionRig,
    pub server: MockCodexServer,
}
impl Deref for Rig {
    type Target = CodexSessionRig;
    fn deref(&self) -> &CodexSessionRig {
        &self.rig
    }
}

pub fn rig(cleanups: &mut Cleanups, mock: MockConfig, stored_id: &'static str, overrides: impl FnOnce(&mut CodexSessionOptions)) -> Rc<Rig> {
    let server = cleanups.server(mock);
    let rig = Rc::new(Rig { rig: codex_session_rig(&server.bin, Some(stored_id), overrides), server });
    let stopping = rig.clone();
    cleanups.push(async move {
        stopping.stop().await;
        Ok(())
    });
    rig
}
impl Rig {
    /// The session's own Codex thread.
    pub fn codex_thread(&self) -> String {
        self.session.summary().resume_cursor.unwrap()["threadId"].as_str().unwrap().to_owned()
    }
    /// Push a notification; resolves once the session read past it.
    pub async fn notify(&self, method: &str, params: Value) {
        self.server.notify(method, params).unwrap();
        self.session.read_thread().await.unwrap();
    }
    /// Every event so far, as JSON.
    pub fn seen(&self) -> Vec<Value> {
        self.events.events().iter().map(|event| rt::json::to_value(&**event)).collect()
    }
    /// The `item.completed` of this item, now or once it comes.
    pub async fn completed(&self, item_id: &'static str) -> Value {
        let event = self.events.wait_for(move |event| is_completion_of(event, item_id), item_id).await.unwrap();
        rt::json::to_value(&*event)
    }
}

fn is_completion_of(event: &RuntimeEvent, item_id: &str) -> bool {
    event.as_item_completed().is_some() && event.item_id.as_deref() == Some(item_id)
}

/// Where the event of this type and item stands.
pub fn find(events: &[Value], r#type: &str, item_id: &str) -> Option<usize> {
    events.iter().position(|event| event["type"] == r#type && event["itemId"] == item_id)
}

/// An `agentMessage` item.
pub fn agent_message(id: &str, text: &str) -> Value {
    serde_json::json!({ "type": "agentMessage", "id": id, "text": text, "phase": null, "memoryCitation": null, "delivery": null, "questions": null })
}
