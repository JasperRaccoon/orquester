//! Port of apps/daemon/src/agent-chat/lineage.test.ts
//!
//! Thread lineage, the daemon side: the lineage read, and the merge back: sent at once to an idle parent,
//! queued (and persisted) for a busy one, delivered on the parent's next idle point, idempotent by its id, surviving a restart.
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::EventMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HtmlRenderReference, ThreadHeadQuery, ThreadLineage, ThreadLineageRelation, ThreadSnapshotPayload, thread_head_of,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, DaemonRefusal, DaemonResponse, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest,
    UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::collections::HashMap;

fn turn(turn_id: &str, state: &str) -> Value {
    json!({
        "turnId": turn_id, "state": state, "turnCount": null, "requestedAt": "t", "startedAt": "t", "completedAt": "t",
        "assistantMessageId": null
    })
}
fn read_snapshot(busy: bool, items: Value, turns: Value) -> ThreadSnapshotPayload {
    json::from_value(json!({
        "head": {
            "id": "x", "projectPath": "", "cwd": "", "title": "", "adapter": "claude", "refId": "claude", "accountId": "", "home": "account",
            "modelSelection": { "model": "" }, "runtimeMode": "auto", "createdAt": "", "updatedAt": "",
            "session": { "status": if busy { "running" } else { "ready" }, "activeTurnId": if busy { Some("t2") } else { None } }
        },
        "items": items, "turns": turns, "checkpoints": [], "pending": { "approvals": [], "userInputs": [] }, "roster": [], "seq": 1
    }))
    .unwrap()
}
fn turns_of(busy: bool) -> Vec<Value> {
    if busy { vec![turn("t1", "completed"), turn("t2", "running")] } else { vec![turn("t1", "completed")] }
}
fn snapshot(busy: bool) -> ThreadSnapshotPayload {
    read_snapshot(busy, json!([]), turns_of(busy).into())
}
fn replied(reply: &str) -> ThreadSnapshotPayload {
    let item = json!({
        "kind": "message", "id": "a1", "role": "assistant", "text": reply, "turnId": "t1", "streaming": false, "createdAt": "t", "updatedAt": "t"
    });
    read_snapshot(false, json!([item]), turns_of(false).into())
}
fn planning(busy: bool) -> ThreadSnapshotPayload {
    let turns: Vec<Value> = turns_of(busy)
        .into_iter()
        .map(|mut turn| {
            turn["interactionMode"] = "plan".into();
            turn
        })
        .collect();
    read_snapshot(busy, json!([]), turns.into())
}

/// A chat tab, with `extra` merged over it.
fn summary(id: &str, extra: Value) -> SessionSummary {
    let mut tab = json!({
        "id": id, "kind": "agent-chat", "refId": "claude", "title": id, "projectPath": "/w/p", "cwd": "/w/p", "cols": 0, "rows": 0,
        "status": "running", "order": 0, "createdAt": "2026-10-14T00:00:00.000Z"
    });
    json::spread(tab.as_object_mut().unwrap(), &extra);
    json::from_value(tab).unwrap()
}

struct Turn {
    session_id: String,
    body: Value,
}
/// How the host answers a `/turn`.
struct TurnAnswer {
    status: i64,
    error: Value,
}

