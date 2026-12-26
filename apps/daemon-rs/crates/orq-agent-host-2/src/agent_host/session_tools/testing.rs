//! Port of apps/daemon/src/agent-host/session-tools/testing.ts
//!
//! Test scaffolding only: a [`SessionToolsHost`] that records every call and issue, over the transport's test-only chat tools
//! (`session_tools/testing.rs` of the daemon). `wait_for_cancel` parks until its call is cancelled. Every thread's "manifest" is all the given
//! tools, the test instruction block and `deny` (default none); `apply_manifest` changes one thread's, as a refresh from the daemon would.
use crate::agent_host::orchestration::testing::Override;
use indexmap::IndexSet;
use mcp_sdk::types::CallToolResult;
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::SessionToolsListSource;
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    InProcessSessionTools, LiveSessionToolsListener, PreparedSessionTools, SessionToolsApplied, SessionToolsCallInput, SessionToolsGrant,
    SessionToolsHost, SessionToolsLaunch,
};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use rt::{Promise, Result};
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

/// [`recording_session_tools`]'s answer, used as `Rc<RecordingSessionTools>`.
pub struct RecordingSessionTools {
    pub calls: RefCell<Vec<SessionToolsCallInput>>,
    /// Every grant issued, in order, with whether it was revoked.
    pub grants: RefCell<Vec<RecordedGrant>>,
    pub aborted_threads: RefCell<Vec<String>>,
    /// The instruction block every prepared list carries.
    pub instructions: String,
    /// Replaces [`SessionToolsHost::issue`]: TS's `{ ...tools, issue }`.
    pub issue: Override<dyn Fn(&str, SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>>>,
}
impl RecordingSessionTools {
    /// Resolves with the next call made from now on.
    pub fn next_call(&self) -> Promise<SessionToolsCallInput> {
        todo!()
    }
}
impl SessionToolsHost for RecordingSessionTools {
    fn known_names(&self) -> Rc<IndexSet<String>> {
        todo!()
    }
    fn prepare(&self, _thread_id: &str, _launch: SessionToolsLaunch) -> Promise<Result<Rc<PreparedSessionTools>>> {
        todo!()
    }
    fn launch_in_process(&self, _thread_id: &str, _launch: SessionToolsLaunch, _listener: LiveSessionToolsListener) -> Promise<Result<InProcessSessionTools>> {
        todo!()
    }
    fn current(&self, _thread_id: &str) -> Option<Rc<PreparedSessionTools>> {
        todo!()
    }
    fn list_source(&self, _thread_id: &str) -> Rc<dyn SessionToolsListSource> {
        todo!()
    }
    fn apply_manifest(&self, _thread_id: &str, _manifest: SessionToolsManifest) -> Promise<SessionToolsApplied> {
        todo!()
    }
    fn needs_restart(&self, _thread_id: &str) -> bool {
        false
    }
    fn call(&self, _input: SessionToolsCallInput) -> Promise<CallToolResult> {
        todo!()
    }
    fn issue(&self, _thread_id: &str, _launch: SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>> {
        todo!()
    }
    fn denied_url(&self) -> Promise<Option<String>> {
        Promise::resolved(Some("http://127.0.0.1:65000/mcp/denied".to_owned()))
    }
    fn abort_thread_calls(&self, thread_id: &str) {
        self.aborted_threads.borrow_mut().push(thread_id.to_owned());
    }
    fn forget_thread(&self, _thread_id: &str) {
        todo!()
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
pub fn recording_session_tools(_chat_tools: Option<Rc<[AnyOrquesterTool]>>, _options: RecordingSessionToolsOptions) -> Rc<RecordingSessionTools> {
    todo!()
}
