//! Port of packages/config/src/index.ts: `agent-merge-outbox.json` and `agent-reply-outbox.json`.
//!
//! Both are read entry by entry: a malformed entry, or one of a newer build, is kept aside as it was and written back
//! unchanged, never dropped, and unknown fields of a good entry survive a rewrite.
use super::sessions::{InteractionModeRecord, flag, or_absent};
use rt::json::{self, Value};
use rt::{Error, string_enum};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use zod::{Schema, z};

type Map = json::Map<String, Value>;

fn id_text() -> Schema {
    z::string().min(1).max(200)
}
fn turn_mode() -> Schema {
    z::enum_(["default", "plan"]).catch("default").default("default")
}
fn caused_by() -> Schema {
    z::object([("threadId", z::string().min(1)), ("exchangeId", id_text()), ("hop", z::number().int().min(1))])
}

string_enum! {
    /// `Failed`: the parent refused it; it waits for the user's deliver or discard.
    #[derive(Default)]
    pub enum MergeOutboxEntryState {
        #[default]
        Queued = "queued",
        Failed = "failed",
    }
}
string_enum! {
    /// What a queued turn is (`PendingMergeBack.kind`): a fork's merge, a reply delivered to the requester (the parent) from
    /// the chat that replied (the child), or a message sent with `reply: "wait" | "notify"` to the busy target (the parent)
    /// by the sender (the child).
    pub enum MergeOutboxEntryKind {
        Merge = "merge",
        Reply = "reply",
        Message = "message",
    }
}

zod::schema! {
    pub static MERGE_OUTBOX_ENTRY_SCHEMA = z::object([
        ("mergeId", id_text()),
        ("parentSessionId", z::string().min(1)),
        ("childSessionId", z::string().min(1)),
        ("input", z::string().min(1)),
        ("queuedAt", z::string()),
        ("state", z::enum_(["queued", "failed"]).catch("queued").default("queued")),
        ("attempts", z::number().int().nonnegative().catch(0).default(0)),
        ("error", or_absent(z::string().max(2_000))),
        ("held", flag()),
        ("interactionMode", or_absent(z::enum_(["default", "plan"]))),
        ("kind", z::enum_(["merge", "reply", "message"]).optional()),
        ("steer", or_absent(z::boolean())),
        ("causedBy", or_absent(caused_by())),
        ("subscriptionId", or_absent(id_text())),
        (
            "context",
            or_absent(z::array(
                z::object([("kind", z::string()), ("label", z::string()), ("ref", z::string().optional())]).passthrough(),
            )),
        ),
    ])
    .passthrough();
}

/// The exchange a turn belongs to (`TurnCommandBody.causedBy`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CausedByRecord {
    pub thread_id: String,
    pub exchange_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub hop: i64,
}

/// `MergeOutboxEntry["context"][number]`: a context chip.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeOutboxContextRecord {
    pub kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A turn queued for a busy chat.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct MergeOutboxEntry {
    pub merge_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    /// The whole `/turn` input, header included.
    pub input: String,
    pub queued_at: String,
    pub state: MergeOutboxEntryState,
    /// Refused deliveries so far.
    #[serde(with = "rt::serde_ext::int")]
    pub attempts: i64,
    /// The last refusal, in the parent's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A reply held because the chat it is for was stopped: kept `Failed` so no build posts it on its own, and said as held
    /// rather than refused. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<bool>,
    /// The parent's turn mode; absent: default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionModeRecord>,
    /// Absent = merge. A kind this build does not know makes the entry unreadable: never delivered as something else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<MergeOutboxEntryKind>,
    /// Whether automatic delivery can join a running turn. Older subscribed messages can steer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<CausedByRecord>,
    /// `Reply` / `Message`: the reply subscription (`agent-reply-outbox.json`) the entry belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_id: Option<String>,
    /// `Message`: the context chips the turn carries; absent for a merge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<MergeOutboxContextRecord>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(MergeOutboxEntry: [
    "mergeId", "parentSessionId", "childSessionId", "input", "queuedAt", "state", "attempts", "kind", "steer", "causedBy", "subscriptionId", "context",
    "interactionMode", "attachments", "held", "error",
]);