/// The daemon's own routes, faked: thread reads by session, `/turn` recorded.
struct World {
    sessions: RefCell<IndexMap<String, SessionSummary>>,
    threads: RefCell<HashMap<String, ThreadSnapshotPayload>>,
    turns: RefCell<Vec<Turn>>,
    listeners: Rc<RefCell<IndexMap<usize, DaemonEventListener>>>,
    answer: RefCell<TurnAnswer>,
    /// The host's receipts: a command id it accepted or REJECTED is answered the same way again; a 503 records nothing.
    receipts: RefCell<HashMap<String, DaemonResponse>>,
    /// The parent goes busy the moment it takes a turn, as a real one does.
    busy_on_turn: Cell<bool>,
}
impl World {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            sessions: RefCell::default(),
            threads: RefCell::default(),
            turns: RefCell::default(),
            listeners: Rc::default(),
            answer: RefCell::new(TurnAnswer { status: 200, error: Value::Null }),
            receipts: RefCell::default(),
            busy_on_turn: Cell::new(false),
        })
    }
    fn set_session(&self, id: &str, extra: Value) {
        self.sessions.borrow_mut().insert(id.into(), summary(id, extra));
    }
    fn close(&self, id: &str) {
        self.sessions.borrow_mut().shift_remove(id);
    }
    fn set_thread(&self, id: &str, snap: ThreadSnapshotPayload) {
        self.threads.borrow_mut().insert(id.into(), snap);
    }
    /// The parent's turn ended.
    fn parent_idle(&self, extra: Value) {
        self.set_session("parent", extra);
        self.set_thread("parent", snapshot(false));
    }
    fn set_turn_status(&self, status: i64) {
        self.refuse(status, "HOST_UNAVAILABLE", "refused: HOST_UNAVAILABLE");
    }
    fn refuse(&self, status: i64, code: &str, message: &str) {
        self.answer.replace(TurnAnswer { status, error: json!({ "code": code, "message": message }) });
    }
    /// The host's post-gate deadline refusal of a `/turn`, as a real host words it.
    fn refuse_with_deadline(&self, marked: bool) {
        self.refuse(409, "COMMAND_REJECTED", "codex thread/start timed out after 30000ms");
        if marked {
            self.answer.borrow_mut().error["detail"] = json!({ "reason": "deadline" });
        }
    }
    /// The parent's tab changed: the bus event the summary service raises.
    fn touch(&self, id: &str) {
        let listeners: Vec<_> = self.listeners.borrow().values().cloned().collect();
        for listener in listeners {
            let event = EventMessage { channel: "sessions".into(), r#type: "updated".into(), payload: json!({ "id": id }), ..Default::default() };
            listener(&event).unwrap();
        }
    }
    fn command_ids(&self) -> Vec<String> {
        self.turns.borrow().iter().map(|turn| turn.body["commandId"].as_str().unwrap().to_owned()).collect()
    }
    fn body(&self, index: usize) -> Value {
        self.turns.borrow()[index].body.clone()
    }
    fn last_body(&self) -> Value {
        self.turns.borrow().last().unwrap().body.clone()
    }
    fn turn_count(&self) -> usize {
        self.turns.borrow().len()
    }
}
impl LineageSessions for World {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.borrow().get(id).cloned()
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.sessions.borrow().values().cloned().collect()
    }
}
#[async_trait(?Send)]
impl DaemonApi for World {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> rt::Result<DaemonResponse> {
        let found = rt::re!(r"^/api/sessions/([^/]+)/(thread|head|turn)$").exec(path);
        let Some(found) = found else { return Ok(DaemonResponse { status: 404, body: Value::Null }) };
        let session_id = found.str(1);
        if method == DaemonMethod::Get {
            let threads = self.threads.borrow();
            let Some(snap) = threads.get(session_id) else { return Ok(DaemonResponse { status: 404, body: Value::Null }) };
            let body = match found.str(2) {
                "head" => json::to_value(&thread_head_of(snap, &ThreadHeadQuery::default())),
                _ => json!({ "kind": "snapshot", "thread": json::to_value(snap) }),
            };
            return Ok(DaemonResponse { status: 200, body });
        }
        let body = opts.body.unwrap();
        let command_id = body["commandId"].as_str().unwrap().to_owned();
        if let Some(recorded) = self.receipts.borrow().get(&command_id) {
            return Ok(recorded.clone());
        }
        self.turns.borrow_mut().push(Turn { session_id: session_id.into(), body });
        let answer = {
            let answer = self.answer.borrow();
            let body = if answer.status < 400 { json!({ "seq": 9 }) } else { json!({ "error": answer.error }) };
            DaemonResponse { status: answer.status, body }
        };
        if answer.status != 503 {
            self.receipts.borrow_mut().insert(command_id, answer.clone());
        }
        if self.busy_on_turn.get() {
            self.set_thread("parent", snapshot(true));
        }
        Ok(answer)
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> rt::Result<UploadAttachmentResponse> {
        Ok(UploadAttachmentResponse { status: 503, value: Value::Null })
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        let id = self.listeners.borrow().last().map_or(0, |(id, _)| id + 1);
        self.listeners.borrow_mut().insert(id, listener);
        let listeners = self.listeners.clone();
        Subscription::new(move || {
            listeners.borrow_mut().shift_remove(&id);
        })
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> rt::Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> rt::Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    fn fs_root(&self) -> String {
        "/".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

type Published = Rc<RefCell<HashMap<String, Vec<PendingMergeBack>>>>;

struct Setup {
    world: Rc<World>,
    service: Rc<LineageService>,
    opts: LineageServiceOptions,
    outbox_file: String,
    dir: TempDir,
    published: Published,
    now_ms: Rc<Cell<i64>>,
}
#[derive(Default)]
struct SetupOptions {
    parent_busy: bool,
    outbox: Option<String>,
    outbox_is_directory: bool,
}
async fn setup(options: SetupOptions) -> Setup {
    let dir = temp_dir("orq-lineage-");
    let outbox_file = dir.join("agent-merge-outbox.json");
    if let Some(outbox) = &options.outbox {
        fs::write_file(&outbox_file, outbox).await.unwrap();
    }
    if options.outbox_is_directory {
        fs::mkdir(&outbox_file, fs::MkdirOptions::new()).await.unwrap();
    }
    let world = World::new();
    world.set_session("parent", if options.parent_busy { json!({ "title": "Parent", "chatSessionStatus": "running" }) } else { json!({ "title": "Parent" }) });
    world.set_session(
        "child",
        json!({
            "title": "Try B",
            "lineage": {
                "parentThreadId": "parent", "relation": "fork", "forkedFrom": { "messageId": "m1", "turnId": "t1" },
                "createdAt": "2026-10-14T01:00:00.000Z"
            }
        }),
    );
    world.set_thread("parent", snapshot(options.parent_busy));
    world.set_thread("child", replied("B works; A does not."));
    let published = Published::default();
    let now_ms = Rc::new(Cell::new(rt::date::parse_ms("2026-10-14T02:00:00.000Z").unwrap()));
    let (ids, clock, sink) = (Cell::new(0), now_ms.clone(), published.clone());
    let opts = LineageServiceOptions {
        recheck_ms: Some(0),
        retry_delay_ms: Some(1_000),
        set_pending_merges: Some(Rc::new(move |id, merges| {
            sink.borrow_mut().insert(id.into(), merges);
        })),
        new_id: Some(Rc::new(move || {
            ids.set(ids.get() + 1);
            format!("merge-{}", ids.get())
        })),
        now: Some(Rc::new(move || Date::from_ms(clock.get()))),
        ..LineageServiceOptions::new(world.clone(), outbox_file.clone())
    };
    let service = LineageService::new(opts.clone());
    service.load().await;
    service.attach_api(world.clone());
    Setup { world, service, opts, outbox_file, dir, published, now_ms }
}
async fn idle() -> Setup {
    setup(SetupOptions::default()).await
}
async fn busy() -> Setup {
    setup(SetupOptions { parent_busy: true, ..Default::default() }).await
}
impl Setup {
    /// Move the service's clock on: a deadline refusal's retry delay passes.
    fn advance(&self, ms: i64) {
        self.now_ms.set(self.now_ms.get() + ms);
    }
    async fn merge(&self, request: Value) -> rt::Result<MergeBackResponse> {
        self.service.merge_back("child", &request).await
    }
    /// The bus event about the parent, and everything it starts.
    async fn touched(&self) {
        self.world.touch("parent");
        self.service.when_idle().await;
    }
    async fn disk(&self) -> Value {
        json::parse(&fs::read_file_to_string(&self.outbox_file).await.unwrap()).unwrap()
    }
    fn published(&self, id: &str) -> Vec<PendingMergeBack> {
        self.published.borrow().get(id).cloned().unwrap_or_default()
    }
    fn only_pending(&self) -> PendingMergeBack {
        let mut pending = self.service.pending();
        assert_eq!(pending.len(), 1);
        pending.remove(0)
    }
    async fn cleanup(self) {
        self.service.stop().await.unwrap();
    }
}
fn state_of(merge: &PendingMergeBack) -> (&str, i64) {
    (merge.state.as_str(), merge.attempts)
}
#[track_caller]
fn refused<T: std::fmt::Debug>(result: rt::Result<T>, code: LineageErrorCode, text: &str) {
    let error = result.expect_err("a refusal");
    assert_eq!(error.downcast_ref::<LineageError>().map(|error| error.code), Some(code), "{error}");
    assert!(error.message().contains(text), "{error}");
}
fn merged_text(body: &Value) -> String {
    parse_merge_back_message(body["input"].as_str().unwrap()).unwrap().body
}

/// acceptsMessage: is false while anything runs or waits on the user
#[test]
fn accepts_message_is_false_while_anything_runs_or_waits_on_the_user() {
    let head = |busy| thread_head_of(&snapshot(busy), &ThreadHeadQuery::default());
    assert!(accepts_message(&summary("p", json!({})), &head(false), false));
    assert!(!accepts_message(&summary("p", json!({})), &head(true), false));
    assert!(!accepts_message(&summary("p", json!({ "hasPendingApprovals": true })), &head(false), false));
    assert!(!accepts_message(&summary("p", json!({ "chatSessionStatus": "starting" })), &head(false), false));
    let goal = json!({ "goal": { "objective": "x", "status": "active", "continuing": true } });
    assert!(!accepts_message(&summary("p", goal), &head(false), false));
}

// merge back

/// sends the child's final reply to an idle parent at once, marked as coming from the fork
#[rt::test]
async fn sends_the_childs_final_reply_to_an_idle_parent_at_once() {
    let s = idle().await;
    let result = s.merge(json!({})).await.unwrap();
    let expected =
        MergeBackResponse { parent_session_id: "parent".into(), delivery: MergeBackDelivery::Sent, merge_id: "merge-1".into(), seq: Some(9) };
    assert_eq!(result, expected);
    assert_eq!(s.world.turn_count(), 1);
    assert_eq!(s.world.turns.borrow()[0].session_id, "parent");
    let body = s.world.body(0);
    assert_eq!(body["commandId"], "merge-1", "delivered under the merge's own id");
    let parsed = parse_merge_back_message(body["input"].as_str().unwrap()).unwrap();
    assert_eq!((parsed.relation, &*parsed.child_title, &*parsed.body), (ThreadLineageRelation::Fork, "Try B", "B works; A does not."));
    s.cleanup().await;
}

/// a merge from a planning turn reaches the parent in plan mode, sent at once or queued and persisted
#[rt::test]
async fn a_merge_from_a_planning_turn_reaches_the_parent_in_plan_mode() {
    let now = idle().await;
    now.merge(json!({ "text": "Plan B.", "interactionMode": "plan" })).await.unwrap();
    assert_eq!(now.world.body(0)["interactionMode"], "plan");
    refused(now.merge(json!({ "text": "x", "interactionMode": "edit" })).await, LineageErrorCode::InvalidCommand, "interactionMode");
    now.merge(json!({ "text": "Plain." })).await.unwrap();
    assert_eq!(now.world.last_body()["interactionMode"], "default");
    now.cleanup().await;

    let busy = busy().await;
    busy.merge(json!({ "text": "Plan B.", "interactionMode": "plan" })).await.unwrap();
    busy.service.when_idle().await;
    assert_eq!(busy.disk().await["entries"][0]["interactionMode"], "plan");
    busy.world.parent_idle(json!({ "title": "Parent", "chatSessionStatus": "ready" }));
    busy.touched().await;
    assert_eq!(busy.world.body(0)["interactionMode"], "plan");
    busy.cleanup().await;
}

/// a merge keeps a planning parent in plan mode — sent at once or delivered later
#[rt::test]
async fn a_merge_keeps_a_planning_parent_in_plan_mode() {
    let now = idle().await;
    now.world.set_thread("parent", planning(false));
    now.merge(json!({ "text": "Plain." })).await.unwrap();
    let body = now.world.last_body();
    assert_eq!(body["interactionMode"], "plan", "the parent's own mode, not default");
    // Marked as Orquester's merge, never a header the user typed.
    assert_eq!(body["context"], json::to_value(&[merge_back_context(body["commandId"].as_str().unwrap())]));
    now.cleanup().await;

    let later = busy().await;
    later.world.set_thread("parent", planning(true));
    later.merge(json!({ "text": "Plain." })).await.unwrap();
    later.service.when_idle().await;
    later.world.set_session("parent", json!({ "title": "Parent", "chatSessionStatus": "ready" }));
    later.world.set_thread("parent", planning(false));
    later.touched().await;
    assert_eq!(later.world.body(0)["interactionMode"], "plan");
    later.cleanup().await;
}

/// never answers queued for a merge it could not save: refused, nothing left queued
#[rt::test]
async fn never_answers_queued_for_a_merge_it_could_not_save() {
    let s = busy().await;
    // The file's place is taken: the write's rename fails.
    fs::mkdir(&s.outbox_file, fs::MkdirOptions::new()).await.unwrap();
    refused(s.merge(json!({ "commandId": "lost" })).await, LineageErrorCode::HostUnavailable, "");
    assert_eq!(s.service.view("parent").unwrap().pending_merges, []);
    assert_eq!(s.published("parent"), []);
    s.cleanup().await;
}

/// a corrupt outbox, or another version, is moved aside and never overwritten
#[rt::test]
async fn a_corrupt_outbox_or_another_version_is_moved_aside_and_never_overwritten() {
    for body in ["{not json", r#"{"version":2,"entries":[{"future":true}]}"#] {
        let s = setup(SetupOptions { parent_busy: true, outbox: Some(body.into()), ..Default::default() }).await;
        let names = fs::readdir(s.dir.path()).await.unwrap();
        let aside = names.iter().find(|name| name.starts_with("agent-merge-outbox.json.corrupt-")).expect("moved aside");
        assert_eq!(fs::read_file_to_string(&s.dir.join(aside)).await.unwrap(), body);
        // It works on from an empty queue.
        assert_eq!(s.merge(json!({ "commandId": "after" })).await.unwrap().delivery, MergeBackDelivery::Queued);
        s.cleanup().await;
    }
}

/// an unreadable outbox makes merges that would queue refused for the run, the file left alone
#[rt::test]
async fn an_unreadable_outbox_makes_merges_that_would_queue_refused_for_the_run() {
    let s = setup(SetupOptions { parent_busy: true, outbox_is_directory: true, ..Default::default() }).await;
    refused(s.merge(json!({ "commandId": "x" })).await, LineageErrorCode::HostUnavailable, "");
    assert!(fs::readdir(&s.outbox_file).await.unwrap().is_empty(), "left as it was");
    s.cleanup().await;
}

/// unknown top-level keys and entries of a newer build survive a rewrite
#[rt::test]
async fn unknown_top_level_keys_and_entries_of_a_newer_build_survive_a_rewrite() {
    let outbox = json!({ "version": 1, "entries": [{ "fromTheFuture": 1 }], "newerBuild": { "keep": true } }).to_string();
    let s = setup(SetupOptions { parent_busy: true, outbox: Some(outbox), ..Default::default() }).await;
    s.merge(json!({ "commandId": "kept" })).await.unwrap();
    s.service.when_idle().await;
    let disk = s.disk().await;
    assert_eq!(disk["newerBuild"], json!({ "keep": true }));
    assert_eq!(disk["entries"].as_array().unwrap().len(), 2);
    s.cleanup().await;
}

/// drops a merge once its parent and its fork are both closed — never while either is open
#[rt::test]
async fn drops_a_merge_once_its_parent_and_its_fork_are_both_closed() {
    let s = busy().await;
    s.merge(json!({ "commandId": "orphan" })).await.unwrap();
    s.service.when_idle().await;
    // Only the parent closed: kept (failed, for the fork to see and discard).
    s.world.close("parent");
    s.service.prune_orphans().await;
    assert_eq!(s.service.pending().len(), 1);
    // Both closed: nobody can deliver or discard it any more.
    s.world.close("child");
    s.service.prune_orphans().await;
    assert_eq!(s.service.pending(), []);
    s.service.when_idle().await;
    assert_eq!(s.disk().await["entries"], json!([]));
    s.cleanup().await;
}

/// sends the user's own summary instead when given one
#[rt::test]
async fn sends_the_users_own_summary_instead_when_given_one() {
    let s = idle().await;
    s.merge(json!({ "text": "  Go with B.  " })).await.unwrap();
    assert_eq!(merged_text(&s.world.body(0)), "Go with B.");
    s.cleanup().await;
}

/// queues for a busy parent, persists it, and delivers it on the parent's next idle point
#[rt::test]
async fn queues_for_a_busy_parent_persists_it_and_delivers_it_on_its_next_idle_point() {
    let s = busy().await;
    let result = s.merge(json!({ "commandId": "fixed-id" })).await.unwrap();
    assert_eq!((result.delivery, &*result.merge_id), (MergeBackDelivery::Queued, "fixed-id"));
    s.service.when_idle().await;
    assert_eq!(s.world.turn_count(), 0, "nothing reaches a busy parent");
    let disk = s.disk().await;
    assert_eq!(disk["entries"].as_array().unwrap().len(), 1);
    assert_eq!(disk["entries"][0]["mergeId"], "fixed-id");
    let waiting = s.service.view("parent").unwrap().pending_merges;
    assert_eq!(waiting.iter().map(|merge| &*merge.child_session_id).collect::<Vec<_>>(), ["child"]);
    // Both tabs show it, with what it says.
    assert_eq!(s.published("parent")[0].preview, "B works; A does not.");
    assert_eq!(s.published("child")[0].state, PendingMergeBackState::Queued);

    // The same merge again is the same merge.
    assert_eq!(s.merge(json!({ "commandId": "fixed-id" })).await.unwrap().delivery, MergeBackDelivery::Queued);
    assert_eq!(s.service.pending().len(), 1);

    // Still busy: an event changes nothing.
    s.touched().await;
    assert_eq!(s.world.turn_count(), 0);

    // The turn ends: the next event delivers it.
    s.world.parent_idle(json!({ "title": "Parent", "chatSessionStatus": "ready" }));
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["fixed-id"]);
    assert_eq!(s.service.pending().len(), 0);
    assert_eq!(s.disk().await["entries"], json!([]));
    s.cleanup().await;
}

/// previews a long result cut between characters, never inside one
#[rt::test]
async fn previews_a_long_result_cut_between_characters() {
    let s = busy().await;
    s.merge(json!({ "text": "😀".repeat(200) })).await.unwrap();
    assert_eq!(s.service.view("parent").unwrap().pending_merges[0].preview, format!("{}…", "😀".repeat(99)));
}

/// keeps a queued merge across a restart, and a host restart, until delivered
#[rt::test]
async fn keeps_a_queued_merge_across_a_restart_and_a_host_restart_until_delivered() {
    let first = busy().await;
    first.merge(json!({})).await.unwrap();
    first.service.when_idle().await;
    first.service.stop().await.unwrap();

    // A new daemon: same outbox, parent idle now, host still restarting.
    let second = LineageService::new(first.opts.clone());
    second.load().await;
    first.world.parent_idle(json!({ "title": "Parent" }));
    first.world.set_turn_status(503);
    second.attach_api(first.world.clone());
    second.when_idle().await;
    assert_eq!(second.pending().len(), 1, "a 503 keeps it queued");

    first.world.set_turn_status(200);
    first.world.touch("parent");
    second.when_idle().await;
    assert_eq!(second.pending().len(), 0);
    assert_eq!(first.world.last_body()["commandId"], "merge-1", "the id it was queued with");
    second.stop().await.unwrap();
    first.cleanup().await;
}

/// keeps a merge whose parent was closed as failed — said, never dropped — and entries it cannot read
#[rt::test]
async fn keeps_a_merge_whose_parent_was_closed_as_failed_and_entries_it_cannot_read() {
    let outbox = json!({
        "version": 1,
        "entries": [
            { "mergeId": "old", "parentSessionId": "gone", "childSessionId": "child", "input": "x", "queuedAt": "t" },
            { "from": "a newer build" }
        ]
    });
    let s = setup(SetupOptions { outbox: Some(outbox.to_string()), ..Default::default() }).await;
    s.service.when_idle().await;
    assert_eq!(s.world.turn_count(), 0);
    let merge = s.only_pending();
    assert_eq!((&*merge.merge_id, merge.state), ("old", PendingMergeBackState::Failed));
    assert!(merge.error.unwrap().contains("closed"));
    assert_eq!(s.published("child")[0].state, PendingMergeBackState::Failed, "the fork's tab shows it");
    let disk = s.disk().await;
    assert_eq!(disk["entries"][0]["state"], "failed");
    assert_eq!(disk["entries"][1], json!({ "from": "a newer build" }));
    // Discarding it is the user's call.
    let outcome = s.service.act_on_merge("child", "old", &json!({ "action": "discard" })).await.unwrap();
    assert_eq!(outcome, MergeBackActionResponse { merge_id: "old".into(), outcome: MergeBackActionOutcome::Discarded, seq: None });
    assert_eq!(s.service.pending().len(), 0);
    assert_eq!(s.published.borrow().get("child"), Some(&vec![]));
    s.cleanup().await;
}

/// the host's deadline refusal is retried under a NEW command id, once its retry delay has passed
#[rt::test]
async fn the_hosts_deadline_refusal_is_retried_under_a_new_command_id_once_its_delay_has_passed() {
    let s = busy().await;
    s.merge(json!({ "commandId": "m1" })).await.unwrap();
    s.world.parent_idle(json!({ "title": "Parent" }));
    s.world.refuse_with_deadline(true);
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["m1"]);
    assert_eq!(state_of(&s.only_pending()), ("queued", 1));

    // Its own tab update, and any event before the delay has passed: no new attempt.
    s.world.touch("parent");
    s.touched().await;
    assert_eq!(s.world.turn_count(), 1, "never back to back");

    // The delay passed: the retry is a new command (the host records no receipt for a deadline, but a retry is a new attempt all
    // the same).
    s.world.set_turn_status(200);
    s.advance(1_000);
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["m1", "m1:1"]);
    assert_eq!(s.service.pending().len(), 0, "delivered on the retry");
    s.cleanup().await;
}

/// a merge delivered on a retry is not posted again when its id is repeated after a restart
#[rt::test]
async fn a_merge_delivered_on_a_retry_is_not_posted_again_after_a_restart() {
    let first = idle().await;
    first.world.refuse_with_deadline(true);
    assert_eq!(first.merge(json!({ "commandId": "m1" })).await.unwrap().delivery, MergeBackDelivery::Queued);
    first.world.set_turn_status(200);
    first.advance(1_000);
    first.touched().await;
    assert_eq!(first.world.command_ids(), ["m1", "m1:1"]);
    first.service.stop().await.unwrap();

    let second = LineageService::new(first.opts.clone());
    second.load().await;
    second.attach_api(first.world.clone());
    let repeated = second.merge_back("child", &json!({ "commandId": "m1" })).await.unwrap();
    assert_eq!(json::to_value(&repeated), json!({ "parentSessionId": "parent", "delivery": "sent", "mergeId": "m1", "seq": 9 }));
    assert_eq!(first.world.turn_count(), 2);
    second.stop().await.unwrap();
}

/// three deadline refusals a delay apart fail it; Retry then delivers under a fresh id
#[rt::test]
async fn three_deadline_refusals_a_delay_apart_fail_it_and_retry_delivers_under_a_fresh_id() {
    let s = busy().await;
    s.merge(json!({ "commandId": "m1" })).await.unwrap();
    s.world.parent_idle(json!({ "title": "Parent" }));
    s.world.refuse_with_deadline(true);
    for attempt in 1..=3 {
        s.touched().await;
        assert_eq!(s.only_pending().attempts, attempt);
        s.advance(1_000);
    }
    assert_eq!(state_of(&s.only_pending()), ("failed", 3), "failed after the third refusal of the moment");
    assert_eq!(s.published("parent")[0].state, PendingMergeBackState::Failed, "the parent's tab shows it too");
    s.touched().await;
    assert_eq!(s.only_pending().attempts, 3, "a failed merge waits for the user");

    s.world.set_turn_status(200);
    let sent = s.service.act_on_merge("parent", "m1", &json!({ "action": "deliver" })).await.unwrap();
    assert_eq!(sent.outcome, MergeBackActionOutcome::Sent);
    assert_eq!(s.world.command_ids(), ["m1", "m1:1", "m1:2", "m1:3"]);
    assert_eq!(s.service.pending().len(), 0);
    assert_eq!(s.published.borrow().get("child"), Some(&vec![]));
    s.cleanup().await;
}

/// a deadline refusal of a merge sent at once queues it rather than refusing the caller
#[rt::test]
async fn a_deadline_refusal_of_a_merge_sent_at_once_queues_it_rather_than_refusing_the_caller() {
    let s = idle().await;
    // A host from before the `detail` marker words it the same way: still the refusal of a moment.
    s.world.refuse_with_deadline(false);
    assert_eq!(s.merge(json!({ "commandId": "m7" })).await.unwrap().delivery, MergeBackDelivery::Queued);
    let merge = s.only_pending();
    assert_eq!(state_of(&merge), ("queued", 1));
    assert_eq!(merge.error.as_deref(), Some("codex thread/start timed out after 30000ms"));
    s.world.set_turn_status(200);
    s.advance(1_000);
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["m7", "m7:1"]);
    assert_eq!(s.service.pending().len(), 0);
    // The caller repeats its request: the merge was delivered, so it is answered and not sent again.
    let repeat = s.merge(json!({ "commandId": "m7" })).await.unwrap();
    assert_eq!((repeat.delivery, repeat.seq.is_some()), (MergeBackDelivery::Sent, true));
    assert_eq!(s.world.turn_count(), 2);
    s.cleanup().await;
}

