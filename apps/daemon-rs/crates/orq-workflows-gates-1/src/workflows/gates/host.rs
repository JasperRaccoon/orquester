//! Port of apps/daemon/src/workflows/gates/host.ts
//!
//! Gates: the engine's gate records. One host per engine; the engine hands it a narrow view of each active run
//! ([`GateRunAccess`]). Every change to a gate goes through here: it is made on the run's record, PERSISTED (the run's save), published,
//! and only then are the waiters (the gate executor, a loop-limit wait) woken and the person pushed: a decision is on disk before the
//! engine moves on, and a restart re-arms exactly what was recorded. A change that cannot be written is undone and refused; until it is
//! written, the waiters read the gate as it was.
//!
//! The first decision wins: each check-and-set runs with no `.await` inside, so of two decisions the second always finds the first,
//! waits until it is written and answers `already_decided`.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DecideWorkflowGateRequest, DecideWorkflowGateResponse, ListWorkflowGatesQuery, ListWorkflowGatesResponse, Workflow, WorkflowGateChoiceView,
    WorkflowErrorCode, WorkflowGateDecidedBy, WorkflowGateDecidedByKind, WorkflowGateDecision, WorkflowGateDeciderKind,
    WorkflowGateDeciderView, WorkflowGatePhase, WorkflowGateSource, WorkflowGateState, WorkflowRunStartedBy, is_gate_waiting,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::{WorkflowGateTimeout, WorkflowGateTimeoutThen, WorkflowNodeConfig};
use orq_workflows_1::workflows::contracts::{
    Clock, GateChange, GateChangeKind, GateDecided, GateServices, PersistedRun, Redactor, WaitingOn, WorkflowNotifier,
};
use orq_workflows_2::workflows::gates::state::{
    GateRefusal, PERSON_LABEL, actor_for, clip_chars, decision_from, extras_of, normalize_comment, own_gate_counts, person_deadline,
    waiting_on_for,
};
use orq_workflows_2::workflows::run_context::{EngineStoppedError, WaitNotSavedError, root_run, sleep_until};
use rt::abort::{AbortController, AbortSignal};
use rt::date::Date;
use rt::json::{Map, Value};
use rt::{Deferred, Promise, Result, path, sort, str16};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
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
    /// Persist the run (coalesced), from now on, awaited or not; settles with `None` once the state asked for is written, else with why
    /// it was not.
    fn save(&self) -> Promise<Option<String>>;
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

/// A person-only gate opened by the engine itself (a loop edge at its limit).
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

/// A gate's change that is being written.
struct Unsaved {
    /// The gate as it was.
    before: WorkflowGateState,
    /// Resolved once the change is on disk or undone.
    settled: Deferred<()>,
}

/// The engine's gate records: [`GateServices`] for the gate executor, and the engine's own calls below. `Rc<GateHost>` is an
/// `Rc<dyn GateServices>`.
pub struct GateHost {
    deps: Rc<dyn GateHostDeps>,
    waiters: Waiters,
    unsaved: RefCell<HashMap<WaiterKey, Unsaved>>,
}

/// The longest kept reason of an escalation, in characters.
const ESCALATION_REASON_CHARS: usize = 500;

/// The gate host of one engine.
pub fn create_gate_host(deps: Rc<dyn GateHostDeps>) -> Rc<GateHost> {
    Rc::new(GateHost { deps, waiters: Waiters::default(), unsaved: RefCell::default() })
}

/// The run's gate with that id (a copy of its live record).
fn record(a: &dyn GateRunAccess, gate_id: &str) -> Option<WorkflowGateState> {
    a.run().borrow().gates.as_ref()?.get(gate_id).cloned()
}

/// Changes the live record in place.
fn change(a: &dyn GateRunAccess, gate_id: &str, change: impl FnOnce(&mut WorkflowGateState)) {
    if let Some(gate) = a.run().borrow_mut().gates.as_mut().and_then(|gates| gates.get_mut(gate_id)) {
        change(gate);
    }
}

fn gates_of(run: &PersistedRun) -> impl Iterator<Item = &WorkflowGateState> {
    run.gates.iter().flat_map(IndexMap::values)
}

fn run_id_of(a: &dyn GateRunAccess) -> String {
    a.run().borrow().id.clone()
}

