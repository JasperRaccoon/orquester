//! Port of packages/api/src/agent-chat/domain-events.ts
//!
//! The persisted domain event union, from T3 Code (MIT): `packages/contracts/src/orchestration.ts`
//! (`OrchestrationEventType` + payloads), narrowed to the fourteen types this design persists.
//!
//! **Two event layers, not one.** `events.ndjson` holds these *domain* events, past-tense facts about the thread, not the
//! adapter runtime union (`runtime_events`). Ingestion is a separate hop, so a provider capability can change
//! without changing the persisted shape.
//!
//! **Rollback boundary.** Rolling the deploy back rolls back code, never `<appdir>/daemon/agent/threads/`. Every shape
//! here therefore has to stay decodable by the build before it: add optional fields, never required ones, and never
//! repurpose a name.
//!
//! Shape in Rust: a [`DomainEvent`] is its envelope ([`DomainEventBase`], reached by deref: `event.seq`) plus a
//! [`DomainEventBody`], the `type`/`payload` union; match on `event.body`. TS's `Extract<DomainEvent, { type:
//! "thread.message-sent" }>` is [`ThreadMessageSentEvent`], a borrowed view: `event.as_message_sent()`. An event type this
//! build does not know, or a payload it cannot read, is [`DomainEventBody::Unknown`]: it decodes, advances `seq`, is relayed
//! as it was read, and the fold ignores it.
//!
//! TS only casts a payload, so a missing or odd field never loses the event: an optional one reads as absent, a required one
//! as empty, 0, `false` or the value of its enum that promises least. What must read is `thread.created`'s `adapter` and a
//! `runtimeMode` (as on `ThreadHead`), and the `session` and `activity` objects.

use super::thread_tools::parse_caused_by;
use indexmap::IndexMap;
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::{ApprovalDecision, TurnTokenUsage};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{
    AccountHomeKind, AgentAdapterId, AttachmentRef, ComposerContextRecord, InteractionMode, ModelSelection, RuntimeMode,
};
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::{ThreadLineage, parse_thread_lineage};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    CausedBy, CheckpointFile, CheckpointStatus, ThreadActivityItem, ThreadMessageKind, ThreadMessageRole, ThreadMessageSentBy, ThreadReasoningKind,
    ThreadSessionState, TurnState,
};
use rt::serde_ext::{lenient, lenient_vec};
use serde::de::{DeserializeOwned, Deserializer};
use serde::ser::{SerializeStruct, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::LazyLock;

/// `x?: T[]`: entries of the wrong shape are dropped, anything that is no array is absent.
fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(list) => Some(list.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect()),
        _ => None,
    })
}

/// [`lenient`] for a count: also reads `1.0`; any other shape is 0.
fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(rt::json::int(&Value::deserialize(d)?).unwrap_or_default())
}

/// A required field of an enum without a default of its own: the value of a missing one, and the reader that takes it for a
/// spelling this build does not know.
macro_rules! lenient_enum {
    ($fallback:ident, $read:ident: $name:ident::$variant:ident) => {
        const fn $fallback() -> $name {
            $name::$variant
        }
        fn $read<'de, D: Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
            Ok(lenient::<D, Option<$name>>(d)?.unwrap_or($name::$variant))
        }
    };
}
lenient_enum! { system_home, read_home: AccountHomeKind::System }
lenient_enum! { default_mode, read_interaction_mode: InteractionMode::Default }
lenient_enum! { cancel, read_decision: ApprovalDecision::Cancel }

fn read_lineage<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ThreadLineage>, D::Error> {
    Ok(parse_thread_lineage(&Value::deserialize(d)?))
}

fn read_caused_by<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CausedBy>, D::Error> {
    Ok(parse_caused_by(&Value::deserialize(d)?))
}

// --- Envelope ---

/// Provider-shaped identifiers that must not leak into payloads but are needed to correlate a domain event with the frame
/// that caused it.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct DomainEventMetadata {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub provider_turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub provider_item_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub adapter_key: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub ingested_at: Option<String>,
    /// What the object it was read from has beside these fields (the stored envelope's schema passes it through).
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(DomainEventMetadata);

