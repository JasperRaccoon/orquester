//! Port of apps/daemon/src/agent-host/adapters/claude/rollback.ts
//!
//! Claude adapter: conversation rollback (spec §4.5 "Rollback is a native fork with a hard failure mode", §5.5).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts:146-225` (`isClaudeHumanTurnStart`,
//! `remapClaudeForkTurnBoundaries`) and `:5306-5486` (the rollback itself).
//!
//! The pure half lives here so the alignment rules, the part that must never guess, are unit-tested without a CLI.
//!
//! A fork **rewrites every uuid**, and `get_session_messages` then rebuilds the parentUuid chain, so system notices and compaction metadata can
//! change the raw length without dropping retained turns. Retained conversation messages are therefore aligned **from the truncated end**, and
//! every one of them must match on **deep-equal body and role**: matching roles alone once mistook a restored steering message for a retained
//! turn start. Any mismatch, any missing boundary, or a compaction in between is a **hard error** telling the user to start a new thread:
//! refuse rather than guess.
//!
//! The cut itself is named by turn ID when the host supplies one ([`plan_claude_rollback_by_id`]): a count over the host's turns and a count
//! over this adapter's boundaries are counts of different lists (a resumed transcript has history turns no cursor recorded, a compaction writes
//! rows that look like turn starts), and a count-based cut then lands on the wrong turn without refusing (fixtures/claude README observation
//! 21).
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeTurnBoundary;
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderThreadTurnSnapshot;
use rt::Result;
use rt::json::Value;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Map;

rt::string_enum! {
    /// [`ClaudeHistoryMessage`]'s `type`. A spelling TS would let through is kept, and is neither a turn start nor conversation.
    pub enum ClaudeHistoryMessageType { User = "user", Assistant = "assistant", System = "system", ..Other }
}

/// The `SessionMessage` shape this module needs, read structurally: TS only casts the SDK's rows, so what else a row carries stays in `extra`
/// and goes on with it into a `ThreadSnapshot`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClaudeHistoryMessage {
    pub r#type: ClaudeHistoryMessageType,
    #[serde(default)]
    pub uuid: String,
    /// The API message, `{ role, content }`. A null that is there is `Some(Null)`.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub message: Option<Value>,
    /// `Some(None)` is `null`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<Option<String>>,
    #[serde(rename = "isMeta", default, skip_serializing_if = "Option::is_none")]
    pub is_meta: Option<bool>,
    /// The CLI's summary of a compaction: a `user` row nobody typed.
    #[serde(rename = "isCompactSummary", default, skip_serializing_if = "Option::is_none")]
    pub is_compact_summary: Option<bool>,
    /// Every other field of the row (`session_id`, `timestamp`, …).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ClaudeHistoryMessage {
    /// `{ type, uuid, message }`.
    pub fn new(r#type: ClaudeHistoryMessageType, uuid: impl Into<String>, message: Option<Value>) -> Self {
        Self { r#type, uuid: uuid.into(), message, parent_tool_use_id: None, is_meta: None, is_compact_summary: None, extra: Map::new() }
    }
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// The refusal of a cut the history cannot place.
pub const ROLLBACK_BOUNDARY_UNAVAILABLE: &str =
    "The exact Claude turn boundary is unavailable, possibly after compaction or recovery of older history. Start a new thread instead.";
/// The refusal of a fork whose retained turns do not match.
pub const ROLLBACK_FORK_MISALIGNED: &str = "Claude fork history did not preserve the retained turn boundaries. Start a new thread instead.";
const ROLLBACK_HISTORY_UNAVAILABLE: &str = "Claude session history is unavailable.";
/// The refusal of a cut before a later compaction.
pub const ROLLBACK_COMPACTED: &str = "This conversation was compacted after that turn, so Claude no longer holds the messages the rewind would restore. Start a new thread instead.";
/// The refusal of a session with no native id.
pub const ROLLBACK_SESSION_UNAVAILABLE: &str = "Claude session id is unavailable.";

/// Only human prompts begin a turn. Tool results are user-role messages too, and so are the CLI's synthetic notices, so neither may be counted.
pub fn is_claude_human_turn_start(message: &ClaudeHistoryMessage) -> bool {
    todo!()
}

/// Group a native transcript into turns, the way `ThreadSnapshot` wants them: a turn opens at each human prompt and runs to the next one, and
/// everything before the first prompt (the CLI's own preamble) is dropped. The items are the rows as JSON.
///
/// The turn's id is the human row's uuid, which for a session this adapter started IS our own turn id (every `SDKUserMessage` is stamped with
/// it, §4.5), so a projected turn and a live one agree.
pub fn group_claude_history_turns(messages: &[ClaudeHistoryMessage]) -> Vec<ProviderThreadTurnSnapshot> {
    todo!()
}

/// Re-align the retained turn boundaries onto the fork's rewritten uuids. `first_removed` indexes `messages`. `None` when the fork did not
/// preserve them: the caller turns that into a hard refusal. A `None` element comes back only where no conversation was retained at all.
pub fn remap_claude_fork_turn_boundaries(
    messages: &[ClaudeHistoryMessage],
    fork_messages: &[ClaudeHistoryMessage],
    first_removed: usize,
    retained_boundaries: &[Option<String>],
) -> Option<Vec<Option<String>>> {
    todo!()
}

/// [`plan_claude_rollback`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackPlan {
    /// Number of turns kept.
    pub retained_count: usize,
    /// The boundaries kept, before any fork remap.
    pub retained_boundaries: Vec<Option<String>>,
    /// The uuid to fork at: the last retained chain entry. `None` means everything is removed and the caller starts a fresh session instead.
    pub rollback_at: Option<String>,
    /// Index of the first removed message in the raw history. `None` (TS's -1) only when everything is removed and the history does not hold
    /// the first boundary; never with a `rollback_at`.
    pub first_removed: Option<usize>,
}

