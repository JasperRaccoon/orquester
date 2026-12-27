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
use orq_api_agent_chat_4::api_pkg::agent_chat::interaction_mode::{current_interaction_mode, running_turn_of};
use orq_api_agent_chat_4::api_pkg::agent_chat::re_emitted::{re_emitted_assistant_copies, repairs_re_emitted_assistant_copies};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    PendingRequests, ThreadHead, ThreadItem, ThreadMessageItem, ThreadMessageKind, ThreadMessageRole, ThreadSnapshotPayload, Turn,
};
use orq_api_agent_chat_9::api_pkg::agent_chat::turns::started_turns;
use rt::serde_ext::{lenient, lenient_vec};
use rt::{json, num, uri};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::rc::Rc;

/// The newest turns a head carries ([`ThreadHeadResponse::recent_turns`]).
const THREAD_HEAD_RECENT_TURNS: usize = 16;

/// The most code points of the last reply a head carries, whatever `replyChars` asks.
const THREAD_HEAD_REPLY_MAX_CHARS: usize = 64_000;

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
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    /// `text` was cut at the asked `replyChars`.
    #[serde(default, deserialize_with = "lenient")]
    pub truncated: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: Option<String>,
}

/// [`ThreadHeadResponse::last_settled_turn`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHeadSettledTurn {
    pub turn: Turn,
    /// Its 1-based number by START ORDER (`started_turns`); `None` when it is no started turn.
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub ordinal: Option<i64>,
}

// A head read over the wire is the answer of a host of another version, which TS casts: an odd field reads as its default and
// never loses the whole head.

/// [`lenient`] for a count: also reads `1.0`; any other shape is `None`.
fn lenient_int_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(json::int(&Value::deserialize(d)?))
}

/// [`lenient_int_opt`] for a required count: any other shape is 0.
fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(lenient_int_opt(d)?.unwrap_or_default())
}

/// `x?: T | null`: absent is `None`, null `Some(None)`; a value of the wrong shape is absent.
fn lenient_nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(json::from_value(Value::deserialize(d)?).ok())
}

const fn default_mode() -> InteractionMode {
    InteractionMode::Default
}

fn mode_or_default<'de, D: Deserializer<'de>>(d: D) -> Result<InteractionMode, D::Error> {
    Ok(lenient::<D, Option<InteractionMode>>(d)?.unwrap_or(InteractionMode::Default))
}

/// `GET …/head`. Field names a snapshot also has (`head`, `seq`, `pending`, `goal`) mean the same there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHeadResponse {
    pub head: ThreadHead,
    /// The thread's sequence the head was read at (a snapshot's `seq`): a caller compares two reads by it.
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub pending: PendingRequests,
    #[serde(default, deserialize_with = "lenient")]
    pub goal: Option<ThreadGoal>,
    /// `current_interaction_mode` of the thread.
    #[serde(default = "default_mode", deserialize_with = "mode_or_default")]
    pub interaction_mode: InteractionMode,
    /// How many turns of the retained window started (`started_turns(turns).len()`).
    #[serde(default, deserialize_with = "lenient_int")]
    pub started_turn_count: i64,
    /// The window's newest `THREAD_HEAD_RECENT_TURNS` turns, oldest first.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub recent_turns: Vec<Turn>,
    /// The window's turns older than `recent_turns`: 0 means `recent_turns` is every turn of the window.
    #[serde(default, deserialize_with = "lenient_int")]
    pub older_turn_count: i64,
    /// The active turn, else the latest unsettled one, else the latest (`running_turn_of`); `None` with no turn.
    #[serde(default, deserialize_with = "lenient")]
    pub running_turn: Option<Turn>,
    /// The latest settled turn with an id, and its number.
    #[serde(default, deserialize_with = "lenient")]
    pub last_settled_turn: Option<ThreadHeadSettledTurn>,
    /// Only when `replyChars` asked for it: `Some(None)` when no turn settled yet.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<Option<ThreadHeadReply>>,
    /// Only when `turnIds` or `messageIds` asked: for each id, the window's FIRST turn with that `turn_id` (or
    /// `user_message_id`), in window order, so a search of `matched_turns` by either key finds exactly what one of the whole
    /// window's `turns` finds, and an id it misses is in no turn of the window.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub matched_turns: Option<Vec<Turn>>,
    /// Host-only (the host's live read; never derived from a snapshot): a context compaction is running, or turns are queued
    /// behind one. A busy account switch is refused while it is (spec 2026-11-14 §3), before anything is stopped. Absent from
    /// an older host and when not compacting.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub compacting: bool,
    /// Host-only: the thread's adapter continues a goal across turns by itself (`AdapterGoalSupport`'s
    /// `continues_across_turns`, Codex), so a Stop pauses an `active` goal (goals §5.6) and a busy account switch must resume
    /// it. Absent from an older host and when not.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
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
pub fn thread_head_query_params(query: &ThreadHeadQuery) -> IndexMap<String, String> {
    let mut params = IndexMap::new();
    if let Some(reply_chars) = query.reply_chars {
        params.insert("replyChars".to_owned(), reply_chars.to_string());
    }
    for (name, ids) in [("turnIds", asked(&query.turn_ids)), ("messageIds", asked(&query.message_ids))] {
        if !ids.is_empty() {
            params.insert(name.to_owned(), ids.iter().map(|id| uri::encode_uri_component(id)).collect::<Vec<_>>().join(","));
        }
    }
    params
}

