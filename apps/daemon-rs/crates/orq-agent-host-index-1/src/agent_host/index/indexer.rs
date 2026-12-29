//! Port of apps/daemon/src/agent-host/index/indexer.ts
//!
//! Agent host, the thread index's writer: domain events → rows.
//!
//! Per thread it keeps a tiny TURN fold (`apply_turn_event`, the turn half of the shared fold, so turn rows and their ordinals can never
//! disagree with what the host's own fold and `/revert` count) plus the byte range each started turn owns in `events.ndjson`. Everything a
//! batch changes is written in ONE transaction together with the thread's cursor, so the rows are always exactly "the log up to
//! `threads.last_seq`".
//!
//! **Byte ranges tile the log.** A started turn owns everything from its opening prompt up to the first event of the next started turn; the
//! latest one grows with every event. Two rules make that true on real logs:
//! - a turn STARTS at the user message that opened it (`Turn::user_message_id`), which the orchestrator appends just BEFORE
//!   `thread.turn-start-requested` , and which a replayed history turn emits long before its row, since that row is only minted at the
//!   turn's end. Anchoring at the creating event instead cut every page's first prompt, and all of a replayed turn;
//! - a turn does NOT stop at its settling `thread.session-set`: the turn-end checkpoint, its capture outcome and the post-turn context
//!   reading are appended after it, and belong to it. A turn that never started (a send the provider refused) leaves its rows with the turn
//!   before it.
//!
//! So a page of consecutive turns is one contiguous read, and consecutive pages meet. One exception makes neighbours OVERLAP: an event that
//! names an earlier turn after the next one began, a slow turn-end capture, say, still extends that turn's range, so its page holds its own
//! diff card (the reader dedupes by item id). A `thread.reverted` closes every range: the surviving turns keep the bytes they had before
//! the next removed turn's first line, a range a late event stretched over the removed turns is clipped there (`clip_at_cut`), and are
//! sealed: nothing, not even a late event naming them, extends a range across a revert, because folding a slice that holds the revert
//! re-applies it against the slice's own, shorter turn list. The reverted turns' bytes and the revert itself belong to nobody, and nothing
//! grows until the next turn starts. Their rows are truncated from the first removed turn's first line on, a surviving turn's own range
//! excepted (`truncated_ranges`), but the user messages, which a revert judges by the fold's own rule instead
//! (`drop_reverted_user_messages`), so the prompt list drops what the timeline drops.
//!
//! Messages are indexed when they finish (`streaming: false`), with the fold's own text rule; activities on every write (last write wins,
//! like `read_item`), and a compaction marker of the conversation itself also leaves a `markers` row, its kind the marker's phase, by the
//! rule the UI and the MCP share (`@orquester/api` `compaction.rs`): a `context-compaction` row or the legacy `thread.state.changed {state:
//! "compacted"}`, never a subagent's own.
//!
//! **What survives losing the memory.** A thread's memory is dropped by a host restart, by a driver error (the batch rolled back; the
//! thread reloads from its rows and a catch-up re-feeds the rest from the cursor) and by the LRU (`MAX_RESIDENT_THREADS`; quiet threads
//! only, `is_quiescent`). So everything a LATER event can still need is persisted with the cursor, in the same transaction, the reload then
//! continues exactly where the rows say the log was:
//! - started turns are their `turns` rows; the open turn and the revert seal are `threads.open_turn_id` and `threads.revert_seq`;
//! - a turn requested but not started yet has no provider id, so no `turns` row can hold it (`turn_id` is NOT NULL): it rides
//!   `threads.inflight` with its position among the started turns and the range anchored at its prompt, together with every prompt no turn
//!   has claimed yet. Without them the `thread.session-set {running}` that adopts it after a loss found no pending row, the fold minted a
//!   new turn AT the adoption, no prompt, its range opening at the session-set line, and the previous turn's range swallowed the prompt. A
//!   turn that settled without ever starting is not kept: the fold never adopts it, and ordinals and ranges count started turns only, so
//!   dropping it moves neither.
//!
//! Not persisted: a message's streamed text (`streams`). Its `message_docs` row, its span, is written at its first chunk, so a message
//! streaming across a loss keeps its span; but the text accumulated before the loss is missing from its search row, a known gap of a
//! disposable cache, which a rebuild from the log repairs. The LRU never drops a thread mid-stream; only a restart or a failed write does.
//! Nor a row's `last_reference` (see there).
use super::IndexedThreadMeta;
use super::schema::IndexedMarkerKind;
use super::sqlite::SqliteDatabase;
use super::turn_reference::referenced_turn_id;
use ::sqlite::{Row, Statement, Value as SqlValue};
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::EventPosition;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, DomainEventBody, GOAL_ACTIVITY_KIND, StartedTurn, ThreadActivityItem, ThreadActivityTone, Turn, TurnState, apply_turn_event,
    compaction_marker_state, is_conversation_compaction_activity, is_hidden_goal_change, parse_goal_updated_payload, started_turns,
};
use rt::{Error, Result, intl, json, num, str16};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The longest text one FTS row indexes (UTF-16 units); a longer body is indexed by its head.
pub const MAX_INDEXED_TEXT_CHARS: usize = 131_072;
/// Prompts remembered per thread until a turn claims them (a steer never is).
const MAX_UNCLAIMED_PROMPTS: usize = 64;
/// Messages streaming at once per thread; the oldest accumulation is dropped past it.
const MAX_OPEN_STREAMS: usize = 256;
/// How far past the NEXT turn's first byte a late event naming an earlier turn may still extend it. A turn-end capture lands within
/// moments; a background task naming its launching turn for an hour must not turn that turn's page into a read of everything since.
const MAX_LATE_REFERENCE_BYTES: i64 = 2 * 1024 * 1024;
/// Threads whose turn fold stays in memory. The index grows with the log ON DISK: a quiet thread beyond this is dropped,
/// least recently used first, and reloaded from its rows on its next batch. A thread holding something not persisted (a message mid-stream,
/// the open turn's `last_reference` while the next turn is pending) is never dropped by count (`is_quiescent`).
const MAX_RESIDENT_THREADS: usize = 16;

#[derive(Clone, Copy)]
struct Position {
    seq: i64,
    byte_offset: i64,
}

/// `[first_byte, end_byte)` of `events.ndjson`, and the seqs of its first and last line.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Span {
    first_seq: i64,
    first_byte: i64,
    last_seq: i64,
    end_byte: i64,
}

/// An event that named a turn, and where its line ends.
#[derive(Clone, Copy)]
struct Reference {
    seq: i64,
    end: i64,
}

/// Aligned by index with `ThreadMemory::turns`.
struct RowState {
    span: Span,
    /// The ordinal the stored row carries; `None` while it was never written.
    stored_ordinal: Option<i64>,
    /// Something the stored row holds has moved.
    dirty: bool,
    /// The latest event that NAMED this turn (`referenced_turn_id`). When the next turn starts, the range is cut back to that turn's
    /// prompt, but never below this: a capture that landed between the next prompt and the next turn's start is still this turn's. In
    /// memory only; a restart in that window of seconds merely loses the overlap.
    last_reference: Option<Reference>,
}

struct StreamState {
    /// The message's `message_docs` rowid, its FTS row's rowid too.
    doc: i64,
    text: String,
    /// `text`'s length in UTF-16 units.
    units: usize,
    role: String,
    at: String,
}

/// The text, role and first stamp already indexed under a message's rowid.
struct IndexedText {
    text: String,
    role: String,
    at: String,
}

struct ThreadMemory {
    thread_id: String,
    /// The turn fold. Replaced only through [`Self::set_turns`].
    turns: Rc<Vec<Turn>>,
    rows: Vec<RowState>,
    /// The started turn whose range grows with every event; `None` after a revert. Set only through [`Self::set_open_turn`].
    open_turn_id: Option<String>,
    /// [`Self::open_index`]'s last answer for `turns` and `open_turn_id` as they are. Most appends keep both: do not walk every historical
    /// turn for each streamed chunk just to extend its latest row.
    open_position: Option<Option<usize>>,
    /// Seq of the latest `thread.reverted`; a range that began before it is sealed.
    revert_seq: i64,
    last_seq: i64,
    last_byte: i64,
    /// User messages not yet claimed by a turn, by message id.
    prompts: IndexMap<String, Position>,
    /// Streamed text per message id, until its `streaming: false`.
    streams: IndexMap<String, StreamState>,
    gap_logged: bool,
    /// `threads.inflight` for the pending turns and prompts above (`serialize_inflight`).
    inflight: String,
    /// A pending turn or a prompt moved since `inflight` was serialized.
    inflight_stale: bool,
}

