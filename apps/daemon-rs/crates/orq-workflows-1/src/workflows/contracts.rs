//! Port of apps/daemon/src/workflows/contracts.ts
//!
//! Internal workflow contracts. Agent sessions use [`DaemonApi`] so route gates apply. Executors persist [`WaitingOn`] before
//! side effects; the engine redacts outputs, errors, warnings and logs before persistence or broadcast.
//!
//! In this port:
//! - A definition in memory is an `Rc<Workflow>`: nobody changes one in place, so TS's `structuredClone` of it is `Rc::clone`.
//! - A TS `() => void` unsubscribe is a [`Subscription`] (`off()`; dropping it keeps the listener).
//! - An `async fn` here is lazy. Where TS calls one without awaiting it at once, spawn it: `rt::spawn(async move { store.save(&run).await })`.
//! - `run.json` is only cast by TS: a missing or odd field reads as its default and never refuses the run (or the wait) around it,
//!   and is written back as it was read while nobody changes it (`as_read`). Only `blocks` must be an object.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSelectionDecision, AgentAccountsResponse, AgentChainEntry, AgentHop, DecideWorkflowGateRequest, DecideWorkflowGateResponse,
    ExpressionContext, ListWorkflowGatesQuery, ListWorkflowGatesResponse, ListWorkflowRunsResponse, RenderResult, RenderValueResult,
    ReportWorkflowStepResponse, RunWorkflowRequest, RunWorkflowResponse, StepReportArgs, UsageResponse, Workflow, WorkflowBlockError,
    WorkflowBlockErrorKind, WorkflowBlockLogs, WorkflowBlockPass, WorkflowBlockRun, WorkflowGateDeciderKind, WorkflowGateDecision, WorkflowGatePhase, WorkflowGateState,
    WorkflowLoopSessionMode, WorkflowNode, WorkflowNodeType, WorkflowRun, WorkflowRunSkipReason, WorkflowRunStartedBy, WorkflowRunSummary,
    WorkflowSecretName, WorkflowStepReport, WorkflowSummary, WorkflowTriggerKind, WorkflowTriggerPayload,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_api_workflows_2::api_pkg::workflows::types::lenient_definition;
use orq_config_3::config_pkg::{AccountCooldown, ShellKind, StopAs, WorkflowConfigOf, WorkflowGateTimeoutThen};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::events::Subscription;
use rt::serde_ext::{AsRead, lenient, lenient_vec};
use rt::{ErrorClass, LocalBoxFuture, Promise, Result, json};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

type Map = serde_json::Map<String, Value>;

/// The entries of `map` that read as a `T`; the others are dropped.
fn readable<T: DeserializeOwned>(map: Map) -> IndexMap<String, T> {
    map.into_iter().filter_map(|(key, value)| Some((key, serde_json::from_value(value).ok()?))).collect()
}
/// `lenient` for a map, entry by entry; anything that is no object is an error.
fn lenient_map<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> std::result::Result<IndexMap<String, T>, D::Error> {
    Map::deserialize(from).map(readable)
}
/// [`lenient_map`] for an optional map: anything that is no object is absent.
fn lenient_map_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> std::result::Result<Option<IndexMap<String, T>>, D::Error> {
    Ok(lenient::<D, Option<Map>>(from)?.map(readable))
}

/// TS `interface A extends B`: `A` derefs to its flattened `B` field.
macro_rules! extends {
    ($name:ident.$field:ident: $base:ident) => {
        impl Deref for $name {
            type Target = $base;
            fn deref(&self) -> &$base {
                &self.$field
            }
        }
        impl DerefMut for $name {
            fn deref_mut(&mut self) -> &mut $base {
                &mut self.$field
            }
        }
    };
}

// Clock / ids (injectable for tests: no sleeps anywhere)

/// The clock and timers of the workflow code, used as `Rc<dyn Clock>`.
pub trait Clock {
    /// `new Date()`.
    fn now(&self) -> Date;
    /// Runs `f` once after `ms`, unless cancelled.
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer;
}

/// What [`Clock::set_timeout`] returns. Dropping it does not cancel the timer.
#[derive(Clone)]
pub struct ClockTimer(Rc<dyn Fn()>);
impl ClockTimer {
    /// A timer that `cancel` stops.
    pub fn new(cancel: impl Fn() + 'static) -> Self {
        Self(Rc::new(cancel))
    }
    /// Stops it; harmless once it fired.
    pub fn cancel(&self) {
        (self.0)()
    }
}
impl From<rt::time::Timer> for ClockTimer {
    fn from(timer: rt::time::Timer) -> Self {
        Self::new(move || timer.clear())
    }
}

/// Makes a new unique id.
pub type MintId = Rc<dyn Fn() -> String>;

/// The workflow log. `meta` is an object (`json!({ "runId": id })`), or `Value::Null` where TS passes none.
pub trait WorkflowLogger {
    fn debug(&self, msg: &str, meta: Value);
    fn info(&self, msg: &str, meta: Value);
    fn warn(&self, msg: &str, meta: Value);
    fn error(&self, msg: &str, meta: Value);
}

// Definitions (service.rs)

/// The stored definitions.
pub trait WorkflowStore {
    /// Every definition, in stored order.
    fn list(&self) -> Vec<Rc<Workflow>>;
    fn get(&self, id: &str) -> Option<Rc<Workflow>>;
    /// Fires after a definition is persisted (create, replace, patch, duplicate, enable).
    fn on_changed(&self, listener: Rc<dyn Fn(&Rc<Workflow>)>) -> Subscription;
    /// Fires with its id after a definition is deleted.
    fn on_deleted(&self, listener: Rc<dyn Fn(&str)>) -> Subscription;
}

// Secrets (secrets.rs, §5.7)

/// `Pick<SecretStore, "resolve">`: all the engine needs of the store.
pub trait SecretResolver {
    /// name -> value, a workflow's own secrets shadowing global ones. Engine-internal only.
    fn resolve(&self, workflow_id: &str) -> IndexMap<String, String>;
}

/// The workflow secrets.
#[async_trait(?Send)]
pub trait SecretStore: SecretResolver {
    /// Names only: values never leave the daemon.
    fn list(&self, workflow_id: Option<&str>) -> Vec<WorkflowSecretName>;
    async fn set(&self, name: &str, value: &str, workflow_id: Option<&str>) -> Result<()>;
    /// False when there was none.
    async fn delete(&self, name: &str, workflow_id: Option<&str>) -> Result<bool>;
    async fn delete_for_workflow(&self, workflow_id: &str) -> Result<()>;
}

/// Replaces every secret value (≥ 4 chars) with `«secret:NAME»`, deep through JSON values.
pub trait Redactor {
    fn text(&self, value: &str) -> String;
    /// Keys are left as written. A typed value: [`redact_as`].
    fn value(&self, value: Value) -> Value;
}

/// [`Redactor::value`] of a typed `value` (TS's `value<T>`). Fails when a redacted text no longer fits its field (a secret that
/// spells an enum's value): never fall back to the unredacted `value` then.
pub fn redact_as<T: Serialize + DeserializeOwned>(redactor: &(impl Redactor + ?Sized), value: &T) -> Result<T> {
    json::from_value(redactor.value(json::to_value(value)))
}

// Runs on disk (run-store.rs, §5.8)

rt::string_enum! {
    /// The command an agent wait's id belongs to.
    #[derive(Default)]
    pub enum AgentWaitCommand {
        #[default]
        Turn = "turn",
        Interrupt = "interrupt",
        Account = "account",
        Answer = "answer",
        Approval = "approval",
    }
}

