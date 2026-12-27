//! Port of packages/api/src/agent-chat/thread.ts
//!
//! The projected thread model (spec §5.1, §5.4, §5.5, §7.2, §7.6), from T3 Code (MIT): `packages/contracts/src/orchestration.ts`,
//! `packages/client-runtime/src/pendingRequests.ts` and `state/subagentRuntime.ts`.
//!
//! Everything here is a FOLD over `events.ndjson` (`domain_events`). Nothing in this file is stored as-is; the host
//! rewrites `meta.json` ([`ThreadHead`]) from the fold, and every other shape is derived on read.
//!
//! Sharing in Rust: TS copies arrays of the SAME immutable objects on every event. So [`ThreadItem`] holds its row in an
//! `Rc` (cloning a list of items, or keeping the activity subset beside it as `Vec<Rc<ThreadActivityItem>>`, copies
//! pointers; `Rc::ptr_eq` is TS's `===`; change a row with `Rc::make_mut` or by replacing it), and so do roster rows.
//!
//! `x?: true` is a `bool` written only when true. An optional `unknown` field is `Option<Value>`: `None` is absent,
//! `Some(Value::Null)` an explicit null.
//!
//! TS only casts these shapes when it reads them back (a log, a `state.json`, the host's answer to an older or newer
//! daemon), so a missing or odd field never loses the record around it: an optional one reads as absent, a required one as
//! empty, 0, `false` or the value of its enum that promises least, and a list drops the entries that are no such thing. What
//! must read is a [`ThreadItem`]'s `kind` and a [`ThreadHead`]'s `adapter`, `runtime_mode` and `session`.
//! [`ProviderSessionBinding`] stays strict: its file is read through a schema.

use super::lineage::{ThreadForkStrategy, ThreadLineage};
use indexmap::IndexMap;
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::{AgentGoal, AgentGoalChange, ThreadGoal};
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::{
    ApprovalOption, CanonicalRequestType, ProviderRequestKind, RuntimeItemStatus, RuntimeTaskStatus, RuntimeTurnState, TaskRunHandles,
    TaskWorkflowPhase, TurnTokenUsage, UserInputQuestion,
};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{
    AccountHomeKind, AgentAdapterId, AttachmentRef, ComposerContextRecord, InteractionMode, ModelSelection, ProviderSessionStatus, RuntimeMode,
};
use rt::serde_ext::{lenient, lenient_vec};
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::rc::Rc;

/// `x?: T[]`: entries of the wrong shape are dropped, anything that is no array is absent.
fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(list) => Some(list.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect()),
        _ => None,
    })
}

/// `x?: T | null`: absent is `None`, null `Some(None)`; a value of the wrong shape is absent.
fn lenient_nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

/// [`lenient`] for a count: also reads `1.0`; any other shape is `None`.
pub(super) fn lenient_int_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(rt::json::int(&Value::deserialize(d)?))
}

/// [`lenient_int_opt`] for a required count: any other shape is 0.
pub(super) fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(lenient_int_opt(d)?.unwrap_or_default())
}

