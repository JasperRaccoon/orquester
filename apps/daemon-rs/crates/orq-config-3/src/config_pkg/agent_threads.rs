//! Port of packages/config/src/index.ts: the agent host's persisted records: the host registry, the thread head
//! (`meta.json`), `binding.json`, `receipts.json`, the event envelope and `fork-handoff.json`.
//!
//! These mirror `ThreadHead` / `CommandReceipt` in `@orquester/api`'s `agent-chat` module: the API types carry the docs, these
//! carry the validation; keep the two in step by hand.
//!
//! ROLLBACK BOUNDARY: rolling the deploy back rolls back code, never `<appdir>/daemon/agent/threads/`. Add optional fields,
//! never required ones, and never repurpose a name: a head written by a newer host must still decode here.
use super::sessions::{AGENT_CHAT_HOME_SCHEMA, AgentChatHome, THREAD_LINEAGE_RECORD_SCHEMA, ThreadLineageRecord, flag, or_absent, readable_entries};
use orq_config_1::config_pkg::workflows::AgentModelOptionValue;
use rt::json::{self, Value};
use rt::string_enum;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, z};

type Map = json::Map<String, Value>;

// The host registry (`agent_host_registry_path`)

string_enum! {
    /// `Starting`: spawned, not yet ready (a daemon that crashed here finds a host that may or may not have come up);
    /// `Primary`: takes every new thread; `Retiring`: keeps only `owned_thread_ids`.
    pub enum AgentHostRole {
        Starting = "starting",
        Primary = "primary",
        Retiring = "retiring",
    }
}

zod::schema! {
    pub static AGENT_HOST_REGISTRY_ENTRY_SCHEMA = z::object([
        ("generation", z::number().int().nonnegative()),
        ("role", z::enum_(["starting", "primary", "retiring"])),
        ("retiringSince", z::string().nullable().optional()),
        ("ownedThreadIds", z::array(z::string()).optional()),
    ])
    .passthrough();

    /// Readers keep entries they cannot parse out of the live set but preserve unknown fields when rewriting.
    pub static AGENT_HOST_REGISTRY_SCHEMA =
        z::object([("hosts", z::array(z::unknown())), ("pendingAdoptions", or_absent(z::array(z::string())))]).passthrough();
}

/// One host generation in the registry file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AgentHostRegistryEntry {
    #[serde(with = "rt::serde_ext::int")]
    pub generation: i64,
    pub role: AgentHostRole,
    /// ISO time the host began retiring; the retirement cap counts from it.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub retiring_since: Option<Option<String>>,
    /// A retiring host's last known owned set: what the primary adopts if that host is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_thread_ids: Option<Vec<String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(AgentHostRegistryEntry: ["generation", "role", "retiringSince", "ownedThreadIds", "socket", "tokenPath", "tmuxSession"]);

/// The registry file (`AGENT_HOST_REGISTRY_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostRegistry {
    /// Each read on its own with `AGENT_HOST_REGISTRY_ENTRY_SCHEMA`.
    pub hosts: Vec<Value>,
    /// Threads a retiring host released (or that a gone host owned) whose adoption by the primary has not completed yet: a
    /// daemon that dies before it does adopts them at boot. A malformed value reads as none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_adoptions: Option<Vec<String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

// The thread head

string_enum! {
    /// Permission mode. Mirrors `AgentRuntimeMode` in `@orquester/api`.
    pub enum AgentRuntimeMode {
        ApprovalRequired = "approval-required",
        AutoAcceptEdits = "auto-accept-edits",
        Auto = "auto",
        FullAccess = "full-access",
    }
}
string_enum! {
    /// Chat adapters.
    pub enum AgentAdapterId {
        Claude = "claude",
        Codex = "codex",
        Opencode = "opencode",
        Grok = "grok",
        Antigravity = "antigravity",
    }
}
string_enum! {
    /// `Idle` exists only on the head: a thread that has no session yet.
    #[derive(Default)]
    pub enum AgentThreadSessionStatus {
        #[default]
        Idle = "idle",
        Starting = "starting",
        Ready = "ready",
        Running = "running",
        Stopped = "stopped",
        Error = "error",
    }
}
string_enum! {
    /// `ContinuationStoppedWorkRecord["kind"]`.
    pub enum ContinuationStoppedWorkKind {
        Subagent = "subagent",
        Background = "background",
    }
}
string_enum! {
    /// How a fork was carried over.
    pub enum AgentForkStrategy {
        Native = "native",
        Transcript = "transcript",
        Empty = "empty",
        Unavailable = "unavailable",
    }
}