/// An agent block's (or a gate's reviewer's) wait: `Omit<Extract<WaitingOn, { kind: "agent" }>, "kind">`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentWait {
    #[serde(deserialize_with = "lenient")]
    pub session_id: String,
    /// The command id minted and persisted BEFORE its POST (host receipts dedupe a re-post).
    #[serde(deserialize_with = "lenient")]
    pub command_id: String,
    #[serde(deserialize_with = "lenient")]
    pub command: AgentWaitCommand,
    /// `turn_baseline(summary)` taken before the turn was sent (chat-client).
    #[serde(deserialize_with = "lenient")]
    pub baseline: Value,
    #[serde(deserialize_with = "lenient")]
    pub deadline_at: String,
    /// The failover loop's step (agent/failover.rs owns the vocabulary).
    #[serde(deserialize_with = "lenient")]
    pub phase: String,
    /// Everything else the agent block needs to resume (chain position, tried accounts, …).
    #[serde(deserialize_with = "lenient")]
    pub state: Map,
    #[serde(flatten)]
    pub extra: Map,
}

/// A sandbox attempt's wait. `spawning` is the marker persisted BEFORE the spawn (pid/starttime 0): a restart that finds it
/// adopts the runner from the attempt's `handle.json`, or reads its exit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessWait {
    #[serde(deserialize_with = "lenient")]
    pub pid: i64,
    #[serde(deserialize_with = "lenient")]
    pub starttime: i64,
    #[serde(deserialize_with = "lenient")]
    pub attempt_dir: String,
    #[serde(deserialize_with = "lenient")]
    pub deadline_at: String,
    /// Absent or `true`.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub spawning: Option<bool>,
    #[serde(flatten)]
    pub extra: Map,
}

rt::string_enum! {
    /// Why a block waits on a timer.
    #[derive(Default)]
    pub enum TimerPurpose {
        #[default]
        Wait = "wait",
        RetryDelay = "retry-delay",
        WaitForReset = "wait-for-reset",
    }
}

/// A wait for an instant.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TimerWait {
    #[serde(deserialize_with = "lenient")]
    pub until: String,
    #[serde(deserialize_with = "lenient")]
    pub purpose: TimerPurpose,
    #[serde(flatten)]
    pub extra: Map,
}

/// A Run workflow block's wait.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChildRunWait {
    #[serde(deserialize_with = "lenient")]
    pub run_id: String,
    #[serde(flatten)]
    pub extra: Map,
}

/// A request in flight.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HttpWait {
    #[serde(deserialize_with = "lenient")]
    pub method: String,
    #[serde(deserialize_with = "lenient")]
    pub started_at: String,
    #[serde(flatten)]
    pub extra: Map,
}

/// [`GateWait::decider`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GateWaitDecider {
    #[serde(deserialize_with = "lenient")]
    pub kind: WorkflowGateDeciderKind,
    #[serde(deserialize_with = "lenient")]
    pub label: String,
}

/// [`GateWait::launcher`]. One without its command id is none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateWaitLauncher {
    pub command_id: String,
    /// Absent or `true`.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub delivered: Option<bool>,
}

/// [`GateWait::loop_limit`]. One without both names is none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateWaitLoopLimit {
    pub edge_id: String,
    pub handle: String,
}

/// A gate's wait (spec 2026-11-10 §6.2): a gate block's, or a loop-limit gate's on a loop edge's source block (§7.2). Persisted
/// BEFORE any notification or decider launch; a wait state (no agent or process slot). The gate's full record is
/// `PersistedRun.gates[gate_id]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GateWait {
    #[serde(deserialize_with = "lenient")]
    pub gate_id: String,
    #[serde(deserialize_with = "lenient")]
    pub opened_at: String,
    #[serde(deserialize_with = "lenient")]
    pub phase: WorkflowGatePhase,
    /// When the current phase started (the person phase's `timeout.minutes` count from it).
    #[serde(deserialize_with = "lenient")]
    pub phase_started_at: String,
    /// The current phase's persisted deadline, re-armed after a restart.
    #[serde(deserialize_with = "lenient")]
    pub phase_deadline_at: String,
    #[serde(deserialize_with = "lenient")]
    pub decider: GateWaitDecider,
    /// The reviewer agent's chat, or the launcher's thread, once known.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub decider_session_id: Option<String>,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub escalated_at: Option<String>,
    /// The decider agent's resume state (agent decider; same vocabulary as the agent block's).
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentWait>,
    /// Reminders the reviewer agent got after a turn that settled without a decision (at most one).
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reminders: Option<i64>,
    /// Absent or `true`: the reviewer's current turn ended (its agent state cleared in this same write) and the gate has not
    /// acted on it yet: a restart then reminds or escalates, never a new reviewer chat.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub turn_ended: Option<bool>,
    /// The launcher's queued message: its command id is minted and persisted BEFORE the first post (the host's receipt dedupes a
    /// re-post after a restart); `delivered` once the chat took it.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub launcher: Option<GateWaitLauncher>,
    /// A loop-limit gate (§7.2), engine-owned: the block finished (its output kept) on `handle`, whose loop edge `edge_id` was at
    /// its limit. Its gate id is minted and persisted here with the block's finish, BEFORE the record is stored and the person
    /// pushed; a restart re-opens or re-awaits exactly that gate. The block's executor never resumes this wait.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub loop_limit: Option<GateWaitLoopLimit>,
    #[serde(flatten)]
    pub extra: Map,
}

/// What a running block waits on, persisted so a restarted daemon can resume it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WaitingOn {
    Agent(AgentWait),
    Process(ProcessWait),
    Timer(TimerWait),
    ChildRun(ChildRunWait),
    Http(HttpWait),
    Gate(Box<GateWait>),
    /// A wait this build cannot read (another version's), kept as written.
    #[serde(untagged)]
    Other(Value),
}
impl WaitingOn {
    /// `waitingOn.kind` ("" when an unreadable one names none).
    pub fn kind(&self) -> &str {
        match self {
            Self::Agent(_) => "agent",
            Self::Process(_) => "process",
            Self::Timer(_) => "timer",
            Self::ChildRun(_) => "child-run",
            Self::Http(_) => "http",
            Self::Gate(_) => "gate",
            Self::Other(value) => value.get("kind").and_then(Value::as_str).unwrap_or_default(),
        }
    }
    /// The wait, when it is an agent's.
    pub fn as_agent(&self) -> Option<&AgentWait> {
        if let Self::Agent(wait) = self { Some(wait) } else { None }
    }
    /// The wait, when it is a gate's.
    pub fn as_gate(&self) -> Option<&GateWait> {
        if let Self::Gate(wait) = self { Some(wait) } else { None }
    }
    /// The wait, when it is a gate's.
    pub fn as_gate_mut(&mut self) -> Option<&mut GateWait> {
        if let Self::Gate(wait) = self { Some(wait) } else { None }
    }
}
macro_rules! waits {
    ($($variant:ident($wait:ty)),*) => {
        $(impl From<$wait> for WaitingOn {
            fn from(wait: $wait) -> Self {
                Self::$variant(wait.into())
            }
        })*
    };
}
waits!(Agent(AgentWait), Process(ProcessWait), Timer(TimerWait), ChildRun(ChildRunWait), Http(HttpWait), Gate(GateWait));

/// A block of a run as `run.json` keeps it. Derefs to the wire's block (`block.status`), except `passes`, which is this struct's.
/// Build one with `WorkflowBlockRun::new(..).into()`.
///
/// Plain data, with no identity: where the engine tells a stale execution by its block OBJECT (a loop's reset replaces it), it
/// keeps its own token beside the run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PersistedBlockState {
    /// `extends WorkflowBlockRun`. Its own `passes` stays `None`; its `extra` holds the unknown keys of the whole block.
    #[serde(flatten)]
    pub block: WorkflowBlockRun,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<WaitingOn>,
    /// The whole output, when it is bigger than the inline preview (the file under the attempt dir).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    // Loops (spec 2026-11-10 §7.2; engine-internal, never on the wire)
    /// Earlier passes, as persisted (their output files; an interruption still to settle).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub passes: Option<Vec<PersistedBlockPass>>,
    /// Attempts the block's earlier passes used. `attempt` counts within the pass (the retry policy and `{{ run.attempt }}` read
    /// it); storage (attempt directories, output files, a Run workflow block's child-run id) is keyed by
    /// `pass_attempt_base + attempt`, unique across passes.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pass_attempt_base: Option<i64>,
    /// The loop edge whose reset started this pass.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub loop_edge_id: Option<String>,
}
extends!(PersistedBlockState.block: WorkflowBlockRun);
impl From<WorkflowBlockRun> for PersistedBlockState {
    /// `block` with none of the store's own fields (its `passes` are kept, as persisted ones).
    fn from(mut block: WorkflowBlockRun) -> Self {
        let passes = block.passes.take().map(|passes| passes.into_iter().map(Into::into).collect());
        Self { block, waiting_on: None, output_file: None, passes, pass_attempt_base: None, loop_edge_id: None }
    }
}

