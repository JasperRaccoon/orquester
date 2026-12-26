//! Port of apps/daemon/src/agent-chat/scheduled-prompts.ts
//!
//! Scheduled prompts (`scheduled_prompts.rs` of the agent-chat API): composer messages the daemon sends into their chat at a set time, so
//! the user need not be there.
//!
//! Each prompt lives on its chat's tab record (`ChatSessionManager::set_scheduled_prompts`, persisted in `sessions.json`) before a timer is
//! armed, and every step it takes is persisted before it is taken, so a restart, a deploy or a crash loses none:
//! [`ChatScheduledPrompts::start`] re-arms every one, and one that came due while the daemon was down goes out as soon as the daemon's API is
//! bound.
//!
//! At its time a prompt is posted through the chat's own `/turn` route (through `DaemonApi`, so it is gated, receipted and broadcast as the
//! GUI's send) with `ifIdle`, under the command id `scheduled:<promptId>:<attempts>`. A daemon that died mid-post re-posts under the same id,
//! and the host's receipt answers it without a second send. Then:
//! - sent: the prompt leaves the list, it is the chat's message now;
//! - the chat is busy (a turn, an approval, a question): `waiting`, sent once the chat is idle (woken by the tab's "updated" lifecycle event,
//!   never a poll);
//! - the host is unavailable (restarting, the thread not created yet): tried again shortly;
//! - the chat refused it: `failed`, with the reason, kept until the user retries or cancels it.
//!
//! Every decision about a chat runs in that chat's lane, one after another.
use indexmap::IndexMap;
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionManager;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, ScheduledPrompt, ScheduledPromptCancelResponse, ScheduledPromptsResponse,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_root_6::sessions::SessionLifecycle;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::console::Logger;
use rt::events::Subscription;
use rt::promise::Promise;
use rt::{ErrorClass, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A refusal the routes map onto the §6.2 envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledPromptError {
    pub message: String,
    pub code: AgentChatErrorCode,
}
impl ScheduledPromptError {
    pub fn new(message: impl Into<String>, code: AgentChatErrorCode) -> Self {
        Self { message: message.into(), code }
    }
}
impl ErrorClass for ScheduledPromptError {
    fn name(&self) -> Cow<'static, str> {
        "ScheduledPromptError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// The tab records the service reads and writes ([`ChatSessionManager`]).
pub trait ScheduledPromptsChat {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    fn list(&self) -> Vec<SessionSummary>;
    fn scheduled_prompts_of(&self, id: &str) -> Vec<ScheduledPrompt>;
    fn set_scheduled_prompts(&self, id: &str, prompts: &[ScheduledPrompt]);
    /// Only `closed` and `updated` are listened to.
    fn lifecycle(&self) -> &SessionLifecycle;
}
impl ScheduledPromptsChat for ChatSessionManager {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        ChatSessionManager::get(self, id)
    }
    fn list(&self) -> Vec<SessionSummary> {
        ChatSessionManager::list(self, None)
    }
    fn scheduled_prompts_of(&self, id: &str) -> Vec<ScheduledPrompt> {
        ChatSessionManager::scheduled_prompts_of(self, id)
    }
    fn set_scheduled_prompts(&self, id: &str, prompts: &[ScheduledPrompt]) {
        ChatSessionManager::set_scheduled_prompts(self, id, prompts);
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
}

/// The constructor argument of [`ChatScheduledPrompts`].
#[derive(Clone)]
pub struct ScheduledPromptsOptions {
    pub chat: Rc<dyn ScheduledPromptsChat>,
    pub clock: Rc<dyn Clock>,
    /// Silent when `None`; `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
    /// How soon a post the host could not take is tried again (default 30 s).
    pub retry_ms: Option<i64>,
}
impl ScheduledPromptsOptions {
    /// `{chat, clock}`: every optional field absent.
    pub fn new(chat: Rc<dyn ScheduledPromptsChat>, clock: Rc<dyn Clock>) -> Self {
        Self { chat, clock, logger: None, retry_ms: None }
    }
}

/// The command id a prompt's attempt posts under: the same across a re-post, new for each retry.
pub fn scheduled_prompt_command_id(prompt: &ScheduledPrompt) -> String {
    format!("scheduled:{}:{}", prompt.id, prompt.attempts)
}

/// The scheduler. The user's three actions answer a [`Promise`]: they are queued in the chat's lane at the call and finish whether or not
/// anyone awaits them; a refusal is a [`ScheduledPromptError`].
pub struct ChatScheduledPrompts {
    opts: ScheduledPromptsOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// One timer per prompt, keyed `<sessionId>\n<promptId>`, told apart by their number (TS compares the timer objects).
    timers: RefCell<IndexMap<String, (u64, ClockTimer)>>,
    next_timer: Cell<u64>,
    /// One lane per chat, by its tail.
    lanes: RefCell<IndexMap<String, Promise<()>>>,
    /// Per chat, whether its last summary read busy: a prompt waits for the busy → idle edge.
    busy: RefCell<IndexMap<String, bool>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    on_closed: RefCell<Option<Subscription>>,
    on_updated: RefCell<Option<Subscription>>,
}
impl ChatScheduledPrompts {
    /// Nothing is armed until [`Self::start`], nothing is sent until [`Self::attach_api`].
    pub fn new(opts: ScheduledPromptsOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            timers: RefCell::default(),
            next_timer: Cell::default(),
            lanes: RefCell::default(),
            busy: RefCell::default(),
            started: Cell::default(),
            stopped: Cell::default(),
            on_closed: RefCell::default(),
            on_updated: RefCell::default(),
        })
    }

    /// Boot, once the tab records are loaded: a prompt caught `sending` by the restart goes back to `waiting` (it re-posts under the same
    /// command id, which the host's receipt dedupes), and every prompt is armed again; one already due fires once the API is bound
    /// ([`Self::attach_api`]).
    pub fn start(self: &Rc<Self>) {
        todo!()
    }

    /// Bind the daemon's own API: every prompt that came due before it existed goes out now.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        todo!()
    }

    /// Cancel every timer and stop listening; nothing is sent from now on.
    pub fn stop(&self) {
        todo!()
    }

    /// Resolves once every decision queued so far has run (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    /// Schedule a prompt; `body` is the raw request body. A repeat of the same id answers the list as it is (a retried request).
    pub fn create(self: &Rc<Self>, session_id: &str, body: &Value) -> Promise<Result<ScheduledPromptsResponse>> {
        todo!()
    }

    /// Cancel a prompt that has not gone out; answers it whole, so the composer can take it back.
    pub fn cancel(self: &Rc<Self>, session_id: &str, prompt_id: &str) -> Promise<Result<ScheduledPromptCancelResponse>> {
        todo!()
    }

    /// Send a prompt now, whatever its time: also the retry of a failed one. A busy chat gets it once idle.
    pub fn send_now(self: &Rc<Self>, session_id: &str, prompt_id: &str) -> Promise<Result<ScheduledPromptsResponse>> {
        todo!()
    }
}