/// A required field of an enum without a default of its own: the fallback, for a missing one, and the reader that takes it
/// for a spelling this build does not know.
macro_rules! lenient_enum {
    ($(#[$meta:meta])* $fallback:ident, $read:ident: $name:ident::$variant:ident) => {
        $(#[$meta])*
        const fn $fallback() -> $name {
            $name::$variant
        }
        fn $read<'de, D: Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
            Ok(lenient::<D, Option<$name>>(d)?.unwrap_or($name::$variant))
        }
    };
}
lenient_enum! { system_home, read_home: AccountHomeKind::System }
lenient_enum! { permission, read_request_kind: ProviderRequestKind::Permission }
lenient_enum! {
    /// The one status that is neither active nor terminal, as an unknown spelling is in TS.
    idle, read_task_status: RuntimeTaskStatus::Idle
}

// --- Head (§5.1) ---

rt::string_enum! {
    /// Session status as the head records it. `Idle` exists only here, for a thread that has no session yet. T3's
    /// `interrupted` is folded into `Stopped`.
    /// A spelling this build does not know reads as `Idle`: none of the states a reader asks for.
    #[derive(Default)]
    pub enum ThreadSessionStatus {
        #[default]
        Idle = "idle",
        Starting = "starting",
        Ready = "ready",
        Running = "running",
        Stopped = "stopped",
        Error = "error",
        ..Unknown
    }
}

impl From<ProviderSessionStatus> for ThreadSessionStatus {
    fn from(status: ProviderSessionStatus) -> Self {
        match status {
            ProviderSessionStatus::Starting => Self::Starting,
            ProviderSessionStatus::Ready => Self::Ready,
            ProviderSessionStatus::Running => Self::Running,
            ProviderSessionStatus::Stopped => Self::Stopped,
            ProviderSessionStatus::Error => Self::Error,
        }
    }
}

/// The head's session block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadSessionState {
    #[serde(default, deserialize_with = "lenient")]
    pub status: ThreadSessionStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub active_turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub provider_thread_id: Option<String>,
    /// Adapter-owned blob; see `ProviderSession::resume_cursor`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadSessionState);

impl ThreadSessionState {
    /// `{ status, activeTurnId: null }`.
    pub const fn new(status: ThreadSessionStatus) -> Self {
        ThreadSessionState { status, resume_cursor: None, provider_thread_id: None, active_turn_id: None, last_error: None, origin: rt::Origin::new() }
    }

    /// The resume cursor and the provider thread id OUTLIVE any one session block: a block that names neither takes them from the
    /// one it replaces, as its last keys. An explicit null names one.
    pub fn carry_forward(&mut self, previous: &ThreadSessionState) {
        if self.resume_cursor.is_none()
            && let Some(resume_cursor) = &previous.resume_cursor
        {
            self.set_resume_cursor(resume_cursor.clone());
        }
        if self.provider_thread_id.is_none() && self.origin.odd("providerThreadId").is_none() && previous.provider_thread_id.is_some() {
            self.provider_thread_id.clone_from(&previous.provider_thread_id);
            self.origin = self.origin.then("providerThreadId");
        }
    }

    /// `{ ...session, resumeCursor }`: a session that had none has it as its last key.
    pub fn set_resume_cursor(&mut self, resume_cursor: Value) {
        if self.resume_cursor.replace(resume_cursor).is_none() {
            self.origin = self.origin.then("resumeCursor");
        }
    }

    /// `{ ...session, status: "error", activeTurnId: null, lastError }`: a session that had no error has it as its last key.
    #[must_use]
    pub fn failed(self, last_error: String) -> Self {
        let origin = if self.last_error.is_some() { self.origin.clone() } else { self.origin.then("lastError") };
        ThreadSessionState { status: ThreadSessionStatus::Error, active_turn_id: None, last_error: Some(last_error), origin, ..self }
    }
}

/// §3.3. A turn id, **never a boolean**, so a continuation can be matched against the session's `active_turn_id` and a
/// marker left over from an older turn is ignored rather than replaying the wrong work. `prepared` is written by the
/// reconcile immediately before the continuation is sent, which is what makes recovery survive a host that dies *between*
/// resuming and sending.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ContinueAfterRestart {
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub prepared: Option<bool>,
    /// When this host's code wrote the marker (ISO). Only a stamped marker may continue a turn the host's own teardown
    /// settled (§3.3): one an older host left carries none, keeps the rule it was written under (continued only while the
    /// head still reads running) and is otherwise cleared.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub marked_at: Option<String>,
    /// Crash-safe resume (§3.3): this prepared continuation is the n-th automatic resume in a row of work the agent host
    /// was running when it stopped unexpectedly. Absent for a deploy's handover. A host that dies again before the send
    /// counts on from here, so a turn that keeps taking the host down is resumed a bounded number of times.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub crash_attempt: Option<i64>,
    /// Host updates (spec 2026-11-01 P1.2 R2b): no turn was cut (`turn_id` names the thread's latest turn, which had
    /// ended) but the stop killed subagents or background commands still running in the thread, so the next host revives
    /// it with a turn of its own.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub revival: bool,
    /// Host updates (R2, R8): the subagents and background commands the stop killed, named for the continue prompt: at
    /// most [`CONTINUATION_STOPPED_WORK_MAX`], the rest counted in `more_stopped_work`.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub stopped_work: Option<Vec<ContinuationStoppedWork>>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub more_stopped_work: Option<i64>,
    /// Host updates (R5): the cut turn waited on an approval or a question, which the stop cancelled.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub request_cancelled: bool,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ContinueAfterRestart);

rt::string_enum! {
    /// [`ContinuationStoppedWork::kind`].
    pub enum ContinuationStoppedWorkKind {
        Subagent = "subagent",
        Background = "background",
    }
}

/// Host updates (spec 2026-11-01 R8): one subagent or background command a restart stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ContinuationStoppedWork {
    pub name: String,
    pub kind: ContinuationStoppedWorkKind,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ContinuationStoppedWork);

/// At most this many stopped items are recorded on a marker; the rest are counted.
pub const CONTINUATION_STOPPED_WORK_MAX: usize = 12;

/// Host updates (P1.2 R4): one continue turn a host started on its own after a restart or an unexpected stop: what the
/// loop cap counts. Head-only.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AutoContinue {
    /// The turn the continuation started.
    pub turn_id: String,
    /// When it was sent (ISO).
    pub at: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(AutoContinue);

/// Crash-safe resume (§3.3): the turn `turn_id` is a continuation a host started automatically after the previous one
/// stopped unexpectedly, the `attempt`-th in a row. A host that finds this turn still running at its next start counts on
/// from `attempt`, and so does one that finds it the latest turn of an idle thread whose subagents it left running (R3).
/// Head-only; cleared when that turn ends with no background work left (else when that work ends), a new turn starts or
/// the session is ended.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct CrashResumedTurn {
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: String,
    #[serde(default, deserialize_with = "lenient_int")]
    pub attempt: i64,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(CrashResumedTurn);

/// One background task whose completion the agent has not consumed yet ([`PendingWake`]). `result` is the provider's own
/// final summary of the task, capped (`PENDING_WAKE_RESULT_MAX_CHARS` on the host).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PendingWakeTask {
    #[serde(default, deserialize_with = "lenient")]
    pub task_id: String,
    /// `completed` or `failed`: only a task's own end wakes the agent.
    #[serde(default, deserialize_with = "lenient")]
    pub status: String,
    /// When its end was consumed by the host (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The provider's task type (`local_agent`, `local_bash`, `subagent`, …).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    /// The task's final summary or result text, capped.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Where the provider wrote the task's whole output, when it names one.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(PendingWakeTask);

/// A pending WAKE (agent-host restart safety, 2026-10-23): a background task finished after the thread's last turn
/// settled, on a provider that starts a turn by itself to hand the agent that result (Claude, Grok, OpenCode), and no turn
/// has started since. While it is set the agent is about to continue on its own: a deploy's drain waits for it, and a host
/// that stops anyway leaves it on `meta.json`, so the next host hands the agent the results itself. Cleared when any turn
/// starts, when the user ends the session, and once it is too old to be a wake at all. `prepared`/`attempt` are written by
/// the next host right before it delivers it, so a host that dies in between counts on, bounded. Head-only.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PendingWake {
    /// When the first un-consumed completion landed (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub since: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub tasks: Vec<PendingWakeTask>,
    /// More tasks completed than `tasks` lists (the list is capped).
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub more_tasks: Option<i64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub prepared: Option<bool>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(PendingWake);