/// A block's keys in the order the engine sets them, for the ones set in one go; `extra`'s are where they were read.
#[rustfmt::skip]
const BLOCK_KEYS: [&str; 32] = [
    "nodeId", "name", "type", "status", "attempt", "pass", "passes", "passAttemptBase", "loopEdgeId", "loopFeedback", "queuedAt", "startedAt",
    "selection", "sessionNote", "sessionId", "hops", "activity", "childRunId", "logs", "report", "warnings", "pinned",
    "output", "outputTruncated", "outputFile", "handle", "error", "waitingOn", "waitingUntil", "gateId", "endedAt",
    "interruptedFrom",
];

impl PersistedBlockState {
    fn has_key(&self, key: &str) -> bool {
        match key {
            "nodeId" | "name" | "type" | "status" | "attempt" => true,
            "pass" => self.pass.is_some(),
            "passes" => self.passes.is_some(),
            "passAttemptBase" => self.pass_attempt_base.is_some(),
            "loopEdgeId" => self.loop_edge_id.is_some(),
            "loopFeedback" => self.loop_feedback.is_some(),
            "queuedAt" => self.queued_at.is_some(),
            "startedAt" => self.started_at.is_some(),
            "selection" => self.selection.is_some(),
            "sessionNote" => self.session_note.is_some(),
            "sessionId" => self.session_id.is_some(),
            "hops" => self.hops.is_some(),
            "activity" => self.activity.is_some(),
            "childRunId" => self.child_run_id.is_some(),
            "logs" => self.logs.is_some(),
            "report" => self.report.is_some(),
            "warnings" => self.warnings.is_some(),
            "pinned" => self.pinned.is_some(),
            "output" => self.output.is_some(),
            "outputTruncated" => self.output_truncated.is_some(),
            "outputFile" => self.output_file.is_some(),
            "handle" => self.handle.is_some(),
            "error" => self.error.is_some(),
            "waitingOn" => self.waiting_on.is_some(),
            "waitingUntil" => self.waiting_until.is_some(),
            "gateId" => self.gate_id.is_some(),
            "endedAt" => self.ended_at.is_some(),
            _ => false,
        }
    }

    /// The block's keys in the order of TS's object, which has them in the order they were set: the ones it had keep their place, and the
    /// ones set since follow: `set` first, in that order, then the others in the engine's usual one.
    pub fn keys_in_order(&self, set: &[&'static str]) -> Vec<Cow<'static, str>> {
        let had = self.origin.keys();
        // `waitingUntil` holds its place without a value too, from an executor's `waitingUntil: undefined` until it is deleted.
        let kept = |key: &str| key == "waitingUntil" || self.has_key(key) || self.extra.contains_key(key) || self.origin.odd(key).is_some();
        let mut keys: Vec<_> = had.iter().filter(|key| kept(key)).cloned().collect();
        // What every block has was there from the start, or its record is odd.
        let (first, usual) = BLOCK_KEYS.split_at(5);
        let first = if had.is_empty() { first } else { &[] };
        for key in first.iter().chain(set).chain(usual).filter(|key| self.has_key(key) || (set.contains(key) && **key == "waitingUntil")) {
            if !keys.iter().any(|kept| kept == key) {
                keys.push(Cow::Borrowed(*key));
            }
        }
        keys
    }

    /// Notes where the keys set since the last call stand ([`keys_in_order`](Self::keys_in_order)): called after every change of a run's
    /// block, and between two changes TS makes in another order than the usual one.
    pub fn note_keys(&mut self, set: &[&'static str]) {
        let keys = self.keys_in_order(set);
        if keys != self.origin.keys() {
            self.block.origin = self.origin.in_order(keys);
        }
    }

    /// TS's `delete block[key]`, beside clearing the field: set again, the key comes last.
    pub fn drop_key(&mut self, key: &str) {
        if !self.origin.is_plain() {
            self.block.origin = self.origin.without(key);
        }
    }
}

/// Written in the order of its keys as noted, else in the engine's; a record's own order is what it was read with.
macro_rules! keys_in_order {
    ($($name:ident.$inner:ident),+) => {$(
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                struct Fields<'a>(&'a $name);
                impl Serialize for Fields<'_> {
                    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                        $name::serialize(self.0, serializer)
                    }
                }
                let mut fields = match json::to_value(&Fields(self)) {
                    Value::Object(fields) => fields,
                    other => return other.serialize(serializer),
                };
                let mut out = Map::new();
                for key in self.$inner.origin.keys().iter().map(|key| &**key).chain(BLOCK_KEYS) {
                    if let Some(value) = fields.shift_remove(key) {
                        out.insert(key.to_owned(), value);
                    }
                }
                out.extend(fields);
                out.serialize(serializer)
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                let raw = <Value as Deserialize>::deserialize(deserializer)?;
                let mut read = $name::deserialize(&raw).map_err(serde::de::Error::custom)?;
                if let Value::Object(object) = &raw {
                    let keys = object.keys().map(|key| Cow::Owned(key.clone())).collect();
                    read.$inner.origin = read.$inner.origin.in_order(keys);
                }
                Ok(read)
            }
        }
    )+};
}
keys_in_order!(PersistedBlockState.block, PersistedBlockPass.pass);

/// One earlier pass of a block, as `run.json` keeps it. Derefs to the wire's pass.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PersistedBlockPass {
    #[serde(flatten)]
    pub pass: WorkflowBlockPass,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    /// The pass was running when a loop reset it: what it waited on (an agent turn, a process, a child run…). Cleared once its
    /// executor has been stopped; a restart before that stops it then.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub interrupted_from: Option<WaitingOn>,
}
extends!(PersistedBlockPass.pass: WorkflowBlockPass);
impl From<WorkflowBlockPass> for PersistedBlockPass {
    fn from(pass: WorkflowBlockPass) -> Self {
        Self { pass, output_file: None, interrupted_from: None }
    }
}

/// What an executor knows of the loop that ran its block again (spec 2026-11-10 §7.3): set on [`NodeExecutionContext`] from a
/// block's second pass on.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeLoopContext {
    /// This block's pass (≥ 2).
    pub pass: i64,
    /// The loop edge whose reset started this pass.
    pub edge_id: String,
    /// "Workflow loop: pass `loop_pass` of up to `max_passes`": the edge's count + 1, its limit + 1.
    pub loop_pass: i64,
    pub max_passes: i64,
    /// The edge's session option: it applies to every agent block of the reset set.
    pub session: WorkflowLoopSessionMode,
    /// This block is the loop edge's target (only the target receives the feedback).
    pub target: bool,
    pub source_name: String,
    pub target_name: String,
    pub feedback: Option<String>,
    /// This block's previous pass (its session, report and output preview), when it ran one.
    pub previous: Option<WorkflowBlockPass>,
}

rt::string_enum! {
    /// Why a `queued` run has not started: the one pending fire of an overlap:"queue" workflow, waiting for its active run to
    /// end; or the global run cap (engine).
    pub enum QueuedFor { Overlap = "overlap", Capacity = "capacity", ..Unknown }
}

fn version_1() -> i64 {
    1
}

