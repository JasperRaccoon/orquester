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
use orq_agent_chat_1::agent_chat::lineage::ReceiverGate;
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionManager;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, AgentChatErrorCode, InteractionMode, MAX_SCHEDULE_AHEAD_MS, MAX_SCHEDULED_PROMPTS_PER_CHAT, MAX_TURN_ATTACHMENTS,
    MAX_TURN_INPUT_CHARS, ScheduledPrompt, ScheduledPromptCancelResponse, ScheduledPromptState, ScheduledPromptTurn, ScheduledPromptsResponse,
    ThreadSessionStatus, TurnState, agent_chat_command_path, agent_chat_routes, scheduled_prompt_view,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::expect_ok;
use orq_root_6::sessions::SessionLifecycle;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::console::{Logger, inspect_fields};
use rt::events::Subscription;
use rt::promise::{Deferred, Promise};
use rt::{ErrorClass, Result, date, json, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::future::Future;
use std::rc::Rc;

/// A post the host could not take (restarting, the thread not created yet) is tried again after this.
const DEFAULT_RETRY_MS: i64 = 30_000;
const MAX_CONTEXT_CHIPS: usize = 50;
const MAX_MODEL_SELECTION_JSON: usize = 8_000;
const MAX_REFS_JSON: usize = 64_000;

/// A refusal the routes map onto the envelope.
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

/// What one attempt to post a prompt came to.
enum PostOutcome {
    Sent,
    Busy,
    Unavailable,
    Refused(String),
}

fn is_busy(tab: &SessionSummary) -> bool {
    tab.latest_turn.iter().flatten().any(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending))
        || matches!(tab.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting))
        || tab.has_pending_approvals == Some(true)
        || tab.has_pending_user_input == Some(true)
        || tab.goal.iter().flatten().any(|goal| goal.continuing)
        // A busy account switch fences the chat's turns; its end is the idle edge that wakes prompts.
        || tab.account_switch.as_ref().is_some_and(Option::is_some)
}

fn timer_key(session_id: &str, prompt_id: &str) -> String {
    format!("{session_id}\n{prompt_id}")
}