/// A turn requested but not started (`turnId: null`, state `pending`) as `threads.inflight` keeps it (see the module header).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InflightTurn {
    /// How many started turns precede it in the turn fold, i.e. where it goes back. Usually all of them, but a resumed thread's first
    /// prompt can be requested BEFORE the provider's history is replayed, so its row precedes every replayed turn, and after the adoption
    /// the fold numbers it FIRST. Appending it after them instead would renumber every turn of the thread.
    started_before: i64,
    requested_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_message_id: Option<String>,
    /// Its row's range: from its prompt (or its own line) to its own line.
    span: Span,
}

/// A prompt no turn has claimed yet, as `threads.inflight` keeps it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InflightPrompt {
    message_id: String,
    seq: i64,
    byte_offset: i64,
}

#[derive(Default, Serialize)]
struct InflightState {
    pending: Vec<InflightTurn>,
    prompts: Vec<InflightPrompt>,
}

#[derive(Default)]
struct BatchState {
    /// The turn list changed shape or content: every started row is re-checked.
    structural: bool,
}

/// Where one thread's rows end: "the log up to `last_seq`", `last_byte` bytes of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexCursor {
    pub last_seq: i64,
    pub last_byte: i64,
}

/// What [`create_thread_indexer`] is built from.
#[derive(Clone)]
pub struct ThreadIndexerInput {
    pub db: SqliteDatabase,
    pub logger: Rc<dyn AdapterLogger>,
    pub clock: Rc<dyn Clock>,
}

struct Statements {
    select_thread: Statement,
    upsert_thread: Statement,
    select_turns: Statement,
    upsert_turn: Statement,
    delete_turn: Statement,

    select_message_doc: Statement,
    select_message_text: Statement,
    insert_message_doc: Statement,
    update_message_doc: Statement,
    delete_message_doc: Statement,
    select_user_messages: Statement,
    delete_message_fts: Statement,
    insert_message_fts: Statement,

    select_item: Statement,
    insert_item: Statement,
    update_item: Statement,
    delete_activity_fts: Statement,
    insert_activity_fts: Statement,
    insert_marker: Statement,
    delete_marker_at: Statement,

    truncate_message_fts: Statement,
    truncate_message_docs: Statement,
    truncate_activity_fts: Statement,
    truncate_items: Statement,
    truncate_markers: Statement,

    drop_message_fts: Statement,
    drop_message_docs: Statement,
    drop_activity_fts: Statement,
    drop_items: Statement,
    drop_markers: Statement,
    drop_turns: Statement,
    drop_thread: Statement,
}
impl Statements {
    fn prepare(db: &SqliteDatabase) -> Result<Self> {
        Ok(Self {
            select_thread: db.prepare(
                "SELECT last_seq, last_byte, open_turn_id, revert_seq, inflight
                 FROM threads WHERE thread_id = ?",
            )?,
            upsert_thread: db.prepare(
                "INSERT INTO threads (thread_id, project_path, title, last_seq, last_byte, updated_at,
                                      open_turn_id, revert_seq, inflight)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (thread_id) DO UPDATE SET
                   project_path = excluded.project_path,
                   title = excluded.title,
                   last_seq = excluded.last_seq,
                   last_byte = excluded.last_byte,
                   updated_at = excluded.updated_at,
                   open_turn_id = excluded.open_turn_id,
                   revert_seq = excluded.revert_seq,
                   inflight = excluded.inflight",
            )?,
            select_turns: db.prepare(
                "SELECT turn_id, ordinal, user_message_id, requested_at, started_at, completed_at,
                        first_seq, last_seq, first_byte, end_byte
                 FROM turns WHERE thread_id = ? ORDER BY ordinal",
            )?,
            upsert_turn: db.prepare(
                "INSERT INTO turns (thread_id, turn_id, ordinal, user_message_id, requested_at, started_at,
                                    completed_at, first_seq, last_seq, first_byte, end_byte)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (thread_id, turn_id) DO UPDATE SET
                   ordinal = excluded.ordinal,
                   user_message_id = excluded.user_message_id,
                   requested_at = excluded.requested_at,
                   started_at = excluded.started_at,
                   completed_at = excluded.completed_at,
                   first_seq = excluded.first_seq,
                   last_seq = excluded.last_seq,
                   first_byte = excluded.first_byte,
                   end_byte = excluded.end_byte",
            )?,
            delete_turn: db.prepare("DELETE FROM turns WHERE thread_id = ? AND turn_id = ?")?,

            select_message_doc: db.prepare("SELECT rowid AS doc FROM message_docs WHERE thread_id = ? AND message_id = ?")?,
            select_message_text: db.prepare("SELECT text, role, at FROM messages_fts WHERE rowid = ?")?,
            insert_message_doc: db.prepare(
                "INSERT INTO message_docs (thread_id, message_id, seq, first_seq, first_byte, first_length,
                                           role, agent_id, turn_id, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?,
            update_message_doc: db.prepare("UPDATE message_docs SET seq = ?, turn_id = ? WHERE rowid = ?")?,
            delete_message_doc: db.prepare("DELETE FROM message_docs WHERE rowid = ?")?,
            // Every user message of the thread, whoever owns it: a revert judges them all, as the fold's `retain_messages_after_revert`
            // does.
            select_user_messages: db.prepare(
                "SELECT rowid AS doc, message_id, turn_id, created_at FROM message_docs
                 WHERE thread_id = ? AND role = 'user'",
            )?,
            delete_message_fts: db.prepare("DELETE FROM messages_fts WHERE rowid = ?")?,
            insert_message_fts: db.prepare(
                "INSERT INTO messages_fts (rowid, text, thread_id, message_id, turn_id, role, seq, at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )?,

            select_item: db.prepare("SELECT rowid AS doc, seq FROM items WHERE thread_id = ? AND item_id = ?")?,
            insert_item: db.prepare("INSERT INTO items (thread_id, item_id, seq, byte_offset, byte_length) VALUES (?, ?, ?, ?, ?)")?,
            update_item: db.prepare("UPDATE items SET seq = ?, byte_offset = ?, byte_length = ? WHERE rowid = ?")?,
            delete_activity_fts: db.prepare("DELETE FROM activities_fts WHERE rowid = ?")?,
            insert_activity_fts: db.prepare(
                "INSERT INTO activities_fts (rowid, text, thread_id, activity_id, turn_id, kind, seq, at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )?,
            insert_marker: db.prepare("INSERT OR REPLACE INTO markers (thread_id, seq, kind) VALUES (?, ?, ?)")?,
            delete_marker_at: db.prepare("DELETE FROM markers WHERE thread_id = ? AND seq = ?")?,

            // A revert: one range of the lines it takes back (`truncated_ranges`), but a user message, which the fold's own rule decides by
            // turn and claim (`drop_reverted_user_messages`), never by position.
            truncate_message_fts: db.prepare(
                "DELETE FROM messages_fts WHERE rowid IN
                   (SELECT rowid FROM message_docs WHERE thread_id = ? AND seq >= ? AND seq < ? AND role <> 'user')",
            )?,
            truncate_message_docs: db.prepare("DELETE FROM message_docs WHERE thread_id = ? AND seq >= ? AND seq < ? AND role <> 'user'")?,
            truncate_activity_fts: db.prepare(
                "DELETE FROM activities_fts WHERE rowid IN
                   (SELECT rowid FROM items WHERE thread_id = ? AND seq >= ? AND seq < ?)",
            )?,
            truncate_items: db.prepare("DELETE FROM items WHERE thread_id = ? AND seq >= ? AND seq < ?")?,
            truncate_markers: db.prepare("DELETE FROM markers WHERE thread_id = ? AND seq >= ? AND seq < ?")?,

            // The whole thread.
            drop_message_fts: db.prepare("DELETE FROM messages_fts WHERE rowid IN (SELECT rowid FROM message_docs WHERE thread_id = ?)")?,
            drop_message_docs: db.prepare("DELETE FROM message_docs WHERE thread_id = ?")?,
            drop_activity_fts: db.prepare("DELETE FROM activities_fts WHERE rowid IN (SELECT rowid FROM items WHERE thread_id = ?)")?,
            drop_items: db.prepare("DELETE FROM items WHERE thread_id = ?")?,
            drop_markers: db.prepare("DELETE FROM markers WHERE thread_id = ?")?,
            drop_turns: db.prepare("DELETE FROM turns WHERE thread_id = ?")?,
            drop_thread: db.prepare("DELETE FROM threads WHERE thread_id = ?")?,
        })
    }
}

/// The index's writer.
pub struct ThreadIndexer {
    db: SqliteDatabase,
    logger: Rc<dyn AdapterLogger>,
    clock: Rc<dyn Clock>,
    sql: Statements,
    /// Most recently used last. A thread's memory is out of the map while a batch is applied to it.
    resident: RefCell<IndexMap<String, ThreadMemory>>,
}

/// Prepares every statement; fails when the file does not fit them.
pub fn create_thread_indexer(input: ThreadIndexerInput) -> Result<ThreadIndexer> {
    let ThreadIndexerInput { db, logger, clock } = input;
    let sql = Statements::prepare(&db)?;
    Ok(ThreadIndexer {
        db,
        logger,
        clock,
        sql,
        resident: RefCell::default(),
    })
}

impl ThreadIndexer {
    /// Apply one batch in one transaction. Fails on a driver error, after which nothing of the batch is stored and the thread is reloaded
    /// from its rows.
    pub fn apply_batch(&self, meta: &IndexedThreadMeta, events: &[Rc<DomainEvent>], positions: &[EventPosition]) -> Result<()> {
        if events.len() != positions.len() {
            return Err(Error::new(format!("thread index: {} events but {} positions", events.len(), positions.len())));
        }
        let thread_id = &meta.thread_id;
        // A failure drops the thread's memory: nothing to evict.
        let memory = self.load(thread_id)?;
        if let Some(memory) = self.apply_loaded(memory, meta, events, positions)? {
            self.resident.borrow_mut().insert(thread_id.clone(), memory);
        }
        // Even an already-indexed batch or a gap loads the thread, so enforce the memory bound after either one.
        self.evict_idle(thread_id);
        Ok(())
    }