/// The envelope every domain event carries.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DomainEventBase {
    /// Per-thread monotonic sequence. There is no global ordering.
    pub seq: i64,
    pub event_id: String,
    pub thread_id: String,
    pub occurred_at: String,
    /// The client-minted idempotency key, or `None` for a host-originated event.
    pub command_id: Option<String>,
    pub causation_event_id: Option<String>,
    pub metadata: DomainEventMetadata,
    /// Of the whole event but its payload's and metadata's insides, which have their own.
    pub origin: rt::Origin,
}

/// The keys of an event as its log line's schema gives them back.
pub static LOGGED_EVENT: LazyLock<rt::Origin> = LazyLock::new(|| {
    rt::Origin::ordered(&["seq", "eventId", "threadId", "type", "payload", "occurredAt", "commandId", "causationEventId", "metadata"])
});

// --- Payloads ---

/// `thread.created`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadCreatedPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub project_path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub cwd: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    pub adapter: AgentAdapterId,
    #[serde(default, deserialize_with = "lenient")]
    pub ref_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(default = "system_home", deserialize_with = "read_home")]
    pub home: AccountHomeKind,
    #[serde(default, deserialize_with = "lenient")]
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    /// The thread this one was forked from or delegated by. Additive (rollback boundary): an older
    /// build ignores it, and a value that does not read ([`parse_thread_lineage`], which decoding applies) is no lineage.
    #[serde(default, deserialize_with = "read_lineage", skip_serializing_if = "Option::is_none")]
    pub lineage: Option<ThreadLineage>,
    /// The Agent Profile the thread launches with; the fold puts it on `ThreadHead::profile_id`. Absent (or `""`) = Global,
    /// as on every log an older build wrote. What a launch actually reads is the thread's `launch.json`
    /// (`HostThreadProfile`); this is the durable record of WHICH profile.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// The profile revision the thread was created with. Informational: no fold reads it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<String>,
    /// The box the thread's provider child runs in; the fold puts it on `ThreadHead::box_id`. Absent = the daemon's own machine, and on
    /// every log an older build wrote. How the box is reached is in `launch.json`; this is the durable record that a thread whose
    /// `launch.json` is lost had one.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub box_id: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadCreatedPayload);

/// `thread.meta-updated`. The ONLY writer of both the title and the model selection, which is what lets the fold
/// rebuild the head without a second event type, and what the  `PUT` rename appends. There is deliberately **no**
/// model-set event.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadMetaUpdatedPayload {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    /// The managed account the thread now runs under, written by the daemon's `POST /api/sessions/:id/account`. The
    /// empty string is the system identity, exactly as on [`ThreadCreatedPayload`]. Additive on purpose: an older build
    /// ignores the field, keeping the identity `thread.created` recorded, which is the launch environment the older host
    /// would relaunch under anyway, since `launch.json` is what it actually reads.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// The home KIND for that account.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub home: Option<AccountHomeKind>,
    /// The Agent Profile the thread now runs with, written beside the profile switch (the host's identity switch, which the
    /// daemon's `POST /api/sessions/:id/profile` and its account route call). The empty string is Global (no profile), as
    /// `accountId: ""` is the system identity; absent leaves the profile as it was.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// The revision of the profile switched to (absent for Global). Informational: no fold reads it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadMetaUpdatedPayload);

/// `thread.runtime-mode-set`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadRuntimeModeSetPayload {
    pub runtime_mode: RuntimeMode,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadRuntimeModeSetPayload);

/// `thread.message-sent`: one message, or one streaming delta of it. A delta carries **only the new text** with
/// `streaming: true` and the fold concatenates onto the existing id. A completion carries the same type with `streaming:
/// false`: empty text keeps the accumulated body, non-empty text replaces it. There is no separate delta event type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadMessageSentPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub role: ThreadMessageRole,
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    #[serde(default, deserialize_with = "lenient")]
    pub streaming: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentRef>>,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<ComposerContextRecord>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// `ThreadMessageItem::reasoning_kind`. Not recoverable from the text, and only ingestion knows it (from the
    /// content stream kind), so it rides the event that creates the message. Only meaningful on a `reasoning` message; absent
    /// means unknown, and the row then renders without a badge rather than guessing.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning_kind: Option<ThreadReasoningKind>,
    /// `ThreadMessageItem::message_kind`: as `reasoning_kind`, from the provider's message phase, on an `assistant` message.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub message_kind: Option<ThreadMessageKind>,
    /// `ThreadMessageItem::interaction_mode`: a user message's own interaction mode, when the host records it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    /// `ThreadMessageItem::sent_by`: who sent a user message nobody typed.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub sent_by: Option<ThreadMessageSentBy>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadMessageSentPayload);

