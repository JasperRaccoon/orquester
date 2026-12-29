//! Port of apps/daemon/src/agent-chat/delegates.test.ts
//!
//! The delegate stop cascade: a chat interrupted, stopped or closed interrupts the unfinished chats it delegated tasks to, and
//! theirs, through the daemon's own command route, marked with why; forks and opened chats are never touched; a repeat posts
//! nothing twice.
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::HtmlRenderReference;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, DaemonRefusal, DaemonResponse, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest,
    UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::events::Subscription;
use rt::stream::Readable;
use serde_json::json;

fn running() -> Value {
    json!({ "chatSessionStatus": "running", "latestTurn": { "turnId": "turn-1", "state": "running", "startedAt": "t", "completedAt": null } })
}
fn done() -> Value {
    json!({ "chatSessionStatus": "ready", "latestTurn": { "turnId": "turn-1", "state": "completed", "startedAt": "t", "completedAt": "t" } })
}
/// A chat tab: `link` is its parent and relation, `extra` merged over it.
fn tab(id: &str, link: Option<(&str, &str)>, extra: Value) -> SessionSummary {
    let mut tab = json!({
        "id": id, "kind": "agent-chat", "refId": "claude", "title": format!("Chat {id}"), "projectPath": "/w/p", "cwd": "/w/p", "cols": 0,
        "rows": 0, "status": "running", "order": 0, "createdAt": "2026-10-20T00:00:00.000Z"
    });
    if let Some((parent, relation)) = link {
        tab["lineage"] = json!({ "createdAt": "2026-10-20T00:00:00.000Z", "relation": relation, "parentThreadId": parent });
    }
    json::spread(tab.as_object_mut().unwrap(), &extra);
    json::from_value(tab).unwrap()
}