    /// The thread's cursor, or `None` when the index holds nothing of it.
    pub fn cursor(&self, thread_id: &str) -> Result<Option<IndexCursor>> {
        if let Some(memory) = self.resident.borrow().get(thread_id) {
            return Ok((memory.last_seq > 0 || memory.last_byte > 0).then_some(IndexCursor {
                last_seq: memory.last_seq,
                last_byte: memory.last_byte,
            }));
        }
        let row = self.sql.select_thread.get(thread_id)?;
        Ok(row.map(|row| IndexCursor {
            last_seq: to_count(&row, "last_seq"),
            last_byte: to_count(&row, "last_byte"),
        }))
    }

    /// Delete every row of the thread and forget its memory.
    pub fn reset_thread(&self, thread_id: &str) -> Result<()> {
        self.resident.borrow_mut().shift_remove(thread_id);
        self.db.transaction(|| self.delete_thread_rows(thread_id))
    }

    // Memory

    /// The thread's memory, taken out of `resident`: whoever applied to it puts it back, as the most recently used.
    fn load(&self, thread_id: &str) -> Result<ThreadMemory> {
        if let Some(existing) = self.resident.borrow_mut().shift_remove(thread_id) {
            return Ok(existing);
        }
        let mut memory = ThreadMemory {
            thread_id: thread_id.to_owned(),
            turns: Rc::default(),
            rows: Vec::new(),
            open_turn_id: None,
            open_position: None,
            revert_seq: 0,
            last_seq: 0,
            last_byte: 0,
            prompts: IndexMap::new(),
            streams: IndexMap::new(),
            gap_logged: false,
            inflight: String::new(),
            inflight_stale: false,
        };
        let Some(thread) = self.sql.select_thread.get(thread_id)? else {
            return Ok(memory);
        };
        memory.last_seq = to_count(&thread, "last_seq");
        memory.last_byte = to_count(&thread, "last_byte");
        let mut open_turn_id = to_string_or_none(&thread, "open_turn_id");
        memory.revert_seq = to_count(&thread, "revert_seq");
        // Rebuilt in `Turn` shape for the turn fold. What the rows cannot carry (the exact settled state, the assistant anchor, the
        // checkpoint count) does not change any turn id, ordinal or range the fold derives.
        let mut turns = Vec::new();
        for row in self.sql.select_turns.all(thread_id)? {
            let Some(turn_id) = to_string_or_none(&row, "turn_id") else {
                continue;
            };
            let started_at = to_string_or_none(&row, "started_at");
            let completed_at = to_string_or_none(&row, "completed_at");
            let state = if completed_at.is_some() {
                TurnState::Completed
            } else if started_at.is_some() {
                TurnState::Running
            } else {
                TurnState::Pending
            };
            turns.push(Turn {
                started_at,
                completed_at,
                user_message_id: to_string_or_none(&row, "user_message_id"),
                ..Turn::new(Some(turn_id), state, row.text("requested_at").unwrap_or_default())
            });
            memory.rows.push(RowState {
                span: Span {
                    first_seq: to_count(&row, "first_seq"),
                    first_byte: to_count(&row, "first_byte"),
                    last_seq: to_count(&row, "last_seq"),
                    end_byte: to_count(&row, "end_byte"),
                },
                stored_ordinal: Some(to_count(&row, "ordinal")),
                dirty: false,
                last_reference: None,
            });
        }
        if open_turn_id.is_some() && !turns.iter().any(|turn| turn.turn_id == open_turn_id) {
            open_turn_id = None;
        }
        memory.set_turns(Rc::new(turns));
        memory.set_open_turn(open_turn_id);
        self.restore_inflight(&mut memory, thread.get("inflight"));
        Ok(memory)
    }

    /// Put back what `threads.inflight` kept: each pending turn at its place among the started turns just rebuilt, with its row as it was,
    /// and the unclaimed prompts in the order they arrived. A blob that does not read back whole is dropped whole (an empty in-flight
    /// state, which is what this index had before the column existed) rather than half-restored: one lost pending turn out of two would
    /// let the adoption take the other.
    fn restore_inflight(&self, memory: &mut ThreadMemory, raw: Option<&SqlValue>) {
        let cursor = IndexCursor {
            last_seq: memory.last_seq,
            last_byte: memory.last_byte,
        };
        let InflightState { pending, prompts } = match parse_inflight(raw, cursor) {
            Ok(state) => state,
            Err(reason) => {
                self.logger.debug(
                    "agent-host: thread index ignored an unreadable in-flight state",
                    Some(json!({ "threadId": memory.thread_id, "reason": reason }).into()),
                );
                return;
            }
        };
        if !pending.is_empty() {
            let started = memory.turns.len();
            let mut turns = Vec::with_capacity(started + pending.len());
            let mut rows = Vec::with_capacity(started + pending.len());
            let mut pending = pending.into_iter().peekable();
            let mut started_rows = std::mem::take(&mut memory.rows).into_iter();
            for index in 0..=started {
                // `started_before` never decreases (`parse_inflight`), and one past the rebuilt list means "after all of them".
                while let Some(entry) = pending.next_if(|entry| entry.started_before.min(started as i64) == index as i64) {
                    turns.push(Turn {
                        user_message_id: entry.user_message_id,
                        ..Turn::new(None, TurnState::Pending, entry.requested_at)
                    });
                    rows.push(RowState {
                        span: entry.span,
                        stored_ordinal: None,
                        dirty: false,
                        last_reference: None,
                    });
                }
                if let (Some(turn), Some(row)) = (memory.turns.get(index), started_rows.next()) {
                    turns.push(turn.clone());
                    rows.push(row);
                }
            }
            memory.set_turns(Rc::new(turns));
            memory.rows = rows;
        }
        for prompt in prompts {
            memory.prompts.entry(prompt.message_id).or_insert(Position {
                seq: prompt.seq,
                byte_offset: prompt.byte_offset,
            });
        }
        memory.trim_prompts();
        // Re-serialized by the next batch, so a blob this build would not have written is replaced by one it would.
        memory.inflight_stale = true;
    }

    fn evict_idle(&self, keep: &str) {
        let mut resident = self.resident.borrow_mut();
        let Some(mut excess) = resident.len().checked_sub(MAX_RESIDENT_THREADS) else {
            return;
        };
        resident.retain(|thread_id, memory| {
            let dropped = excess > 0 && thread_id != keep && memory.is_quiescent();
            excess -= usize::from(dropped);
            !dropped
        });
    }

