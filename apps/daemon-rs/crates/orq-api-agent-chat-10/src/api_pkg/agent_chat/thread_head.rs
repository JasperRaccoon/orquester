//! Port of packages/api/src/agent-chat/thread-head.ts
//!
//! A thread's HEAD: the compact, bounded read of what the daemon's per-call and per-event readers need of a chat (its status,
//! its running and latest turns, its open requests, its goal, its permission and interaction modes, its lineage and, when
//! asked, its last reply) without the retained window's items, turns and checkpoints a whole snapshot carries
//! (`GET agentChatRoutes.threadHead`, the host's `GET /threads/:id/head`).
//!
//! One derivation, [`thread_head_of`], serves every side: the host runs it over its in-memory fold, and the daemon runs it over
//! a whole snapshot when the host predates the route (a handover's old host answers its route-miss 404). So a head reads the
//! same whichever path produced it, and the same as the snapshot it summarises at the same `seq`.

use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::ThreadGoal;
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::InteractionMode;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{PendingRequests, ThreadHead, ThreadItem, ThreadSnapshotPayload, Turn};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The most ids a head looks turns up by, per list ([`ThreadHeadQuery::turn_ids`]): a head request naming more is refused
/// (400 `INVALID_COMMAND`, [`thread_head_query_problem`]), never cut short.
pub const THREAD_HEAD_LOOKUP_MAX: usize = 64;

/// Query of `GET …/head`. On the wire each id list is its ids, each URI-encoded, joined by `,`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ThreadHeadQuery {
    /// Carry the last reply ([`ThreadHeadResponse::last_reply`]), cut at this many code points (clamped to
    /// `[1, THREAD_HEAD_REPLY_MAX_CHARS]`). `None` or 0: no reply.
    pub reply_chars: Option<usize>,
    /// Look these turns up by `turn_id` over the whole window ([`ThreadHeadResponse::matched_turns`]).
    pub turn_ids: Option<Vec<String>>,
    /// Look these turns up by the user message that opened them (`Turn::user_message_id`).
    pub message_ids: Option<Vec<String>>,
}

/// The latest settled turn's answer, as the parent's timeline shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHeadReply {
    pub turn_id: String,
    pub text: String,
    /// `text` was cut at the asked `replyChars`.
    #[serde(default)]
    pub truncated: bool,
    pub completed_at: Option<String>,
}

/// [`ThreadHeadResponse::last_settled_turn`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHeadSettledTurn {
    pub turn: Turn,
    /// Its 1-based number by START ORDER (`started_turns`); `None` when it is no started turn.
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub ordinal: Option<i64>,
}

const fn default_mode() -> InteractionMode {
    InteractionMode::Default
}

fn mode_or_default<'de, D: Deserializer<'de>>(d: D) -> Result<InteractionMode, D::Error> {
    Ok(rt::serde_ext::lenient::<D, Option<InteractionMode>>(d)?.unwrap_or(InteractionMode::Default))
}

/// `GET …/head`. Field names a snapshot also has (`head`, `seq`, `pending`, `goal`) mean the same there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHeadResponse {
    pub head: ThreadHead,
    /// The thread's sequence the head was read at (a snapshot's `seq`): a caller compares two reads by it.
    #[serde(default, with = "rt::serde_ext::int")]
    pub seq: i64,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub pending: PendingRequests,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub goal: Option<ThreadGoal>,
    /// `current_interaction_mode` of the thread.
    #[serde(default = "default_mode", deserialize_with = "mode_or_default")]
    pub interaction_mode: InteractionMode,
    /// How many turns of the retained window started (`started_turns(turns).len()`).
    #[serde(default, with = "rt::serde_ext::int")]
    pub started_turn_count: i64,
    /// The window's newest `THREAD_HEAD_RECENT_TURNS` turns, oldest first.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub recent_turns: Vec<Turn>,
    /// The window's turns older than `recent_turns`: 0 means `recent_turns` is every turn of the window.
    #[serde(default, with = "rt::serde_ext::int")]
    pub older_turn_count: i64,
    /// The active turn, else the latest unsettled one, else the latest (`running_turn_of`); `None` with no turn.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub running_turn: Option<Turn>,
    /// The latest settled turn with an id, and its number.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub last_settled_turn: Option<ThreadHeadSettledTurn>,
    /// Only when `replyChars` asked for it: `Some(None)` when no turn settled yet.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<Option<ThreadHeadReply>>,
    /// Only when `turnIds` or `messageIds` asked: for each id, the window's FIRST turn with that `turn_id` (or
    /// `user_message_id`), in window order, so a search of `matched_turns` by either key finds exactly what one of the whole
    /// window's `turns` finds, and an id it misses is in no turn of the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_turns: Option<Vec<Turn>>,
    /// Host-only (the host's live read; never derived from a snapshot): a context compaction is running, or turns are queued
    /// behind one. A busy account switch is refused while it is (spec 2026-11-14 §3), before anything is stopped. Absent from
    /// an older host and when not compacting.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub compacting: bool,
    /// Host-only: the thread's adapter continues a goal across turns by itself (`AdapterGoalSupport`'s
    /// `continues_across_turns`, Codex), so a Stop pauses an `active` goal (goals §5.6) and a busy account switch must resume
    /// it. Absent from an older host and when not.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub goal_continues_across_turns: bool,
}

