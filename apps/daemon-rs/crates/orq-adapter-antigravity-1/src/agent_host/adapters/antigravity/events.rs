//! Port of apps/daemon/src/agent-host/adapters/antigravity/events.ts
//!
//! Antigravity adapter: one thread's ACP updates and permission requests as runtime events.
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{RequestPermissionResponse, SessionUpdate, ToolCallUpdate};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterContext;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, CanonicalRequestType, RuntimeEvent, RuntimeEventBody, TurnCompletedPayload,
};
use rt::{Deferred, Promise, Result};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What [`AntigravityEvents::emit`] stamps and pushes: a runtime event without its thread, event id and time. A [`RuntimeEventBody`]
/// converts into one of no item and no request.
#[derive(Clone, Debug, PartialEq)]
pub struct AntigravityEventBody {
    pub item_id: Option<String>,
    pub request_id: Option<String>,
    pub body: RuntimeEventBody,
}
impl AntigravityEventBody {
    /// `body` of the item `item_id`.
    pub fn of_item(item_id: impl Into<String>, body: RuntimeEventBody) -> Self {
        Self { item_id: Some(item_id.into()), request_id: None, body }
    }
    /// `body` of the request `request_id`.
    pub fn of_request(request_id: impl Into<String>, body: RuntimeEventBody) -> Self {
        Self { item_id: None, request_id: Some(request_id.into()), body }
    }
}
impl From<RuntimeEventBody> for AntigravityEventBody {
    fn from(body: RuntimeEventBody) -> Self {
        Self { item_id: None, request_id: None, body }
    }
}

/// One choice the CLI offered with a permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PermissionChoice {
    option_id: String,
    name: String,
    kind: String,
}

/// A parked permission request. Taken out of the map before it is settled, which answers the CLI and then emits its one resolution row.
#[derive(Clone)]
struct Pending {
    question: bool,
    /// The tool call it is about; a question's answer is keyed by it.
    item_id: String,
    request_type: CanonicalRequestType,
    options: Rc<Vec<PermissionChoice>>,
    answer: Deferred<RequestPermissionResponse>,
}

/// One ACP stream per thread. JSON-RPC requests stay parked off the stdout read loop.
///
/// Shared as `Rc<AntigravityEvents>`. No borrow is held while `push` is called.
pub struct AntigravityEvents {
    context: AdapterContext,
    thread_id: String,
    push: Rc<dyn Fn(RuntimeEvent)>,
    auto_compact_at: Option<i64>,
    turn_id: RefCell<Option<String>>,
    /// The assistant message being streamed.
    assistant_id: RefCell<Option<String>>,
    limit_warned: Cell<bool>,
    /// The open tool calls, by id.
    calls: RefCell<IndexMap<String, ToolCallUpdate>>,
    /// By request id.
    pending: RefCell<IndexMap<String, Pending>>,
}

impl AntigravityEvents {
    /// The events of `thread_id`, handed to `push`. `auto_compact_at`: the user's limit this process compacts at, in tokens.
    pub fn new(context: AdapterContext, thread_id: impl Into<String>, push: Rc<dyn Fn(RuntimeEvent)>, auto_compact_at: Option<i64>) -> Self {
        Self {
            context,
            thread_id: thread_id.into(),
            push,
            auto_compact_at,
            turn_id: RefCell::default(),
            assistant_id: RefCell::default(),
            limit_warned: Cell::default(),
            calls: RefCell::default(),
            pending: RefCell::default(),
        }
    }

    /// The open turn, which every event carries.
    pub fn turn_id(&self) -> Option<String> {
        self.turn_id.borrow().clone()
    }

    /// Open (or, with `None`, forget) the turn without emitting anything.
    pub fn set_turn_id(&self, turn_id: Option<String>) {
        *self.turn_id.borrow_mut() = turn_id;
    }

    /// Stamp an event with the thread, a new id, the time and the open turn, and push it.
    pub fn emit(&self, event: impl Into<AntigravityEventBody>) {
        todo!()
    }

    /// A `runtime.warning`.
    pub fn warn(&self, message: &str) {
        todo!()
    }

    /// Map one session update that [`AntigravityConfig`](super::config::AntigravityConfig) did not take. An unknown one warns.
    pub fn update(&self, update: &SessionUpdate) {
        todo!()
    }

    /// `session/request_permission`: the answer to the CLI, parked until the user (or a cancel) gives it. The request's row is out when this
    /// returns. Answers `cancelled` at once to an invalid, ambiguous or out-of-session request, and the CLI's single-use approval to a
    /// `full_access` chat, except for a question.
    pub fn ask(&self, params: &Value, session_id: &str, full_access: bool) -> Promise<RequestPermissionResponse> {
        todo!()
    }

    /// The user's answer to a parked request: `answers` exactly for a question. `Err` when no such request is parked.
    pub fn respond(&self, request_id: &str, decision: ApprovalDecision, answers: Option<Map<String, Value>>) -> Result<()> {
        todo!()
    }

    /// Settle every parked request as nobody's answer (`withdrawn`).
    pub fn cancel_requests(&self) {
        todo!()
    }

    /// End the open turn: its requests, text and tool calls are closed first. Nothing without one.
    pub fn finish(&self, payload: TurnCompletedPayload) {
        todo!()
    }
}
