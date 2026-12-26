//! Port of apps/daemon/src/workflows/gates/host.ts
//!
//! Gates (spec 2026-11-10 §6): the engine's gate records. One host per engine; the engine hands it a narrow view of each active run
//! ([`GateRunAccess`]). Every change to a gate goes through here: it is made on the run's record, PERSISTED (the run's save), published,
//! and only then are the waiters (the gate executor, a loop-limit wait) woken and the person pushed: a decision is on disk before the
//! engine moves on, and a restart re-arms exactly what was recorded.
//!
//! The first decision wins: each check-and-set runs with no `.await` inside, so of two decisions the second always finds the first and
//! answers `already_decided`.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DecideWorkflowGateRequest, DecideWorkflowGateResponse, ListWorkflowGatesQuery, ListWorkflowGatesResponse, Workflow, WorkflowGateChoiceView,
    WorkflowGateDecision, WorkflowGateSource, WorkflowGateState, WorkflowRunStartedBy,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::WorkflowGateTimeoutThen;
use orq_workflows_1::workflows::contracts::{
    Clock, GateChange, GateDecided, GateServices, PersistedRun, Redactor, WorkflowLogger, WorkflowNotifier,
};
use rt::abort::AbortSignal;
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// One active run, as the gate host sees it (the engine builds it).
pub trait GateRunAccess {
    /// The live record: changes made here are what the next save writes. Drop the borrow before calling anything else of this trait.
    fn run(&self) -> &RefCell<PersistedRun>;
    /// The definition the run executes.
    fn workflow(&self) -> Rc<Workflow>;
    fn alive(&self) -> bool;
    /// The run's redactor (TS's `redact(value)`): `redact_as(&*access.redactor(), &value)` for a typed value.
    fn redactor(&self) -> Rc<dyn Redactor>;
    /// Persist the run (coalesced), from now on, awaited or not; settles once the state asked for is written. A failed write is the
    /// engine's to log.
    fn save(&self) -> Promise<()>;
    /// A gate (or, without an id, only the run's summary) changed: publish it, and persist it unless `persist` is false (the caller's own
    /// next save writes it). TS's default for `persist` is true.
    fn touched(&self, gate_id: Option<&str>, persist: bool);
    fn parent(&self) -> Option<Rc<dyn GateRunAccess>>;
    fn children(&self) -> Vec<Rc<dyn GateRunAccess>>;
}

/// What the host needs of its engine. The engine owns the host: an implementation holds the engine weakly.
#[async_trait(?Send)]
pub trait GateHostDeps {
    fn clock(&self) -> Rc<dyn Clock>;
    fn mint_id(&self) -> String;
    fn logger(&self) -> Rc<dyn WorkflowLogger>;
    /// `None` for a run this engine does not hold.
    fn access(&self, run_id: &str) -> Option<Rc<dyn GateRunAccess>>;
    fn active_runs(&self) -> Vec<Rc<dyn GateRunAccess>>;
    /// A run's record from disk (one this engine does not hold).
    async fn load_run(&self, run_id: &str) -> Result<Option<PersistedRun>>;
    /// Retained runs for [`GateHost::list`] with `include_decided` (newest first, bounded by the caller).
    async fn retained_runs(&self) -> Result<Vec<PersistedRun>>;
    fn notifier(&self) -> Option<Rc<dyn WorkflowNotifier>>;
    /// The engine no longer writes: a decision could not be persisted.
    fn stopped(&self) -> bool;
}

/// A person-only gate opened by the engine itself (a loop edge at its limit, §7.2).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenPersonGateSpec {
    /// The gate's id, when the caller minted and persisted it first (a loop-limit wait records it on its block before the gate exists, so
    /// a restart in between opens that same gate); else minted.
    pub gate_id: Option<String>,
    /// The block the gate belongs to (the loop edge's source).
    pub node_id: String,
    /// Its pass.
    pub pass: Option<i64>,
    pub source: WorkflowGateSource,
    /// The loop edge that reached its limit.
    pub edge_id: Option<String>,
    pub question: String,
    pub details: Option<String>,
    pub choices: Vec<WorkflowGateChoiceView>,
}

/// How a programmatic gate ended.
#[derive(Clone, Debug, PartialEq)]
pub enum PersonGateResult {
    Decided { decision: WorkflowGateDecision, gate: WorkflowGateState },
    Expired { gate: WorkflowGateState },
    Cancelled,
}

