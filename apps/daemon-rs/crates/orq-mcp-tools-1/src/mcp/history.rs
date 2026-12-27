//! Port of apps/daemon/src/mcp/history.ts
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    Checkpoint, HistoryCursor, StartedTurn, THREAD_HISTORY_MAX_TURNS, ThreadActivityItem, ThreadHistoryBounds, ThreadItem, ThreadSnapshotPayload, agent_chat_routes,
    decode_history_cursor, encode_history_cursor, is_compaction_activity, open_work_of, started_turns,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_3::mcp::transcript::{TranscriptRange, item_turn_id};
use rt::json::{self, Value};
use rt::str16;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

/// The most pages of older history one read_transcript call reads. A page is a block of the log of at most 400 activities (the
/// host's HISTORY_PAGE_ACTIVITIES), so one call reaches some 2 000 activities below the retained window before it says what it
/// could not read.
const HISTORY_PAGES_PER_READ: usize = 5;

rt::string_enum! {
    /// [`HistoryUnavailable::reason`].
    pub enum HistoryUnavailableReason {
        /// The host has no usable thread index, its index has not caught up with this thread yet, or a page read failed.
        Unavailable = "unavailable",
        /// [`HISTORY_PAGES_PER_READ`] ran out.
        Limit = "limit",
    }
}

/// The turns of a read's range that could not be read whole, first and last, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryUnavailable {
    pub turns: (i64, i64),
    pub reason: HistoryUnavailableReason,
}

/// [`read_older_history`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct OlderHistory<'a> {
    /// The snapshot with the pages read merged under its window; the snapshot itself (borrowed) when none was.
    pub snapshot: Cow<'a, ThreadSnapshotPayload>,
    pub unavailable: Option<HistoryUnavailable>,
}

/// [`read_older_history`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadOlderHistoryOptions<'a> {
    /// The subagent a drill-in reads.
    pub agent_id: Option<&'a str>,
}