/// `run.json`. `extends Omit<WorkflowRun, "blocks">`; derefs to the run's summary (`run.status`). Build one with
/// [`PersistedRun::new`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct PersistedRun {
    /// Always 1.
    #[serde(default = "version_1", with = "rt::serde_ext::int")]
    pub version: i64,
    /// Its `extra` holds the unknown keys of the whole run.
    #[serde(flatten)]
    pub summary: WorkflowRunSummary,
    // `WorkflowRun`'s own fields
    /// The frozen definition the run started with. One that is no object has no blocks: [`PersistedRun::unresumable`].
    #[serde(default, deserialize_with = "shared_definition")]
    pub definition: Rc<Workflow>,
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub sub_workflow_revisions: Option<IndexMap<String, i64>>,
    #[serde(default, deserialize_with = "lenient")]
    pub trigger_payload: Option<WorkflowTriggerPayload>,
    #[serde(deserialize_with = "lenient_map")]
    pub blocks: IndexMap<String, PersistedBlockState>,
    /// Taken edges (ids).
    #[serde(default, deserialize_with = "lenient_vec")]
    pub taken_edges: Vec<String>,
    /// Dead edges (ids).
    #[serde(default, deserialize_with = "lenient_vec")]
    pub dead_edges: Vec<String>,
    /// `unknown`: a present `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub final_output: Option<Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub started_by: Option<WorkflowRunStartedBy>,
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub gates: Option<IndexMap<String, WorkflowGateState>>,
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub loop_counters: Option<IndexMap<String, i64>>,
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub loop_limits: Option<IndexMap<String, i64>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parked_ms: Option<i64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parked_since: Option<String>,
    // The store's own fields
    /// Sub-workflow depth (0 = top level).
    #[serde(default, deserialize_with = "lenient")]
    pub depth: i64,
    /// Outputs reused by a retry (`retry_of`) or taken from pins (test runs), by node id.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub seeded_outputs: Option<Map>,
    /// The node a partial test run starts from.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub from_node_id: Option<String>,
    /// Test one block: only `from_node_id` executes; its downstream is left skipped (engine).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub test_node_only: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub queued_for: Option<QueuedFor>,
    /// The block whose output is `final_output` (its whole value may be in that block's output file).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub final_output_node_id: Option<String>,
    /// Test runs: a block with a pinned output (the frozen definition's `pinned`) uses it instead of running.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub use_pinned: Option<bool>,
    /// The sub-workflow definitions frozen when the top-level run started (by workflow id; every workflow its Run workflow blocks
    /// reach, recursively, up to the depth cap): a child run runs the frozen definition, never a later edit, so what a run's
    /// approval showed is what runs. A child run carries only its own subtree of its top-level run's map (what its blocks reach).
    /// Pinned test data is left out (a child never uses it). Absent: none to freeze, or a run recorded by an older build (its
    /// children then read the current definitions). One that is no object is left out: its block fails, never a later edit.
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub sub_workflows: Option<IndexMap<String, Rc<Workflow>>>,
    /// A child run: the attempt of its parent's Run workflow block that started it (its id is derived from parent run, block and
    /// attempt). Absent on a child recorded by an older build.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parent_attempt: Option<i64>,
    /// Gates whose person-phase push went out, by gate id → that phase's start (spec 2026-11-10 §6.4): a restart never pushes the
    /// same phase twice. Engine bookkeeping, never on the wire.
    #[serde(default, deserialize_with = "lenient_map_opt", skip_serializing_if = "Option::is_none")]
    pub gate_notices: Option<IndexMap<String, String>>,
    /// The record this run was read from, when these fields do not say all of it (another version's): written back with it.
    #[serde(skip)]
    pub as_read: Option<Rc<AsRead>>,
    /// Where its keys stand: [`PersistedRun::note_keys`].
    #[serde(skip)]
    pub keys: RunKeys,
}
orq_api_workflows_2::cast_as_read!(PersistedRun, PersistedRun::note_read);

/// A run's keys in the order they were set. Never a difference between two runs.
#[derive(Clone, Debug, Default)]
pub struct RunKeys(RefCell<Vec<Cow<'static, str>>>);
impl PartialEq for RunKeys {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// A run's keys in the order the engine sets them, for the ones set in one go.
#[rustfmt::skip]
const RUN_KEYS: [&str; 45] = [
    "version", "id", "workflowId", "workflowName", "status", "trigger", "test", "queuedAt", "definition", "triggerPayload",
    "blocks", "takenEdges", "deadEdges", "depth", "parentRunId", "retryOf", "fromNodeId", "testNodeOnly", "usePinned", "startedBy",
    "queuedFor", "subWorkflows", "parentAttempt", "startedAt", "tempProject", "projectPath", "loopCounters", "parkedMs",
    "loopLimits", "current", "parked", "parkedSince", "gates", "pendingGates", "pendingPersonGates", "gateNotices", "finalOutputNodeId",
    "finalOutput", "endedAt", "durationMs", "skipReason", "skipDetail", "error", "errorKind", "seededOutputs",
];
extends!(PersistedRun.summary: WorkflowRunSummary);
fn shared_definition<'de, D: Deserializer<'de>>(from: D) -> std::result::Result<Rc<Workflow>, D::Error> {
    lenient_definition(from).map(Rc::new)
}
impl PersistedRun {
    fn has_key(&self, key: &str) -> bool {
        match key {
            "parentRunId" => self.parent_run_id.is_some(),
            "retryOf" => self.retry_of.is_some(),
            "fromNodeId" => self.from_node_id.is_some(),
            "testNodeOnly" => self.test_node_only.is_some(),
            "usePinned" => self.use_pinned.is_some(),
            "startedBy" => self.started_by.is_some(),
            "queuedFor" => self.queued_for.is_some(),
            "subWorkflows" => self.sub_workflows.is_some(),
            "parentAttempt" => self.parent_attempt.is_some(),
            "startedAt" => self.started_at.is_some(),
            "tempProject" => self.temp_project.is_some(),
            "projectPath" => self.project_path.is_some(),
            "loopCounters" => self.loop_counters.is_some(),
            "loopLimits" => self.loop_limits.is_some(),
            "gates" => self.gates.is_some(),
            "pendingGates" => self.pending_gates.is_some(),
            "pendingPersonGates" => self.pending_person_gates.is_some(),
            "current" => self.current.is_some(),
            "parkedMs" => self.parked_ms.is_some(),
            "parked" => self.parked.is_some(),
            "parkedSince" => self.parked_since.is_some(),
            "gateNotices" => self.gate_notices.is_some(),
            "finalOutputNodeId" => self.final_output_node_id.is_some(),
            "finalOutput" => self.final_output.is_some(),
            "endedAt" => self.ended_at.is_some(),
            "durationMs" => self.duration_ms.is_some(),
            "skipReason" => self.skip_reason.is_some(),
            "skipDetail" => self.skip_detail.is_some(),
            "error" => self.error.is_some(),
            "errorKind" => self.error_kind.is_some(),
            "seededOutputs" => self.seeded_outputs.is_some(),
            // What every run has, and what this build does not know of it.
            _ => true,
        }
    }
    /// Notes where the keys set since the last call stand, behind the ones the run had; one deleted since loses its place. Called with every
    /// save, and where TS deletes a key that is set again before the next one.
    pub fn note_keys(&self) {
        let mut keys = self.keys.0.borrow_mut();
        keys.retain(|key| self.has_key(key) || self.as_read.as_ref().is_some_and(|read| read.lost(key)));
        for key in RUN_KEYS.into_iter().filter(|key| self.has_key(key)) {
            if !keys.iter().any(|kept| kept == key) {
                keys.push(Cow::Borrowed(key));
            }
        }
    }
    fn note_read(&mut self, raw: &Value) {
        let keys = raw.as_object().into_iter().flat_map(Map::keys);
        self.keys = RunKeys(RefCell::new(keys.map(|key| Cow::Owned(key.clone())).collect()));
    }
    /// The run's keys in the order they were set.
    pub fn keys_in_order(&self) -> Vec<Cow<'static, str>> {
        self.note_keys();
        self.keys.0.borrow().clone()
    }
    /// Why the engine cannot walk this record: what TS trips over in one it only cast. An odd block id is the engine's to refuse.
    pub fn unresumable(&self) -> Option<&'static str> {
        let definition = self.as_read.as_ref()?.raw().get("definition");
        let list = |key: &str| definition.and_then(|definition| definition.get(key)).and_then(Value::as_array);
        if list("nodes").is_none() {
            return Some("malformed run");
        }
        match list("edges") {
            None => Some("workflow.edges is not iterable"),
            Some(edges) => edges.iter().any(Value::is_null).then_some("Cannot read properties of null (reading 'loop')"),
        }
    }
    /// A top-level run with no blocks yet and every optional field absent.
    pub fn new(summary: WorkflowRunSummary, definition: Rc<Workflow>, trigger_payload: Option<WorkflowTriggerPayload>) -> Self {
        Self {
            version: 1,
            summary,
            definition,
            sub_workflow_revisions: None,
            trigger_payload,
            blocks: IndexMap::new(),
            taken_edges: Vec::new(),
            dead_edges: Vec::new(),
            final_output: None,
            started_by: None,
            gates: None,
            loop_counters: None,
            loop_limits: None,
            parked_ms: None,
            parked_since: None,
            depth: 0,
            seeded_outputs: None,
            from_node_id: None,
            test_node_only: None,
            queued_for: None,
            final_output_node_id: None,
            use_pinned: None,
            sub_workflows: None,
            parent_attempt: None,
            gate_notices: None,
            as_read: None,
            keys: RunKeys::default(),
        }
    }
}