/// Earliest time first; a time that does not read keeps its place.
fn sort_by_time(prompts: &mut Vec<ScheduledPrompt>) {
    rt::sort::sort_by(prompts, |a: &ScheduledPrompt, b: &ScheduledPrompt| date::parse(&a.send_at).partial_cmp(&date::parse(&b.send_at)).unwrap_or(Ordering::Equal));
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

    fn retry_ms(&self) -> i64 {
        self.opts.retry_ms.unwrap_or(DEFAULT_RETRY_MS)
    }

    fn now_ms(&self) -> i64 {
        self.opts.clock.now().ms().unwrap_or_default()
    }

    // Lifecycle

    /// Boot, once the tab records are loaded: a prompt caught `sending` by the restart goes back to `waiting` (it re-posts under the same
    /// command id, which the host's receipt dedupes), and every prompt is armed again; one already due fires once the API is bound
    /// ([`Self::attach_api`]).
    pub fn start(self: &Rc<Self>) {
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        let chat = self.opts.chat.clone();
        let this = self.clone();
        self.on_closed.replace(Some(chat.lifecycle().closed.on(move |closed| {
            this.forget_chat(&closed.id);
            this.busy.borrow_mut().shift_remove(&closed.id);
        })));
        let this = self.clone();
        self.on_updated.replace(Some(chat.lifecycle().updated.on(move |summary| this.updated(summary))));
        for tab in chat.list() {
            let mut prompts = chat.scheduled_prompts_of(&tab.id);
            if prompts.iter().any(|prompt| prompt.state == ScheduledPromptState::Sending) {
                for prompt in prompts.iter_mut().filter(|prompt| prompt.state == ScheduledPromptState::Sending) {
                    prompt.state = ScheduledPromptState::Waiting;
                }
                chat.set_scheduled_prompts(&tab.id, &prompts);
            }
            self.arm_chat(&tab.id);
        }
    }

    /// A chat that went idle sends the prompts that were waiting for it.
    fn updated(self: &Rc<Self>, summary: &SessionSummary) {
        let busy = is_busy(summary);
        let was = self.busy.borrow_mut().insert(summary.id.clone(), busy);
        if self.stopped.get() || self.api.borrow().is_none() || busy || was != Some(true) {
            return;
        }
        if self.has_waiting(&self.opts.chat.scheduled_prompts_of(&summary.id)) {
            self.wake(&summary.id);
        }
    }

    fn has_waiting(&self, prompts: &[ScheduledPrompt]) -> bool {
        prompts.iter().any(|prompt| prompt.state == ScheduledPromptState::Waiting)
    }

    /// Bind the daemon's own API: every prompt that came due before it existed goes out now.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        self.api.replace(Some(api));
        if !self.started.get() {
            return;
        }
        for tab in self.opts.chat.list() {
            self.arm_chat(&tab.id);
        }
    }

    /// Cancel every timer and stop listening; nothing is sent from now on.
    pub fn stop(&self) {
        self.stopped.set(true);
        for listener in [self.on_closed.take(), self.on_updated.take()].into_iter().flatten() {
            listener.off();
        }
        for (_, timer) in self.timers.take().into_values() {
            timer.cancel();
        }
    }

    /// Resolves once every decision queued so far has run (tests, shutdown).
    pub async fn idle(&self) {
        loop {
            let lanes: Vec<Promise<()>> = self.lanes.borrow().values().cloned().collect();
            if lanes.is_empty() {
                return;
            }
            for lane in lanes {
                lane.await;
            }
            // The lane that just ended leaves the list before the next look.
            rt::promise::after_microtasks(1).await;
        }
    }

    /// Run `task` in the chat's lane, once every step before it there has settled; never before the caller goes on. It runs to its end,
    /// awaited or not.
    fn lane<T: Clone + 'static>(self: &Rc<Self>, id: &str, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let tail = Deferred::new();
        let before = self.lanes.borrow_mut().insert(id.to_owned(), tail.promise());
        let (this, id) = (self.clone(), id.to_owned());
        rt::spawn(async move {
            if let Some(before) = before {
                before.await;
            }
            rt::promise::after_microtasks(1).await;
            let result = task.await;
            rt::spawn(async move {
                // The caller hears the result first, then the lane is free.
                rt::promise::after_microtasks(1).await;
                {
                    let mut lanes = this.lanes.borrow_mut();
                    if lanes.get(&id).is_some_and(|last| last.ptr_eq(&tail.promise())) {
                        lanes.shift_remove(&id);
                    }
                }
                tail.resolve(());
            })
            .detach();
            result
        })
    }

    fn forget_chat(&self, session_id: &str) {
        let prefix = timer_key(session_id, "");
        let mut gone = Vec::new();
        self.timers.borrow_mut().retain(|key, (_, timer)| {
            let own = key.starts_with(&prefix);
            if own {
                gone.push(timer.clone());
            }
            !own
        });
        for timer in gone {
            timer.cancel();
        }
    }

    fn forget(&self, session_id: &str, prompt_id: &str) {
        let armed = self.timers.borrow_mut().shift_remove(&timer_key(session_id, prompt_id));
        if let Some((_, timer)) = armed {
            timer.cancel();
        }
    }

    /// Arm every `scheduled` prompt of the chat at its time, and wake the `waiting` ones.
    fn arm_chat(self: &Rc<Self>, session_id: &str) {
        let prompts = self.opts.chat.scheduled_prompts_of(session_id);
        for prompt in prompts.iter().filter(|prompt| prompt.state == ScheduledPromptState::Scheduled) {
            self.arm(session_id, &prompt.id, date::parse_ms(&prompt.send_at));
        }
        if self.has_waiting(&prompts) {
            self.wake(session_id);
        }
    }

    /// The prompt's timer, at `at` (at once when that passed, or does not read). One that fires before `at` (clamped by the platform, or
    /// early) waits on.
    fn arm(self: &Rc<Self>, session_id: &str, prompt_id: &str, at: Option<i64>) {
        self.forget(session_id, prompt_id);
        if self.stopped.get() {
            return;
        }
        let key = timer_key(session_id, prompt_id);
        let delay = at.map_or(0, |at| (at - self.now_ms()).max(0));
        let number = self.next_timer.get();
        self.next_timer.set(number + 1);
        let (this, own_key, session_id, prompt_id) = (self.clone(), key.clone(), session_id.to_owned(), prompt_id.to_owned());
        let fire = move || {
            {
                let mut timers = this.timers.borrow_mut();
                if timers.get(&own_key).is_some_and(|(armed, _)| *armed == number) {
                    timers.shift_remove(&own_key);
                }
            }
            if at.is_some_and(|at| at > this.now_ms()) {
                this.arm(&session_id, &prompt_id, at);
            } else {
                this.wake(&session_id);
            }
        };
        let timer = self.opts.clock.set_timeout(Box::new(fire), delay);
        self.timers.borrow_mut().insert(key, (number, timer));
    }

    /// Send what is due in the chat, in its lane. Nothing it does can fail: TS logs here what its tab records could throw.
    fn wake(self: &Rc<Self>, session_id: &str) {
        if self.stopped.get() {
            return;
        }
        let (this, id) = (self.clone(), session_id.to_owned());
        self.lane(session_id, async move { this.send_due(&id).await }).detach();
    }

    // Sending

    /// Post every due prompt of the chat, oldest time first, until one cannot go out.
    async fn send_due(self: &Rc<Self>, session_id: &str) {
        loop {
            let now = self.now_ms();
            let mut due = self.opts.chat.scheduled_prompts_of(session_id);
            due.retain(|prompt| match prompt.state {
                ScheduledPromptState::Waiting => true,
                ScheduledPromptState::Scheduled => date::parse_ms(&prompt.send_at).is_some_and(|at| at <= now),
                _ => false,
            });
            sort_by_time(&mut due);
            let Some(due) = due.into_iter().next() else { return };
            if !self.send(session_id, &due).await {
                return;
            }
        }
    }

    /// One attempt at `prompt`. True when it went out (the next due one may follow).
    async fn send(self: &Rc<Self>, session_id: &str, prompt: &ScheduledPrompt) -> bool {
        let api = self.api.borrow().clone();
        let Some(api) = api else {
            // `attach_api` wakes it; until then it is due and waits.
            self.set_state(session_id, &prompt.id, ScheduledPromptState::Waiting);
            return false;
        };
        self.forget(session_id, &prompt.id);
        let retry_at = || Some(self.now_ms() + self.retry_ms());
        match self.post(&*api, session_id, prompt).await {
            PostOutcome::Sent => {
                self.remove(session_id, &prompt.id);
                true
            }
            PostOutcome::Busy => {
                self.set_state(session_id, &prompt.id, ScheduledPromptState::Waiting);
                if self.opts.chat.get(session_id).is_some_and(|tab| is_busy(&tab)) {
                    // The summary's busy → idle edge wakes it (`updated`).
                    self.busy.borrow_mut().insert(session_id.to_owned(), true);
                } else {
                    // Busy only by the thread's own head, which the summary may never mark: look again shortly.
                    self.arm(session_id, &prompt.id, retry_at());
                }
                false
            }
            PostOutcome::Unavailable => {
                // One sent ahead of its time stays `waiting`: as `scheduled`, the retry would leave it for its `send_at`.
                self.set_state(session_id, &prompt.id, prompt.state);
                self.arm(session_id, &prompt.id, retry_at());
                false
            }
            PostOutcome::Refused(message) => {
                if let Some(logger) = &self.opts.logger {
                    let fields = inspect_fields(&[("sessionId", session_id.into()), ("message", message.as_str().into())]);
                    logger.warn(&format!("[scheduled-prompts] the chat refused a scheduled prompt {fields}"));
                }
                self.update(session_id, &prompt.id, |prompt| {
                    prompt.state = ScheduledPromptState::Failed;
                    prompt.error = Some(message.clone());
                    prompt.origin = prompt.origin.then("error");
                    prompt.attempts = prompt.attempts.saturating_add(1);
                });
                // The others still go out: this one waits for the user.
                true
            }
        }
    }

    /// Post the prompt's turn under its command id, only into a chat that can take it.
    async fn post(&self, api: &dyn DaemonApi, session_id: &str, prompt: &ScheduledPrompt) -> PostOutcome {
        let Some(tab) = self.opts.chat.get(session_id) else { return PostOutcome::Refused("The chat was closed.".into()) };
        match takes_message(api, session_id, &tab).await {
            Ok(true) => {}
            Ok(false) => return PostOutcome::Busy,
            Err(_) => return PostOutcome::Unavailable,
        }
        // Persisted before the post: a restart from here re-posts under the same command id.
        self.set_state(session_id, &prompt.id, ScheduledPromptState::Sending);
        let mut body = Map::new();
        body.insert("commandId".into(), scheduled_prompt_command_id(prompt).into());
        body.insert("input".into(), prompt.input.as_str().into());
        for (key, list) in [("attachments", &prompt.attachments), ("context", &prompt.context)] {
            if let Some(list) = list.as_ref().filter(|list| !list.is_empty()) {
                body.insert(key.into(), list.clone().into());
            }
        }
        if let Some(mode) = prompt.interaction_mode {
            body.insert("interactionMode".into(), mode.as_str().into());
        }
        if let Some(model) = &prompt.model_selection {
            body.insert("modelSelection".into(), model.clone());
        }
        body.insert("ifIdle".into(), true.into());
        let opts = DaemonRequestOptions { body: Some(body.into()), ..Default::default() };
        let path = agent_chat_command_path(session_id, AgentChatCommandName::Turn);
        let Ok(res) = api.request(DaemonMethod::Post, &path, opts).await else { return PostOutcome::Unavailable };
        if res.status < 400 {
            return PostOutcome::Sent;
        }
        let code = json::get_str(&res.body, &["error", "code"]);
        if res.status == 503 || code == Some(AgentChatErrorCode::HostUnavailable.as_str()) {
            return PostOutcome::Unavailable;
        }
        if res.status == 409 && code == Some(AgentChatErrorCode::TurnNotIdle.as_str()) {
            return PostOutcome::Busy;
        }
        let message = json::get_str(&res.body, &["error", "message"]).map(str::to_owned);
        PostOutcome::Refused(message.unwrap_or_else(|| format!("The chat refused the message ({}).", res.status)))
    }

    /// Every prompt of that id: a hand-edited record may repeat one, and a repeat left behind would be sent again and again.
    fn update(&self, session_id: &str, prompt_id: &str, change: impl Fn(&mut ScheduledPrompt)) {
        let mut prompts = self.opts.chat.scheduled_prompts_of(session_id);
        prompts.iter_mut().filter(|prompt| prompt.id == prompt_id).for_each(change);
        self.opts.chat.set_scheduled_prompts(session_id, &prompts);
    }

    fn set_state(&self, session_id: &str, prompt_id: &str, state: ScheduledPromptState) {
        self.update(session_id, prompt_id, |prompt| prompt.state = state);
    }

    fn remove(&self, session_id: &str, prompt_id: &str) {
        self.forget(session_id, prompt_id);
        let mut prompts = self.opts.chat.scheduled_prompts_of(session_id);
        prompts.retain(|prompt| prompt.id != prompt_id);
        self.opts.chat.set_scheduled_prompts(session_id, &prompts);
    }

    // The user's actions (routes)

    fn require_chat(&self, session_id: &str) -> Result<()> {
        match self.opts.chat.get(session_id) {
            Some(_) => Ok(()),
            None => Err(ScheduledPromptError::new("No chat session with that id.", AgentChatErrorCode::ThreadNotFound).into()),
        }
    }

    fn require_prompt(&self, session_id: &str, prompt_id: &str) -> Result<ScheduledPrompt> {
        self.require_chat(session_id)?;
        let found = self.opts.chat.scheduled_prompts_of(session_id).into_iter().find(|prompt| prompt.id == prompt_id);
        found.ok_or_else(|| ScheduledPromptError::new("That scheduled prompt was already sent or cancelled.", AgentChatErrorCode::ItemNotFound).into())
    }

    fn view(&self, session_id: &str) -> ScheduledPromptsResponse {
        ScheduledPromptsResponse {
            scheduled_prompts: self.opts.chat.scheduled_prompts_of(session_id).iter().map(scheduled_prompt_view).collect(),
        }
    }

    /// Schedule a prompt; `body` is the raw request body. A repeat of the same id answers the list as it is (a retried request).
    pub fn create(self: &Rc<Self>, session_id: &str, body: &Value) -> Promise<Result<ScheduledPromptsResponse>> {
        let (this, id, body) = (self.clone(), session_id.to_owned(), body.clone());
        self.lane(session_id, async move { this.create_now(&id, &body) })
    }

    fn create_now(self: &Rc<Self>, session_id: &str, body: &Value) -> Result<ScheduledPromptsResponse> {
        self.require_chat(session_id)?;
        let input = parse_create(body, self.now_ms())?;
        let mut prompts = self.opts.chat.scheduled_prompts_of(session_id);
        if prompts.iter().any(|prompt| prompt.id == input.id) {
            return Ok(self.view(session_id));
        }
        if prompts.len() >= MAX_SCHEDULED_PROMPTS_PER_CHAT {
            return Err(ScheduledPromptError::new(
                format!("This chat already has {MAX_SCHEDULED_PROMPTS_PER_CHAT} scheduled prompts. Cancel one first."),
                AgentChatErrorCode::CommandRejected,
            )
            .into());
        }
        let prompt = ScheduledPrompt { created_at: self.opts.clock.now().to_iso_string()?, ..input };
        let (prompt_id, at) = (prompt.id.clone(), date::parse_ms(&prompt.send_at));
        prompts.push(prompt);
        sort_by_time(&mut prompts);
        // Persisted first: a crash after this line still sends it.
        self.opts.chat.set_scheduled_prompts(session_id, &prompts);
        self.arm(session_id, &prompt_id, at);
        Ok(self.view(session_id))
    }

    /// Cancel a prompt that has not gone out; answers it whole, so the composer can take it back.
    pub fn cancel(self: &Rc<Self>, session_id: &str, prompt_id: &str) -> Promise<Result<ScheduledPromptCancelResponse>> {
        let (this, id, prompt_id) = (self.clone(), session_id.to_owned(), prompt_id.to_owned());
        self.lane(session_id, async move {
            let cancelled = this.require_prompt(&id, &prompt_id)?;
            // In the lane, a prompt is never mid-post here: `sending` is only a restart's leftover.
            this.remove(&id, &prompt_id);
            // Those due behind it have no timer of their own any more.
            this.arm_chat(&id);
            Ok(ScheduledPromptCancelResponse { scheduled_prompts: this.view(&id).scheduled_prompts, cancelled })
        })
    }

    /// Send a prompt now, whatever its time: also the retry of a failed one. A busy chat gets it once idle.
    pub fn send_now(self: &Rc<Self>, session_id: &str, prompt_id: &str) -> Promise<Result<ScheduledPromptsResponse>> {
        let (this, id, prompt_id) = (self.clone(), session_id.to_owned(), prompt_id.to_owned());
        self.lane(session_id, async move {
            if this.api.borrow().is_none() {
                return Err(ScheduledPromptError::new("The daemon is still starting. Try again in a moment.", AgentChatErrorCode::HostUnavailable).into());
            }
            let ready = ScheduledPrompt { state: ScheduledPromptState::Waiting, error: None, ..this.require_prompt(&id, &prompt_id)? };
            this.update(&id, &prompt_id, |prompt| *prompt = ready.clone());
            if this.send(&id, &ready).await {
                // Those due behind it have no timer of their own any more.
                this.arm_chat(&id);
            }
            Ok(this.view(&id))
        })
    }
}