/// `meta.json`: rewritten atomically every 50 events and on turn end (§5.1). `turn_count` is a cached mirror of the
/// maximum `checkpoint_turn_count`; §5.4 still treats the checkpoints as authoritative.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadHead {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub project_path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub cwd: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    pub adapter: AgentAdapterId,
    /// Registry id the tab launched from (claude, codex, …).
    #[serde(default, deserialize_with = "lenient")]
    pub ref_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(default = "system_home", deserialize_with = "read_home")]
    pub home: AccountHomeKind,
    #[serde(default, deserialize_with = "lenient")]
    pub model_selection: ModelSelection,
    /// A caller's breadth is checked against it: a mode this build does not know is the widest target and the narrowest caller.
    pub runtime_mode: RuntimeMode,
    pub session: ThreadSessionState,
    #[serde(default, deserialize_with = "lenient_int")]
    pub turn_count: i64,
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub updated_at: String,
    /// The thread this one was forked from or delegated by (spec 2026-10-14 §6), as `thread.created` recorded it. Absent
    /// for a thread with no parent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub lineage: Option<ThreadLineage>,
    /// The Agent Profile the thread's provider child launches with. Absent = Global.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub continue_after_restart: Option<ContinueAfterRestart>,
    /// Crash-safe resume (§3.3). Head-only.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub crash_resumed_turn: Option<CrashResumedTurn>,
    /// A background task's completion the agent has not picked up yet. Head-only.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pending_wake: Option<PendingWake>,
    /// Host updates (P1.2 R3): a subagent or background command runs in this thread. Written when the first starts, cleared
    /// when the last ends, so a host that dies with work running leaves it: the next boot folds the thread even idle, and
    /// revives the agent when the roster shows that work stopped. Head-only.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub background_work_live: bool,
    /// Host updates (R4): the continue turns hosts started on their own in a row, newest last. A chain counts until a
    /// message comes in after its last turn (a turn with a `user_message_id`; a turn the provider starts by itself does not
    /// end it). Head-only.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub auto_continues: Option<Vec<AutoContinue>>,
    /// Goals §5.5: the deploy handover found this thread's goal CONTINUING, active on a provider that starts its own turns
    /// (Codex), with a usable resume cursor. The next host resumes the provider session once its gate is open, WITHOUT
    /// sending a turn, so the provider continues the goal by itself, and then clears this. Needs no per-project opt-in:
    /// setting a goal is the user's opt-in to autonomous work. Head-only: no domain event carries it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub resume_goal_after_restart: bool,
    /// Goals §5.7: a deploy's drain HELD this thread's continuing goal (the host paused it between two of its turns so the
    /// drain could go ahead) and the goal is owed a resume. Written just BEFORE the pause is sent, and cleared again when
    /// the pause does not land, so a crash between the two leaves a mark rather than a paused goal nobody resumes. Whichever
    /// host acts on it next resumes the provider session as for `resume_goal_after_restart` and then RESUMES THE GOAL, only
    /// while the PROVIDER still holds it `paused` (asked, since the fold can trail it). The holding host clears it itself
    /// when it lets go of the goal (the hold lease runs out, or the goal sat idle behind other work for
    /// `GOAL_HOLD_IDLE_MS`), and a user's own action on the goal clears it with nothing resumed. Head-only.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub goal_held_for_handover: bool,
    /// How a fork's conversation was carried over (§6), for a repeated fork request's answer. Head-only, written at the
    /// fork: the `thread.forked` row says the same, but a long thread's fold window drops it. Last: so TS merges the head-only keys onto the head.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub fork_strategy: Option<ThreadForkStrategy>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadHead);

// --- Provider session binding (§3.3, §4.1 "Cursor per turn") ---

/// The durable per-thread binding between a thread and the provider session that serves it (`binding.json` beside
/// `meta.json`). **This, not [`ThreadHead::session`], is the authority for the resume cursor.**
///
/// `ThreadHead::session` is a projection of `thread.session-set`, and such an event names the whole block: one that omitted
/// the cursor replaced it wholesale, the head lost its cursor, and the next host to start that session opened a FRESH
/// provider session with no memory of the conversation. The fold now carries the cursor forward, but an event-sourced field
/// can always be replaced by the next event that names it. The binding cannot, because nothing replaces it whole: every
/// write is a field-wise [`ProviderSessionBindingPatch`] merge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSessionBinding {
    pub thread_id: String,
    /// The adapter that owns the session this cursor belongs to.
    pub adapter: AgentAdapterId,
    /// The registry entry the session launched from (`claude`, `codex`, …). A cursor minted under one launcher can be
    /// unusable under another.
    pub adapter_key: Option<String>,
    pub runtime_mode: Option<RuntimeMode>,
    /// The provider instance/home the cursor is valid in, when one is known.
    pub provider_instance_id: Option<String>,
    pub status: ProviderSessionStatus,
    /// The adapter-owned resume blob, the one field the whole binding exists for. `Value::Null` means "this thread has no
    /// resumable session", which is different from "unchanged" (see [`ProviderSessionBindingPatch`]).
    #[serde(default)]
    pub resume_cursor: Value,
    pub provider_thread_id: Option<String>,
    pub last_seen_at: String,
}