/// A page of runs: `{ before?, limit }`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListRunsOptions {
    /// The id of the last run of the page before.
    pub before: Option<String>,
    pub limit: i64,
}

/// The runs on disk.
#[async_trait(?Send)]
pub trait RunStore {
    async fn create(&self, run: &PersistedRun) -> Result<()>;
    /// Atomic rewrite of run.json; serialized per run. `run` is read before the first wait.
    async fn save(&self, run: &PersistedRun) -> Result<()>;
    async fn load(&self, run_id: &str) -> Result<Option<PersistedRun>>;
    /// Whether a run with this id is recorded (readable or not); fails when that cannot be told.
    async fn exists(&self, run_id: &str) -> Result<bool>;
    /// Runs whose status is queued/running (for resume at boot).
    async fn list_unfinished(&self) -> Result<Vec<PersistedRun>>;
    async fn list_for_workflow(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse>;
    fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary>;
    fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary>;
    /// Appends to events.ndjson.
    async fn append_event(&self, run_id: &str, event: Map) -> Result<()>;
    /// `<runsDir>/<runId>/nodes/<nodeId>/<attempt>/` (created).
    async fn attempt_dir(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String>;
    /// Writes a big output beside the attempt and returns its path.
    async fn write_output_file(&self, run_id: &str, node_id: &str, attempt: i64, output: &Value) -> Result<String>;
    async fn read_output_file(&self, path: &str) -> Result<Value>;
    /// `keep`: runs to leave on record (a temporary project they name could not be deleted).
    async fn delete_for_workflow(&self, workflow_id: &str, keep: Option<&IndexSet<String>>) -> Result<()>;
    /// Every workflow id with a run on record, a deleted workflow's kept runs included (sweepers). Optional in TS: none.
    fn workflow_ids(&self) -> Vec<String> {
        Vec::new()
    }
    /// Retention: keep runsPerWorkflow newest and nothing older than runRetentionDays; never an active run.
    async fn sweep(&self) -> Result<()>;
}

// The engine as the routes and the triggers see it (engine.rs)

/// A fire of a trigger.
#[derive(Clone, Debug, PartialEq)]
pub struct FireRequest {
    pub workflow_id: String,
    /// The trigger node that fired (absent for a manual run without a manual trigger).
    pub trigger_node_id: Option<String>,
    pub payload: WorkflowTriggerPayload,
    pub kind: WorkflowTriggerKind,
    /// Text for history, e.g. "Push to main (a1b2c3d)".
    pub text: Option<String>,
}

/// Who asks for a run, as the DAEMON knows it (the route's principal), never a request field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunCaller {
    /// Absent: [`WorkflowRunStartedBy::Human`].
    pub started_by: Option<WorkflowRunStartedBy>,
}

/// A run that ended: its summary (this derefs to it) and its output. `WorkflowRunSummary & { finalOutput? }`; the engine
/// re-exports it as `RunResult`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FinishedRun {
    pub summary: WorkflowRunSummary,
    pub final_output: Option<Value>,
}
extends!(FinishedRun.summary: WorkflowRunSummary);

/// [`WorkflowEngine::node_output`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeOutput {
    pub found: bool,
    pub output: Option<Value>,
}

rt::string_enum! {
    /// Which log of a block.
    pub enum LogStream { Stdout = "stdout", Stderr = "stderr" }
}

/// The engine, as the routes use it. Its refusals are `WorkflowEngineError`s.
#[async_trait(?Send)]
pub trait WorkflowEngine {
    /// Manual / test / retry runs (routes, MCP). Applies the overlap policy unless `force`.
    async fn run(&self, workflow_id: &str, request: RunWorkflowRequest, caller: RunCaller) -> Result<RunWorkflowResponse>;
    /// Decide (or, for an agent decider, escalate) a waiting gate (spec 2026-11-10 §6.2, §6.3): the first decision wins and is
    /// persisted before the run moves on. `principal` is the route's: who decides is the daemon's record, never an argument.
    async fn decide_gate(
        &self,
        run_id: &str,
        gate_id: &str,
        request: DecideWorkflowGateRequest,
        principal: &CallerPrincipal,
    ) -> Result<DecideWorkflowGateResponse>;
    /// Gates across runs: waiting ones (active runs), and with `include_decided` the retained runs' too.
    async fn list_gates(&self, query: ListWorkflowGatesQuery) -> Result<ListWorkflowGatesResponse>;
    /// Test one block (upstream from pins, else the last run).
    async fn test_node(&self, workflow_id: &str, node_id: &str) -> Result<RunWorkflowResponse>;
    /// False when no such run is active.
    async fn cancel(&self, run_id: &str) -> Result<bool>;
    /// Resolves when the run has ended: queued or running now, or already finished on disk (the delete cascade waits, bounded,
    /// for cancelled runs).
    async fn wait_for_run(&self, run_id: &str) -> Result<FinishedRun>;
    async fn get_run(&self, run_id: &str) -> Result<Option<WorkflowRun>>;
    async fn list_runs(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse>;
    async fn node_output(&self, run_id: &str, node_id: &str) -> Result<NodeOutput>;
    /// The attempt's log file path (latest attempt), for the chunked log route.
    async fn node_log_path(&self, run_id: &str, node_id: &str, stream: LogStream) -> Result<Option<String>>;
    /// Whether the block's log may still grow (follow mode ends when false).
    fn is_node_log_live(&self, run_id: &str, node_id: &str) -> bool;
    async fn delete_temp_project(&self, run_id: &str) -> Result<bool>;
    /// `report_step_result` (spec 2026-11-10 §5.2): record `report` on the running pass of the agent block whose recorded sessions
    /// include `session_id` (the calling chat), persisted before it resolves. Fails with `WorkflowEngineError`
    /// NOT_A_WORKFLOW_STEP / INVALID_REPORT. The arguments are the agent's, unchecked: `StepReportArgs::from(&body)`.
    async fn report_step_result(&self, session_id: &str, report: StepReportArgs) -> Result<ReportWorkflowStepResponse>;
    async fn account_preview(&self, chain: Vec<AgentChainEntry>, project_path: Option<&str>) -> Result<AccountSelectionDecision>;
    /// Summary rows for the rail (trigger texts, last run, active runs).
    fn summarize(&self, workflow: &Rc<Workflow>) -> Result<WorkflowSummary>;
    /// Boot: resume unfinished runs (after `agent_chat.init()`).
    async fn resume(&self) -> Result<()>;
    fn start(&self);
    /// Fast (3 s backstop): stops timers and sweepers, flushes writes; never kills sandbox children.
    async fn stop(&self) -> Result<()>;
}

/// An enabled workflow's trigger block, of the type asked for: read its config with `node.config_of::<TriggerScheduleConfig>()`.
#[derive(Clone, Debug, PartialEq)]
pub struct EnabledTrigger {
    pub workflow: Rc<Workflow>,
    pub node: Rc<WorkflowNode>,
}

/// What the schedule and git triggers need from the engine.
#[async_trait(?Send)]
pub trait TriggerHost {
    /// Enabled workflows' trigger nodes of a type: `TriggerSchedule` or `TriggerGit`.
    fn enabled_triggers(&self, r#type: WorkflowNodeType) -> Vec<EnabledTrigger>;
    /// Fire a run (overlap policy applies).
    async fn fire(&self, request: FireRequest) -> Result<RunWorkflowResponse>;
    /// Record a run stub that did not execute (e.g. `skipped_missed`).
    async fn record_skipped(&self, request: FireRequest, reason: WorkflowRunSkipReason) -> Result<()>;
    /// Called when definitions change so triggers can re-arm.
    fn on_definitions_changed(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

// Node executors (nodes/*, agent/*)

/// The project a run works in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectContext {
    /// Realpath'd, inside fsRoot.
    pub path: String,
    pub name: String,
    pub workspace: String,
    pub temp: bool,
}

/// How a block's attempt ended.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeResult {
    Succeeded {
        /// `None` is TS's `undefined`: the block records no output (an IF or Switch whose own input is missing).
        output: Option<Value>,
        handle: Option<String>,
        warnings: Option<Vec<String>>,
    },
    Failed {
        error: WorkflowBlockError,
        output: Option<Value>,
    },
    /// A Stop block / `stop()` in code: ends the run.
    Stopped {
        r#as: StopAs,
        message: Option<String>,
        output: Option<Value>,
    },
    Cancelled,
}
impl NodeResult {
    /// `{ status: "succeeded", output }`.
    pub fn succeeded(output: impl Into<Value>) -> Self {
        Self::Succeeded { output: Some(output.into()), handle: None, warnings: None }
    }
    /// `{ status: "failed", error }`.
    pub fn failed(error: WorkflowBlockError) -> Self {
        Self::Failed { error, output: None }
    }
}

/// The live fields a block may change: only the `Some` ones are written.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeRunPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<AccountSelectionDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hops: Option<Vec<AgentHop>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logs: Option<WorkflowBlockLogs>,
    /// `Some(None)` clears it (TS's `waitingUntil: undefined`); as JSON that is `null`.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_run_id: Option<String>,
    /// Added to the block's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<WorkflowStepReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_note: Option<String>,
}

/// One of a block's [`NodeExecutionContext::live_inputs`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveInput {
    pub node_id: String,
    pub name: String,
    /// `None` is JS `undefined`.
    pub output: Option<Value>,
}