/// The snapshot read_transcript builds the turns of `range` from: the retained window, plus the pages of older history the range
/// needs, read from the host's thread index through the daemon's own history route. It pages only when the range reaches the
/// window's oldest turn (which may be partial) and the index holds older rows. The first page ends where turn `end + 1` begins when
/// the range ends before the window's oldest turn (turn records are never evicted, so the snapshot names it), else at the window's
/// boundary; each next page ends where the one before began (its `before_cursor`), until turn `start` is whole, the thread's start
/// is reached, or [`HISTORY_PAGES_PER_READ`] pages were read.
///
/// Never fails: a page read that fails for any reason ends the walk, and the turns left unread are reported beside the rows that
/// were read. An EMPTY page with a null cursor is such a failed read (what a host answers where it could not plan a block or read
/// one back whole), except as the first page below turn `end + 1`. The host plans a block from the activities below its end, and its
/// own cursors and the window's boundary each have one below them; turn `end + 1`'s start, the one cursor minted here, may have none
/// (the replayed first turns of a resumed conversation can be pure chat), so there an empty page is the thread's start reached.
///
/// Reported the same way: the turns no index can read (a host without a usable one, or one whose index has not caught up with this
/// thread) and, in the parent view, any turn of the range still without a row once the walk is done, unless it stopped at the page
/// limit. A host that predates `history` is read as it always was: the window alone. A drill-in's (`agent_id`) rows keep windows of
/// their own, so where no index can read them it names its own span, whatever the parent's rows say; the turns a walk left unread
/// start, as that span does, at the turn it was launched in; and it has no net, because a subagent has no row in the turns it did not
/// run in, so "no row" says nothing there.
pub async fn read_older_history<'a>(
    api: &dyn DaemonApi,
    session_id: &str,
    snap: &'a ThreadSnapshotPayload,
    range: TranscriptRange,
    opts: ReadOlderHistoryOptions<'_>,
) -> OlderHistory<'a> {
    let TranscriptRange { start, end } = range;
    let whole = |unavailable| OlderHistory { snapshot: Cow::Borrowed(snap), unavailable };
    let Some(bounds) = snap.history.as_ref().filter(|_| end >= start) else { return whole(None) };
    let ordered = started_turns(&snap.turns);
    // No usable index: nothing older can be read. The parent view names the range's turns with no row left in the window; a
    // drill-in, the subagent's own span (the parent's rows say nothing of the subagent's).
    if bounds.indexed == Some(false) {
        return whole(match opts.agent_id {
            Some(agent_id) => window_span(snap, &ordered, bounds, range, Some(agent_id)),
            None => missing_turns(snap, &ordered, range),
        });
    }
    if bounds.indexed.is_none() {
        return whole(None);
    }
    if !bounds.has_older {
        return whole(behind_index(snap, &ordered, bounds, range, opts.agent_id));
    }
    let Some(oldest) = bounds.oldest_retained_ordinal.filter(|oldest| start <= *oldest) else { return whole(None) };
    // Turn end + 1, when the range ends before the window's oldest turn: the first page ends where it begins. Up to the window's
    // oldest turn itself: none of that turn is in the range, so its evicted rows are not waded through first.
    let after = if end < oldest { usize::try_from(end).ok().and_then(|end| ordered.get(end)) } else { None };
    let mut before = after.map(|after| {
        encode_history_cursor(&HistoryCursor {
            thread_id: session_id.to_owned(),
            before_anchor_at: after.requested_at.clone(),
            before_turn_id: after.turn_id.to_owned(),
            before_seq: None,
        })
    });
    // The first turn read whole, and every later one of the range with it: below turn end + 1, none of the range yet; from the
    // window, the turn after its oldest, which may be partial.
    let mut whole_from = if after.is_some() { end + 1 } else { oldest + 1 };
    // The soft cap reaches ONE turn below `start`: the host puts `beforeSeq` in every cursor it mints, so a page capped at turn
    // start's own first line names turn start with it, and the stop rule reads one more page to see it whole. Capped at turn
    // start − 1, the page's cursor names that turn instead, and a range the 400-activity block holds is read in one page. From turn 1
    // it asks for more turns than there are below: no cap, and the walk ends on a null cursor.
    let turns = (whole_from - start + 1).min(THREAD_HISTORY_MAX_TURNS).to_string();
    let mut pages: Vec<Page> = Vec::new();
    let mut failed = false;
    while whole_from > start && pages.len() < HISTORY_PAGES_PER_READ {
        let mut query = IndexMap::new();
        if let Some(before) = before.take() {
            query.insert("before".to_owned(), before);
        }
        query.insert("turns".to_owned(), turns.clone());
        let Some(page) = read_page(api, session_id, query).await else {
            failed = true;
            break;
        };
        let cursor = page.before_cursor.clone();
        if cursor.is_none() && page.items.is_empty() {
            // Nothing read, and no cursor. Below the window's boundary or a host's cursor an activity always lies, so this is the
            // host's answer where it could not plan a block or read one back whole: turn `start` is not whole yet. Below turn end + 1
            // (the first page of the cursor minted here) there may be no activity at all, and then nothing older is there to read: the
            // thread's start is reached, and the parent view's net names any turn without a row.
            if after.is_some() && pages.is_empty() {
                whole_from = 1;
            } else {
                failed = true;
            }
            break;
        }
        pages.push(page);
        let Some(cursor) = cursor else {
            // Nothing older: the pages reach the thread's first turn.
            whole_from = 1;
            break;
        };
        let Some(reached) = whole_from_cursor(&cursor, session_id, &ordered) else {
            failed = true;
            break;
        };
        whole_from = whole_from.min(reached);
        before = Some(cursor);
    }
    let merged = merge_history_pages(snap, &pages);
    let unread = (whole_from > start).then(|| HistoryUnavailable {
        turns: (start, end.min(whole_from - 1)),
        reason: if failed { HistoryUnavailableReason::Unavailable } else { HistoryUnavailableReason::Limit },
    });
    // A drill-in's turns left unread start where its span without an index does, at the subagent's launch turn: past the page limit
    // too, so the call its hint names reads no turn before that launch. And it has no net: a subagent has no row in the turns it did
    // not run in, so there "no row" says nothing.
    if let Some(agent_id) = opts.agent_id {
        let unavailable = unread.and_then(|unread| since_launch(unread, &merged, &ordered, agent_id));
        return OlderHistory { snapshot: merged, unavailable };
    }
    // Past the page limit the walk's sentence stands alone: it names the call that reads on.
    if unread.is_some_and(|unread| unread.reason == HistoryUnavailableReason::Limit) {
        return OlderHistory { snapshot: merged, unavailable: unread };
    }
    // The parent view's net, whether the walk read the range whole or failed: a turn of it still without a row was not read either,
    // and joins a failed read's span.
    let unavailable = match (unread, missing_turns(&merged, &ordered, range)) {
        (Some(unread), Some(missing)) => {
            Some(HistoryUnavailable { turns: (start, unread.turns.1.max(missing.turns.1)), reason: HistoryUnavailableReason::Unavailable })
        }
        (unread, missing) => unread.or(missing),
    };
    OlderHistory { snapshot: merged, unavailable }
}