/// only the deadline is a refusal of the moment: any other COMMAND_REJECTED, or COMPACTION_UNAVAILABLE, fails at once
#[rt::test]
async fn only_the_deadline_is_a_refusal_of_the_moment() {
    for (code, message) in [
        ("COMMAND_REJECTED", "This thread's session is in an error state. Stop the session or rewind to continue."),
        ("COMPACTION_UNAVAILABLE", "refused: COMPACTION_UNAVAILABLE"),
    ] {
        let s = busy().await;
        s.merge(json!({ "commandId": "m8" })).await.unwrap();
        s.world.parent_idle(json!({ "title": "Parent" }));
        s.world.refuse(409, code, message);
        s.touched().await;
        let merge = s.only_pending();
        assert_eq!((state_of(&merge), merge.error.as_deref()), (("failed", 1), Some(message)), "{code}");
        assert_eq!(s.published("child")[0].error.as_deref(), Some(message));
        s.cleanup().await;
    }
}

/// a caller's merge id is refused, never replaced: too long, blank, or holding the retry separator
#[rt::test]
async fn a_callers_merge_id_is_refused_never_replaced() {
    let s = idle().await;
    for command_id in [json!("x".repeat(181)), json!(" "), json!("a:1"), json!(7)] {
        refused(s.merge(json!({ "commandId": command_id })).await, LineageErrorCode::InvalidCommand, "commandId");
    }
    assert_eq!(s.world.turn_count(), 0);
    s.merge(json!({ "commandId": "x".repeat(180) })).await.unwrap();
    assert_eq!(s.world.command_ids(), ["x".repeat(180)]);
    s.cleanup().await;
}

