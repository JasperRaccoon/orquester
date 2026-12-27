//! Port of packages/config/src/workflows.ts
//!
//! Automated workflows, the on-disk schemas:
//! - `<appdir>/daemon/workflows.json`: definitions (entry-wise tolerant)
//! - `<appdir>/daemon/workflow-state.json`: schedule cursors, git cursors, cooldowns
//! - `<appdir>/daemon/workflow-secrets.json`: 0600 secret values (only names ever leave the daemon)
//! - `<appdir>/daemon/workflow-runs/<runId>/`: run.json, events.ndjson, nodes/<nodeId>/<attempt>/…
//!
//! Any change to an existing field's TYPE or MEANING must bump the file `version`: an older build passes a new field
//! through, but would serve and rewrite a changed one wrongly. Configs check SHAPE; editor limits are enforced on write by
//! `validate_workflow` (`@orquester/api`), never on read.
use indexmap::IndexMap;
use rt::json::{self, Map as JsonMap, Value};
use rt::serde_ext::lenient;
use rt::{Error, Regex, re};
use serde::de::DeserializeOwned;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use std::collections::HashSet;
use std::ops::Deref;
use std::sync::LazyLock;
use zod::{DatetimeOptions, Schema, z};

type Map = JsonMap<String, Value>;

// Primitives

fn hhmm() -> Schema {
    z::string().regex(re!(r"^([01]\d|2[0-3]):[0-5]\d$"))
}

/// Every object of a definition keeps the keys it does not know: a save rewrites every workflow, so an older build that
/// stripped a newer build's fields would erase them for good on a rollback.
fn loose_object<const N: usize>(shape: [(&str, Schema); N]) -> Schema {
    z::object(shape).passthrough()
}

fn iso_datetime() -> Schema {
    z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })
}

/// Block and connection ids: keys of the run's per-block state and of pinned outputs, so never an `Object.prototype` name.
/// Letters, digits, `_`, `-`, `.` and `:`, at most 128.
pub static WORKFLOW_GRAPH_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| re!(r"^(?!(?:__proto__|constructor|prototype)$)[A-Za-z0-9_.:-]{1,128}$").clone());

/// A manual-trigger input or an agent output name: read as `trigger.input.<name>` / `nodes.<Block>.output.outputs.<name>`,
/// so an identifier (the block-name rule).
pub static WORKFLOW_VALUE_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[A-Za-z][A-Za-z0-9_]{0,39}$").clone());
/// An agent outcome id or a gate choice id: it is part of a handle (`outcome:<id>`, `choice:<id>`).
pub static WORKFLOW_OUTCOME_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[a-z][a-z0-9_]{0,39}$").clone());
/// The same pattern as `WORKFLOW_OUTCOME_ID_PATTERN`.
pub static WORKFLOW_CHOICE_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| WORKFLOW_OUTCOME_ID_PATTERN.clone());

/// Handle ids: success | error | true | false | case:<n> | default | outcome:<id> (an agent block's declared outcome) |
/// choice:<id> (a gate's choice).
pub static WORKFLOW_HANDLE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    re!(r"^(success|error|true|false|default|case:(0|[1-9]\d{0,2})|outcome:[a-z][a-z0-9_]{0,39}|choice:[a-z][a-z0-9_]{0,39})$").clone()
});

fn graph_id() -> Schema {
    z::string().regex(&WORKFLOW_GRAPH_ID_PATTERN).message("must be 1-128 letters, digits, _ - . or : (and not a reserved name)")
}
fn value_name() -> Schema {
    z::string().regex(&WORKFLOW_VALUE_NAME_PATTERN).message("must be a letter, then letters, digits or _ (at most 40)")
}
fn outcome_id() -> Schema {
    z::string()
        .regex(&WORKFLOW_OUTCOME_ID_PATTERN)
        .message("must be a lowercase letter, then lowercase letters, digits or _ (at most 40)")
}

// Enums and constants

rt::string_enum! {
    /// A block's `type`.
    pub enum WorkflowNodeType {
        TriggerManual = "trigger.manual",
        TriggerSchedule = "trigger.schedule",
        TriggerGit = "trigger.git",
        Agent = "agent",
        Code = "code",
        Shell = "shell",
        Http = "http",
        If = "if",
        Switch = "switch",
        Merge = "merge",
        Stop = "stop",
        Wait = "wait",
        Gate = "gate",
        Workflow = "workflow",
        Note = "note",
        ..Unknown
    }
}
pub const WORKFLOW_NODE_TYPES: &[WorkflowNodeType] = WorkflowNodeType::ALL;

rt::string_enum! {
    /// A declared input's type.
    pub enum WorkflowInputType {
        String = "string",
        Number = "number",
        Boolean = "boolean",
        Enum = "enum",
        ..Unknown
    }
}
pub const WORKFLOW_INPUT_TYPES: &[WorkflowInputType] = WorkflowInputType::ALL;

rt::string_enum! {
    /// A declared agent output's type.
    pub enum WorkflowOutputType {
        String = "string",
        Number = "number",
        Boolean = "boolean",
        Enum = "enum",
        Json = "json",
        ..Unknown
    }
}
pub const WORKFLOW_OUTPUT_TYPES: &[WorkflowOutputType] = WorkflowOutputType::ALL;

rt::string_enum! {
    /// What happened to a pull request.
    pub enum GitPullRequestAction {
        Opened = "opened",
        Updated = "updated",
        Merged = "merged",
        Closed = "closed",
        ..Unknown
    }
}
pub const GIT_PR_ACTIONS: &[GitPullRequestAction] = GitPullRequestAction::ALL;

rt::string_enum! {
    /// An HTTP block's method.
    #[derive(Default)]
    pub enum HttpMethod {
        #[default]
        Get = "GET",
        Post = "POST",
        Put = "PUT",
        Patch = "PATCH",
        Delete = "DELETE",
        Head = "HEAD",
        ..Unknown
    }
}
pub const HTTP_METHODS: &[HttpMethod] = HttpMethod::ALL;

rt::string_enum! {
    /// A rule's comparison.
    pub enum RuleOperator {
        Equals = "equals",
        NotEquals = "notEquals",
        Contains = "contains",
        NotContains = "notContains",
        StartsWith = "startsWith",
        EndsWith = "endsWith",
        Matches = "matches",
        Gt = "gt",
        Gte = "gte",
        Lt = "lt",
        Lte = "lte",
        IsEmpty = "isEmpty",
        IsNotEmpty = "isNotEmpty",
        Exists = "exists",
        IsTrue = "isTrue",
        IsFalse = "isFalse",
        ..Unknown
    }
}
pub const RULE_OPERATORS: &[RuleOperator] = RuleOperator::ALL;

rt::string_enum! {
    /// How a gate's choice is drawn.
    pub enum WorkflowGateChoiceColor {
        Default = "default",
        Primary = "primary",
        Success = "success",
        Warning = "warning",
        Danger = "danger",
        ..Unknown
    }
}
pub const WORKFLOW_GATE_CHOICE_COLORS: &[WorkflowGateChoiceColor] = WorkflowGateChoiceColor::ALL;

rt::string_enum! {
    /// Whether a gate's choice asks for a comment.
    #[derive(Default)]
    pub enum WorkflowGateCommentMode {
        #[default]
        None = "none",
        Optional = "optional",
        Required = "required",
        ..Unknown
    }
}
pub const WORKFLOW_GATE_COMMENT_MODES: &[WorkflowGateCommentMode] = WorkflowGateCommentMode::ALL;

rt::string_enum! {
    /// A note's color.
    #[derive(Default)]
    pub enum NoteColor {
        #[default]
        Yellow = "yellow",
        Blue = "blue",
        Green = "green",
        Pink = "pink",
        Purple = "purple",
        Neutral = "neutral",
        ..Unknown
    }
}
pub const NOTE_COLORS: &[NoteColor] = NoteColor::ALL;

rt::string_enum! {
    /// What a loop edge does with the chats of the agent blocks it runs again.
    #[derive(Default)]
    pub enum WorkflowLoopSessionMode {
        #[default]
        Continue = "continue",
        New = "new",
        ..Unknown
    }
}
pub const WORKFLOW_LOOP_SESSION_MODES: &[WorkflowLoopSessionMode] = WorkflowLoopSessionMode::ALL;
pub const WORKFLOW_MAX_LOOPS: i64 = 20;

