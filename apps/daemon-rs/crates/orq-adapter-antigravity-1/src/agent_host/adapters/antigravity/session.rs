//! Port of apps/daemon/src/agent-host/adapters/antigravity/session.ts
//!
//! Antigravity adapter: one `agy acp` child per thread.
//!
//! **Shared state.** The session is an `Rc<AntigravitySession>`; each piece of its state is its own `Cell` or `RefCell`, copied out before any
//! callback, event or `.await`. A call that answers a [`Promise`] has done everything up to its first wait when it returns, and runs to its end
//! whether or not the promise is awaited.
use super::config::AntigravityConfig;
use super::events::AntigravityEvents;
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::AgentCapabilities;
use orq_adapter_grok_3::agent_host::adapters::grok::acp::connection::{AcpClientInfo, AcpConnection};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, SendTurnInput, SendTurnResult, StartSessionInput};
use orq_agent_host_session_tools_2::agent_host::session_tools::SessionToolsGrant;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ANTIGRAVITY_LOGIN, ModelSelection, ProviderSession, ProviderSessionStatus, RuntimeEvent};
use rt::{Error, Promise, Result};
use serde_json::json;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// What a missing or expired Google login is told as.
pub static SIGN_IN: LazyLock<String> = LazyLock::new(|| format!("Sign in to Antigravity on this host with {ANTIGRAVITY_LOGIN}"));

/// `clientInfo`: how the adapter names itself to the CLI.
pub static CLIENT_INFO: LazyLock<AcpClientInfo> =
    LazyLock::new(|| AcpClientInfo { name: "orquester".to_owned(), version: "0.0.0".to_owned() });

/// What a failure is told as. OAuth flows and RPC error data may contain private details. Never relay them to clients or logs.
pub fn failure_message(error: &Error) -> String {
    todo!()
}

/// [`initialize`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AntigravityInit {
    pub version: String,
    pub capabilities: AgentCapabilities,
}

/// The ACP handshake, without a sign-in. `Err` for a server that is not Google's, or one older than this build supports.
pub async fn initialize(connection: &AcpConnection) -> Result<AntigravityInit> {
    todo!()
}

/// Why the open turn will end `failed`: the first failure of its prompts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TurnFailure {
    reason: String,
    message: String,
}

/// One thread's live CLI and conversation.
pub struct AntigravitySession {
    pub events: Rc<AntigravityEvents>,
    pub config: AntigravityConfig,
    context: AdapterContext,
    input: StartSessionInput,
    /// Set by [`Self::new`] right after the spawn, whose callbacks need the session.
    connection: OnceCell<Rc<AcpConnection>>,
    created_at: String,
    /// The provider's conversation; "" until it opened.
    session_id: RefCell<String>,
    grant: RefCell<Option<SessionToolsGrant>>,
    capabilities: RefCell<AgentCapabilities>,
    selection: RefCell<ModelSelection>,
    /// The outstanding `session/prompt` calls, by `prompt_seq`: each settles once its answer was handled.
    prompts: RefCell<IndexMap<u64, Promise<()>>>,
    prompt_seq: Cell<u64>,
    interrupted: Cell<bool>,
    full_access: Cell<bool>,
    failure: RefCell<Option<TurnFailure>>,
    ready: Cell<bool>,
    /// The one stop, once started.
    stopping: RefCell<Option<Promise<()>>>,
}

impl AntigravitySession {
    /// Spawn `command` for the thread; [`Self::open`] does the handshake. `on_exit` is called once, with this session, when the CLI is gone and
    /// its rows were pushed: the adapter compares it (`Rc::ptr_eq`) with the thread's current one. `Err` when the environment cannot be built
    /// or `spawn` throws.
    pub fn new(
        context: AdapterContext,
        input: StartSessionInput,
        command: &str,
        push: Rc<dyn Fn(RuntimeEvent)>,
        on_exit: Rc<dyn Fn(&Rc<AntigravitySession>)>,
    ) -> Result<Rc<Self>> {
        todo!()
    }

    /// The session as the host lists it (TS `snapshot`).
    pub fn snapshot(&self) -> ProviderSession {
        let active_turn_id = self.events.turn_id();
        let session_id = self.session_id.borrow().clone();
        ProviderSession {
            thread_id: self.input.thread_id.clone(),
            runtime_mode: self.input.runtime_mode,
            cwd: Some(self.input.cwd.clone()),
            created_at: self.created_at.clone(),
            updated_at: self.context.clock.now_iso(),
            model: Some(self.config.model().unwrap_or_else(|| self.selection.borrow().model.clone())),
            status: if !self.ready.get() {
                ProviderSessionStatus::Starting
            } else if active_turn_id.is_some() {
                ProviderSessionStatus::Running
            } else {
                ProviderSessionStatus::Ready
            },
            active_turn_id,
            resume_cursor: (!session_id.is_empty()).then(|| json!({ "schemaVersion": 1, "sessionId": session_id })),
            last_error: None,
        }
    }

    /// Handshake, the session-tools grant, then `session/new`, or `session/resume` with a cursor of ours. The caller stops the session when
    /// this fails.
    pub fn open(self: &Rc<Self>) -> Promise<Result<ProviderSession>> {
        todo!()
    }

    /// Prompt the CLI: a new turn, or a steer of the open one. Settles once the prompt is on its way, not when it is answered.
    pub fn send(self: &Rc<Self>, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }

    /// Cancel the open turn, when `turn_id` is absent or names it; a CLI that does not settle in time is stopped.
    pub fn interrupt(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<()> {
        todo!()
    }

    /// Close the conversation and stop the CLI. Every call answers the same stop.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
}
