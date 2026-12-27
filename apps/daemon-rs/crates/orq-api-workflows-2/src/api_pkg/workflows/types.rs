//! Port of packages/api/src/workflows/types.ts
//!
//! Automated workflows: the wire contracts (docs/superpowers/specs/2026-09-28-automated-workflows-design.md).
//!
//! The on-disk definition shapes are schemas in `@orquester/config`; this module re-exports their types and adds everything
//! that crosses the wire: the run model, events, REST bodies, limits and error codes. Types and constants only.
//!
//! In this port:
//! - The run records are also `run.json` and `index.json`, which TS only casts, and another version may have written them: a
//!   missing or odd field reads as its default and never refuses the run around it, the frozen `definition` included. A
//!   spelling this build does not know is kept as `Unknown`, a payload of an unknown kind as `Other`. Unknown keys of a run, a
//!   block, a pass, a gate and a summary's parts are in `extra` (of the summary, for a whole run); what no field holds comes
//!   back from [`WorkflowRun::as_read`] when the run is written or served.
//! - The write bodies ([`WorkflowPatchOp`], [`WorkflowPatchNodeInput`], [`CreateWorkflowRequest`], [`ReplaceWorkflowRequest`],
//!   [`PatchWorkflowRequest`], …) are what a CLIENT sends. The daemon answers a bad one with a message naming the odd field,
//!   so its handlers read the body as a `Value`, never through these types.
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::LazyLock;

use indexmap::IndexMap;
use rt::json::{Map as JsonMap, Value};
use rt::{Regex, re, string_enum};
use rt::serde_ext::{AsRead, lenient, lenient_vec};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

pub use orq_config_3::config_pkg::{
    AccountPolicy, AgentBlockConfig, AgentChainEntry, AgentPrompt, CodeBlockConfig, GateBlockConfig, GitPullRequestAction, GitRepoRef,
    GitTriggerEvent, HttpBlockConfig, RuleOperator, SchedulePreset, ShellBlockConfig, WorkflowEdge, WorkflowEdgeLoop, WorkflowGateChoice,
    WorkflowGateChoiceColor, WorkflowGateCommentMode, WorkflowGateDecider, WorkflowGateTimeout, WorkflowInputDecl, WorkflowInputType,
    WorkflowKeyValue, WorkflowLoopSessionMode, WorkflowNode, WorkflowNodeConfig, WorkflowNodeOf, WorkflowNodeType, WorkflowOutcomeDecl,
    WorkflowOutputDecl, WorkflowOutputType, WorkflowProject, WorkflowRule, WorkflowSettings,
};
use orq_config_3::config_pkg::{AgentModelOption, WorkflowNodeRetry, WorkflowPosition, WorkflowRecord};

use super::guide::WorkflowGuideSection;

type Map = JsonMap<String, Value>;

/// `lenient` for a map: entries of the wrong shape are dropped, anything that is no object is absent.
fn lenient_map_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Option<IndexMap<String, T>>, D::Error> {
    let Value::Object(entries) = Value::deserialize(from)? else { return Ok(None) };
    Ok(Some(entries.into_iter().filter_map(|(key, value)| Some((key, serde_json::from_value(value).ok()?))).collect()))
}
/// [`lenient_map_opt`] for a required map.
fn lenient_map<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<IndexMap<String, T>, D::Error> {
    Ok(lenient_map_opt(from)?.unwrap_or_default())
}
/// The readers of a field whose missing or odd value is not the type's default: `$read` for its value, `$unknown` for its absence.
macro_rules! lenient_as {
    ($($(#[$doc:meta])* $read:ident, $unknown:ident: $type:ty = $value:expr;)+) => { $(
        $(#[$doc])*
        fn $unknown() -> $type {
            $value
        }
        fn $read<'de, D: Deserializer<'de>>(from: D) -> Result<$type, D::Error> {
            Ok(lenient::<D, Option<$type>>(from)?.unwrap_or_else($unknown))
        }
    )+ };
}
lenient_as! {
    /// Not active, as `is_run_active` reads any spelling it does not know in TS: such a run is listed and never resumed.
    lenient_run_status, unknown_run_status: WorkflowRunStatus = WorkflowRunStatus::Interrupted;
    /// Neither to run (`pending`) nor a result a later block may read: such a block is never executed again.
    lenient_block_status, unknown_block_status: WorkflowBlockStatus = WorkflowBlockStatus::Cancelled;
    /// The type that does nothing.
    lenient_node_type, unknown_node_type: WorkflowNodeType = WorkflowNodeType::Note;
    lenient_pr_action, unknown_pr_action: GitPullRequestAction = GitPullRequestAction::Updated;
}

/// A run's frozen definition, which TS never checks.
pub fn lenient_definition<'de, D: Deserializer<'de>>(from: D) -> Result<Workflow, D::Error> {
    let value = Value::deserialize(from)?;
    Ok(Workflow::deserialize(if value.is_object() { value } else { Map::new().into() }).unwrap_or_default())
}

/// `Serialize` and `Deserialize` for a struct that derives them with `remote = "Self"` and has an `as_read` field. `noted` is called with
/// what was read and its JSON.
#[macro_export]
macro_rules! cast_as_read {
    ($name:ident $(, $noted:expr)?) => {
        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, to: S) -> ::std::result::Result<S::Ok, S::Error> {
                struct Fields<'a>(&'a $name);
                impl ::serde::Serialize for Fields<'_> {
                    fn serialize<S: ::serde::Serializer>(&self, to: S) -> ::std::result::Result<S::Ok, S::Error> {
                        $name::serialize(self.0, to)
                    }
                }
                match &self.as_read {
                    None => $name::serialize(self, to),
                    Some(read) => ::serde::Serialize::serialize(&read.restore(::rt::json::to_value(&Fields(self))), to),
                }
            }
        }
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(from: D) -> ::std::result::Result<Self, D::Error> {
                let raw = <::rt::json::Value as ::serde::Deserialize>::deserialize(from)?;
                let mut run = $name::deserialize(&raw).map_err(::serde::de::Error::custom)?;
                $($noted(&mut run, &raw);)?
                run.as_read = ::rt::serde_ext::AsRead::of(raw, &run).map(::std::rc::Rc::new);
                Ok(run)
            }
        }
    };
}

/// A workflow as stored and served (`WorkflowRecord` in `@orquester/config`).
pub type Workflow = WorkflowRecord;

// Constants

pub const WORKFLOWS_CHANNEL: &str = "workflows";

/// `{ min, max }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowLimitRange<T> {
    pub min: T,
    pub max: T,
}

/// `{ default, max }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowLimitDefault {
    pub default: i64,
    pub max: i64,
}

/// `{ default, min, max }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowLimitDefaultRange {
    pub default: i64,
    pub min: i64,
    pub max: i64,
}

/// `WORKFLOW_LIMITS.defaultLoop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowDefaultLoop {
    pub max_loops: i64,
    pub session: WorkflowLoopSessionMode,
}