/// The range's turns a host whose index has not caught up with this thread cannot page yet: it knows fewer turns than the thread has,
/// as every thread on the first start after an index rebuild does until its catch-up reaches it. Such an index cannot place the
/// window's rows, so its `has_older: false` means "unknown", not "nothing older", and the turns up to where the window's rows begin to
/// be whole are named ([`window_span`]). `None` when the index knows every turn: then `has_older: false` is the host's word that the
/// window holds everything.
fn behind_index(snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>], bounds: &ThreadHistoryBounds, range: TranscriptRange, agent_id: Option<&str>) -> Option<HistoryUnavailable> {
    if bounds.total_turns >= ordered.len() as i64 {
        return None;
    }
    window_span(snap, ordered, bounds, range, agent_id)
}

/// The range's turns up to where the window's rows begin to be whole, where no index can read what it dropped: the window's oldest
/// turn (`oldest_retained_ordinal`, else, from the snapshot alone, the turn of the window's oldest activity row,
/// [`window_oldest_turn`], or, for a drill-in, where the subagent's own rows begin to be whole, [`agent_window_oldest_turn`], either of
/// which may be partial) and every turn of the range before it; a drill-in's from the turn the subagent was launched in
/// ([`since_launch`]), since it has no row before it. `None` when the range lies after that turn, or nothing in the window says where
/// it begins.
fn window_span(snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>], bounds: &ThreadHistoryBounds, range: TranscriptRange, agent_id: Option<&str>) -> Option<HistoryUnavailable> {
    let TranscriptRange { start, end } = range;
    let oldest = bounds.oldest_retained_ordinal.or_else(|| match agent_id {
        Some(agent_id) => agent_window_oldest_turn(snap, ordered, agent_id),
        None => window_oldest_turn(snap, ordered),
    })?;
    if start > end.min(oldest) {
        return None;
    }
    let span = HistoryUnavailable { turns: (start, end.min(oldest)), reason: HistoryUnavailableReason::Unavailable };
    match agent_id {
        Some(agent_id) => since_launch(span, snap, ordered, agent_id),
        None => Some(span),
    }
}

/// `span` from the turn the subagent `agent_id` was launched in ([`agent_launch_turn`]): it has no rows before that turn, so those
/// turns are not partial for its drill-in, only empty. `None` when no turn of the span is left.
fn since_launch(span: HistoryUnavailable, snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>], agent_id: &str) -> Option<HistoryUnavailable> {
    let from = span.turns.0.max(agent_launch_turn(snap, ordered, agent_id).unwrap_or(1));
    (from <= span.turns.1).then_some(HistoryUnavailable { turns: (from, span.turns.1), reason: span.reason })
}

/// The rows of a snapshot some rule names, by identity (the snapshot's own `Rc`s keep the addresses alive).
type RowSet = HashSet<*const ThreadActivityItem>;

/// The snapshot's activity rows, in order.
fn activities(snap: &ThreadSnapshotPayload) -> impl Iterator<Item = &Rc<ThreadActivityItem>> {
    snap.items.iter().filter_map(ThreadItem::as_activity)
}

