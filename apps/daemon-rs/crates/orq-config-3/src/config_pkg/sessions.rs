//! Port of packages/config/src/index.ts: `sessions.json`, the daemon's index of live sessions.
//!
//! Used to reattach PTYs and chat tabs after a restart. The tmux server is the source of truth for "is the command still
//! running?"; this file remembers tab metadata (title / order / project) that tmux doesn't track. The chat blocks are tolerant:
//! a field that does not read falls back on its own, and the passthrough ones keep unknown fields across a rewrite.
use rt::json::{self, Value};
use rt::{re, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, UNDEFINED, Val, z};

type Map = json::Map<String, Value>;

string_enum! {
    /// Which home dir an agent-chat thread's provider child runs under. Mirrors `AgentConversationHome`. A record written while
    /// the removed model proxy existed may say `"cliproxy"`; the schema reads it as the system home.
    #[derive(Default)]
    pub enum AgentChatHome {
        #[default]
        System = "system",
        Account = "account",
    }
}

string_enum! {
    /// `ChatUsageLimitRecord["autoResume"]`.
    #[derive(Default)]
    pub enum ChatUsageLimitAutoResume {
        Armed = "armed",
        Resuming = "resuming",
        #[default]
        Off = "off",
        Unscheduled = "unscheduled",
    }
}
string_enum! {
    /// `ChatUsageLimitRecord["action"]["kind"]`.
    pub enum ChatUsageLimitActionKind {
        Resume = "resume",
        Switch = "switch",
    }
}
string_enum! {
    /// `ChatUsageLimitRecord["kind"]`; absent: a usage limit.
    pub enum ChatUsageLimitKind {
        Overloaded = "overloaded",
    }
}
string_enum! {
    /// `ChatBusySwitchRecord["step"]`.
    pub enum ChatBusySwitchStep {
        Stopping = "stopping",
        Settling = "settling",
        Switching = "switching",
        Continuing = "continuing",
    }
}
string_enum! {
    /// `ChatBusySwitchRecord["goal"]`.
    pub enum ChatBusySwitchGoal {
        Continuing = "continuing",
        Held = "held",
    }
}
string_enum! {
    /// A turn's interaction mode.
    #[derive(Default)]
    pub enum InteractionModeRecord {
        #[default]
        Default = "default",
        Plan = "plan",
    }
}
string_enum! {
    /// `ScheduledPromptRecord["state"]`.
    #[derive(Default)]
    pub enum ScheduledPromptState {
        #[default]
        Scheduled = "scheduled",
        Waiting = "waiting",
        Sending = "sending",
        Failed = "failed",
    }
}
string_enum! {
    /// How a chat came from its parent. `Opened`: a chat another chat opened through `create_session` without `delegate`.
    pub enum ThreadLineageRelation {
        Fork = "fork",
        Delegate = "delegate",
        Opened = "opened",
    }
}
string_enum! {
    /// `SessionRecord["kind"]`.
    pub enum SessionRecordKind {
        Shell = "shell",
        Agent = "agent",
        AgentChat = "agent-chat",
        Ide = "ide",
        FileExplorer = "file-explorer",
        Browser = "browser",
    }
}

/// Whether the text is a time `Date.parse` reads.
fn parses_as_time(value: &Val) -> bool {
    rt::date::parse(value.str()).is_finite()
}
/// An ISO time that parses, else null (a value that does not read is no time, never the record).
fn iso_time_or_null() -> Schema {
    z::string().max(64).nullable().transform(|v| if !v.is_null() && parses_as_time(&v) { v } else { Value::Null.into() }).catch(Value::Null)
}
/// `z.literal(true).optional().catch(undefined)`: anything but `true` reads as absent.
pub(super) fn flag() -> Schema {
    z::literal(true).optional().catch(UNDEFINED)
}
/// `schema.optional().catch(undefined)`: a value that does not read is dropped on its own.
pub(super) fn or_absent(schema: Schema) -> Schema {
    schema.optional().catch(UNDEFINED)
}
fn id_text() -> Schema {
    z::string().min(1).max(200)
}
fn owner_id() -> Schema {
    z::string().max(200).regex(re!(r"\S")).message("must not be blank")
}
fn lineage_id() -> Schema {
    z::string().min(1).max(200).regex(re!(r"\S")).message("must not be blank")
}
/// `z.array(z.unknown()).transform(flatMap)`: each entry parsed on its own, the ones that do not read dropped.
pub(super) fn readable_entries(entry: Schema) -> Schema {
    z::array(z::unknown()).transform(move |items| {
        let items = items.as_array().map(Vec::as_slice).unwrap_or_default();
        items.iter().filter_map(|item| entry.safe_parse(item).ok()).collect::<Vec<Value>>()
    })
}