/// An id list of a query, empty when it is absent.
fn asked(ids: &Option<Vec<String>>) -> &[String] {
    ids.as_deref().unwrap_or_default()
}

/// A head query from its URL parameters (absent, malformed or empty entries dropped). Lists are read whole: a route checks
/// them with [`thread_head_query_problem`] before serving.
///
/// `param` gives a parameter by its wire name (`replyChars`, `turnIds`, `messageIds`), `None` when it is absent or not one
/// string: `|name| request.query_str(name)`, `|name| params.get(name).cloned()`.
pub fn thread_head_query_of(param: impl Fn(&str) -> Option<String>) -> ThreadHeadQuery {
    let ids = |name: &str| Some(id_list(param(name).as_deref())).filter(|ids| !ids.is_empty());
    ThreadHeadQuery {
        reply_chars: param("replyChars").and_then(|raw| thread_head_reply_chars(&Value::String(raw))),
        turn_ids: ids("turnIds"),
        message_ids: ids("messageIds"),
    }
}

/// The ids of a wire list; an empty one and a malformed escape name no id.
fn id_list(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default().split(',').filter_map(|part| uri::decode_uri_component(part).ok()).filter(|id| !id.is_empty()).collect()
}

/// Why a head query cannot be served (an id list past [`THREAD_HEAD_LOOKUP_MAX`]), or `None`.
pub fn thread_head_query_problem(query: &ThreadHeadQuery) -> Option<String> {
    [("turnIds", asked(&query.turn_ids)), ("messageIds", asked(&query.message_ids))]
        .into_iter()
        .find(|(_, ids)| ids.len() > THREAD_HEAD_LOOKUP_MAX)
        .map(|(name, ids)| format!("{name} names {} ids; a head looks up at most {THREAD_HEAD_LOOKUP_MAX}.", ids.len()))
}

/// `?replyChars=` as a head serves it (a string of digits or a number): a positive integer clamped to the cap, else `None`
/// (no reply).
pub fn thread_head_reply_chars(raw: &Value) -> Option<usize> {
    let value = match raw {
        Value::String(raw) if rt::re!(r"^\d+$").test(raw) => num::number(raw),
        Value::Number(raw) => raw.as_f64()?,
        _ => return None,
    };
    clamped_reply_chars(usize::try_from(num::safe_int(value)?).ok()?)
}

/// [`thread_head_reply_chars`] of a whole number.
fn clamped_reply_chars(value: usize) -> Option<usize> {
    (value >= 1).then(|| value.min(THREAD_HEAD_REPLY_MAX_CHARS))
}

/// The head of a thread (see the module comment). Reads messages only of `items`, never an activity. `query`'s TS default is
/// `&ThreadHeadQuery::default()`.
pub fn thread_head_of<'a>(source: impl Into<ThreadHeadSource<'a>>, query: &ThreadHeadQuery) -> ThreadHeadResponse {
    let source: ThreadHeadSource<'a> = source.into();
    let turns = source.turns;
    let active_turn_id = source.head.session.active_turn_id.as_deref();
    let started = started_turns(turns);
    // Any turn id, an empty one too, as `work_report` and the reply router pick it (`latest_settled_turn` is the timeline's
    // reply rule, which also passes over an empty id).
    let settled = turns.iter().rev().find(|turn| turn.turn_id.is_some() && turn.state.is_settled());
    let recent_turns = &turns[turns.len().saturating_sub(THREAD_HEAD_RECENT_TURNS)..];
    ThreadHeadResponse {
        head: source.head.clone(),
        seq: source.seq,
        pending: source.pending.clone(),
        goal: source.goal.cloned(),
        interaction_mode: current_interaction_mode(active_turn_id, turns, source.items),
        started_turn_count: started.len() as i64,
        recent_turns: recent_turns.to_vec(),
        older_turn_count: (turns.len() - recent_turns.len()) as i64,
        running_turn: running_turn_of(active_turn_id, turns).cloned(),
        last_settled_turn: settled.map(|settled| ThreadHeadSettledTurn {
            turn: settled.clone(),
            ordinal: started.iter().position(|turn| Some(turn.turn_id) == settled.turn_id.as_deref()).map(|index| index as i64 + 1),
        }),
        last_reply: query.reply_chars.and_then(clamped_reply_chars).map(|reply_chars| last_reply_of(source, reply_chars)),
        matched_turns: (!asked(&query.turn_ids).is_empty() || !asked(&query.message_ids).is_empty()).then(|| matched_turns(turns, query)),
        compacting: false,
        goal_continues_across_turns: false,
    }
}

