//! Port of apps/daemon/src/agent-chat/delegates.ts
//!
//! The delegate stop cascade: a chat's delegated tasks stop when it does.
//!
//! When a chat's turn is interrupted, its agent stopped or its tab closed, by anyone, every unfinished chat it delegated a task
//! to (`lineage.relation == Delegate` naming it as the parent), and theirs in turn, is interrupted. Forks and opened chats are
//! never followed: they are the user's own conversations.
//!
//! Every interrupt goes through `DaemonApi`, so it is gated, receipted and broadcast as any other, and carries an
//! [`InterruptCause`]. An interrupt that carries a cause starts no cascade of its own: the root's walk covers the whole tree.
//!
//! A Stop sticks: before any interrupt is posted, the reply router hears every delegate link of the stopped tree
//! ([`DelegateStopListener`]) and ends what those links still wait on, so nothing starts a turn on the chat the user just
//! stopped. This runs on every stop, even with no unfinished child left to interrupt.
//!
//! Idempotent twice over: a child's command id is derived from the root command's id (the host's receipts answer a repeat), and
//! a child already interrupted for its current turn is not interrupted again while its summary trails the host.
use super::lineage::LineageSessions;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{RegistryKind, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, BackgroundLiveness, DelegateStopAction, InterruptCause, ThreadLineageRelation, ThreadSessionStatus, TurnState,
    agent_chat_command_path, agent_chat_routes, parse_interrupt_cause,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use rt::console::{Logged, Logger, inspect_fields};
use rt::{Promise, json};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

rt::string_enum! {
    /// The stop commands whose acceptance starts a cascade (the agent-chat command route's names).
    pub enum DelegateStopCommand {
        Interrupt = "interrupt",
        SessionStop = "session/stop",
    }
}

/// One delegate link of a stopped tree (TS's inline `{parentId, childId}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DelegateStopLink {
    pub parent_id: String,
    pub child_id: String,
}

/// Hears a stop before its interrupts go out (the reply router, `replies.rs`). The methods TS declares optional do nothing by
/// default.
#[async_trait(?Send)]
pub trait DelegateStopListener {
    /// The delegate links of the stopped tree. A failure is logged and never keeps the children running.
    async fn delegates_stopped(&self, links: &[DelegateStopLink]) -> rt::Result<()>;
    /// A stop of `session_id` is on its way to the host: hold replies to it until [`Self::stop_resolved`].
    fn stop_requested(&self, _session_id: &str) {}
    /// The host answered the stop [`Self::stop_requested`] announced.
    fn stop_resolved(&self, _session_id: &str) {}
}

/// The constructor argument of [`DelegateStopCascade`].
#[derive(Clone)]
pub struct DelegateStopCascadeOptions {
    pub sessions: Rc<dyn LineageSessions>,
    /// Silent when `None`; `info` and `warn` are used.
    pub logger: Option<Rc<dyn Logger>>,
    /// Epoch ms; `Date.now` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}
impl DelegateStopCascadeOptions {
    /// `{sessions}`: every optional field absent.
    pub fn new(sessions: Rc<dyn LineageSessions>) -> Self {
        Self { sessions, logger: None, now: None }
    }
}

/// A chat that has not finished its work: a turn running or starting, a request open, a goal the provider keeps going, or live
/// background agents. A chat whose thread the host has not created yet (`chat_pending`) has nothing to interrupt.
fn delegate_unfinished(session: &SessionSummary) -> bool {
    if session.chat_pending == Some(true) {
        return false;
    }
    if session.has_pending_approvals == Some(true) || session.has_pending_user_input == Some(true) {
        return true;
    }
    if matches!(session.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting)) {
        return true;
    }
    if session.latest_turn.iter().flatten().any(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending)) {
        return true;
    }
    session.goal.iter().flatten().any(|goal| goal.continuing) || session.background_liveness == Some(Some(BackgroundLiveness::Working))
}

/// A delegated chat and the chat that delegated it.
struct Descendant<'a> {
    parent_id: &'a str,
    session: &'a SessionSummary,
}