/// The daemon's own routes, faked: heads by session (running ones name their turn), interrupts recorded.
struct Daemon {
    sessions: RefCell<IndexMap<String, SessionSummary>>,
    interrupts: RefCell<Vec<(String, Value)>>,
    /// What an interrupt answers; the host takes it when `None`.
    refusal: RefCell<Option<rt::Result<DaemonResponse>>>,
}
impl LineageSessions for Daemon {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.borrow().get(id).cloned()
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.sessions.borrow().values().cloned().collect()
    }
}
#[async_trait(?Send)]
impl DaemonApi for Daemon {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> rt::Result<DaemonResponse> {
        let not_found = Ok(DaemonResponse { status: 404, body: Value::Null });
        let Some(found) = rt::re!(r"^/api/sessions/([^/]+)/(head|interrupt)$").exec(path) else { return not_found };
        let id = found.str(1);
        if method == DaemonMethod::Post {
            self.interrupts.borrow_mut().push((id.into(), opts.body.unwrap()));
            if let Some(refusal) = self.refusal.borrow().clone() {
                return refusal;
            }
            return Ok(DaemonResponse { status: 200, body: json!({ "seq": 1 }) });
        }
        let Some(summary) = self.get(id) else { return not_found };
        let running = summary.chat_session_status == Some(ThreadSessionStatus::Running);
        let session = json!({ "status": if running { "running" } else { "ready" }, "activeTurnId": running.then(|| format!("active-{id}")) });
        let body = json!({ "head": { "session": session }, "pending": { "approvals": [], "userInputs": [] }, "recentTurns": [] });
        Ok(DaemonResponse { status: 200, body })
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> rt::Result<UploadAttachmentResponse> {
        Ok(UploadAttachmentResponse { status: 503, value: Value::Null })
    }
    fn subscribe(&self, _: DaemonEventListener) -> Subscription {
        Subscription::new(|| {})
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> rt::Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "none")))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> rt::Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "none")))
    }
    fn fs_root(&self) -> String {
        "/".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

struct World {
    cascade: Rc<DelegateStopCascade>,
    daemon: Rc<Daemon>,
    now: Rc<Cell<i64>>,
    lines: Rc<Lines>,
}
/// What the cascade logged.
#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Logger for Lines {
    fn info(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}
fn world(tabs: Vec<SessionSummary>) -> World {
    let sessions = tabs.into_iter().map(|tab| (tab.id.clone(), tab)).collect();
    let daemon = Rc::new(Daemon { sessions: RefCell::new(sessions), interrupts: RefCell::default(), refusal: RefCell::default() });
    let now = Rc::new(Cell::new(1_000_000));
    let (clock, lines) = (now.clone(), Rc::new(Lines::default()));
    let cascade = DelegateStopCascade::new(DelegateStopCascadeOptions {
        now: Some(Rc::new(move || clock.get())),
        logger: Some(lines.clone()),
        ..DelegateStopCascadeOptions::new(daemon.clone())
    });
    cascade.attach_api(daemon.clone());
    World { cascade, daemon, now, lines }
}
impl World {
    /// The command route accepted `command`, and all it starts.
    async fn accepted(&self, id: &str, command: DelegateStopCommand, body: Value) {
        self.cascade.command_accepted(id, command, &body);
        self.cascade.when_idle().await;
    }
    async fn interrupt(&self, id: &str, body: Value) {
        self.accepted(id, DelegateStopCommand::Interrupt, body).await;
    }
    fn count(&self) -> usize {
        self.daemon.interrupts.borrow().len()
    }
    fn interrupted(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.daemon.interrupts.borrow().iter().map(|(id, _)| id.clone()).collect();
        rt::sort::sort(&mut ids);
        ids
    }
    fn body_of(&self, id: &str) -> Value {
        self.daemon.interrupts.borrow().iter().find(|(interrupted, _)| interrupted == id).unwrap().1.clone()
    }
    fn first_body(&self) -> Value {
        self.daemon.interrupts.borrow()[0].1.clone()
    }
}

/// ```text
/// root ─ delegate a (running) ─ delegate a1 (running)
///      │                      └ fork a2 (running)
///      ├ delegate b (done) ─ delegate b1 (running)
///      ├ fork f (running) ─ delegate f1 (running)
///      └ opened o (running)
/// ```
fn tree() -> Vec<SessionSummary> {
    vec![
        tab("root", None, running()),
        tab("a", Some(("root", "delegate")), running()),
        tab("a1", Some(("a", "delegate")), running()),
        tab("a2", Some(("a", "fork")), running()),
        tab("b", Some(("root", "delegate")), done()),
        tab("b1", Some(("b", "delegate")), json!({ "hasPendingUserInput": true })),
        tab("f", Some(("root", "fork")), running()),
        tab("f1", Some(("f", "delegate")), running()),
        tab("o", Some(("root", "opened")), running()),
    ]
}

/// Records what the reply router hears.
struct Router {
    daemon: Rc<Daemon>,
    /// `parent>child` links of each stop, sorted, and the interrupts posted before it was heard.
    heard: RefCell<Vec<(Vec<String>, usize)>>,
    log: RefCell<Vec<String>>,
    fails: bool,
}
impl Router {
    fn listen(w: &World, fails: bool) -> Rc<Self> {
        let router = Rc::new(Self { daemon: w.daemon.clone(), heard: RefCell::default(), log: RefCell::default(), fails });
        w.cascade.set_listener(router.clone());
        router
    }
}
#[async_trait(?Send)]
impl DelegateStopListener for Router {
    async fn delegates_stopped(&self, links: &[DelegateStopLink]) -> rt::Result<()> {
        let mut links = links.iter().map(|link| format!("{}>{}", link.parent_id, link.child_id)).collect();
        rt::sort::sort(&mut links);
        self.heard.borrow_mut().push((links, self.daemon.interrupts.borrow().len()));
        if self.fails { Err(rt::Error::new("disk full")) } else { Ok(()) }
    }
    fn stop_requested(&self, session_id: &str) {
        self.log.borrow_mut().push(format!("hold {session_id}"));
    }
    fn stop_resolved(&self, session_id: &str) {
        self.log.borrow_mut().push(format!("release {session_id}"));
    }
}

/// tells the reply router every delegate link of the stopped tree before any interrupt — even with nothing left to interrupt
#[rt::test]
async fn tells_the_reply_router_every_delegate_link_of_the_stopped_tree_before_any_interrupt() {
    let w = world(tree());
    let router = Router::listen(&w, false);
    w.interrupt("root", json!({ "commandId": "c1" })).await;
    let links = ["a>a1", "b>b1", "root>a", "root>b"].map(String::from).to_vec();
    assert_eq!(*router.heard.borrow(), [(links, 0)], "forks and opened chats are not followed");
    assert_eq!(w.interrupted(), ["a", "a1", "b1"]);
    // Every delegate finished: no interrupt, but the router still hears the stop (replies may be waiting).
    let idle = world(vec![tab("root", None, running()), tab("d", Some(("root", "delegate")), done())]);
    let router = Router::listen(&idle, false);
    idle.accepted("root", DelegateStopCommand::SessionStop, json!({ "commandId": "c2" })).await;
    assert_eq!(*router.heard.borrow(), [(vec!["root>d".to_owned()], 0)]);
    assert!(idle.interrupted().is_empty());
    // The cascade's own interrupts and housekeeping ones start nothing.
    idle.interrupt("root", json!({ "commandId": "c3", "cascade": false })).await;
    assert_eq!(router.heard.borrow().len(), 1);
}

/// holds replies to a chat while its stop is on the way, never for the cascade's own interrupts
#[rt::test]
async fn holds_replies_to_a_chat_while_its_stop_is_on_the_way() {
    let w = world(tree());
    let router = Router::listen(&w, false);
    let requested = |id: &str, body: Value| w.cascade.command_requested(id, DelegateStopCommand::Interrupt, &body);
    let done = requested("root", json!({ "commandId": "c1" }));
    done();
    done();
    let cause = json!({ "kind": "parent-stopped", "parentSessionId": "root", "parentTitle": "", "action": "interrupted" });
    requested("a", json!({ "commandId": "c2", "cause": cause }))();
    requested("a", json!({ "commandId": "c3", "cascade": false }))();
    assert_eq!(*router.log.borrow(), ["hold root", "release root"], "released once; cascaded and housekeeping interrupts hold nothing");
}

/// a router that fails to record the stop never keeps the children running
#[rt::test]
async fn a_router_that_fails_to_record_the_stop_never_keeps_the_children_running() {
    let w = world(tree());
    Router::listen(&w, true);
    w.interrupt("root", json!({ "commandId": "c1" })).await;
    assert_eq!(w.interrupted(), ["a", "a1", "b1"]);
}

/// interrupting a parent interrupts its unfinished delegates, recursively — never forks, opened chats or finished ones
#[rt::test]
async fn interrupting_a_parent_interrupts_its_unfinished_delegates_recursively() {
    let w = world(tree());
    w.interrupt("root", json!({ "commandId": "stop-1" })).await;
    // a (running), a1 (its delegate, running), b1 (waiting for its user under a finished delegate).
    assert_eq!(w.interrupted(), ["a", "a1", "b1"]);
    let a = w.body_of("a");
    assert_eq!(a["turnId"], "active-a", "the running turn is named, from the child's head");
    let cause = json!({ "kind": "parent-stopped", "parentSessionId": "root", "parentTitle": "Chat root", "action": "interrupted" });
    assert_eq!(a["cause"], cause);
    assert!(parse_interrupt_cause(&a["cause"]).is_some(), "the cause reads back");
    assert_eq!(w.body_of("b1").get("turnId"), None, "a chat with no running turn is interrupted without one");
}

/// is idempotent: a repeat of the same stop posts nothing twice, and the cascade's own interrupts start no cascade
#[rt::test]
async fn is_idempotent_and_the_cascades_own_interrupts_start_no_cascade() {
    let w = world(tree());
    let interrupt = DelegateStopCommand::Interrupt;
    w.interrupt("root", json!({ "commandId": "stop-1" })).await;
    let first = w.count();
    // The same command again (a retried request the host answered from its receipt).
    w.cascade.command_accepted("root", interrupt, &json!({ "commandId": "stop-1" }));
    // A second Stop while the children's summaries still read "running".
    w.cascade.command_accepted("root", interrupt, &json!({ "commandId": "stop-2" }));
    // The route reporting the cascade's own interrupt of `a` (it carries a cause).
    w.cascade.command_accepted("a", interrupt, &w.body_of("a"));
    w.cascade.when_idle().await;
    assert_eq!(w.count(), first, "nothing is posted again for the same turns");
    // Past the window, a turn that kept running is a new attempt.
    w.now.set(w.now.get() + REPEAT_INTERRUPT_WINDOW_MS + 1);
    w.interrupt("root", json!({ "commandId": "stop-3" })).await;
    assert_eq!(w.count(), first * 2);
}

/// starts nothing for a housekeeping interrupt (cascade: false — usage-limit recovery clearing a parked turn)
#[rt::test]
async fn starts_nothing_for_a_housekeeping_interrupt() {
    let w = world(tree());
    w.interrupt("root", json!({ "commandId": "limit-resume:root:3:1:interrupt", "cascade": false })).await;
    assert_eq!(w.count(), 0, "the delegates keep running");
    // A stop is still a stop, and only an explicit `false` exempts an interrupt.
    w.interrupt("root", json!({ "commandId": "stop-1", "cascade": true })).await;
    assert!(w.count() > 0);
}

/// skips delegates that already finished, and does nothing for a chat with no delegates
#[rt::test]
async fn skips_delegates_that_already_finished_and_does_nothing_without_delegates() {
    let child = |id: &str, extra: Value| vec![tab("root", None, running()), tab(id, Some(("root", "delegate")), extra)];
    let mut tabs = child("a", done());
    tabs.push(tab("solo", None, running()));
    let w = world(tabs);
    w.interrupt("root", json!({ "commandId": "s" })).await;
    w.interrupt("solo", json!({ "commandId": "s" })).await;
    assert_eq!(w.count(), 0);
    let pending = world(child("pending", json!({ "chatPending": true, "chatSessionStatus": "starting" })));
    pending.interrupt("root", json!({ "commandId": "s" })).await;
    assert!(pending.interrupted().is_empty());
    let continuing = world(child("goal", json!({ "goal": { "objective": "o", "status": "active", "continuing": true } })));
    continuing.interrupt("root", json!({ "commandId": "s" })).await;
    assert_eq!(continuing.interrupted(), ["goal"]);
}

/// stopping a child (control_session) cascades to that child's delegates only
#[rt::test]
async fn stopping_a_child_cascades_to_that_childs_delegates_only() {
    let w = world(tree());
    w.accepted("a", DelegateStopCommand::SessionStop, json!({ "commandId": "agent-stop" })).await;
    assert_eq!(w.interrupted(), ["a1"]);
    let cause = &w.first_body()["cause"];
    assert_eq!((&cause["action"], &cause["parentSessionId"]), (&json!("stopped"), &json!("a")));
}

/// closing a parent cascades with the title it had, read before its record goes
#[rt::test]
async fn closing_a_parent_cascades_with_the_title_it_had() {
    let w = world(tree());
    w.cascade.closing("root");
    w.daemon.sessions.borrow_mut().shift_remove("root");
    w.cascade.when_idle().await;
    assert_eq!(w.interrupted(), ["a", "a1", "b1"]);
    let cause = json!({ "kind": "parent-stopped", "parentSessionId": "root", "parentTitle": "Chat root", "action": "closed" });
    assert_eq!(w.first_body()["cause"], cause);
}

/// does nothing before the daemon's API is bound, or once stopped
#[rt::test]
async fn does_nothing_before_the_daemons_api_is_bound_or_once_stopped() {
    let w = world(tree());
    w.cascade.stop();
    w.interrupt("root", json!({ "commandId": "x" })).await;
    assert_eq!(w.count(), 0);
    let bound = world(tree());
    let unbound = DelegateStopCascade::new(DelegateStopCascadeOptions::new(bound.daemon.clone()));
    let router = Rc::new(Router { daemon: bound.daemon.clone(), heard: RefCell::default(), log: RefCell::default(), fails: false });
    unbound.set_listener(router.clone());
    unbound.command_accepted("root", DelegateStopCommand::Interrupt, &json!({ "commandId": "x" }));
    unbound.when_idle().await;
    assert!(router.heard.borrow().is_empty());
}

// What TS leaves uncovered: the log lines, and that a refused interrupt is tried again by the next stop.

#[rt::test]
async fn a_refused_interrupt_is_said_and_not_remembered_as_done() {
    let w = world(vec![tab("root", None, running()), tab("a", Some(("root", "delegate")), running())]);
    let refused = |status, body| Some(Ok(DaemonResponse { status, body }));
    let line = "[delegates] a delegated chat refused the cascaded interrupt";
    w.daemon.refusal.replace(refused(409, json!({ "error": { "code": "COMMAND_REJECTED" } })));
    w.interrupt("root", json!({ "commandId": "1" })).await;
    w.daemon.refusal.replace(refused(404, Value::Null));
    w.interrupt("root", json!({ "commandId": "2" })).await;
    w.daemon.refusal.replace(Some(Err(rt::Error::new("socket hang up"))));
    w.interrupt("root", json!({ "commandId": "3" })).await;
    w.daemon.refusal.take();
    w.interrupt("root", json!({ "commandId": "4" })).await;
    w.interrupt("root", json!({ "commandId": "5" })).await;
    assert_eq!(w.count(), 4, "a taken one is remembered, a refused one is not");
    let lines = w.lines.0.borrow();
    assert_eq!(lines[0], format!("{line} {{ sessionId: 'a', status: 409, code: 'COMMAND_REJECTED' }}"));
    assert_eq!(lines[1], format!("{line} {{ sessionId: 'a', status: 404, code: undefined }}"));
    assert!(lines[2].starts_with("[delegates] a delegated chat could not be interrupted {"), "{}", lines[2]);
    assert!(lines[2].contains("socket hang up"));
    assert_eq!(lines[3..], ["[delegates] interrupting root interrupted 1 delegated chat"]);
}