/// Those waiting on one gate's next change, in order: each is given it once. Shared with the abort listeners that take a waiter out.
type Waiters = Rc<RefCell<IndexMap<WaiterKey, Vec<Rc<dyn Fn(GateChange)>>>>>;
/// `(run_id, gate_id)`.
type WaiterKey = (String, String);

/// The engine's gate records: [`GateServices`] for the gate executor, and the engine's own calls below. `Rc<GateHost>` is an
/// `Rc<dyn GateServices>`.
pub struct GateHost {
    deps: Rc<dyn GateHostDeps>,
    waiters: Waiters,
}

/// The gate host of one engine.
pub fn create_gate_host(deps: Rc<dyn GateHostDeps>) -> Rc<GateHost> {
    Rc::new(GateHost { deps, waiters: Waiters::default() })
}

impl GateHost {
    /// The route's decide: authorization from the daemon's records (`actor_for`), first wins. Refusals are
    /// [`GateRefusal`](orq_workflows_2::workflows::gates::state::GateRefusal)s.
    pub async fn decide_request(
        &self,
        run_id: &str,
        gate_id: &str,
        request: DecideWorkflowGateRequest,
        principal: &CallerPrincipal,
    ) -> Result<DecideWorkflowGateResponse> {
        todo!()
    }

    /// Gates across runs, oldest first: the waiting ones of active runs, and with `include_decided` every gate, the retained runs' too.
    pub async fn list(&self, query: ListWorkflowGatesQuery) -> Result<ListWorkflowGatesResponse> {
        todo!()
    }

    /// Every waiting gate of a run that is ending: cancelled (before its final save).
    pub fn cancel_all(&self, run_id: &str) {
        todo!()
    }

    /// Recompute a run's pending counts (own gates plus its children's) and its ancestors'.
    pub fn refresh_counts(&self, run_id: &str) {
        todo!()
    }

    /// The first waiting gate of a run or its children (the overlap skip's reason).
    pub fn waiting_gate_of(&self, run_id: &str) -> Option<WorkflowGateState> {
        todo!()
    }

    /// Engine-internal (loop limits, §7.2): open a person-decided gate on a block: persisted, then the person is pushed. Its deadline is
    /// the 7-day maximum (then it expires).
    pub async fn open_person_gate(&self, run_id: &str, spec: OpenPersonGateSpec) -> Result<WorkflowGateState> {
        todo!()
    }

    /// Engine-internal: wait for a gate's decision, also after a restart (its deadline re-armed from the record). `Cancelled` when `signal`
    /// aborts or the run ends.
    pub async fn await_gate(&self, run_id: &str, gate_id: &str, signal: &AbortSignal) -> Result<PersonGateResult> {
        todo!()
    }
}

#[async_trait(?Send)]
impl GateServices for GateHost {
    fn get(&self, run_id: &str, gate_id: &str) -> Option<WorkflowGateState> {
        todo!()
    }

    fn put(&self, run_id: &str, gate: WorkflowGateState) {
        todo!()
    }

    fn next_change(&self, run_id: &str, gate_id: &str, signal: &AbortSignal) -> Promise<Option<GateChange>> {
        todo!()
    }

    async fn escalate(&self, run_id: &str, gate_id: &str, reason: &str, by_decider: bool) -> Result<Option<WorkflowGateState>> {
        todo!()
    }

    async fn decide(&self, run_id: &str, gate_id: &str, decision: WorkflowGateDecision, by_decider: bool) -> Result<GateDecided> {
        todo!()
    }

    async fn expire(&self, run_id: &str, gate_id: &str, then: WorkflowGateTimeoutThen) -> Result<Option<WorkflowGateState>> {
        todo!()
    }

    fn cancel(&self, run_id: &str, gate_id: &str) {
        todo!()
    }

    async fn notify_person(&self, run_id: &str, gate_id: &str) -> Result<()> {
        todo!()
    }

    fn started_by(&self, run_id: &str) -> Option<WorkflowRunStartedBy> {
        todo!()
    }

    fn root_run_id(&self, run_id: &str) -> String {
        todo!()
    }

    fn is_test(&self, run_id: &str) -> bool {
        todo!()
    }

    fn root_workflow_name(&self, run_id: &str) -> Option<String> {
        todo!()
    }
}