zod::schema! {
    pub static AGENT_CHAT_HOME_SCHEMA =
        z::preprocess(|value| if value.as_str() == Some("cliproxy") { "system".into() } else { value }, z::enum_(["system", "account"]));

    pub static CHAT_USAGE_LIMIT_RECORD_SCHEMA = z::object([
        ("noticeId", id_text()),
        ("turnId", id_text().nullable().catch(Value::Null)),
        ("detectedAt", z::string().max(64)),
        ("limitedAt", z::string().max(64).catch("")),
        ("resetAt", iso_time_or_null()),
        ("accountId", z::string().max(200).catch("")),
        ("parked", z::boolean().catch(false)),
        ("autoResume", z::enum_(["armed", "resuming", "off", "unscheduled"]).catch("off")),
        ("resumeAt", iso_time_or_null()),
        ("userCancelled", flag()),
        ("message", or_absent(z::string().max(500))),
        (
            "action",
            or_absent(
                z::object([
                    ("kind", z::enum_(["resume", "switch"])),
                    ("commandId", id_text()),
                    ("accountId", or_absent(z::string().max(200))),
                    ("startedAt", z::string().max(64)),
                    ("automatic", or_absent(z::boolean())),
                    (
                        "replaced",
                        or_absent(
                            z::object([
                                ("autoResume", z::enum_(["armed", "resuming", "off", "unscheduled"])),
                                ("resumeAt", iso_time_or_null()),
                            ])
                            .passthrough(),
                        ),
                    ),
                ])
                .passthrough(),
            ),
        ),
        ("kind", or_absent(z::literal("overloaded"))),
    ])
    .passthrough();

    pub static CHAT_LIMIT_FAILOVER_RECORD_SCHEMA = z::object([
        ("fromAccountId", z::string().max(200)),
        ("toAccountId", z::string().max(200)),
        ("at", z::string().max(64)),
        ("automatic", z::boolean().catch(false)),
    ])
    .passthrough();

    pub static CHAT_BUSY_SWITCH_RECORD_SCHEMA = z::object([
        ("commandId", id_text()),
        ("fromAccountId", z::string().max(200).catch("")),
        ("toAccountId", z::string().max(200)),
        ("startedAt", z::string().max(64).refine(parses_as_time, ())),
        ("step", z::enum_(["stopping", "settling", "switching", "continuing"])),
        ("goal", z::enum_(["continuing", "held"]).nullable().catch(Value::Null)),
        ("nonce", or_absent(id_text())),
    ])
    .passthrough();

    pub static SCHEDULED_PROMPT_RECORD_SCHEMA = z::object([
        ("id", id_text()),
        ("createdAt", z::string().max(64).catch("")),
        ("sendAt", z::string().max(64).refine(parses_as_time, ())),
        ("input", z::string()),
        ("attachments", or_absent(z::array(z::object([("type", z::string()), ("id", z::string())]).passthrough()))),
        ("context", or_absent(z::array(z::object([("kind", z::string()), ("label", z::string())]).passthrough()))),
        ("interactionMode", or_absent(z::enum_(["default", "plan"]))),
        ("modelSelection", or_absent(z::object([("model", z::string())]).passthrough())),
        ("state", z::enum_(["scheduled", "waiting", "sending", "failed"]).catch("scheduled")),
        ("error", or_absent(z::string().max(2_000))),
        ("attempts", z::number().int().nonnegative().catch(0)),
    ])
    .passthrough();

    /// A chat's scheduled prompts: each record parsed on its own, the ones that do not read dropped.
    pub static SCHEDULED_PROMPTS_RECORD_SCHEMA = readable_entries(SCHEDULED_PROMPT_RECORD_SCHEMA.clone());

    pub static SESSION_CHAT_RECORD_SCHEMA = z::object([
        ("threadId", z::string().min(1)),
        ("accountId", z::string()),
        ("home", AGENT_CHAT_HOME_SCHEMA.clone()),
        ("lastSeq", z::number().int().nonnegative().default(0)),
        ("forkFingerprint", or_absent(z::string().max(2_000))),
        ("forkUnconfirmed", flag()),
        ("createUnconfirmed", flag()),
        ("profileId", or_absent(z::string().min(1).max(128))),
        ("unattended", flag()),
        ("usageLimit", or_absent(CHAT_USAGE_LIMIT_RECORD_SCHEMA.clone())),
        ("limitFailover", or_absent(CHAT_LIMIT_FAILOVER_RECORD_SCHEMA.clone())),
        ("accountSwitch", or_absent(CHAT_BUSY_SWITCH_RECORD_SCHEMA.clone())),
        ("scheduledPrompts", or_absent(SCHEDULED_PROMPTS_RECORD_SCHEMA.clone())),
    ]);

    pub static WORKFLOW_SESSION_OWNER_SCHEMA =
        z::object([("kind", z::literal("workflow")), ("workflowId", owner_id()), ("runId", owner_id()), ("nodeId", owner_id())]);

    pub static KNOWLEDGE_SESSION_OWNER_SCHEMA = z::object([("kind", z::literal("knowledge-indexer")), ("runId", owner_id())]);

    /// Every owner a chat tab may carry; the daemon validates a create's `owner` against it (400 `INVALID_OWNER`).
    pub static SESSION_OWNER_SCHEMA = z::union([WORKFLOW_SESSION_OWNER_SCHEMA.clone(), KNOWLEDGE_SESSION_OWNER_SCHEMA.clone()]);

    pub static THREAD_LINEAGE_RECORD_SCHEMA = z::object([
        ("parentThreadId", lineage_id()),
        ("relation", z::enum_(["fork", "delegate", "opened"])),
        ("forkedFrom", or_absent(z::object([("messageId", lineage_id()), ("turnId", lineage_id())]))),
        ("createdAt", z::string().catch("")),
        ("delegationDepth", or_absent(z::number().int().min(0).max(64))),
        ("agentCreated", flag()),
        ("workflowOwned", flag()),
        ("sourceAgent", or_absent(z::string().min(1).max(64).regex(re!(r"\S")))),
        ("sourceModel", or_absent(lineage_id())),
    ]);

    pub static SESSION_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("title", z::string()),
        ("order", z::number().int()),
        ("projectPath", z::string()),
        ("refId", z::string()),
        ("kind", z::enum_(["shell", "agent", "agent-chat", "ide", "file-explorer", "browser"])),
        ("cwd", z::string()),
        ("createdAt", z::string()),
        ("accountId", z::string().optional()),
        ("cols", z::number().int().positive().optional()),
        ("rows", z::number().int().positive().optional()),
        ("chat", SESSION_CHAT_RECORD_SCHEMA.optional()),
        ("owner", or_absent(SESSION_OWNER_SCHEMA.clone())),
        ("lineage", or_absent(THREAD_LINEAGE_RECORD_SCHEMA.clone())),
        ("boxId", or_absent(z::string().min(1))),
    ]);
}

