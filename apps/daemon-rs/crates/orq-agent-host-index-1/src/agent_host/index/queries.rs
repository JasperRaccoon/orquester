//! Port of apps/daemon/src/agent-host/index/queries.ts
//!
//! Agent host: the thread index's reads: turn lookups, history paging and search (design 2026-09-23 "thread index and lazy boot", §C
//! "History page", "Search"), and the thread's own prompts (the right rail's History).
//!
//! Nothing here trusts a row's shape: the file is a cache another build may have written, so every column is checked before it reaches a
//! caller.
use super::indexer::MAX_INDEXED_TEXT_CHARS;
use super::sqlite::SqliteDatabase;
use super::{
    ActivitySeqBeforeInput, IndexedItemPosition, IndexedPrompt, IndexedPromptsPage, IndexedTurn, LatestSeqs, LatestSeqsQuery, PromptsInput,
    SearchInput, SeqRange, SpanningMessage, TurnsBeforeInput,
};
use ::sqlite::{Row, Statement, params};
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    THREAD_PROMPT_TEXT_MAX_CHARS, THREAD_PROMPTS_DEFAULT_LIMIT, THREAD_PROMPTS_MAX_LIMIT, THREAD_SEARCH_MAX_QUERY_CHARS, THREAD_SEARCH_MAX_RESULTS,
    ThreadMessageRole, ThreadPromptEntry, ThreadSearchHit, ThreadSearchHitKind, recallable_prompt_text,
};
use rt::{Result, json, str16};
use serde::Serialize;
use serde_json::Value;

const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// The column list of every read that answers an [`IndexedTurn`], around the rest of its statement.
macro_rules! select_turn {
    ($rest:literal) => {
        concat!(
            "SELECT turn_id, ordinal, user_message_id, requested_at, started_at, completed_at,
  first_seq, last_seq, first_byte, end_byte FROM turns ",
            $rest
        )
    };
}

/// The index's reads. Each fails on a driver error only.
pub struct ThreadIndexQueries {
    turn_by_ordinal: Statement,
    turn_by_id: Statement,
    turn_by_prompt: Statement,
    revert_seq: Statement,
    keeps_user_message: Statement,
    total_turns: Statement,
    newest_turns: Statement,
    turns_below_ordinal: Statement,
    first_ordinal_from_anchor: Statement,
    item_position: Statement,
    item_position_by_seq: Statement,
    has_items_before: Statement,
    item_seq_back: Statement,
    oldest_item_seq_before: Statement,
    turns_in_seq_range: Statement,
    turn_of_seq: Statement,
    preceding_turn_of_seq: Statement,
    message_first_line: Statement,
    messages_spanning: Statement,
    item_seqs_of: Statement,
    message_seqs_of: Statement,
    item_after: Statement,
    message_after: Statement,
    compacted_after: Statement,
    prompts_before: Statement,
    prompt: Statement,
    turns_opened_by: Statement,
    search_messages: Statement,
    search_activities: Statement,
}