/// A row retention keeps whatever its age (`activities_to_drop`, the api package's fold), so it says nothing about where the window
/// begins: a subagent's own row (each agent keeps a window of its own), an agent's launch or end (`agentKind: "agent"`), a compaction
/// marker in either spelling ([`is_compaction_activity`]: a `context-compaction` row, or the legacy
/// `thread.state.changed {state: "compacted"}` an older log recorded), an async question (`responseMode: "message"`), kept while open,
/// and the opening row of work still running (`openings`, [`openings_of`]).
fn kept_whatever_its_age(activity: &Rc<ThreadActivityItem>, openings: &RowSet) -> bool {
    json::non_empty(activity.agent_id.as_deref()).is_some()
        || is_agent_anchor(activity)
        || is_compaction_activity(activity)
        || openings.contains(&Rc::as_ptr(activity))
        || (activity.activity_kind == "user-input.requested" && json::get_str(&activity.payload, &["responseMode"]) == Some("message"))
}

/// The opening rows of the work `snap` shows still running ([`open_work_of`]): each call's first `tool.started` or `tool.updated` that
/// no `tool.completed` or `tool.denied` has closed, each background task's `task.started` with no `task.completed`. The fold keeps them
/// whatever their age (the 16 most recently active of those a window's cut would drop, and under the ceiling across agents the 64 most
/// recently active of the agents' that survived their own window: `OPEN_WORK_RETENTION_LIMIT`, the api package's fold), so a long
/// command's start outlives its own output. Every one counts here, not only those the fold kept: that can only name more turns partial
/// than are, never read a partial turn as whole.
fn openings_of(snap: &ThreadSnapshotPayload) -> RowSet {
    let rows: Vec<Rc<ThreadActivityItem>> = activities(snap).cloned().collect();
    let work = open_work_of(&rows);
    work.calls.iter().map(|call| Rc::as_ptr(&call.opening)).chain(work.tasks.iter().map(|task| Rc::as_ptr(&task.start))).collect()
}

/// The turn of the window's oldest activity row: where the window begins, as far as the snapshot alone can tell. The rows retention
/// keeps whatever their age are passed over ([`kept_whatever_its_age`]): a thread's first agent launch, an early compaction marker or
/// the start of a command still running would otherwise name an early turn and hide every partial one after it. Else the oldest
/// activity row of any kind; `None` when the window holds none. A row with no turn is placed by its time ([`turn_of_row`]).
fn window_oldest_turn(snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>]) -> Option<i64> {
    let openings = openings_of(snap);
    let oldest = activities(snap).find(|a| !kept_whatever_its_age(a, &openings)).or_else(|| activities(snap).next())?;
    Some(turn_of_row(oldest, ordered))
}