/// The shape of [`WORKFLOW_LIMITS`]: what is compared with a length or a byte count is `usize`, the rest `i64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowLimits {
    pub max_workflows: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_definition_bytes: usize,
    /// UTF-16 units.
    pub max_name_length: usize,
    pub max_pinned_bytes: usize,
    pub max_code_source_bytes: usize,
    pub max_agent_chain: usize,
    /// Agent `text` output.
    pub max_agent_text_bytes: usize,
    /// Any block output passed downstream / a code result.
    pub max_output_bytes: usize,
    /// stdout / stderr per code or shell attempt, each.
    pub max_log_bytes: usize,
    pub max_http_body_bytes: usize,
    pub code_memory_mb: WorkflowLimitDefaultRange,
    pub process_timeout_minutes: WorkflowLimitDefault,
    pub agent_max_minutes: WorkflowLimitDefault,
    pub http_timeout_seconds: WorkflowLimitDefault,
    pub wait_max_minutes: i64,
    pub max_concurrent_runs: usize,
    pub max_concurrent_agent_blocks: usize,
    pub max_concurrent_processes: usize,
    pub max_sub_workflow_depth: i64,
    pub max_agent_hops: usize,
    pub runs_per_workflow: usize,
    pub run_retention_days: i64,
    pub missed_run_grace_minutes: i64,
    /// A run summary's inline output preview; the whole output is `…/nodes/:nodeId/output`.
    pub inline_output_preview_bytes: usize,
    /// Agent handoff: previous agent's last messages / git status.
    pub handoff_messages_bytes: usize,
    pub handoff_git_status_bytes: usize,
    pub workflow_tab_retention_days: i64,
    // Typed inputs, outcomes, gates and loops (spec 2026-11-10). Enforced by `validate_workflow` / the daemon.
    /// Manual-trigger `inputs` (§4.1).
    pub max_inputs: usize,
    /// An enum input's or output's `values`.
    pub enum_values: WorkflowLimitRange<usize>,
    /// An input's `description`, in characters.
    pub input_description_chars: usize,
    /// An agent block's `outcomes` (§5.1).
    pub outcomes: WorkflowLimitRange<usize>,
    /// An agent block's `outputs` (§5.1).
    pub max_outputs: usize,
    /// `report_step_result`'s `summary`, in characters (§5.2).
    pub report_summary_chars: usize,
    /// `report_step_result`'s `outputs`, as UTF-8 JSON bytes (after coercion).
    pub report_outputs_bytes: usize,
    /// A gate's `choices` (§6.1).
    pub gate_choices: WorkflowLimitRange<usize>,
    /// An outcome's or a gate choice's `label`, in characters (prompts clip an older, longer one).
    pub label_chars: usize,
    /// A gate's rendered `question`, in characters.
    pub gate_question_chars: usize,
    /// A gate's rendered `details`, in UTF-8 bytes.
    pub gate_details_bytes: usize,
    /// The agent phase's default length (`decider.maxMinutes`).
    pub gate_agent_phase_default_minutes: i64,
    /// The person phase's longest length (also `timeout.minutes`' maximum): the existing maximum wait.
    pub gate_person_phase_max_minutes: i64,
    /// A loop edge's `maxLoops` (§7.1).
    pub loops: WorkflowLimitRange<i64>,
    /// What a new loop edge drawn in the editor gets (§7.4).
    pub default_loop: WorkflowDefaultLoop,
}

pub const WORKFLOW_LIMITS: WorkflowLimits = WorkflowLimits {
    max_workflows: 500,
    max_nodes: 200,
    max_edges: 400,
    max_definition_bytes: 2 * 1024 * 1024,
    max_name_length: 120,
    max_pinned_bytes: 1024 * 1024,
    max_code_source_bytes: 512 * 1024,
    max_agent_chain: 8,
    max_agent_text_bytes: 2 * 1024 * 1024,
    max_output_bytes: 16 * 1024 * 1024,
    max_log_bytes: 50 * 1024 * 1024,
    max_http_body_bytes: 32 * 1024 * 1024,
    code_memory_mb: WorkflowLimitDefaultRange { default: 4096, min: 256, max: 16384 },
    process_timeout_minutes: WorkflowLimitDefault { default: 30, max: 24 * 60 },
    agent_max_minutes: WorkflowLimitDefault { default: 240, max: 1440 },
    http_timeout_seconds: WorkflowLimitDefault { default: 300, max: 3600 },
    wait_max_minutes: 7 * 24 * 60,
    max_concurrent_runs: 4,
    max_concurrent_agent_blocks: 4,
    max_concurrent_processes: 8,
    max_sub_workflow_depth: 5,
    max_agent_hops: 12,
    runs_per_workflow: 100,
    run_retention_days: 30,
    missed_run_grace_minutes: 15,
    inline_output_preview_bytes: 64 * 1024,
    handoff_messages_bytes: 32 * 1024,
    handoff_git_status_bytes: 8 * 1024,
    workflow_tab_retention_days: 7,
    max_inputs: 30,
    enum_values: WorkflowLimitRange { min: 1, max: 50 },
    input_description_chars: 300,
    outcomes: WorkflowLimitRange { min: 2, max: 12 },
    max_outputs: 20,
    report_summary_chars: 2000,
    report_outputs_bytes: 64 * 1024,
    gate_choices: WorkflowLimitRange { min: 2, max: 8 },
    label_chars: 80,
    gate_question_chars: 300,
    gate_details_bytes: 8 * 1024,
    gate_agent_phase_default_minutes: 60,
    gate_person_phase_max_minutes: 7 * 24 * 60,
    loops: WorkflowLimitRange { min: 1, max: 20 },
    default_loop: WorkflowDefaultLoop { max_loops: 2, session: WorkflowLoopSessionMode::Continue },
};

/// Node name pattern, used in `{{nodes.<Name>…}}`.
pub static WORKFLOW_NODE_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[A-Za-z][A-Za-z0-9_]{0,39}$").clone());

string_enum! {
    /// A block type's family.
    pub enum WorkflowNodeCategory {
        Trigger = "trigger",
        Agent = "agent",
        Code = "code",
        Integration = "integration",
        Flow = "flow",
        Note = "note",
    }
}

/// Every block type's category: `WORKFLOW_NODE_CATEGORY[&type]`.
pub static WORKFLOW_NODE_CATEGORY: LazyLock<IndexMap<WorkflowNodeType, WorkflowNodeCategory>> = LazyLock::new(|| {
    WorkflowNodeType::ALL
        .iter()
        .filter_map(|&r#type| {
            let category = match r#type {
                WorkflowNodeType::TriggerManual | WorkflowNodeType::TriggerSchedule | WorkflowNodeType::TriggerGit => {
                    WorkflowNodeCategory::Trigger
                }
                WorkflowNodeType::Agent => WorkflowNodeCategory::Agent,
                WorkflowNodeType::Code | WorkflowNodeType::Shell => WorkflowNodeCategory::Code,
                WorkflowNodeType::Http => WorkflowNodeCategory::Integration,
                WorkflowNodeType::If
                | WorkflowNodeType::Switch
                | WorkflowNodeType::Merge
                | WorkflowNodeType::Stop
                | WorkflowNodeType::Wait
                | WorkflowNodeType::Gate
                | WorkflowNodeType::Workflow => WorkflowNodeCategory::Flow,
                WorkflowNodeType::Note => WorkflowNodeCategory::Note,
                WorkflowNodeType::Unknown(_) => return None,
            };
            Some((r#type, category))
        })
        .collect()
});

/// Whether a block of this type starts runs.
pub fn is_trigger_type(r#type: WorkflowNodeType) -> bool {
    matches!(r#type, WorkflowNodeType::TriggerManual | WorkflowNodeType::TriggerSchedule | WorkflowNodeType::TriggerGit)
}

// Sessions a workflow starts (§5.10)

/// Rides `CreateSessionRequest.owner` / `SessionSummary.owner`. TS's `kind: "workflow"` is the tag of the `SessionOwner` enum.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSessionOwner {
    #[serde(default, deserialize_with = "lenient")]
    pub workflow_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub run_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub node_id: String,
}

// Validation (§7.2)

string_enum! {
    /// How bad a problem is: an enabled workflow has no `error`.
    pub enum WorkflowProblemSeverity {
        Error = "error",
        Warning = "warning",
        Info = "info",
    }
}

/// One finding of the validator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowProblem {
    pub severity: WorkflowProblemSeverity,
    /// Stable machine code, e.g. "cycle", "unknown_reference", "shell_template", "secret_in_prompt".
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_id: Option<String>,
    /// A dotted path inside the node, e.g. "config.chain.0.model".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}
impl WorkflowProblem {
    /// A problem of the whole workflow; add a place with `..WorkflowProblem::new(…)`.
    pub fn new(severity: WorkflowProblemSeverity, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { severity, code: code.into(), message: message.into(), node_id: None, edge_id: None, field: None }
    }
}

// Triggers (§6)

string_enum! {
    /// What started a run.
    #[derive(Default)]
    pub enum WorkflowTriggerKind {
        #[default]
        Manual = "manual",
        Schedule = "schedule",
        Git = "git",
        Retry = "retry",
        Test = "test",
        Subworkflow = "subworkflow",
        ..Unknown
    }
}

/// [`WorkflowTriggerPayload::Manual`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualTriggerPayload {
    #[serde(default)]
    pub input: Value,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

/// [`WorkflowTriggerPayload::Schedule`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleTriggerPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub fired_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub scheduled_for: String,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

string_enum! {
    /// `GitTriggerEvent["kind"]`.
    #[derive(Default)]
    pub enum GitTriggerEventKind {
        #[default]
        Push = "push",
        Tag = "tag",
        Release = "release",
        PullRequest = "pull_request",
        ..Unknown
    }
}

/// The repository a git event is of.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTriggerRepo {
    #[serde(default, deserialize_with = "lenient")]
    pub url: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

/// The release of a `release` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTriggerRelease {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub tag: String,
    #[serde(default, deserialize_with = "lenient")]
    pub body: String,
    #[serde(default, deserialize_with = "lenient")]
    pub url: String,
    #[serde(default, deserialize_with = "lenient")]
    pub prerelease: bool,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