/// A field-wise patch. **`None` means unchanged; `Some(None)` (`Some(Value::Null)` for the cursor) means cleared.** That
/// contract is the whole point: a caller that knows nothing about the cursor simply omits it and cannot erase it, and a
/// caller that genuinely ends a session says so.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSessionBindingPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AgentAdapterId>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub adapter_key: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<Option<RuntimeMode>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ProviderSessionStatus>,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub provider_thread_id: Option<Option<String>>,
}

// --- Items (§5.1, read by the §7.2 presentation resolver) ---

rt::string_enum! {
    /// Reasoning is a sibling message with its own role, never part of the assistant message.
    /// A role this build does not know reads as `Reasoning`: nobody's prompt and nobody's answer.
    #[derive(Default)]
    pub enum ThreadMessageRole {
        User = "user",
        Assistant = "assistant",
        #[default]
        Reasoning = "reasoning",
        ..Unknown
    }
}

rt::string_enum! {
    /// [`ThreadMessageItem::reasoning_kind`].
    pub enum ThreadReasoningKind {
        Text = "text",
        Summary = "summary",
        ..Unknown
    }
}

rt::string_enum! {
    /// [`ThreadMessageItem::message_kind`].
    pub enum ThreadMessageKind {
        Answer = "answer",
        Commentary = "commentary",
        ..Unknown
    }
}

rt::string_enum! {
    /// [`ThreadMessageItem::sent_by`]. An unknown value from a newer host is kept as spelled; its reader takes it as absent.
    pub enum ThreadMessageSentBy { IdleCompaction = "idle-compaction", ..Other }
}

/// One message. Its JSON starts with `kind: "message"`, which reading ignores: decode a [`ThreadItem`] to tell the two
/// kinds apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "message", rename_all = "camelCase", remote = "Self")]
pub struct ThreadMessageItem {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub role: ThreadMessageRole,
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub streaming: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub updated_at: String,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentRef>>,
    /// Composer chips persisted for re-render only (§4.1).
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<ComposerContextRecord>>,
    /// Owning subagent; such an item never renders in the parent timeline (§7.2).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Only on a `reasoning` message: whether the provider sent raw reasoning or a summary of it (§4.2). §7.3 labels the
    /// collapsed row "summary" in the second case, and the distinction is not recoverable from the text. Absent means
    /// unknown, and the row then shows no badge rather than guessing.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning_kind: Option<ThreadReasoningKind>,
    /// Only on an `assistant` message: whether this is the turn's answer or the running "I'll do X next" narration (Codex's
    /// `phase` of `final_answer` or `commentary`). §7.3 shows commentary as a visible message between tool calls; the phase
    /// stays metadata so that commentary can never become the turn's terminal answer.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub message_kind: Option<ThreadMessageKind>,
    /// Only on a `user` message that steered a running turn: the interaction mode that steer asked for (every steer is
    /// stamped), which `current_interaction_mode` reads as the turn's latest word. Absent on a message that started its turn
    /// and on one from a host that did not record it: the turn's own mode stands.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    /// Only on a `user` message Orquester sent on its own: `idle-compaction` is the `/compact` the daemon sent before the
    /// chat's prompt cache expired, which the timeline labels as automatic. Absent on everything the user (or an agent)
    /// wrote, and on every message a host from before the field recorded.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub sent_by: Option<ThreadMessageSentBy>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadMessageItem);

impl ThreadMessageItem {
    /// A settled message of no turn, everything optional absent. The base for
    /// `ThreadMessageItem { turn_id: …, ..ThreadMessageItem::new(…) }`.
    pub fn new(id: impl Into<String>, role: ThreadMessageRole, text: impl Into<String>, created_at: impl Into<String>) -> Self {
        let created_at = created_at.into();
        ThreadMessageItem {
            id: id.into(),
            role,
            text: text.into(),
            attachments: None,
            context: None,
            turn_id: None,
            agent_id: None,
            reasoning_kind: None,
            message_kind: None,
            interaction_mode: None,
            sent_by: None,
            streaming: false,
            updated_at: created_at.clone(),
            created_at,
            origin: rt::Origin::new(),
        }
    }
}

rt::string_enum! {
    /// [`ThreadActivityItem::tone`].
    #[derive(Default)]
    pub enum ThreadActivityTone {
        #[default]
        Info = "info",
        Tool = "tool",
        Approval = "approval",
        Error = "error",
        ..Unknown
    }
}

/// The one normalised activity record, **not** a component taxonomy (§7.2). `activity_kind` and `payload` are deliberately
/// an open string and `unknown` at this layer; `agent_id`, `parent_tool_use_id` and `status` are promoted out of the
/// payload so the roster folds without decoding it.
///
/// The presentation resolver reads `tone`, `activity_kind`, `status`, `turn_id`, `agent_id`, `parent_tool_use_id` plus the
/// allow-listed payload fields §5.6 guarantees survive slimming: see [`ThreadActivityPayloadFields`].
///
/// Its JSON starts with `kind: "activity"`, which reading ignores: decode a [`ThreadItem`] to tell the two kinds apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "activity", rename_all = "camelCase", remote = "Self")]
pub struct ThreadActivityItem {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub tone: ThreadActivityTone,
    /// The originating event kind, e.g. `tool.started`, `approval.requested`.
    #[serde(default, deserialize_with = "lenient")]
    pub activity_kind: String,
    #[serde(default, deserialize_with = "lenient")]
    pub summary: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub status: Option<RuntimeItemStatus>,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub updated_at: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadActivityItem);

impl ThreadActivityItem {
    /// An activity of no turn, its summary its kind, everything optional absent. The base for
    /// `ThreadActivityItem { turn_id: …, ..ThreadActivityItem::new(…) }`.
    pub fn new(
        id: impl Into<String>,
        tone: ThreadActivityTone,
        activity_kind: impl Into<String>,
        payload: Value,
        created_at: impl Into<String>,
    ) -> Self {
        let (activity_kind, created_at) = (activity_kind.into(), created_at.into());
        ThreadActivityItem {
            id: id.into(),
            tone,
            summary: activity_kind.clone(),
            activity_kind,
            payload,
            turn_id: None,
            agent_id: None,
            parent_tool_use_id: None,
            status: None,
            updated_at: created_at.clone(),
            created_at,
            origin: rt::Origin::new(),
        }
    }
}

/// One row of a thread, told apart by `kind`. Cloning shares the row.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ThreadItem {
    Message(Rc<ThreadMessageItem>),
    Activity(Rc<ThreadActivityItem>),
}

