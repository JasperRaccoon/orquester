//! Port of packages/api/src/agent-chat/lineage.ts
//!
//! Thread lineage (spec 2026-10-14 §6): a chat thread forked from another one's message, or delegated by another thread,
//! remembers its parent. One spelling shared by the daemon (the tab record, the routes, the MCP), the host
//! (`thread.created`, the head) and the UI.
//!
//! Additive everywhere it is persisted: a record without lineage is a thread with no parent, and a lineage that does not
//! read is dropped, never the record that carries it. Read a persisted one with [`parse_thread_lineage`], never serde.
//!
//! The request bodies here are for the callers that write them: the services check a received one as raw JSON, field by field.

use super::thread::{CausedBy, lenient_int, lenient_int_opt};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{InteractionMode, ModelSelection};
use rt::serde_ext::lenient;
use rt::{json, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::{Deref, DerefMut};

rt::string_enum! {
    /// How a child thread came to be: forked from the parent, delegated a task by it, or `opened` by it, a chat another
    /// chat opened through `create_session` without `delegate` (unified MCP design 2026-10-15 §4.1, D-15). An older build
    /// reads `opened` as no lineage (the record survives).
    pub enum ThreadLineageRelation {
        Fork = "fork",
        Delegate = "delegate",
        Opened = "opened",
    }
}

pub const THREAD_LINEAGE_RELATIONS: &[ThreadLineageRelation] = ThreadLineageRelation::ALL;

/// Where in the parent a fork was taken: the message it was forked from, and that message's turn.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadForkPoint {
    pub message_id: String,
    pub turn_id: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadForkPoint);

/// A thread's parent, and how it came from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadLineage {
    /// The parent's thread id: equal to its chat session (tab) id.
    pub parent_thread_id: String,
    pub relation: ThreadLineageRelation,
    /// Set for a fork taken from a message; absent for a delegate and a fork of the whole thread.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ThreadForkPoint>,
    /// When the child was created.
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    /// How many agent links lie between the top-level thread and this one, this one's own included: every AGENT-CREATED
    /// `delegate` or `opened` link counts (§5.6, §13 c); a fork carries its parent's, and a link the user or an external
    /// client made adds nothing. A top-level thread's delegate: 1. Stamped by the daemon at creation, so closing a thread
    /// in the middle never resets it: the agent-depth cap (2) reads it. Absent on records written before it.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub delegation_depth: Option<i64>,
    /// A chat tool created this child (`create_session`, `delegate`, `fork_session` from a chat caller; §13 c): only such
    /// children are the parent agent's own, counted by the open children cap and the only ones it may stop, rewind,
    /// compact, close or reconfigure. On the wire `true` or absent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub agent_created: bool,
    /// This thread inherits workflow ownership (§5.4): its creator was owned by a workflow, or itself carried this marker.
    /// Stamped by the DAEMON at creation from the creator's tab (never from a request body), so the trait survives the
    /// creator's tab closing. Its absence proves nothing (older records fall back to the walk). `true` or absent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub workflow_owned: bool,
    /// A fork CONTINUED in another agent or account: the adapter the parent ran on at the fork (`claude`, `codex`, …),
    /// absent for an ordinary fork. The child is still a `fork`, but its conversation was handed over as a budgeted
    /// transcript.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub source_agent: Option<String>,
    /// With `source_agent`: the parent's model slug at the fork, when known.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub source_model: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadLineage);

impl ThreadLineage {
    /// `{ parentThreadId, relation, createdAt }`, everything optional absent.
    pub fn new(parent_thread_id: impl Into<String>, relation: ThreadLineageRelation, created_at: impl Into<String>) -> Self {
        ThreadLineage {
            parent_thread_id: parent_thread_id.into(),
            relation,
            forked_from: None,
            created_at: created_at.into(),
            delegation_depth: None,
            agent_created: false,
            workflow_owned: false,
            source_agent: None,
            source_model: None,
            origin: rt::Origin::new(),
        }
    }
}

/// The deepest delegation depth a lineage may record (well past any cap).
pub const MAX_LINEAGE_DELEGATION_DEPTH: i64 = 64;

/// The longest id a lineage field may carry (UTF-16 units). Thread ids are UUIDs; message ids are host-minted.
const MAX_LINEAGE_ID_CHARS: usize = 200;

fn lineage_id(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    (str16::len(value) <= MAX_LINEAGE_ID_CHARS && !str16::trim(value).is_empty()).then(|| value.to_owned())
}