fn redact_extra(redactor: &dyn Redactor, extra: &mut Map<String, Value>) {
    if let Value::Object(redacted) = redactor.value(Value::Object(std::mem::take(extra))) {
        *extra = redacted;
    }
}

/// `redact(decision)`: every free text of it. Its enums hold this build's own words, which are never a secret's to blank.
fn redact_decision(redactor: &dyn Redactor, decision: &WorkflowGateDecision) -> WorkflowGateDecision {
    let mut kept = decision.clone();
    let WorkflowGateDecision { choice, comment, decided_by, decided_at, origin: _ } = &mut kept;
    for text in [choice, decided_at, &mut decided_by.label].into_iter().chain(comment).chain(&mut decided_by.session_id) {
        *text = redactor.text(text);
    }
    kept
}

/// `redact(gate)`: every free text of it, as [`redact_decision`].
fn redact_gate(redactor: &dyn Redactor, gate: &WorkflowGateState) -> WorkflowGateState {
    let mut kept = gate.clone();
    // Every field is named: one added to the type must be looked at here.
    let WorkflowGateState {
        gate_id,
        run_id,
        workflow_id,
        workflow_name,
        project_path,
        root_run_id,
        node_id,
        node_name,
        pass: _,
        source: _,
        edge_id,
        question,
        details,
        choices,
        decider: WorkflowGateDeciderView { kind: _, label, session_id, origin: _ },
        phase: _,
        opened_at,
        phase_started_at,
        phase_deadline_at,
        escalated: _,
        escalated_at,
        decision,
        cancelled: _,
        expired: _,
        escalation_reason,
        test: _,
        extra,
        // Only what is made here is redacted: nothing of it was read.
        origin: _,
    } = &mut kept;
    let texts = [gate_id, run_id, workflow_id, node_id, node_name, question, label, opened_at];
    let optional = [
        workflow_name,
        project_path,
        root_run_id,
        edge_id,
        details,
        session_id,
        phase_started_at,
        phase_deadline_at,
        escalated_at,
        escalation_reason,
    ];
    let choices = choices.iter_mut().flat_map(|choice| [&mut choice.id, &mut choice.label]);
    for text in texts.into_iter().chain(optional.into_iter().flatten()).chain(choices) {
        *text = redactor.text(text);
    }
    if let Some(decision) = decision {
        *decision = redact_decision(redactor, decision);
    }
    redact_extra(redactor, extra);
    kept
}

/// A gate block's own `timeout`; none for a gate the engine opened.
fn timeout_of(a: &dyn GateRunAccess, gate: &WorkflowGateState) -> Option<WorkflowGateTimeout> {
    if gate.source != WorkflowGateSource::Gate {
        return None;
    }
    let workflow = a.workflow();
    match &workflow.nodes.iter().find(|node| node.id == gate.node_id)?.config {
        WorkflowNodeConfig::Gate(config) => config.timeout.clone(),
        _ => None,
    }
}

/// The block's `waiting_on` follows the record's phase (a gate block's own gate only).
fn sync_waiting_on(a: &dyn GateRunAccess, gate: &WorkflowGateState) {
    let mut run = a.run().borrow_mut();
    let Some(block) = run.blocks.get_mut(&gate.node_id) else { return };
    if block.waiting_on.as_ref().and_then(WaitingOn::as_gate).is_none_or(|wait| wait.gate_id != gate.gate_id) {
        return;
    }
    block.waiting_on = Some(waiting_on_for(gate, &extras_of(block.waiting_on.as_ref())).into());
}

fn refresh_counts(a: &dyn GateRunAccess, persist: bool) {
    let own = own_gate_counts(a.run().borrow().gates.as_ref());
    let (mut pending, mut person) = (own.pending, own.person);
    for child in a.children() {
        let child = child.run().borrow();
        pending += child.pending_gates.unwrap_or(0);
        person += child.pending_person_gates.unwrap_or(0);
    }
    {
        let mut run = a.run().borrow_mut();
        if run.pending_gates.unwrap_or(0) == pending && run.pending_person_gates.unwrap_or(0) == person {
            return;
        }
        run.pending_gates = Some(pending).filter(|count| *count > 0);
        run.pending_person_gates = Some(person).filter(|count| *count > 0);
    }
    a.touched(None, persist);
    // A parent's counts are its own record: always saved (its child's record is the child's save).
    if let Some(parent) = a.parent() {
        refresh_counts(&*parent, true);
    }
}