/// [`plan_claude_rollback`]'s argument.
#[derive(Clone, Copy, Debug)]
pub struct PlanClaudeRollbackInput<'a> {
    pub messages: &'a [ClaudeHistoryMessage],
    pub boundaries: &'a [Option<String>],
    pub num_turns: i64,
}

/// Decide what a rollback of `num_turns` removes, from the persisted boundaries and the native history. Fails with the exact §4.5 refusal when
/// the boundary cannot be established.
pub fn plan_claude_rollback(input: PlanClaudeRollbackInput<'_>) -> Result<RollbackPlan> {
    todo!()
}

/// A turn boundary the native history can place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedClaudeTurnBoundary {
    pub turn_id: String,
    pub uuid: String,
    /// Index of `uuid` in the raw history.
    pub index: usize,
}

/// Every turn boundary the native history can place, in transcript order.
///
/// Two sources, merged:
///
/// - the pairs this adapter recorded (`ClaudeNormalizer::turn_boundaries`, carried across restarts by the cursor), kept only while the
///   transcript still holds their uuid: a pair whose uuid is gone is stale and names nothing;
/// - an identity pair for every human turn start that no recorded pair already maps. Those are the turns of a resumed transcript that no cursor
///   ever saw: a projected history turn's id IS its uuid ([`group_claude_history_turns`]), so this is what makes one rewindable.
///
/// A recorded pair beats the identity reading of its uuid because the uuid may be a fork's: a rewind rewrites every uuid, and only the pair
/// still says which of our turns that turn start is.
pub fn merge_claude_turn_boundaries(messages: &[ClaudeHistoryMessage], known: &[ClaudeTurnBoundary]) -> Vec<PlacedClaudeTurnBoundary> {
    todo!()
}

/// [`plan_claude_rollback_by_id`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeRollbackByIdPlan {
    /// Every boundary the history could place, in transcript order.
    pub boundaries: Vec<PlacedClaudeTurnBoundary>,
    /// The boundaries kept: every one before the cut. Remapped onto the fork.
    pub retained: Vec<PlacedClaudeTurnBoundary>,
    /// The boundaries the cut removes: the target and every one after it.
    pub dropped: Vec<PlacedClaudeTurnBoundary>,
    /// The uuid to fork at: the entry just before the target's turn start. `None` means nothing of the conversation survives and the caller
    /// starts a fresh session instead (§4.5's full rollback).
    pub rollback_at: Option<String>,
    /// Index of the first removed message, the target's turn start, in the raw history.
    pub first_removed: usize,
}

/// [`plan_claude_rollback_by_id`]'s argument.
#[derive(Clone, Copy, Debug)]
pub struct PlanClaudeRollbackByIdInput<'a> {
    pub messages: &'a [ClaudeHistoryMessage],
    /// The pairs the session recorded (`ClaudeNormalizer::turn_boundaries`).
    pub boundaries: &'a [ClaudeTurnBoundary],
    /// `RollbackTarget::first_removed_turn_id`: the first turn that goes.
    pub first_removed_turn_id: &'a str,
    /// `ClaudeNormalizer::preserved_message_uuids`; `None` = no compaction seen.
    pub preserved_uuids: Option<&'a [String]>,
}

/// Decide what a rewind to BEFORE `first_removed_turn_id` removes, by id: the id is resolved to exactly one turn start in the native history
/// through [`merge_claude_turn_boundaries`], and the cut lands there whatever any count says. Fails with the exact §4.5 refusal when it cannot:
/// an id the history cannot place (or places twice) is [`ROLLBACK_BOUNDARY_UNAVAILABLE`], an anchor a later compaction dropped is
/// [`ROLLBACK_COMPACTED`], both before any fork exists, so a doomed rewind leaves no orphan session on disk.
pub fn plan_claude_rollback_by_id(input: PlanClaudeRollbackByIdInput<'_>) -> Result<ClaudeRollbackByIdPlan> {
    todo!()
}

/// [`is_anchor_reachable_after_compaction`]'s argument.
#[derive(Clone, Copy, Debug, Default)]
pub struct AnchorReachableInput<'a> {
    pub anchor_uuid: &'a str,
    pub preserved_uuids: Option<&'a [String]>,
    /// The transcript, to place the anchor relative to the last compaction summary.
    pub messages: Option<&'a [ClaudeHistoryMessage]>,
}

/// A compaction between the anchor and now makes a rollback unreachable: the CLI no longer holds the messages the rewind would restore (§4.5
/// "or a compaction in between", fixtures/claude README observation 17).
///
/// Decided by POSITION in the transcript whenever it is at hand: the CLI writes its summary as a `user` row flagged `isCompactSummary`, and
/// everything from that row onwards is the context the session runs on, so an anchor at or after the LAST summary is reachable whatever
/// `preserved_messages.all_uuids` says: that list names the pre-compaction rows that were kept, never the rows written afterwards, and reading
/// it as the whole set of reachable anchors made every rewind after a live `/compact` refuse with "compacted". An anchor before the last
/// summary is reachable only when that list preserves it; with no list at all (a session resumed after the compaction, whose boundary frame
/// this process never saw) it is refused rather than guessed. Without a transcript, or on a transcript whose summary is not flagged, the list
/// alone decides.
pub fn is_anchor_reachable_after_compaction(input: AnchorReachableInput<'_>) -> bool {
    todo!()
}