/// Read a lineage field-wise and tolerantly: `None` for anything that is not one (absent, a newer shape, a hand edit), and
/// a `forkedFrom` that does not read is dropped on its own. For TS's `undefined` pass `Value::Null`: the same answer.
pub fn parse_thread_lineage(value: &Value) -> Option<ThreadLineage> {
    let record = value.as_object()?;
    let parent_thread_id = lineage_id(record.get("parentThreadId"))?;
    let relation = ThreadLineageRelation::from_name(record.get("relation")?.as_str()?)?;
    let created_at = record.get("createdAt").and_then(Value::as_str).unwrap_or_default().to_owned();
    let forked_from = json::record(record.get("forkedFrom")).and_then(|point| {
        Some(ThreadForkPoint { message_id: lineage_id(point.get("messageId"))?, turn_id: lineage_id(point.get("turnId"))?, origin: rt::Origin::new() })
    });
    let source_agent = lineage_id(record.get("sourceAgent")).filter(|agent| str16::len(agent) <= 64);
    let source_model = source_agent.as_ref().and_then(|_| lineage_id(record.get("sourceModel")));
    let delegation_depth =
        record.get("delegationDepth").and_then(json::int).filter(|depth| (0..=MAX_LINEAGE_DELEGATION_DEPTH).contains(depth));
    Some(ThreadLineage {
        parent_thread_id,
        relation,
        forked_from,
        created_at,
        delegation_depth,
        agent_created: record.get("agentCreated") == Some(&Value::Bool(true)),
        workflow_owned: record.get("workflowOwned") == Some(&Value::Bool(true)),
        source_agent,
        source_model,
        origin: rt::Origin::new(),
    })
}

// --- Fork ---

rt::string_enum! {
    /// How a fork's conversation was carried over.
    pub enum ThreadForkStrategy {
        /// The provider's own fork (Claude `forkSession`, Codex `thread/fork`, OpenCode `POST /session/:id/fork`); the
        /// child resumes it and its timeline replays the inherited history.
        Native = "native",
        /// The provider has no fork (Grok), or the fork CONTINUES in another agent or account: a fresh session, handed the
        /// conversation so far as a transcript together with the child's first message.
        Transcript = "transcript",
        /// Nothing preceded the fork point: a fresh session with the lineage alone.
        Empty = "empty",
        /// Turns preceded the fork point, but neither the provider could fork them nor does the host still hold any of
        /// their words: a fresh session, and its first row says so.
        Unavailable = "unavailable",
        ..Unknown
    }
}

rt::string_enum! {
    /// [`ThreadForkTarget::role`]: whose message the fork was taken from.
    pub enum ThreadForkRole {
        User = "user",
        Assistant = "assistant",
    }
}

/// Which part of the parent a fork keeps, by message (§6). Providers fork at turn boundaries, so the cut is the message's
/// TURN: an assistant message keeps every turn through its own; a user message keeps every turn before its own (the
/// client offers its text as the fork's draft). No message: the latest settled turn and everything before it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadForkTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// With `message_id`: the message's turn and author as the CLIENT saw them, used only when the host's retained window
    /// no longer holds the message; the host's own fold wins whenever it has it. Without one: the cut by turn alone,
    /// through that turn, or before it for `role: "user"` (the MCP's `throughTurn`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ThreadForkRole>,
}

/// `POST /api/sessions/:id/fork`. `extends ThreadForkTarget`: derefs to it, and is one flat JSON object.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionRequest {
    #[serde(flatten)]
    pub target: ThreadForkTarget,
    /// The fork's tab title. Defaults to the parent's title with " (fork)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Idempotency key (≤ 200 characters). The same key on the same parent is the same fork: a repeat, in flight or after
    /// it landed, across a daemon restart too, answers the tab the first created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    /// Mark the fork agent-created ([`ThreadLineage::agent_created`], §13 c). PRINCIPAL-GATED: honoured only when the
    /// request's server-stamped principal is an agent whose `threadId` is the forked chat; ignored from any other caller,
    /// socket callers included. `true` or absent.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub agent_created: bool,
    /// The fork's Agent Profile (spec 2026-10-18 §5.5). `None`: the parent's. `Some(None)`: Global. An id: that profile,
    /// prepared for the parent's agent and account.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
    /// An unattended fork (an MCP tool's): its profile must apply or the fork FAILS, now and at every later agent start,
    /// never falling back to Global. A fork of an unattended chat is unattended too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    /// "Continue in another agent": the registry id of the agent the fork runs on. Absent, or the parent's own agent: an
    /// ordinary fork. Another agent's fork is never native: the conversation is handed over as a budgeted transcript with
    /// the fork's first message, and `lineage.sourceAgent` records the parent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
    /// The managed account the fork runs under (`"system"` for the host identity). Absent: the parent's for the same
    /// agent, the agent's default account for another. A same-agent fork under ANOTHER account is a continuation too: a
    /// provider's resume identity stays in the home that created it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// The fork's model and options. Absent: the parent's (same agent). REQUIRED for another agent. A same-agent fork with
    /// another model still forks natively, and runs on this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
}