/// The pull request of a `pull_request` event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTriggerPullRequest {
    #[serde(default, deserialize_with = "lenient")]
    pub number: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub body: String,
    #[serde(default, deserialize_with = "lenient")]
    pub url: String,
    #[serde(default, deserialize_with = "lenient")]
    pub author: String,
    #[serde(default, deserialize_with = "lenient")]
    pub head: String,
    #[serde(default, deserialize_with = "lenient")]
    pub base: String,
    #[serde(default = "unknown_pr_action", deserialize_with = "lenient_pr_action")]
    pub action: GitPullRequestAction,
    #[serde(default, deserialize_with = "lenient")]
    pub head_sha: String,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

/// [`WorkflowTriggerPayload::Git`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTriggerPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub event: GitTriggerEventKind,
    #[serde(default, deserialize_with = "lenient")]
    pub repo: GitTriggerRepo,
    #[serde(default, deserialize_with = "lenient")]
    pub r#ref: String,
    #[serde(default, deserialize_with = "lenient")]
    pub sha: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub previous_sha: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub release: Option<GitTriggerRelease>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pr: Option<GitTriggerPullRequest>,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

/// [`WorkflowTriggerPayload::Subworkflow`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubWorkflowTriggerPayload {
    #[serde(default)]
    pub input: Value,
    #[serde(default, deserialize_with = "lenient")]
    pub parent_run_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub parent_node_id: String,
    /// Set (`true`) when the parent passed data someone else wrote (prompt_safety): the child frames it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<bool>,
    /// Keys this build does not know: `{{ trigger }}` reads them.
    #[serde(flatten)]
    pub extra: Map,
}

/// What `{{ trigger }}` reads. TS's `kind` of each payload is this enum's tag, so serialise the enum, never a payload alone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum WorkflowTriggerPayload {
    Manual(ManualTriggerPayload),
    Schedule(ScheduleTriggerPayload),
    Git(Box<GitTriggerPayload>),
    Subworkflow(SubWorkflowTriggerPayload),
    /// One this build cannot read (another version's), kept as written.
    #[serde(untagged)]
    Other(Value),
}
impl WorkflowTriggerPayload {
    /// `payload.kind`.
    pub fn kind(&self) -> WorkflowTriggerKind {
        match self {
            Self::Manual(_) => WorkflowTriggerKind::Manual,
            Self::Schedule(_) => WorkflowTriggerKind::Schedule,
            Self::Git(_) => WorkflowTriggerKind::Git,
            Self::Subworkflow(_) => WorkflowTriggerKind::Subworkflow,
            Self::Other(value) => {
                let kind = value.get("kind").and_then(|kind| WorkflowTriggerKind::deserialize(kind).ok());
                kind.unwrap_or(WorkflowTriggerKind::Unknown(""))
            }
        }
    }
}

/// A trigger's one-line description and its live state, for the rail card.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTriggerSummary {
    pub node_id: String,
    pub r#type: WorkflowNodeType,
    /// e.g. "Every 15 min", "New tag v* · AppsStats/Apps-Stats".
    pub text: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub last_poll_at: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Option<String>>,
    /// A manual trigger's declared inputs (§4.1, §8: `get_workflow` / `list_workflows`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<WorkflowInputDecl>>,
}

// Runs (§3.4, §5)

string_enum! {
    /// Where a run is.
    #[derive(Default)]
    pub enum WorkflowRunStatus {
        #[default]
        Queued = "queued",
        Running = "running",
        Succeeded = "succeeded",
        Stopped = "stopped",
        Failed = "failed",
        Cancelled = "cancelled",
        Skipped = "skipped",
        Interrupted = "interrupted",
        ..Unknown
    }
}

string_enum! {
    /// Why a fire started no run.
    pub enum WorkflowRunSkipReason {
        Overlap = "overlap",
        Missed = "missed",
        ..Unknown
    }
}

string_enum! {
    /// Where a block of a run is.
    #[derive(Default)]
    pub enum WorkflowBlockStatus {
        #[default]
        Pending = "pending",
        Queued = "queued",
        Running = "running",
        Waiting = "waiting",
        Succeeded = "succeeded",
        Failed = "failed",
        Skipped = "skipped",
        Cancelled = "cancelled",
        ..Unknown
    }
}

string_enum! {
    /// What kind of failure a block's error is. Open: it is read back from run records without a schema.
    #[derive(Default)]
    pub enum WorkflowBlockErrorKind {
        AllBurnt = "all_burnt",
        AgentError = "agent_error",
        Timeout = "timeout",
        Cancelled = "cancelled",
        Interrupted = "interrupted",
        ExitCode = "exit_code",
        Exception = "exception",
        HttpStatus = "http_status",
        Network = "network",
        Expression = "expression",
        Validation = "validation",
        ProjectMissing = "project_missing",
        ChildRunFailed = "child_run_failed",
        Stopped = "stopped",
        LimitExceeded = "limit_exceeded",
        #[default]
        Internal = "internal",
        /// An agent block with declared outcomes/outputs settled twice (turn + one reminder) with no report (§5.3). Retryable.
        NoReport = "no_report",
        /// A loop edge reached its limit and the person chose "Stop" (§7.2). Never retried.
        LoopLimit = "loop_limit",
        /// A gate's person phase passed with `timeout.then: fail`, or the 7-day maximum (§6.1). Never retried.
        GateExpired = "gate_expired",
        ..Other
    }
}

/// Why a block failed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowBlockError {
    #[serde(default, deserialize_with = "lenient")]
    pub kind: WorkflowBlockErrorKind,
    #[serde(default, deserialize_with = "lenient")]
    pub message: String,
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowBlockError);
impl WorkflowBlockError {
    /// An error with no detail.
    pub fn new(kind: WorkflowBlockErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), detail: None, origin: rt::Origin::new() }
    }
}

string_enum! {
    /// An account failure another account may not have.
    pub enum AgentFailureReason {
        UsageLimit = "usage_limit",
        Auth = "auth",
        ..Unknown
    }
}

string_enum! {
    /// How a hop came to its session.
    #[derive(Default)]
    pub enum AgentHopVia {
        #[default]
        Initial = "initial",
        /// The same session moved accounts.
        Switched = "switched",
        /// A new session.
        Handoff = "handoff",
        Resumed = "resumed",
        ..Unknown
    }
}

/// One agent and account an agent block ran on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AgentHop {
    #[serde(default, deserialize_with = "lenient")]
    pub agent: String,
    #[serde(default, deserialize_with = "lenient")]
    pub model: String,
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub via: AgentHopVia,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// Why this hop ended, when it was cut short.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reason: Option<AgentFailureReason>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(AgentHop);

string_enum! {
    /// Why selection passed an account over. Open: run records are read back without a schema on this field, so one an older
    /// build wrote may carry a reason no longer named here (a removed build's `notSeeded`); readers render it as `unavailable`.
    #[derive(Default)]
    pub enum AccountSkipReason {
        NeedsReauth = "needsReauth",
        Threshold = "threshold",
        Cooldown = "cooldown",
        UnknownUsage = "unknownUsage",
        Catalog = "catalog",
        #[default]
        Unavailable = "unavailable",
        ..Other
    }
}

/// An account selection passed over.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AccountSkip {
    #[serde(default, deserialize_with = "lenient")]
    pub agent: String,
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub why: AccountSkipReason,
    /// e.g. "weekly 90% ≥ 85%".
    #[serde(default, deserialize_with = "lenient")]
    pub detail: String,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(AccountSkip);

/// The agent, model and account selection chose.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AccountSelectionChoice {
    #[serde(default, deserialize_with = "lenient")]
    pub agent: String,
    #[serde(default, deserialize_with = "lenient")]
    pub model: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<AgentModelOption>>,
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// 0-based index into the block's chain.
    #[serde(default, deserialize_with = "lenient")]
    pub chain_index: usize,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(AccountSelectionChoice);

/// What selection decided, and why.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AccountSelectionDecision {
    #[serde(default, deserialize_with = "lenient")]
    pub chosen: Option<AccountSelectionChoice>,
    /// Human-readable, e.g. "jasperclaude: soonest weekly reset (4d 2h) under 85%".
    #[serde(default, deserialize_with = "lenient")]
    pub reason: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub usage_as_of: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub skipped: Vec<AccountSkip>,
    /// When nothing is eligible: the earliest instant any candidate frees up, if known.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub earliest_reset_at: Option<String>,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(AccountSelectionDecision);

/// How much a code or shell block logged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowBlockLogs {
    #[serde(default, deserialize_with = "lenient")]
    pub stdout_bytes: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub stderr_bytes: i64,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowBlockLogs);