fn changed(a: &dyn GateRunAccess, gate: &WorkflowGateState, persist: bool) {
    sync_waiting_on(a, gate);
    a.touched(Some(&gate.gate_id), persist);
    refresh_counts(a, persist);
}

fn root_of(a: &Rc<dyn GateRunAccess>) -> Rc<dyn GateRunAccess> {
    root_run(a, |run| run_id_of(&**run), |run| run.parent())
}

/// A gate as a list row: the run's names on it.
fn list_row(run: &PersistedRun, gate: &WorkflowGateState) -> WorkflowGateState {
    let mut row = gate.clone();
    row.workflow_name = Some(run.workflow_name.clone());
    if run.project_path.is_some() {
        row.project_path = run.project_path.clone();
    }
    row
}

fn first_waiting(a: &dyn GateRunAccess, seen: &mut HashSet<String>) -> Option<WorkflowGateState> {
    if !seen.insert(run_id_of(a)) {
        return None;
    }
    let own = gates_of(&a.run().borrow()).find(|gate| is_gate_waiting(gate)).cloned();
    own.or_else(|| a.children().iter().find_map(|child| first_waiting(&**child, seen)))
}

fn refusal(status_code: i64, code: WorkflowErrorCode, message: impl Into<String>) -> rt::Error {
    GateRefusal::new(status_code, code, message).into()
}

fn no_gate(gate_id: &str, run_id: &str) -> rt::Error {
    refusal(404, WorkflowErrorCode::GateNotFound, format!("No gate \"{gate_id}\" in run \"{run_id}\"."))
}

fn run_not_active() -> rt::Error {
    refusal(409, WorkflowErrorCode::RunNotActive, "The run is no longer active.")
}

/// The refusal of a decision on a gate that no longer waits and was not decided.
fn over(gate: &WorkflowGateState) -> rt::Error {
    let message =
        if gate.expired == Some(true) { "The gate expired before a decision." } else { "The gate was cancelled with its run." };
    refusal(409, WorkflowErrorCode::RunNotActive, message)
}

/// The refusal of a request's change that was not written: the caller sends it again. Any other error as it is.
fn not_saved(what: &str, error: rt::Error) -> rt::Error {
    let Some(WaitNotSavedError { detail }) = error.downcast_ref() else { return error };
    refusal(503, WorkflowErrorCode::WorkflowsUnavailable, format!("The {what} could not be saved ({detail}); send it again."))
}

fn engine_stopping() -> rt::Error {
    refusal(503, WorkflowErrorCode::EngineUnavailable, "The workflow engine is stopping; decide again once it is back.")
}

/// One round of [`GateHost::await_gate`]: its signal aborts with the caller's, and at the round's end.
struct Round {
    controller: AbortController,
    caller: AbortSignal,
    on_abort: u64,
}
impl Round {
    fn new(caller: &AbortSignal) -> Self {
        let controller = AbortController::new();
        let round = controller.clone();
        Self { controller, caller: caller.clone(), on_abort: caller.on_abort(move |_| round.abort()) }
    }
}
impl Drop for Round {
    fn drop(&mut self) {
        self.caller.off(self.on_abort);
        self.controller.abort();
    }
}

impl GateHost {
    /// The gate as its waiters may act on it: without a change that is not on disk yet.
    fn settled_record(&self, a: &dyn GateRunAccess, gate_id: &str) -> Option<WorkflowGateState> {
        let unsaved = self.unsaved.borrow().get(&(run_id_of(a), gate_id.to_owned())).map(|unsaved| unsaved.before.clone());
        unsaved.or_else(|| record(a, gate_id))
    }

    /// Once no change of the gate is being written.
    async fn settled(&self, run_id: &str, gate_id: &str) {
        let key = (run_id.to_owned(), gate_id.to_owned());
        loop {
            let Some(settled) = self.unsaved.borrow().get(&key).map(|unsaved| unsaved.settled.promise()) else { return };
            settled.await;
        }
    }