impl ThreadItem {
    /// The item `value` holds; its `kind` says which one.
    pub fn from_json(value: &Value) -> Result<Self, serde_json::Error> {
        match value.get("kind").and_then(Value::as_str) {
            Some("message") => ThreadMessageItem::from_json(value).map(Self::from),
            Some("activity") => ThreadActivityItem::from_json(value).map(Self::from),
            _ => Err(serde::de::Error::custom("neither a message nor an activity")),
        }
    }
}

impl<'de> Deserialize<'de> for ThreadItem {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::from_json(&Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl ThreadItem {
    /// The `kind` literal.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Message(_) => "message",
            Self::Activity(_) => "activity",
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Message(m) => &m.id,
            Self::Activity(a) => &a.id,
        }
    }
    pub fn turn_id(&self) -> Option<&str> {
        match self {
            Self::Message(m) => m.turn_id.as_deref(),
            Self::Activity(a) => a.turn_id.as_deref(),
        }
    }
    pub fn agent_id(&self) -> Option<&str> {
        match self {
            Self::Message(m) => m.agent_id.as_deref(),
            Self::Activity(a) => a.agent_id.as_deref(),
        }
    }
    pub fn created_at(&self) -> &str {
        match self {
            Self::Message(m) => &m.created_at,
            Self::Activity(a) => &a.created_at,
        }
    }
    pub fn updated_at(&self) -> &str {
        match self {
            Self::Message(m) => &m.updated_at,
            Self::Activity(a) => &a.updated_at,
        }
    }
    /// The message, or `None` for an activity.
    pub const fn as_message(&self) -> Option<&Rc<ThreadMessageItem>> {
        match self {
            Self::Message(m) => Some(m),
            Self::Activity(_) => None,
        }
    }
    /// The activity, or `None` for a message.
    pub const fn as_activity(&self) -> Option<&Rc<ThreadActivityItem>> {
        match self {
            Self::Activity(a) => Some(a),
            Self::Message(_) => None,
        }
    }
    /// The same object, as TS's `===`.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Message(a), Self::Message(b)) => Rc::ptr_eq(a, b),
            (Self::Activity(a), Self::Activity(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl From<ThreadMessageItem> for ThreadItem {
    fn from(message: ThreadMessageItem) -> Self {
        Self::Message(Rc::new(message))
    }
}

impl From<ThreadActivityItem> for ThreadItem {
    fn from(activity: ThreadActivityItem) -> Self {
        Self::Activity(Rc::new(activity))
    }
}

impl From<Rc<ThreadMessageItem>> for ThreadItem {
    fn from(message: Rc<ThreadMessageItem>) -> Self {
        Self::Message(message)
    }
}

impl From<Rc<ThreadActivityItem>> for ThreadItem {
    fn from(activity: Rc<ThreadActivityItem>) -> Self {
        Self::Activity(activity)
    }
}

/// [`ThreadActivityPayloadFields::question_answer`]: the folded-out answered-question row (§7.3).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivityQuestionAnswer {
    #[serde(default, deserialize_with = "lenient")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub answers: Map<String, Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub question_text_by_id: Option<IndexMap<String, String>>,
}

/// [`ThreadActivityPayloadFields::agent_spawn`]. Stores **only ids**: the label, live flag and member list resolve from the
/// roster model at render time, because a persisted count goes stale the moment a member finishes (§7.6).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivityAgentSpawn {
    #[serde(default, deserialize_with = "lenient")]
    pub workflow_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub agent_task_ids: Vec<String>,
}

/// The payload fields §5.6's slimming allow-list guarantees survive onto the wire, and therefore the only ones the §7.3
/// presentation resolver may read. Everything is optional: a row written by an older adapter still renders.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivityPayloadFields {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    /// Stable across the in-progress and completed updates of ONE tool call.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Canonical approval kind; the raw `request_type` is persisted beside it (§5.1).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<ProviderRequestKind>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub request_type: Option<CanonicalRequestType>,
    /// Set on the folded-out answered-question row (§7.3).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub question_answer: Option<ThreadActivityQuestionAnswer>,
    /// Present on agent-spawn rows.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent_spawn: Option<ThreadActivityAgentSpawn>,
    /// A one-line provider summary on a task row, and, on a `context-compaction` row, the whole summary the provider wrote
    /// in place of what it dropped (§7.3). Subject to the same §5.6 wire cap as every other string, which is what
    /// `truncated` reports.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// On an agent's `task.started` row: the prompt that launch was given, verbatim, for the top of its drill-in (§7.6).
    /// Subject to the §5.6 wire cap: `truncated` then says `GET …/items/:itemId` holds the stored value.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The STORED prompt is itself cut, at `TASK_PROMPT_MAX_CHARS` (ingestion's bound at rest): no read of THIS row has the
    /// rest. The launching call's completed row may.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_truncated: Option<bool>,
    /// True when the full payload was truncated and `GET …/items/:itemId` has more.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// The three fields of a `goal.updated` row (goals §4.3), its whole `GoalUpdatedPayload`. Read them through
    /// `parse_goal_updated_payload`, never raw.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub goal: Option<Option<AgentGoal>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub change: Option<AgentGoalChange>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub previous: Option<AgentGoal>,
}