/// Whether the chat takes a message now, by its summary and the thread's head. The head is read as it came: a part of it this build cannot
/// read must not hold a prompt back.
async fn takes_message(api: &dyn DaemonApi, session_id: &str, tab: &SessionSummary) -> Result<bool> {
    let res = api.request(DaemonMethod::Get, &agent_chat_routes::thread_head(session_id), DaemonRequestOptions::default()).await?;
    Ok(ReceiverGate::read(&expect_ok::<Value>(res)?)?.accepts(tab, false))
}

/// A create body, checked; the turn's own parts are the host's to judge when it is posted. Its `created_at` is the caller's to set.
fn parse_create(body: &Value, now: i64) -> Result<ScheduledPrompt> {
    let invalid = |message: &str| -> rt::Error { ScheduledPromptError::new(message, AgentChatErrorCode::InvalidCommand).into() };
    let Some(body) = body.as_object() else { return Err(invalid("A scheduled prompt is required.")) };
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let id = text("id").unwrap_or_default();
    // Prompt ids are client-minted: short, and safe inside a command id.
    if !rt::re!("^[A-Za-z0-9_-]{1,100}$").test(id) {
        return Err(invalid("id must be 1-100 letters, digits, - or _."));
    }
    let Some(at) = text("sendAt").and_then(date::parse_ms) else { return Err(invalid("sendAt must be a time.")) };
    if at - now > MAX_SCHEDULE_AHEAD_MS {
        return Err(invalid("A prompt can be scheduled at most 30 days ahead."));
    }
    let input = str16::trim(text("input").unwrap_or_default());
    // The list `key`; `None` for anything else. Left out, it is empty.
    let list = |key: &str| body.get(key).map_or(Some(Vec::new()), |list| list.as_array().cloned());
    let Some(attachments) = list("attachments").filter(|list| list.len() <= MAX_TURN_ATTACHMENTS && list.iter().all(is_attachment_ref)) else {
        return Err(invalid(&format!("attachments must be at most {MAX_TURN_ATTACHMENTS} uploaded attachments.")));
    };
    if input.is_empty() && attachments.is_empty() {
        return Err(invalid("The prompt is empty."));
    }
    if str16::len(input) > MAX_TURN_INPUT_CHARS {
        return Err(invalid(&format!("The prompt is over {MAX_TURN_INPUT_CHARS} characters.")));
    }
    let is_chip = |chip: &Value| has_strings(chip, &["kind", "label"]);
    let Some(context) = list("context").filter(|list| list.len() <= MAX_CONTEXT_CHIPS && list.iter().all(is_chip)) else {
        return Err(invalid("context must be composer chips."));
    };
    if str16::len(&json::stringify(&(&attachments, &context))) > MAX_REFS_JSON {
        return Err(invalid("attachments and context are too large."));
    }
    let interaction_mode = match body.get("interactionMode") {
        None => None,
        Some(mode) => match mode.as_str() {
            Some("default") => Some(InteractionMode::Default),
            Some("plan") => Some(InteractionMode::Plan),
            _ => return Err(invalid("interactionMode must be default or plan.")),
        },
    };
    let model_selection = body.get("modelSelection");
    if model_selection.is_some_and(|model| !has_strings(model, &["model"]) || str16::len(&json::stringify(model)) > MAX_MODEL_SELECTION_JSON) {
        return Err(invalid("modelSelection must name a model."));
    }
    Ok(ScheduledPrompt {
        id: id.to_owned(),
        created_at: String::new(),
        // Never in the past: one asked for "now" (or a clock a little behind) goes out at once.
        send_at: date::iso(at.max(now)),
        turn: ScheduledPromptTurn {
            input: input.to_owned(),
            attachments: Some(attachments).filter(|list| !list.is_empty()),
            context: Some(context).filter(|list| !list.is_empty()),
            interaction_mode,
            model_selection: model_selection.cloned(),
        },
        state: ScheduledPromptState::Scheduled,
        error: None,
        attempts: 0,
        origin: rt::Origin::ordered(&["id", "sendAt", "input", "attachments", "context", "interactionMode", "modelSelection", "createdAt", "state", "attempts"]),
    })
}

/// An object whose `keys` are all strings.
fn has_strings(value: &Value, keys: &[&str]) -> bool {
    value.is_object() && keys.iter().all(|key| value.get(*key).is_some_and(Value::is_string))
}
fn is_attachment_ref(value: &Value) -> bool {
    has_strings(value, &["type", "id", "name"])
}

#[cfg(test)]
#[path = "scheduled_prompts_test.rs"]
mod scheduled_prompts_test;