/// a refusal that will not pass fails it at once; a 503 re-posts the SAME id
#[rt::test]
async fn a_refusal_that_will_not_pass_fails_it_at_once_and_a_503_reposts_the_same_id() {
    let s = busy().await;
    s.merge(json!({ "commandId": "m2" })).await.unwrap();
    s.world.parent_idle(json!({ "title": "Parent" }));
    s.world.set_turn_status(503);
    s.touched().await;
    s.world.refuse(400, "INVALID_COMMAND", "refused: INVALID_COMMAND");
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["m2", "m2"]);
    assert_eq!(state_of(&s.only_pending()), ("failed", 1));
    s.cleanup().await;
}

/// a discard that races a delivery answers what happened: sent
#[rt::test]
async fn a_discard_that_races_a_delivery_answers_what_happened() {
    let s = busy().await;
    s.merge(json!({ "commandId": "m3" })).await.unwrap();
    s.world.parent_idle(json!({ "title": "Parent" }));
    // The drain gets into the lane first; the discard asked in the meantime runs after it.
    s.world.touch("parent");
    let service = s.service.clone();
    let discard = rt::spawn(async move { service.act_on_merge("child", "m3", &json!({ "action": "discard" })).await });
    s.service.when_idle().await;
    let expected = MergeBackActionResponse { merge_id: "m3".into(), outcome: MergeBackActionOutcome::Sent, seq: Some(9) };
    assert_eq!(discard.await.unwrap(), expected);
    let unknown = s.service.act_on_merge("child", "nope", &json!({ "action": "discard" })).await;
    refused(unknown, LineageErrorCode::ThreadNotFound, "No pending merge");
    s.cleanup().await;
}