impl ThreadMessageSentPayload {
    /// The required fields of a settled message of no turn: the base for `ThreadMessageSentPayload { streaming: true, ..new(…) }`.
    pub fn new(message_id: impl Into<String>, role: ThreadMessageRole, text: impl Into<String>) -> Self {
        ThreadMessageSentPayload {
            message_id: message_id.into(),
            role,
            text: text.into(),
            streaming: false,
            turn_id: None,
            attachments: None,
            context: None,
            agent_id: None,
            reasoning_kind: None,
            message_kind: None,
            interaction_mode: None,
            sent_by: None,
            origin: rt::Origin::new(),
        }
    }
}

/// [`ThreadTurnStartRequestedPayload::settled`]: how a replayed turn ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadTurnStartSettled {
    #[serde(default, deserialize_with = "lenient")]
    pub state: TurnState,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: String,
    /// The turn's answer, for the anchor.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub assistant_message_id: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadTurnStartSettled);

/// `thread.turn-start-requested`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadTurnStartRequestedPayload {
    /// `None` until the provider mints one; the turn exists as a pending row.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(default = "default_mode", deserialize_with = "read_interaction_mode")]
    pub interaction_mode: InteractionMode,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    /// recovery. Validated against `promptlessTurnContinuation`.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub continuation: Option<bool>,
    /// A turn REPLAYED from the provider's own transcript (`AgentAdapter::project_history`), which is already over.
    ///
    /// Every live turn is settled by the fold from session status, and a historical turn must not touch session status
    /// at all: letting it move the live session would settle whatever turn is actually running. So the settlement rides the
    /// event that creates the row: the fold builds it settled rather than `running`, and nothing else in the thread moves. An
    /// older build renders the row as `running`.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub settled: Option<ThreadTurnStartSettled>,
    /// The agent exchange the turn belongs to, when another chat caused it (`TurnCommandBody.causedBy`).
    /// Folded onto `Turn::caused_by`. Absent on a user-authored turn and on every event written
    /// before the field; decoding reads it with [`parse_caused_by`].
    #[serde(default, deserialize_with = "read_caused_by", skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<CausedBy>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadTurnStartRequestedPayload);

impl ThreadTurnStartRequestedPayload {
    /// `{ turnId, messageId, interactionMode }`, everything optional absent.
    pub fn new(turn_id: Option<String>, message_id: impl Into<String>, interaction_mode: InteractionMode) -> Self {
        ThreadTurnStartRequestedPayload {
            turn_id,
            message_id: message_id.into(),
            interaction_mode,
            model_selection: None,
            continuation: None,
            settled: None,
            caused_by: None,
            origin: rt::Origin::new(),
        }
    }
}

/// `thread.turn-interrupt-requested`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadTurnInterruptRequestedPayload {
    /// `None` whenever the session is not `running`: an interrupt with no turn id stops every live subagent, background shell
    /// and watch loop.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadTurnInterruptRequestedPayload);

/// `thread.approval-response-requested`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadApprovalResponseRequestedPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub request_id: String,
    #[serde(default = "cancel", deserialize_with = "read_decision")]
    pub decision: ApprovalDecision,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadApprovalResponseRequestedPayload);

/// `thread.user-input-response-requested`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadUserInputResponseRequestedPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub answers: Map<String, Value>,
    /// Persisted so an answered card renders without the original request.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub question_text_by_id: Option<IndexMap<String, String>>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadUserInputResponseRequestedPayload);

/// [`ThreadSessionSetPayload::turn`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadSessionSetTurn {
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadSessionSetTurn);