// --- Turns (§5.1) ---

rt::string_enum! {
    /// The turn state machine: [`RuntimeTurnState`] plus `Pending`, the row between a `/turn` command and the provider's
    /// first `turn.started` (it has no turn id yet), and `Running`. A turn is settled **by the fold from session status**,
    /// not by `turn.completed`, which is what keeps a late checkpoint or diff from extending the recorded duration (§5.1).
    /// A state this build does not know reads as `Running`: like it, not one of the settled.
    #[derive(Default)]
    pub enum TurnState {
        Pending = "pending",
        #[default]
        Running = "running",
        Completed = "completed",
        Failed = "failed",
        Interrupted = "interrupted",
        Cancelled = "cancelled",
        ..Unknown
    }
}

impl TurnState {
    /// `SETTLED_TURN_STATES.has(state)`.
    pub const fn is_settled(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Interrupted | Self::Cancelled)
    }
}

impl From<RuntimeTurnState> for TurnState {
    fn from(state: RuntimeTurnState) -> Self {
        match state {
            RuntimeTurnState::Completed => Self::Completed,
            RuntimeTurnState::Failed => Self::Failed,
            RuntimeTurnState::Interrupted => Self::Interrupted,
            RuntimeTurnState::Cancelled => Self::Cancelled,
        }
    }
}

/// The states a turn ends in; [`TurnState::is_settled`] tests for one.
pub const SETTLED_TURN_STATES: [TurnState; 4] = [TurnState::Completed, TurnState::Failed, TurnState::Interrupted, TurnState::Cancelled];

/// One turn of a thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct Turn {
    /// The provider's own turn id, stringified, never host-minted. `None` while pending.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub state: TurnState,
    /// Turn count this turn's checkpoint pair is keyed by (§5.4); `None` before capture.
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub turn_count: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub requested_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub assistant_message_id: Option<String>,
    /// The user message that opened this turn, when the host had one. Absent on a turn the host never saw a command for (a
    /// compaction, a continuation after a restart, a provider-initiated turn) and on a replayed turn whose prompt could not
    /// be identified. "Rewind to here" (§5.5) maps a user message to its turn through this and the turn's ORDER, never
    /// through the checkpoint list, which a non-git project, a failed capture or a resumed history leaves sparse.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub user_message_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The agent exchange this turn belongs to, when another chat (or Orquester on its behalf: a reply or merge delivery)
    /// caused it (unified MCP design 2026-10-15 §8.4). Absent on a user-authored turn, an external MCP client's, and every
    /// turn of a log written before the field.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<CausedBy>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<Option<String>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(Turn);

impl Turn {
    /// A turn with no times but `requested_at`, every optional field absent. The base for `Turn { …, ..Turn::new(…) }`.
    pub fn new(turn_id: Option<String>, state: TurnState, requested_at: impl Into<String>) -> Self {
        Turn {
            turn_id,
            state,
            turn_count: None,
            requested_at: requested_at.into(),
            started_at: None,
            completed_at: None,
            assistant_message_id: None,
            user_message_id: None,
            interaction_mode: None,
            model: None,
            token_usage: None,
            total_cost_usd: None,
            stop_reason: None,
            error_message: None,
            caused_by: None,
            origin: rt::Origin::new(),
        }
    }
}

/// Which exchange of agent-caused turns a turn belongs to (§8.4): the chat whose tool caused it, the exchange id (the first
/// agent-caused turn of a chain minted it) and the hop: 1 for the first agent-caused turn after a user-authored one, +1 per
/// caused turn. `TurnCommandBody.causedBy` carries it to the host; [`Turn::caused_by`] keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct CausedBy {
    /// The chat whose tool caused the turn (for a delivery: the chat whose reply it carries).
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub exchange_id: String,
    #[serde(default, deserialize_with = "lenient_int")]
    pub hop: i64,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(CausedBy);

/// The compact turn row every ambient surface reads off `SessionSummary` (§6.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct LatestTurnSummary {
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub state: TurnState,
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(LatestTurnSummary);

// --- Checkpoints (§5.4) ---

/// One file a turn changed.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct CheckpointFile {
    #[serde(default, deserialize_with = "lenient")]
    pub path: String,
    #[serde(default, deserialize_with = "lenient_int")]
    pub additions: i64,
    #[serde(default, deserialize_with = "lenient_int")]
    pub deletions: i64,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(CheckpointFile);

rt::string_enum! {
    /// `Missing` never clobbers a captured `Ready` checkpoint (§5.4).
    /// What does not read is not `Ready`.
    #[derive(Default)]
    pub enum CheckpointStatus {
        Ready = "ready",
        #[default]
        Missing = "missing",
        Error = "error",
        ..Unknown
    }
}

/// One captured turn boundary. The ref is `refs/orquester/checkpoints/<base64url(threadId)>/turn/<n>`, never the user's
/// branch, HEAD or visible reflog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct Checkpoint {
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_int")]
    pub checkpoint_turn_count: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub checkpoint_ref: String,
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
rt::as_read!(Checkpoint);

// --- Pending requests (§5.1: derived from the activity fold, never stored) ---

