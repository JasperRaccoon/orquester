//! Port of apps/daemon/src/agent-host/session-tools/testing.ts
//!
//! Test scaffolding only: a [`SessionToolsHost`] that records every call and issue, over the transport's test-only chat tools
//! (`session_tools/testing.rs` of the daemon). `wait_for_cancel` parks until its call is cancelled. Every thread's "manifest" is all the given
//! tools, the test instruction block and `deny` (default none); `apply_manifest` changes one thread's, as a refresh from the daemon would.
use crate::agent_host::orchestration::testing::Override;
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::{CallToolResult, Tool};
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::SessionToolsListSource;
use orq_agent_host_session_tools_2::agent_host::session_tools::definitions::serialize_chat_tools;
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    InProcessSessionTools, LiveSessionToolsListener, PreparedSessionTools, PreparedSessionToolsSource, SessionToolsApplied, SessionToolsCallInput, SessionToolsGrant,
    SessionToolsHost, SessionToolsLaunch,
};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;
use orq_auth_1::session_tools::testing::{TEST_INSTRUCTIONS, test_chat_tools};
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use rt::{Deferred, Promise, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// A grant [`RecordingSessionTools`] issued: the grant, and whether it was revoked.
#[derive(Clone)]
pub struct RecordedGrant {
    pub grant: SessionToolsGrant,
    pub revoked: Rc<Cell<bool>>,
}
impl RecordedGrant {
    /// `grant.revoked`.
    pub fn revoked(&self) -> bool {
        self.revoked.get()
    }
}
/// `recorded.token`, `.url`, `.prepared`, `.revoke()`.
impl Deref for RecordedGrant {
    type Target = SessionToolsGrant;
    fn deref(&self) -> &SessionToolsGrant {
        &self.grant
    }
}

/// What a thread's session advertises, and its in-process listener when it has one.
struct Launched {
    prepared: RefCell<Rc<PreparedSessionTools>>,
    live: Option<LiveSessionToolsListener>,
}

/// What a started call or preparation reads after the method that started it returned.
struct Sessions {
    instructions: String,
    deny: Vec<String>,
    /// The serialised definitions.
    entries: Promise<Result<Rc<[Tool]>>>,
    known_names: Rc<IndexSet<String>>,
    launched: RefCell<IndexMap<String, Rc<Launched>>>,
}
impl Sessions {
    async fn prepare(&self, thread_id: &str, names: Option<&[String]>) -> Result<Rc<PreparedSessionTools>> {
        let all = self.entries.clone().await?;
        let tools: Rc<[Tool]> = match names {
            None => all,
            Some(names) => all.iter().filter(|tool| names.contains(&tool.name)).cloned().collect(),
        };
        let listed: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        let key = rt::crypto::sha256_hex(rt::json::stringify(&json!([listed, self.instructions, self.deny])));
        Ok(Rc::new(PreparedSessionTools {
            thread_id: thread_id.to_owned(),
            names: tools.iter().map(|tool| tool.name.clone()).collect(),
            tools,
            instructions: self.instructions.clone(),
            deny: self.deny.clone(),
            key,
            seq: None,
            epoch: None,
            source: PreparedSessionToolsSource::Manifest,
        }))
    }
    fn session(&self, thread_id: &str) -> Option<Rc<Launched>> {
        self.launched.borrow().get(thread_id).cloned()
    }
    fn current(&self, thread_id: &str) -> Option<Rc<PreparedSessionTools>> {
        self.session(thread_id).map(|session| session.prepared.borrow().clone())
    }
    fn launch(&self, thread_id: &str, prepared: Rc<PreparedSessionTools>, live: Option<LiveSessionToolsListener>) -> Rc<Launched> {
        let entry = Rc::new(Launched { prepared: RefCell::new(prepared), live });
        self.launched.borrow_mut().insert(thread_id.to_owned(), entry.clone());
        entry
    }
}

/// [`SessionToolsHost::list_source`]'s answer.
struct ThreadListSource {
    sessions: Rc<Sessions>,
    thread_id: String,
}
impl SessionToolsListSource for ThreadListSource {
    fn list(&self) -> Rc<[Tool]> {
        self.sessions.current(&self.thread_id).map(|prepared| prepared.tools.clone()).unwrap_or_default()
    }
    fn accepts(&self, name: &str) -> bool {
        self.sessions.known_names.contains(name)
    }
}

/// [`recording_session_tools`]'s answer, used as `Rc<RecordingSessionTools>`.
pub struct RecordingSessionTools {
    pub calls: RefCell<Vec<SessionToolsCallInput>>,
    /// Every grant issued, in order, with whether it was revoked.
    pub grants: Rc<RefCell<Vec<RecordedGrant>>>,
    pub aborted_threads: RefCell<Vec<String>>,
    /// The instruction block every prepared list carries.
    pub instructions: String,
    /// Replaces [`SessionToolsHost::issue`]: TS's `{ ...tools, issue }`.
    pub issue: Override<dyn Fn(&str, SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>>>,
    call_waiters: RefCell<Vec<Deferred<SessionToolsCallInput>>>,
    sessions: Rc<Sessions>,
}
impl RecordingSessionTools {
    /// Resolves with the next call made from now on.
    pub fn next_call(&self) -> Promise<SessionToolsCallInput> {
        let waiter = Deferred::new();
        self.call_waiters.borrow_mut().push(waiter.clone());
        waiter.promise()
    }
}
impl SessionToolsHost for RecordingSessionTools {
    fn known_names(&self) -> Rc<IndexSet<String>> {
        self.sessions.known_names.clone()
    }
    fn prepare(&self, thread_id: &str, _launch: SessionToolsLaunch) -> Promise<Result<Rc<PreparedSessionTools>>> {
        let (sessions, thread_id) = (self.sessions.clone(), thread_id.to_owned());
        rt::spawn(async move { sessions.prepare(&thread_id, None).await })
    }
    fn launch_in_process(&self, thread_id: &str, _launch: SessionToolsLaunch, listener: LiveSessionToolsListener) -> Promise<Result<InProcessSessionTools>> {
        let (sessions, thread_id) = (self.sessions.clone(), thread_id.to_owned());
        rt::spawn(async move {
            let prepared = sessions.prepare(&thread_id, None).await?;
            let entry = sessions.launch(&thread_id, prepared.clone(), Some(listener));
            let release = Rc::new(move || {
                if sessions.session(&thread_id).is_some_and(|current| Rc::ptr_eq(&current, &entry)) {
                    sessions.launched.borrow_mut().shift_remove(&thread_id);
                }
            });
            Ok(InProcessSessionTools { prepared, release })
        })
    }
    fn current(&self, thread_id: &str) -> Option<Rc<PreparedSessionTools>> {
        self.sessions.current(thread_id)
    }
    fn list_source(&self, thread_id: &str) -> Rc<dyn SessionToolsListSource> {
        Rc::new(ThreadListSource { sessions: self.sessions.clone(), thread_id: thread_id.to_owned() })
    }
    /// Panics where TS's would throw: a definition the SDK refuses, or a listener that fails.
    fn apply_manifest(&self, thread_id: &str, manifest: SessionToolsManifest) -> Promise<SessionToolsApplied> {
        let (sessions, thread_id) = (self.sessions.clone(), thread_id.to_owned());
        rt::spawn(async move {
            let Some(session) = sessions.session(&thread_id) else { return SessionToolsApplied::NextStart };
            let next = sessions.prepare(&thread_id, Some(&manifest.tools)).await.expect("the test tools' definitions serialise");
            let Some(live) = &session.live else { return SessionToolsApplied::NextIdle };
            *session.prepared.borrow_mut() = next.clone();
            if live(next).await.expect("the test's listener answers") { SessionToolsApplied::Live } else { SessionToolsApplied::NextIdle }
        })
    }
    fn needs_restart(&self, _thread_id: &str) -> bool {
        false
    }
    fn call(&self, input: SessionToolsCallInput) -> Promise<CallToolResult> {
        self.calls.borrow_mut().push(input.clone());
        let waiters = self.call_waiters.take();
        for wake in waiters {
            wake.resolve(input.clone());
        }
        if input.name == "wait_for_cancel" {
            return rt::spawn(async move {
                match input.signal {
                    Some(signal) => {
                        signal.wait().await;
                    }
                    None => std::future::pending().await,
                }
                CallToolResult::error("cancelled")
            });
        }
        Promise::resolved(CallToolResult::text(format!("ran {} for {}", input.name, input.thread_id)))
    }
    fn issue(&self, thread_id: &str, launch: SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>> {
        if let Some(issue) = self.issue.get() {
            return issue(thread_id, launch);
        }
        let token = format!("test-credential-{}-{}", self.grants.borrow().len() + 1, "x".repeat(32));
        let (sessions, grants, thread_id) = (self.sessions.clone(), self.grants.clone(), thread_id.to_owned());
        rt::spawn(async move {
            let prepared = sessions.prepare(&thread_id, None).await?;
            sessions.launch(&thread_id, prepared.clone(), None);
            let revoked = Rc::new(Cell::new(false));
            let grant = SessionToolsGrant {
                thread_id,
                url: "http://127.0.0.1:65000/mcp".to_owned(),
                denied_url: "http://127.0.0.1:65000/mcp/denied".to_owned(),
                authorization: format!("Bearer {token}"),
                token,
                prepared,
                revoke: {
                    let revoked = revoked.clone();
                    Rc::new(move || revoked.set(true))
                },
            };
            grants.borrow_mut().push(RecordedGrant { grant: grant.clone(), revoked });
            Ok(grant)
        })
    }
    fn denied_url(&self) -> Promise<Option<String>> {
        Promise::resolved(Some("http://127.0.0.1:65000/mcp/denied".to_owned()))
    }
    fn abort_thread_calls(&self, thread_id: &str) {
        self.aborted_threads.borrow_mut().push(thread_id.to_owned());
    }
    fn forget_thread(&self, thread_id: &str) {
        self.sessions.launched.borrow_mut().shift_remove(thread_id);
    }
    fn stop(&self) -> Promise<()> {
        Promise::resolved(())
    }
}

/// [`recording_session_tools`]'s options.
#[derive(Clone, Debug, Default)]
pub struct RecordingSessionToolsOptions {
    /// MCP server names every thread denies.
    pub deny: Vec<String>,
    /// The instruction block (default `TEST_INSTRUCTIONS`).
    pub instructions: Option<String>,
}

/// A recording host over `chat_tools` (`None`: `test_chat_tools()`). Starts serialising the definitions, so it needs the runtime.
pub fn recording_session_tools(chat_tools: Option<Rc<[AnyOrquesterTool]>>, options: RecordingSessionToolsOptions) -> Rc<RecordingSessionTools> {
    let chat_tools: Rc<[AnyOrquesterTool]> = chat_tools.unwrap_or_else(|| test_chat_tools().into());
    let instructions = options.instructions.unwrap_or_else(|| TEST_INSTRUCTIONS.to_owned());
    let known_names = Rc::new(chat_tools.iter().map(|tool| tool.name.clone()).collect());
    let entries = rt::spawn(async move { Ok(serialize_chat_tools(&chat_tools).await?.into()) });
    Rc::new(RecordingSessionTools {
        calls: RefCell::default(),
        grants: Rc::default(),
        aborted_threads: RefCell::default(),
        instructions: instructions.clone(),
        issue: Override::default(),
        call_waiters: RefCell::default(),
        sessions: Rc::new(Sessions { instructions, deny: options.deny, entries, known_names, launched: RefCell::default() }),
    })
}

#[cfg(test)]
#[path = "testing_test.rs"]
mod testing_test;