impl Deref for ForkSessionRequest {
    type Target = ThreadForkTarget;
    fn deref(&self) -> &ThreadForkTarget {
        &self.target
    }
}

impl DerefMut for ForkSessionRequest {
    fn deref_mut(&mut self) -> &mut ThreadForkTarget {
        &mut self.target
    }
}

fn title_or_chat(title: &str) -> &str {
    json::non_empty(Some(str16::trim(title))).unwrap_or("Chat")
}

/// The fork tab's default title.
pub fn fork_title(parent_title: &str) -> String {
    let base = title_or_chat(parent_title);
    if base.ends_with("(fork)") { base.to_owned() } else { format!("{base} (fork)") }
}

/// A continuation's default title: the parent's, the new agent named: "Fix login (in Codex)".
pub fn continuation_title(parent_title: &str, agent_label: &str) -> String {
    let base = rt::re!(r" \((?:fork|in [^()]+)\)$").replace(title_or_chat(parent_title), "");
    format!("{base} (in {agent_label})")
}

// --- Merge back ---

/// `POST /api/sessions/:id/merge-back`: sent by (or on behalf of) the CHILD.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBackRequest {
    /// What to send the parent. Absent: the child's final assistant reply (the last settled turn's). Trimmed; must leave
    /// room for the header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Idempotency key, the merge's id: 1 to 180 characters, no `:` (refused with INVALID_COMMAND otherwise, never
    /// replaced). A repeat with the same id is the same merge: answered from the queue, or by the parent's receipt. Its
    /// first `/turn` goes out under this id; a retry of a QUEUED merge after the parent refused it goes out as `<id>:<n>`,
    /// a new command, since the host replays a recorded rejection for an id it has seen. So a merge sent at once and
    /// refused at once cannot be sent again under the same id. The one refusal that is retried is the host's deadline
    /// (`is_deadline_refusal`): a merge it meets is queued and tried again after a delay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    /// The mode the parent's turn runs in: `Plan` when the merge comes from a turn that is planning, so a planning fork
    /// never starts editing work in its parent. Absent: `Default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    /// The exchange of the parent turn this merge causes (§8.4). SOCKET-TRUSTED: honoured from any unix-socket /
    /// in-process caller and stripped by the remote transport, like `TurnCommandBody.causedBy`; the GUI's and external
    /// clients' merges start no exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<CausedBy>,
}

rt::string_enum! {
    /// [`MergeBackResponse::delivery`].
    pub enum MergeBackDelivery {
        /// The parent took the message now.
        Sent = "sent",
        /// The parent is busy; it gets the message once idle.
        Queued = "queued",
    }
}

/// The answer to a merge back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBackResponse {
    pub parent_session_id: String,
    pub delivery: MergeBackDelivery,
    /// The merge's id (= the `/turn` commandId it is delivered with).
    pub merge_id: String,
    /// The parent's sequence after a `sent` delivery.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
}

rt::string_enum! {
    /// [`PendingMergeBack::kind`].
    pub enum PendingMergeBackKind {
        Merge = "merge",
        Reply = "reply",
        Message = "message",
    }
}

rt::string_enum! {
    /// [`PendingMergeBack::state`].
    #[derive(Default)]
    pub enum PendingMergeBackState {
        #[default]
        Queued = "queued",
        Failed = "failed",
    }
}

/// One merge the parent has not taken yet: `queued`, waiting for the parent to accept delivery (or for the host to
/// restart); `failed`, refused by the parent (`error` says why): it stays here, delivered again only by the user
/// (`deliver`) or dropped by them (`discard`), never silently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PendingMergeBack {
    /// What the queued turn is (§8.3): a fork's `merge` (absent reads as `merge`), a `reply` another chat's turn produced
    /// for this one, or a `message` sent with `reply: "wait" | "notify"` that awaits delivery. For `reply` and `message`,
    /// `child_session_id` is the other chat (the one that replied / sent) and `parent_session_id` the one that receives it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub kind: Option<PendingMergeBackKind>,
    #[serde(default, deserialize_with = "lenient")]
    pub merge_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub parent_session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub child_session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub queued_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub state: PendingMergeBackState,
    /// The result as the parent will read it, cut to [`MERGE_PREVIEW_CHARS`].
    #[serde(default, deserialize_with = "lenient")]
    pub preview: String,
    /// Refused deliveries so far.
    #[serde(default, deserialize_with = "lenient_int")]
    pub attempts: i64,
    /// The last refusal, in the parent's words.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// With `state: "failed"`: not refused but held, a reply that waited for this chat when it was stopped. Only the user's
    /// Deliver now posts it (or Discard drops it). `true` or absent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub held: bool,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(PendingMergeBack);