/// The methods of TS's `NodeExecutionContext`: what an execution asks of whoever runs it. The engine is one; a gate's reviewer
/// wraps its block's; tests bring theirs. Executors call them through [`NodeExecutionContext`].
#[async_trait(?Send)]
pub trait NodeExecutionHost {
    /// Render a template to text against the run context (`{{…}}` only).
    fn render(&self, template: &str) -> RenderResult;
    /// Render a template whose whole body is one `{{ … }}` to its raw VALUE; else to text.
    fn render_value(&self, template: &str) -> RenderValueResult;
    /// The run context an expression reads, every root but `secrets`, which is empty (those are
    /// [`NodeExecutionContext::secrets`]); a Code block's arguments read input, nodes, trigger, run and project from it.
    fn expression_context(&self) -> ExpressionContext;
    /// Persist what the block waits on BEFORE the side effect. `None` clears.
    async fn set_waiting_on(&self, waiting_on: Option<WaitingOn>) -> Result<()>;
    /// Live fields for the run view (throttled broadcast; persisted).
    fn update(&self, patch: NodeRunPatch);
    /// `<runsDir>/<runId>/nodes/<nodeId>/<attempt>/`
    async fn attempt_dir(&self) -> Result<String>;
    /// The live inputs this block runs on (sources that finished on the handle an edge takes), in edge order. The engine always
    /// has them; a hand-built test host need not.
    fn live_inputs(&self) -> Vec<LiveInput> {
        Vec::new()
    }
    /// The current pass's latest valid `report_step_result` (spec 2026-11-10 §5.2), as the run holds it (persisted before the tool
    /// acknowledged it); `None` until the agent reports. The engine always has it; a hand-built test host need not.
    fn step_report(&self) -> Option<WorkflowStepReport> {
        None
    }
}