    // Turns and their ranges

    fn advance_turns(&self, memory: &mut ThreadMemory, event: &DomainEvent, here: Position, end: i64, batch: &mut BatchState) -> Result<()> {
        let prev = memory.turns.clone();
        // TS catches a throw here (a payload the shared reducer cannot read); this build's reducer cannot fail, it ignores such an event.
        let next = apply_turn_event(&prev, event);

        if let DomainEventBody::ThreadReverted(payload) = &event.body {
            self.apply_revert(memory, &prev, &next, here, end, payload.turn_count)?;
            batch.structural = true;
            return Ok(());
        }

        if Rc::ptr_eq(&next, &prev) || next == prev {
            memory.extend_open(event.seq, end);
            return Ok(());
        }

        batch.structural = true;
        let before: HashSet<&str> = started_turns(&prev).iter().map(|turn| turn.turn_id).collect();
        memory.rows = memory.carry_rows(&prev, &next, here, end);
        memory.set_turns(next.clone());
        memory.inflight_stale = true;
        for (index, turn) in started_rows(&next) {
            if !before.contains(turn.turn_id) {
                memory.open_turn(index, here, end);
            }
        }
        memory.extend_open(event.seq, end);
        Ok(())
    }

    /// By turn ORDER: the turn fold keeps the first `turn_count` started turns, and every row from the first removed turn's first line
    /// on goes (its turn rows, its text, its item positions, its markers), except inside a surviving turn's own range, which can lie past
    /// it: a resumed thread's first live turn is numbered before the replayed history and written after it. A surviving range loses what it
    /// holds of the next removed turn (`clip_at_cut`). User messages alone are decided the fold's way instead, by turn and by claim (`drop_reverted_user_messages`):
    /// position is not what the fold goes by, and a prompt can sit before the cut (an idle `/goal` no turn claims, a resumed thread's first
    /// live prompt, whose turn's range `open_turn` began after the replay) while the fold drops it.
    fn apply_revert(&self, memory: &mut ThreadMemory, prev: &[Turn], next: &Rc<Vec<Turn>>, here: Position, end: i64, turn_count: i64) -> Result<()> {
        let kept: HashSet<&str> = started_turns(next).iter().map(|turn| turn.turn_id).collect();
        let mut removed: Vec<&str> = Vec::new();
        // Each removed turn's first line: its seq, and where it starts.
        let mut cuts: Vec<Position> = Vec::new();
        for (index, turn) in started_rows(prev) {
            if kept.contains(turn.turn_id) {
                continue;
            }
            removed.push(turn.turn_id);
            if let Some(row) = memory.rows.get(index) {
                cuts.push(Position {
                    seq: row.span.first_seq,
                    byte_offset: row.span.first_byte,
                });
            }
        }
        // The fold's claims (`reduce_reverted`): only a STARTED turn's prompt is judged, kept with a retained turn, dropped with a removed
        // one.
        let mut retained_prompts: HashSet<&str> = HashSet::new();
        let mut dropped_prompts: HashSet<&str> = HashSet::new();
        for turn in prev {
            if let (Some(turn_id), Some(user_message_id)) = (&turn.turn_id, &turn.user_message_id) {
                let claimed = if kept.contains(turn_id.as_str()) { &mut retained_prompts } else { &mut dropped_prompts };
                claimed.insert(user_message_id);
            }
        }

        memory.rows = memory.carry_rows(prev, next, here, end);
        memory.set_turns(next.clone());
        memory.inflight_stale = true;
        // Nothing grows past a revert: the surviving turns keep the bytes they had, and folding a range that holds this event would re-apply
        // the revert against a slice's own, shorter turn list.
        memory.set_open_turn(None);
        memory.revert_seq = here.seq;
        memory.clip_at_cut(&cuts);

        for turn_id in removed {
            self.sql.delete_turn.run((&memory.thread_id, turn_id))?;
        }
        // Whatever the cut: the fold judges the user messages on every revert.
        let claims = PromptClaims {
            retained: retained_prompts,
            dropped: dropped_prompts,
            turn_count,
        };
        self.drop_reverted_user_messages(memory, &kept, &claims)?;
        if !cuts.is_empty() {
            // A stream's doc row may be among the deleted; none runs across an idle-only revert anyway.
            memory.streams.clear();
            let thread_id = memory.thread_id.as_str();
            for (from, to) in memory.truncated_ranges(&cuts) {
                self.sql.truncate_message_fts.run((thread_id, from, to))?;
                self.sql.truncate_message_docs.run((thread_id, from, to))?;
                self.sql.truncate_activity_fts.run((thread_id, from, to))?;
                self.sql.truncate_items.run((thread_id, from, to))?;
                self.sql.truncate_markers.run((thread_id, from, to))?;
            }
        }
        Ok(())
    }

    /// The user messages a revert keeps, decided exactly as the fold's `retain_messages_after_revert` decides them for the user role
    /// (`fold.rs`, T3's `retainThreadMessagesAfterRevert`), over every user message the index holds for the thread: a message naming a turn
    /// stays with that turn; a turn-less one stays when a retained turn claims it as its prompt; then, so the thread never shows fewer
    /// prompts than turns it reverted to, up to `turn_count` of the rest (turn-less, claimed by no removed turn) come back, oldest first.
    /// Everything else goes, text and span alike.
    ///
    /// Parity is with a fold of the WHOLE log. The live fold counts that last pass over its retained window, so on a thread longer than the
    /// window whose retained turns lack prompts (turns the provider started) the two can restore different turn-less messages; and a log
    /// with no started turn at all (numbered by checkpoints, before turns were recorded) keeps none here, having no checkpoints to count by.
    fn drop_reverted_user_messages(&self, memory: &mut ThreadMemory, retained_turn_ids: &HashSet<&str>, claims: &PromptClaims<'_>) -> Result<()> {
        let rows = self.sql.select_user_messages.all(&memory.thread_id)?;
        let messages: Vec<UserMessageRow> = rows.iter().filter_map(to_user_message_row).collect();
        let mut retained: HashSet<i64> = HashSet::new();
        for message in &messages {
            let keeps = match &message.turn_id {
                Some(turn_id) => retained_turn_ids.contains(turn_id.as_str()),
                None => claims.retained.contains(message.message_id.as_str()),
            };
            if keeps {
                retained.insert(message.doc);
            }
        }
        let missing = usize::try_from(claims.turn_count.saturating_sub(retained.len() as i64)).unwrap_or(0);
        if missing != 0 {
            let mut fallback: Vec<&UserMessageRow> = messages
                .iter()
                .filter(|message| {
                    message.turn_id.is_none() && !retained.contains(&message.doc) && !claims.dropped.contains(message.message_id.as_str())
                })
                .collect();
            fallback.sort_by(|left, right| {
                intl::locale_compare(&left.created_at, &right.created_at).then_with(|| intl::locale_compare(&left.message_id, &right.message_id))
            });
            retained.extend(fallback.into_iter().take(missing).map(|message| message.doc));
        }
        for message in &messages {
            if retained.contains(&message.doc) {
                continue;
            }
            self.sql.delete_message_fts.run(message.doc)?;
            self.sql.delete_message_doc.run(message.doc)?;
            // Gone from the conversation: no turn may claim it after this.
            if memory.prompts.shift_remove(&message.message_id).is_some() {
                memory.inflight_stale = true;
            }
        }
        Ok(())
    }

    /// Write every started turn whose stored row is stale.
    fn flush_turn_rows(&self, memory: &mut ThreadMemory, batch: &BatchState) -> Result<()> {
        let turns = memory.turns.clone();
        if !batch.structural {
            // Only the open turn's range can have moved.
            let Some(index) = memory.open_index() else {
                return Ok(());
            };
            let (Some(turn), Some(row)) = (turns.get(index), memory.rows.get_mut(index)) else {
                return Ok(());
            };
            if !row.dirty {
                return Ok(());
            }
            if let Some(ordinal) = row.stored_ordinal {
                return self.write_turn(&memory.thread_id, turn, row, ordinal);
            }
        }

        for (position, (index, started)) in started_rows(&turns).into_iter().enumerate() {
            let ordinal = position as i64 + 1;
            let Some(row) = memory.rows.get_mut(index) else {
                continue;
            };
            if row.dirty || row.stored_ordinal != Some(ordinal) {
                self.write_turn(&memory.thread_id, started.turn, row, ordinal)?;
            }
        }
        Ok(())
    }