/// One task of `meta.json`'s `pendingWake` (`PendingWakeTask` in `@orquester/api`).
fn pending_wake_task_schema() -> Schema {
    z::object([
        ("taskId", z::string().min(1)),
        ("status", z::string().min(1)),
        ("completedAt", z::string()),
        ("title", or_absent(z::string())),
        ("taskType", or_absent(z::string())),
        ("result", or_absent(z::string())),
        ("outputFile", or_absent(z::string())),
        ("exitCode", or_absent(z::number())),
    ])
}
fn continuation_stopped_work_schema() -> Schema {
    z::object([("name", z::string().min(1)), ("kind", z::enum_(["subagent", "background"]))])
}
fn auto_continue_schema() -> Schema {
    z::object([("turnId", z::string().min(1)), ("at", z::string().min(1))])
}

zod::schema! {
    pub static AGENT_RUNTIME_MODE_SCHEMA = z::enum_(["approval-required", "auto-accept-edits", "auto", "full-access"]);

    pub static AGENT_ADAPTER_ID_SCHEMA = z::enum_(["claude", "codex", "opencode", "grok", "antigravity"]);

    pub static AGENT_MODEL_SELECTION_SCHEMA = z::object([
        ("instanceId", z::string().optional()),
        ("model", z::string()),
        ("options", z::array(z::object([("id", z::string()), ("value", z::union([z::string(), z::boolean()]))])).optional()),
    ]);

    pub static AGENT_THREAD_SESSION_STATUS_SCHEMA = z::enum_(["idle", "starting", "ready", "running", "stopped", "error"]);

    pub static AGENT_THREAD_SESSION_SCHEMA = z::object([
        ("status", AGENT_THREAD_SESSION_STATUS_SCHEMA.clone()),
        ("resumeCursor", z::unknown().optional()),
        ("providerThreadId", z::string().optional()),
        ("activeTurnId", z::string().nullable().default(Value::Null)),
        ("lastError", z::string().optional()),
    ]);

    /// `meta.json`. Every mark below the session block is additive (an older build strips it) and read with a fallback: a
    /// malformed value is no mark, never an unreadable thread. Every kept key must be listed: the object strips unknown ones.
    pub static AGENT_THREAD_HEAD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("projectPath", z::string()),
        ("cwd", z::string()),
        ("title", z::string()),
        ("adapter", AGENT_ADAPTER_ID_SCHEMA.clone()),
        ("refId", z::string()),
        ("accountId", z::string()),
        ("home", AGENT_CHAT_HOME_SCHEMA.clone()),
        ("modelSelection", AGENT_MODEL_SELECTION_SCHEMA.clone()),
        ("runtimeMode", AGENT_RUNTIME_MODE_SCHEMA.clone()),
        ("session", AGENT_THREAD_SESSION_SCHEMA.clone()),
        ("turnCount", z::number().int().nonnegative().default(0)),
        ("seq", z::number().int().nonnegative().default(0)),
        (
            "continueAfterRestart",
            z::object([
                ("turnId", z::string().min(1)),
                ("prepared", z::boolean().optional()),
                ("markedAt", or_absent(z::string())),
                ("crashAttempt", or_absent(z::number().int().positive())),
                ("revival", flag()),
                ("stoppedWork", or_absent(readable_entries(continuation_stopped_work_schema()))),
                ("moreStoppedWork", or_absent(z::number().int().nonnegative())),
                ("requestCancelled", flag()),
            ])
            .optional(),
        ),
        ("backgroundWorkLive", flag()),
        ("autoContinues", or_absent(readable_entries(auto_continue_schema()))),
        ("crashResumedTurn", or_absent(z::object([("turnId", z::string().min(1)), ("attempt", z::number().int().positive())]))),
        (
            "pendingWake",
            or_absent(z::object([
                ("since", z::string().min(1)),
                ("tasks", readable_entries(pending_wake_task_schema())),
                ("moreTasks", or_absent(z::number().int().nonnegative())),
                ("prepared", or_absent(z::boolean())),
                ("attempt", or_absent(z::number().int().positive())),
            ])),
        ),
        ("resumeGoalAfterRestart", flag()),
        ("goalHeldForHandover", flag()),
        ("lineage", or_absent(THREAD_LINEAGE_RECORD_SCHEMA.clone())),
        ("forkStrategy", or_absent(z::enum_(["native", "transcript", "empty", "unavailable"]))),
        ("profileId", or_absent(z::string().min(1).max(128))),
        ("boxId", or_absent(z::string().min(1).max(128))),
        ("createdAt", z::string()),
        ("updatedAt", z::string()),
    ]);
}