/// One block of a run, at its latest pass. Build one with [`WorkflowBlockRun::new`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowBlockRun {
    #[serde(default, deserialize_with = "lenient")]
    pub node_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default = "unknown_node_type", deserialize_with = "lenient_node_type")]
    pub r#type: WorkflowNodeType,
    #[serde(default = "unknown_block_status", deserialize_with = "lenient_block_status")]
    pub status: WorkflowBlockStatus,
    /// 1-based; 0 before the first attempt.
    #[serde(default, deserialize_with = "lenient")]
    pub attempt: i64,
    // loops (§7)
    /// 1-based pass number of this block in the run; absent = 1 (no loop has run it again).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pass: Option<i64>,
    /// The feedback the loop edge carried into this pass (`{{ loop.feedback }}`, §7.2).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub loop_feedback: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    // agent blocks
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub selection: Option<AccountSelectionDecision>,
    /// Set when a loop's `session: "continue"` could not continue this block's previous session and it started a new chat,
    /// e.g. "new chat: previous session unavailable (archived)" (§7.3).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_note: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub hops: Option<Vec<AgentHop>>,
    /// The latest activity line while running, e.g. "Editing src/app.ts".
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    // wait / wait-for-reset
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<String>,
    // gates (§6), also a loop-limit gate opened on a loop edge's source block (§7.2)
    /// The gate this block waits on (a key of `WorkflowRun.gates`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    // sub-workflow
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub child_run_id: Option<String>,
    // code / shell blocks
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub logs: Option<WorkflowBlockLogs>,
    /// Output came from pinned data in a test run.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// The output (a preview ≤ `inline_output_preview_bytes` on summaries; whole on …/output).
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub output_truncated: Option<bool>,
    // agent blocks with declared outcomes/outputs (spec 2026-11-10 §5)
    /// The pass's latest valid `report_step_result` (replaced by a later valid call until the block settles).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub report: Option<WorkflowStepReport>,
    /// The handle the block finished on (success/error/true/false/case:n/default).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<WorkflowBlockError>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// Earlier passes of this block, oldest first; the fields above are always the latest pass.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub passes: Option<Vec<WorkflowBlockPass>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// The key order it was read with.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowBlockRun);
impl WorkflowBlockRun {
    /// A block at `attempt` 0 with every optional field absent.
    pub fn new(node_id: impl Into<String>, name: impl Into<String>, r#type: WorkflowNodeType, status: WorkflowBlockStatus) -> Self {
        Self {
            node_id: node_id.into(),
            name: name.into(),
            r#type,
            status,
            attempt: 0,
            queued_at: None,
            started_at: None,
            ended_at: None,
            output: None,
            output_truncated: None,
            handle: None,
            error: None,
            warnings: None,
            selection: None,
            hops: None,
            session_id: None,
            activity: None,
            logs: None,
            waiting_until: None,
            child_run_id: None,
            pinned: None,
            report: None,
            gate_id: None,
            pass: None,
            passes: None,
            loop_feedback: None,
            session_note: None,
            extra: Map::new(),
            origin: rt::Origin::new(),
        }
    }
}

/// One earlier pass of a block (§7.2): what it ended with, kept when a loop ran the block again. The fields are
/// [`WorkflowBlockRun`]'s, without `nodeId`, `name`, `type` and `passes`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowBlockPass {
    #[serde(default = "unknown_block_status", deserialize_with = "lenient_block_status")]
    pub status: WorkflowBlockStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub attempt: i64,
    /// 1-based.
    #[serde(default, deserialize_with = "lenient")]
    pub pass: i64,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub loop_feedback: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub selection: Option<AccountSelectionDecision>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_note: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub hops: Option<Vec<AgentHop>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub child_run_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub logs: Option<WorkflowBlockLogs>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub output_truncated: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub report: Option<WorkflowStepReport>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<WorkflowBlockError>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// The key order of the block it was, or it was read with.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowBlockPass);

/// A valid `report_step_result` call, as stored on the pass (§5.2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowStepReport {
    /// One of the block's declared outcome ids; absent when only `outputs` are declared.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub summary: String,
    /// Validated and coerced against the block's declared `outputs`.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map>,
    /// The chat that made the call.
    #[serde(default, deserialize_with = "lenient")]
    pub session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub reported_at: String,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowStepReport);

/// An agent block's output (`nodes.<Name>.output`). `outcome` / `summary` / `outputs` are set when the block declared outcomes
/// or outputs and the agent reported (§5.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowAgentBlockOutput {
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    #[serde(default, deserialize_with = "lenient")]
    pub session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub agent: String,
    #[serde(default, deserialize_with = "lenient")]
    pub model: String,
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub duration_ms: i64,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub hops: Vec<AgentHop>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map>,
}

// Gates (spec 2026-11-10 §6)

string_enum! {
    /// `WorkflowGateDecider["kind"]`.
    #[derive(Default)]
    pub enum WorkflowGateDeciderKind {
        #[default]
        Human = "human",
        Agent = "agent",
        Launcher = "launcher",
        ..Unknown
    }
}

string_enum! {
    /// Who decided: the person in the GUI, an external MCP client (the person's own tooling), an agent decider, or the timeout.
    #[derive(Default)]
    pub enum WorkflowGateDecidedByKind {
        #[default]
        Human = "human",
        External = "external",
        Agent = "agent",
        Launcher = "launcher",
        Timeout = "timeout",
        ..Unknown
    }
}

/// Who made a gate's decision.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowGateDecidedBy {
    #[serde(default, deserialize_with = "lenient")]
    pub kind: WorkflowGateDecidedByKind,
    /// e.g. "you", "Reviewer (claude)", "the launching chat", "timeout".
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    /// The deciding chat (agent / launcher).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowGateDecidedBy);

/// A gate's decision, persisted in the run before the engine moves on. The first decision wins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowGateDecision {
    #[serde(default, deserialize_with = "lenient")]
    pub choice: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub decided_by: WorkflowGateDecidedBy,
    #[serde(default, deserialize_with = "lenient")]
    pub decided_at: String,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowGateDecision);

/// A gate block's output (`nodes.<Name>.output`, §6.2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowGateOutput {
    #[serde(flatten)]
    pub decision: WorkflowGateDecision,
    pub escalated: bool,
}

string_enum! {
    /// "agent": an agent decider (reviewer or launcher) is asked; "person": the person is (decider human, or after escalation).
    #[derive(Default)]
    pub enum WorkflowGatePhase {
        Agent = "agent",
        #[default]
        Person = "person",
        ..Unknown
    }
}

/// A gate's choice as served (config `comment` default applied).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowGateChoiceView {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub color: Option<WorkflowGateChoiceColor>,
    #[serde(default, deserialize_with = "lenient")]
    pub comment: WorkflowGateCommentMode,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowGateChoiceView);

string_enum! {
    /// What opened a gate: a gate block, or a loop edge at its limit.
    #[derive(Default)]
    pub enum WorkflowGateSource {
        #[default]
        Gate = "gate",
        LoopLimit = "loop_limit",
        ..Unknown
    }
}

/// `WorkflowGateState["decider"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowGateDeciderView {
    #[serde(default, deserialize_with = "lenient")]
    pub kind: WorkflowGateDeciderKind,
    /// e.g. "you", "Reviewer (claude)", "the launching chat".
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    /// The agent decider's chat (reviewer agent, or the launcher's thread).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowGateDeciderView);