/// Where a subagent's own rows begin to be whole, for a drill-in, as far as the snapshot alone can tell, by the rule the parent's view
/// uses ([`window_oldest_turn`]): its oldest row left. Retention keeps an agent's rows in windows of their own (the fold's
/// `activities_to_drop`): its last AGENT_ACTIVITY_RETENTION_LIMIT rows, then the newest AGENT_ACTIVITY_TOTAL_LIMIT across every agent by
/// `created_at`. Both drop the OLDEST rows first, so the rows an agent keeps are its newest ones, and they can begin turns after the
/// parent's window does. The rows cannot be counted to tell whether a window is full, as the host's `window_boundary` counts the
/// fold's: the snapshot the host serves has already dropped every `tool.updated` that a later `tool.completed` of the same call
/// replaces (`project_snapshot_activities`), about a third of an agent's rows, so a full window never reads as full. An anchor (the
/// agent's launch or end, `agentKind: "agent"`, which Codex and OpenCode stamp with the agent's own id) is kept whatever its age and
/// says nothing. An agent with no row left lost every row it had, and they are bounded by the oldest row any agent kept: the
/// cross-agent window dropped everything older. One end bounds them instead: Claude's, an end naming the agent in `taskId` that is not
/// stamped with the agent's own id (a nested Claude agent's end is stamped with its owner's), when it is the agent's last task row
/// ([`is_task_row_of`]): a Claude subagent that resumes launches again with a new `task.started`, so a run after that end would show as
/// a later launch. An end stamped with the agent's own id (Codex, OpenCode, Grok) bounds nothing. Codex and OpenCode now launch a child
/// again too when it is re-engaged after its end, but a log written before that holds children resumed after their end that kept
/// writing rows under their id with no new launch (OpenCode's `task` tool resumed a child session; Codex's `interacted` after
/// `completed` wrote only `task.progress`), and a snapshot cannot tell the two apart, so rows can still follow that end, and the floor
/// stays. `None` when nothing is there to go by.
fn agent_window_oldest_turn(snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>], agent_id: &str) -> Option<i64> {
    let (mut own, mut floor, mut last_task) = (None::<&ThreadActivityItem>, None::<&ThreadActivityItem>, None::<&ThreadActivityItem>);
    // The opening row of work still running is kept whatever its age too: it says nothing either.
    let openings = openings_of(snap);
    for item in activities(snap) {
        if is_task_row_of(item, agent_id) {
            last_task = Some(item);
        }
        let Some(owner) = json::non_empty(item.agent_id.as_deref()) else { continue };
        if is_agent_anchor(item) || openings.contains(&Rc::as_ptr(item)) {
            continue;
        }
        if own.is_none() && owner == agent_id {
            own = Some(item);
        }
        if floor.is_none_or(|floor| str16::compare(&item.created_at, &floor.created_at) == Ordering::Less) {
            floor = Some(item);
        }
    }
    let claude_end = last_task.filter(|task| task.activity_kind == "task.completed" && task.agent_id.as_deref() != Some(agent_id));
    own.or(claude_end).or(floor).map(|row| turn_of_row(row, ordered))
}

/// The turn a subagent or a background task was launched in: its first `task.started` row's ([`is_task_row_of`]). An agent's is an
/// anchor, which retention never drops; a background task's may have aged out, and then the span starts at the range's first turn. A
/// resumed agent launches again under the same id, so the first row is the earliest launch. `None` when the window holds none.
fn agent_launch_turn(snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>], agent_id: &str) -> Option<i64> {
    let launch = activities(snap).find(|item| item.activity_kind == "task.started" && is_task_row_of(item, agent_id))?;
    Some(turn_of_row(launch, ordered))
}

/// Whether `item` is a launch or an end (`task.started`, `task.completed`) of the subagent or background task `agent_id`. Its `taskId`
/// names the task (a parent row's, Claude, as a row stamped with the task's own id, Codex, OpenCode, Grok), while a row's stamp names
/// its OWNER: a task Claude launched inside a subagent is stamped with that subagent's id, so the stamp decides only for a row that
/// names no task.
fn is_task_row_of(item: &ThreadActivityItem, agent_id: &str) -> bool {
    if !is_task_edge(item) {
        return false;
    }
    match json::get_str(&item.payload, &["taskId"]) {
        Some(task_id) => task_id == agent_id,
        None => item.agent_id.as_deref() == Some(agent_id),
    }
}

/// A task's launch or end row.
fn is_task_edge(item: &ThreadActivityItem) -> bool {
    item.activity_kind == "task.started" || item.activity_kind == "task.completed"
}

/// An agent's launch or end row (`agentKind: "agent"`): the fold keeps it whatever its age (`is_agent_anchor_row`).
fn is_agent_anchor(activity: &ThreadActivityItem) -> bool {
    is_task_edge(activity) && json::get_str(&activity.payload, &["agentKind"]) == Some("agent")
}