/// `AgentModelSelection["options"][number]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentModelSelectionOption {
    pub id: String,
    pub value: AgentModelOptionValue,
}
/// The model a thread runs, with its options.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelSelection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<AgentModelSelectionOption>>,
}

/// `AgentThreadHead["session"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentThreadSessionRecord {
    pub status: AgentThreadSessionStatus,
    /// Adapter-owned blob; a cursor failing its own shape check means "no resume".
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_thread_id: Option<String>,
    pub active_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// One subagent or background command a restart stopped (`ContinuationStoppedWork`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinuationStoppedWorkRecord {
    pub name: String,
    pub kind: ContinuationStoppedWorkKind,
}

/// `AgentThreadHead["continueAfterRestart"]`: a TURN ID, never a boolean, so a marker left over from an older turn is ignored
/// rather than replaying the wrong work.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinueAfterRestartRecord {
    pub turn_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared: Option<bool>,
    /// A stamp that is not a string reads as none: the marker an older host wrote, under its older rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marked_at: Option<String>,
    /// Crash-safe resume: the attempt count of a prepared automatic resume. Unreadable: a first attempt.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub crash_attempt: Option<i64>,
    /// A revival: no turn was cut. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revival: Option<bool>,
    /// What the stop killed; an unreadable entry is dropped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_work: Option<Vec<ContinuationStoppedWorkRecord>>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub more_stopped_work: Option<i64>,
    /// Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_cancelled: Option<bool>,
}

/// One automatic continue turn (`AutoContinue`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoContinueRecord {
    pub turn_id: String,
    pub at: String,
}

/// `AgentThreadHead["crashResumedTurn"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashResumedTurnRecord {
    pub turn_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub attempt: i64,
}

/// One task of `pending_wake`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingWakeTaskRecord {
    pub task_id: String,
    pub status: String,
    pub completed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<f64>,
}

/// `AgentThreadHead["pendingWake"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingWakeRecord {
    pub since: String,
    pub tasks: Vec<PendingWakeTaskRecord>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub more_tasks: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared: Option<bool>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
}

/// `meta.json`: a thread's head. Mirrors `ThreadHead` in `@orquester/api`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentThreadHead {
    pub id: String,
    pub project_path: String,
    pub cwd: String,
    pub title: String,
    pub adapter: AgentAdapterId,
    pub ref_id: String,
    pub account_id: String,
    pub home: AgentChatHome,
    pub model_selection: AgentModelSelection,
    pub runtime_mode: AgentRuntimeMode,
    pub session: AgentThreadSessionRecord,
    #[serde(with = "rt::serde_ext::int")]
    pub turn_count: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continue_after_restart: Option<ContinueAfterRestartRecord>,
    /// Background work runs in the thread, so a crash leaves it to revive. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_work_live: Option<bool>,
    /// The automatic continue turns in a row, for the loop cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_continues: Option<Vec<AutoContinueRecord>>,
    /// The continuation a host started after an unexpected stop, and how many in a row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crash_resumed_turn: Option<CrashResumedTurnRecord>,
    /// A background task's completion the agent has not picked up yet: the next host hands the agent its result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_wake: Option<PendingWakeRecord>,
    /// The deploy handover's mark on a thread whose goal was continuing: the next host resumes its provider session. Only
    /// `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_goal_after_restart: Option<bool>,
    /// The same mark for a goal a deploy's drain paused between its turns: the next host resumes the session AND the goal. Only
    /// `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_held_for_handover: Option<bool>,
    /// As `thread.created` recorded it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage: Option<ThreadLineageRecord>,
    /// Unreadable reads as none: the host then falls back to the `thread.forked` row the fold still holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_strategy: Option<AgentForkStrategy>,
    /// The Agent Profile the thread launches with; absent = Global.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// The box the thread was created in; absent = the daemon's own machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// The head, or `None` when it does not read: the caller marks THAT thread `error`; other threads and host startup go on.