/// delivers now, past a parent a continuing goal keeps busy — one message, steering the turn
#[rt::test]
async fn delivers_now_past_a_parent_a_continuing_goal_keeps_busy() {
    let s = busy().await;
    s.world.set_session("parent", json!({ "title": "Parent", "goal": { "objective": "x", "status": "active", "continuing": true } }));
    s.merge(json!({ "commandId": "m1" })).await.unwrap();
    s.touched().await;
    assert_eq!(s.world.turn_count(), 0, "the goal keeps it queued");
    let deliver = json!({ "action": "deliver" });
    let result = s.service.act_on_merge("child", "m1", &deliver).await.unwrap();
    assert_eq!(result, MergeBackActionResponse { merge_id: "m1".into(), outcome: MergeBackActionOutcome::Sent, seq: Some(9) });
    assert_eq!(s.world.command_ids(), ["m1"]);
    refused(s.service.act_on_merge("child", "m1", &deliver).await, LineageErrorCode::ThreadNotFound, "No pending merge");
    refused(s.service.act_on_merge("child", "m1", &json!({ "action": "nope" })).await, LineageErrorCode::InvalidCommand, "action must be");
    s.cleanup().await;
}

/// a merge to an idle parent with an older one queued waits behind it, oldest delivered first
#[rt::test]
async fn a_merge_to_an_idle_parent_with_an_older_one_queued_waits_behind_it() {
    let s = busy().await;
    s.merge(json!({ "commandId": "older", "text": "first" })).await.unwrap();
    // The parent goes idle; the bus event that would drain has not come yet.
    s.world.parent_idle(json!({ "title": "Parent" }));
    let newer = s.merge(json!({ "commandId": "newer", "text": "second" })).await.unwrap();
    s.service.when_idle().await;
    assert_eq!(newer.delivery, MergeBackDelivery::Queued, "never overtakes the older one");
    assert_eq!(s.world.command_ids(), ["older"], "the older one went first");
    // The parent is busy with it now; at its next idle point the newer one follows.
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["older", "newer"]);
    assert_eq!(s.service.pending().len(), 0);
    s.cleanup().await;
}

