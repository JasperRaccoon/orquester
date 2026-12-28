//! Port of apps/daemon/src/agent-chat/testing.ts
//!
//! What the three service tests share: the manual clock, and the daemon's own chat routes, faked.
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatSessionSummaryFields, LatestTurnSummary, ThreadHeadQuery, ThreadSessionStatus, TurnState, thread_head_of};
use orq_agent_chat_3::agent_chat::chat_sessions::{ChatSessionCreateInput, ChatSessionManager};
use orq_config_3::config_pkg::AgentChatHome;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures;
use orq_mcp_3::mcp::testing::{FakeDaemonApi, ResponderCall, bus_event_on};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::date::Date;
use rt::json;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Timer {
    id: u64,
    at: i64,
    f: Box<dyn FnOnce()>,
}

/// Manual timers: `advance` runs what came due, in order, at once. Never a real sleep.
pub struct FakeClock {
    pub t: Cell<i64>,
    next_id: Cell<u64>,
    timers: Rc<RefCell<Vec<Timer>>>,
}
impl FakeClock {
    pub fn at(t: i64) -> Rc<Self> {
        Rc::new(Self { t: Cell::new(t), next_id: Cell::default(), timers: Rc::default() })
    }
    pub fn pending(&self) -> usize {
        self.timers.borrow().len()
    }
    pub fn next_at(&self) -> Option<i64> {
        self.timers.borrow().iter().map(|timer| timer.at).min()
    }
    pub fn advance(&self, ms: i64) {
        self.t.set(self.t.get() + ms);
        while let Some(due) = self.take_due() {
            (due.f)();
        }
    }
    fn take_due(&self) -> Option<Timer> {
        let mut timers = self.timers.borrow_mut();
        let due = (0..timers.len()).filter(|&i| timers[i].at <= self.t.get()).min_by_key(|&i| (timers[i].at, timers[i].id))?;
        Some(timers.remove(due))
    }
}
impl Clock for FakeClock {
    fn now(&self) -> Date {
        Date::from_ms(self.t.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        let id = self.next_id.replace(self.next_id.get() + 1);
        self.timers.borrow_mut().push(Timer { id, at: self.t.get() + ms.max(0), f });
        let timers = Rc::downgrade(&self.timers);
        ClockTimer::new(move || {
            let Some(timers) = timers.upgrade() else { return };
            let at = timers.borrow().iter().position(|timer| timer.id == id);
            let cancelled = at.map(|at| timers.borrow_mut().remove(at));
            drop(cancelled); // out of the borrow
        })
    }
}

/// A command as the host was sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct Posted {
    pub path: String,
    pub body: Value,
}

type Hook = RefCell<Option<Rc<dyn Fn(&Value)>>>;
fn fire(hook: &Hook, body: &Value) {
    let hook = hook.borrow().clone();
    if let Some(hook) = hook {
        hook(body);
    }
}

/// The daemon's own routes, faked: the head read, the interrupt, account and turn commands (each answered from its receipt when its id was
/// seen before), the bus.
pub struct FakeApi {
    pub api: Rc<FakeDaemonApi>,
    /// What the host's live head read adds: laid over the answer, its `head` over the thread's.
    pub head: RefCell<Value>,
    pub turn_answer: RefCell<DaemonResponse>,
    /// Commands the host already received, by id.
    pub receipts: Rc<RefCell<Vec<String>>>,
    /// The head was read; its answer is on its way.
    pub on_head: Hook,
    /// An interrupt the host had not seen, by its body.
    pub on_interrupt: Hook,
    /// An account switch the host had not seen, by its body.
    pub on_account: Hook,
    /// Every turn posted, a repeat too, by its body.
    pub on_turn: Hook,
}
impl FakeApi {
    pub fn new() -> Rc<Self> {
        Self::with_receipts(Rc::default())
    }
    /// The same host, after the daemon restarted: it has `receipts`.
    pub fn with_receipts(receipts: Rc<RefCell<Vec<String>>>) -> Rc<Self> {
        let api = FakeDaemonApi::new();
        let this = Rc::new(Self {
            api: api.clone(),
            head: RefCell::new(json!({})),
            turn_answer: RefCell::new(ok(9)),
            receipts,
            on_head: Hook::default(),
            on_interrupt: Hook::default(),
            on_account: Hook::default(),
            on_turn: Hook::default(),
        });
        let (reads, posts) = (Rc::downgrade(&this), Rc::downgrade(&this));
        api.on_fn(DaemonMethod::Get, "/api/sessions/*", move |_| Ok(reads.upgrade().unwrap().answer_head()));
        api.on_fn(DaemonMethod::Post, "/api/sessions/*", move |call| Ok(posts.upgrade().unwrap().answer_command(call)));
        this
    }