/// Prepares every statement; fails when the file does not fit them.
pub fn create_thread_index_queries(db: &SqliteDatabase) -> Result<ThreadIndexQueries> {
    Ok(ThreadIndexQueries {
        turn_by_ordinal: db.prepare(select_turn!("WHERE thread_id = ? AND ordinal = ? LIMIT 1"))?,
        turn_by_id: db.prepare(select_turn!("WHERE thread_id = ? AND turn_id = ?"))?,
        // Without this index SQLite prefers walking the thread's ordinal index to satisfy ORDER BY, scanning every older turn to find a
        // recent prompt.
        turn_by_prompt: db.prepare(select_turn!(
            "INDEXED BY turns_by_prompt
       WHERE thread_id = ? AND user_message_id = ?
       ORDER BY ordinal LIMIT 1"
        ))?,
        revert_seq: db.prepare("SELECT revert_seq FROM threads WHERE thread_id = ?")?,
        // A user message's row outlives every revert that keeps it, and no other (`drop_reverted_user_messages` in `indexer.rs`).
        keeps_user_message: db.prepare("SELECT 1 AS hit FROM message_docs WHERE thread_id = ? AND message_id = ? AND role = 'user' LIMIT 1")?,
        total_turns: db.prepare("SELECT COUNT(*) AS total FROM turns WHERE thread_id = ?")?,
        newest_turns: db.prepare(select_turn!("WHERE thread_id = ? ORDER BY ordinal DESC LIMIT ?"))?,
        turns_below_ordinal: db.prepare(select_turn!(
            "WHERE thread_id = ? AND ordinal < ?
       ORDER BY ordinal DESC LIMIT ?"
        ))?,
        // A cursor whose own turn is gone (reverted since the page was served): the first turn at or after its anchor, in content order.
        first_ordinal_from_anchor: db.prepare(
            "SELECT MIN(ordinal) AS ordinal FROM turns
       WHERE thread_id = ? AND (requested_at > ? OR (requested_at = ? AND turn_id >= ?))",
        )?,
        item_position: db.prepare("SELECT seq, byte_offset, byte_length FROM items WHERE thread_id = ? AND item_id = ?")?,
        item_position_by_seq: db.prepare("SELECT seq, byte_offset, byte_length FROM items WHERE thread_id = ? AND seq = ? LIMIT 1")?,
        has_items_before: db.prepare("SELECT 1 AS hit FROM items WHERE thread_id = ? AND seq < ? LIMIT 1")?,
        item_seq_back: db.prepare("SELECT seq FROM items WHERE thread_id = ? AND seq < ? ORDER BY seq DESC LIMIT 1 OFFSET ?")?,
        oldest_item_seq_before: db.prepare("SELECT MIN(seq) AS seq FROM items WHERE thread_id = ? AND seq < ?")?,
        turns_in_seq_range: db.prepare(select_turn!(
            "WHERE thread_id = ? AND first_seq < ? AND last_seq >= ?
       ORDER BY ordinal"
        ))?,
        // Start at the newest containing turn through turns_by_first_seq. Sorting every preceding turn by a containment expression scans
        // the whole thread even when its newest turn contains the requested history boundary. The equality seek is forced too: choosing
        // turns_by_ordinal for ORDER BY instead walks every newer turn when reading an older history page.
        turn_of_seq: db.prepare(select_turn!(
            "INDEXED BY turns_by_first_seq
       WHERE thread_id = ? AND first_seq =
         (SELECT MAX(first_seq) FROM turns
          WHERE thread_id = ? AND first_seq <= ? AND last_seq >= ?)
         AND last_seq >= ?
       ORDER BY ordinal DESC
       LIMIT 1"
        ))?,
        // Only a revert leaves a boundary outside all surviving turn ranges.
        preceding_turn_of_seq: db.prepare(select_turn!(
            "INDEXED BY turns_by_first_seq
       WHERE thread_id = ? AND first_seq =
         (SELECT MAX(first_seq) FROM turns WHERE thread_id = ? AND first_seq <= ?)
       ORDER BY ordinal DESC
       LIMIT 1"
        ))?,
        message_first_line: db.prepare(
            "SELECT first_seq AS seq, first_byte AS byte_offset, first_length AS byte_length
       FROM message_docs WHERE thread_id = ? AND first_seq = ? LIMIT 1",
        )?,
        messages_spanning: db.prepare(
            "SELECT message_id, first_seq, first_byte, seq FROM message_docs
       WHERE thread_id = ? AND first_seq < ? AND seq >= ?
       ORDER BY first_seq, message_id",
        )?,
        // One statement for any number of ids: the ids ride as one JSON array.
        item_seqs_of: db.prepare(
            "SELECT item_id AS id, seq FROM items
       WHERE thread_id = ? AND item_id IN (SELECT value FROM json_each(?))",
        )?,
        message_seqs_of: db.prepare(
            "SELECT message_id AS id, seq FROM message_docs
       WHERE thread_id = ? AND message_id IN (SELECT value FROM json_each(?))",
        )?,
        item_after: db.prepare(
            "SELECT seq, byte_offset, byte_length FROM items
       WHERE thread_id = ? AND seq > ? ORDER BY seq LIMIT 1",
        )?,
        message_after: db.prepare(
            "SELECT first_seq AS seq, first_byte AS byte_offset, first_length AS byte_length
       FROM message_docs WHERE thread_id = ? AND first_seq > ? ORDER BY first_seq LIMIT 1",
        )?,
        compacted_after: db.prepare("SELECT 1 AS hit FROM markers WHERE thread_id = ? AND kind = 'compacted' AND seq > ? LIMIT 1")?,
        // The thread's own prompts, newest first: its parent `user` rows walked down the partial index `message_docs_prompts`, no other
        // message's row is touched, each joined to its text by rowid. A LEFT join: a message with no FTS row never had any text, and is
        // walked past like any row the recall rule refuses, so a page's read counts every row it scanned.
        prompts_before: db.prepare(
            "SELECT d.message_id AS message_id, d.first_seq AS first_seq,
              d.turn_id AS turn_id, d.created_at AS created_at, f.text AS text
       FROM message_docs AS d
       LEFT JOIN messages_fts AS f ON f.rowid = d.rowid
       WHERE d.thread_id = ? AND d.role = 'user' AND d.agent_id IS NULL AND d.first_seq < ?
       ORDER BY d.first_seq DESC
       LIMIT ?",
        )?,
        prompt: db.prepare(
            "SELECT d.first_seq AS first_seq, d.first_byte AS first_byte,
              d.first_length AS first_length, d.seq AS seq, f.text AS text
       FROM message_docs AS d
       CROSS JOIN messages_fts AS f ON f.rowid = d.rowid
       WHERE d.thread_id = ? AND d.message_id = ? AND d.role = 'user' AND d.agent_id IS NULL",
        )?,
        // The started turns naming a prompt as theirs (one, but for a log that says otherwise). No ORDER BY: sorting by ordinal here makes
        // SQLite walk `turns_by_ordinal` over the whole thread instead of `turns_by_prompt`.
        turns_opened_by: db.prepare(select_turn!("WHERE thread_id = ? AND user_message_id = ?"))?,
        // A prompt is persisted before the provider mints its turn id, so its own `turn_id` is null; the turn that names it as
        // `user_message_id` is the turn a hit on it must reveal. Use the prompt index for both lookups: satisfying ORDER BY from the ordinal
        // index scans the thread twice for each matching prompt.
        search_messages: db.prepare(
            "SELECT 'message' AS kind, f.thread_id AS thread_id, f.message_id AS id,
              COALESCE(f.turn_id,
                (SELECT p.turn_id FROM turns AS p INDEXED BY turns_by_prompt
                 WHERE p.thread_id = f.thread_id AND p.user_message_id = f.message_id
                 ORDER BY p.ordinal LIMIT 1)) AS turn_id,
              COALESCE(
                (SELECT u.ordinal FROM turns AS u
                 WHERE u.thread_id = f.thread_id AND u.turn_id = f.turn_id),
                (SELECT p.ordinal FROM turns AS p INDEXED BY turns_by_prompt
                 WHERE p.thread_id = f.thread_id AND p.user_message_id = f.message_id
                 ORDER BY p.ordinal LIMIT 1)) AS ordinal,
              f.role AS role, NULL AS activity_kind, f.seq AS seq, f.at AS at,
              snippet(messages_fts, 0, '«', '»', '…', 12) AS snippet,
              bm25(messages_fts) AS score,
              t.project_path AS project_path, t.title AS title
       FROM messages_fts AS f
       JOIN threads AS t ON t.thread_id = f.thread_id
       WHERE messages_fts MATCH ? AND (? IS NULL OR t.project_path = ?)
       ORDER BY score, f.seq DESC
       LIMIT ?",
        )?,
        search_activities: db.prepare(
            "SELECT 'activity' AS kind, f.thread_id AS thread_id, f.activity_id AS id,
              f.turn_id AS turn_id,
              (SELECT u.ordinal FROM turns AS u
               WHERE u.thread_id = f.thread_id AND u.turn_id = f.turn_id) AS ordinal,
              NULL AS role, f.kind AS activity_kind, f.seq AS seq, f.at AS at,
              snippet(activities_fts, 0, '«', '»', '…', 12) AS snippet,
              bm25(activities_fts) AS score,
              t.project_path AS project_path, t.title AS title
       FROM activities_fts AS f
       JOIN threads AS t ON t.thread_id = f.thread_id
       WHERE activities_fts MATCH ? AND (? IS NULL OR t.project_path = ?)
       ORDER BY score, f.seq DESC
       LIMIT ?",
        )?,
    })
}