    fn write_turn(&self, thread_id: &str, turn: &Turn, row: &mut RowState, ordinal: i64) -> Result<()> {
        self.sql.upsert_turn.run((
            thread_id,
            turn.turn_id.as_deref(),
            ordinal,
            turn.user_message_id.as_deref(),
            turn.requested_at.as_str(),
            turn.started_at.as_deref(),
            turn.completed_at.as_deref(),
            row.span.first_seq,
            row.span.last_seq,
            row.span.first_byte,
            row.span.end_byte,
        ))?;
        row.dirty = false;
        row.stored_ordinal = Some(ordinal);
        Ok(())
    }

    // Text

    /// Every `thread.message-sent` moves the message's span: the first line that names it creates its `message_docs` row, with its author
    /// (`role` and the owning subagent) and its stamp, which no later line changes (the fold's rule: the merged row keeps its first
    /// event's), and every later one advances `seq` and re-states `turn_id`, which the fold takes from the latest line. Text follows the
    /// fold's rule: a `streaming: true` row appends; a `streaming: false` row with text replaces the body, with empty text keeps it.
    /// A message streaming again after it finished continues from the text already indexed for it, as the fold continues from the item.
    fn index_message(&self, memory: &mut ThreadMemory, event: &DomainEvent, message: &MessageLine<'_>, position: EventPosition) -> Result<()> {
        let message_id = message.message_id;
        if message_id.is_empty() {
            return Ok(());
        }
        // Every line re-states the message's turn, and the fold keeps the latest.
        let turn_id = message.turn_id;

        let mut fresh = false;
        let rowid = if let Some(stream) = memory.streams.get(message_id) {
            self.sql.update_message_doc.run((event.seq, turn_id, stream.doc))?;
            stream.doc
        } else {
            let doc = self.sql.select_message_doc.get((&memory.thread_id, message_id))?;
            if let Some(doc) = doc.and_then(|row| row.int("doc")) {
                self.sql.update_message_doc.run((event.seq, turn_id, doc))?;
                doc
            } else {
                fresh = true;
                let inserted = self.sql.insert_message_doc.run((
                    &memory.thread_id,
                    message_id,
                    event.seq,
                    event.seq,
                    position.byte_offset,
                    position.byte_length,
                    message.role.unwrap_or_default(),
                    message_owner(message.agent_id),
                    turn_id,
                    event.occurred_at.as_str(),
                ))?;
                inserted.last_insert_rowid
            }
        };

        if message.streaming {
            if !memory.streams.contains_key(message_id) {
                let indexed = if fresh { None } else { self.indexed_text(rowid)? };
                let IndexedText { text, role, at } = indexed.unwrap_or_else(|| IndexedText {
                    text: String::new(),
                    role: message.role_text.to_string(),
                    at: event.occurred_at.clone(),
                });
                let stream = StreamState {
                    doc: rowid,
                    units: str16::len(&text),
                    text,
                    role,
                    at,
                };
                memory.streams.insert(message_id.to_owned(), stream);
                let excess = memory.streams.len().saturating_sub(MAX_OPEN_STREAMS);
                memory.streams.drain(..excess);
            }
            // Kept to ONE unit past the cap, and no further: the final cut (`cap_text`) must see the unit after the cap to know whether the
            // cap splits a surrogate pair.
            if let Some(stream) = memory.streams.get_mut(message_id)
                && stream.units <= MAX_INDEXED_TEXT_CHARS
            {
                stream.text.push_str(message.text);
                stream.units += str16::len(message.text);
                if stream.units > MAX_INDEXED_TEXT_CHARS + 1 {
                    stream.units = MAX_INDEXED_TEXT_CHARS + 1;
                    stream.text = str16::slice(&stream.text, 0, stream.units as i64).into_owned();
                }
            }
            return Ok(());
        }

        let stream = memory.streams.shift_remove(message_id);
        let text = if message.text.is_empty() {
            stream.as_ref().map_or("", |stream| stream.text.as_str())
        } else {
            message.text
        };
        if str16::trim(text).is_empty() {
            return Ok(());
        }
        // A message finished again without streaming keeps where and when it began.
        let previous = match &stream {
            Some(stream) => Some((stream.role.clone(), stream.at.clone())),
            None if fresh => None,
            None => self.indexed_text(rowid)?.map(|indexed| (indexed.role, indexed.at)),
        };
        let (role, at) = previous.unwrap_or_else(|| (message.role_text.to_string(), String::new()));
        self.sql.delete_message_fts.run(rowid)?;
        self.sql.insert_message_fts.run((
            rowid,
            cap_text(text),
            &memory.thread_id,
            message_id,
            turn_id,
            role,
            event.seq,
            if at.is_empty() { &event.occurred_at } else { &at },
        ))?;
        Ok(())
    }

    fn indexed_text(&self, rowid: i64) -> Result<Option<IndexedText>> {
        let Some(row) = self.sql.select_message_text.get(rowid)? else {
            return Ok(None);
        };
        Ok(row.text("text").map(|text| IndexedText {
            text: text.to_owned(),
            role: row.text("role").unwrap_or("assistant").to_owned(),
            at: row.text("at").unwrap_or_default().to_owned(),
        }))
    }

    fn index_activity(&self, memory: &ThreadMemory, event: &DomainEvent, activity: &ThreadActivityItem, position: EventPosition) -> Result<()> {
        if activity.id.is_empty() {
            return Ok(());
        }
        let thread_id = memory.thread_id.as_str();
        let existing = self.sql.select_item.get((thread_id, &activity.id))?;
        let rowid = if let Some((existing, rowid)) = existing.as_ref().and_then(|row| Some((row, row.int("doc")?))) {
            self.sql.delete_activity_fts.run(rowid)?;
            self.sql.delete_marker_at.run((thread_id, to_count(existing, "seq")))?;
            self.sql.update_item.run((event.seq, position.byte_offset, position.byte_length, rowid))?;
            rowid
        } else {
            let inserted = self
                .sql
                .insert_item
                .run((thread_id, &activity.id, event.seq, position.byte_offset, position.byte_length))?;
            inserted.last_insert_rowid
        };

        let kind = activity.activity_kind.as_str();
        // Its position above is indexed like any row's; its text only when anyone could be looking for it.
        if !is_hidden_goal_row(kind, &activity.payload) {
            let text = activity_text(activity);
            if !text.is_empty() {
                // A row with no `createdAt` reads as an empty one.
                let at = if activity.created_at.is_empty() { &event.occurred_at } else { &activity.created_at };
                self.sql
                    .insert_activity_fts
                    .run((rowid, text, thread_id, &activity.id, activity.turn_id.as_deref(), kind, event.seq, at))?;
            }
        }
        // A marker row for the compaction markers the parent timeline shows (either spelling, never a subagent's own), so `rewindable`
        // agrees with the window and the MCP.
        if is_conversation_compaction_activity(activity) {
            let marker_kind: IndexedMarkerKind = compaction_marker_state(activity);
            self.sql.insert_marker.run((thread_id, event.seq, marker_kind.as_str()))?;
        }
        Ok(())
    }

    // The batch

    /// False when the event deleted the thread: nothing after it is applied, and its memory is gone.
    fn apply_event(&self, memory: &mut ThreadMemory, event: &DomainEvent, position: EventPosition, batch: &mut BatchState) -> Result<bool> {
        let here = Position {
            seq: event.seq,
            byte_offset: position.byte_offset,
        };
        let end = position.byte_offset + position.byte_length;

        // A line of another thread's log is not this thread's (the fold agrees); it still occupies its bytes, so the cursor moves past it.
        if event.thread_id == memory.thread_id {
            if event.type_name() == "thread.deleted" {
                self.delete_thread_rows(&memory.thread_id)?;
                return Ok(false);
            }
            let message = message_line(event);
            // Remembered before the turn fold: the turn that claims this prompt is created by a LATER event of the same append.
            if let Some(message) = &message {
                memory.remember_prompt(message, here);
            }
            self.advance_turns(memory, event, here, end, batch)?;
            if memory.extend_referenced(event, end) {
                // A closed row moved: the flush re-checks every started row.
                batch.structural = true;
            }
            if let Some(message) = &message {
                self.index_message(memory, event, message, position)?;
            } else if let Some(activity) = activity_line(event) {
                self.index_activity(memory, event, &activity, position)?;
            }
        }

        memory.last_seq = event.seq;
        memory.last_byte = end;
        Ok(true)
    }