    fn answer_head(&self) -> DaemonResponse {
        let mut body = json::to_value(&thread_head_of(&fixtures::snapshot(), &ThreadHeadQuery::default()));
        let mut over = self.head.borrow().clone();
        if let Some(head) = over.as_object_mut().unwrap().remove("head") {
            json::spread(body["head"].as_object_mut().unwrap(), &head);
        }
        json::spread(body.as_object_mut().unwrap(), &over);
        fire(&self.on_head, &Value::Null);
        DaemonResponse { status: 200, body }
    }

    fn answer_command(&self, call: &ResponderCall) -> DaemonResponse {
        let body = call.body.clone().unwrap_or_default();
        let command_id = body["commandId"].as_str().unwrap_or_default().to_owned();
        if call.path.ends_with("/turn") {
            fire(&self.on_turn, &body);
        }
        if self.receipts.borrow().contains(&command_id) {
            return ok(5);
        }
        if call.path.ends_with("/interrupt") {
            self.receipts.borrow_mut().push(command_id);
            fire(&self.on_interrupt, &body);
            return ok(6);
        }
        if call.path.ends_with("/account") {
            self.receipts.borrow_mut().push(command_id);
            fire(&self.on_account, &body);
            return ok(8);
        }
        let answer = self.turn_answer.borrow().clone();
        if answer.status < 400 {
            self.receipts.borrow_mut().push(command_id);
        }
        answer
    }

    pub fn posts(&self) -> Vec<Posted> {
        posts(&self.api)
    }
    /// The bodies posted to `…/<command>`.
    pub fn sent(&self, command: &str) -> Vec<Value> {
        self.posts().into_iter().filter(|post| post.path.ends_with(&format!("/{command}"))).map(|post| post.body).collect()
    }
    pub fn interrupts(&self) -> Vec<Value> {
        self.sent("interrupt")
    }
    pub fn turns(&self) -> Vec<Value> {
        self.sent("turn")
    }
    /// `session.updated` of tab `id`.
    pub fn emit(&self, id: &str) {
        self.api.emit(&bus_event_on("sessions", "session.updated", json!({ "id": id })));
    }
}

/// Every command posted to `api`, in order.
pub fn posts(api: &FakeDaemonApi) -> Vec<Posted> {
    let calls = api.calls.borrow();
    let posts = calls.iter().filter(|call| call.method == DaemonMethod::Post);
    posts.map(|call| Posted { path: call.path.clone(), body: call.body.clone().unwrap_or_default() }).collect()
}

pub fn ok(seq: i64) -> DaemonResponse {
    DaemonResponse { status: 200, body: json!({ "seq": seq }) }
}
pub fn refusal(status: i64, code: &str, message: &str) -> DaemonResponse {
    DaemonResponse { status, body: json!({ "error": { "code": code, "message": message } }) }
}

pub fn iso(ms: i64) -> String {
    rt::date::iso(ms)
}

/// Tab `s1`, a chat on `account_id` ("" is the system login).
pub fn chat_input(ref_id: &str, account_id: &str) -> ChatSessionCreateInput {
    ChatSessionCreateInput {
        id: "s1".into(),
        ref_id: ref_id.into(),
        title: "chat".into(),
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        order: 0,
        account_id: account_id.into(),
        home: if account_id.is_empty() { AgentChatHome::System } else { AgentChatHome::Account },
        ..Default::default()
    }
}
/// A manager holding just that tab.
pub fn chat_with(input: ChatSessionCreateInput) -> Rc<ChatSessionManager> {
    let chat = ChatSessionManager::new(Default::default());
    chat.create(input).unwrap();
    chat
}

pub fn turn_of(id: &str, state: TurnState) -> Option<Option<LatestTurnSummary>> {
    Some(Some(LatestTurnSummary { turn_id: Some(id.into()), state, started_at: None, completed_at: None, origin: rt::Origin::new() }))
}

/// A tab with nothing going on.
pub fn idle_fields() -> AgentChatSessionSummaryFields {
    AgentChatSessionSummaryFields {
        has_pending_approvals: Some(false),
        has_pending_user_input: Some(false),
        has_actionable_proposed_plan: Some(false),
        background_liveness: Some(None),
        latest_turn: turn_of("turn-1", TurnState::Completed),
        chat_session_status: Some(ThreadSessionStatus::Ready),
        goal: Some(None),
        delegate_view: None,
    }
}