/// One gate of a run, as the run detail, the gate list and the decision card read it. `source: "loop_limit"` is the person-only
/// gate a loop edge opens on its source block at its limit (§7.2; choices "Allow one more loop" / "Stop").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowGateState {
    /// Unique within the run (a key of `WorkflowRun.gates`).
    #[serde(default, deserialize_with = "lenient")]
    pub gate_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub run_id: String,
    /// The top-level run, when this gate is inside a sub-workflow's child run.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub root_run_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub workflow_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub node_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub node_name: String,
    /// The block's pass the gate belongs to.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pass: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub source: WorkflowGateSource,
    /// Loop-limit gates: the loop edge that reached its limit.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub edge_id: Option<String>,
    /// Rendered.
    #[serde(default, deserialize_with = "lenient")]
    pub question: String,
    /// Rendered Markdown.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub choices: Vec<WorkflowGateChoiceView>,
    #[serde(default, deserialize_with = "lenient")]
    pub decider: WorkflowGateDeciderView,
    #[serde(default, deserialize_with = "lenient")]
    pub phase: WorkflowGatePhase,
    #[serde(default, deserialize_with = "lenient")]
    pub opened_at: String,
    /// When the current phase started (the person phase's `timeout` counts from it).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub phase_started_at: Option<String>,
    /// When the current phase ends (agent: `maxMinutes`; person: `timeout` or the 7-day maximum).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub phase_deadline_at: Option<String>,
    /// The person was asked after an agent decider escalated, failed or ran out of time.
    #[serde(default, deserialize_with = "lenient")]
    pub escalated: bool,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub escalated_at: Option<String>,
    /// Why the gate went to the person (escalation): the agent's comment, its failure, its silence or the agent phase's end.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub escalation_reason: Option<String>,
    /// Set once decided (then the gate no longer waits).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub decision: Option<WorkflowGateDecision>,
    /// Cancelled with its run before a decision.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
    /// The person phase passed with no decision and `timeout.then: fail` (or the 7-day maximum): the block failed
    /// `gate_expired`. The gate no longer waits.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub expired: Option<bool>,
    /// A test run's gate: answered in the editor's run view only, with no push, attention row or agent decider (§7.5).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub test: Option<bool>,
    /// Rides list rows ([`ListWorkflowGatesResponse`]); the run detail already names it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    /// The run's project, on list rows.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// What it was read with that the fields do not say.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkflowGateState);

/// The one refusal a chat gets for a gate it is not assigned to (spec 2026-11-10 §6.3): the same whether that gate, its block or
/// its run exists, and never naming its decider (another chat's title).
pub const GATE_NOT_DECIDER_MESSAGE: &str =
    "This chat is not assigned to decide this gate. Only the chat the gate asks may decide it; the person decides in Orquester.";

/// Waiting = neither decided, cancelled nor expired.
pub fn is_gate_waiting(gate: &WorkflowGateState) -> bool {
    gate.decision.is_none() && gate.cancelled != Some(true) && gate.expired != Some(true)
}

/// Waiting for the PERSON (attention rows, push, badges): waiting and in the person phase.
pub fn is_gate_waiting_for_person(gate: &WorkflowGateState) -> bool {
    is_gate_waiting(gate) && gate.phase == WorkflowGatePhase::Person
}

// Typed inputs (spec 2026-11-10 §4.2)

/// One problem with a run's input against the manual trigger's declared `inputs`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowInputError {
    /// The input's name; absent for the input as a whole ("the input must be an object").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Names the input and the fix, e.g. "input `env` must be one of: stg, prd".
    pub message: String,
}

/// Who started a run (§6.3). A child run carries its top-level run's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum WorkflowRunStartedBy {
    /// An agent chat through `run_workflow`; set by the daemon from the in-chat caller, never from a remote client.
    Thread { session_id: String },
    /// The GUI or the REST API.
    Human,
    /// A schedule or git trigger.
    Trigger,
    /// One this build cannot read (another version's), kept as written.
    #[serde(untagged)]
    Other(Value),
}

/// The block a run is at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunProgress {
    #[serde(default, deserialize_with = "lenient")]
    pub node_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    /// 1-based index among executable blocks in topological order.
    #[serde(default, deserialize_with = "lenient")]
    pub index: usize,
    #[serde(default, deserialize_with = "lenient")]
    pub total: usize,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

string_enum! {
    /// The structured reasons a run (not one of its blocks) failed. Open: read back from run records.
    pub enum WorkflowRunErrorKind {
        ProjectMissing = "project_missing",
        ..Other
    }
}

/// `WorkflowRunSummary["trigger"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunTrigger {
    #[serde(default, deserialize_with = "lenient")]
    pub kind: WorkflowTriggerKind,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `WorkflowRunSummary["tempProject"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunTempProject {
    #[serde(default, deserialize_with = "lenient")]
    pub path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub deleted: bool,
    /// When the sweeper may delete a project the run kept.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub delete_after: Option<String>,
    /// Recorded BEFORE the creation (a restart finds and removes the directory).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A run without its blocks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummary {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub workflow_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub workflow_name: String,
    #[serde(default = "unknown_run_status", deserialize_with = "lenient_run_status")]
    pub status: WorkflowRunStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub trigger: WorkflowRunTrigger,
    #[serde(default, deserialize_with = "lenient")]
    pub test: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub queued_at: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<WorkflowRunSkipReason>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub current: Option<WorkflowRunProgress>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What kind of failure `error` is, when the engine knows (additive; e.g. `project_missing`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<WorkflowRunErrorKind>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub temp_project: Option<WorkflowRunTempProject>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<String>,
    /// Gates of this run (and of its child runs) waiting on a decision (§6.4 badges). Absent = 0.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pending_gates: Option<i64>,
    /// Of those, the ones waiting for the person (attention rows, warn dot). Absent = 0.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pending_person_gates: Option<i64>,
    /// Every active block waits on a gate, a timer or a parked child run (§6.2).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parked: Option<bool>,
    /// Why a skipped or queued run did not start, in words, e.g. "previous run is waiting on gate “Deploy?”" (§6.2: never a
    /// silent skip).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub skip_detail: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A run: its summary (this derefs to it: `run.status`) and its blocks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkflowRun {
    /// `extends WorkflowRunSummary`; its `extra` holds the unknown keys of the whole run.
    #[serde(flatten)]
    pub summary: WorkflowRunSummary,
    /// The frozen definition the run started with. One that is no object has no blocks.
    #[serde(default, deserialize_with = "lenient_definition")]
    pub definition: Workflow,
    #[serde(default, deserialize_with = "lenient")]
    pub trigger_payload: Option<WorkflowTriggerPayload>,
    #[serde(default, deserialize_with = "lenient_map")]
    pub blocks: IndexMap<String, WorkflowBlockRun>,
    /// Taken edges (ids), for the canvas overlay.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub taken_edges: Vec<String>,
    /// Dead edges (ids).
    #[serde(default, deserialize_with = "lenient_vec")]
    pub dead_edges: Vec<String>,
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub final_output: Option<Value>,
    /// Who started the run (§6.3); absent on runs recorded by an older build.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub started_by: Option<WorkflowRunStartedBy>,
    /// This run's gates, by gate id, opened order (§6). Decided ones stay as the record.
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub gates: Option<IndexMap<String, WorkflowGateState>>,
    /// Parked time so far, excluded from `runTimeoutMinutes` (§6.2).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parked_ms: Option<i64>,
    /// When the current parked stretch began; absent while not parked.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parked_since: Option<String>,
    /// How many times each loop edge was taken in this run, by edge id (§7.2); absent = 0.
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub loop_counters: Option<IndexMap<String, i64>>,
    /// A loop edge's limit raised for this run by "Allow one more loop", by edge id (replaces `loop.maxLoops`).
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub loop_limits: Option<IndexMap<String, i64>>,
    /// The revision of every sub-workflow the run froze when its top-level run started (by workflow id; recursively): its Run
    /// workflow blocks run these definitions, not later edits. An older daemon omits it, and a run with no sub-workflow has none.
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub sub_workflow_revisions: Option<IndexMap<String, i64>>,
    /// The record this run was read from, when these fields do not say all of it (another version's).
    #[serde(skip)]
    pub as_read: Option<Rc<AsRead>>,
}
cast_as_read!(WorkflowRun);
impl Deref for WorkflowRun {
    type Target = WorkflowRunSummary;
    fn deref(&self) -> &WorkflowRunSummary {
        &self.summary
    }
}
impl DerefMut for WorkflowRun {
    fn deref_mut(&mut self) -> &mut WorkflowRunSummary {
        &mut self.summary
    }
}

/// Queued or running.
pub fn is_run_active(status: WorkflowRunStatus) -> bool {
    matches!(status, WorkflowRunStatus::Queued | WorkflowRunStatus::Running)
}

// List rows (the rail)

/// At most this many errors ride a [`WorkflowSummary`] (the rest are counted in `errorsOmitted`).
pub const WORKFLOW_SUMMARY_MAX_ERRORS: usize = 5;

/// `WorkflowSummary["notify"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowSummaryNotify {
    pub on_failure: bool,
    pub on_success: bool,
}

/// A workflow's list row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSummary {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub revision: i64,
    pub project: WorkflowProject,
    pub triggers: Vec<WorkflowTriggerSummary>,
    pub node_count: usize,
    pub error_count: usize,
    pub active_runs: Vec<WorkflowRunSummary>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The first errors (at most `WORKFLOW_SUMMARY_MAX_ERRORS`), so the rail can say what they are. An older daemon omits it (the
    /// rail then shows the count alone). Absent with no errors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<WorkflowProblem>>,
    /// How many errors `errors` leaves out; absent when none are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors_omitted: Option<usize>,
    /// `settings.notify`, so open clients honour it for in-app notices. An older daemon omits it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify: Option<WorkflowSummaryNotify>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<WorkflowRunSummary>,
}

// Events on channel "workflows" (§8.1)

string_enum! {
    /// The channel's event types.
    pub enum WorkflowsEventType {
        WorkflowUpserted = "workflow.upserted",
        WorkflowDeleted = "workflow.deleted",
        WorkflowRunStarted = "workflowRun.started",
        WorkflowRunUpdated = "workflowRun.updated",
        WorkflowRunFinished = "workflowRun.finished",
        WorkflowSecretsChanged = "workflowSecrets.changed",
    }
}

/// `workflow.upserted`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUpsertedPayload {
    pub workflow: WorkflowSummary,
}

