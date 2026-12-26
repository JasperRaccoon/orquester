//! Port of apps/daemon/src/agent-host/index/queries.ts
//!
//! Agent host: the thread index's reads: turn lookups, history paging and search (design 2026-09-23 "thread index and lazy boot", §C
//! "History page", "Search"), and the thread's own prompts (the right rail's History).
//!
//! Nothing here trusts a row's shape: the file is a cache another build may have written, so every column is checked before it reaches a
//! caller.
use super::sqlite::SqliteDatabase;
use super::{
    ActivitySeqBeforeInput, IndexedItemPosition, IndexedPrompt, IndexedPromptsPage, IndexedTurn, LatestSeqs, LatestSeqsQuery, PromptsInput,
    SearchInput, SeqRange, SpanningMessage, TurnsBeforeInput,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSearchHit;
use rt::Result;

/// The index's reads. Its prepared statements sit beside `db`. Each fails on a driver error only.
pub struct ThreadIndexQueries {
    db: SqliteDatabase,
}

/// Prepares every statement; fails when the file does not fit them.
pub fn create_thread_index_queries(db: &SqliteDatabase) -> Result<ThreadIndexQueries> {
    todo!()
}

impl ThreadIndexQueries {
    /// [`ThreadIndex::turn_by_ordinal`](super::ThreadIndex::turn_by_ordinal).
    pub fn turn_by_ordinal(&self, thread_id: &str, ordinal: i64) -> Result<Option<IndexedTurn>> {
        todo!()
    }
    /// [`ThreadIndex::item_position`](super::ThreadIndex::item_position).
    pub fn item_position(&self, thread_id: &str, item_id: &str) -> Result<Option<IndexedItemPosition>> {
        todo!()
    }
    /// [`ThreadIndex::item_position_by_seq`](super::ThreadIndex::item_position_by_seq).
    pub fn item_position_by_seq(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedItemPosition>> {
        todo!()
    }
    /// [`ThreadIndex::has_items_before`](super::ThreadIndex::has_items_before).
    pub fn has_items_before(&self, thread_id: &str, seq: i64) -> Result<bool> {
        todo!()
    }
    /// [`ThreadIndex::activity_seq_before`](super::ThreadIndex::activity_seq_before).
    pub fn activity_seq_before(&self, thread_id: &str, input: ActivitySeqBeforeInput) -> Result<Option<i64>> {
        todo!()
    }
    /// [`ThreadIndex::turns_in_seq_range`](super::ThreadIndex::turns_in_seq_range).
    pub fn turns_in_seq_range(&self, thread_id: &str, input: SeqRange) -> Result<Vec<IndexedTurn>> {
        todo!()
    }
    /// [`ThreadIndex::turn_of_seq`](super::ThreadIndex::turn_of_seq).
    pub fn turn_of_seq(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedTurn>> {
        todo!()
    }
    /// [`ThreadIndex::event_position_by_seq`](super::ThreadIndex::event_position_by_seq).
    pub fn event_position_by_seq(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedItemPosition>> {
        todo!()
    }
    /// [`ThreadIndex::messages_spanning`](super::ThreadIndex::messages_spanning).
    pub fn messages_spanning(&self, thread_id: &str, seq: i64) -> Result<Vec<SpanningMessage>> {
        todo!()
    }
    /// [`ThreadIndex::latest_seqs`](super::ThreadIndex::latest_seqs).
    pub fn latest_seqs(&self, thread_id: &str, ids: &LatestSeqsQuery) -> Result<LatestSeqs> {
        todo!()
    }
    /// [`ThreadIndex::first_boundary_after`](super::ThreadIndex::first_boundary_after).
    pub fn first_boundary_after(&self, thread_id: &str, seq: i64) -> Result<Option<IndexedItemPosition>> {
        todo!()
    }
    /// [`ThreadIndex::latest_revert_seq`](super::ThreadIndex::latest_revert_seq).
    pub fn latest_revert_seq(&self, thread_id: &str) -> Result<i64> {
        todo!()
    }
    /// [`ThreadIndex::turn_by_id`](super::ThreadIndex::turn_by_id).
    pub fn turn_by_id(&self, thread_id: &str, turn_id: &str) -> Result<Option<IndexedTurn>> {
        todo!()
    }
    /// [`ThreadIndex::turn_by_prompt`](super::ThreadIndex::turn_by_prompt).
    pub fn turn_by_prompt(&self, thread_id: &str, message_id: &str) -> Result<Option<IndexedTurn>> {
        todo!()
    }
    /// [`ThreadIndex::keeps_user_message`](super::ThreadIndex::keeps_user_message).
    pub fn keeps_user_message(&self, thread_id: &str, message_id: &str) -> Result<bool> {
        todo!()
    }
    /// [`ThreadIndex::total_turns`](super::ThreadIndex::total_turns).
    pub fn total_turns(&self, thread_id: &str) -> Result<i64> {
        todo!()
    }
    /// [`ThreadIndex::turns_before`](super::ThreadIndex::turns_before).
    pub fn turns_before(&self, thread_id: &str, input: TurnsBeforeInput) -> Result<Vec<IndexedTurn>> {
        todo!()
    }
    /// [`ThreadIndex::rewindable`](super::ThreadIndex::rewindable).
    pub fn rewindable(&self, thread_id: &str, turn: &IndexedTurn) -> Result<bool> {
        todo!()
    }
    /// [`ThreadIndex::search`](super::ThreadIndex::search).
    pub fn search(&self, input: SearchInput) -> Result<Vec<ThreadSearchHit>> {
        todo!()
    }
    /// [`ThreadIndex::prompts`](super::ThreadIndex::prompts).
    pub fn prompts(&self, thread_id: &str, input: PromptsInput) -> Result<IndexedPromptsPage> {
        todo!()
    }
    /// [`ThreadIndex::prompt`](super::ThreadIndex::prompt).
    pub fn prompt(&self, thread_id: &str, message_id: &str) -> Result<Option<IndexedPrompt>> {
        todo!()
    }
}