/// A read merge outbox. Not serialised as is: `serialize_merge_outbox`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MergeOutbox {
    pub entries: Vec<MergeOutboxEntry>,
    /// Entries this build cannot read, kept verbatim for the next rewrite.
    pub unreadable: Vec<Value>,
    /// Every top-level key but `version` and `entries`, exactly as found (a newer build's).
    pub extra: Option<Map>,
}

/// Every key of `record` but `known`, exactly as found.
fn keys_but(record: &Map, known: &[&str]) -> Map {
    record.iter().filter(|(key, _)| !known.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}
/// A list as written: the readable entries, then the unreadable ones as they came.
fn written<T: Serialize>(good: &[T], bad: &[Value]) -> Value {
    good.iter().map(json::to_value).chain(bad.iter().cloned()).collect::<Vec<_>>().into()
}

/// The merge outbox. An error on anything that is not a version-1 outbox (another `version`, a non-object, `entries` not a
/// list), so the caller moves it aside instead of overwriting it.
pub fn parse_merge_outbox(value: &Value) -> rt::Result<MergeOutbox> {
    let Some(record) = value.as_object() else { return Err(Error::new("Not a merge outbox (not an object)")) };
    if let Some(version) = record.get("version").filter(|version| version.as_f64() != Some(1.0)) {
        return Err(Error::new(format!("Not a version-1 merge outbox (version {})", json::stringify(version))));
    }
    if record.get("entries").is_some_and(|entries| !entries.is_array()) {
        return Err(Error::new("Not a merge outbox (entries is not a list)"));
    }
    let mut outbox = MergeOutbox::default();
    for entry in record.get("entries").and_then(Value::as_array).into_iter().flatten() {
        match MERGE_OUTBOX_ENTRY_SCHEMA.safe_parse_as(entry) {
            Ok(entry) => outbox.entries.push(entry),
            Err(_) => outbox.unreadable.push(entry.clone()),
        }
    }
    outbox.extra = Some(keys_but(record, &["version", "entries"]));
    Ok(outbox)
}

/// The outbox as written: unknown top-level keys, then readable entries, then the unreadable ones as they came.
pub fn serialize_merge_outbox(outbox: &MergeOutbox) -> String {
    let mut document = outbox.extra.clone().unwrap_or_default();
    document.insert("version".into(), 1.into());
    document.insert("entries".into(), written(&outbox.entries, &outbox.unreadable));
    json::stringify_pretty(&document, 2)
}

// Reply subscriptions: `agent-reply-outbox.json`.
//
// A subscription is written BEFORE the turn it binds to is posted or queued; every state transition is persisted (serialized
// writes) before its effect. Exactly one consumer claims a settled reply: the ReplyRouter (`waiting|notify ->
// claimed-by-router`) or the waiter (`waiting -> notify` on timeout / needs-input, or `waiting -> claimed-by-waiter` when the
// router hands it the reply). A delivery is the reply (or a notice) bound for the requester, kept here until the delivery queue
// has it under its fixed `commandId`.

string_enum! {
    /// A subscription's state. `Done` is final.
    pub enum ReplySubscriptionState {
        Waiting = "waiting",
        Notify = "notify",
        ClaimedByWaiter = "claimed-by-waiter",
        ClaimedByRouter = "claimed-by-router",
        Done = "done",
    }
}
pub const REPLY_SUBSCRIPTION_STATES: &[ReplySubscriptionState] = ReplySubscriptionState::ALL;

string_enum! {
    /// How a `Done` subscription ended: its reply `Delivered` as a message, handed to its `Waiter`, the target `Closed`,
    /// `Dropped` (the requester closed), `Refused` (nothing was posted or queued), its message `Discarded` from the target's
    /// queue, or `Stopped` (the requester, or a chat above it, was stopped and the delegate with it).
    pub enum ReplySubscriptionEnding {
        Delivered = "delivered",
        Waiter = "waiter",
        Closed = "closed",
        Dropped = "dropped",
        Refused = "refused",
        Discarded = "discarded",
        Stopped = "stopped",
    }
}
pub const REPLY_SUBSCRIPTION_ENDINGS: &[ReplySubscriptionEnding] = ReplySubscriptionEnding::ALL;

string_enum! {
    /// How a message came (`ThreadMessageOrigin` of its header).
    pub enum ReplySubscriptionOrigin {
        Sent = "sent",
        Opened = "opened",
        Delegated = "delegated",
    }
}
string_enum! {
    /// What a delivery carries: the final reply, or a notice.
    pub enum ReplyDeliveryOutcome {
        Reply = "reply",
        Empty = "empty",
        Failed = "failed",
        Interrupted = "interrupted",
        Closed = "closed",
        ExchangeLimit = "exchange-limit",
    }
}
pub const REPLY_DELIVERY_OUTCOMES: &[ReplyDeliveryOutcome] = ReplyDeliveryOutcome::ALL;

string_enum! {
    /// `Pending`: persisted, not yet queued; `Queued`: in the delivery queue; `Delivered` / `Dropped`: final.
    pub enum ReplyDeliveryState {
        Pending = "pending",
        Queued = "queued",
        Delivered = "delivered",
        Dropped = "dropped",
    }
}
string_enum! {
    /// What a blocked delegated child waits for (`DelegateAttentionKind`).
    pub enum ReplyAttentionKind {
        Question = "question",
        Approval = "approval",
        Secret = "secret",
    }
}
pub const REPLY_ATTENTION_KINDS: &[ReplyAttentionKind] = ReplyAttentionKind::ALL;

zod::schema! {
    /// An unknown `state` (a newer build's) makes the entry unreadable: kept verbatim and never acted on.
    pub static REPLY_SUBSCRIPTION_SCHEMA = z::object([
        ("id", id_text()),
        ("fromThreadId", id_text()),
        ("toThreadId", id_text()),
        ("commandId", id_text()),
        ("turnId", id_text().optional()),
        ("state", z::enum_(REPLY_SUBSCRIPTION_STATES.iter().map(|s| s.as_str()))),
        ("interactionMode", turn_mode()),
        ("exchange", z::object([("id", id_text()), ("hop", z::number().int().min(1))])),
        ("origin", or_absent(z::enum_(["sent", "opened", "delegated"]))),
        ("idempotencyKey", id_text().optional()),
        ("queueEntryId", id_text().optional()),
        (
            "posted",
            z::object([
                ("commandId", id_text()),
                ("seq", z::number().int().min(0)),
                ("messageId", id_text().optional()),
                ("steerMessageId", id_text().optional()),
            ])
            .passthrough()
            .optional(),
        ),
        ("ended", or_absent(z::string().min(1).max(40))),
        ("toTitle", or_absent(z::string().max(1000))),
        ("createdAt", z::string()),
        ("updatedAt", or_absent(z::string())),
    ])
    .passthrough();

    pub static REPLY_DELIVERY_SCHEMA = z::object([
        ("id", id_text()),
        ("subscriptionId", id_text()),
        ("toThreadId", id_text()),
        ("fromThreadId", id_text()),
        ("commandId", id_text()),
        ("queueEntryId", id_text().optional()),
        ("turnId", id_text().optional()),
        ("outcome", z::enum_(REPLY_DELIVERY_OUTCOMES.iter().map(|o| o.as_str()))),
        ("steer", flag()),
        ("input", z::string().min(1)),
        ("interactionMode", turn_mode()),
        ("causedBy", caused_by()),
        ("state", z::enum_(["pending", "queued", "delivered", "dropped"])),
        ("createdAt", z::string()),
        ("deliveredAt", or_absent(z::string())),
    ])
    .passthrough();

    pub static REPLY_ATTENTION_NOTICE_SCHEMA = z::object([
        ("id", id_text()),
        ("subscriptionId", id_text()),
        ("toThreadId", id_text()),
        ("fromThreadId", id_text()),
        ("requestId", z::string().min(1).max(400)),
        ("kind", z::enum_(REPLY_ATTENTION_KINDS.iter().map(|k| k.as_str()))),
        ("commandId", id_text()),
        ("input", z::string().min(1)),
        ("interactionMode", turn_mode()),
        ("causedBy", caused_by()),
        ("state", z::enum_(["pending", "queued", "delivered", "dropped"])),
        ("createdAt", z::string()),
        ("updatedAt", or_absent(z::string())),
    ])
    .passthrough();
}

/// `ReplySubscriptionRecord["exchange"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyExchangeRecord {
    /// The exchange id (`CausedBy.exchangeId`).
    pub id: String,
    /// The hop of the turn this subscription's message causes (`CausedBy.hop`).
    #[serde(with = "rt::serde_ext::int")]
    pub hop: i64,
}