    /// Publish and write the change that made the gate `gate`; one that cannot be written is undone and an error.
    async fn commit(&self, a: &dyn GateRunAccess, gate: &WorkflowGateState, before: WorkflowGateState) -> Result<()> {
        let key = (run_id_of(a), gate.gate_id.clone());
        change(a, &gate.gate_id, |live| *live = gate.clone());
        changed(a, gate, true);
        let saved = a.save();
        let settled = Deferred::new();
        self.unsaved.borrow_mut().insert(key.clone(), Unsaved { before, settled: settled.clone() });
        let failed = saved.await;
        let unsaved = self.unsaved.borrow_mut().remove(&key);
        settled.resolve(());
        let (Some(detail), Some(Unsaved { before, .. })) = (failed, unsaved) else { return Ok(()) };
        // A run that ended meanwhile keeps the change: its final save writes it.
        if a.alive() {
            change(a, &gate.gate_id, |live| *live = before.clone());
            changed(a, &before, true);
        }
        Err(WaitNotSavedError { detail }.into())
    }

    fn emit(&self, run_id: &str, gate_id: &str, kind: GateChangeKind, by_decider: bool) {
        let waiting = self.waiters.borrow_mut().shift_remove(&(run_id.to_owned(), gate_id.to_owned()));
        for wake in waiting.into_iter().flatten() {
            wake(GateChange { kind, by_decider });
        }
    }

    /// The route's decide: authorization from the daemon's records (`actor_for`), first wins. Refusals are
    /// [`GateRefusal`](orq_workflows_2::workflows::gates::state::GateRefusal)s.
    pub async fn decide_request(
        &self,
        run_id: &str,
        gate_id: &str,
        request: DecideWorkflowGateRequest,
        principal: &CallerPrincipal,
    ) -> Result<DecideWorkflowGateResponse> {
        self.settled(run_id, gate_id).await;
        let Some(a) = self.deps.access(run_id) else {
            // Not held by this engine: a finished run. Its decision stands, or nothing was decided.
            let Some(run) = self.deps.load_run(run_id).await? else {
                return Err(refusal(404, WorkflowErrorCode::GateNotFound, format!("No run with id \"{run_id}\".")));
            };
            let Some(gate) = run.gates.as_ref().and_then(|gates| gates.get(gate_id)).cloned() else { return Err(no_gate(gate_id, run_id)) };
            if matches!(principal, CallerPrincipal::Agent(_)) {
                actor_for(&gate, principal)?;
            }
            if gate.decision.is_some() {
                return Ok(DecideWorkflowGateResponse { already_decided: true, decision: gate.decision.clone(), gate });
            }
            return Err(refusal(409, WorkflowErrorCode::RunNotActive, "The run has ended; this gate was not decided."));
        };
        let Some(gate) = record(&*a, gate_id) else { return Err(no_gate(gate_id, run_id)) };
        let actor = actor_for(&gate, principal)?;
        if !a.alive() && gate.decision.is_none() {
            return Err(if self.deps.stopped() {
                engine_stopping()
            } else {
                refusal(409, WorkflowErrorCode::RunNotActive, "The run is ending; this gate can no longer be decided.")
            });
        }
        if gate.decision.is_some() {
            return Ok(DecideWorkflowGateResponse { already_decided: true, decision: gate.decision.clone(), gate });
        }
        if !is_gate_waiting(&gate) {
            return Err(over(&gate));
        }
        if request.escalate == Some(true) {
            if !actor.is_decider() {
                let message = "escalate is for an agent decider handing the gate to the person; the person decides with a choice.";
                return Err(refusal(400, WorkflowErrorCode::InvalidRequest, message));
            }
            let Some(comment) = normalize_comment(request.comment.as_deref())? else {
                return Err(refusal(400, WorkflowErrorCode::InvalidRequest, "Say why you escalate: pass comment."));
            };
            if self.deps.stopped() {
                let message = "The workflow engine is stopping; try again once it is back.";
                return Err(refusal(503, WorkflowErrorCode::EngineUnavailable, message));
            }
            let reason = format!("{} escalated: {comment}", gate.decider.label);
            let after = self.escalate(run_id, gate_id, &reason, true).await.map_err(|error| not_saved("escalation", error))?;
            let gate = after.or_else(|| record(&*a, gate_id)).unwrap_or(gate);
            return Ok(DecideWorkflowGateResponse { already_decided: false, decision: None, gate });
        }
        let decision = decision_from(&gate, &request, &actor, self.deps.clock().now())?;
        let result = self.decide(run_id, gate_id, decision, actor.is_decider()).await.map_err(|error| not_saved("decision", error))?;
        Ok(DecideWorkflowGateResponse {
            already_decided: result.already_decided,
            decision: Some(result.decision),
            gate: record(&*a, gate_id).unwrap_or(gate),
        })
    }