/// `thread.session-set`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadSessionSetPayload {
    pub session: ThreadSessionState,
    /// The provider's final numbers for the turn this event settles.
    ///
    /// A turn is settled by the fold FROM the session status, so this event is the turn end, and it is the only place
    /// the per-turn usage and cost off `turn.completed` can reach `Turn` without inventing a second settlement event that
    /// could disagree with this one. Present only on the event that settles a named turn; the fold matches it by `turn_id`
    /// and never lets it resurrect an already-settled turn.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub turn: Option<ThreadSessionSetTurn>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadSessionSetPayload);

/// `thread.activity-appended`. The row is shared: the fold keeps this very object (TS's identity), so clone the `Rc`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadActivityAppendedPayload {
    pub activity: Rc<ThreadActivityItem>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadActivityAppendedPayload);

/// `thread.turn-diff-completed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadTurnDiffCompletedPayload {
    #[serde(default, deserialize_with = "lenient_int")]
    pub turn_count: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub r#ref: String,
    #[serde(default, deserialize_with = "lenient")]
    pub status: CheckpointStatus,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub files: Vec<CheckpointFile>,
    #[serde(default, deserialize_with = "lenient")]
    pub assistant_message_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadTurnDiffCompletedPayload);

/// `thread.checkpoint-revert-requested`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadCheckpointRevertRequestedPayload {
    #[serde(default, deserialize_with = "lenient_int")]
    pub target_turn_count: i64,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadCheckpointRevertRequestedPayload);

/// `thread.reverted`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadRevertedPayload {
    #[serde(default, deserialize_with = "lenient_int")]
    pub turn_count: i64,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadRevertedPayload);

/// `thread.deleted`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadDeletedPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub deleted_at: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadDeletedPayload);

// --- The union ---

/// One arm of the union, borrowed: TS's `Extract<DomainEvent, { type: … }>`. Derefs to the envelope.
#[derive(Debug)]
pub struct DomainEventOf<'a, P> {
    pub base: &'a DomainEventBase,
    pub payload: &'a P,
}

impl<P> Clone for DomainEventOf<'_, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P> Copy for DomainEventOf<'_, P> {}

impl<P> Deref for DomainEventOf<'_, P> {
    type Target = DomainEventBase;
    fn deref(&self) -> &DomainEventBase {
        self.base
    }
}

/// [`DomainEventBody::Unknown`]: `type` and `payload` as read.
#[derive(Clone, Debug, PartialEq)]
pub struct UnknownDomainEvent {
    pub r#type: String,
    /// `None`: the event had no `payload` key.
    pub payload: Option<Value>,
}