/// Every chat `root_id` delegated a task to, and theirs, breadth first: delegate links only, each chat once (a lineage cycle, which
/// no build writes, cannot loop).
fn delegate_descendants<'a>(sessions: &'a [SessionSummary], root_id: &'a str) -> Vec<Descendant<'a>> {
    let mut by_parent: IndexMap<&str, Vec<Descendant<'a>>> = IndexMap::new();
    for session in sessions {
        let delegated = session.lineage.as_ref().filter(|lineage| lineage.relation == ThreadLineageRelation::Delegate);
        let Some(lineage) = delegated.filter(|_| session.kind == RegistryKind::AgentChat) else { continue };
        by_parent.entry(&lineage.parent_thread_id).or_default().push(Descendant { parent_id: &lineage.parent_thread_id, session });
    }
    let mut seen = HashSet::from([root_id]);
    let mut out = Vec::new();
    let mut queue = VecDeque::from([root_id]);
    while let Some(parent_id) = queue.pop_front() {
        for child in by_parent.swap_remove(parent_id).unwrap_or_default() {
            if seen.insert(&child.session.id) {
                queue.push_back(&child.session.id);
                out.push(child);
            }
        }
    }
    out
}

/// The interrupt command id a cascade posts to `child_id` for the stop `root_key`: stable, within the id cap.
fn cascade_command_id(root_key: &str, child_id: &str) -> String {
    let digest = rt::crypto::sha256_hex(format!("{root_key}\0{child_id}"));
    format!("delegate-stop-{}", &digest[..40])
}

/// The cascade's own interrupt (it carries a cause), or a housekeeping one.
fn starts_no_cascade(command: DelegateStopCommand, body: &Value) -> bool {
    command == DelegateStopCommand::Interrupt
        && (json::get(body, &["cause"]).and_then(parse_interrupt_cause).is_some() || json::get_bool(body, &["cascade"]) == Some(false))
}

/// Children remembered as interrupted for a turn: enough for any tree the caps allow, bounded.
const INTERRUPTED_MEMORY: usize = 512;

/// How long a child interrupted for a turn is not interrupted again for the same turn: the window in which its summary may still
/// read "running" (the summary poll trails the host). A later stop of a turn that kept running is a new attempt.
pub const REPEAT_INTERRUPT_WINDOW_MS: i64 = 10_000;

/// The turn (or "" for none) a cascade interrupted lately, and when.
struct InterruptedMark {
    mark: String,
    at: i64,
}

/// Interrupts a stopped chat's delegated chats.
pub struct DelegateStopCascade {
    opts: DelegateStopCascadeOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    listener: RefCell<Option<Rc<dyn DelegateStopListener>>>,
    stopped: Cell<bool>,
    /// The cascades still posting, by a running number.
    in_flight: RefCell<IndexMap<u64, Promise<()>>>,
    next_in_flight: Cell<u64>,
    /// Per child, oldest first.
    interrupted: RefCell<IndexMap<String, InterruptedMark>>,
}