    /// Gates across runs, oldest first: the waiting ones of active runs, and with `include_decided` every gate, the retained runs' too.
    pub async fn list(&self, query: ListWorkflowGatesQuery) -> Result<ListWorkflowGatesResponse> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let include_decided = query.include_decided == Some(true);
        let wanted = query.project_path.as_deref().map(|wanted| path::resolve(&[wanted]));
        let matches = |run: &PersistedRun| {
            let Some(wanted) = &wanted else { return true };
            run.project_path.as_deref().is_some_and(|project| path::resolve(&[project]) == *wanted)
        };
        for a in self.deps.active_runs() {
            let run = a.run().borrow();
            seen.insert(run.id.clone());
            if !matches(&run) {
                continue;
            }
            rows.extend(gates_of(&run).filter(|gate| include_decided || is_gate_waiting(gate)).map(|gate| list_row(&run, gate)));
        }
        if include_decided {
            for run in self.deps.retained_runs().await? {
                if seen.contains(&run.id) || !matches(&run) {
                    continue;
                }
                seen.insert(run.id.clone());
                rows.extend(gates_of(&run).map(|gate| list_row(&run, gate)));
            }
        }
        sort::sort_by(&mut rows, |x: &WorkflowGateState, y| {
            str16::compare(&x.opened_at, &y.opened_at).then_with(|| str16::compare(&x.gate_id, &y.gate_id))
        });
        Ok(ListWorkflowGatesResponse { gates: rows })
    }

    /// Every waiting gate of a run that is ending: cancelled (before its final save).
    pub fn cancel_all(&self, run_id: &str) {
        let Some(a) = self.deps.access(run_id) else { return };
        let ids: Vec<String> = a.run().borrow().gates.iter().flat_map(IndexMap::keys).cloned().collect();
        for id in ids {
            let Some(gate) = record(&*a, &id).filter(is_gate_waiting) else { continue };
            change(&*a, &id, |gate| gate.cancelled = Some(true));
            a.touched(Some(&gate.gate_id), true);
            self.emit(run_id, &gate.gate_id, GateChangeKind::Cancelled, false);
        }
        refresh_counts(&*a, true);
    }

    /// The first waiting gate of a run or its children (the overlap skip's reason).
    pub fn waiting_gate_of(&self, run_id: &str) -> Option<WorkflowGateState> {
        first_waiting(&*self.deps.access(run_id)?, &mut HashSet::new())
    }

    /// Engine-internal (loop limits): open a person-decided gate on a block: persisted, then the person is pushed. Its deadline is
    /// the 7-day maximum (then it expires). [`WaitNotSavedError`] when it could not be written: the caller cancels it.
    pub async fn open_person_gate(&self, run_id: &str, spec: OpenPersonGateSpec) -> Result<WorkflowGateState> {
        let Some(a) = self.deps.access(run_id).filter(|a| a.alive()) else { return Err(run_not_active()) };
        let now = self.deps.clock().now();
        let node_name = a.workflow().nodes.iter().find(|node| node.id == spec.node_id).map(|node| node.name.clone());
        // Opened already (the same id asked again after a restart): that one, never a second.
        if let Some(opened) = spec.gate_id.as_deref().and_then(|gate_id| record(&*a, gate_id)) {
            return Ok(opened);
        }
        let opened_at = now.to_iso_string()?;
        let (workflow_id, test) = {
            let run = a.run().borrow();
            (run.workflow_id.clone(), run.test.then_some(true))
        };
        let root_run_id = run_id_of(&*root_of(&a));
        let gate = WorkflowGateState {
            gate_id: spec.gate_id.unwrap_or_else(|| self.deps.mint_id()),
            run_id: run_id.to_owned(),
            workflow_id,
            root_run_id: (root_run_id != run_id).then_some(root_run_id),
            node_name: node_name.unwrap_or_else(|| spec.node_id.clone()),
            node_id: spec.node_id,
            pass: spec.pass,
            source: spec.source,
            edge_id: spec.edge_id,
            question: spec.question,
            details: spec.details,
            choices: spec.choices,
            decider: WorkflowGateDeciderView { kind: WorkflowGateDeciderKind::Human, label: PERSON_LABEL.to_owned(), ..Default::default() },
            phase: WorkflowGatePhase::Person,
            opened_at: opened_at.clone(),
            phase_started_at: Some(opened_at),
            phase_deadline_at: Some(person_deadline(now, None).to_iso_string()?),
            escalated: false,
            test,
            ..Default::default()
        };
        self.put(run_id, gate.clone());
        if let Some(detail) = a.save().await {
            return Err(WaitNotSavedError { detail }.into());
        }
        self.notify_person(run_id, &gate.gate_id).await?;
        Ok(self.get(run_id, &gate.gate_id).unwrap_or(gate))
    }

    /// Engine-internal: wait for a gate's decision, also after a restart (its deadline re-armed from the record). `Cancelled` when `signal`
    /// aborts or the run ends.
    pub async fn await_gate(&self, run_id: &str, gate_id: &str, signal: &AbortSignal) -> Result<PersonGateResult> {
        let clock = self.deps.clock();
        loop {
            let Some(a) = self.deps.access(run_id) else { return Ok(PersonGateResult::Cancelled) };
            let Some(gate) = self.settled_record(&*a, gate_id) else { return Ok(PersonGateResult::Cancelled) };
            if gate.cancelled == Some(true) || !a.alive() {
                return Ok(PersonGateResult::Cancelled);
            }
            if let Some(decision) = gate.decision.clone() {
                return Ok(PersonGateResult::Decided { decision, gate });
            }
            if gate.expired == Some(true) {
                return Ok(PersonGateResult::Expired { gate });
            }
            if signal.aborted() {
                return Ok(PersonGateResult::Cancelled);
            }
            let round = Round::new(signal);
            // Listen before the push's save: a decision made meanwhile is never missed.
            let changed_next = self.next_change(run_id, gate_id, &round.controller.signal());
            if gate.phase == WorkflowGatePhase::Person {
                self.notify_person(run_id, gate_id).await?;
            }
            let gate = self.settled_record(&*a, gate_id).unwrap_or(gate);
            if !is_gate_waiting(&gate) {
                continue;
            }
            let deadline = match &gate.phase_deadline_at {
                Some(deadline) => Date::parse(deadline),
                None => {
                    let started_at = Date::parse(gate.phase_started_at.as_ref().unwrap_or(&gate.opened_at));
                    Date::parse(&person_deadline(started_at, None).to_iso_string()?)
                }
            };
            let changed_first = rt::spawn(async move {
                changed_next.await;
                false
            });
            let at_deadline = sleep_until(&clock, deadline, &round.controller.signal());
            // A deadline already past (the wait resumes after a restart) expires after the caller's own work, never within it.
            if at_deadline.is_settled() {
                rt::promise::after_microtasks(1).await;
            }
            let reached = rt::promise::race([changed_first, at_deadline]).await;
            let phase = self.settled_record(&*a, gate_id).unwrap_or(gate).phase;
            if reached && phase == WorkflowGatePhase::Person {
                self.expire(run_id, gate_id, WorkflowGateTimeoutThen::Fail { extra: Map::new() }).await?;
            }
        }
    }
}