/// `ReplySubscriptionRecord["posted"]`: the post that landed.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ReplyPostedRecord {
    pub command_id: String,
    /// The host receipt's `seq`.
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    /// The user message it opened (binds the reply turn when no turn id is known).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer_message_id: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ReplyPostedRecord: [
    "commandId", "seq", "at", "inputHash", "messageId", "steerMessageId",
]);

/// One reply subscription.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ReplySubscriptionRecord {
    pub id: String,
    /// The requester: the chat whose tool sent the message and gets the reply.
    pub from_thread_id: String,
    /// The target: the chat whose turn answers.
    pub to_thread_id: String,
    /// The fixed `/turn` command id the message is (or will be) posted under.
    pub command_id: String,
    /// The bound turn, once the host receipt mapped `command_id` to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub state: ReplySubscriptionState,
    /// The requester's interaction mode when it asked: the delivery's turn mode.
    pub interaction_mode: InteractionModeRecord,
    pub exchange: ReplyExchangeRecord,
    /// Absent: `Sent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<ReplySubscriptionOrigin>,
    /// A repeat with the same requester and key answers this subscription.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// The delivery-queue entry (`mergeId`, kind `message`) holding the message while the target is busy. Stable across
    /// retries: a retry posts `<queueEntryId>:<n>`, so the bound turn is found by this id, never by an attempt's command id alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_entry_id: Option<String>,
    /// Absent until a post landed. A malformed one makes the entry unreadable rather than taken for "not posted".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted: Option<ReplyPostedRecord>,
    /// How a `Done` subscription ended (a `ReplySubscriptionEnding`; any string is kept).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// The target's tab title when subscribed: names it in a notice after the tab closed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_title: Option<String>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ReplySubscriptionRecord: [
    "id", "fromThreadId", "toThreadId", "commandId", "state", "interactionMode", "exchange", "origin", "idempotencyKey", "queueEntryId", "createdAt",
    "toTitle", "released", "posted", "turnId", "stopHold", "ended", "updatedAt",
]);