pub fn parse_agent_thread_head(value: &Value) -> Option<AgentThreadHead> {
    AGENT_THREAD_HEAD_SCHEMA.safe_parse_as(value).ok()
}

// fork-handoff.json

zod::schema! {
    pub static FORK_HANDOFF_SCHEMA = z::object([
        ("version", z::literal(1)),
        ("parentThreadId", z::string().min(1)),
        ("transcript", z::string().min(1)),
        ("createdAt", z::string()),
        ("deliveredTurnId", or_absent(z::string().min(1))),
    ])
    .passthrough();
}

/// `fork-handoff.json`: the conversation a transcript-handoff fork owes its provider with the first message.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ForkHandoffRecord {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub parent_thread_id: String,
    pub transcript: String,
    pub created_at: String,
    /// The turn that carried the transcript. The record is kept for the child's lifetime: that turn failing, or a rewind
    /// dropping it, re-arms the handoff for the next message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_turn_id: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(ForkHandoffRecord: ["version", "parentThreadId", "transcript", "createdAt", "deliveredTurnId"]);

/// The handoff, or `None` for anything that does not read: the fork then runs without it, which the host reports.
pub fn parse_fork_handoff(value: &Value) -> Option<ForkHandoffRecord> {
    FORK_HANDOFF_SCHEMA.safe_parse_as(value).ok()
}

// binding.json

string_enum! {
    /// `AgentProviderSessionBinding["status"]`.
    #[derive(Default)]
    pub enum AgentProviderSessionBindingStatus {
        Starting = "starting",
        Ready = "ready",
        Running = "running",
        #[default]
        Stopped = "stopped",
        Error = "error",
    }
}

zod::schema! {
    pub static AGENT_PROVIDER_SESSION_BINDING_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("threadId", z::string().min(1)),
        ("adapter", AGENT_ADAPTER_ID_SCHEMA.clone()),
        ("adapterKey", z::string().nullable().default(Value::Null)),
        ("runtimeMode", AGENT_RUNTIME_MODE_SCHEMA.nullable().default(Value::Null)),
        ("providerInstanceId", z::string().nullable().default(Value::Null)),
        ("status", z::enum_(["starting", "ready", "running", "stopped", "error"]).default("stopped")),
        ("resumeCursor", z::unknown().optional()),
        ("providerThreadId", z::string().nullable().default(Value::Null)),
        ("lastSeenAt", z::string()),
    ]);
}

/// `binding.json`: the durable provider-session binding beside `meta.json`. Mirrors `ProviderSessionBinding` in
/// `@orquester/api`.
///
/// Deliberately NOT part of the event log: a `thread.session-set` names the whole session block, so an event that omits the
/// cursor can erase it. This file is only ever merged field-wise, so nothing can.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderSessionBinding {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub thread_id: String,
    pub adapter: AgentAdapterId,
    pub adapter_key: Option<String>,
    pub runtime_mode: Option<AgentRuntimeMode>,
    pub provider_instance_id: Option<String>,
    pub status: AgentProviderSessionBindingStatus,
    /// Adapter-owned blob. `Some(Value::Null)` is "no resumable session", never "unknown".
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
    pub provider_thread_id: Option<String>,
    pub last_seen_at: String,
}

/// A binding that does not decode is treated as absent (fall back to the head's cursor), never as an error.
pub fn parse_agent_provider_session_binding(value: &Value) -> Option<AgentProviderSessionBinding> {
    AGENT_PROVIDER_SESSION_BINDING_SCHEMA.safe_parse_as(value).ok()
}

// receipts.json

string_enum! {
    /// How a command was answered.
    pub enum AgentCommandReceiptStatus {
        Accepted = "accepted",
        Rejected = "rejected",
    }
}

zod::schema! {
    pub static AGENT_COMMAND_RECEIPT_STATUS_SCHEMA = z::enum_(["accepted", "rejected"]);

    pub static AGENT_COMMAND_RECEIPT_SCHEMA = z::object([
        ("commandId", z::string().min(1)),
        ("threadId", z::string().min(1)),
        ("seq", z::number().int().nonnegative()),
        ("status", AGENT_COMMAND_RECEIPT_STATUS_SCHEMA.clone()),
        ("acceptedAt", z::string()),
        ("error", z::object([("code", z::string()), ("message", z::string()), ("detail", z::unknown().optional())]).optional()),
    ]);

    pub static AGENT_RECEIPTS_FILE_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("receipts", z::array(AGENT_COMMAND_RECEIPT_SCHEMA.clone()).default(json!([]))),
    ]);
}