/// Default minutes of a gate's agent phase (`decider.maxMinutes`).
pub const WORKFLOW_GATE_AGENT_PHASE_DEFAULT_MINUTES: i64 = 60;

rt::string_enum! {
    /// How an account is picked.
    pub enum AccountPolicyStrategy {
        LeastUsed = "least-used",
        SoonestReset = "soonest-reset",
        Fixed = "fixed",
        ..Unknown
    }
}
rt::string_enum! {
    /// The window `soonest-reset` looks at.
    pub enum AccountPolicyResetWindow {
        Weekly = "weekly",
        Session = "session",
        ..Unknown
    }
}
rt::string_enum! {
    /// What `least-used` compares.
    pub enum AccountPolicyUsageMetric {
        Max = "max",
        Weekly = "weekly",
        Session = "session",
        ..Unknown
    }
}
rt::string_enum! {
    /// Where an account of unknown usage goes.
    pub enum AccountPolicyUnknownUsage {
        Last = "last",
        Exclude = "exclude",
        ..Unknown
    }
}
rt::string_enum! {
    /// What an agent block does when only watch loops of its chat remain.
    #[derive(Default)]
    pub enum AgentWatchLoopsPolicy {
        #[default]
        Finish = "finish",
        Wait = "wait",
        ..Unknown
    }
}
rt::string_enum! {
    /// A shell block's shell.
    #[derive(Default)]
    pub enum ShellKind {
        #[default]
        Bash = "bash",
        Sh = "sh",
        ..Unknown
    }
}
rt::string_enum! {
    /// How a list of rules is combined.
    #[derive(Default)]
    pub enum WorkflowCombine {
        #[default]
        All = "all",
        Any = "any",
        ..Unknown
    }
}
rt::string_enum! {
    /// When a merge block goes on.
    #[derive(Default)]
    pub enum MergeMode {
        #[default]
        All = "all",
        First = "first",
        ..Unknown
    }
}
rt::string_enum! {
    /// How a stop block ends the run.
    #[derive(Default)]
    pub enum StopAs {
        #[default]
        Success = "success",
        Failure = "failure",
        ..Unknown
    }
}
rt::string_enum! {
    /// What a trigger does while a run of its workflow is active.
    pub enum WorkflowOverlap {
        Skip = "skip",
        Queue = "queue",
        Parallel = "parallel",
        ..Unknown
    }
}
rt::string_enum! {
    /// Why an account cools down.
    pub enum AccountCooldownReason {
        UsageLimit = "usage_limit",
        Auth = "auth",
    }
}

// Schemas

/// `z.enum(VALUES)` of one of the lists above.
fn one_of<T: Copy>(values: &[T], name: fn(T) -> &'static str) -> Schema {
    z::enum_(values.iter().map(|value| name(*value)))
}
fn key_values() -> Schema {
    z::array(WORKFLOW_KEY_VALUE_SCHEMA.clone())
}
fn combine() -> Schema {
    z::enum_(["all", "any"]).default("all")
}
fn agent_phase_minutes() -> Schema {
    z::number().int().positive().default(WORKFLOW_GATE_AGENT_PHASE_DEFAULT_MINUTES)
}