/// A block of a frozen definition whose config this build cannot read: the failure TS's executor, which only cast it, ends with.
#[derive(Clone, Debug, PartialEq)]
pub struct UnreadableConfig {
    pub kind: WorkflowBlockErrorKind,
    pub message: String,
}
impl UnreadableConfig {
    pub fn of(node: &WorkflowNode) -> Self {
        let (r#type, config) = (node.node_type(), node.config.config_value());
        let text = |message: &str| Self { kind: WorkflowBlockErrorKind::Internal, message: message.to_owned() };
        let read_of = |value: Option<&Value>, key: &str| {
            text(&format!("Cannot read properties of {} (reading '{key}')", if value.is_none() { "undefined" } else { "null" }))
        };
        // The first key each executor reads. (A config that is null reads as an absent one here.)
        let first = match r#type {
            WorkflowNodeType::Code | WorkflowNodeType::Shell => "timeoutMinutes",
            WorkflowNodeType::Http => "timeoutSeconds",
            WorkflowNodeType::Agent => "maxMinutes",
            WorkflowNodeType::If => "combine",
            WorkflowNodeType::Switch => "cases",
            WorkflowNodeType::Stop => "value",
            WorkflowNodeType::Workflow => "input",
            _ => "question",
        };
        if config.is_null() {
            return read_of(None, first);
        }
        let field = |key: &str| config.get(key);
        let missing = |key: &str| field(key).is_none_or(Value::is_null);
        let no_list = |key: &str| !field(key).is_some_and(|list| list.is_array() || list.is_string());
        let no_number = |key: &str| field(key).is_none_or(|value| !value.is_null() && rt::num::number_value(value).is_nan());
        match r#type {
            WorkflowNodeType::Shell if no_list("env") => text("config.env is not iterable"),
            WorkflowNodeType::Http if !field("url").is_some_and(Value::is_string) => {
                Self { kind: WorkflowBlockErrorKind::Validation, message: "\"\" is not a valid URL.".into() }
            }
            WorkflowNodeType::Http if no_list("query") => text("config.query is not iterable"),
            WorkflowNodeType::Http if no_list("headers") => text("config.headers is not iterable"),
            WorkflowNodeType::Agent if no_number("maxMinutes") => text("Invalid time value"),
            WorkflowNodeType::Agent if missing("session") => read_of(field("session"), "kind"),
            WorkflowNodeType::Agent if missing("chain") => read_of(field("chain"), "length"),
            WorkflowNodeType::Agent if missing("prompt") => read_of(field("prompt"), "kind"),
            WorkflowNodeType::If if no_list("rules") => text("rules is not iterable"),
            WorkflowNodeType::Switch if missing("cases") => read_of(field("cases"), "length"),
            WorkflowNodeType::Stop if !matches!(field("as").and_then(Value::as_str), Some("success" | "failure")) => {
                text("The stop block returned an invalid result.")
            }
            WorkflowNodeType::Gate if missing("decider") => read_of(field("decider"), "kind"),
            WorkflowNodeType::Gate if missing("choices") => read_of(field("choices"), "map"),
            WorkflowNodeType::Gate if !field("choices").is_some_and(Value::is_array) => text("config.choices.map is not a function"),
            // What TS would get by with.
            r#type => text(&format!("Block {} holds no {type} settings this Orquester can read.", node.id)),
        }
    }
}
impl ErrorClass for UnreadableConfig {
    fn name(&self) -> Cow<'static, str> {
        "TypeError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// One attempt of one block, as its executor sees it: the data, and the [`NodeExecutionHost`] its methods go to. A variant for
/// another block is `NodeExecutionContext { node, host, ..ctx.clone() }`.
#[derive(Clone)]
pub struct NodeExecutionContext {
    pub run_id: String,
    pub workflow: Rc<Workflow>,
    pub node: Rc<WorkflowNode>,
    pub attempt: i64,
    /// Aborted on run cancel, run timeout, or a failing sibling ending the run.
    pub signal: AbortSignal,
    pub project: ProjectContext,
    /// Resolved secret values (name -> value); never persist these.
    pub secrets: Rc<IndexMap<String, String>>,
    /// Present when resuming after a restart.
    pub resume_from: Option<WaitingOn>,
    /// Set from a block's second pass on: the loop that ran it again (spec 2026-11-10 §7.3).
    pub r#loop: Option<NodeLoopContext>,
    /// The node's timeout in ms (per-type default and max applied); infinite for none.
    pub timeout_ms: f64,
    /// Sub-workflow depth of this run.
    pub depth: i64,
    /// When this attempt started (wall clock): deadlines derive from it, so a restart never extends them. Always set by the engine
    /// (optional only so hand-built test contexts need not).
    pub started_at: Option<String>,
    pub services: Rc<EngineServices>,
    pub log: Rc<dyn WorkflowLogger>,
    pub host: Rc<dyn NodeExecutionHost>,
}
impl NodeExecutionContext {
    /// `ctx.node.config`, typed: `ctx.config::<AgentBlockConfig>()?`. An executor only ever gets blocks of its own type; another's,
    /// or a config of a frozen definition that this build cannot read, is an [`UnreadableConfig`].
    pub fn config<C: WorkflowConfigOf>(&self) -> Result<&C> {
        self.node.config_of::<C>().ok_or_else(|| UnreadableConfig::of(&self.node).into())
    }
    /// See [`NodeExecutionHost::render`].
    pub fn render(&self, template: &str) -> RenderResult {
        self.host.render(template)
    }
    /// See [`NodeExecutionHost::render_value`].
    pub fn render_value(&self, template: &str) -> RenderValueResult {
        self.host.render_value(template)
    }
    /// See [`NodeExecutionHost::expression_context`].
    pub fn expression_context(&self) -> ExpressionContext {
        self.host.expression_context()
    }
    /// See [`NodeExecutionHost::set_waiting_on`].
    pub async fn set_waiting_on(&self, waiting_on: Option<WaitingOn>) -> Result<()> {
        self.host.set_waiting_on(waiting_on).await
    }
    /// See [`NodeExecutionHost::update`].
    pub fn update(&self, patch: NodeRunPatch) {
        self.host.update(patch)
    }
    /// See [`NodeExecutionHost::attempt_dir`].
    pub async fn attempt_dir(&self) -> Result<String> {
        self.host.attempt_dir().await
    }
    /// See [`NodeExecutionHost::live_inputs`].
    pub fn live_inputs(&self) -> Vec<LiveInput> {
        self.host.live_inputs()
    }
    /// See [`NodeExecutionHost::step_report`].
    pub fn step_report(&self) -> Option<WorkflowStepReport> {
        self.host.step_report()
    }
}

/// Runs the blocks of one type.
#[async_trait(?Send)]
pub trait NodeExecutor {
    /// TS `type`.
    fn node_type(&self) -> WorkflowNodeType;
    /// Runs (or resumes) one attempt of `ctx.node`. An error is an internal failure of the block.
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult>;
}

/// The executor of each block type that has one.
pub type NodeExecutorRegistry = IndexMap<WorkflowNodeType, Rc<dyn NodeExecutor>>;

// Services the executors use

/// The usage cache.
pub trait UsageReader {
    /// The in-memory usage cache (no I/O).
    fn snapshot(&self) -> UsageResponse;
}

/// The managed agent accounts.
pub trait AccountsReader {
    fn list(&self) -> AgentAccountsResponse;
}

/// The accounts resting after a failure, shared by every run and chat.
#[async_trait(?Send)]
pub trait CooldownStore {
    /// Keyed `<family>:<accountId>`.
    fn get(&self, family: &str, account_id: &str) -> Option<AccountCooldown>;
    async fn set(&self, family: &str, account_id: &str, cooldown: AccountCooldown) -> Result<()>;
    /// Active (until > now) cooldowns.
    fn list(&self) -> IndexMap<String, AccountCooldown>;
}

rt::string_enum! {
    /// What a sandbox attempt runs.
    pub enum SandboxKind { Code = "code", Shell = "shell" }
}

/// One attempt to run in the sandbox.
#[derive(Clone, Debug, PartialEq)]
pub struct SandboxSpawnRequest {
    pub kind: SandboxKind,
    /// Code: the module source. Shell: the script.
    pub source: String,
    pub shell: Option<ShellKind>,
    pub cwd: String,
    /// Extra env for the child (already rendered); merged over the scrubbed base env.
    pub env: IndexMap<String, String>,
    /// Code only: written to input.json (0600), deleted when the attempt ends.
    pub input: Option<Map>,
    pub memory_mb: Option<i64>,
    pub timeout_ms: f64,
    pub attempt_dir: String,
    /// For ORQUESTER_WORKFLOW_RUN_ID / _ID.
    pub run_id: String,
    pub workflow_id: String,
    /// Project dir for `require` resolution (code).
    pub project_path: String,
}

/// A sandbox runner's process (`handle.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxHandle {
    #[serde(with = "rt::serde_ext::int")]
    pub pid: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub starttime: i64,
    pub attempt_dir: String,
}

/// Code: the runner's result.json, which TS tells apart by `ok` and `stop`.
#[derive(Clone, Debug, PartialEq)]
pub enum SandboxResult {
    /// `{ ok: true, value }`
    Ok { value: Value },
    /// `{ ok: false, error: { message, stack? } }`
    Error { message: String, stack: Option<String> },
    /// `{ stop: true, reason? }`
    Stop { reason: Option<String> },
}

/// How a sandbox attempt ended. The last fields are those of TS's `SandboxExitDetail` (sandbox/sandbox.rs re-exports this struct by
/// that name): executors read them through [`SandboxRunner`], and a runner that does not know them leaves them `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SandboxExit {
    /// Exit code; `None` when killed by a signal.
    pub code: Option<i64>,
    pub signal: Option<String>,
    pub timed_out: bool,
    pub result: Option<SandboxResult>,
    pub stdout_bytes: i64,
    pub stderr_bytes: i64,
    /// The run's cancel (a SIGTERM to the runner) ended it.
    pub cancelled: Option<bool>,
    /// No exit.json: the runner itself was gone (SIGKILL, OOM, a reboot).
    pub interrupted: Option<bool>,
    pub ended_at: Option<String>,
    pub stdout_capped: Option<bool>,
    pub stderr_capped: Option<bool>,
    /// The runner could not start the work (e.g. no `bash` on PATH).
    pub error: Option<String>,
}

/// [`SandboxRunner::wait`]'s options.
#[derive(Clone)]
pub struct SandboxWaitOptions {
    pub deadline_at: Date,
    pub signal: AbortSignal,
    /// `(stdout, stderr)`: how many bytes each log holds now.
    pub on_logs: Option<Rc<dyn Fn(i64, i64)>>,
}

/// Runs shell and code blocks as processes that outlive the daemon.
#[async_trait(?Send)]
pub trait SandboxRunner {
    async fn spawn(&self, request: SandboxSpawnRequest) -> Result<SandboxHandle>;
    /// Wait for exit (also for a process adopted after a restart); honours the deadline and the signal.
    async fn wait(&self, handle: &SandboxHandle, opts: SandboxWaitOptions) -> Result<SandboxExit>;
    /// After a restart: is this (pid, starttime) still our process?
    fn is_alive(&self, handle: &SandboxHandle) -> bool;
    /// The runner's handle as `spawn` recorded it (`<attemptDir>/handle.json`).
    async fn read_handle(&self, attempt_dir: &str) -> Result<Option<SandboxHandle>>;
    /// Read a finished attempt's exit.json/result.json when the process is gone.
    async fn read_exit(&self, attempt_dir: &str) -> Result<Option<SandboxExit>>;
    /// SIGTERM the group, SIGKILL after the grace.
    async fn kill(&self, handle: &SandboxHandle) -> Result<()>;
}