/// `ChatUsageLimitRecord["action"]["replaced"]`: the schedule the action replaced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatUsageLimitScheduleRecord {
    pub auto_resume: ChatUsageLimitAutoResume,
    pub resume_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `ChatUsageLimitRecord["action"]`: the recovery step in flight.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatUsageLimitActionRecord {
    pub kind: ChatUsageLimitActionKind,
    pub command_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<ChatUsageLimitScheduleRecord>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A limited chat's usage-limit recovery state on its tab record. Mirrors `ChatUsageLimitState` in `@orquester/api`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ChatUsageLimitRecord {
    pub notice_id: String,
    pub turn_id: Option<String>,
    pub detected_at: String,
    pub limited_at: String,
    pub reset_at: Option<String>,
    pub account_id: String,
    pub parked: bool,
    pub auto_resume: ChatUsageLimitAutoResume,
    pub resume_at: Option<String>,
    /// Only ever `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_cancelled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<ChatUsageLimitActionRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ChatUsageLimitKind>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ChatUsageLimitRecord: [
    "noticeId", "turnId", "detectedAt", "limitedAt", "resetAt", "accountId", "parked", "autoResume", "resumeAt", "userCancelled", "message",
    "kind", "action",
]);

/// The chat moved accounts after a usage limit. Mirrors `ChatLimitFailover` in `@orquester/api`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ChatLimitFailoverRecord {
    pub from_account_id: String,
    pub to_account_id: String,
    pub at: String,
    pub automatic: bool,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(ChatLimitFailoverRecord: ["fromAccountId", "toAccountId", "at", "automatic"]);