/// The union's arms: [`DomainEventBody`], [`DomainEventType`], and per arm a borrowed view type, an `as_…` accessor and
/// `From<payload>`.
macro_rules! domain_events {
    ($($variant:ident = $text:literal, $payload:ident, $view:ident, $accessor:ident;)+) => {
        /// `type` and `payload` of a [`DomainEvent`].
        ///
        /// Everything the timeline shows is one of these; there is **no persisted event per runtime event**. Two
        /// deliberate absences: a dismissal has no event of its own (`/dismiss` appends the ordinary `user-input.resolved`
        /// activity that closes the question), and a model change rides `thread.meta-updated`.
        #[derive(Clone, Debug, PartialEq)]
        #[allow(clippy::large_enum_variant)]
        pub enum DomainEventBody {
            $(#[doc = concat!("`", $text, "`")] $variant($payload),)+
            /// A type a newer host wrote, or a payload that does not read: a no-op that still advances `seq`.
            Unknown(UnknownDomainEvent),
        }

        rt::string_enum! {
            /// Every `DomainEvent["type"]` literal.
            pub enum DomainEventType { $($variant = $text),+ }
        }

        impl DomainEventBody {
            /// The body `type` and `payload` spell; what does not read as a known one is `Unknown`, kept whole.
            pub fn from_parts(r#type: &str, payload: Option<Value>) -> Self {
                let read = payload.as_ref().and_then(|value| match r#type {
                    $($text => $payload::from_json(value).ok().map(Self::$variant),)+
                    _ => None,
                });
                read.unwrap_or_else(|| Self::Unknown(UnknownDomainEvent { r#type: r#type.to_owned(), payload }))
            }
            /// The type, or `None` for `Unknown`.
            pub const fn event_type(&self) -> Option<DomainEventType> {
                match self {
                    $(Self::$variant(_) => Some(DomainEventType::$variant),)+
                    Self::Unknown(_) => None,
                }
            }
            /// The `type` as spelled on the wire, an unknown one included.
            pub fn type_name(&self) -> &str {
                match self {
                    $(Self::$variant(_) => $text,)+
                    Self::Unknown(event) => &event.r#type,
                }
            }
            fn serialize_payload<S: SerializeStruct>(&self, s: &mut S) -> Result<(), S::Error> {
                match self {
                    $(Self::$variant(payload) => s.serialize_field("payload", payload),)+
                    Self::Unknown(UnknownDomainEvent { payload: Some(payload), .. }) => s.serialize_field("payload", payload),
                    Self::Unknown(_) => s.skip_field("payload"),
                }
            }
        }

        $(
            #[doc = concat!("A `", $text, "` event.")]
            pub type $view<'a> = DomainEventOf<'a, $payload>;

            impl From<$payload> for DomainEventBody {
                fn from(payload: $payload) -> Self {
                    Self::$variant(payload)
                }
            }
        )+

        impl DomainEvent {
            $(
                #[doc = concat!("This event as a `", $text, "` one, or `None`.")]
                pub const fn $accessor(&self) -> Option<$view<'_>> {
                    match &self.body {
                        DomainEventBody::$variant(payload) => Some(DomainEventOf { base: &self.base, payload }),
                        _ => None,
                    }
                }
            )+
        }
    };
}

domain_events! {
    ThreadCreated = "thread.created", ThreadCreatedPayload, ThreadCreatedEvent, as_created;
    ThreadMetaUpdated = "thread.meta-updated", ThreadMetaUpdatedPayload, ThreadMetaUpdatedEvent, as_meta_updated;
    ThreadRuntimeModeSet = "thread.runtime-mode-set", ThreadRuntimeModeSetPayload, ThreadRuntimeModeSetEvent, as_runtime_mode_set;
    ThreadMessageSent = "thread.message-sent", ThreadMessageSentPayload, ThreadMessageSentEvent, as_message_sent;
    ThreadTurnStartRequested = "thread.turn-start-requested", ThreadTurnStartRequestedPayload, ThreadTurnStartRequestedEvent, as_turn_start_requested;
    ThreadTurnInterruptRequested = "thread.turn-interrupt-requested", ThreadTurnInterruptRequestedPayload, ThreadTurnInterruptRequestedEvent, as_turn_interrupt_requested;
    ThreadApprovalResponseRequested = "thread.approval-response-requested", ThreadApprovalResponseRequestedPayload, ThreadApprovalResponseRequestedEvent, as_approval_response_requested;
    ThreadUserInputResponseRequested = "thread.user-input-response-requested", ThreadUserInputResponseRequestedPayload, ThreadUserInputResponseRequestedEvent, as_user_input_response_requested;
    ThreadSessionSet = "thread.session-set", ThreadSessionSetPayload, ThreadSessionSetEvent, as_session_set;
    ThreadActivityAppended = "thread.activity-appended", ThreadActivityAppendedPayload, ThreadActivityAppendedEvent, as_activity_appended;
    ThreadTurnDiffCompleted = "thread.turn-diff-completed", ThreadTurnDiffCompletedPayload, ThreadTurnDiffCompletedEvent, as_turn_diff_completed;
    ThreadCheckpointRevertRequested = "thread.checkpoint-revert-requested", ThreadCheckpointRevertRequestedPayload, ThreadCheckpointRevertRequestedEvent, as_checkpoint_revert_requested;
    ThreadReverted = "thread.reverted", ThreadRevertedPayload, ThreadRevertedEvent, as_reverted;
    ThreadDeleted = "thread.deleted", ThreadDeletedPayload, ThreadDeletedEvent, as_deleted;
}

/// One persisted event of a thread: the envelope (reached by deref) and its `type`/`payload`, one flat JSON object. Written
/// in the order a log line has: the envelope as ingestion builds it, `type`, `payload`, and `seq` last, where the store
/// stamps it.
#[derive(Clone, Debug, PartialEq)]
pub struct DomainEvent {
    pub base: DomainEventBase,
    pub body: DomainEventBody,
}

impl DomainEvent {
    /// An event of this envelope and body (`payload.into()`).
    pub fn new(base: DomainEventBase, body: impl Into<DomainEventBody>) -> Self {
        DomainEvent { base, body: body.into() }
    }
    /// The type, or `None` for one this build does not read.
    pub const fn event_type(&self) -> Option<DomainEventType> {
        self.body.event_type()
    }
    /// The `type` as spelled on the wire, an unknown one included.
    pub fn type_name(&self) -> &str {
        self.body.type_name()
    }
}

impl Deref for DomainEvent {
    type Target = DomainEventBase;
    fn deref(&self) -> &DomainEventBase {
        &self.base
    }
}

impl DerefMut for DomainEvent {
    fn deref_mut(&mut self) -> &mut DomainEventBase {
        &mut self.base
    }
}

impl DomainEvent {
    /// Without its origin, which [`rt::as_read!`] adds.
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut out = s.serialize_struct("DomainEvent", 9)?;
        out.serialize_field("eventId", &self.base.event_id)?;
        out.serialize_field("threadId", &self.base.thread_id)?;
        out.serialize_field("occurredAt", &self.base.occurred_at)?;
        out.serialize_field("commandId", &self.base.command_id)?;
        out.serialize_field("causationEventId", &self.base.causation_event_id)?;
        out.serialize_field("metadata", &self.base.metadata)?;
        out.serialize_field("type", self.type_name())?;
        self.body.serialize_payload(&mut out)?;
        out.serialize_field("seq", &self.base.seq)?;
        out.end()
    }

    fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Flat {
            #[serde(with = "rt::serde_ext::int")]
            seq: i64,
            #[serde(default, deserialize_with = "lenient")]
            event_id: String,
            #[serde(default, deserialize_with = "lenient")]
            thread_id: String,
            r#type: String,
            #[serde(default, deserialize_with = "rt::serde_ext::present")]
            payload: Option<Value>,
            #[serde(default, deserialize_with = "lenient")]
            occurred_at: String,
            #[serde(default, deserialize_with = "lenient")]
            command_id: Option<String>,
            #[serde(default, deserialize_with = "lenient")]
            causation_event_id: Option<String>,
            #[serde(default, deserialize_with = "lenient")]
            metadata: DomainEventMetadata,
        }
        let flat = Flat::deserialize(d)?;
        Ok(DomainEvent {
            body: DomainEventBody::from_parts(&flat.r#type, flat.payload),
            base: DomainEventBase {
                seq: flat.seq,
                event_id: flat.event_id,
                thread_id: flat.thread_id,
                occurred_at: flat.occurred_at,
                command_id: flat.command_id,
                causation_event_id: flat.causation_event_id,
                metadata: flat.metadata,
                origin: rt::Origin::new(),
            },
        })
    }
}
rt::as_read!(DomainEvent);

// --- Receipts ---

rt::string_enum! {
    /// [`CommandReceipt::status`].
    pub enum CommandReceiptStatus {
        Accepted = "accepted",
        Rejected = "rejected",
    }
}

/// [`CommandReceipt::error`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct CommandReceiptError {
    pub code: String,
    pub message: String,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(CommandReceiptError);

/// Written in the same step that appends the events, so a receipt never exists for events that did not land. A repeat
/// of an accepted `command_id` replays its `seq`; a repeat of a rejected one replays the recorded rejection; a `command_id`
/// recorded against a *different* thread is a hard conflict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct CommandReceipt {
    pub command_id: String,
    pub thread_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    pub status: CommandReceiptStatus,
    pub accepted_at: String,
    /// The recorded rejection, replayed verbatim on a retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CommandReceiptError>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(CommandReceipt);

#[cfg(test)]
#[path = "domain_events_test.rs"]
mod domain_events_test;