    fn delete_thread_rows(&self, thread_id: &str) -> Result<()> {
        self.sql.drop_message_fts.run(thread_id)?;
        self.sql.drop_message_docs.run(thread_id)?;
        self.sql.drop_activity_fts.run(thread_id)?;
        self.sql.drop_items.run(thread_id)?;
        self.sql.drop_markers.run(thread_id)?;
        self.sql.drop_turns.run(thread_id)?;
        self.sql.drop_thread.run(thread_id)?;
        Ok(())
    }

    /// Applying past a hole would leave it unindexed for good (the cursor would already be beyond it when the catch-up comes), so the batch
    /// stops there. Said once per hole: the index stays behind until a catch-up.
    fn note_gap(&self, memory: &mut ThreadMemory, next_seq: i64) {
        if memory.gap_logged {
            return;
        }
        memory.gap_logged = true;
        self.logger.info(
            "agent-host: thread index is behind this thread's log; waiting for catch-up",
            Some(json!({ "threadId": memory.thread_id, "indexedSeq": memory.last_seq, "nextSeq": next_seq }).into()),
        );
    }

    /// `apply_batch` on the thread's loaded memory, which comes back unless the batch deleted the thread. On a failure the rows rolled back
    /// and the memory did not, so it is dropped: the next load reads it from the rows, and from `threads.inflight`, which rolled back with
    /// them.
    fn apply_loaded(
        &self,
        mut memory: ThreadMemory,
        meta: &IndexedThreadMeta,
        events: &[Rc<DomainEvent>],
        positions: &[EventPosition],
    ) -> Result<Option<ThreadMemory>> {
        let start = events.iter().take_while(|event| event.seq <= memory.last_seq).count();
        let Some(first) = events.get(start) else {
            return Ok(Some(memory));
        };
        if first.seq != memory.last_seq + 1 {
            self.note_gap(&mut memory, first.seq);
            return Ok(Some(memory));
        }

        let mut stopped_at_gap = false;
        let kept = self.db.transaction(|| {
            let mut batch = BatchState::default();
            for (event, position) in events.iter().zip(positions).skip(start) {
                if event.seq != memory.last_seq + 1 {
                    // A hole INSIDE the batch (observes coalesced around one that never came): the prefix before it is still good.
                    self.note_gap(&mut memory, event.seq);
                    stopped_at_gap = true;
                    break;
                }
                if !is_usable_position(position, event.seq) {
                    self.logger.warn(
                        "agent-host: thread index stopped at an unusable position",
                        Some(json!({ "threadId": memory.thread_id, "seq": event.seq, "indexedSeq": memory.last_seq }).into()),
                    );
                    break;
                }
                if !self.apply_event(&mut memory, event, *position, &mut batch)? {
                    return Ok(false);
                }
            }
            self.flush_turn_rows(&mut memory, &batch)?;
            if memory.inflight_stale {
                memory.inflight = memory.serialize_inflight();
                memory.inflight_stale = false;
            }
            self.sql.upsert_thread.run((
                &memory.thread_id,
                &meta.project_path,
                &meta.title,
                memory.last_seq,
                memory.last_byte,
                self.clock.now_iso(),
                memory.open_turn_id.as_deref(),
                memory.revert_seq,
                &memory.inflight,
            ))?;
            Ok(true)
        })?;
        if !stopped_at_gap {
            memory.gap_logged = false;
        }
        Ok(kept.then_some(memory))
    }
}

impl ThreadMemory {
    fn set_turns(&mut self, turns: Rc<Vec<Turn>>) {
        self.turns = turns;
        self.open_position = None;
    }

    fn set_open_turn(&mut self, turn_id: Option<String>) {
        self.open_turn_id = turn_id;
        self.open_position = None;
    }

    /// The in-flight state `restore_inflight` reads back, as of this batch.
    fn serialize_inflight(&self) -> String {
        let mut state = InflightState::default();
        let mut started: HashSet<&str> = HashSet::new();
        for (index, turn) in self.turns.iter().enumerate() {
            if let Some(turn_id) = &turn.turn_id {
                started.insert(turn_id);
                continue;
            }
            // A row that settled without ever starting is never adopted (the fold adopts only a `pending` one) and holds no ordinal and no
            // range any other row reads, so it is not kept.
            let (TurnState::Pending, Some(row)) = (turn.state, self.rows.get(index)) else {
                continue;
            };
            state.pending.push(InflightTurn {
                started_before: started.len() as i64,
                requested_at: turn.requested_at.clone(),
                user_message_id: turn.user_message_id.clone().filter(|id| !id.is_empty()),
                span: row.span,
            });
        }
        for (message_id, position) in &self.prompts {
            state.prompts.push(InflightPrompt {
                message_id: message_id.clone(),
                seq: position.seq,
                byte_offset: position.byte_offset,
            });
        }
        if state.pending.is_empty() && state.prompts.is_empty() {
            return String::new();
        }
        json::stringify(&state)
    }

    /// False when dropping it would lose something not persisted: streamed text, or, while a turn is pending, the open turn's
    /// `last_reference`.
    fn is_quiescent(&self) -> bool {
        self.streams.is_empty() && !self.turns.iter().any(|turn| turn.turn_id.is_none() && turn.state == TurnState::Pending)
    }

    /// Index of the open turn's (first) row.
    fn open_index(&mut self) -> Option<usize> {
        let open = self.open_turn_id.as_deref()?;
        if let Some(cached) = self.open_position {
            return cached;
        }
        let index = self.turns.iter().position(|turn| turn.turn_id.as_deref() == Some(open));
        self.open_position = Some(index);
        index
    }

    fn extend_open(&mut self, seq: i64, end: i64) {
        let Some(index) = self.open_index() else {
            self.set_open_turn(None);
            return;
        };
        if let Some(row) = self.rows.get_mut(index)
            && row.span.last_seq < seq
        {
            row.span.last_seq = seq;
            row.span.end_byte = end;
            row.dirty = true;
        }
    }

    /// An event naming a turn belongs to that turn. For the open turn that only needs remembering (see `RowState::last_reference`); a turn
    /// that is no longer open (the turn-end capture of turn N landing after turn N+1 began) has its range grown over the event, overlapping
    /// the next turn's. Never for a turn sealed by a revert, and never further than [`MAX_LATE_REFERENCE_BYTES`] past the next turn's start.
    /// Returns whether a closed row moved.
    fn extend_referenced(&mut self, event: &DomainEvent, end: i64) -> bool {
        let Some(turn_id) = referenced_turn_id(event) else {
            return false;
        };
        let reference = Reference { seq: event.seq, end };
        if self.open_turn_id.as_deref() == Some(turn_id) {
            if let Some(open) = self.open_index().and_then(|index| self.rows.get_mut(index)) {
                open.last_reference = Some(reference);
            }
            return false;
        }
        let Some(index) = self.turns.iter().position(|turn| turn.turn_id.as_deref() == Some(turn_id)) else {
            return false;
        };
        let next_index = self.turns.iter().skip(index + 1).position(|turn| turn.turn_id.is_some());
        let next_first_byte = next_index.and_then(|offset| self.rows.get(index + 1 + offset)).map(|row| row.span.first_byte);
        let Some(row) = self.rows.get_mut(index) else {
            return false;
        };
        if row.span.first_seq < self.revert_seq || row.span.last_seq >= event.seq {
            return false;
        }
        if next_first_byte.is_some_and(|first_byte| end - first_byte > MAX_LATE_REFERENCE_BYTES) {
            return false;
        }
        row.span.last_seq = event.seq;
        row.span.end_byte = end;
        row.dirty = true;
        row.last_reference = Some(reference);
        true
    }

    /// A user message remembered for the turn that will name it as its prompt.
    fn claim_prompt(&mut self, message_id: Option<&str>) -> Option<Position> {
        let prompt = self.prompts.shift_remove(message_id?)?;
        self.inflight_stale = true;
        Some(prompt)
    }