/// A delivery to the requester, persisted before it is handed to the delivery queue.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ReplyDeliveryRecord {
    pub id: String,
    pub subscription_id: String,
    /// The requester, who receives it.
    pub to_thread_id: String,
    /// The chat whose turn produced it.
    pub from_thread_id: String,
    /// The fixed `/turn` command id of its first post (host receipts dedupe a re-post).
    pub command_id: String,
    /// Once queued: the delivery-queue entry (`mergeId`, kind `reply`); a retry posts `<queueEntryId>:<n>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_entry_id: Option<String>,
    /// The bound turn whose reply it carries, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub outcome: ReplyDeliveryOutcome,
    /// A direct notification can steer. An early answer still available to a waiter stays queued. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer: Option<bool>,
    /// The whole `/turn` input, the `[Reply from …]` header included.
    pub input: String,
    pub interaction_mode: InteractionModeRecord,
    pub caused_by: CausedByRecord,
    pub state: ReplyDeliveryState,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ReplyDeliveryRecord: [
    "id", "subscriptionId", "toThreadId", "fromThreadId", "commandId", "queueEntryId", "turnId", "outcome", "input", "steer", "interactionMode",
    "causedBy", "state", "createdAt", "notice", "held", "stopped", "deliveredAt",
]);

/// One "your delegated task is blocked on its user" notice to the parent: one per child request id, persisted before it is
/// handed to the delivery queue (kind `reply`, a fixed command id) so a restart neither loses nor repeats it. `Dropped`: it did
/// not go out (the request was answered first, or a side closed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyAttentionNoticeRecord {
    pub id: String,
    /// The parent's open subscription to the child this notice rides (its exchange, its plan mode).
    pub subscription_id: String,
    /// The parent, who receives it.
    pub to_thread_id: String,
    /// The blocked child.
    pub from_thread_id: String,
    /// The child's pending request (the summary's id: a host request, `secret:…` or `approval:…`).
    pub request_id: String,
    pub kind: ReplyAttentionKind,
    /// The fixed `/turn` command id of its first post; also its delivery-queue entry id.
    pub command_id: String,
    /// The whole `/turn` input, header included.
    pub input: String,
    pub interaction_mode: InteractionModeRecord,
    pub caused_by: CausedByRecord,
    pub state: ReplyDeliveryState,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read reply outbox. Not serialised as is: `serialize_reply_outbox`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ReplyOutbox {
    pub subscriptions: Vec<ReplySubscriptionRecord>,
    pub deliveries: Vec<ReplyDeliveryRecord>,
    /// Entries this build cannot read, kept verbatim for the next rewrite.
    pub unreadable_subscriptions: Vec<Value>,
    pub unreadable_deliveries: Vec<Value>,
    /// The attention notices; `None` from an outbox that never held one. An older build keeps the list among its `extra` keys.
    pub attention_notices: Option<Vec<ReplyAttentionNoticeRecord>>,
    pub unreadable_attention_notices: Option<Vec<Value>>,
    /// Every top-level key but `version`, `subscriptions`, `deliveries` and `attentionNotices`, as found; `None` when none.
    pub extra: Option<Map>,
}