/// serializes concurrent merges to one idle parent, so neither steers into the other
#[rt::test]
async fn serializes_concurrent_merges_to_one_idle_parent() {
    let s = idle().await;
    s.world.busy_on_turn.set(true);
    let merge = |id: &str, text: &str| {
        let (service, request) = (s.service.clone(), json!({ "commandId": id, "text": text }));
        async move { service.merge_back("child", &request).await }
    };
    let both = rt::promise::all([merge("a", "one"), merge("b", "two")]).await.unwrap();
    assert_eq!(both.iter().map(|merge| merge.delivery).collect::<Vec<_>>(), [MergeBackDelivery::Sent, MergeBackDelivery::Queued]);
    assert_eq!(s.world.turn_count(), 1);
    s.cleanup().await;
}

/// refuses a session with no parent, a closed parent, and a child with nothing to say
#[rt::test]
async fn refuses_a_session_with_no_parent_a_closed_parent_and_a_child_with_nothing_to_say() {
    let s = idle().await;
    refused(s.service.merge_back("parent", &json!({})).await, LineageErrorCode::CommandRejected, "");
    s.world.set_thread("child", snapshot(false));
    refused(s.merge(json!({})).await, LineageErrorCode::CommandRejected, "no reply to merge back");
    refused(s.merge(json!({ "text": 5 })).await, LineageErrorCode::InvalidCommand, "text must be a string");
    s.world.close("parent");
    refused(s.merge(json!({ "text": "x" })).await, LineageErrorCode::CommandRejected, "was closed");
    refused(s.service.merge_back("nope", &json!({})).await, LineageErrorCode::ThreadNotFound, "");
    s.cleanup().await;
}