/// `workflow.deleted`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDeletedPayload {
    pub id: String,
}

/// `workflowRun.started`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunStartedPayload {
    pub run: WorkflowRunSummary,
}

/// `workflowRun.updated`, a delta: the summary plus only the blocks that changed since the previous event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunUpdatedPayload {
    pub run: WorkflowRunSummary,
    pub blocks: Vec<WorkflowBlockRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taken_edges: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dead_edges: Option<Vec<String>>,
    /// Gates opened, decided, escalated or cancelled since the previous event (whole states).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gates: Option<Vec<WorkflowGateState>>,
    /// Loop counters when they changed (the whole map).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_counters: Option<IndexMap<String, i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_limits: Option<IndexMap<String, i64>>,
}

/// `workflowRun.finished`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunFinishedPayload {
    pub run: WorkflowRunSummary,
}

/// `workflowSecrets.changed`; `null`: the global ones.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSecretsChangedPayload {
    pub workflow_id: Option<String>,
}

// Secrets (§5.7)

string_enum! {
    /// Where a secret applies.
    pub enum WorkflowSecretScope {
        Global = "global",
        Workflow = "workflow",
    }
}

/// A secret as listed: never its value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSecretName {
    pub name: String,
    pub scope: WorkflowSecretScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub updated_at: String,
    /// Values under 4 characters are not redacted: the UI warns.
    pub short: bool,
}

// Patch operations (§8.2)

/// A node reference: its id, or its (unique) name.
pub type WorkflowNodeRef = String;

/// A loop edge's settings as a client may send them (`session` optional, default "continue").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdgeLoopInput {
    #[serde(with = "rt::serde_ext::int")]
    pub max_loops: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<WorkflowLoopSessionMode>,
}

/// A node as a client may send it: id/name/position optional (minted/placed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPatchNodeInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub r#type: WorkflowNodeType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<WorkflowPosition>,
    /// Laid over the type's default config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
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
}
impl WorkflowPatchNodeInput {
    /// `{ type }`: everything else minted, placed or defaulted.
    pub fn new(r#type: WorkflowNodeType) -> Self {
        Self {
            id: None,
            r#type,
            name: None,
            position: None,
            config: None,
            disabled: None,
            notes: None,
            retry: None,
            timeout_minutes: None,
            project_override: None,
        }
    }
}

/// One edit of a workflow, as a client sends it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum WorkflowPatchOp {
    AddNode {
        node: Box<WorkflowPatchNodeInput>,
    },
    /// `set`: top-level node fields; `config` is merged one level deep; `null` clears an optional field.
    UpdateNode {
        node: WorkflowNodeRef,
        set: Map,
    },
    RemoveNode {
        node: WorkflowNodeRef,
    },
    RenameNode {
        node: WorkflowNodeRef,
        to: String,
    },
    /// `loop`: make it a loop edge (§7.1; `session` defaults to "continue").
    Connect {
        source: WorkflowNodeRef,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_handle: Option<String>,
        target: WorkflowNodeRef,
        #[serde(skip_serializing_if = "Option::is_none")]
        r#loop: Option<WorkflowEdgeLoopInput>,
    },
    Disconnect {
        #[serde(skip_serializing_if = "Option::is_none")]
        edge_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<WorkflowNodeRef>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_handle: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        target: Option<WorkflowNodeRef>,
    },
    /// `Partial<WorkflowSettings>` (`notify` merged one level deep); `null` clears a field.
    SetSettings {
        settings: Map,
    },
    SetProject {
        project: WorkflowProject,
    },
    SetEnabled {
        enabled: bool,
    },
    /// `description`: `null` clears it.
    SetName {
        name: String,
        #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
        description: Option<Option<String>>,
    },
    /// `output`: `null` removes the pin.
    SetPinned {
        node: WorkflowNodeRef,
        output: Value,
    },
    /// An existing connection's loop settings (§7.1): `loop` makes it a loop edge or changes its settings; null makes it an
    /// ordinary edge again. The edge keeps its id.
    SetLoop {
        edge_id: String,
        r#loop: Option<WorkflowEdgeLoopInput>,
    },
}

// REST (§8.1)

/// TS `workflowRoutes`.
pub mod workflow_routes {
    use rt::uri::encode_uri_component as enc;

    pub const LIST: &str = "/api/workflows";
    pub const CREATE: &str = "/api/workflows";
    pub const VALIDATE: &str = "/api/workflows/validate";
    pub const BLOCK_TYPES: &str = "/api/workflows/block-types";
    pub const SCHEDULE_PREVIEW: &str = "/api/workflows/schedule-preview";
    pub const ACCOUNT_PREVIEW: &str = "/api/workflows/account-preview";
    /// GET, PUT, DELETE one workflow.
    pub fn workflow(id: &str) -> String {
        format!("/api/workflows/{}", enc(id))
    }
    /// POST `PatchWorkflowRequest`.
    pub fn patch(id: &str) -> String {
        format!("/api/workflows/{}/patch", enc(id))
    }
    /// POST: a copy, disabled.
    pub fn duplicate(id: &str) -> String {
        format!("/api/workflows/{}/duplicate", enc(id))
    }
    /// POST `RunWorkflowRequest`.
    pub fn run(id: &str) -> String {
        format!("/api/workflows/{}/run", enc(id))
    }
    /// POST: run one block.
    pub fn test_node(id: &str, node_id: &str) -> String {
        format!("/api/workflows/{}/nodes/{}/test", enc(id), enc(node_id))
    }
    /// POST `PreviewWorkflowExpressionRequest`.
    pub fn expression_preview(id: &str) -> String {
        format!("/api/workflows/{}/expression-preview", enc(id))
    }
    /// GET → `ListWorkflowRunsResponse`.
    pub fn runs(id: &str) -> String {
        format!("/api/workflows/{}/runs", enc(id))
    }
    /// GET → `GetWorkflowRunResponse`.
    pub fn run_detail(run_id: &str) -> String {
        format!("/api/workflow-runs/{}", enc(run_id))
    }
    /// POST.
    pub fn run_cancel(run_id: &str) -> String {
        format!("/api/workflow-runs/{}/cancel", enc(run_id))
    }
    /// POST.
    pub fn run_delete_temp_project(run_id: &str) -> String {
        format!("/api/workflow-runs/{}/delete-temp-project", enc(run_id))
    }
    /// GET → `GetWorkflowNodeOutputResponse`.
    pub fn node_output(run_id: &str, node_id: &str) -> String {
        format!("/api/workflow-runs/{}/nodes/{}/output", enc(run_id), enc(node_id))
    }
    /// GET: a block's stdout or stderr.
    pub fn node_log(run_id: &str, node_id: &str) -> String {
        format!("/api/workflow-runs/{}/nodes/{}/log", enc(run_id), enc(node_id))
    }
    pub const SECRETS: &str = "/api/workflow-secrets";
    /// PUT `SetWorkflowSecretRequest`, DELETE.
    pub fn secret(name: &str) -> String {
        format!("/api/workflow-secrets/{}", enc(name))
    }
    /// The reference index: what a workflow runs as sub-workflows, and every workflow that runs it.
    pub fn workflow_references(id: &str) -> String {
        format!("/api/workflow-references/workflows/{}", enc(id))
    }
    /// The reference index: every workflow whose agent blocks use a saved prompt.
    pub fn prompt_references(prompt_id: &str) -> String {
        format!("/api/workflow-references/prompts/{}", enc(prompt_id))
    }
    /// The reference index: every workflow whose agent blocks launch with an Agent Profile (`config.profileId`).
    pub fn profile_references(profile_id: &str) -> String {
        format!("/api/workflow-references/profiles/{}", enc(profile_id))
    }
    /// GET: gates across projects (`ListWorkflowGatesQuery`), waiting ones by default (spec 2026-11-10 §8).
    pub const GATES: &str = "/api/workflow-gates";
    /// POST: decide (or escalate) one gate of a run (`DecideWorkflowGateRequest`).
    pub fn gate_decide(run_id: &str, gate_id: &str) -> String {
        format!("/api/workflow-runs/{}/gates/{}/decide", enc(run_id), enc(gate_id))
    }
    /// POST: an in-chat agent's `report_step_result` (`ReportWorkflowStepRequest`, spec 2026-11-10 §5.2). The step is found from
    /// the request's agent principal (the calling chat), never a body field.
    pub const STEP_REPORT: &str = "/api/workflow-step-report";
}