impl DelegateStopCascade {
    /// Nothing cascades until [`Self::attach_api`].
    pub fn new(opts: DelegateStopCascadeOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            listener: RefCell::default(),
            stopped: Cell::new(false),
            in_flight: RefCell::default(),
            next_in_flight: Cell::new(0),
            interrupted: RefCell::default(),
        })
    }

    /// Bind the daemon's own API; until then nothing cascades (the daemon is still starting).
    pub fn attach_api(&self, api: Rc<dyn DaemonApi>) {
        self.api.replace(Some(api));
    }

    /// Bind the reply router: it hears each stop's delegate links before the interrupts go out.
    pub fn set_listener(&self, listener: Rc<dyn DelegateStopListener>) {
        self.listener.replace(Some(listener));
    }

    /// No cascade starts from now on.
    pub fn stop(&self) {
        self.stopped.set(true);
    }

    /// The command route accepted `command` for `session_id` (any transport, any caller); `body` is the raw request body. An
    /// interrupt carrying a cause is the cascade's own, and one marked `cascade: false` is housekeeping (usage-limit recovery
    /// clearing a parked turn): neither starts anything. The cascade runs in the background ([`Self::when_idle`]).
    pub fn command_accepted(self: &Rc<Self>, session_id: &str, command: DelegateStopCommand, body: &Value) {
        if starts_no_cascade(command, body) {
            return;
        }
        let command_id = json::non_empty(json::get_str(body, &["commandId"])).map_or_else(rt::crypto::random_uuid, str::to_owned);
        let action = match command {
            DelegateStopCommand::Interrupt => DelegateStopAction::Interrupted,
            DelegateStopCommand::SessionStop => DelegateStopAction::Stopped,
        };
        self.start(session_id, action, format!("{session_id}\0{command}\0{command_id}"));
    }

    /// The command route is about to forward `command` for `session_id`: the router holds replies to it until the returned
    /// callback (run once the host answered and [`Self::command_accepted`] ran; later calls do nothing), so the turn the stop
    /// settles is not woken before the stop's own marks land. The cascade's own interrupts and housekeeping ones (`cascade:
    /// false`) hold nothing.
    #[must_use = "replies to the chat stay held until the callback runs"]
    pub fn command_requested(&self, session_id: &str, command: DelegateStopCommand, body: &Value) -> Rc<dyn Fn()> {
        let listener = self.listener.borrow().clone();
        let Some(listener) = listener.filter(|_| !self.stopped.get() && !starts_no_cascade(command, body)) else {
            return Rc::new(|| {});
        };
        listener.stop_requested(session_id);
        let (done, session_id) = (Cell::new(false), session_id.to_owned());
        Rc::new(move || {
            if !done.replace(true) {
                listener.stop_resolved(&session_id);
            }
        })
    }

    /// `session_id`'s tab is closing: called while its record is still readable.
    pub fn closing(self: &Rc<Self>, session_id: &str) {
        self.start(session_id, DelegateStopAction::Closed, format!("{session_id}\0close"));
    }

    /// Resolves once every cascade started so far has posted (tests wait on it).
    pub async fn when_idle(&self) {
        loop {
            let running: Vec<Promise<()>> = self.in_flight.borrow().values().cloned().collect();
            if running.is_empty() {
                return;
            }
            for step in running {
                step.await;
            }
            // A settled cascade takes itself off the list a step later.
            rt::promise::after_microtasks(1).await;
        }
    }

    fn start(self: &Rc<Self>, root_id: &str, action: DelegateStopAction, root_key: String) {
        let api = self.api.borrow().clone();
        let Some(api) = api.filter(|_| !self.stopped.get()) else { return };
        // Read now, synchronously: a closing root's record and its title are gone once it closes.
        let sessions = self.opts.sessions.list(None);
        let descendants = delegate_descendants(&sessions, root_id);
        if descendants.is_empty() {
            return;
        }
        let links: Vec<DelegateStopLink> = descendants
            .iter()
            .map(|child| DelegateStopLink { parent_id: child.parent_id.to_owned(), child_id: child.session.id.clone() })
            .collect();
        let targets: Vec<String> =
            descendants.iter().filter(|child| delegate_unfinished(child.session)).map(|child| child.session.id.clone()).collect();
        let root = self.opts.sessions.get(root_id).or_else(|| sessions.iter().find(|session| session.id == root_id).cloned());
        let cause = InterruptCause { parent_session_id: root_id.to_owned(), parent_title: root.map(|root| root.title).unwrap_or_default(), action };
        let this = self.clone();
        let step = rt::spawn(async move {
            // The router first, so nothing the interrupts settle is delivered; a failure there never keeps the children running.
            let listener = this.listener.borrow().clone();
            if let Some(listener) = listener
                && let Err(error) = listener.delegates_stopped(&links).await
            {
                this.warn(&format!("[delegates] the reply router could not record the stop {error:?}"));
            }
            // Never on the stack of whoever stopped the root.
            rt::promise::after_microtasks(1).await;
            if !targets.is_empty() {
                this.cascade(api, targets, cause, &root_key).await;
            }
        });
        let id = self.next_in_flight.replace(self.next_in_flight.get() + 1);
        self.in_flight.borrow_mut().insert(id, step.clone());
        let this = self.clone();
        rt::spawn(async move {
            step.await;
            this.in_flight.borrow_mut().shift_remove(&id);
        })
        .detach();
    }

    async fn cascade(self: &Rc<Self>, api: Rc<dyn DaemonApi>, targets: Vec<String>, cause: InterruptCause, root_key: &str) {
        let interrupts = targets.into_iter().map(|child_id| {
            let (this, api, cause) = (self.clone(), api.clone(), cause.clone());
            let command_id = cascade_command_id(root_key, &child_id);
            async move { this.interrupt(&*api, &child_id, &cause, command_id).await }
        });
        let count = rt::promise::all_settled(interrupts).await.into_iter().filter(|taken| *taken).count();
        if count > 0
            && let Some(logger) = &self.opts.logger
        {
            let doing = match cause.action {
                DelegateStopAction::Closed => "closing",
                DelegateStopAction::Stopped => "stopping",
                DelegateStopAction::Interrupted => "interrupting",
            };
            logger.info(&format!(
                "[delegates] {doing} {} interrupted {count} delegated chat{}",
                cause.parent_session_id,
                if count == 1 { "" } else { "s" }
            ));
        }
    }

    /// Interrupt one child's running turn; true when the host took it.
    async fn interrupt(&self, api: &dyn DaemonApi, child_id: &str, cause: &InterruptCause, command_id: String) -> bool {
        // Still open and still unfinished when its turn comes (a sibling's interrupt took a moment).
        let Some(current) = self.opts.sessions.get(child_id).filter(delegate_unfinished) else { return false };
        // Name the turn only while the session runs one, read from the same head as the turn id. Unreadable head: interrupt without a
        // turn id (the host then stops what is live).
        let turn_id = match api.request(DaemonMethod::Get, &agent_chat_routes::thread_head(child_id), DaemonRequestOptions::default()).await {
            Ok(res) if res.status < 400 && json::get_str(&res.body, &["head", "session", "status"]) == Some("running") => {
                json::get_str(&res.body, &["head", "session", "activeTurnId"]).map(str::to_owned)
            }
            _ => None,
        };
        let latest_turn_id = || current.latest_turn.iter().flatten().find_map(|turn| turn.turn_id.clone());
        let mark = turn_id.clone().or_else(latest_turn_id).unwrap_or_default();
        let now = self.opts.now.as_ref().map_or_else(rt::time::now_ms, |now| now());
        let lately = |last: &InterruptedMark| last.mark == mark && now - last.at < REPEAT_INTERRUPT_WINDOW_MS;
        if self.interrupted.borrow().get(child_id).is_some_and(lately) {
            return false;
        }
        let mut body = Map::new();
        body.insert("commandId".into(), command_id.into());
        if let Some(turn_id) = turn_id.filter(|id| !id.is_empty()) {
            body.insert("turnId".into(), turn_id.into());
        }
        body.insert("cause".into(), json::to_value(cause));
        let opts = DaemonRequestOptions { body: Some(body.into()), ..Default::default() };
        match api.request(DaemonMethod::Post, &agent_chat_command_path(child_id, AgentChatCommandName::Interrupt), opts).await {
            Ok(res) if res.status >= 400 => {
                self.warn(&format!(
                    "[delegates] a delegated chat refused the cascaded interrupt {}",
                    inspect_fields(&[
                        ("sessionId", child_id.into()),
                        ("status", res.status.into()),
                        ("code", Logged::or_undefined(json::get(&res.body, &["error", "code"]).cloned())),
                    ])
                ));
                return false;
            }
            Err(error) => {
                self.warn(&format!(
                    "[delegates] a delegated chat could not be interrupted {}",
                    inspect_fields(&[("sessionId", child_id.into()), ("error", Logged::Error(&error))])
                ));
                return false;
            }
            Ok(_) => {}
        }
        let mut interrupted = self.interrupted.borrow_mut();
        interrupted.shift_remove(child_id);
        interrupted.insert(child_id.to_owned(), InterruptedMark { mark, at: now });
        if interrupted.len() > INTERRUPTED_MEMORY {
            interrupted.shift_remove_index(0);
        }
        true
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }
}

#[cfg(test)]
#[path = "delegates_test.rs"]
mod delegates_test;