/// [`ThreadHeadResponse::matched_turns`]: each id's first turn of the window, in window order.
fn matched_turns(turns: &[Turn], query: &ThreadHeadQuery) -> Vec<Turn> {
    let by_turn = asked(&query.turn_ids).iter().filter_map(|id| turns.iter().position(|turn| turn.turn_id.as_ref() == Some(id)));
    let by_message = asked(&query.message_ids).iter().filter_map(|id| turns.iter().position(|turn| turn.user_message_id.as_ref() == Some(id)));
    let picked: BTreeSet<usize> = by_turn.chain(by_message).collect();
    picked.into_iter().map(|index| turns[index].clone()).collect()
}

/// The latest turn with a (non-empty) id in a settled state, or `None`: the turn whose answer is the last reply.
pub fn latest_settled_turn(turns: &[Turn]) -> Option<&Turn> {
    turns.iter().rev().find(|turn| json::non_empty(turn.turn_id.as_deref()).is_some() && turn.state.is_settled())
}

/// The latest settled turn's answer, as the parent's timeline shows it, cut at `max_chars` code points. On a Claude thread that
/// leaves out the opening paragraph a host before the pre-turn-stream fix wrote a second time at `result`, which an old log
/// keeps: the GUI's rule, from the one implementation (`re_emitted_assistant_copies`), counted over the window. Reads only the
/// source's `head.adapter`, `turns` and `items`.
pub fn last_reply_of<'a>(source: impl Into<ThreadHeadSource<'a>>, max_chars: usize) -> Option<ThreadHeadReply> {
    let source: ThreadHeadSource<'a> = source.into();
    let turn = latest_settled_turn(source.turns)?;
    let turn_id = turn.turn_id.as_deref()?;
    let copies = repairs_re_emitted_assistant_copies(Some(source.head.adapter.as_str())).then(|| re_emitted_assistant_copies(source.items, None));
    let (text, truncated) = cap_code_points(assistant_text_for_turn(source.items, turn_id, copies.as_ref()), max_chars);
    Some(ThreadHeadReply { turn_id: turn_id.to_owned(), text, truncated, completed_at: turn.completed_at.clone() })
}

/// The main agent's answer in a turn: its assistant messages, joined. A message the provider marked as commentary (Codex's
/// `phase`, carried as `message_kind`) is the running "I'll do X next" narration, not the answer, while the turn has one. A
/// turn with none (interrupted, ended on a tool, a Codex goal turn the Stop paused then interrupted) ends on its last
/// commentary, as the GUI's timeline does. A message `skip` names is no part of the turn at all, neither answer nor
/// commentary: a re-emitted copy.
pub fn assistant_text_for_turn(items: &[ThreadItem], turn_id: &str, skip: Option<&IndexSet<String>>) -> String {
    let own: Vec<&ThreadMessageItem> = items
        .iter()
        .filter_map(|item| ThreadItem::as_message(item).map(Rc::as_ref))
        .filter(|item| {
            item.role == ThreadMessageRole::Assistant
                && item.turn_id.as_deref() == Some(turn_id)
                && json::non_empty(item.agent_id.as_deref()).is_none()
                && !skip.is_some_and(|skip| skip.contains(&item.id))
        })
        .collect();
    let commentary = |item: &ThreadMessageItem| item.message_kind == Some(ThreadMessageKind::Commentary);
    let answer: Vec<&str> = own.iter().filter(|item| !commentary(item)).map(|item| item.text.as_str()).filter(|text| !text.is_empty()).collect();
    if !answer.is_empty() {
        return answer.join("\n\n");
    }
    own.iter().rev().find(|item| commentary(item)).map(|item| item.text.clone()).unwrap_or_default()
}

/// `text` in at most `max_chars` code points, and whether it was cut: the MCP's `cap_text` rule, so a reply cut here and cut
/// again there by a smaller cap reads as one cut by the smaller cap alone.
fn cap_code_points(mut text: String, max_chars: usize) -> (String, bool) {
    let Some((end, _)) = text.char_indices().nth(max_chars) else {
        return (text, false);
    };
    text.truncate(end);
    (text, true)
}

#[cfg(test)]
#[path = "thread_head_test.rs"]
mod thread_head_test;