impl ThreadIndexQueries {
    /// The exclusive upper ordinal of the page below `turn_id`: its own ordinal while the turn is indexed, else the first turn at or after
    /// the content anchor, so a cursor still means "older than this" after a revert or a rebuild, which is why it names content and not a
    /// row (T3's rule).
    fn upper_ordinal(&self, thread_id: &str, anchor_at: &str, turn_id: &str) -> Result<i64> {
        if let Some(own) = self.turn_by_id(thread_id, turn_id)? {
            return Ok(own.ordinal);
        }
        let row = self.first_ordinal_from_anchor.get((thread_id, anchor_at, anchor_at, turn_id))?;
        Ok(row.and_then(|row| row.int("ordinal")).unwrap_or(MAX_SAFE_INTEGER))
    }

    /// [`ThreadIndex::turn_by_ordinal`](super::ThreadIndex::turn_by_ordinal).
    pub fn turn_by_ordinal(&self, thread_id: &str, ordinal: i64) -> Result<Option<IndexedTurn>> {
        if !(1..=MAX_SAFE_INTEGER).contains(&ordinal) {
            return Ok(None);
        }
        Ok(self.turn_by_ordinal.get((thread_id, ordinal))?.as_ref().and_then(to_indexed_turn))
    }
    /// [`ThreadIndex::item_position`](super::ThreadIndex::item_position).
    pub fn item_position(&self, thread_id: &str, item_id: &str) -> Result<Option<IndexedItemPosition>> {
        Ok(self.item_position.get((thread_id, item_id))?.as_ref().and_then(to_item_position))
    }
    /// [`ThreadIndex::item_position_by_seq`](super::ThreadIndex::item_position_by_seq).
    pub fn item_position_by_seq(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedItemPosition>> {
        if !is_count(seq) {
            return Ok(None);
        }
        Ok(self.item_position_by_seq.get((thread_id, seq))?.as_ref().and_then(to_item_position))
    }
    /// [`ThreadIndex::has_items_before`](super::ThreadIndex::has_items_before).
    pub fn has_items_before(&self, thread_id: &str, seq: i64) -> Result<bool> {
        Ok(self.has_items_before.get((thread_id, bound_of(seq)))?.is_some())
    }
    /// [`ThreadIndex::activity_seq_before`](super::ThreadIndex::activity_seq_before): a page `[result, before_seq)` holds `count` of them.
    pub fn activity_seq_before(&self, thread_id: &str, input: ActivitySeqBeforeInput) -> Result<Option<i64>> {
        let before = bound_of(input.before_seq);
        let count = input.count.max(1);
        let back = self.item_seq_back.get((thread_id, before, count - 1))?;
        if let Some(back) = back.and_then(|row| row.int("seq")) {
            return Ok(Some(back));
        }
        Ok(self.oldest_item_seq_before.get((thread_id, before))?.and_then(|row| row.int("seq")))
    }
    /// [`ThreadIndex::turns_in_seq_range`](super::ThreadIndex::turns_in_seq_range).
    pub fn turns_in_seq_range(&self, thread_id: &str, input: SeqRange) -> Result<Vec<IndexedTurn>> {
        let SeqRange { from_seq, to_seq } = input;
        if to_seq <= from_seq {
            return Ok(Vec::new());
        }
        let rows = self.turns_in_seq_range.all((thread_id, bound_of(to_seq), bound_of(from_seq)))?;
        Ok(rows.iter().filter_map(to_indexed_turn).collect())
    }
    /// [`ThreadIndex::turn_of_seq`](super::ThreadIndex::turn_of_seq).
    pub fn turn_of_seq(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedTurn>> {
        let bound = bound_of(seq);
        // A malformed selected row must still be rejected, rather than hidden by a fallback: only a missing SQL row means no turn contains
        // the seq.
        let row = match self.turn_of_seq.get((thread_id, thread_id, bound, bound, bound))? {
            None => self.preceding_turn_of_seq.get((thread_id, thread_id, bound))?,
            containing => containing,
        };
        Ok(row.as_ref().and_then(to_indexed_turn))
    }
    /// [`ThreadIndex::event_position_by_seq`](super::ThreadIndex::event_position_by_seq).
    pub fn event_position_by_seq(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedItemPosition>> {
        if !is_count(seq) {
            return Ok(None);
        }
        if let Some(item) = self.item_position_by_seq.get((thread_id, seq))?.as_ref().and_then(to_item_position) {
            return Ok(Some(item));
        }
        Ok(self.message_first_line.get((thread_id, seq))?.as_ref().and_then(to_item_position))
    }
    /// [`ThreadIndex::messages_spanning`](super::ThreadIndex::messages_spanning).
    pub fn messages_spanning(&self, thread_id: &str, seq: i64) -> Result<Vec<SpanningMessage>> {
        let bound = bound_of(seq);
        let rows = self.messages_spanning.all((thread_id, bound, bound))?;
        Ok(rows.iter().filter_map(to_spanning_message).collect())
    }
    /// [`ThreadIndex::latest_seqs`](super::ThreadIndex::latest_seqs).
    pub fn latest_seqs(&self, thread_id: &str, ids: &LatestSeqsQuery) -> Result<LatestSeqs> {
        let seqs_of = |statement: &Statement, wanted: &[String]| -> Result<IndexMap<String, i64>> {
            let mut seqs = IndexMap::new();
            if wanted.is_empty() {
                return Ok(seqs);
            }
            for row in statement.all((thread_id, json::stringify(wanted)))? {
                if let (Some(id), Some(seq)) = (row.text("id"), count_of(&row, "seq")) {
                    seqs.insert(id.to_owned(), seq);
                }
            }
            Ok(seqs)
        };
        Ok(LatestSeqs {
            activities: seqs_of(&self.item_seqs_of, &ids.activities)?,
            messages: seqs_of(&self.message_seqs_of, &ids.messages)?,
        })
    }
    /// [`ThreadIndex::first_boundary_after`](super::ThreadIndex::first_boundary_after).
    pub fn first_boundary_after(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedItemPosition>> {
        let bound = bound_of(seq);
        let item = self.item_after.get((thread_id, bound))?.as_ref().and_then(to_item_position);
        let message = self.message_after.get((thread_id, bound))?.as_ref().and_then(to_item_position);
        Ok(match (item, message) {
            (Some(item), Some(message)) => Some(if message.seq < item.seq { message } else { item }),
            (item, message) => item.or(message),
        })
    }
    /// [`ThreadIndex::latest_revert_seq`](super::ThreadIndex::latest_revert_seq).
    pub fn latest_revert_seq(&self, thread_id: &str) -> Result<i64> {
        Ok(self.revert_seq.get(thread_id)?.and_then(|row| count_of(&row, "revert_seq")).unwrap_or(0))
    }
    /// [`ThreadIndex::turn_by_id`](super::ThreadIndex::turn_by_id).
    pub fn turn_by_id(&self, thread_id: &str, turn_id: &str) -> Result<Option<IndexedTurn>> {
        Ok(self.turn_by_id.get((thread_id, turn_id))?.as_ref().and_then(to_indexed_turn))
    }
    /// [`ThreadIndex::turn_by_prompt`](super::ThreadIndex::turn_by_prompt).
    pub fn turn_by_prompt(&self, thread_id: &str, message_id: &str) -> Result<Option<IndexedTurn>> {
        if message_id.is_empty() {
            return Ok(None);
        }
        Ok(self.turn_by_prompt.get((thread_id, message_id))?.as_ref().and_then(to_indexed_turn))
    }
    /// [`ThreadIndex::keeps_user_message`](super::ThreadIndex::keeps_user_message): the index wrote its row at its first line, and only a
    /// revert that drops it by the fold's own rule deletes it (`drop_reverted_user_messages` in `indexer.rs`).
    pub fn keeps_user_message(&self, thread_id: &str, message_id: &str) -> Result<bool> {
        if message_id.is_empty() {
            return Ok(false);
        }
        Ok(self.keeps_user_message.get((thread_id, message_id))?.is_some())
    }
    /// [`ThreadIndex::total_turns`](super::ThreadIndex::total_turns).
    pub fn total_turns(&self, thread_id: &str) -> Result<i64> {
        Ok(self.total_turns.get(thread_id)?.and_then(|row| row.int("total")).unwrap_or(0))
    }
    /// [`ThreadIndex::turns_before`](super::ThreadIndex::turns_before).
    ///
    /// Pages walk the ORDINAL order, the log's own order, which is what makes a page's turns one contiguous byte range. The cursor's
    /// `(requested_at, turn_id)` locates the boundary; it orders nothing itself, because two turns replayed in the same millisecond, or a
    /// clock stepped backwards, would otherwise interleave pages.
    pub fn turns_before(&self, thread_id: &str, input: TurnsBeforeInput) -> Result<Vec<IndexedTurn>> {
        let limit = input.limit;
        if limit < 1 {
            return Ok(Vec::new());
        }
        let before = input.before.filter(|before| before.thread_id == thread_id);
        let upper = match (&before, &input.before_turn) {
            (Some(before), _) => Some(self.upper_ordinal(thread_id, &before.before_anchor_at, &before.before_turn_id)?),
            (None, Some(turn)) => Some(self.upper_ordinal(thread_id, &turn.requested_at, &turn.turn_id)?),
            (None, None) => None,
        };
        let rows = match upper {
            None => self.newest_turns.all((thread_id, limit))?,
            Some(upper) => self.turns_below_ordinal.all((thread_id, upper, limit))?,
        };
        Ok(rows.iter().rev().filter_map(to_indexed_turn).collect())
    }
    /// [`ThreadIndex::rewindable`](super::ThreadIndex::rewindable).
    ///
    /// A rewind to `turn` cuts the conversation just before its opening prompt (`target_turn_count = ordinal - 1`), so any SETTLED compaction
    /// after that prompt lies between the cut and now: the provider no longer holds what it would roll back to, and refuses (§5.5). The
    /// window's rule, exactly: "no compacted marker after the message"; an in-flight or failed compaction dropped nothing and withholds
    /// nothing. `markers` holds only the conversation's own markers (`schema.rs` `IndexedMarkerKind`), so a `compacted` row here is what
    /// `is_settled_conversation_compaction` accepts. The history page's turns and the prompt list's entries both ask here.
    pub fn rewindable(&self, thread_id: &str, turn: &IndexedTurn) -> Result<bool> {
        Ok(self.compacted_after.get((thread_id, turn.first_seq))?.is_none())
    }
    /// [`ThreadIndex::search`](super::ThreadIndex::search).
    pub fn search(&self, input: SearchInput) -> Result<Vec<ThreadSearchHit>> {
        let Some(matching) = to_fts_query(&input.q) else {
            return Ok(Vec::new());
        };
        let requested = input.limit.floor();
        let limit = if requested.is_finite() { requested.clamp(1.0, THREAD_SEARCH_MAX_RESULTS as f64) as i64 } else { THREAD_SEARCH_MAX_RESULTS };
        let project = json::non_empty(input.project_path.as_deref());
        let mut rows = Vec::new();
        for statement in [&self.search_messages, &self.search_activities] {
            let found = statement.all(params![matching.as_str(), project, project, limit])?;
            rows.extend(found.iter().filter_map(to_scored_hit));
        }
        // bm25 is "lower is better"; the two tables' scores are close enough to interleave: one ranked list, the best `limit` of both.
        rt::sort::sort_by(&mut rows, |left, right| {
            left.score.partial_cmp(&right.score).unwrap_or(std::cmp::Ordering::Equal).then(right.hit.seq.cmp(&left.hit.seq))
        });
        Ok(rows.into_iter().take(limit as usize).map(|row| row.hit).collect())
    }
    /// [`ThreadIndex::prompts`](super::ThreadIndex::prompts).
    pub fn prompts(&self, thread_id: &str, input: PromptsInput) -> Result<IndexedPromptsPage> {
        self.read_prompts_page(thread_id, input)
    }
    /// [`ThreadIndex::prompt`](super::ThreadIndex::prompt): the prompt's text as the index holds it, judged by the list's own rule. Only an
    /// id `prompts` could have listed answers, never an assistant or a subagent's message, a reverted turn's prompt (its row is gone) or a
    /// row the recall rule refuses.
    pub fn prompt(&self, thread_id: &str, message_id: &str) -> Result<Option<IndexedPrompt>> {
        if message_id.is_empty() {
            return Ok(None);
        }
        let Some(row) = self.prompt.get((thread_id, message_id))? else {
            return Ok(None);
        };
        Ok(to_indexed_prompt(message_id, &row))
    }
}

fn to_indexed_prompt(message_id: &str, row: &Row) -> Option<IndexedPrompt> {
    let copy = row.text("text")?;
    let line = IndexedItemPosition {
        seq: count_of(row, "first_seq")?,
        byte_offset: count_of(row, "first_byte")?,
        byte_length: count_of(row, "first_length")?,
    };
    let last_seq = count_of(row, "seq")?;
    let text = recallable_prompt_text(copy)?;
    if line.byte_length == 0 {
        return None;
    }
    Some(IndexedPrompt {
        message_id: message_id.to_owned(),
        text,
        // `cap_text` keeps MAX_INDEXED_TEXT_CHARS units, or one fewer rather than split a surrogate pair: a copy that long may be a head.
        cut: str16::len(copy) >= MAX_INDEXED_TEXT_CHARS - 1,
        line,
        last_seq,
    })
}

// The thread's prompts

/// A parent `user` message as the index holds it, before the recall rule judges it.
struct PromptCandidate {
    message_id: String,
    /// The seq of its first line: where it sits in the conversation.
    seq: i64,
    /// The index's copy of its text.
    text: String,
    /// The turn the message itself names; a steer's is the turn it steered.
    turn_id: Option<String>,
    created_at: String,
}

/// Rows one page may walk before it stops and hands back a cursor instead, the bound on a page's synchronous work: a Claude thread resumed
/// from its transcript can hold thousands of `<task-notification>` rows between two prompts, and every row walked is one FTS row read.
const PROMPTS_SCAN_BUDGET: i64 = 2_000;

/// Rows one read takes at the least, whatever the page's `limit`.
const PROMPTS_MIN_BATCH: i64 = 256;

impl ThreadIndexQueries {
    /// One page of the thread's own prompts, newest first: `limit` of the candidates `recallable_prompt_text` accepts, strictly older than
    /// the `before` cursor. Rows the rule refuses (a provider-internal row, the verbatim `/compact`, an Implement, an image-only message)
    /// never cost the page a slot: the walk goes on down the thread, `max(limit + 1, PROMPTS_MIN_BATCH)` rows a read, until the page is full
    /// plus ONE prompt, whose existence is what `before` says, or until the thread is exhausted (`before` null), or until
    /// [`PROMPTS_SCAN_BUDGET`] rows have been walked: then the page stops where it is, however few prompts it holds (none, even), with
    /// `before` at the last row it walked, and the next page goes on from there. A malformed or foreign cursor reads as none: a first page,
    /// as the history cursor does.
    ///
    /// `turn_ordinal` and `rewindable` belong to the turn a prompt OPENED (the started turn naming it as its prompt, `/revert`'s count, and
    /// the history page's rule); a steer, or a prompt no started turn claims yet, has neither. Its `turn_id` is then the turn the message
    /// itself names: the one a steer steered, null for a prompt still waiting for its turn.
    fn read_prompts_page(&self, thread_id: &str, input: PromptsInput) -> Result<IndexedPromptsPage> {
        let limit = clamp_prompts_limit(input.limit);
        let cursor = json::non_empty(input.before.as_deref()).and_then(|before| decode_prompts_cursor(before, thread_id));
        let mut bound = cursor.unwrap_or(MAX_SAFE_INTEGER);
        let mut accepted: Vec<(PromptCandidate, String)> = Vec::new();
        let full = |accepted: &[(PromptCandidate, String)]| accepted.len() as i64 > limit;
        let batch = (limit + 1).max(PROMPTS_MIN_BATCH);
        let budget = PROMPTS_SCAN_BUDGET.max(batch);
        let mut scanned = 0;
        // Why the walk stopped short of a full page plus one: the thread ran out (nothing older), or the budget did (more may be older).
        let mut exhausted = false;
        while !full(&accepted) {
            if scanned >= budget {
                break;
            }
            let count = batch.min(budget - scanned);
            let rows = self.prompts_before.all((thread_id, bound_of(bound), count))?;
            let read = rows.len() as i64;
            scanned += read;
            let mut moved = false;
            for row in rows.iter().filter_map(to_prompt_candidate) {
                // Newest first and below the bound, by the statement's contract; a row that would not move the bound down could only walk in
                // a circle.
                if row.seq >= bound {
                    continue;
                }
                bound = row.seq;
                moved = true;
                let Some(text) = recallable_prompt_text(&row.text) else {
                    continue;
                };
                accepted.push((row, text));
                if full(&accepted) {
                    break;
                }
            }
            // Counted in rows READ, placed or not: a short read is the end.
            if read < count || !moved {
                exhausted = true;
                break;
            }
        }
        let more = full(&accepted);
        accepted.truncate(limit as usize);
        let before = match accepted.last() {
            Some((oldest, _)) if more => Some(encode_prompts_cursor(thread_id, oldest.seq)),
            // Out of budget: the next page starts below the last row walked.
            _ if !exhausted && bound < MAX_SAFE_INTEGER => Some(encode_prompts_cursor(thread_id, bound)),
            _ => None,
        };
        let prompts = accepted.into_iter().map(|(candidate, text)| self.prompt_entry(thread_id, candidate, &text)).collect::<Result<_>>()?;
        Ok(IndexedPromptsPage { prompts, before })
    }

    /// The started turn the message opened (the first, if several name it, as search reveals it), or `None`.
    fn turn_opened_by(&self, thread_id: &str, message_id: &str) -> Result<Option<IndexedTurn>> {
        let rows = self.turns_opened_by.all((thread_id, message_id))?;
        Ok(rows.iter().filter_map(to_indexed_turn).reduce(|first, turn| if turn.ordinal < first.ordinal { turn } else { first }))
    }

    fn prompt_entry(&self, thread_id: &str, candidate: PromptCandidate, text: &str) -> Result<ThreadPromptEntry> {
        let opened = self.turn_opened_by(thread_id, &candidate.message_id)?;
        let shown = head_of(text, THREAD_PROMPT_TEXT_MAX_CHARS);
        Ok(ThreadPromptEntry {
            message_id: candidate.message_id,
            turn_ordinal: opened.as_ref().map(|turn| turn.ordinal),
            rewindable: opened.as_ref().map(|turn| self.rewindable(thread_id, turn)).transpose()?,
            turn_id: opened.map(|turn| turn.turn_id).or(candidate.turn_id),
            truncated: shown.len() < text.len(),
            text: shown.to_owned(),
            created_at: candidate.created_at,
            seq: candidate.seq,
        })
    }
}

/// `limit` clamped to `[1, THREAD_PROMPTS_MAX_LIMIT]`; anything not a finite number is the default.
fn clamp_prompts_limit(limit: f64) -> i64 {
    let requested = limit.floor();
    if requested.is_finite() { requested.clamp(1.0, THREAD_PROMPTS_MAX_LIMIT as f64) as i64 } else { THREAD_PROMPTS_DEFAULT_LIMIT }
}

/// The first `max` UTF-16 units of `text`, one fewer when the cut would leave the high half of a surrogate pair as the last unit
/// (`cap_text`'s rule).
fn head_of(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, char) in text.char_indices() {
        units += char.len_utf16();
        if units > max {
            return &text[..at];
        }
    }
    text
}

/// The prompt list's cursor, opaque on the wire: `base64url(JSON {t, s})`, unpadded: the thread, and the seq of the oldest prompt the
/// previous page held; the next page is what lies strictly below it. A log seq never moves (the log is append-only; a rebuilt index derives
/// the same seq from it), so the cursor survives an index rebuild and a revert, as the history cursor does.
fn encode_prompts_cursor(thread_id: &str, before_seq: i64) -> String {
    #[derive(Serialize)]
    struct Wire<'a> {
        t: &'a str,
        s: i64,
    }
    rt::base64::encode_url(json::stringify(&Wire { t: thread_id, s: before_seq }))
}

/// The seq a cursor pages below, or `None` when it is not one of ours for `thread_id`: the caller then serves a first page. Never fails:
/// the input is a query parameter. Fields beyond `{t, s}` are ignored, so a later build can add one.
fn decode_prompts_cursor(encoded: &str, thread_id: &str) -> Option<i64> {
    // `Buffer` skips characters outside the alphabet rather than refusing them, and a length of `4n + 1` is never a whole byte count.
    if !rt::re!(r"^[A-Za-z0-9_-]*$").test(encoded) || encoded.len() % 4 == 1 {
        return None;
    }
    let text = String::from_utf8(rt::base64::decode(encoded)).ok()?;
    // `TextDecoder` drops one leading byte order mark.
    let value = json::parse(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()?;
    let record = value.as_object()?;
    if record.get("t").and_then(Value::as_str) != Some(thread_id) {
        return None;
    }
    json::int(record.get("s")?).filter(|seq| (1..=MAX_SAFE_INTEGER).contains(seq))
}

fn to_prompt_candidate(row: &Row) -> Option<PromptCandidate> {
    let message_id = row.text("message_id");
    Some(PromptCandidate {
        seq: count_of(row, "first_seq")?,
        // A row whose text or id does not read back (a message that never had text has no FTS row at all) is still walked past, its seq
        // moving the page on, but the recall rule refuses the empty text.
        text: message_id.and_then(|_| row.text("text")).unwrap_or_default().to_owned(),
        message_id: message_id.unwrap_or_default().to_owned(),
        turn_id: row.text("turn_id").map(str::to_owned),
        created_at: row.text("created_at").unwrap_or_default().to_owned(),
    })
}

// The query language

/// `q` as an FTS5 query that can never be a syntax error: clamped to [`THREAD_SEARCH_MAX_QUERY_CHARS`] code points, split on whitespace,
/// every token quoted as a phrase (an inner `"` doubled), joined by spaces: an implicit AND. So `NEAR`, `OR`, `*`, `-` and `:` are matched
/// as text, never parsed. `None` when nothing searchable is left.
fn to_fts_query(q: &str) -> Option<String> {
    let clamped: String = q.chars().take(THREAD_SEARCH_MAX_QUERY_CHARS).collect();
    let tokens = clamped.split(str16::is_whitespace).filter(|token| !token.is_empty());
    let quoted: Vec<String> = tokens.map(|token| format!("\"{}\"", token.replace('"', "\"\""))).collect();
    if quoted.is_empty() { None } else { Some(quoted.join(" ")) }
}

// Rows

struct ScoredHit {
    score: f64,
    hit: ThreadSearchHit,
}

fn to_scored_hit(row: &Row) -> Option<ScoredHit> {
    let owned = |name: &str| row.text(name).map(str::to_owned);
    let kind = if row.text("kind") == Some("activity") { ThreadSearchHitKind::Activity } else { ThreadSearchHitKind::Message };
    Some(ScoredHit {
        score: row.real("score").unwrap_or(0.0),
        hit: ThreadSearchHit {
            thread_id: owned("thread_id")?,
            project_path: owned("project_path").unwrap_or_default(),
            title: owned("title").unwrap_or_default(),
            turn_id: owned("turn_id"),
            ordinal: row.int("ordinal"),
            kind,
            id: owned("id")?,
            role: row.text("role").filter(|_| kind == ThreadSearchHitKind::Message).and_then(|role| match role {
                "user" => Some(ThreadMessageRole::User),
                "assistant" => Some(ThreadMessageRole::Assistant),
                "reasoning" => Some(ThreadMessageRole::Reasoning),
                _ => None,
            }),
            activity_kind: owned("activity_kind").filter(|_| kind == ThreadSearchHitKind::Activity),
            snippet: owned("snippet").unwrap_or_default(),
            at: owned("at").unwrap_or_default(),
            seq: row.int("seq")?,
        },
    })
}

fn to_spanning_message(row: &Row) -> Option<SpanningMessage> {
    Some(SpanningMessage {
        message_id: row.text("message_id")?.to_owned(),
        first_seq: count_of(row, "first_seq")?,
        first_byte: count_of(row, "first_byte")?,
        last_seq: count_of(row, "seq")?,
    })
}

fn to_item_position(row: &Row) -> Option<IndexedItemPosition> {
    let position = IndexedItemPosition {
        seq: count_of(row, "seq")?,
        byte_offset: count_of(row, "byte_offset")?,
        byte_length: count_of(row, "byte_length")?,
    };
    (position.byte_length != 0).then_some(position)
}

/// A seq bound SQLite compares as a number: `i64::MAX`/`i64::MIN` (a caller's "no bound", TS's infinities) becomes the largest or smallest
/// safe integer.
fn bound_of(seq: i64) -> i64 {
    seq.clamp(-MAX_SAFE_INTEGER, MAX_SAFE_INTEGER)
}

fn to_indexed_turn(row: &Row) -> Option<IndexedTurn> {
    Some(IndexedTurn {
        turn_id: row.text("turn_id")?.to_owned(),
        ordinal: count_of(row, "ordinal")?,
        user_message_id: row.text("user_message_id").map(str::to_owned),
        requested_at: row.text("requested_at")?.to_owned(),
        started_at: row.text("started_at").map(str::to_owned),
        completed_at: row.text("completed_at").map(str::to_owned),
        first_seq: count_of(row, "first_seq")?,
        last_seq: count_of(row, "last_seq")?,
        first_byte: count_of(row, "first_byte")?,
        end_byte: count_of(row, "end_byte")?,
    })
}

fn is_count(value: i64) -> bool {
    (0..=MAX_SAFE_INTEGER).contains(&value)
}

/// The column's value when it is a non-negative safe integer.
fn count_of(row: &Row, name: &str) -> Option<i64> {
    row.int(name).filter(|value| is_count(*value))
}

#[cfg(test)]
#[path = "queries_test.rs"]
mod queries_test;