/// What a temporary project starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TempProjectSource {
    Empty,
    Clone { url: String, r#ref: Option<String> },
}

/// [`ProjectOps::create_temp`]'s input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateTempProject {
    pub workspace: String,
    pub name: String,
    pub source: TempProjectSource,
}

/// The projects runs work in.
#[async_trait(?Send)]
pub trait ProjectOps {
    /// Resolve an existing project path (inside fsRoot, `<ws>/<project>`), or `None`.
    async fn resolve_existing(&self, project_path: &str) -> Result<Option<ProjectContext>>;
    /// Create a temp project for a run; clone + checkout `ref` when given.
    async fn create_temp(&self, input: CreateTempProject) -> Result<ProjectContext>;
    async fn delete_project(&self, path: &str) -> Result<()>;
    /// Where `create_temp` would put `<workspace>/<name>` (persisted BEFORE the creation).
    fn temp_path_for(&self, workspace: &str, name: &str) -> String;
    async fn git_status_short(&self, path: &str, max_bytes: i64) -> Result<String>;
    async fn current_branch(&self, path: &str) -> Result<Option<String>>;
}

/// Tells the person about runs and gates.
pub trait WorkflowNotifier {
    fn run_finished(&self, run: &WorkflowRunSummary, workflow: &Workflow);
    /// A gate now waits for the person (decider human, or escalated; never a test run's): its push. Optional in TS: nothing.
    fn gate_waiting(&self, _gate: &WorkflowGateState, _workflow: &Workflow) {}
}

// Gates (spec 2026-11-10 §6; gates/host.rs implements this for the gate executor)

rt::string_enum! {
    /// What happened to a waiting gate.
    pub enum GateChangeKind { Decided = "decided", Escalated = "escalated", Expired = "expired", Cancelled = "cancelled" }
}

/// What changed a waiting gate. `by_decider`: the assigned agent decider did it itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateChange {
    pub kind: GateChangeKind,
    pub by_decider: bool,
}

/// [`GateServices::decide`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct GateDecided {
    /// The decision that stands.
    pub decision: WorkflowGateDecision,
    /// An earlier one stood: nothing changed.
    pub already_decided: bool,
}

/// The engine's gate records as the gate executor (nodes/gate.rs) reads and changes them.
#[async_trait(?Send)]
pub trait GateServices {
    /// The gate's live record (a copy).
    fn get(&self, run_id: &str, gate_id: &str) -> Option<WorkflowGateState>;
    /// Store (or replace) a record, redacted, in memory only: persisted with the caller's next save (a Gate block's
    /// `set_waiting_on`), published. Ignored once the engine is stopping or the run ended.
    fn put(&self, run_id: &str, gate: WorkflowGateState);
    /// Listens from now on: resolves on the gate's next change, or `None` once `signal` aborts.
    fn next_change(&self, run_id: &str, gate_id: &str, signal: &AbortSignal) -> Promise<Option<GateChange>>;
    /// Hand the gate to the person (persisted; the block's WaitingOn follows); `None` when it no longer waits.
    async fn escalate(&self, run_id: &str, gate_id: &str, reason: &str, by_decider: bool) -> Result<Option<WorkflowGateState>>;
    /// Persist a decision (first wins).
    async fn decide(&self, run_id: &str, gate_id: &str, decision: WorkflowGateDecision, by_decider: bool) -> Result<GateDecided>;
    /// The person phase passed: `timeout.then` (a choice, decided by "timeout") or expired. Persisted.
    async fn expire(&self, run_id: &str, gate_id: &str, then: WorkflowGateTimeoutThen) -> Result<Option<WorkflowGateState>>;
    /// Mark it cancelled (its run is ending).
    fn cancel(&self, run_id: &str, gate_id: &str);
    /// Push to the person once per person phase (none for a test run's gate); after the gate is on disk.
    async fn notify_person(&self, run_id: &str, gate_id: &str) -> Result<()>;
    /// The top-level run's `started_by` (a child run asks its top-level run's launcher).
    fn started_by(&self, run_id: &str) -> Option<WorkflowRunStartedBy>;
    /// The top-level run's id (the run itself at depth 0).
    fn root_run_id(&self, run_id: &str) -> String;
    /// A test run (its gates are answered by the person in the editor only, §7.5).
    fn is_test(&self, run_id: &str) -> bool;
    /// The top-level run's workflow name (a sub-workflow's gate names it to the launcher).
    fn root_workflow_name(&self, run_id: &str) -> Option<String>;
}

/// What [`PromptRenderer::render`] renders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptRenderInput {
    pub body: String,
    pub project_path: String,
    pub time_zone: String,
    pub agent_label: Option<String>,
    pub model_label: Option<String>,
}

/// `{ ok: true, text } | { ok: false, reason }`: `Err` is the reason the block fails with, not a throw.
pub type PromptRendered = std::result::Result<String, String>;

/// A saved prompt, as far as a block needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedPromptBody {
    pub body: String,
    pub title: String,
}

/// Renders saved-prompt `{variables}` daemon-side (the shared prompt_variables + GitService).
#[async_trait(?Send)]
pub trait PromptRenderer {
    async fn render(&self, input: PromptRenderInput) -> Result<PromptRendered>;
    fn saved_prompt_body(&self, prompt_id: &str) -> Option<SavedPromptBody>;
}

/// The daemon API attached after the runtime's services have been created.
pub trait ChatClient {
    /// Fails while no API is attached.
    fn api(&self) -> Result<Rc<dyn DaemonApi>>;
}

/// [`EngineServices::run_child`]'s input.
#[derive(Clone, Debug)]
pub struct RunChildRequest {
    pub workflow_id: String,
    pub input: Value,
    pub parent_run_id: String,
    pub parent_node_id: String,
    /// The parent run's depth.
    pub depth: i64,
    pub signal: AbortSignal,
    pub attempt: Option<i64>,
    /// The input carries data someone else wrote: the child frames it in its prompts.
    pub untrusted: Option<bool>,
}

/// A child run, started or found.
#[derive(Clone)]
pub struct StartedChildRun {
    pub run_id: String,
    /// Resolves when it ends.
    pub wait: Promise<Result<FinishedRun>>,
}

/// `runChild(input)`.
pub type RunChild = Rc<dyn Fn(RunChildRequest) -> LocalBoxFuture<'static, Result<StartedChildRun>>>;
/// `awaitRun(runId, signal)`.
pub type AwaitRun = Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, Result<FinishedRun>>>;

/// What the executors run on.
#[derive(Clone)]
pub struct EngineServices {
    pub clock: Rc<dyn Clock>,
    pub mint_id: MintId,
    pub chat: Rc<dyn ChatClient>,
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    pub cooldowns: Rc<dyn CooldownStore>,
    pub sandbox: Rc<dyn SandboxRunner>,
    pub projects: Rc<dyn ProjectOps>,
    pub prompts: Rc<dyn PromptRenderer>,
    pub store: Rc<dyn WorkflowStore>,
    /// Start the child run of one attempt of a Run workflow block. Idempotent per (parent run, block, `attempt`): the child's id is
    /// derived from them, and asking again returns the run that exists.
    pub run_child: RunChild,
    /// Re-attach to a child run after a restart.
    pub await_run: AwaitRun,
    /// The run's gates (the engine's; absent in hand-built test contexts).
    pub gates: Option<Rc<dyn GateServices>>,
    pub logger: Rc<dyn WorkflowLogger>,
}

#[cfg(test)]
#[path = "contracts_test.rs"]
mod contracts_test;