#[async_trait(?Send)]
impl GateServices for GateHost {
    fn get(&self, run_id: &str, gate_id: &str) -> Option<WorkflowGateState> {
        self.settled_record(&*self.deps.access(run_id)?, gate_id)
    }

    fn put(&self, run_id: &str, gate: WorkflowGateState) {
        // A stopping engine's last saves must not write a record whose wait can no longer be recorded.
        let Some(a) = self.deps.access(run_id).filter(|a| a.alive() && !self.deps.stopped()) else { return };
        let kept = redact_gate(&*a.redactor(), &gate);
        if let Some(unsaved) = self.unsaved.borrow_mut().get_mut(&(run_id.to_owned(), gate.gate_id.clone())) {
            // `gate` was read without the change being written: it is what an undo returns to.
            unsaved.before = kept;
            return;
        }
        a.run().borrow_mut().gates.get_or_insert_default().insert(gate.gate_id, kept.clone());
        // Memory only: the caller's next save writes it (a Gate block's `waiting_on`, a person gate's own save): a record never reaches
        // disk before the wait that names it.
        changed(&*a, &kept, false);
    }

    fn next_change(&self, run_id: &str, gate_id: &str, signal: &AbortSignal) -> Promise<Option<GateChange>> {
        if signal.aborted() {
            return Promise::resolved(None);
        }
        let key = (run_id.to_owned(), gate_id.to_owned());
        let next = Deferred::new();
        let listener = Rc::new(Cell::new(None));
        let wake: Rc<dyn Fn(GateChange)> = {
            let (next, signal, listener) = (next.clone(), signal.clone(), listener.clone());
            Rc::new(move |change| {
                if let Some(id) = listener.take() {
                    signal.off(id);
                }
                next.resolve(Some(change));
            })
        };
        self.waiters.borrow_mut().entry(key.clone()).or_default().push(wake.clone());
        let (waiters, aborted) = (self.waiters.clone(), next.clone());
        listener.set(Some(signal.on_abort(move |_| {
            {
                let mut waiters = waiters.borrow_mut();
                if let Some(waiting) = waiters.get_mut(&key) {
                    waiting.retain(|other| !Rc::ptr_eq(other, &wake));
                    if waiting.is_empty() {
                        waiters.shift_remove(&key);
                    }
                }
            }
            aborted.resolve(None);
        })));
        next.promise()
    }