/// How much of a pending merge's text the lineage views show (UTF-16 units).
pub const MERGE_PREVIEW_CHARS: usize = 200;

rt::string_enum! {
    /// [`MergeBackActionRequest::action`].
    pub enum MergeBackAction {
        /// Send it now, whatever the parent is doing: an ordinary `/turn`, so a running turn is steered as any message sent
        /// then would be, and a refused one is retried from scratch.
        Deliver = "deliver",
        /// Drop it.
        Discard = "discard",
    }
}

/// `POST …/merge-back/:mergeId`: act on a pending merge, from the fork or its parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBackActionRequest {
    pub action: MergeBackAction,
}

rt::string_enum! {
    /// [`MergeBackActionResponse::outcome`].
    pub enum MergeBackActionOutcome {
        Sent = "sent",
        Discarded = "discarded",
    }
}

/// The answer to a [`MergeBackActionRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBackActionResponse {
    pub merge_id: String,
    pub outcome: MergeBackActionOutcome,
    /// The parent's sequence after a `sent`.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
}

const fn merge_back_explanation(relation: ThreadLineageRelation) -> &'static str {
    match relation {
        ThreadLineageRelation::Fork => "This conversation was forked earlier; what the fork concluded follows.",
        ThreadLineageRelation::Delegate => "A task delegated from this conversation finished; its result follows.",
        ThreadLineageRelation::Opened => "A chat opened from this conversation sent back its result; it follows.",
    }
}

const fn header_label(relation: ThreadLineageRelation) -> &'static str {
    match relation {
        ThreadLineageRelation::Fork => "fork",
        ThreadLineageRelation::Delegate => "delegated task",
        ThreadLineageRelation::Opened => "opened chat",
    }
}

/// Quote a title for the header: one line, `"` and `\` escaped.
fn quote_title(title: &str) -> String {
    let one_line = rt::re!(r"\s+", "g").replace(title, " ");
    let one_line = str16::slice(str16::trim(&one_line), 0, 200);
    let one_line = if one_line.is_empty() { "Untitled" } else { &*one_line };
    one_line.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The parent's message for a merge back: a header naming the child, one sentence the model reads as context, then the
/// result. Plain text on purpose: every provider reads it as an ordinary user turn, and the UI recognises it
/// ([`parse_merge_back_message`]) to show a "From a fork" chip.
pub fn build_merge_back_message(child_title: &str, relation: ThreadLineageRelation, text: &str) -> String {
    format!(
        "[Merged back from {} \"{}\"]\n{}\n\n{}",
        header_label(relation),
        quote_title(child_title),
        merge_back_explanation(relation),
        str16::trim(text)
    )
}

/// The characters [`build_merge_back_message`] adds around `text`, at most (UTF-16 units).
pub const MERGE_BACK_OVERHEAD_CHARS: usize = 512;

/// A merge-back message read back: who it came from and the result alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedMergeBackMessage {
    pub relation: ThreadLineageRelation,
    pub child_title: String,
    pub body: String,
}

/// The inverse of [`build_merge_back_message`], or `None` for any other text.
pub fn parse_merge_back_message(text: &str) -> Option<ParsedMergeBackMessage> {
    if !text.starts_with("[Merged back from ") {
        return None;
    }
    let (header, mut rest) = text.split_once('\n').unwrap_or((text, ""));
    let found =
        rt::re!(r#"^\[Merged back from (fork|delegated task|opened chat) "((?:[^"\\\n]|\\.)*)"\]$"#).exec(header)?;
    let relation = match found.str(1) {
        "delegated task" => ThreadLineageRelation::Delegate,
        "opened chat" => ThreadLineageRelation::Opened,
        _ => ThreadLineageRelation::Fork,
    };
    let child_title = rt::re!(r"\\(.)", "g").replace(found.str(2), "$1");
    if let Some(after) = rest.strip_prefix(merge_back_explanation(relation)) {
        rest = after;
    }
    Some(ParsedMergeBackMessage { relation, child_title, body: rest.trim_start_matches('\n').to_owned() })
}