/// `looseObject({ ...nodeBase, type, config })`.
fn node_of(r#type: WorkflowNodeType, config: &Schema) -> Schema {
    loose_object([
        ("id", graph_id()),
        ("name", z::string().min(1)),
        ("position", WORKFLOW_POSITION_SCHEMA.clone()),
        ("disabled", z::boolean().optional()),
        ("notes", z::string().optional()),
        (
            "retry",
            loose_object([("maxTries", z::number().int().min(1).max(10)), ("delaySeconds", z::number().min(0).max(3600))]).optional(),
        ),
        ("timeoutMinutes", z::number().positive().optional()),
        ("projectOverride", z::string().min(1).optional()),
        ("type", z::literal(r#type.as_str())),
        ("config", config.clone()),
    ])
}

zod::schema! {
    pub static WORKFLOW_KEY_VALUE_SCHEMA = loose_object([("name", z::string()), ("value", z::string())]);

    pub static WORKFLOW_POSITION_SCHEMA = loose_object([("x", z::number().finite()), ("y", z::number().finite())]);

    pub static SCHEDULE_PRESET_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("minutes")), ("every", z::number().int().min(1).max(59))]),
        loose_object([
            ("kind", z::literal("hours")),
            ("every", z::number().int().min(1).max(23)),
            ("atMinute", z::number().int().min(0).max(59).default(0)),
        ]),
        loose_object([("kind", z::literal("daily")), ("time", hhmm())]),
        loose_object([
            ("kind", z::literal("weekly")),
            ("days", z::array(z::number().int().min(0).max(6)).min(1)),
            ("time", hhmm()),
        ]),
        loose_object([("kind", z::literal("monthly")), ("day", z::number().int().min(1).max(31)), ("time", hhmm())]),
        loose_object([("kind", z::literal("cron"))]),
    ]);

    /// One declared input of a manual trigger. Shape only: uniqueness, counts, lengths and "the default fits the type" are
    /// `validate_workflow`'s.
    pub static WORKFLOW_INPUT_DECL_SCHEMA = loose_object([
        ("name", value_name()),
        ("type", one_of(WORKFLOW_INPUT_TYPES, |v| v.as_str())),
        ("values", z::array(z::string()).optional()),
        ("required", z::boolean().optional()),
        ("default", z::union([z::string(), z::number(), z::boolean()]).optional()),
        ("description", z::string().optional()),
        ("multiline", z::boolean().optional()),
    ]);

    pub static TRIGGER_MANUAL_CONFIG_SCHEMA = loose_object([
        ("inputExample", z::string().optional()),
        ("inputs", z::array(WORKFLOW_INPUT_DECL_SCHEMA.clone()).optional()),
    ]);

    pub static TRIGGER_SCHEDULE_CONFIG_SCHEMA =
        loose_object([("preset", SCHEDULE_PRESET_SCHEMA.clone()), ("cron", z::string().min(1))]);

    pub static GIT_REPO_REF_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("project"))]),
        loose_object([
            ("kind", z::literal("url")),
            ("url", z::string().min(1)),
            ("accountId", z::string().min(1).optional()),
        ]),
    ]);

    pub static GIT_TRIGGER_EVENT_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("push")), ("branches", z::array(z::string()).default(json!([])))]),
        loose_object([("kind", z::literal("tag")), ("pattern", z::string().optional())]),
        loose_object([("kind", z::literal("release")), ("includePrereleases", z::boolean().default(false))]),
        loose_object([
            ("kind", z::literal("pull_request")),
            ("actions", z::array(one_of(GIT_PR_ACTIONS, |v| v.as_str())).min(1)),
            ("baseBranches", z::array(z::string()).optional()),
        ]),
    ]);

    pub static TRIGGER_GIT_CONFIG_SCHEMA =
        loose_object([("repo", GIT_REPO_REF_SCHEMA.clone()), ("event", GIT_TRIGGER_EVENT_SCHEMA.clone())]);

    pub static AGENT_MODEL_OPTION_SCHEMA =
        loose_object([("id", z::string().min(1)), ("value", z::union([z::string(), z::boolean()]))]);

    pub static ACCOUNT_POLICY_SCHEMA = loose_object([
        ("strategy", z::enum_(["least-used", "soonest-reset", "fixed"]).default("least-used")),
        ("accounts", z::array(z::string().min(1)).optional()),
        ("includeSystem", z::boolean().default(false)),
        ("maxSessionPct", z::number().min(0).max(100).optional()),
        ("maxWeeklyPct", z::number().min(0).max(100).optional()),
        (
            "scoped",
            z::array(loose_object([
                ("label", z::string().min(1)),
                ("maxPct", z::number().min(0).max(100)),
                ("onlyForModels", z::array(z::string()).optional()),
            ]))
            .optional(),
        ),
        ("soonestResetWindow", z::enum_(["weekly", "session"]).default("weekly")),
        ("leastUsedMetric", z::enum_(["max", "weekly", "session"]).default("max")),
        ("unknownUsage", z::enum_(["last", "exclude"]).default("last")),
    ]);

    /// `agent`: any string parses (a definition may name an agent this host does not offer: validation reports it, a run
    /// passes it over).
    pub static AGENT_CHAIN_ENTRY_SCHEMA = loose_object([
        ("agent", z::string().min(1)),
        ("model", z::string().min(1)),
        ("options", z::array(AGENT_MODEL_OPTION_SCHEMA.clone()).optional()),
        ("accounts", ACCOUNT_POLICY_SCHEMA.default(json!({}))),
    ]);

    pub static AGENT_PROMPT_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("text")), ("text", z::string())]),
        loose_object([
            ("kind", z::literal("saved")),
            ("promptId", z::string().min(1)),
            ("append", z::string().optional()),
        ]),
    ]);

    pub static AGENT_SESSION_MODE_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("new")), ("title", z::string().optional())]),
        loose_object([("kind", z::literal("continue")), ("fromNode", z::string().min(1))]),
    ]);

    /// One named outcome of an agent block: its handle is `outcome:<id>`.
    pub static WORKFLOW_OUTCOME_DECL_SCHEMA = loose_object([
        ("id", outcome_id()),
        ("label", z::string().optional()),
        ("description", z::string().optional()),
    ]);

    /// One typed output an agent block reports. Counts and uniqueness are `validate_workflow`'s.
    pub static WORKFLOW_OUTPUT_DECL_SCHEMA = loose_object([
        ("name", value_name()),
        ("type", one_of(WORKFLOW_OUTPUT_TYPES, |v| v.as_str())),
        ("values", z::array(z::string()).optional()),
        ("required", z::boolean().optional()),
        ("description", z::string().optional()),
    ]);

    pub static AGENT_CONFIG_SCHEMA = loose_object([
        ("prompt", AGENT_PROMPT_SCHEMA.clone()),
        ("session", AGENT_SESSION_MODE_SCHEMA.default(json!({ "kind": "new" }))),
        ("profileId", z::string().min(1).max(128).optional()),
        ("chain", z::array(AGENT_CHAIN_ENTRY_SCHEMA.clone()).min(1)),
        ("autonomyNote", z::boolean().default(true)),
        ("whenOnlyWatchLoopsRemain", z::enum_(["finish", "wait"]).default("finish")),
        (
            "whenAllBurnt",
            z::discriminated_union("kind", [
                loose_object([("kind", z::literal("fail"))]),
                loose_object([("kind", z::literal("wait-for-reset")), ("maxWaitHours", z::number().positive().max(168))]),
            ])
            .default(json!({ "kind": "fail" })),
        ),
        ("maxMinutes", z::number().int().positive().default(240)),
        ("outcomes", z::array(WORKFLOW_OUTCOME_DECL_SCHEMA.clone()).optional()),
        ("outputs", z::array(WORKFLOW_OUTPUT_DECL_SCHEMA.clone()).optional()),
    ]);

    pub static CODE_CONFIG_SCHEMA = loose_object([
        ("source", z::string()),
        ("timeoutMinutes", z::number().positive().optional()),
        ("memoryMb", z::number().int().positive().optional()),
    ]);

    pub static SHELL_CONFIG_SCHEMA = loose_object([
        ("script", z::string()),
        ("shell", z::enum_(["bash", "sh"]).default("bash")),
        ("env", key_values().default(json!([]))),
        ("timeoutMinutes", z::number().positive().optional()),
    ]);

    pub static HTTP_BODY_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("json")), ("value", z::string())]),
        loose_object([("kind", z::literal("text")), ("value", z::string()), ("contentType", z::string().optional())]),
        loose_object([("kind", z::literal("form")), ("fields", key_values())]),
    ]);

    pub static HTTP_CONFIG_SCHEMA = loose_object([
        ("method", one_of(HTTP_METHODS, |v| v.as_str()).default("GET")),
        ("url", z::string()),
        ("headers", key_values().default(json!([]))),
        ("query", key_values().default(json!([]))),
        ("body", HTTP_BODY_SCHEMA.optional()),
        ("timeoutSeconds", z::number().positive().optional()),
        (
            "successStatuses",
            z::union([z::literal("2xx"), z::array(z::number().int().min(100).max(599))]).default("2xx"),
        ),
        ("followRedirects", z::boolean().default(true)),
    ]);

    pub static WORKFLOW_RULE_SCHEMA = loose_object([
        ("left", z::string()),
        ("op", one_of(RULE_OPERATORS, |v| v.as_str())),
        ("right", z::string().optional()),
    ]);

    pub static IF_CONFIG_SCHEMA =
        loose_object([("combine", combine()), ("rules", z::array(WORKFLOW_RULE_SCHEMA.clone()).min(1))]);

    pub static SWITCH_CONFIG_SCHEMA = loose_object([
        (
            "cases",
            z::array(loose_object([
                ("label", z::string()),
                ("combine", combine()),
                ("rules", z::array(WORKFLOW_RULE_SCHEMA.clone()).min(1)),
            ]))
            .min(1),
        ),
        ("fallback", z::boolean().default(true)),
    ]);

    pub static MERGE_CONFIG_SCHEMA = loose_object([("mode", z::enum_(["all", "first"]).default("all"))]);

    pub static STOP_CONFIG_SCHEMA = loose_object([
        ("as", z::enum_(["success", "failure"]).default("success")),
        ("message", z::string().optional()),
        ("value", z::string().optional()),
    ]);

    pub static WAIT_CONFIG_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("duration")), ("minutes", z::number().positive())]),
        loose_object([("kind", z::literal("until")), ("time", hhmm()), ("timezone", z::string().optional())]),
    ]);

    /// One choice of a gate: its handle is `choice:<id>`.
    pub static GATE_CHOICE_SCHEMA = loose_object([
        ("id", outcome_id()),
        ("label", z::string().min(1)),
        ("color", one_of(WORKFLOW_GATE_CHOICE_COLORS, |v| v.as_str()).optional()),
        ("comment", one_of(WORKFLOW_GATE_COMMENT_MODES, |v| v.as_str()).default("none")),
    ]);

    pub static GATE_DECIDER_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("human"))]),
        loose_object([
            ("kind", z::literal("agent")),
            ("prompt", AGENT_PROMPT_SCHEMA.clone()),
            ("chain", z::array(AGENT_CHAIN_ENTRY_SCHEMA.clone()).min(1)),
            ("profileId", z::string().min(1).max(128).optional()),
            ("maxMinutes", agent_phase_minutes()),
        ]),
        loose_object([("kind", z::literal("launcher")), ("maxMinutes", agent_phase_minutes())]),
    ]);

    pub static GATE_TIMEOUT_SCHEMA = loose_object([
        ("minutes", z::number().positive()),
        (
            "then",
            z::discriminated_union("kind", [
                loose_object([("kind", z::literal("choice")), ("choice", z::string().min(1))]),
                loose_object([("kind", z::literal("fail"))]),
            ]),
        ),
    ]);

    pub static GATE_CONFIG_SCHEMA = loose_object([
        ("question", z::string()),
        ("details", z::string().optional()),
        ("choices", z::array(GATE_CHOICE_SCHEMA.clone())),
        ("decider", GATE_DECIDER_SCHEMA.default(json!({ "kind": "human" }))),
        ("timeout", GATE_TIMEOUT_SCHEMA.optional()),
    ]);

    pub static SUB_WORKFLOW_CONFIG_SCHEMA =
        loose_object([("workflowId", z::string().min(1)), ("input", z::string().optional())]);

    pub static NOTE_CONFIG_SCHEMA =
        loose_object([("text", z::string().default("")), ("color", one_of(NOTE_COLORS, |v| v.as_str()).default("yellow"))]);

    pub static WORKFLOW_NODE_SCHEMA = z::discriminated_union("type", [
        node_of(WorkflowNodeType::TriggerManual, &TRIGGER_MANUAL_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::TriggerSchedule, &TRIGGER_SCHEDULE_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::TriggerGit, &TRIGGER_GIT_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Agent, &AGENT_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Code, &CODE_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Shell, &SHELL_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Http, &HTTP_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::If, &IF_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Switch, &SWITCH_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Merge, &MERGE_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Stop, &STOP_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Wait, &WAIT_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Gate, &GATE_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Workflow, &SUB_WORKFLOW_CONFIG_SCHEMA),
        node_of(WorkflowNodeType::Note, &NOTE_CONFIG_SCHEMA),
    ]);

    /// A loop edge's settings: the edge points back to an ancestor and is followed at most `maxLoops` times per run.
    pub static WORKFLOW_EDGE_LOOP_SCHEMA = loose_object([
        ("maxLoops", z::number().int().min(1).max(WORKFLOW_MAX_LOOPS)),
        ("session", one_of(WORKFLOW_LOOP_SESSION_MODES, |v| v.as_str()).default("continue")),
    ]);

    pub static WORKFLOW_EDGE_SCHEMA = loose_object([
        ("id", graph_id()),
        ("source", graph_id()),
        ("sourceHandle", z::string().regex(&WORKFLOW_HANDLE_PATTERN)),
        ("target", graph_id()),
        ("loop", WORKFLOW_EDGE_LOOP_SCHEMA.optional()),
    ]);

    pub static WORKFLOW_PROJECT_SCHEMA = z::discriminated_union("kind", [
        loose_object([("kind", z::literal("existing")), ("projectPath", z::string().min(1))]),
        loose_object([
            ("kind", z::literal("temp")),
            ("workspace", z::string().min(1)),
            (
                "source",
                z::discriminated_union("kind", [
                    loose_object([("kind", z::literal("empty"))]),
                    loose_object([
                        ("kind", z::literal("clone")),
                        ("url", z::string().min(1)),
                        ("ref", z::string().min(1).optional()),
                    ]),
                ]),
            ),
        ]),
    ]);

    pub static WORKFLOW_SETTINGS_SCHEMA = loose_object([
        ("overlap", z::enum_(["skip", "queue", "parallel"]).default("skip")),
        ("maxConcurrent", z::number().int().min(1).max(8).default(2)),
        ("timezone", z::string().min(1).default("UTC")),
        ("runTimeoutMinutes", z::number().positive().optional()),
        (
            "notify",
            loose_object([("onFailure", z::boolean().default(true)), ("onSuccess", z::boolean().default(false))]).default(json!({})),
        ),
        ("keepFailedTempDays", z::number().int().min(0).max(30).default(3)),
    ]);

    pub static WORKFLOW_RECORD_SCHEMA = loose_object([
        ("id", z::string().min(1)),
        ("name", z::string().min(1)),
        ("description", z::string().optional()),
        ("enabled", z::boolean().default(false)),
        ("revision", z::number().int().nonnegative().default(0)),
        ("project", WORKFLOW_PROJECT_SCHEMA.clone()),
        ("settings", WORKFLOW_SETTINGS_SCHEMA.default(json!({}))),
        ("nodes", z::array(WORKFLOW_NODE_SCHEMA.clone()).default(json!([]))),
        ("edges", z::array(WORKFLOW_EDGE_SCHEMA.clone()).default(json!([]))),
        ("pinned", z::record(z::string(), z::unknown()).optional()),
        ("createdAt", iso_datetime()),
        ("updatedAt", iso_datetime()),
    ]);

    /// Keyed `<workflowId>:<nodeId>`.
    pub static SCHEDULE_CURSOR_SCHEMA = loose_object([
        ("cron", z::string()),
        ("timezone", z::string()),
        ("nextRunAt", iso_datetime().nullable()),
        ("lastFiredAt", iso_datetime().nullable().default(Value::Null)),
    ]);

    /// Keyed `<workflowId>:<nodeId>`; the poller owns the shape of `seen`.
    pub static GIT_TRIGGER_CURSOR_SCHEMA = loose_object([
        ("repoKey", z::string()),
        ("eventKey", z::string()),
        ("baselined", z::boolean().default(false)),
        ("seen", z::record(z::string(), z::string()).default(json!({}))),
        ("fired", z::array(z::string()).default(json!([]))),
        ("lastPollAt", iso_datetime().nullable().default(Value::Null)),
        ("lastError", z::string().nullable().default(Value::Null)),
        ("failures", z::number().int().nonnegative().default(0)),
    ]);

    /// Keyed `<family>:<accountId>` (accountId may be "system").
    pub static ACCOUNT_COOLDOWN_SCHEMA = loose_object([
        ("until", iso_datetime()),
        ("reason", z::enum_(["usage_limit", "auth"])),
        ("setAt", iso_datetime()),
        ("detail", z::string().optional()),
    ]);

    pub static WORKFLOW_SECRET_ENTRY_SCHEMA = loose_object([("value", z::string()), ("updatedAt", iso_datetime())]);

    static WORKFLOWS_OUTER_SCHEMA =
        z::object([("version", z::literal(1).default(1)), ("workflows", z::array(z::unknown()).default(json!([])))]);

    static ETAG_SCHEMA = z::object([("etag", z::string()), ("body", z::unknown())]);

    static WORKFLOW_SECRETS_OUTER_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("global", z::unknown().optional()),
        ("workflows", z::unknown().optional()),
    ]);
}