    async fn escalate(&self, run_id: &str, gate_id: &str, reason: &str, by_decider: bool) -> Result<Option<WorkflowGateState>> {
        self.settled(run_id, gate_id).await;
        // Nothing more reaches disk for this run: the waiter must stop, never spin on its deadline.
        let Some(a) = self.deps.access(run_id).filter(|a| a.alive()) else { return Err(EngineStoppedError.into()) };
        let Some(mut gate) = record(&*a, gate_id).filter(is_gate_waiting) else { return Ok(None) };
        if gate.phase == WorkflowGatePhase::Person {
            return Ok(Some(gate));
        }
        let before = gate.clone();
        let now = self.deps.clock().now();
        let started_at = now.to_iso_string()?;
        let deadline_at = person_deadline(now, timeout_of(&*a, &gate).as_ref()).to_iso_string()?;
        gate.phase = WorkflowGatePhase::Person;
        gate.escalated = true;
        gate.escalated_at = Some(started_at.clone());
        gate.phase_started_at = Some(started_at);
        gate.phase_deadline_at = Some(deadline_at);
        gate.escalation_reason = Some(a.redactor().text(&clip_chars(reason, ESCALATION_REASON_CHARS).text));
        if by_decider {
            self.commit(&*a, &gate, before).await?;
        } else {
            // The engine's own stands unwritten too: a restart finds the agent's phase over and escalates again.
            change(&*a, gate_id, |live| *live = gate.clone());
            changed(&*a, &gate, true);
            a.save().await;
        }
        self.emit(run_id, gate_id, GateChangeKind::Escalated, by_decider);
        self.notify_person(run_id, gate_id).await?;
        Ok(Some(record(&*a, gate_id).unwrap_or(gate)))
    }

    async fn decide(&self, run_id: &str, gate_id: &str, decision: WorkflowGateDecision, by_decider: bool) -> Result<GateDecided> {
        let Some(a) = self.deps.access(run_id).filter(|a| a.alive()) else { return Err(run_not_active()) };
        let Some(mut gate) = record(&*a, gate_id) else { return Err(no_gate(gate_id, run_id)) };
        if let Some(decision) = gate.decision {
            return Ok(GateDecided { decision, already_decided: true });
        }
        if !is_gate_waiting(&gate) {
            return Err(over(&gate));
        }
        if self.deps.stopped() {
            return Err(engine_stopping());
        }
        let decision = redact_decision(&*a.redactor(), &decision);
        let before = gate.clone();
        gate.decision = Some(decision.clone());
        self.commit(&*a, &gate, before).await?;
        self.emit(run_id, gate_id, GateChangeKind::Decided, by_decider);
        Ok(GateDecided { decision, already_decided: false })
    }