/// A busy account switch in flight on the chat. Mirrors `ChatBusySwitchState` in `@orquester/api`: persisted before each step,
/// so a restarted daemon finishes it, and the fence that refuses other turns while it stands. A block without its identity,
/// target, start or step is dropped, never the record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ChatBusySwitchRecord {
    pub command_id: String,
    pub from_account_id: String,
    pub to_account_id: String,
    pub started_at: String,
    pub step: ChatBusySwitchStep,
    pub goal: Option<ChatBusySwitchGoal>,
    /// The daemon's private part of every command id the switch derives (never published on the summary), so no client can
    /// post under one of them. Absent on a record that predates it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(ChatBusySwitchRecord: ["commandId", "fromAccountId", "toAccountId", "startedAt", "step", "goal", "nonce"]);

/// `ScheduledPromptRecord["attachments"][number]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptAttachmentRecord {
    pub r#type: String,
    pub id: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
/// `ScheduledPromptRecord["context"][number]`: a chip.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptContextRecord {
    pub kind: String,
    pub label: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
/// `ScheduledPromptRecord["modelSelection"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptModelRecord {
    pub model: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A prompt scheduled to be sent into the chat. Mirrors `ScheduledPrompt` in `@orquester/api`. The turn's nested parts were
/// checked when the prompt was scheduled and are kept as written.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ScheduledPromptRecord {
    pub id: String,
    pub created_at: String,
    pub send_at: String,
    pub input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<ScheduledPromptAttachmentRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<ScheduledPromptContextRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionModeRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ScheduledPromptModelRecord>,
    pub state: ScheduledPromptState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    pub attempts: i64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ScheduledPromptRecord: [
    "id", "createdAt", "sendAt", "input", "attachments", "context", "interactionMode", "modelSelection", "state", "error", "attempts",
]);

/// The agent-chat block on a tab record. The agent host is the source of truth for thread state, so this holds just enough to
/// re-bind the tab to its thread after a restart.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionChatRecord {
    /// Equals the session id; kept explicit for clarity.
    pub thread_id: String,
    pub account_id: String,
    pub home: AgentChatHome,
    /// Read by nothing: a stored value is written back as it was, for the versions that keep a cursor here.
    #[serde(with = "rt::serde_ext::int")]
    pub last_seq: i64,
    /// A fork tab opened under a `commandId`: the fork point that key asked for, so a repeat after a restart is told from a
    /// reuse exactly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_fingerprint: Option<String>,
    /// A fork tab whose host fork has not answered yet: the daemon reconciles it with the host once it can. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_unconfirmed: Option<bool>,
    /// A plain chat tab whose host create has not answered yet: a restart in between still shows it as starting until the
    /// daemon reconciles it with the host. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_unconfirmed: Option<bool>,
    /// The Agent Profile the chat launches with. Absent = Global.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// An unattended chat (an MCP `create_session` or a workflow run): a profile that is missing or not ready FAILS its agent's
    /// (re)start; it never falls back to Global with a notice. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    /// Usage-limit recovery: present while the chat is limited, so a restart rebuilds its automatic resume.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_limit: Option<ChatUsageLimitRecord>,
    /// The "switched account after a usage limit" notice, until dismissed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_failover: Option<ChatLimitFailoverRecord>,
    /// A busy account switch in flight, so a restart finishes or abandons it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_switch: Option<ChatBusySwitchRecord>,
    /// Prompts scheduled to be sent into the chat, in send order, so a restart re-arms them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_prompts: Option<Vec<ScheduledPromptRecord>>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(SessionChatRecord: [
    "threadId", "accountId", "home", "lastSeq", "forkFingerprint", "forkUnconfirmed", "createUnconfirmed", "profileId", "unattended",
    "usageLimit", "limitFailover", "accountSwitch", "scheduledPrompts",
]);

/// The automated workflow run that started a chat tab. Mirrors `WorkflowSessionOwner` in `@orquester/api`. Its `kind`
/// (`"workflow"`) is the tag of `SessionOwnerRecord`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSessionOwnerRecord {
    pub workflow_id: String,
    pub run_id: String,
    pub node_id: String,
}