/// An approval the provider waits on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PendingApproval {
    #[serde(default, deserialize_with = "lenient")]
    pub request_id: String,
    #[serde(default = "permission", deserialize_with = "read_request_kind")]
    pub request_kind: ProviderRequestKind,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Why the provider asked (`RequestOpenedPayload.reason`); absent when it did not say.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The subagent that asked (`RequestOpenedPayload.requestingAgentId`); absent for the main agent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub requesting_agent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// The tool call this request gates, when the adapter knows it. Stable across that call's in-progress and completed
    /// updates (§5.1), so the card can join the approval to its `item.started` activity and show the paths and diff it is
    /// about to approve.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// Absent ⇒ the UI offers §4.3's default four.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ApprovalOption>>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(PendingApproval);

rt::string_enum! {
    /// [`PendingUserInput::response_mode`].
    pub enum UserInputResponseMode { Message = "message" }
}

/// A question the provider asked.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PendingUserInput {
    #[serde(default, deserialize_with = "lenient")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub questions: Vec<UserInputQuestion>,
    /// **How this question is answered**, carried as a first-class contract field rather than re-derived by each consumer
    /// (§6.2). `Message` (Codex `delivery: "async"`) means the provider parked NO request: the answer is an ordinary user
    /// message steered into the turn, and the question may outlive the turn that asked it. Absent means a native protocol
    /// callback: the provider is blocked until it gets a reply.
    ///
    /// Four behaviours read it and must never disagree: `/dismiss` legality, the terminal-turn cleanup (only NON-message
    /// requests are force-resolved), settle eligibility, and the turn-pause gate (an async question never parks the turn).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub response_mode: Option<UserInputResponseMode>,
    /// `response_mode == Some(Message)`, kept as the boolean every card already branches on. Derived, never independently
    /// authored.
    #[serde(default, deserialize_with = "lenient")]
    pub dismissible: bool,
    /// The turn this question was asked in, or null when it was asked outside one. What the terminal-turn cleanup scopes
    /// itself by.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Option<String>>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(PendingUserInput);

/// What a thread waits on.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PendingRequests {
    #[serde(default, deserialize_with = "lenient_vec")]
    pub approvals: Vec<PendingApproval>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub user_inputs: Vec<PendingUserInput>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(PendingRequests);

// --- Roster (§7.6) ---

/// The roster uses [`RuntimeTaskStatus`]'s eight names and no other. A `task.completed {status: "stopped"}` folds to
/// `Interrupted`.
pub type RuntimeSubagentStatus = RuntimeTaskStatus;

/// The statuses a row ends in.
pub const TERMINAL_SUBAGENT_STATUSES: [RuntimeSubagentStatus; 4] =
    [RuntimeTaskStatus::Completed, RuntimeTaskStatus::Failed, RuntimeTaskStatus::Cancelled, RuntimeTaskStatus::Interrupted];

/// Active = the user may still need to care while it runs. `Idle` is settled-ish but resumable; `Waiting` counts as active
/// because it needs the user. The three in-flight statuses all present as one steady "working" look (§7.6).
pub const ACTIVE_SUBAGENT_STATUSES: [RuntimeSubagentStatus; 3] =
    [RuntimeTaskStatus::Pending, RuntimeTaskStatus::Running, RuntimeTaskStatus::Waiting];

/// What a roster row spent.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SubagentUsage {
    #[serde(default, deserialize_with = "lenient_int")]
    pub total_tokens: i64,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<i64>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(SubagentUsage);

/// One line of a roster row's recent activity.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SubagentActivityEntry {
    #[serde(default, deserialize_with = "lenient")]
    pub at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub summary: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(SubagentActivityEntry);

rt::string_enum! {
    /// [`RuntimeSubagent::kind`]. `Loop` and `Goal` are rows that DRIVE work rather than do it: a provider's scheduled prompt
    /// (task type `scheduled`, a Grok `/loop`) and, legacy only, an autonomous goal. Their fires, turns and agents are the
    /// work, each on rows of its own; these are background rows, never shells, and never counted as work. No adapter writes a
    /// `Goal` row since 2026-09-27: the kind only reads the rows a 2026-09-26/27 build wrote, which logs keep.
    /// A kind this build does not know reads as `Subagent`.
    #[derive(Default)]
    pub enum RuntimeSubagentKind {
        #[default]
        Subagent = "subagent",
        SubagentBatch = "subagent_batch",
        Workflow = "workflow",
        WorkflowAgent = "workflow_agent",
        Loop = "loop",
        Goal = "goal",
    }
}

rt::string_enum! {
    /// [`RuntimeSubagent::agent_kind`]. `Background` rows are listed too (§7.6, differs from T3).
    #[derive(Default)]
    pub enum RuntimeSubagentAgentKind {
        #[default]
        Agent = "agent",
        Background = "background",
    }
}

/// One row of the roster.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct RuntimeSubagent {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: RuntimeSubagentKind,
    #[serde(default, deserialize_with = "lenient")]
    pub agent_kind: RuntimeSubagentAgentKind,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub role: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub effort: Option<String>,
    #[serde(default = "idle", deserialize_with = "read_task_status")]
    pub status: RuntimeSubagentStatus,
    #[serde(default, deserialize_with = "lenient_int")]
    pub activation_count: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub usage: Option<SubagentUsage>,
    #[serde(default, deserialize_with = "lenient")]
    pub progress: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub last_tool_name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub result: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub error: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub output_file: Option<String>,
    /// A background shell's exit code once it settled; `None` for agents and for a shell still running or one whose provider
    /// never said.
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub exit_code: Option<i64>,
    /// Whether the task ran detached from its launching tool call (§7.6). `None` when the provider never said: an older row,
    /// or an adapter without the notion.
    #[serde(default, deserialize_with = "lenient")]
    pub is_backgrounded: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    pub parent_agent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub agent_index: Option<i64>,
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub phase_index: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub phase_title: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub attempt: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub workflow_name: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub phases: Vec<TaskWorkflowPhase>,
    #[serde(default, deserialize_with = "lenient")]
    pub run_handles: Option<TaskRunHandles>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub recent_activity: Vec<SubagentActivityEntry>,
    /// First retained observation: the roster's stable display order.
    #[serde(default, deserialize_with = "lenient")]
    pub first_seen_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub updated_at: String,
    /// The run's stop was the adapter's, at an end its process outlived (a deploy, a restart, a crash; Grok), and `result` is
    /// the note saying so. Present only then, and dropped by a new run.
    /// Last although TS declares it earlier: the fold adds it to a finished row, so it is the last key of the JSON.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub left_running: Option<bool>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(RuntimeSubagent);