// whenIdle

/// resolves once a queued merge's delivery lane and its outbox writes are done
#[rt::test]
async fn when_idle_resolves_once_a_queued_merges_lane_and_its_outbox_writes_are_done() {
    let s = busy().await;
    s.merge(json!({ "text": "Plan B." })).await.unwrap();
    s.world.parent_idle(json!({ "title": "Parent", "chatSessionStatus": "ready" }));
    s.world.touch("parent");
    assert!(s.service.has_work_in_flight(), "the bus event started the parent's lane");
    s.service.when_idle().await;
    assert!(!s.service.has_work_in_flight());
    assert_eq!(s.world.turn_count(), 1, "delivered");
    assert_eq!(s.disk().await["entries"], json!([]), "the outbox write after the delivery landed");
    s.cleanup().await;
}

// the lineage read

/// names the parent and lists the children oldest first, with their status
#[rt::test]
async fn names_the_parent_and_lists_the_children_oldest_first_with_their_status() {
    let s = idle().await;
    s.world.set_session(
        "delegate",
        json!({
            "title": "Task", "chatSessionStatus": "running",
            "lineage": { "parentThreadId": "parent", "relation": "delegate", "createdAt": "2026-10-14T00:30:00.000Z" }
        }),
    );
    let parent = s.service.view("parent").unwrap();
    assert_eq!(parent.lineage, None::<ThreadLineage>);
    assert_eq!(parent.parent, None);
    let children: Vec<_> = parent.children.iter().map(|child| (&*child.session.session_id, child.relation)).collect();
    assert_eq!(children, [("delegate", ThreadLineageRelation::Delegate), ("child", ThreadLineageRelation::Fork)]);
    assert_eq!(parent.children[0].chat_session_status, Some(ThreadSessionStatus::Running));
    let point = parent.children[1].forked_from.as_ref().unwrap();
    assert_eq!((&*point.message_id, &*point.turn_id), ("m1", "t1"));

    let named = |title: &str, exists| Some(LineageSessionRef { session_id: "parent".into(), title: title.into(), exists });
    assert_eq!(s.service.view("child").unwrap().parent, named("Parent", true));
    s.world.close("parent");
    assert_eq!(s.service.view("child").unwrap().parent, named("parent", false));
    s.cleanup().await;
}

// The delivery queue's own entries, which TS covers only through the reply router's tests.

fn message(id: &str) -> MergeOutboxEntry {
    MergeOutboxEntry {
        merge_id: id.into(),
        parent_session_id: "parent".into(),
        child_session_id: "child".into(),
        input: "hello".into(),
        kind: Some(MergeOutboxEntryKind::Message),
        subscription_id: Some(format!("sub-{id}")),
        ..Default::default()
    }
}

#[derive(Default)]
struct Router {
    log: RefCell<Vec<String>>,
    veto: RefCell<Option<PostVeto>>,
    /// Its own record cannot be written.
    fails: Cell<bool>,
}
impl Router {
    fn heard(&self, line: String) -> rt::Result<()> {
        self.log.borrow_mut().push(line);
        if self.fails.get() { Err(rt::Error::new("disk full")) } else { Ok(()) }
    }
}
#[async_trait(?Send)]
impl DeliveryListener for Router {
    fn attach_api(&self, _api: Rc<dyn DaemonApi>) {}
    async fn posted(&self, entry: &MergeOutboxEntry, command_id: &str, seq: i64) -> rt::Result<()> {
        self.heard(format!("posted {} {command_id} {seq}", entry.merge_id))
    }
    async fn discarded(&self, entry: &MergeOutboxEntry, by_session_id: &str) -> rt::Result<()> {
        self.heard(format!("discarded {} {by_session_id}", entry.merge_id))
    }
    async fn stop(&self) -> rt::Result<()> {
        Ok(())
    }
    fn post_veto(&self, _entry: &MergeOutboxEntry) -> Option<PostVeto> {
        self.veto.borrow().clone()
    }
}

#[rt::test]
async fn a_message_steers_a_running_turn_past_a_merge_waiting_for_idle() {
    let s = busy().await;
    let router = Rc::new(Router::default());
    s.service.set_delivery_listener(router.clone());
    s.merge(json!({ "commandId": "merge" })).await.unwrap();
    assert_eq!(s.service.enqueue(message("m1")).await.unwrap(), EnqueueOutcome::Sent { seq: 9 });
    assert_eq!(s.world.command_ids(), ["m1"]);
    assert_eq!(s.world.body(0)["ifReady"], true);
    assert_eq!(*router.log.borrow(), ["posted m1 m1 9"]);
    assert_eq!(s.only_pending().merge_id, "merge");
    // A repeat after it landed is never posted again.
    assert_eq!(s.service.enqueue(message("m1")).await.unwrap(), EnqueueOutcome::Sent { seq: 9 });
    // One that may not steer waits for idle, and can be taken back meanwhile.
    let waits = MergeOutboxEntry { steer: Some(false), ..message("m2") };
    assert_eq!(s.service.enqueue(waits).await.unwrap(), EnqueueOutcome::Queued);
    assert!(s.service.retract("m2").await);
    assert!(!s.service.has("m2"));
    // A refusal that will not pass takes a message back out.
    s.world.refuse(400, "INVALID_COMMAND", "no");
    refused(s.service.enqueue(message("m3")).await, LineageErrorCode::CommandRejected, "no");
    assert!(!s.service.has("m3"));
    assert_eq!(s.world.turn_count(), 2);
    s.cleanup().await;
}