/// A worker chat the Knowledge Graph plugin's indexer started for one linking run. Mirrors `KnowledgeSessionOwner` in
/// `@orquester/api`. Its `kind` (`"knowledge-indexer"`) is the tag of `SessionOwnerRecord`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSessionOwnerRecord {
    pub run_id: String,
}

/// Every owner a chat tab may carry (`SESSION_OWNER_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum SessionOwnerRecord {
    #[serde(rename = "workflow")]
    Workflow(WorkflowSessionOwnerRecord),
    #[serde(rename = "knowledge-indexer")]
    KnowledgeIndexer(KnowledgeSessionOwnerRecord),
}

/// `ThreadLineageRecord["forkedFrom"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLineageForkPoint {
    pub message_id: String,
    pub turn_id: String,
}

/// A chat thread's parent. Mirrors `ThreadLineage` in `@orquester/api` (`parseThreadLineage`, the same rules). A lineage that
/// does not parse is dropped, never the record that carries it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLineageRecord {
    pub parent_thread_id: String,
    pub relation: ThreadLineageRelation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ThreadLineageForkPoint>,
    pub created_at: String,
    /// Delegate links above and including this thread.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub delegation_depth: Option<i64>,
    /// A chat tool created this child: only such children are the parent agent's own. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_created: Option<bool>,
    /// Inherited workflow ownership, stamped at creation. Only `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_owned: Option<bool>,
    /// A fork continued in another agent or account: the parent's adapter at the fork.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_agent: Option<String>,
    /// The parent's model at the fork.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_model: Option<String>,
}

/// One tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    #[serde(with = "rt::serde_ext::int")]
    pub order: i64,
    pub project_path: String,
    pub ref_id: String,
    pub kind: SessionRecordKind,
    pub cwd: String,
    pub created_at: String,
    /// Last known PTY size, so a restart reattaches each session at its real size instead of the 80×24 default.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub cols: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub rows: Option<i64>,
    /// Managed agent account the session was launched under (the EFFECTIVE resolved id), if any. Persisted so a restart's
    /// reattach keeps the account pin: the idle-account refresher must not rotate a live account's single-use refresh token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Agent-chat tabs only. A bad chat block drops that ONE session, never the index (`parse_sessions_config`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<SessionChatRecord>,
    /// The workflow run or the Knowledge Graph indexer that started this chat tab. A malformed owner is dropped, never the
    /// record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<SessionOwnerRecord>,
    /// Agent-chat tabs: the thread this one was forked from or delegated by. Tolerant like `owner`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage: Option<ThreadLineageRecord>,
    /// A terminal running in a box: its shell is a detached `orq-agent` process (procId = the session id) the daemon reattaches
    /// to after a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_id: Option<String>,
}

/// `sessions.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionsConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub sessions: Vec<SessionRecord>,
    /// Agent-chat threads whose tab is gone but whose host-side delete has not been acknowledged: replayed the moment a host is
    /// adopted, so a host that was down when the tab closed never resumes the orphan.
    pub pending_thread_deletes: Vec<String>,
}

/// An empty index.
pub fn create_default_sessions_config() -> SessionsConfig {
    SessionsConfig { version: 1, sessions: vec![], pending_thread_deletes: vec![] }
}

zod::schema! {
    static SESSIONS_CONFIG_OUTER_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("sessions", z::array(z::unknown()).default(json!([]))),
        ("pendingThreadDeletes", z::array(z::unknown()).default(json!([]))),
    ]);
}

/// Entry-wise tolerant: a record (or a pending delete) that fails its schema drops alone and the rest of the index survives.
/// The OUTER shape is still an error, because the session manager reads one as "index unreadable, skip orphan reaping".
pub fn parse_sessions_config(value: &Value) -> rt::Result<SessionsConfig> {
    let outer = SESSIONS_CONFIG_OUTER_SCHEMA.parse(value)?;
    let list = |key: &str| outer.get(key).and_then(Value::as_array).into_iter().flatten();
    let sessions = list("sessions").filter_map(|entry| SESSION_RECORD_SCHEMA.safe_parse_as(entry).ok()).collect();
    let deletes = list("pendingThreadDeletes").filter_map(Value::as_str).filter(|id| !id.is_empty());
    Ok(SessionsConfig { version: 1, sessions, pending_thread_deletes: deletes.map(str::to_owned).collect() })
}