// The types. A field the schema has a default for also has it here: TS casts a definition frozen in `run.json` or answered by
// a route unparsed, so one written before such a field existed must still read.

fn yes() -> bool {
    true
}
fn agent_max_minutes() -> i64 {
    240
}
fn gate_agent_phase_minutes() -> i64 {
    WORKFLOW_GATE_AGENT_PHASE_DEFAULT_MINUTES
}

// Triggers

/// A name and its value (HTTP headers and query, a shell block's env).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowKeyValue {
    pub name: String,
    pub value: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// Where a block is drawn.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPosition {
    pub x: f64,
    pub y: f64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The editor's form of a schedule; `TriggerScheduleConfig.cron` is the authority.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum SchedulePreset {
    Minutes {
        #[serde(with = "rt::serde_ext::int")]
        every: i64,
        #[serde(flatten)]
        extra: Map,
    },
    Hours {
        #[serde(with = "rt::serde_ext::int")]
        every: i64,
        #[serde(default, with = "rt::serde_ext::int")]
        at_minute: i64,
        #[serde(flatten)]
        extra: Map,
    },
    Daily {
        time: String,
        #[serde(flatten)]
        extra: Map,
    },
    /// `days`: 0 = Sunday … 6 = Saturday (cron's numbering).
    Weekly {
        days: Vec<i64>,
        time: String,
        #[serde(flatten)]
        extra: Map,
    },
    Monthly {
        #[serde(with = "rt::serde_ext::int")]
        day: i64,
        time: String,
        #[serde(flatten)]
        extra: Map,
    },
    Cron {
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// `z.infer<typeof workflowInputDeclSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowInputDecl {
    pub name: String,
    pub r#type: WorkflowInputType,
    /// `enum` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    /// Absent = false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    /// A string, a number or a boolean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Help text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `string` only: a textarea.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiline: Option<bool>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `trigger.manual`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerManualConfig {
    /// A JSON example shown in "Run now" (free text; not validated as JSON on read). Used only when `inputs` is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_example: Option<String>,
    /// Typed inputs, in form order. Absent = any JSON input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<WorkflowInputDecl>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `trigger.schedule`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerScheduleConfig {
    pub preset: SchedulePreset,
    /// The authority (5 fields; 6 with seconds only for preset kind "cron").
    pub cron: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// Which repository a git trigger watches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum GitRepoRef {
    /// The workflow project's `origin` (a temp workflow's clone URL) and its workspace's git account.
    Project {
        #[serde(flatten)]
        extra: Map,
    },
    /// Any URL; no account = a public repository.
    Url {
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// What a git trigger fires on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum GitTriggerEvent {
    /// Globs over branch names; [] = the repository's default branch.
    Push {
        #[serde(default)]
        branches: Vec<String>,
        #[serde(flatten)]
        extra: Map,
    },
    Tag {
        #[serde(skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    /// GitHub only (Bitbucket has no releases).
    Release {
        #[serde(default)]
        include_prereleases: bool,
        #[serde(flatten)]
        extra: Map,
    },
    PullRequest {
        actions: Vec<GitPullRequestAction>,
        #[serde(skip_serializing_if = "Option::is_none")]
        base_branches: Option<Vec<String>>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// `trigger.git`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerGitConfig {
    pub repo: GitRepoRef,
    pub event: GitTriggerEvent,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

// Agent block

/// A model option's value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AgentModelOptionValue {
    Boolean(bool),
    String(String),
    /// Anything else another build wrote, as written.
    Other(Value),
}

/// `z.infer<typeof agentModelOptionSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelOption {
    pub id: String,
    pub value: AgentModelOptionValue,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A cap on one provider-labelled window, e.g. Claude's "Fable" weekly cap.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountPolicyScopedRule {
    pub label: String,
    pub max_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_for_models: Option<Vec<String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// Which account runs an agent. `Default` is the schema's `{}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountPolicy {
    pub strategy: AccountPolicyStrategy,
    /// fixed: try in this order; other strategies: an allow-list. Omitted = every account of the family.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<String>>,
    /// The daemon user's own login ("system") as a candidate.
    pub include_system: bool,
    /// The 5h window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_session_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_weekly_pct: Option<f64>,
    /// Provider-labelled windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoped: Option<Vec<AccountPolicyScopedRule>>,
    pub soonest_reset_window: AccountPolicyResetWindow,
    pub least_used_metric: AccountPolicyUsageMetric,
    pub unknown_usage: AccountPolicyUnknownUsage,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
impl Default for AccountPolicy {
    fn default() -> Self {
        Self {
            strategy: AccountPolicyStrategy::LeastUsed,
            accounts: None,
            include_system: false,
            max_session_pct: None,
            max_weekly_pct: None,
            scoped: None,
            soonest_reset_window: AccountPolicyResetWindow::Weekly,
            least_used_metric: AccountPolicyUsageMetric::Max,
            unknown_usage: AccountPolicyUnknownUsage::Last,
            extra: Map::new(),
        }
    }
}

/// An account policy stored outside a workflow definition (the Knowledge Graph plugin's settings), read field by field so a
/// value another build wrote never makes it unreadable: a field that does not parse reads as absent, `accounts` and `scoped`
/// items that do not parse are left out, unknown keys are kept. `None` when `value` is not an object. (Every field was
/// checked by then, so TS's last `parse` never throws.)
pub fn read_account_policy(value: Option<&Value>) -> Option<AccountPolicy> {
    let value = value?.as_object()?;
    let mut out = Map::new();
    for (key, field) in value {
        match (key.as_str(), field) {
            ("__proto__", _) => {}
            ("accounts", Value::Array(items)) => {
                let accounts = items.iter().filter(|item| item.as_str().is_some_and(|item| !item.is_empty()));
                out.insert(key.clone(), accounts.cloned().collect());
            }
            ("scoped", Value::Array(items)) => {
                let rule = ACCOUNT_POLICY_SCHEMA.field("scoped")?.unwrap().element();
                out.insert(key.clone(), items.iter().filter_map(|item| rule.safe_parse(item).ok()).collect());
            }
            _ => match ACCOUNT_POLICY_SCHEMA.field(key) {
                Some(schema) => {
                    if let Ok(Some(parsed)) = schema.safe_parse_opt(field) {
                        out.insert(key.clone(), parsed);
                    }
                }
                None => {
                    out.insert(key.clone(), field.clone());
                }
            },
        }
    }
    ACCOUNT_POLICY_SCHEMA.parse_as(&Value::Object(out)).ok()
}

/// One agent of a chain, tried in order.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChainEntry {
    /// Registry refId: claude | codex | grok | opencode.
    pub agent: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<AgentModelOption>>,
    /// Ignored for agents with no accounts (opencode).
    #[serde(default)]
    pub accounts: AccountPolicy,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// An agent block's prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum AgentPrompt {
    Text {
        text: String,
        #[serde(flatten)]
        extra: Map,
    },
    Saved {
        prompt_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        append: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// `z.infer<typeof agentSessionModeSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum AgentSessionMode {
    New {
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A follow-up turn into the session an upstream agent block (by NAME) created in this run.
    Continue {
        from_node: String,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}
impl Default for AgentSessionMode {
    fn default() -> Self {
        Self::New { title: None, extra: Map::new() }
    }
}

/// What an agent block does when every agent of its chain is out of usage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum AgentWhenAllBurnt {
    Fail {
        #[serde(flatten)]
        extra: Map,
    },
    WaitForReset {
        max_wait_hours: f64,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}
impl Default for AgentWhenAllBurnt {
    fn default() -> Self {
        Self::Fail { extra: Map::new() }
    }
}

/// One named outcome of an agent block: its handle is `outcome:<id>`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowOutcomeDecl {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One typed output an agent block reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowOutputDecl {
    pub name: String,
    pub r#type: WorkflowOutputType,
    /// `enum` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    /// Absent = TRUE (unlike inputs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `agent`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentBlockConfig {
    pub prompt: AgentPrompt,
    #[serde(default)]
    pub session: AgentSessionMode,
    /// The Agent Profile a NEW chat of this block launches with, by id; absent = Global. A run is unattended: a missing,
    /// deleted or failed profile fails the block, never Global. Ignored by `session.kind: "continue"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub chain: Vec<AgentChainEntry>,
    #[serde(default = "yes")]
    pub autonomy_note: bool,
    #[serde(default)]
    pub when_only_watch_loops_remain: AgentWatchLoopsPolicy,
    #[serde(default)]
    pub when_all_burnt: AgentWhenAllBurnt,
    #[serde(default = "agent_max_minutes", with = "rt::serde_ext::int")]
    pub max_minutes: i64,
    /// Named outcomes: when declared the block's handles are `outcome:<id>` (declared order) plus `error`, no `success`, and
    /// the agent must report one with `report_step_result`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<Vec<WorkflowOutcomeDecl>>,
    /// Typed outputs the agent reports; declared alone, a report is required with no outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Vec<WorkflowOutputDecl>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

// Code, shell, http

/// `code`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeBlockConfig {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<f64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<i64>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `shell`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellBlockConfig {
    /// `{{…}}` is refused here by validation: values reach the script only through `env`.
    pub script: String,
    #[serde(default)]
    pub shell: ShellKind,
    #[serde(default)]
    pub env: Vec<WorkflowKeyValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<f64>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof httpBodySchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum HttpBody {
    Json {
        value: String,
        #[serde(flatten)]
        extra: Map,
    },
    Text {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    Form {
        fields: Vec<WorkflowKeyValue>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// The statuses an HTTP block takes for success: `"2xx"`, or a list.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum HttpSuccessStatuses {
    /// `"2xx"`.
    #[default]
    Any2xx,
    List(Vec<i64>),
    /// Anything else another build wrote, as written.
    Other(Value),
}
impl Serialize for HttpSuccessStatuses {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Any2xx => s.serialize_str("2xx"),
            Self::List(statuses) => statuses.serialize(s),
            Self::Other(value) => value.serialize(s),
        }
    }
}
impl<'de> Deserialize<'de> for HttpSuccessStatuses {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        Ok(match Vec::<i64>::deserialize(&value) {
            Ok(statuses) => Self::List(statuses),
            Err(_) if value == "2xx" => Self::Any2xx,
            Err(_) => Self::Other(value),
        })
    }
}

/// `http`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpBlockConfig {
    #[serde(default)]
    pub method: HttpMethod,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<WorkflowKeyValue>,
    #[serde(default)]
    pub query: Vec<WorkflowKeyValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<HttpBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<f64>,
    #[serde(default)]
    pub success_statuses: HttpSuccessStatuses,
    #[serde(default = "yes")]
    pub follow_redirects: bool,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

// Flow

/// One comparison of an if or switch block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRule {
    /// A template: usually one `{{ path }}`.
    pub left: String,
    pub op: RuleOperator,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `if`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IfConfig {
    #[serde(default)]
    pub combine: WorkflowCombine,
    pub rules: Vec<WorkflowRule>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One case of a switch block: its handle is `case:<n>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchCase {
    pub label: String,
    #[serde(default)]
    pub combine: WorkflowCombine,
    pub rules: Vec<WorkflowRule>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `switch`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchConfig {
    pub cases: Vec<SwitchCase>,
    /// Adds the "default" output for no match.
    #[serde(default = "yes")]
    pub fallback: bool,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `merge`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeConfig {
    #[serde(default)]
    pub mode: MergeMode,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `stop`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopConfig {
    #[serde(default)]
    pub r#as: StopAs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// A template; its rendered value becomes the run's final output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `wait`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum WaitConfig {
    Duration {
        minutes: f64,
        #[serde(flatten)]
        extra: Map,
    },
    Until {
        time: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

// Gate

/// One choice of a gate: its handle is `choice:<id>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowGateChoice {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<WorkflowGateChoiceColor>,
    #[serde(default)]
    pub comment: WorkflowGateCommentMode,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// Who may decide a gate: the person (default), an assigned reviewer agent, or the chat that launched the run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum WorkflowGateDecider {
    Human {
        #[serde(flatten)]
        extra: Map,
    },
    Agent {
        prompt: AgentPrompt,
        chain: Vec<AgentChainEntry>,
        #[serde(skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
        #[serde(default = "gate_agent_phase_minutes", with = "rt::serde_ext::int")]
        max_minutes: i64,
        #[serde(flatten)]
        extra: Map,
    },
    Launcher {
        #[serde(default = "gate_agent_phase_minutes", with = "rt::serde_ext::int")]
        max_minutes: i64,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}
impl Default for WorkflowGateDecider {
    fn default() -> Self {
        Self::Human { extra: Map::new() }
    }
}

/// What happens when a gate's person phase runs out of time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum WorkflowGateTimeoutThen {
    Choice {
        choice: String,
        #[serde(flatten)]
        extra: Map,
    },
    Fail {
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// The person phase's deadline and what happens when it passes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowGateTimeout {
    pub minutes: f64,
    pub then: WorkflowGateTimeoutThen,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `gate`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateBlockConfig {
    /// A template (≤ 300 characters rendered).
    pub question: String,
    /// A template, Markdown (≤ 8 KB rendered).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// 2–8 (`validate_workflow`), ids unique.
    pub choices: Vec<WorkflowGateChoice>,
    #[serde(default)]
    pub decider: WorkflowGateDecider,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<WorkflowGateTimeout>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

fn no_workflow_id() -> String {
    "undefined".into()
}
/// `${value}`.
fn printed<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(rt::json::string(&Value::deserialize(d)?))
}

/// `workflow`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubWorkflowConfig {
    /// As a template prints it: one a frozen definition lacks is "undefined", as TS then names it.
    #[serde(default = "no_workflow_id", deserialize_with = "printed")]
    pub workflow_id: String,
    /// A template whose rendered value is the child's `trigger.input`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `note`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteConfig {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub color: NoteColor,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

// Nodes, edges, workflow

/// A block's retries.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowNodeRetry {
    #[serde(with = "rt::serde_ext::int")]
    pub max_tries: i64,
    pub delay_seconds: f64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A block's `type` and `config`, always together: `match &node.config { WorkflowNodeConfig::Agent(config) => … }`.
/// Serialised as the two keys; `config_value` gives the config alone.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkflowNodeConfig {
    TriggerManual(TriggerManualConfig),
    TriggerSchedule(TriggerScheduleConfig),
    TriggerGit(TriggerGitConfig),
    Agent(AgentBlockConfig),
    Code(CodeBlockConfig),
    Shell(ShellBlockConfig),
    Http(HttpBlockConfig),
    If(IfConfig),
    Switch(SwitchConfig),
    Merge(MergeConfig),
    Stop(StopConfig),
    Wait(WaitConfig),
    Gate(GateBlockConfig),
    Workflow(SubWorkflowConfig),
    Note(NoteConfig),
    /// A block of a definition another version wrote (only a run's frozen one is read without its schema): a `type` this build
    /// does not know, or a known one whose `config` it cannot read. `config` is as written, null when absent.
    Other { r#type: WorkflowNodeType, config: Value },
}

/// `WorkflowNodeConfig<T>` and `WorkflowNodeOf<T>` of TS, by the config's Rust type.
pub trait WorkflowConfigOf: Sized {
    const TYPE: WorkflowNodeType;
    /// The config, when the block is of this type.
    fn of(config: &WorkflowNodeConfig) -> Option<&Self>;
    /// The config, when the block is of this type.
    fn of_mut(config: &mut WorkflowNodeConfig) -> Option<&mut Self>;
}
macro_rules! node_configs {
    ($($variant:ident($config:ty)),* $(,)?) => {
        $(
            impl WorkflowConfigOf for $config {
                const TYPE: WorkflowNodeType = WorkflowNodeType::$variant;
                fn of(config: &WorkflowNodeConfig) -> Option<&Self> {
                    if let WorkflowNodeConfig::$variant(config) = config { Some(config) } else { None }
                }
                fn of_mut(config: &mut WorkflowNodeConfig) -> Option<&mut Self> {
                    if let WorkflowNodeConfig::$variant(config) = config { Some(config) } else { None }
                }
            }
            impl From<$config> for WorkflowNodeConfig {
                fn from(config: $config) -> Self {
                    Self::$variant(config)
                }
            }
        )*
        impl WorkflowNodeConfig {
            /// The block type this config belongs to.
            pub fn node_type(&self) -> WorkflowNodeType {
                match self { $(Self::$variant(_) => WorkflowNodeType::$variant,)* Self::Other { r#type, .. } => *r#type }
            }
            /// The `config` object alone.
            pub fn config_value(&self) -> Value {
                match self { $(Self::$variant(config) => rt::json::to_value(config),)* Self::Other { config, .. } => config.clone() }
            }
            /// `config as WorkflowNodeConfig<type>`: a `TypeError` when the parsed config does not fit. Defaults are the
            /// schema's: parse it first.
            pub fn from_value(r#type: WorkflowNodeType, config: Value) -> rt::Result<Self> {
                Ok(match r#type {
                    $(WorkflowNodeType::$variant => Self::$variant(rt::json::from_value(config)?),)*
                    WorkflowNodeType::Unknown(_) => Self::Other { r#type, config },
                })
            }
        }
    };
}
node_configs! {
    TriggerManual(TriggerManualConfig),
    TriggerSchedule(TriggerScheduleConfig),
    TriggerGit(TriggerGitConfig),
    Agent(AgentBlockConfig),
    Code(CodeBlockConfig),
    Shell(ShellBlockConfig),
    Http(HttpBlockConfig),
    If(IfConfig),
    Switch(SwitchConfig),
    Merge(MergeConfig),
    Stop(StopConfig),
    Wait(WaitConfig),
    Gate(GateBlockConfig),
    Workflow(SubWorkflowConfig),
    Note(NoteConfig),
}

impl Serialize for WorkflowNodeConfig {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut keys = s.serialize_map(Some(2))?;
        keys.serialize_entry("type", &self.node_type())?;
        match self {
            Self::Other { config: Value::Null, .. } => {}
            config => keys.serialize_entry("config", &config.config_value())?,
        }
        keys.end()
    }
}

/// `z.infer<typeof workflowNodeSchema>`: one block. Read back from a run's frozen definition it takes what TS's cast takes: a
/// missing or odd field reads as its default (an `id` as `""`), a block this build cannot read as `WorkflowNodeConfig::Other`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "WorkflowNodeJson")]
pub struct WorkflowNode {
    pub id: String,
    pub name: String,
    pub position: WorkflowPosition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<WorkflowNodeRetry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_override: Option<String>,
    /// The `type` and `config` keys.
    #[serde(flatten)]
    pub config: WorkflowNodeConfig,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
/// [`WorkflowNode`] as read: `type` and `config` apart.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct WorkflowNodeJson {
    #[serde(deserialize_with = "lenient")]
    id: String,
    #[serde(deserialize_with = "lenient")]
    name: String,
    #[serde(deserialize_with = "lenient")]
    position: WorkflowPosition,
    #[serde(deserialize_with = "lenient")]
    disabled: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    notes: Option<String>,
    #[serde(deserialize_with = "lenient")]
    retry: Option<WorkflowNodeRetry>,
    #[serde(deserialize_with = "lenient")]
    timeout_minutes: Option<f64>,
    #[serde(deserialize_with = "lenient")]
    project_override: Option<String>,
    r#type: Value,
    config: Value,
    #[serde(flatten)]
    extra: Map,
}
impl From<WorkflowNodeJson> for WorkflowNode {
    fn from(node: WorkflowNodeJson) -> Self {
        let r#type = WorkflowNodeType::deserialize(node.r#type).unwrap_or(WorkflowNodeType::Unknown(""));
        let config = WorkflowNodeConfig::from_value(r#type, node.config.clone());
        Self {
            id: node.id,
            name: node.name,
            position: node.position,
            disabled: node.disabled,
            notes: node.notes,
            retry: node.retry,
            timeout_minutes: node.timeout_minutes,
            project_override: node.project_override,
            config: config.unwrap_or(WorkflowNodeConfig::Other { r#type, config: node.config }),
            extra: node.extra,
        }
    }
}
impl Default for WorkflowNode {
    /// An entry of a frozen `nodes` that is no object.
    fn default() -> Self {
        WorkflowNodeJson::default().into()
    }
}
impl WorkflowNode {
    /// `node.type`.
    pub fn node_type(&self) -> WorkflowNodeType {
        self.config.node_type()
    }
    /// `node.config`, when the block is of the type `C` belongs to: `node.config_of::<AgentBlockConfig>()`.
    pub fn config_of<C: WorkflowConfigOf>(&self) -> Option<&C> {
        C::of(&self.config)
    }
    /// `node as WorkflowNodeOf<T>`, when the block is of the type `C` belongs to.
    pub fn as_node_of<C: WorkflowConfigOf>(&self) -> Option<WorkflowNodeOf<'_, C>> {
        C::of(&self.config).map(|config| WorkflowNodeOf { node: self, config })
    }
}

/// `WorkflowNodeOf<T>`: a block known to be of one type. Derefs to the block; `config` is its typed config.
#[derive(Debug)]
pub struct WorkflowNodeOf<'a, C> {
    pub node: &'a WorkflowNode,
    pub config: &'a C,
}
impl<C> Clone for WorkflowNodeOf<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<C> Copy for WorkflowNodeOf<'_, C> {}
impl<C> Deref for WorkflowNodeOf<'_, C> {
    type Target = WorkflowNode;
    fn deref(&self) -> &WorkflowNode {
        self.node
    }
}

/// The `max_loops` of a loop that holds none a count reaches (another version's): TS's `count >= undefined`.
pub const NO_LOOP_LIMIT: i64 = rt::num::MAX_SAFE_INTEGER;
fn no_loop_limit() -> i64 {
    NO_LOOP_LIMIT
}
fn is_no_loop_limit(limit: &i64) -> bool {
    *limit == NO_LOOP_LIMIT
}
/// The first whole count that is `>= maxLoops`, as TS compares them.
fn loop_limit<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Null => 0,
        value => value.as_f64().map_or(NO_LOOP_LIMIT, |limit| (limit.ceil() as i64).min(NO_LOOP_LIMIT)),
    })
}

/// `z.infer<typeof workflowEdgeLoopSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdgeLoop {
    /// [`NO_LOOP_LIMIT`] when there is none.
    #[serde(default = "no_loop_limit", deserialize_with = "loop_limit", skip_serializing_if = "is_no_loop_limit")]
    pub max_loops: i64,
    /// Applies to every agent block the loop runs again.
    #[serde(default, deserialize_with = "lenient")]
    pub session: WorkflowLoopSessionMode,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

impl Default for WorkflowEdgeLoop {
    fn default() -> Self {
        Self { max_loops: NO_LOOP_LIMIT, session: WorkflowLoopSessionMode::default(), extra: Map::new() }
    }
}

/// Any `loop` but null makes a loop edge, whatever it holds: never a forward edge for being unreadable.
fn edge_loop<'de, D: Deserializer<'de>>(d: D) -> Result<Option<WorkflowEdgeLoop>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok((!value.is_null()).then(|| WorkflowEdgeLoop::deserialize(value).unwrap_or_default()))
}

/// A connection between two blocks. Read as [`WorkflowNode`] is.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdge {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub source: String,
    #[serde(default, deserialize_with = "lenient")]
    pub source_handle: String,
    #[serde(default, deserialize_with = "lenient")]
    pub target: String,
    /// Present = a loop edge; absent = an ordinary forward edge.
    #[serde(default, deserialize_with = "edge_loop", skip_serializing_if = "Option::is_none")]
    pub r#loop: Option<WorkflowEdgeLoop>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// What a temporary project starts from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum WorkflowProjectSource {
    Empty {
        #[serde(flatten)]
        extra: Map,
    },
    Clone {
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        r#ref: Option<String>,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// Where a workflow runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum WorkflowProject {
    /// `<workspacesDir>/<ws>/<project>`
    Existing {
        project_path: String,
        #[serde(flatten)]
        extra: Map,
    },
    /// `workspace` is the workspace NAME; its git account clones.
    Temp {
        workspace: String,
        source: WorkflowProjectSource,
        #[serde(flatten)]
        extra: Map,
    },
    /// A kind this build does not know, or one it cannot read: kept as written.
    #[serde(untagged)]
    Other(Value),
}

impl Default for WorkflowProject {
    /// None named (a frozen definition without one).
    fn default() -> Self {
        Self::Other(Value::Null)
    }
}

/// Which ends of a run notify.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowNotify {
    pub on_failure: bool,
    pub on_success: bool,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
impl Default for WorkflowNotify {
    fn default() -> Self {
        Self { on_failure: true, on_success: false, extra: Map::new() }
    }
}

/// `z.infer<typeof workflowSettingsSchema>`. `Default` is the schema's `{}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowSettings {
    pub overlap: WorkflowOverlap,
    #[serde(with = "rt::serde_ext::int")]
    pub max_concurrent: i64,
    pub timezone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_timeout_minutes: Option<f64>,
    pub notify: WorkflowNotify,
    #[serde(with = "rt::serde_ext::int")]
    pub keep_failed_temp_days: i64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
impl Default for WorkflowSettings {
    fn default() -> Self {
        Self {
            overlap: WorkflowOverlap::Skip,
            max_concurrent: 2,
            timezone: "UTC".into(),
            run_timeout_minutes: None,
            notify: WorkflowNotify::default(),
            keep_failed_temp_days: 3,
            extra: Map::new(),
        }
    }
}

/// A list whose every entry is kept, in its place: one that is no object reads as `T::default()`. Anything that is no array is empty.
fn each<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<Vec<T>, D::Error> {
    let list = lenient::<D, Vec<Value>>(d)?;
    Ok(list.into_iter().map(|entry| T::deserialize(entry).unwrap_or_default()).collect())
}

/// Settings without the keys this build cannot read, which are their defaults.
fn each_setting<'de, D: Deserializer<'de>>(d: D) -> Result<WorkflowSettings, D::Error> {
    let mut settings = lenient::<D, Map>(d)?;
    settings.retain(|key, value| WorkflowSettings::deserialize(json!({ key.as_str(): value })).is_ok());
    Ok(WorkflowSettings::deserialize(Value::from(settings)).unwrap_or_default())
}

/// A workflow as stored and served. A stored one is read through [`WORKFLOW_RECORD_SCHEMA`] first; the one frozen in a run is
/// read as TS casts it, so a missing or odd field is its default and never refuses the run around it.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRecord {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub revision: i64,
    #[serde(default)]
    pub project: WorkflowProject,
    #[serde(default, deserialize_with = "each_setting")]
    pub settings: WorkflowSettings,
    #[serde(default, deserialize_with = "each")]
    pub nodes: Vec<WorkflowNode>,
    #[serde(default, deserialize_with = "each")]
    pub edges: Vec<WorkflowEdge>,
    /// Pinned outputs for test runs, by node id.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pinned: Option<Map>,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

// workflows.json: entry-wise tolerant

/// A read `workflows.json`. Not serialised as is (`rejected` and `extra` go back verbatim).
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowsFile {
    /// Always 1.
    pub version: i64,
    pub workflows: Vec<WorkflowRecord>,
    /// Entries that failed the schema, or repeated an earlier id: written back verbatim.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `workflows`, verbatim.
    pub extra: Map,
}

/// A record that fails its schema is set aside in `rejected` and the rest load. A bad OUTER shape (a version other than 1
/// included) is an error, which the daemon reads as "not mine to rewrite": the file is moved aside, never overwritten.
pub fn parse_workflows_file(raw: &Value) -> rt::Result<WorkflowsFile> {
    let mut outer = WORKFLOWS_OUTER_SCHEMA.safe_parse(raw).map_err(|error| {
        let issue = error.first();
        let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(|| "the file".into(), |issue| issue.path_join("."));
        let message = issue.map_or("invalid", |issue| &issue.message);
        Error::new(format!("Not a version-1 workflows file ({place}: {message})"))
    })?;
    let mut workflows = vec![];
    let mut rejected = vec![];
    let mut ids = HashSet::new();
    for entry in outer["workflows"].as_array_mut().map(std::mem::take).unwrap_or_default() {
        match WORKFLOW_RECORD_SCHEMA.safe_parse_as::<WorkflowRecord>(&entry) {
            Ok(workflow) if ids.insert(workflow.id.clone()) => workflows.push(workflow),
            _ => rejected.push(entry),
        }
    }
    let known = |key: &str| matches!(key, "version" | "workflows");
    let entries = raw.as_object().into_iter().flatten();
    let extra = entries.filter(|(key, _)| !known(key)).map(|(key, value)| (key.clone(), value.clone())).collect();
    Ok(WorkflowsFile { version: 1, workflows, rejected, extra })
}

// workflow-state.json: runtime state that changes without an edit

/// `z.infer<typeof scheduleCursorSchema>`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleCursor {
    /// The cron this cursor was computed for; a changed cron recomputes from now.
    pub cron: String,
    pub timezone: String,
    pub next_run_at: Option<String>,
    pub last_fired_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof gitTriggerCursorSchema>`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTriggerCursor {
    /// The repo key this cursor was built for; a changed repo re-baselines.
    pub repo_key: String,
    /// The event config fingerprint; a changed filter re-baselines.
    pub event_key: String,
    pub baselined: bool,
    /// ref -> sha for branches/tags; `pr:<n>` -> `<state>:<headSha>`; `release:<id>` -> tag.
    pub seen: IndexMap<String, String>,
    /// Fired dedup keys, a ring (newest last), ≤ 1000.
    pub fired: Vec<String>,
    pub last_poll_at: Option<String>,
    pub last_error: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    pub failures: i64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `z.infer<typeof accountCooldownSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCooldown {
    pub until: String,
    pub reason: AccountCooldownReason,
    pub set_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A REST answer kept for its ETag.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEtag {
    pub etag: String,
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// `workflow-state.json`, as read and as written.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkflowStateFile {
    /// Always 1.
    pub version: i64,
    pub schedules: IndexMap<String, ScheduleCursor>,
    pub git: IndexMap<String, GitTriggerCursor>,
    pub cooldowns: IndexMap<String, AccountCooldown>,
    /// ETags for REST polling, keyed by request URL.
    pub etags: IndexMap<String, WorkflowEtag>,
}

/// An empty version-1 state.
pub fn create_default_workflow_state_file() -> WorkflowStateFile {
    WorkflowStateFile {
        version: 1,
        schedules: IndexMap::new(),
        git: IndexMap::new(),
        cooldowns: IndexMap::new(),
        etags: IndexMap::new(),
    }
}

/// The entries of `raw` that parse. `__proto__` never becomes an own key of the plain object TS fills.
fn tolerant_record<T: DeserializeOwned>(raw: Option<&Value>, schema: &Schema) -> IndexMap<String, T> {
    let entries = raw.and_then(Value::as_object).into_iter().flatten().filter(|(key, _)| *key != "__proto__");
    entries.filter_map(|(key, value)| Some((key.clone(), schema.safe_parse_as(value).ok()?))).collect()
}

/// Tolerant throughout: state is a cache of progress, so a bad entry is dropped, never fatal.
pub fn parse_workflow_state_file(raw: &Value) -> WorkflowStateFile {
    WorkflowStateFile {
        version: 1,
        schedules: tolerant_record(raw.get("schedules"), &SCHEDULE_CURSOR_SCHEMA),
        git: tolerant_record(raw.get("git"), &GIT_TRIGGER_CURSOR_SCHEMA),
        cooldowns: tolerant_record(raw.get("cooldowns"), &ACCOUNT_COOLDOWN_SCHEMA),
        etags: tolerant_record(raw.get("etags"), &ETAG_SCHEMA),
    }
}

// workflow-secrets.json: 0600, values never leave the daemon

pub static WORKFLOW_SECRET_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[A-Z][A-Z0-9_]{0,63}$").clone());
pub const WORKFLOW_SECRET_MAX_VALUE_BYTES: usize = 64 * 1024;

/// `z.infer<typeof workflowSecretEntrySchema>`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSecretEntry {
    pub value: String,
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// TS's map without a prototype, for keys that are user text. Every Rust map is one.
pub fn null_proto_record<T>() -> IndexMap<String, T> {
    IndexMap::new()
}

/// The entries of `workflow-secrets.json` this build does not accept, verbatim; `workflows` by workflow id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkflowSecretsRejected {
    pub global: Map,
    pub workflows: Map,
}

/// A read `workflow-secrets.json`. Not serialised as is: `serialize_workflow_secrets_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowSecretsFile {
    /// Always 1.
    pub version: i64,
    pub global: IndexMap<String, WorkflowSecretEntry>,
    /// workflowId -> name -> entry; a workflow's own secret shadows a global one.
    pub workflows: IndexMap<String, IndexMap<String, WorkflowSecretEntry>>,
    /// Unknown top-level keys, written back VERBATIM on every save (a rollback never loses a newer build's secrets).
    pub extra: Option<Map>,
    /// Per scope, the entries whose name or shape this build does not accept, written back VERBATIM; a scope that is not
    /// an object whole.
    pub rejected: Option<WorkflowSecretsRejected>,
}

/// An empty version-1 file, `extra` and `rejected` set.
pub fn create_default_workflow_secrets_file() -> WorkflowSecretsFile {
    WorkflowSecretsFile {
        version: 1,
        global: null_proto_record(),
        workflows: null_proto_record(),
        extra: Some(Map::new()),
        rejected: Some(WorkflowSecretsRejected::default()),
    }
}

/// An error on a foreign version (the daemon moves the file aside); tolerant per entry otherwise.
pub fn parse_workflow_secrets_file(raw: &Value) -> rt::Result<WorkflowSecretsFile> {
    let foreign = || Error::new("Not a version-1 workflow secrets file");
    let record = |key: &str| match raw.get(key) {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err(foreign()),
    };
    let Some(top) = raw.as_object().filter(|_| WORKFLOW_SECRETS_OUTER_SCHEMA.safe_parse(raw).is_ok()) else {
        return Err(foreign());
    };
    let (raw_global, raw_workflows) = (record("global")?, record("workflows")?);
    /// The accepted entries; the rest aside (verbatim).
    fn named(value: Map) -> (IndexMap<String, WorkflowSecretEntry>, Map) {
        let (mut into, mut aside) = (null_proto_record(), Map::new());
        for (name, entry) in value {
            match WORKFLOW_SECRET_ENTRY_SCHEMA.safe_parse_as(&entry) {
                Ok(parsed) if WORKFLOW_SECRET_NAME_PATTERN.test(&name) => {
                    into.insert(name, parsed);
                }
                _ => {
                    aside.insert(name, entry);
                }
            }
        }
        (into, aside)
    }
    let (global, global_aside) = named(raw_global);
    let mut rejected = WorkflowSecretsRejected { global: global_aside, workflows: Map::new() };
    let mut workflows = null_proto_record();
    for (id, value) in raw_workflows {
        match value {
            Value::Object(value) if !id.is_empty() => {
                let (scope, aside) = named(value);
                if !scope.is_empty() {
                    workflows.insert(id.clone(), scope);
                }
                if !aside.is_empty() {
                    rejected.workflows.insert(id, Value::Object(aside));
                }
            }
            value => {
                rejected.workflows.insert(id, value);
            }
        }
    }
    let known = |key: &str| matches!(key, "version" | "global" | "workflows");
    let extra = top.iter().filter(|(key, _)| !known(key)).map(|(key, value)| (key.clone(), value.clone())).collect();
    Ok(WorkflowSecretsFile { version: 1, global, workflows, extra: Some(extra), rejected: Some(rejected) })
}

/// The file as written: the accepted entries over what this build could not read, verbatim.
pub fn serialize_workflow_secrets_file(file: &WorkflowSecretsFile) -> Map {
    let over = |mut aside: Map, scope: &IndexMap<String, WorkflowSecretEntry>| {
        aside.extend(scope.iter().map(|(name, entry)| (name.clone(), json::to_value(entry))));
        json::order_keys(&mut aside);
        Value::Object(aside)
    };
    let rejected = file.rejected.clone().unwrap_or_default();
    let global = over(rejected.global, &file.global);
    let mut workflows = rejected.workflows;
    for (id, scope) in &file.workflows {
        let aside = workflows.get(id).and_then(Value::as_object).cloned().unwrap_or_default();
        workflows.insert(id.clone(), over(aside, scope));
    }
    json::order_keys(&mut workflows);
    let mut out = file.extra.clone().unwrap_or_default();
    out.extend([("version".to_string(), 1.into()), ("global".to_string(), global), ("workflows".to_string(), workflows.into())]);
    json::order_keys(&mut out);
    out
}

#[cfg(test)]
#[path = "workflows_config_test.rs"]
mod workflows_config_test;
