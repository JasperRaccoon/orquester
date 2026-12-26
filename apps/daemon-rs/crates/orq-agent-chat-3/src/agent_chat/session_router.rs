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
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest, RegistryKind, SessionActivity, SessionStatus, SessionSummary};
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionLifecycle};
use rt::Result;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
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

/// `from.on(event, (payload) => to.emit(event, payload))`.
fn forward<E: 'static>(from: &Emitter<E>, to: &Emitter<E>) {
    let to = to.clone();
    from.on(move |payload| {
        to.emit(payload);
    });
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
        // One merged lifecycle so every existing subscriber keeps working. The PTY backend also emits "output"; forward it verbatim (the URL
        // watcher reads it): a chat tab never produces one.
        let lifecycle = SessionLifecycle::default();
        let (from, chats) = (pty.lifecycle(), &chat.lifecycle);
        forward(&from.created, &lifecycle.created);
        forward(&from.exited, &lifecycle.exited);
        forward(&from.updated, &lifecycle.updated);
        forward(&from.closed, &lifecycle.closed);
        forward(&from.activity, &lifecycle.activity);
        forward(&from.output, &lifecycle.output);
        forward(&chats.created, &lifecycle.created);
        forward(&chats.updated, &lifecycle.updated);
        forward(&chats.closed, &lifecycle.closed);
        forward(&chats.activity, &lifecycle.activity);
        Rc::new(Self { pty, chat, hooks, lifecycle, is_box_project: RefCell::new(Rc::new(|_| false)) })
    }
    /// Next free order in a project, across BOTH kinds.
    pub fn next_order(&self, project_path: &str) -> i64 {
        self.list(Some(project_path)).iter().fold(-1, |max, session| max.max(session.order)) + 1
    }
    /// Inject the box locator (`BoxRegistry.locate(path).kind === "box"`) once the plugin is up.
    pub fn set_box_project_predicate(&self, is_box_project: Rc<dyn Fn(&str) -> bool>) {
        *self.is_box_project.borrow_mut() = is_box_project;
    }
    /// The accounts a HOST-LOCAL session pins right now: the ones whose CLI on this machine refreshes them. Same rules as
    /// [`ISessionManager::live_account_ids`] (a running PTY session, any chat tab), minus the sessions in box projects.
    pub fn host_local_account_ids(&self) -> IndexSet<String> {
        let is_box_project = self.is_box_project.borrow().clone();
        let running = self.pty.list(None).into_iter().filter(|summary| summary.status == SessionStatus::Running);
        let sessions = running.chain(self.chat.list(None));
        let pinned = sessions.filter_map(|summary| summary.account_id.filter(|id| !id.is_empty() && !is_box_project(&summary.project_path)));
        pinned.collect()
    }
}
#[async_trait(?Send)]
impl ISessionManager for ChatAwareSessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        if req.kind == RegistryKind::AgentChat {
            return self.hooks.create(req).await;
        }
        self.pty.create(req).await
    }
    /// The per-project tab strip: both kinds, one `order` space, ascending.
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        let mut sessions = self.pty.list(project_path);
        sessions.extend(self.chat.list(project_path));
        sessions.sort_by_key(|session| session.order);
        sessions
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.pty.get(id).or_else(|| self.chat.get(id))
    }
    /// "" for a chat tab, which has no terminal: so is the rest of the PTY-only surface below inert.
    async fn scrollback(&self, id: &str) -> String {
        if self.chat.has(id) { String::new() } else { self.pty.scrollback(id).await }
    }
    fn buffer(&self, id: &str) -> String {
        if self.chat.has(id) { String::new() } else { self.pty.buffer(id) }
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        if self.chat.has(id) { self.chat.get(id)?.activity } else { self.pty.activity(id) }
    }
    /// A chat session is **accepted and ignored**, never 404'd (SEAMS §2, W10).
    ///
    /// The account home's user-level `settings.json` carries Orquester's managed terminal hooks, and a chat launch sets
    /// `ORQUESTER_SESSION_ID` too (spec §3.1 requires it), so those hooks fire with a chat session id. The protocol is the only activity
    /// source for a chat thread, so the event is dropped; but answering 404 would make a hook look broken to the user's agent, and the
    /// route's contract is "never break an agent".
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        self.chat.has(id) || self.pty.agent_event(id, req)
    }
    fn input(&self, id: &str, data: &str) {
        if !self.chat.has(id) {
            self.pty.input(id, data);
        }
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        if !self.chat.has(id) {
            self.pty.resize(id, cols, rows);
        }
    }
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        if !self.chat.has(id) {
            self.pty.settle_resize(id, signal).await;
        }
    }
    fn rename(&self, id: &str, title: &str, opts: RenameSessionOptions) -> Option<SessionSummary> {
        let Some(current) = self.chat.get(id) else { return self.pty.rename(id, title, RenameSessionOptions::default()) };
        let renamed = self.chat.rename(id, title, &current.ref_id);
        if let Some(renamed) = &renamed {
            self.hooks.on_rename(id, &renamed.title, opts);
        }
        renamed
    }
    /// §6.1: reorder spans both kinds: `ids` is the whole strip. Each backend is told the new index of the tabs it owns, so a chat tab
    /// dragged between two terminals lands where the user dropped it.
    fn reorder(&self, project_path: &str, ids: &[String]) {
        let mut chat_moved = false;
        for (index, id) in ids.iter().enumerate() {
            if self.chat.get(id).is_some_and(|summary| summary.project_path == project_path) && self.chat.set_order(id, index as i64) {
                chat_moved = true;
            }
        }
        // The PTY backend ignores ids it does not own, so the full list is safe to hand over and it assigns the same indices from the same array.
        self.pty.reorder(project_path, ids);
        if chat_moved {
            self.persist_index_now();
        }
    }
    fn close(&self, id: &str) -> bool {
        if self.chat.has(id) {
            // Cascade first: once the tab is forgotten the id is gone and the host thread would be orphaned with its checkpoint refs.
            self.hooks.on_close(id);
            return self.chat.close(id);
        }
        self.pty.close(id)
    }
    /// `prefix` is the project (exact) or the workspace above it (`prefix` + separator), matching `SessionManager::close_by_project_prefix`.
    fn close_by_project_prefix(&self, prefix: &str) {
        let below = format!("{prefix}{}", rt::path::SEP);
        for listed in self.chat.list(None) {
            // Read again: closing one tab may take others with it.
            let Some(summary) = self.chat.get(&listed.id) else { continue };
            if summary.project_path == prefix || summary.project_path.starts_with(&below) {
                self.close(&summary.id);
            }
        }
        self.pty.close_by_project_prefix(prefix);
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        if self.chat.has(id) {
            return Subscription::new(|| {});
        }
        self.pty.subscribe(id, on_output, on_exit)
    }
    /// Chat tabs are host-owned and survive a daemon restart exactly as the threads do; there is nothing of theirs to detach.
    fn shutdown(&self) {
        self.pty.shutdown();
    }
    fn close_all(&self) {
        for summary in self.chat.list(None) {
            self.close(&summary.id);
        }
        self.pty.close_all();
    }
    async fn reattach(&self) -> Result<()> {
        self.pty.reattach().await
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        let mut ids = self.pty.live_account_ids();
        ids.extend(self.chat.live_account_ids());
        ids
    }
    fn persist_index_now(&self) {
        self.pty.persist_index_now();
    }
}