    async fn expire(&self, run_id: &str, gate_id: &str, then: WorkflowGateTimeoutThen) -> Result<Option<WorkflowGateState>> {
        self.settled(run_id, gate_id).await;
        let Some(a) = self.deps.access(run_id).filter(|a| a.alive()) else { return Err(EngineStoppedError.into()) };
        let Some(mut gate) = record(&*a, gate_id) else { return Ok(None) };
        if !is_gate_waiting(&gate) {
            return Ok(Some(gate));
        }
        match then {
            WorkflowGateTimeoutThen::Choice { choice, .. } if gate.choices.iter().any(|candidate| candidate.id == choice) => {
                let decided_by = WorkflowGateDecidedBy { kind: WorkflowGateDecidedByKind::Timeout, label: "timeout".to_owned(), ..Default::default() };
                let decided_at = self.deps.clock().now().to_iso_string()?;
                self.decide(run_id, gate_id, WorkflowGateDecision { choice, decided_by, decided_at, ..Default::default() }, false).await?;
            }
            _ => {
                let before = gate.clone();
                gate.expired = Some(true);
                self.commit(&*a, &gate, before).await?;
                self.emit(run_id, gate_id, GateChangeKind::Expired, false);
            }
        }
        Ok(Some(record(&*a, gate_id).unwrap_or(gate)))
    }

    fn cancel(&self, run_id: &str, gate_id: &str) {
        let Some(a) = self.deps.access(run_id) else { return };
        // A change being written may still be undone: what it returns to is cancelled too.
        if let Some(unsaved) = self.unsaved.borrow_mut().get_mut(&(run_id.to_owned(), gate_id.to_owned())) {
            unsaved.before.cancelled = Some(true);
        }
        let Some(mut gate) = record(&*a, gate_id).filter(is_gate_waiting) else { return };
        gate.cancelled = Some(true);
        change(&*a, gate_id, |live| live.cancelled = Some(true));
        changed(&*a, &gate, true);
        self.emit(run_id, gate_id, GateChangeKind::Cancelled, false);
    }

    async fn notify_person(&self, run_id: &str, gate_id: &str) -> Result<()> {
        let Some(a) = self.deps.access(run_id).filter(|a| a.alive()) else { return Ok(()) };
        let Some(gate) = record(&*a, gate_id).filter(is_gate_waiting) else { return Ok(()) };
        if gate.phase != WorkflowGatePhase::Person || gate.test == Some(true) {
            return Ok(());
        }
        let phase_start = gate.phase_started_at.clone().unwrap_or_else(|| gate.opened_at.clone());
        if a.run().borrow().gate_notices.as_ref().and_then(|notices| notices.get(gate_id)) == Some(&phase_start) {
            return Ok(());
        }
        // TS warns "workflow gate push failed" when this throws; here a notifier cannot fail (it logs a failed push itself).
        if let Some(notifier) = self.deps.notifier() {
            notifier.gate_waiting(&gate, &a.workflow());
        }
        // At least once: a restart before this lands pushes the phase again, never not at all.
        a.run().borrow_mut().gate_notices.get_or_insert_default().insert(gate_id.to_owned(), phase_start);
        a.save().await;
        Ok(())
    }

    fn started_by(&self, run_id: &str) -> Option<WorkflowRunStartedBy> {
        let a = self.deps.access(run_id)?;
        let by = root_of(&a).run().borrow().started_by.clone();
        by.or_else(|| a.run().borrow().started_by.clone())
    }

    fn root_run_id(&self, run_id: &str) -> String {
        self.deps.access(run_id).map_or_else(|| run_id.to_owned(), |a| run_id_of(&*root_of(&a)))
    }

    fn is_test(&self, run_id: &str) -> bool {
        self.deps.access(run_id).is_some_and(|a| a.run().borrow().test)
    }

    fn root_workflow_name(&self, run_id: &str) -> Option<String> {
        let root = root_of(&self.deps.access(run_id)?);
        let name = root.run().borrow().workflow_name.clone();
        Some(name)
    }
}

#[cfg(test)]
#[path = "host_test.rs"]
mod host_test;