#[rt::test]
async fn a_vetoed_entry_is_held_until_the_user_delivers_it_or_dropped() {
    let s = idle().await;
    let router = Rc::new(Router::default());
    s.service.set_delivery_listener(router.clone());
    router.veto.replace(Some(PostVeto::Hold { reason: "stopped".into() }));
    assert_eq!(s.service.enqueue(message("m1")).await.unwrap(), EnqueueOutcome::Queued);
    s.service.when_idle().await;
    let held = s.only_pending();
    assert_eq!((state_of(&held), held.held, held.error.as_deref()), (("failed", 0), true, Some("stopped")));
    let entry = &s.disk().await["entries"][0];
    let keys = entry.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
    assert_eq!(keys, "mergeId,parentSessionId,childSessionId,input,queuedAt,state,attempts,kind,subscriptionId,held,error");
    assert_eq!(s.world.turn_count(), 0);
    s.service.act_on_merge("child", "m1", &json!({ "action": "deliver" })).await.unwrap();
    assert_eq!(s.world.command_ids(), ["m1"]);
    router.veto.replace(Some(PostVeto::Drop));
    s.service.enqueue(message("m2")).await.unwrap();
    s.service.when_idle().await;
    assert_eq!(s.service.pending(), []);
    // Deferred, then the deferral ends.
    router.veto.replace(Some(PostVeto::Defer));
    s.service.enqueue(message("m3")).await.unwrap();
    s.service.when_idle().await;
    assert_eq!(state_of(&s.only_pending()), ("queued", 0));
    router.veto.take();
    s.service.kick("parent");
    s.service.when_idle().await;
    assert_eq!(s.world.command_ids(), ["m1", "m3"]);
    s.cleanup().await;
}

#[rt::test]
async fn a_router_that_fails_to_record_holds_up_neither_a_delivery_nor_a_discard() {
    let s = busy().await;
    let router = Rc::new(Router::default());
    router.fails.set(true);
    s.service.set_delivery_listener(router.clone());
    assert_eq!(s.service.enqueue(message("m1")).await.unwrap(), EnqueueOutcome::Sent { seq: 9 });
    s.merge(json!({ "commandId": "m2" })).await.unwrap();
    s.service.act_on_merge("parent", "m2", &json!({ "action": "discard" })).await.unwrap();
    assert_eq!(*router.log.borrow(), ["posted m1 m1 9", "discarded m2 parent"]);
    assert_eq!(s.service.pending(), []);
    assert_eq!(s.disk().await["entries"], json!([]));
    s.cleanup().await;
}

#[rt::test]
async fn a_refused_reply_stays_failed_and_a_held_one_waits_for_the_user() {
    let s = idle().await;
    let reply = |id: &str| MergeOutboxEntry { kind: Some(MergeOutboxEntryKind::Reply), ..message(id) };
    s.world.refuse(400, "INVALID_COMMAND", "no");
    assert_eq!(s.service.enqueue(reply("r1")).await.unwrap(), EnqueueOutcome::Queued);
    let failed = s.only_pending();
    assert_eq!((state_of(&failed), failed.error.as_deref()), (("failed", 1), Some("no")));
    assert_eq!(s.world.body(0)["ifIdle"], true, "a reply that may not steer asks for an idle chat");
    s.service.drop_entry("r1").await;
    assert_eq!(s.service.pending(), []);

    s.world.set_turn_status(200);
    s.world.set_thread("parent", snapshot(true));
    s.service.enqueue(reply("r2")).await.unwrap();
    s.service.hold("r2", &"x".repeat(2_001)).await;
    let held = s.only_pending();
    assert_eq!((state_of(&held), held.held, held.error.as_deref().map(str::len)), (("failed", 0), true, Some(2_000)));
    s.world.parent_idle(json!({ "title": "Parent" }));
    s.touched().await;
    assert_eq!(s.world.command_ids(), ["r1"], "never at the next idle point");
    // Deliver now does not get past an open question; the message stays.
    s.world.set_session("parent", json!({ "title": "Parent", "hasPendingUserInput": true }));
    let deliver = json!({ "action": "deliver" });
    refused(s.service.act_on_merge("parent", "r2", &deliver).await, LineageErrorCode::TargetBusy, "stays queued");
    s.world.parent_idle(json!({ "title": "Parent" }));
    s.service.act_on_merge("parent", "r2", &deliver).await.unwrap();
    assert_eq!(s.world.last_body()["ifReady"], true);
    assert_eq!(s.service.pending(), []);
    s.cleanup().await;
}

/// A head is read as far as the answer needs it, as TS reads it.
#[test]
fn a_head_without_its_turns_still_takes_a_steer() {
    let tab = summary("p", json!({}));
    let head = |status: &str, active: Value| {
        json!({ "head": { "session": { "status": status, "activeTurnId": active } }, "pending": { "approvals": [], "userInputs": [] } })
    };
    let steered = ReceiverGate::read(&head("running", json!("t2"))).unwrap();
    assert!(steered.accepts(&tab, true));
    assert!(!steered.accepts(&tab, false));
    assert!(ReceiverGate::read(&head("ready", Value::Null)).is_err());
    let mut idle = head("a newer status", Value::Null);
    idle["recentTurns"] = json!([{ "state": "completed" }]);
    assert!(ReceiverGate::read(&idle).unwrap().accepts(&tab, false));
    idle["pending"] = json!({ "approvals": [] });
    assert!(ReceiverGate::read(&idle).is_err(), "what the chat waits on is unknown");
}

#[rt::test(paused)]
async fn the_safety_recheck_delivers_without_an_event_and_ends_with_the_queue() {
    let s = busy().await;
    let service = LineageService::new(LineageServiceOptions { recheck_ms: Some(30_000), ..s.opts.clone() });
    service.attach_api(s.world.clone());
    service.merge_back("child", &json!({ "commandId": "m1" })).await.unwrap();
    service.when_idle().await;
    // The parent goes idle, and no event says so.
    s.world.parent_idle(json!({ "title": "Parent" }));
    rt::time::sleep(30_001).await;
    service.when_idle().await;
    assert_eq!(s.world.command_ids(), ["m1"]);
    rt::time::sleep(30_001).await;
    assert!(service.recheck.borrow().is_none(), "nothing left to look at");
    service.stop().await.unwrap();
    s.cleanup().await;
}
