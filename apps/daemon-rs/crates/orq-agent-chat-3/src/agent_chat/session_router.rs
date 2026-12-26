//! Port of apps/daemon/src/agent-chat/session-router.ts
//!
//! One `ISessionManager` over two backends: the PTY sessions (tmux or direct PTY) and the chat tabs of §5.2.
//!
//! Why a router rather than a second service the routes have to learn about: every existing surface (the tab strip, `GET /api/sessions`, the
//! Attention Center, the command palette, the push gate, the upload sweep, the delete-project cascade, the system-status kill guard) reads
//! exactly one session list. §7.1's rule is that `agent-chat` is treated as the agent kind at each of those sites, and the cheapest way to
//! make and keep that true is for there to be one list.
//!
//! The PTY half owns `sessions.json`: it is the only writer, and the chat half contributes its records through `SessionIndexContributor`. Two
//! writers on one atomic file would race each other's `rename()`.
use super::chat_sessions::ChatSessionManager;
use async_trait::async_trait;
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest, SessionActivity, SessionSummary};
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionLifecycle};
use rt::Result;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::Rc;

/// What the router needs from whoever actually creates and destroys a chat thread: the daemon route layer owns account/model validation and
/// the host call, so the router never talks to the host itself.
#[async_trait(?Send)]
pub trait ChatSessionLifecycle {
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary>;
    /// Cascade the host-side thread delete (§6.1). Best-effort: it reports nothing.
    fn on_close(&self, id: &str);
    /// Append the host's `thread.meta-updated` for a rename (§6.1).
    ///
    /// `opts.seed` says this is the client's auto-seed from the first message, not a rename the user typed: the host must leave such a title
    /// replaceable by a provider retitle (§5.1, §7.7).
    fn on_rename(&self, id: &str, title: &str, opts: RenameSessionOptions);
}

/// The daemon's session manager: both kinds of tab behind the one interface.
pub struct ChatAwareSessionManager {
    pty: Rc<dyn ISessionManager>,
    chat: Rc<ChatSessionManager>,
    hooks: Rc<dyn ChatSessionLifecycle>,
    lifecycle: SessionLifecycle,
    /// boxes: refresh scheduling (spec 2026-10-19 boxes §7). A session whose project lives in a box runs its CLI there with an access token
    /// only, so it never refreshes the account: it must not stop the daemon from refreshing. `live_account_ids()` keeps meaning "in use"
    /// (account removal, the orphan-home sweep); the refresher and the token broker read `host_local_account_ids()`.
    is_box_project: RefCell<Rc<dyn Fn(&str) -> bool>>,
}
impl ChatAwareSessionManager {
    /// Joins the two backends; their events come out of one merged lifecycle from here on.
    pub fn new(pty: Rc<dyn ISessionManager>, chat: Rc<ChatSessionManager>, hooks: Rc<dyn ChatSessionLifecycle>) -> Rc<Self> {
        todo!()
    }
    /// Next free order in a project, across BOTH kinds.
    pub fn next_order(&self, project_path: &str) -> i64 {
        todo!()
    }
    /// Inject the box locator (`BoxRegistry.locate(path).kind === "box"`) once the plugin is up.
    pub fn set_box_project_predicate(&self, is_box_project: Rc<dyn Fn(&str) -> bool>) {
        *self.is_box_project.borrow_mut() = is_box_project;
    }
    /// The accounts a HOST-LOCAL session pins right now: the ones whose CLI on this machine refreshes them. Same rules as
    /// [`ISessionManager::live_account_ids`] (a running PTY session, any chat tab), minus the sessions in box projects.
    pub fn host_local_account_ids(&self) -> IndexSet<String> {
        todo!()
    }
}
#[async_trait(?Send)]
impl ISessionManager for ChatAwareSessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        todo!()
    }
    /// The per-project tab strip: both kinds, one `order` space, ascending.
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        todo!()
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        todo!()
    }
    /// "" for a chat tab, which has no terminal: so is the rest of the PTY-only surface below inert.
    async fn scrollback(&self, id: &str) -> String {
        todo!()
    }
    fn buffer(&self, id: &str) -> String {
        todo!()
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        todo!()
    }
    /// A chat session is **accepted and ignored**, never 404'd (SEAMS §2, W10).
    ///
    /// The account home's user-level `settings.json` carries Orquester's managed terminal hooks, and a chat launch sets
    /// `ORQUESTER_SESSION_ID` too (spec §3.1 requires it), so those hooks fire with a chat session id. The protocol is the only activity
    /// source for a chat thread, so the event is dropped; but answering 404 would make a hook look broken to the user's agent, and the
    /// route's contract is "never break an agent".
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        todo!()
    }
    fn input(&self, id: &str, data: &str) {
        todo!()
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        todo!()
    }
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        todo!()
    }
    fn rename(&self, id: &str, title: &str, opts: RenameSessionOptions) -> Option<SessionSummary> {
        todo!()
    }
    /// §6.1: reorder spans both kinds: `ids` is the whole strip. Each backend is told the new index of the tabs it owns, so a chat tab
    /// dragged between two terminals lands where the user dropped it.
    fn reorder(&self, project_path: &str, ids: &[String]) {
        todo!()
    }
    fn close(&self, id: &str) -> bool {
        todo!()
    }
    /// `prefix` is the project (exact) or the workspace above it (`prefix` + separator), matching `SessionManager::close_by_project_prefix`.
    fn close_by_project_prefix(&self, prefix: &str) {
        todo!()
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        todo!()
    }
    /// Chat tabs are host-owned and survive a daemon restart exactly as the threads do; there is nothing of theirs to detach.
    fn shutdown(&self) {
        todo!()
    }
    fn close_all(&self) {
        todo!()
    }
    async fn reattach(&self) -> Result<()> {
        todo!()
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        todo!()
    }
    fn persist_index_now(&self) {
        todo!()
    }
}