string_enum! {
    /// `error.code` of the workflow routes.
    pub enum WorkflowErrorCode {
        WorkflowNotFound = "WORKFLOW_NOT_FOUND",
        RunNotFound = "RUN_NOT_FOUND",
        NodeNotFound = "NODE_NOT_FOUND",
        RevisionConflict = "REVISION_CONFLICT",
        InvalidWorkflow = "INVALID_WORKFLOW",
        InvalidRequest = "INVALID_REQUEST",
        WorkflowsUnavailable = "WORKFLOWS_UNAVAILABLE",
        LimitExceeded = "LIMIT_EXCEEDED",
        SecretInvalid = "SECRET_INVALID",
        RunNotActive = "RUN_NOT_ACTIVE",
        EngineUnavailable = "ENGINE_UNAVAILABLE",
        CallersChanged = "CALLERS_CHANGED",
        /// The run's input does not fit the manual trigger's declared inputs; `inputErrors` lists every problem (§4.2).
        InvalidInput = "INVALID_INPUT",
        GateNotFound = "GATE_NOT_FOUND",
        /// An in-chat caller that is not the gate's assigned decider (§6.3).
        GateNotDecider = "GATE_NOT_DECIDER",
        /// `report_step_result` from a chat that is not the current session of a running reporting step (§5.2).
        NotAWorkflowStep = "NOT_A_WORKFLOW_STEP",
        /// A `report_step_result` call that does not fit the step's declared outcomes/outputs; the message lists every problem.
        InvalidReport = "INVALID_REPORT",
    }
}

/// `WorkflowErrorBody["error"]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowErrorDetail {
    pub code: WorkflowErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<Vec<WorkflowProblem>>,
    /// The 0-based op a refused patch failed on (`POST …/patch`), or the entry a refused create failed on (its nodes first, then
    /// its edges).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op_index: Option<usize>,
    /// `INVALID_INPUT`: every input problem at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_errors: Option<Vec<WorkflowInputError>>,
}

/// Error body: `{ error: { code, message, problems? } }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowErrorBody {
    pub error: WorkflowErrorDetail,
}

/// GET /api/workflows?projectPath=
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWorkflowsResponse {
    pub workflows: Vec<WorkflowSummary>,
}

/// GET /api/workflows/:id
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetWorkflowResponse {
    pub workflow: Workflow,
    pub problems: Vec<WorkflowProblem>,
}

/// A connection as a client may send it: `source` and `target` name blocks by id or name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdgeInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<String>,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#loop: Option<WorkflowEdgeLoopInput>,
}

/// POST /api/workflows; id/revision/timestamps are minted by the daemon.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWorkflowRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    pub project: WorkflowProject,
    /// `Partial<WorkflowSettings>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Map>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<WorkflowPatchNodeInput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edges: Option<Vec<WorkflowEdgeInput>>,
    /// Mint names/positions for nodes that lack them (MCP).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_layout: Option<bool>,
}

/// PUT /api/workflows/:id
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceWorkflowRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub revision: i64,
    /// A [`Workflow`] without `id`, `revision`, `createdAt` and `updatedAt`.
    pub workflow: Map,
}

/// POST /api/workflows/:id/patch
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchWorkflowRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub revision: i64,
    pub ops: Vec<WorkflowPatchOp>,
    /// Refuse with 409 `CALLERS_CHANGED`, nothing saved, unless the workflows that run this one as a sub-workflow (directly or
    /// through others) are exactly these ids, and are known. The MCP sends what its approval card showed. Also
    /// `?expectCallers=<id,id…>` on `DELETE /api/workflows/:id` (an empty value: none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_callers: Option<Vec<String>>,
}

/// Create / replace / patch / duplicate all answer this.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowWriteResponse {
    pub workflow: Workflow,
    pub problems: Vec<WorkflowProblem>,
}

/// POST /api/workflows/validate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateWorkflowRequest {
    pub workflow: Value,
}
/// The answer to [`ValidateWorkflowRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateWorkflowResponse {
    pub problems: Vec<WorkflowProblem>,
}

/// POST /api/workflows/:id/run
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunWorkflowRequest {
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<bool>,
    /// Test/retry: start at this node, taking upstream outputs from pinned data or `sourceRunId`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_node_id: Option<String>,
    /// Retry: re-run this run's failed blocks, reusing its succeeded outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<String>,
    /// Use pinned outputs where present (test runs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_pinned: Option<bool>,
    /// Ignore the overlap policy (the UI's "run anyway").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
    /// Refuse with 409 `REVISION_CONFLICT`, before any block starts, unless the workflow is at this revision: the run then
    /// executes exactly that definition (the MCP's `run_workflow {revision}`; unified MCP design 2026-10-15 §4.1, §7.2). Absent:
    /// whatever revision is current.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i64>,
}
/// The answer to [`RunWorkflowRequest`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunWorkflowResponse {
    pub run_id: Option<String>,
    /// Set when the overlap policy skipped the fire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<WorkflowRunSkipReason>,
    /// Why it was skipped or queued, in words (e.g. "previous run is waiting on gate “Deploy?”").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_detail: Option<String>,
}

/// POST /api/workflow-runs/:runId/gates/:gateId/decide
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DecideWorkflowGateRequest {
    /// A choice id of the gate; required unless `escalate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    /// Required when the choice's `comment` is "required", and whenever an agent decides or escalates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Agent deciders only: hand the gate to the person instead of deciding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub escalate: Option<bool>,
}
/// The answer to [`DecideWorkflowGateRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideWorkflowGateResponse {
    /// True when an earlier decision stood: nothing changed, `decision` is that one.
    pub already_decided: bool,
    /// The decision that stands (absent after an escalation).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<WorkflowGateDecision>,
    /// The gate after the call.
    pub gate: WorkflowGateState,
}

/// GET /api/workflow-gates?projectPath=&includeDecided=1 (the query string carries `includeDecided` as "1").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListWorkflowGatesQuery {
    /// Only gates of runs in this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    /// Also decided (and cancelled) gates of retained runs; default only waiting ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_decided: Option<bool>,
}
/// The answer to [`ListWorkflowGatesQuery`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWorkflowGatesResponse {
    /// Oldest first.
    pub gates: Vec<WorkflowGateState>,
}

/// POST /api/workflow-step-report (spec 2026-11-10 §5.2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReportWorkflowStepRequest {
    /// One of the step's declared outcome ids; required when it declares outcomes, refused when it declares none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// ≤ `WORKFLOW_LIMITS.report_summary_chars`.
    pub summary: String,
    /// The step's declared outputs by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map>,
}
/// The answer to [`ReportWorkflowStepRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportWorkflowStepResponse {
    /// Always `true`: persisted on the block's run before this answer.
    pub recorded: bool,
    pub run_id: String,
    pub workflow_id: String,
    pub node_id: String,
    pub node_name: String,
    /// An earlier valid report of the same pass was replaced.
    pub replaced: bool,
    pub report: WorkflowStepReport,
}

/// GET /api/workflows/:id/runs?before=&limit=
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWorkflowRunsResponse {
    pub runs: Vec<WorkflowRunSummary>,
    /// Pass as `before` for the next page; null = no more.
    pub before: Option<String>,
}

/// GET /api/workflow-runs/:runId (block outputs are previews; see `outputTruncated`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetWorkflowRunResponse {
    pub run: WorkflowRun,
}

/// GET …/nodes/:nodeId/output
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetWorkflowNodeOutputResponse {
    pub output: Value,
}

/// A workflow as the reference index names it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowReference {
    pub workflow_id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub revision: i64,
    pub project: WorkflowProject,
    /// The workspace of its own project (an existing project's, or a temp project's), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// GET /api/workflow-references/workflows/:id, from the index the workflow store keeps in step with every save and delete