/// An empty outbox.
pub fn create_default_reply_outbox() -> ReplyOutbox {
    ReplyOutbox::default()
}

/// The entries of a list that read, and the others as found: a repeated id is one of those (the first keeps it).
fn read_entries<T: DeserializeOwned>(list: Option<&Value>, schema: &Schema, id: impl Fn(&T) -> &String) -> (Vec<T>, Vec<Value>) {
    let (mut good, mut bad, mut ids) = (vec![], vec![], HashSet::new());
    for entry in list.and_then(Value::as_array).into_iter().flatten() {
        match schema.safe_parse_as::<T>(entry) {
            Ok(parsed) if ids.insert(id(&parsed).clone()) => good.push(parsed),
            _ => bad.push(entry.clone()),
        }
    }
    (good, bad)
}

/// The reply outbox, entry-wise tolerant (a repeated id is set aside too). An error on anything that is not a version-1 outbox
/// (not an object, another `version`, a list that is not a list), so the caller moves it aside instead of overwriting it.
pub fn parse_reply_outbox(value: &Value) -> rt::Result<ReplyOutbox> {
    let Some(record) = value.as_object() else { return Err(Error::new("Not a reply outbox (not an object)")) };
    if let Some(version) = record.get("version").filter(|version| version.as_f64() != Some(1.0)) {
        return Err(Error::new(format!("Not a version-1 reply outbox (version {})", json::stringify(version))));
    }
    for key in ["subscriptions", "deliveries", "attentionNotices"] {
        if record.get(key).is_some_and(|list| !list.is_array()) {
            return Err(Error::new(format!("Not a reply outbox ({key} is not a list)")));
        }
    }
    let (subscriptions, unreadable_subscriptions) =
        read_entries(record.get("subscriptions"), &REPLY_SUBSCRIPTION_SCHEMA, |entry: &ReplySubscriptionRecord| &entry.id);
    let (deliveries, unreadable_deliveries) = read_entries(record.get("deliveries"), &REPLY_DELIVERY_SCHEMA, |entry: &ReplyDeliveryRecord| &entry.id);
    let notices = record.get("attentionNotices");
    let notices = notices.map(|list| read_entries(Some(list), &REPLY_ATTENTION_NOTICE_SCHEMA, |entry: &ReplyAttentionNoticeRecord| &entry.id));
    let (attention_notices, unreadable_attention_notices) = notices.unzip();
    let extra = keys_but(record, &["version", "subscriptions", "deliveries", "attentionNotices"]);
    Ok(ReplyOutbox {
        subscriptions,
        deliveries,
        unreadable_subscriptions,
        unreadable_deliveries,
        attention_notices,
        unreadable_attention_notices,
        extra: (!extra.is_empty()).then_some(extra),
    })
}

/// The outbox as written: unknown top-level keys, then the readable entries, then the unreadable ones as they came.
pub fn serialize_reply_outbox(outbox: &ReplyOutbox) -> String {
    let mut document = outbox.extra.clone().unwrap_or_default();
    document.insert("version".into(), 1.into());
    document.insert("subscriptions".into(), written(&outbox.subscriptions, &outbox.unreadable_subscriptions));
    document.insert("deliveries".into(), written(&outbox.deliveries, &outbox.unreadable_deliveries));
    let notices = outbox.attention_notices.as_deref().unwrap_or_default();
    let unreadable_notices = outbox.unreadable_attention_notices.as_deref().unwrap_or_default();
    if !(notices.is_empty() && unreadable_notices.is_empty()) {
        document.insert("attentionNotices".into(), written(notices, unreadable_notices));
    }
    json::stringify_pretty(&document, 2)
}