    /// A turn's row with no predecessor: it starts at its prompt when one is remembered, at this event otherwise.
    fn fresh_row(&mut self, turn: &Turn, here: Position, end: i64) -> RowState {
        let anchor = self.claim_prompt(turn.user_message_id.as_deref()).unwrap_or(here);
        RowState {
            span: Span {
                first_seq: anchor.seq,
                first_byte: anchor.byte_offset,
                last_seq: here.seq,
                end_byte: end,
            },
            stored_ordinal: None,
            dirty: true,
            last_reference: None,
        }
    }

    /// Row states for `next`, carried from `prev`, whose own are taken. Every turn reducer but the revert appends or replaces in place, so
    /// rows keep their index; anything else (a revert, or a list that no longer lines up) is matched by the turn itself, then by turn id. A
    /// row with no predecessor is new (`fresh_row`). TS compares the turns' identity where this compares their content: a turn that was
    /// replaced by an equal one has nothing to write.
    fn carry_rows(&mut self, prev: &[Turn], next: &[Turn], here: Position, end: i64) -> Vec<RowState> {
        let mut rows = std::mem::take(&mut self.rows);
        let aligned = next.len() >= prev.len() && prev.iter().zip(next).all(|(turn, successor)| turn.turn_id.is_none() || successor.turn_id == turn.turn_id);
        if aligned {
            rows.truncate(prev.len());
            for (row, (turn, successor)) in rows.iter_mut().zip(prev.iter().zip(next)) {
                if successor != turn {
                    row.dirty = true;
                }
            }
            for turn in &next[prev.len()..] {
                rows.push(self.fresh_row(turn, here, end));
            }
            return rows;
        }

        let mut by_id: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
        for (index, turn) in prev.iter().enumerate() {
            by_id.entry(turn.turn_id.as_deref()).or_default().push(index);
        }
        // `None` once used.
        let mut rows: Vec<Option<RowState>> = rows.into_iter().map(Some).collect();
        next.iter()
            .map(|turn| {
                let turn_id = turn.turn_id.as_deref();
                let candidates = by_id.get(&turn_id).map_or(&[][..], Vec::as_slice);
                let same = candidates
                    .iter()
                    .copied()
                    .find(|index| prev[*index] == *turn && rows.get(*index).is_some_and(Option::is_some));
                let found = same.or_else(|| turn_id.and_then(|_| candidates.first().copied()));
                match found.and_then(|index| rows.get_mut(index)?.take()) {
                    Some(mut row) => {
                        row.dirty |= same.is_none();
                        row
                    }
                    None => self.fresh_row(turn, here, end),
                }
            })
            .collect()
    }

    /// The row at `index` just got its provider turn id: it becomes the open turn. The turn that was open ends where this one begins, or at
    /// the last event that named it, if that came later (the two ranges then overlap). A start that would precede the open turn's own (it
    /// cannot, on a log this host wrote) begins at this event instead.
    fn open_turn(&mut self, index: usize, here: Position, end: i64) {
        let open_at = self.open_index().filter(|open_at| *open_at != index);
        let open_first_byte = open_at.and_then(|open_at| self.rows.get(open_at)).map(|open| open.span.first_byte);
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        if open_first_byte.is_some_and(|first_byte| row.span.first_byte <= first_byte) {
            row.span.first_seq = here.seq;
            row.span.first_byte = here.byte_offset;
        }
        row.span.last_seq = here.seq;
        row.span.end_byte = end;
        row.dirty = true;
        let Span { first_seq, first_byte, .. } = row.span;
        if let Some(open) = open_at.and_then(|open_at| self.rows.get_mut(open_at))
            && open.span.end_byte > first_byte
        {
            match open.last_reference {
                Some(reference) if reference.end > first_byte && reference.end - first_byte <= MAX_LATE_REFERENCE_BYTES => {
                    open.span.end_byte = reference.end;
                    open.span.last_seq = reference.seq;
                }
                _ => {
                    open.span.end_byte = first_byte;
                    open.span.last_seq = open.span.first_seq.max(first_seq - 1);
                }
            }
            open.dirty = true;
        }
        let turn_id = self.turns.get(index).and_then(|turn| turn.turn_id.clone());
        self.set_open_turn(turn_id);
    }

    /// A surviving turn's range ends where the next removed turn began. A late event (`extend_referenced`) may have grown it into the removed
    /// turns, and history planning folds whatever a range holds (`history_block_events` in `orchestrator.rs`). Its late rows lose their index
    /// positions with the rest of the cut; `kept_out_of_gap` there folds them back. `revert_seq` seals the range from here on.
    fn clip_at_cut(&mut self, cuts: &[Position]) {
        for (turn, row) in self.turns.iter().zip(&mut self.rows) {
            let span = &mut row.span;
            let next = cuts.iter().filter(|cut| cut.seq > span.first_seq).min_by_key(|cut| cut.seq);
            if let Some(next) = next
                && turn.turn_id.is_some()
                && span.last_seq >= next.seq
            {
                span.last_seq = next.seq - 1;
                span.end_byte = next.byte_offset;
                row.dirty = true;
                row.last_reference = None;
            }
        }
    }

    /// The seq ranges, `[from, to)`, a revert takes back: from the first removed turn's first line on, all but the surviving turns' ranges
    /// (clipped already).
    fn truncated_ranges(&self, cuts: &[Position]) -> Vec<(i64, i64)> {
        let Some(mut from) = cuts.iter().map(|cut| cut.seq).min() else {
            return Vec::new();
        };
        let mut ranges = Vec::new();
        let started = self.turns.iter().zip(&self.rows).filter(|(turn, _)| turn.turn_id.is_some());
        let mut spans: Vec<Span> = started.map(|(_, row)| row.span).collect();
        spans.sort_by_key(|span| span.first_seq);
        for span in spans {
            if span.last_seq < from {
                continue;
            }
            if span.first_seq > from {
                ranges.push((from, span.first_seq));
            }
            from = span.last_seq + 1;
        }
        ranges.push((from, num::MAX_SAFE_INTEGER));
        ranges
    }

    fn remember_prompt(&mut self, message: &MessageLine<'_>, here: Position) {
        if message.role != Some("user") || message.message_id.is_empty() || self.prompts.contains_key(message.message_id) {
            return;
        }
        self.prompts.insert(message.message_id.to_owned(), here);
        self.trim_prompts();
        self.inflight_stale = true;
    }

    /// Oldest first: a steer is never claimed, so the map would only grow.
    fn trim_prompts(&mut self) {
        let excess = self.prompts.len().saturating_sub(MAX_UNCLAIMED_PROMPTS);
        self.prompts.drain(..excess);
    }
}

// Helpers

/// The started turns, each with its row's index.
fn started_rows(turns: &[Turn]) -> Vec<(usize, StartedTurn<'_>)> {
    let mut rows = turns.iter().enumerate();
    started_turns(turns)
        .into_iter()
        .filter_map(|started| rows.find(|(_, turn)| std::ptr::eq(*turn, started.turn)).map(|(index, _)| (index, started)))
        .collect()
}

/// What the index reads of a `thread.message-sent`. A payload that does not read as one is read field by field, as TS reads every one.
struct MessageLine<'a> {
    /// Empty when the line names none.
    message_id: &'a str,
    /// `None` when it is no string.
    role: Option<&'a str>,
    /// `String(role)`.
    role_text: Cow<'a, str>,
    text: &'a str,
    streaming: bool,
    turn_id: Option<&'a str>,
    agent_id: Option<&'a str>,
}

fn message_line(event: &DomainEvent) -> Option<MessageLine<'_>> {
    match &event.body {
        DomainEventBody::ThreadMessageSent(payload) => Some(MessageLine {
            message_id: &payload.message_id,
            role: Some(payload.role.as_str()),
            role_text: payload.role.as_str().into(),
            text: &payload.text,
            streaming: payload.streaming,
            turn_id: payload.turn_id.as_deref(),
            agent_id: payload.agent_id.as_deref(),
        }),
        DomainEventBody::Unknown(unread) if unread.r#type == "thread.message-sent" => {
            let payload = unread.payload.as_ref()?;
            let role = json::get(payload, &["role"]);
            Some(MessageLine {
                message_id: json::get_str(payload, &["messageId"]).unwrap_or_default(),
                role: role.and_then(Value::as_str),
                role_text: role.map_or("undefined".into(), |role| json::string(role).into()),
                text: json::get_str(payload, &["text"]).unwrap_or_default(),
                streaming: json::get_bool(payload, &["streaming"]) == Some(true),
                turn_id: json::get_str(payload, &["turnId"]),
                agent_id: json::get_str(payload, &["agentId"]),
            })
        }
        _ => None,
    }
}

