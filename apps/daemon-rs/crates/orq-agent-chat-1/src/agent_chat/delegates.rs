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
use orq_api_agent_chat_13::api_pkg::agent_chat::{DelegateStopAction, InterruptCause};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::Promise;
use rt::console::Logger;
use serde_json::Value;
use std::cell::{Cell, RefCell};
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
        todo!()
    }

    /// The command route is about to forward `command` for `session_id`: the router holds replies to it until the returned
    /// callback (run once the host answered and [`Self::command_accepted`] ran; later calls do nothing), so the turn the stop
    /// settles is not woken before the stop's own marks land. The cascade's own interrupts and housekeeping ones (`cascade:
    /// false`) hold nothing.
    #[must_use = "replies to the chat stay held until the callback runs"]
    pub fn command_requested(&self, session_id: &str, command: DelegateStopCommand, body: &Value) -> Rc<dyn Fn()> {
        todo!()
    }

    /// `session_id`'s tab is closing: called while its record is still readable.
    pub fn closing(self: &Rc<Self>, session_id: &str) {
        todo!()
    }

    /// Resolves once every cascade started so far has posted (tests wait on it).
    pub async fn when_idle(&self) {
        todo!()
    }
}