/// The turn a row belongs to: its own, or, for a row with no turn, the last turn requested at or before it, as the transcript places
/// it; turn 1 when it is older than every turn.
fn turn_of_row(row: &ThreadActivityItem, ordered: &[StartedTurn<'_>]) -> i64 {
    if let Some(own) = json::non_empty(row.turn_id.as_deref()).and_then(|id| ordered.iter().position(|t| t.turn_id == id)) {
        return own as i64 + 1;
    }
    let requested = ordered.iter().take_while(|t| str16::compare(&t.requested_at, &row.created_at) != Ordering::Greater).count();
    requested.max(1) as i64
}

/// The first turn a page holds whole, read off the cursor of the page below it, which ends where this one begins: at the start of the
/// turn `k` the cursor names, so `k` is whole; or, with `before_seq`, inside it, so `k + 1` is. The walk stops once that reaches turn
/// `start`, which is the design's rule: `k <= start` without `before_seq`, `k < start` with it. `None` for a cursor that names no
/// started turn of this thread: nothing below it can be placed.
fn whole_from_cursor(cursor: &str, session_id: &str, ordered: &[StartedTurn<'_>]) -> Option<i64> {
    let decoded = decode_history_cursor(cursor, session_id)?;
    let k = ordered.iter().position(|t| t.turn_id == decoded.before_turn_id)? as i64 + 1;
    Some(if decoded.before_seq.is_none() { k } else { k + 1 })
}

/// What the walk reads of a page (`ThreadHistoryPage`).
struct Page {
    /// `page.beforeCursor`.
    before_cursor: Option<String>,
    items: Vec<ThreadItem>,
    checkpoints: Vec<Checkpoint>,
}

/// One page, or `None` when its read failed for any reason: an error status, a failed call, a body that is not a page.
async fn read_page(api: &dyn DaemonApi, session_id: &str, query: IndexMap<String, String>) -> Option<Page> {
    let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
    match api.request(DaemonMethod::Get, &agent_chat_routes::history(session_id), opts).await {
        Ok(res) => (res.status < 400).then(|| as_page(&res.body)).flatten(),
        Err(error) => {
            // A failed call's text can name a host path: it is logged here and never returned, as send_command does.
            rt::console::error(&format!("[mcp] daemon call failed {error:?}"));
            None
        }
    }
}

/// A page's row with what the merge and the transcript read of it: an id and a stamp, and a message's role and text or an activity's
/// kind and summary. The host builds a page's rows as it builds a snapshot's; one without them is dropped, never read into a failed
/// call.
fn is_row(item: &Value) -> bool {
    let has = |key: &str| json::get_str(item, &[key]).is_some();
    if !has("id") || !has("createdAt") {
        return false;
    }
    match json::get_str(item, &["kind"]) {
        Some("message") => has("role") && has("text"),
        Some("activity") => has("activityKind") && has("summary"),
        _ => false,
    }
}

/// The body as a page, or `None` when it is not one: the walk needs `page.beforeCursor`.
fn as_page(body: &Value) -> Option<Page> {
    let items = json::get_array(body, &["items"])?;
    let before_cursor = match json::record(body.get("page"))?.get("beforeCursor")? {
        Value::Null => None,
        Value::String(cursor) => Some(cursor.clone()),
        _ => return None,
    };
    let is_checkpoint = |cp: &&Value| json::get_array(cp, &["files"]).is_some() && json::get_str(cp, &["completedAt"]).is_some();
    let checkpoints = json::get_array(body, &["checkpoints"]).map(Vec::as_slice).unwrap_or_default();
    Some(Page {
        before_cursor,
        items: items.iter().filter(|item| is_row(item)).filter_map(|item| json::from_ref(item).ok()).collect(),
        checkpoints: checkpoints.iter().filter(is_checkpoint).filter_map(|cp| json::from_ref(cp).ok()).collect(),
    })
}

/// The span of the range's turns without a single row in `snap`, from the first such turn to the last (a turn between them that has
/// rows is inside the span too). The parent view's rule, which reads any row: every turn has rows of its own there, the prompt first.
/// For a host with no usable index, `snap` is the window: those turns aged out of it whole, and nothing can read them back. After a
/// walk, it is the window with the pages merged: a turn still without a row was not read, whatever the pages said.
fn missing_turns(snap: &ThreadSnapshotPayload, ordered: &[StartedTurn<'_>], range: TranscriptRange) -> Option<HistoryUnavailable> {
    let ids = started_turns(&snap.turns);
    let turn_id_of = item_turn_id(&ids);
    let present: HashSet<&str> = snap.items.iter().filter_map(|item| json::non_empty(turn_id_of(item))).collect();
    let mut span: Option<(i64, i64)> = None;
    for n in range.start..=range.end {
        if usize::try_from(n - 1).ok().and_then(|at| ordered.get(at)).is_some_and(|turn| present.contains(turn.turn_id)) {
            continue;
        }
        span = Some((span.map_or(n, |(first, _)| first), n));
    }
    span.map(|turns| HistoryUnavailable { turns, reason: HistoryUnavailableReason::Unavailable })
}

/// The snapshot with the rows of `pages` (newest block first, as they were read) merged under its window: items by id, the pages'
/// first, oldest page first so a row two pages repeat keeps the newer page's copy, and the window's copy winning, as it is the newer
/// state of the same row; then a stable sort by `created_at`, which puts the rows in log order, so the transcript folds a tool call
/// from its start. Checkpoints the same way, keyed by turn id (a page's checkpoint without one is never read, so it is not kept). Pure;
/// the snapshot itself when there are no pages.
fn merge_history_pages<'a>(snap: &'a ThreadSnapshotPayload, pages: &[Page]) -> Cow<'a, ThreadSnapshotPayload> {
    if pages.is_empty() {
        return Cow::Borrowed(snap);
    }
    let mut items: IndexMap<&str, &ThreadItem> = IndexMap::new();
    let mut checkpoints: IndexMap<&str, &Checkpoint> = IndexMap::new();
    for page in pages.iter().rev() {
        items.extend(page.items.iter().map(|item| (item.id(), item)));
        checkpoints.extend(page.checkpoints.iter().filter_map(|cp| Some((json::non_empty(cp.turn_id.as_deref())?, cp))));
    }
    items.extend(snap.items.iter().map(|item| (item.id(), item)));
    let mut turnless: Vec<&Checkpoint> = Vec::new();
    for cp in &snap.checkpoints {
        match json::non_empty(cp.turn_id.as_deref()) {
            Some(turn_id) => {
                checkpoints.insert(turn_id, cp);
            }
            None => turnless.push(cp),
        }
    }
    // Compared as the transcript compares stamps.
    let mut items: Vec<ThreadItem> = items.into_values().cloned().collect();
    items.sort_by(|x, y| str16::compare(x.created_at(), y.created_at()));
    let mut checkpoints: Vec<Checkpoint> = checkpoints.into_values().chain(turnless).cloned().collect();
    checkpoints.sort_by(|x, y| str16::compare(&x.completed_at, &y.completed_at));
    Cow::Owned(ThreadSnapshotPayload { items, checkpoints, ..snap.clone() })
}

/// The sentence read_transcript's hint opens with when turns of its range could not be read whole (`tools/messages.rs`); `end` is the
/// range's last turn. Past the page limit, the call that reads the turns left always ends before this one's end, so following the
/// hints never asks for the same range twice. When the walk never got out of turn `end`, that turn alone is more than one call reads
/// (asking for it again would read the same pages), so the hint says its latest rows are what there is, and names the call for the
/// turns before it.
pub fn unavailable_hint(unavailable: &HistoryUnavailable, end: i64) -> String {
    let HistoryUnavailable { turns: (from, to), reason } = *unavailable;
    let which = if from == to { format!("Turn {from}") } else { format!("Turns {from}–{to}") };
    if reason == HistoryUnavailableReason::Unavailable {
        return format!("{which} could not be read whole: older turns are unavailable on this host right now. Try again later.");
    }
    if to < end {
        let them = if from == to { "it" } else { "them" };
        return format!(
            "{which} could not be read whole: one call reads at most {HISTORY_PAGES_PER_READ} pages of older history. Read {them} with beforeTurn: {}, turns: {}.",
            to + 1,
            to - from + 1
        );
    }
    let large = format!("Turn {to} is larger than one call reads ({HISTORY_PAGES_PER_READ} pages of older history): its latest rows are returned.");
    if from == to {
        return large;
    }
    let before = if to - from == 1 { format!("turn {from}") } else { format!("turns {from}–{}", to - 1) };
    format!("{large} Read {before} with beforeTurn: {to}, turns: {}.", to - from)
}

#[cfg(test)]
#[path = "history_test.rs"]
mod history_test;