/// The row of a `thread.activity-appended`. One that does not read as an activity is read field by field, as TS reads every one.
fn activity_line(event: &DomainEvent) -> Option<Cow<'_, ThreadActivityItem>> {
    match &event.body {
        DomainEventBody::ThreadActivityAppended(payload) => Some(Cow::Borrowed(&*payload.activity)),
        DomainEventBody::Unknown(unread) if unread.r#type == "thread.activity-appended" => {
            let activity = json::get(unread.payload.as_ref()?, &["activity"]).filter(|activity| activity.is_object())?;
            let text = |key: &str| json::get_str(activity, &[key]).map(str::to_owned);
            let mut item = ThreadActivityItem::new(
                text("id").unwrap_or_default(),
                ThreadActivityTone::Info,
                text("activityKind").unwrap_or_default(),
                json::get(activity, &["payload"]).cloned().unwrap_or(Value::Null),
                text("createdAt").unwrap_or_default(),
            );
            item.summary = text("summary").unwrap_or_default();
            item.turn_id = text("turnId");
            item.agent_id = text("agentId");
            Some(Cow::Owned(item))
        }
        _ => None,
    }
}

/// `message_docs.agent_id`: the subagent a message belongs to, or `None` for the parent conversation's own, an empty id included, as the
/// client's `split_thread_items` and ingestion's `owned_base_key` both read one.
fn message_owner(agent_id: Option<&str>) -> Option<&str> {
    agent_id.filter(|agent_id| !agent_id.is_empty())
}

/// The prompts a revert's turns claim, and how many turns it keeps.
struct PromptClaims<'a> {
    retained: HashSet<&'a str>,
    dropped: HashSet<&'a str>,
    turn_count: i64,
}

/// A user message as a revert judges it (`drop_reverted_user_messages`).
struct UserMessageRow {
    doc: i64,
    message_id: String,
    turn_id: Option<String>,
    created_at: String,
}

fn to_user_message_row(row: &Row) -> Option<UserMessageRow> {
    Some(UserMessageRow {
        doc: row.int("doc")?,
        message_id: row.text("message_id")?.to_owned(),
        turn_id: to_string_or_none(row, "turn_id"),
        created_at: row.text("created_at").unwrap_or_default().to_owned(),
    })
}

fn is_usable_position(position: &EventPosition, seq: i64) -> bool {
    let safe = |value: i64| value <= num::MAX_SAFE_INTEGER;
    position.byte_offset >= 0 && safe(position.byte_offset) && position.byte_length > 0 && safe(position.byte_length) && position.seq == seq
}

/// What a search can find an activity by: its label plus the payload's title and detail.
fn activity_text(activity: &ThreadActivityItem) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let of_payload = |key: &str| json::get_str(&activity.payload, &[key]);
    for candidate in [Some(activity.summary.as_str()), of_payload("title"), of_payload("detail")].into_iter().flatten() {
        let trimmed = str16::trim(candidate);
        if !trimmed.is_empty() && !parts.contains(&trimmed) {
            parts.push(trimmed);
        }
    }
    cap_text(&parts.join("\n")).into_owned()
}

/// A `goal.updated` row the timeline hides (a `progress` tick). It reads "Goal progress" every time, so full-text indexing it
/// only flooded the palette's search; its position is still indexed, as every row's is. A goal row whose payload does not parse is kept
/// searchable, like any other row.
fn is_hidden_goal_row(kind: &str, payload: &Value) -> bool {
    kind == GOAL_ACTIVITY_KIND && parse_goal_updated_payload(payload).is_some_and(|goal_row| is_hidden_goal_change(goal_row.change))
}

/// The head of `text` an FTS row indexes: [`MAX_INDEXED_TEXT_CHARS`] UTF-16 code units, one fewer when the cut would leave the high half of a
/// surrogate pair as the last unit, or the U+FFFD a Rust string holds in the place of a lone half (a pair a chunk boundary split there). A
/// lone surrogate is not text, and a snippet would show it.
fn cap_text(text: &str) -> Cow<'_, str> {
    // No text has more units than bytes.
    if text.len() <= MAX_INDEXED_TEXT_CHARS || str16::len(text) <= MAX_INDEXED_TEXT_CHARS {
        return text.into();
    }
    let last = str16::char_code_at(text, MAX_INDEXED_TEXT_CHARS - 1);
    let splits_pair = last.is_some_and(|last| (0xd800..=0xdbff).contains(&last) || last == 0xfffd);
    str16::slice(text, 0, MAX_INDEXED_TEXT_CHARS as i64 - i64::from(splits_pair))
}

// `threads.inflight`

/// `threads.inflight` read back field by field: the file is a cache another build may have written, so nothing the JSON holds is trusted.
/// `""` is the writer's own "nothing in flight"; anything else must be exactly what `serialize_inflight` writes, inside the cursor it was
/// written with, or it is an error, and the caller drops it whole.
fn parse_inflight(raw: Option<&SqlValue>, cursor: IndexCursor) -> std::result::Result<InflightState, &'static str> {
    let raw = raw.and_then(SqlValue::as_str).ok_or("not text")?;
    let mut state = InflightState::default();
    if raw.is_empty() {
        return Ok(state);
    }
    let value = json::parse(raw).map_err(|_| "not JSON")?;
    let (Some(pending), Some(prompts)) = (json::get_array(&value, &["pending"]), json::get_array(&value, &["prompts"])) else {
        return Err("not an in-flight state");
    };
    for entry in pending {
        let turn = to_inflight_turn(entry, cursor).ok_or("a pending turn does not read back")?;
        if state.pending.last().is_some_and(|previous| turn.started_before < previous.started_before) {
            return Err("pending turns out of order");
        }
        state.pending.push(turn);
    }
    for entry in prompts {
        state.prompts.push(to_inflight_prompt(entry, cursor).ok_or("a prompt does not read back")?);
    }
    Ok(state)
}

fn to_inflight_turn(value: &Value, cursor: IndexCursor) -> Option<InflightTurn> {
    let entry = value.as_object()?;
    Some(InflightTurn {
        started_before: count(entry, "startedBefore")?,
        requested_at: entry.get("requestedAt")?.as_str()?.to_owned(),
        // The fold never records an empty prompt id (`requested_turn`).
        user_message_id: match entry.get("userMessageId") {
            None => None,
            Some(id) => Some(id.as_str().filter(|id| !id.is_empty())?.to_owned()),
        },
        span: to_span(entry.get("span")?, cursor)?,
    })
}

/// A range this index wrote: whole lines, first to last, inside what it had indexed.
fn to_span(value: &Value, cursor: IndexCursor) -> Option<Span> {
    let entry = value.as_object()?;
    let span = Span {
        first_seq: count(entry, "firstSeq")?,
        first_byte: count(entry, "firstByte")?,
        last_seq: count(entry, "lastSeq")?,
        end_byte: count(entry, "endByte")?,
    };
    let whole = span.first_seq >= 1
        && span.first_seq <= span.last_seq
        && span.last_seq <= cursor.last_seq
        && span.first_byte < span.end_byte
        && span.end_byte <= cursor.last_byte;
    whole.then_some(span)
}

fn to_inflight_prompt(value: &Value, cursor: IndexCursor) -> Option<InflightPrompt> {
    let entry = value.as_object()?;
    let prompt = InflightPrompt {
        message_id: entry.get("messageId")?.as_str().filter(|id| !id.is_empty())?.to_owned(),
        seq: count(entry, "seq")?,
        byte_offset: count(entry, "byteOffset")?,
    };
    (prompt.seq >= 1 && prompt.seq <= cursor.last_seq && prompt.byte_offset < cursor.last_byte).then_some(prompt)
}

/// The field when it is a non-negative safe integer.
fn count(entry: &Map<String, Value>, key: &str) -> Option<i64> {
    let number = entry.get(key)?.as_f64()?;
    (number.fract() == 0.0 && (0.0..=num::MAX_SAFE_INTEGER as f64).contains(&number)).then_some(number as i64)
}

fn to_string_or_none(row: &Row, column: &str) -> Option<String> {
    row.text(column).map(str::to_owned)
}

fn to_count(row: &Row, column: &str) -> i64 {
    row.real(column).filter(|number| number.is_finite()).map_or(0, |number| number as i64)
}

#[cfg(test)]
#[path = "indexer_test.rs"]
mod indexer_test;