/// What [`thread_head_of`] reads, borrowed: a snapshot (`(&snapshot).into()`), or the host's fold with its head-only state
/// applied.
#[derive(Clone, Copy, Debug)]
pub struct ThreadHeadSource<'a> {
    pub head: &'a ThreadHead,
    pub turns: &'a [Turn],
    pub items: &'a [ThreadItem],
    pub pending: &'a PendingRequests,
    pub seq: i64,
    pub goal: Option<&'a ThreadGoal>,
}

impl<'a> From<&'a ThreadSnapshotPayload> for ThreadHeadSource<'a> {
    fn from(snap: &'a ThreadSnapshotPayload) -> Self {
        ThreadHeadSource {
            head: &snap.head,
            turns: &snap.turns,
            items: &snap.items,
            pending: &snap.pending,
            seq: snap.seq,
            goal: snap.goal.as_ref().and_then(Option::as_ref),
        }
    }
}

/// A head query as URL parameters (what [`thread_head_query_of`] reads back).
pub fn thread_head_query_params(_query: &ThreadHeadQuery) -> IndexMap<String, String> {
    todo!()
}

/// A head query from its URL parameters (absent, malformed or empty entries dropped). Lists are read whole: a route checks
/// them with [`thread_head_query_problem`] before serving.
///
/// `param` gives a parameter by its wire name (`replyChars`, `turnIds`, `messageIds`), `None` when it is absent or not one
/// string: `|name| request.query_str(name)`, `|name| params.get(name).cloned()`.
pub fn thread_head_query_of(_param: impl Fn(&str) -> Option<String>) -> ThreadHeadQuery {
    todo!()
}

/// Why a head query cannot be served (an id list past [`THREAD_HEAD_LOOKUP_MAX`]), or `None`.
pub fn thread_head_query_problem(_query: &ThreadHeadQuery) -> Option<String> {
    todo!()
}

/// `?replyChars=` as a head serves it (a string of digits or a number): a positive integer clamped to the cap, else `None`
/// (no reply).
pub fn thread_head_reply_chars(_raw: &Value) -> Option<usize> {
    todo!()
}

/// The head of a thread (see the module comment). Reads messages only of `items`, never an activity. `query`'s TS default is
/// `&ThreadHeadQuery::default()`.
pub fn thread_head_of<'a>(_source: impl Into<ThreadHeadSource<'a>>, _query: &ThreadHeadQuery) -> ThreadHeadResponse {
    todo!()
}

/// The latest turn with a (non-empty) id in a settled state, or `None`: the turn whose answer is the last reply.
pub fn latest_settled_turn(_turns: &[Turn]) -> Option<&Turn> {
    todo!()
}

/// The latest settled turn's answer, as the parent's timeline shows it, cut at `max_chars` code points. On a Claude thread that
/// leaves out the opening paragraph a host before the pre-turn-stream fix wrote a second time at `result`, which an old log
/// keeps: the GUI's rule, from the one implementation (`re_emitted_assistant_copies`), counted over the window. Reads only the
/// source's `head.adapter`, `turns` and `items`.
pub fn last_reply_of<'a>(_source: impl Into<ThreadHeadSource<'a>>, _max_chars: usize) -> Option<ThreadHeadReply> {
    todo!()
}

/// The main agent's answer in a turn: its assistant messages, joined. A message the provider marked as commentary (Codex's
/// `phase`, carried as `message_kind`) is the running "I'll do X next" narration, not the answer, while the turn has one. A
/// turn with none (interrupted, ended on a tool, a Codex goal turn the Stop paused then interrupted) ends on its last
/// commentary, as the GUI's timeline does. A message `skip` names is no part of the turn at all, neither answer nor
/// commentary: a re-emitted copy.
pub fn assistant_text_for_turn(_items: &[ThreadItem], _turn_id: &str, _skip: Option<&IndexSet<String>>) -> String {
    todo!()
}