rt::string_enum! {
    /// [`AgentPanelWorkflowPhase::state`]: `Done` = every member settled; `Running` = any active.
    pub enum AgentPanelPhaseState {
        Pending = "pending",
        Running = "running",
        Done = "done",
    }
}

/// One phase of an [`AgentPanelWorkflowGroup`], with its members.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPanelWorkflowPhase {
    #[serde(with = "rt::serde_ext::int")]
    pub index: i64,
    pub title: String,
    pub members: Vec<Rc<RuntimeSubagent>>,
    pub state: AgentPanelPhaseState,
    #[serde(with = "rt::serde_ext::int")]
    pub active_count: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub settled_count: i64,
}

/// A workflow and its members, by phase.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPanelWorkflowGroup {
    pub workflow: Rc<RuntimeSubagent>,
    pub phases: Vec<AgentPanelWorkflowPhase>,
    /// Members with no resolvable phase render under the workflow.
    pub unphased_members: Vec<Rc<RuntimeSubagent>>,
}

/// The roster grouped for the panel. `Default` is the empty model.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPanelModel {
    pub workflows: Vec<AgentPanelWorkflowGroup>,
    pub direct_agents: Vec<Rc<RuntimeSubagent>>,
    #[serde(with = "rt::serde_ext::int")]
    pub running_count: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub waiting_count: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub idle_count: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub settled_count: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub total_tokens: i64,
    pub has_agents: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub live_count: i64,
}

/// At most this many rows are retained, evicting live last, newest-settled first (§7.6).
pub const ROSTER_LIMIT: usize = 100;

// --- The §6.3 read ---

/// `GET /api/sessions/:id/thread` (§6.3), and the body of a `snapshot` stream frame.
///
/// `seq` is the **floor, not the ceiling**: the lowest sequence every projection in it has been folded to, so a snapshot
/// never claims to be newer than its least-advanced part and a client resuming from it cannot skip an event (§6.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadSnapshotPayload {
    pub head: ThreadHead,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub items: Vec<ThreadItem>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub turns: Vec<Turn>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub checkpoints: Vec<Checkpoint>,
    #[serde(default, deserialize_with = "lenient")]
    pub pending: PendingRequests,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub roster: Vec<Rc<RuntimeSubagent>>,
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
    /// The provider's goal as the fold holds it (goals §4.4), null when the thread has none. Absent from a host that predates
    /// goals; a client reads that as null.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub goal: Option<Option<ThreadGoal>>,
    /// Pending approvals and questions someone already answered, the provider's resolution still on its way:
    /// `[requestId, answeredAt]`. Absent when there are none, and from a host that predates them.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub answered_approvals: Option<Vec<(String, String)>>,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub answered_questions: Option<Vec<(String, String)>>,
    /// Where the retained window ends and the indexed history begins: what a client needs to offer "load older turns".
    /// Absent from a host that predates the index; a client then offers nothing.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub history: Option<ThreadHistoryBounds>,
    /// The agents whose on-demand rows this snapshot left out (`agent_rows`), sorted: only on a read that opted in
    /// (`?agentRows=on-demand`) and only when it left any out. Their drill-ins need `POST …/agent-rows` first; nothing else
    /// the client derives reads those rows. Absent = every row is here.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub omitted_agent_ids: Option<Vec<String>>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadSnapshotPayload);

/// The history boundary stamped on a snapshot. `has_older` is the only field a client branches on; `before_cursor` is the
/// opaque cursor of the FIRST older page (the turns just below the retained window, or, on a bounded snapshot
/// (`ThreadReadWindow` `"recent"`), just below the turns it kept whole), and the ordinals are for copy ("turn 12 of 87").
/// `indexed: Some(false)` means the host has no usable index right now: nothing older can be offered, whatever the log holds.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadHistoryBounds {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub indexed: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    pub has_older: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub before_cursor: Option<String>,
    /// Ordinal (1-based, by ORDER of started turns) of the oldest turn still in the window.
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub oldest_retained_ordinal: Option<i64>,
    /// How many started turns the index knows for this thread.
    #[serde(default, deserialize_with = "lenient_int")]
    pub total_turns: i64,
    /// On a bounded snapshot whose window the host cut above its own boundary (`ThreadReadWindow` `"recent"`): the cursor of
    /// that cut, `before_cursor` as the snapshot sent it. A client whose window has evicted rows since asks its first older
    /// page without a cursor; it sends this as `windowCut` so that page never ends below the cut, and keeps it with the
    /// window it describes after `before_cursor` is dropped. Absent from every other snapshot and from an older host.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub window_cut: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ThreadHistoryBounds);

#[cfg(test)]
#[path = "thread_test.rs"]
mod thread_test;