/// (rebuilt from `workflows.json` at startup). Answers for any id, stored or not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowReferencesResponse {
    /// Moves on every change to the index (a definition saved or deleted, a rebuild).
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub workflow_id: String,
    /// The sub-workflow ids its `workflow` blocks run, in block order, each once ([] when it is not stored).
    pub calls: Vec<String>,
    /// Every workflow that runs it as a sub-workflow, directly or through others. `null`: unknown (a definition this build cannot
    /// read may run it, or the definitions could not be read), and a caller must fail closed (never read it as "no callers");
    /// `unknownReason` says why.
    pub callers: Option<Vec<WorkflowReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_reason: Option<String>,
}

/// A block, as the reference index names it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowReferenceNode {
    pub id: String,
    pub name: String,
}

/// `WorkflowReference & { nodes }`: a workflow and its blocks that use something.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowReferenceUse {
    #[serde(flatten)]
    pub reference: WorkflowReference,
    pub nodes: Vec<WorkflowReferenceNode>,
}

/// GET /api/workflow-references/prompts/:promptId
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptReferencesResponse {
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub prompt_id: String,
    /// Every stored workflow with an agent block whose prompt is `{kind: "saved", promptId}`, with those blocks.
    pub workflows: Vec<WorkflowReferenceUse>,
    /// Set when the list may be incomplete (a definition this build cannot read may use the prompt, or the definitions could not
    /// be read): a caller must treat the prompt as used (fail closed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_reason: Option<String>,
}

/// GET /api/workflow-references/profiles/:profileId: what the Agent Profile delete guard lists
/// (`DeleteSessionProfileQuery.expectWorkflowUses`). Same shape and fail-closed rule as [`PromptReferencesResponse`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileReferencesResponse {
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub profile_id: String,
    /// Every stored workflow with an agent block whose `config.profileId` is this profile, with those blocks.
    pub workflows: Vec<WorkflowReferenceUse>,
    /// Set when the list may be incomplete: a caller must treat the profile as used (fail closed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_reason: Option<String>,
}

/// POST /api/workflows/account-preview
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountPreviewRequest {
    pub chain: Vec<AgentChainEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
}
/// The answer to [`AccountPreviewRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountPreviewResponse {
    pub decision: AccountSelectionDecision,
}

/// GET /api/workflows/schedule-preview?cron=&tz=&count=
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SchedulePreviewResponse {
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub next: Vec<String>,
}

string_enum! {
    /// How a template is previewed.
    #[derive(Default)]
    pub enum ExpressionPreviewMode {
        /// As a text field renders.
        #[default]
        Text = "text",
        /// A lone `{{ … }}` keeps its raw value (rule sides, Stop values, sub-workflow input).
        Value = "value",
    }
}

/// POST /api/workflows/:id/expression-preview: render `{{ … }}` templates against recorded data, read-only.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewWorkflowExpressionRequest {
    /// 1 to `EXPRESSION_PREVIEW_LIMITS.max_templates` templates, each at most `MAX_TEMPLATE_LENGTH` characters.
    pub templates: Vec<String>,
    /// The block (id or name) whose point of view to take: it decides `input`, and hides itself and its downstream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The run whose recorded outputs to read; default the latest run that reached `node`, else the latest run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Pinned outputs replace recorded ones (as a test run uses them).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_pinned: Option<bool>,
    /// Absent = text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<ExpressionPreviewMode>,
}

/// One template's preview; secret values never appear (they read as `«secret:NAME»`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionPreviewResult {
    /// Text mode: the rendered text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Value mode: the raw value (a template that is not one lone `{{ … }}` renders to text); absent when it read nothing
    /// (`missing`) or was cut (`valueJson`).
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// Value mode: the value's JSON type ("string", "number", "object", "array", "boolean", "null").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_type: Option<String>,
    /// Value mode: the lone expression read nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<bool>,
    /// Value mode, cut: the head of the value's JSON text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_json: Option<String>,
    /// `text` / `valueJson` was cut to fit. `bytes`: the whole size in UTF-8 bytes, a lower bound when the render itself stopped at
    /// the cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    pub bytes: usize,
    /// What a run would record as the block's warnings (paths that read nothing, filters that failed); at most 50.
    pub warnings: Vec<String>,
    /// Warnings past the 50 listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings_omitted: Option<usize>,
    /// Parse errors (a broken `{{ … }}` renders as written), deduplicated; at most 50.
    pub errors: Vec<String>,
    /// Parse errors past the 50 listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors_omitted: Option<usize>,
}

/// A value's shape: its JSON type, plus an object's keys (each key's type) or a list's length and first item's keys.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionShape {
    pub r#type: String,
    /// Object: key → type ("string", "number", "object", "array (3)"…).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys_omitted: Option<usize>,
    /// Array.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
    /// Array whose first item is an object: that item's keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_keys: Option<IndexMap<String, String>>,
    /// Why the shape is not given (a large output not read by any template here).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A block a template can read, in [`WorkflowExpressionContextOutline`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionNodeOutline {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<WorkflowExpressionShape>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `{{ workflow }}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionWorkflowOutline {
    pub id: String,
    pub name: String,
}

/// `{{ loop }}` from the block's point of view.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionLoopOutline {
    #[serde(with = "rt::serde_ext::int")]
    pub pass: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<WorkflowExpressionShape>,
}

/// What the context held: the roots a template may read and the shape of each.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionContextOutline {
    /// Absent when the block receives nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<WorkflowExpressionShape>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<WorkflowExpressionShape>,
    /// Every block a template here can read, by name.
    pub nodes: IndexMap<String, WorkflowExpressionNodeOutline>,
    pub run: Map,
    pub project: Map,
    pub workflow: WorkflowExpressionWorkflowOutline,
    /// Secret names (`{{ secrets.NAME }}`); values are never shown.
    pub secrets: Vec<String>,
    /// `{{ loop.pass }}` and the shape of `{{ loop.feedback }}` from the block's point of view (spec 2026-11-10 §7.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#loop: Option<WorkflowExpressionLoopOutline>,
}

/// The block whose point of view a preview took.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowExpressionPreviewNode {
    pub id: String,
    pub name: String,
    pub r#type: WorkflowNodeType,
}

string_enum! {
    /// Which run a preview read.
    #[derive(Default)]
    pub enum WorkflowExpressionPreviewRunSource {
        /// `runId`.
        Requested = "requested",
        /// The latest run that reached the block.
        ReachedNode = "reached-node",
        /// The latest run.
        Latest = "latest",
        /// No run.
        #[default]
        None = "none",
    }
}

/// Where a preview's data came from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowExpressionPreviewSource {
    pub run: WorkflowExpressionPreviewRunSource,
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_status: Option<WorkflowRunStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_test: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_queued_at: Option<String>,
    /// Names of the blocks whose pinned outputs were used.
    pub pinned: Vec<String>,
}

/// The answer to [`PreviewWorkflowExpressionRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewWorkflowExpressionResponse {
    pub results: Vec<WorkflowExpressionPreviewResult>,
    /// The block whose point of view was taken; null when none was named.
    pub node: Option<WorkflowExpressionPreviewNode>,
    /// Where the data came from.
    pub source: WorkflowExpressionPreviewSource,
    pub available: WorkflowExpressionContextOutline,
    /// What the preview does not reproduce (e.g. an agent prompt's `{variables}`, `project.branch`).
    pub notes: Vec<String>,
}

/// GET /api/workflows/block-types
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowBlockTypeInfo {
    pub r#type: WorkflowNodeType,
    pub category: WorkflowNodeCategory,
    pub title: String,
    pub description: String,
    /// Output handles this type exposes (switch: computed per config).
    pub handles: Vec<String>,
    /// JSON schema of `config`.
    pub config_schema: Value,
    pub example: Value,
    /// Shape of `output`, in words.
    pub output: String,
    /// The type's full contract (arguments, result, limits…); absent from older daemons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guide: Option<Vec<WorkflowGuideSection>>,
}
/// The answer of `workflow_routes::BLOCK_TYPES`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowBlockTypesResponse {
    pub types: Vec<WorkflowBlockTypeInfo>,
    /// The `{{…}}` / `{variable}` guide, markdown.
    pub expression_guide: String,
}

/// GET /api/workflow-secrets?workflowId=
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWorkflowSecretsResponse {
    pub secrets: Vec<WorkflowSecretName>,
}
/// PUT /api/workflow-secrets/:name?workflowId=
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetWorkflowSecretRequest {
    pub value: String,
}

#[cfg(test)]
#[path = "types_test.rs"]
mod types_test;