/// `AgentCommandReceipt["error"]`: the recorded rejection, replayed verbatim on a retry rather than re-run.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCommandReceiptError {
    pub code: String,
    pub message: String,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

/// One command receipt. It proves only that THIS exact command was handled, which is why `thread_id` is recorded: the same
/// `command_id` against a different thread is a hard conflict, never a replay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCommandReceipt {
    pub command_id: String,
    pub thread_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    pub status: AgentCommandReceiptStatus,
    pub accepted_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AgentCommandReceiptError>,
}

/// `receipts.json` holds at most this many entries, oldest evicted first.
pub const AGENT_RECEIPTS_RING_SIZE: usize = 500;

/// `receipts.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentReceiptsFile {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub receipts: Vec<AgentCommandReceipt>,
}

/// No receipts.
pub fn create_default_agent_receipts_file() -> AgentReceiptsFile {
    AgentReceiptsFile { version: 1, receipts: vec![] }
}

zod::schema! {
    static AGENT_RECEIPTS_FILE_OUTER_SCHEMA =
        z::object([("version", z::literal(1).default(1)), ("receipts", z::array(z::unknown()).default(json!([])))]);
}

/// Entry-wise tolerant, and empty on an unusable file: a receipt ring is a de-duplication cache, so losing it costs at most
/// one replayed command, never a thread.
pub fn parse_agent_receipts_file(value: &Value) -> AgentReceiptsFile {
    let Ok(outer) = AGENT_RECEIPTS_FILE_OUTER_SCHEMA.safe_parse(value) else { return create_default_agent_receipts_file() };
    let entries = outer.get("receipts").and_then(Value::as_array).into_iter().flatten();
    let mut receipts: Vec<AgentCommandReceipt> = entries.filter_map(|entry| AGENT_COMMAND_RECEIPT_SCHEMA.safe_parse_as(entry).ok()).collect();
    receipts.drain(..receipts.len().saturating_sub(AGENT_RECEIPTS_RING_SIZE));
    AgentReceiptsFile { version: 1, receipts }
}

// events.ndjson

zod::schema! {
    pub static AGENT_DOMAIN_EVENT_METADATA_SCHEMA = z::object([
        ("providerTurnId", z::string().optional()),
        ("providerItemId", z::string().optional()),
        ("adapterKey", z::string().optional()),
        ("requestId", z::string().optional()),
        ("ingestedAt", z::string().optional()),
    ])
    .passthrough();

    /// **`type` is an open string, deliberately.** Events appended by a NEWER host stay on disk and an older host must still
    /// fold them: a type this build does not know folds to a no-op that still advances `seq`. Truncation is reserved for
    /// malformed JSON or a missing envelope field.
    pub static AGENT_DOMAIN_EVENT_ENVELOPE_SCHEMA = z::object([
        ("seq", z::number().int().positive()),
        ("eventId", z::string().min(1)),
        ("threadId", z::string().min(1)),
        ("type", z::string().min(1)),
        ("payload", z::unknown()),
        ("occurredAt", z::string()),
        ("commandId", z::string().nullable().default(Value::Null)),
        ("causationEventId", z::string().nullable().default(Value::Null)),
        ("metadata", AGENT_DOMAIN_EVENT_METADATA_SCHEMA.default(json!({}))),
    ]);
}

/// `AgentDomainEventEnvelope["metadata"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDomainEventMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ingested_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One line of a thread's log.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDomainEventEnvelope {
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    pub event_id: String,
    pub thread_id: String,
    pub r#type: String,
    /// `None`: the line has no `payload` key.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    pub occurred_at: String,
    pub command_id: Option<String>,
    pub causation_event_id: Option<String>,
    pub metadata: AgentDomainEventMetadata,
}

/// The event, or `None`: a malformed line TRUNCATES the fold at that point, it never discards the file and never fails the
/// host. An unknown `type` is NOT malformed.
pub fn parse_agent_domain_event(value: &Value) -> Option<AgentDomainEventEnvelope> {
    AGENT_DOMAIN_EVENT_ENVELOPE_SCHEMA.safe_parse_as(value).ok()
}
