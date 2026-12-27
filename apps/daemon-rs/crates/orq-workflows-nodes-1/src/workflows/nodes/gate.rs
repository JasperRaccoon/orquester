//! Port of apps/daemon/src/workflows/nodes/gate.ts
//!
//! The Gate block (spec 2026-11-10 §6). It pauses the run for a decision between named choices; each choice is an output handle
//! `choice:<id>`.
//!
//! Opening renders the question and details, stores the gate's record (`PersistedRun.gates`, through the engine's gate host) and
//! persists `WaitingOn {kind: "gate"}` in the SAME save, before any push, launcher message or reviewer agent. The gate then waits in
//! phases (`gates/state.rs`): the agent phase (a reviewer agent, or the chat that launched the run) bounded by `decider.maxMinutes`;
//! then the person phase bounded by `timeout` from its start (else 7 days). Both deadlines are the record's, re-armed after a restart.
//! The person may decide in either phase; the first decision wins (the gate host persists it before this block finishes). Cancelling
//! the run cancels the gate and interrupts its reviewer agent. A gate wait holds no slot and is exempt from the 5-minute default
//! timeout.
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    GateBlockConfig, WORKFLOW_LIMITS, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowGateDeciderKind, WorkflowGateDeciderView,
    WorkflowGatePhase, WorkflowGateSource, WorkflowGateState, WorkflowNodeType, WorkflowRunStartedBy, choice_handle,
};
use orq_chat_client_1::chat_client::list_sessions;
use orq_config_3::config_pkg::{WorkflowGateDecider, WorkflowGateTimeoutThen};
use orq_workflows_1::workflows::contracts::{GateServices, GateWaitLauncher, NodeExecutionContext, NodeExecutor, NodeResult, NodeRunPatch};
use orq_workflows_2::workflows::gates::decider_agent::{GateSettledError, ReviewerDecider, ReviewerMode, ReviewerRunInput, run_reviewer};
use orq_workflows_2::workflows::gates::prompts::{LauncherMessageInput, launcher_message};
use orq_workflows_2::workflows::gates::state::{
    GateExtras, PERSON_LABEL, agent_deadline, choice_views, clip_bytes, clip_chars, extras_of, gate_output, is_waiting, person_deadline,
    waiting_on_for,
};
use orq_workflows_2::workflows::run_context::{EngineStoppedError, sleep_until};
use orq_workflows_gates_1::workflows::gates::launcher::{DeliverToLauncherInput, LauncherDelivery, deliver_to_launcher};
use rt::abort::{AbortController, AbortSignal};
use rt::date::{self, Date};
use rt::json::{self, Map};
use rt::{Error, Promise, Result, num, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// [`create_gate_executor`]'s options.
#[derive(Clone, Default)]
pub struct GateExecutorOptions {
    /// The agent block's executor: the reviewer agent decider runs on it. Without it, a reviewer gate asks the person.
    pub agent: Option<Rc<dyn NodeExecutor>>,
}

/// `createGateExecutor`'s object.
struct GateExecutor {
    agent: Option<Rc<dyn NodeExecutor>>,
}

#[async_trait(?Send)]
impl NodeExecutor for GateExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Gate
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        GateRun::start(ctx, self.agent.clone()).await
    }
}

/// The executor of the Gate block.
pub fn create_gate_executor(options: GateExecutorOptions) -> Rc<dyn NodeExecutor> {
    Rc::new(GateExecutor { agent: options.agent })
}

#[derive(Clone)]
enum TaskOutcome {
    Launcher(LauncherDelivery),
    Reviewer(NodeResult),
    Error(Error),
}

#[derive(Clone)]
enum RoundOutcome {
    Change { by_decider: bool },
    Deadline,
    Aborted,
    Task(TaskOutcome),
}

fn reviewer_label(decider: &ReviewerDecider) -> String {
    format!("Reviewer agent ({})", decider.chain.first().map_or("agent", |entry| entry.agent.as_ref()))
}

fn minutes_text(ms: f64) -> String {
    const DAY: f64 = 24.0 * 60.0;
    let minutes = num::max(1.0, num::round(ms / 60_000.0));
    if minutes % DAY == 0.0 {
        return format!("{} day{}", num::to_string(minutes / DAY), if minutes == DAY { "" } else { "s" });
    }
    if minutes % 60.0 == 0.0 {
        return format!("{} h", num::to_string(minutes / 60.0));
    }
    format!("{} min", num::to_string(minutes))
}

/// How long the gate's current phase lasts, in ms; `NaN` when its record does not say.
fn phase_span(gate: &WorkflowGateState) -> f64 {
    date::parse(gate.phase_deadline_at.as_deref().unwrap_or_default()) - date::parse(phase_start(gate))
}

fn phase_start(gate: &WorkflowGateState) -> &str {
    gate.phase_started_at.as_ref().unwrap_or(&gate.opened_at)
}

fn failed(kind: WorkflowBlockErrorKind, message: impl Into<String>) -> NodeResult {
    NodeResult::failed(WorkflowBlockError::new(kind, message))
}

/// A controller aborted with `parent`, until [`Linked::dispose`] unlinks it.
struct Linked {
    controller: AbortController,
    parent: AbortSignal,
    listener: u64,
}
impl Linked {
    fn new(parent: &AbortSignal) -> Self {
        let controller = AbortController::new();
        let aborter = controller.clone();
        let listener = parent.on_abort(move |_| aborter.abort());
        if parent.aborted() {
            controller.abort();
        }
        Self { controller, parent: parent.clone(), listener }
    }
    fn dispose(&self) {
        self.parent.off(self.listener);
    }
}

struct GateRun {
    ctx: Rc<NodeExecutionContext>,
    agent: Option<Rc<dyn NodeExecutor>>,
    host: Rc<dyn GateServices>,
    config: GateBlockConfig,
    gate_id: RefCell<String>,
    extras: RefCell<GateExtras>,
    /// The block is done with its gate: a reviewer still running records nothing more.
    settled: Cell<bool>,
    /// This execution ran (or resumed) the reviewer agent: its own work stops it.
    reviewer_asked: Cell<bool>,
}
impl GateRun {
    async fn start(ctx: Rc<NodeExecutionContext>, agent: Option<Rc<dyn NodeExecutor>>) -> Result<NodeResult> {
        let Some(host) = ctx.services.gates.clone() else {
            return Ok(failed(WorkflowBlockErrorKind::Internal, "Gates are not available on this daemon."));
        };
        let config = ctx.config::<GateBlockConfig>()?.clone();
        let run = Rc::new(Self {
            ctx,
            agent,
            host,
            config,
            gate_id: RefCell::default(),
            extras: RefCell::default(),
            settled: Cell::new(false),
            reviewer_asked: Cell::new(false),
        });
        run.run().await
    }

    fn id(&self) -> String {
        self.gate_id.borrow().clone()
    }

    /// The gate's live record.
    fn gate(&self) -> Option<WorkflowGateState> {
        self.host.get(&self.ctx.run_id, &self.id())
    }

    async fn run(self: Rc<Self>) -> Result<NodeResult> {
        let ctx = &self.ctx;
        if let Some(wait) = ctx.resume_from.as_ref().and_then(|wait| wait.as_gate()) {
            *self.gate_id.borrow_mut() = wait.gate_id.clone();
            *self.extras.borrow_mut() = extras_of(ctx.resume_from.as_ref());
            if self.gate().is_none() {
                ctx.set_waiting_on(None).await?;
                return Ok(failed(WorkflowBlockErrorKind::Interrupted, "The gate's record could not be read after a restart."));
            }
            ctx.update(NodeRunPatch { gate_id: Some(self.id()), ..NodeRunPatch::default() });
        } else {
            self.open().await?;
        }
        let result = self.wait().await;
        self.settled.set(true);
        result
    }

    // Opening

    async fn open(&self) -> Result<()> {
        let Self { ctx, host, config, .. } = self;
        let mut warnings: Vec<String> = Vec::new();
        let rendered = ctx.render(&config.question).text;
        let rendered = str16::trim(&rendered);
        let question = clip_chars(if rendered.is_empty() { &ctx.node.name } else { rendered }, WORKFLOW_LIMITS.gate_question_chars);
        if rendered.is_empty() {
            warnings.push("The question rendered empty: the gate asks with its name.".into());
        }
        if question.clipped {
            warnings.push(format!("The question was cut to {} characters.", WORKFLOW_LIMITS.gate_question_chars));
        }
        let mut details = None;
        if let Some(template) = config.details.as_deref().filter(|details| !str16::trim(details).is_empty()) {
            let text = ctx.render(template).text;
            let text = str16::trim(&text);
            if !text.is_empty() {
                let clipped = clip_bytes(text, WORKFLOW_LIMITS.gate_details_bytes);
                if clipped.clipped {
                    warnings.push(format!("The details were cut to {} KB.", WORKFLOW_LIMITS.gate_details_bytes / 1024));
                }
                details = Some(clipped.text);
            }
        }
        let now = ctx.services.clock.now();
        let test = host.is_test(&ctx.run_id);
        let view = |kind, label: String| WorkflowGateDeciderView { kind, label, ..Default::default() };
        let person = |kind| view(kind, PERSON_LABEL.into());
        let mut phase = WorkflowGatePhase::Person;
        let (kind, max_minutes) = match &config.decider {
            WorkflowGateDecider::Human { .. } => (WorkflowGateDeciderKind::Human, None),
            WorkflowGateDecider::Agent { max_minutes, .. } => (WorkflowGateDeciderKind::Agent, Some(*max_minutes)),
            WorkflowGateDecider::Launcher { max_minutes, .. } => (WorkflowGateDeciderKind::Launcher, Some(*max_minutes)),
            // Another version's: the person decides.
            WorkflowGateDecider::Other(decider) => (json::from_ref(&decider["kind"]).unwrap_or_default(), None),
        };
        let who = if test {
            // A test run's gate is the editor's to answer (§7.5): no agent, no launcher, no push.
            if kind != WorkflowGateDeciderKind::Human {
                warnings.push("A test run's gate is answered in the editor: its agent decider is not asked.".into());
            }
            person(kind)
        } else if let Some(decider) = ReviewerDecider::of(&config.decider) {
            if self.agent.is_some() {
                phase = WorkflowGatePhase::Agent;
            } else {
                warnings.push("Agent deciders are not available on this daemon: the person decides.".into());
            }
            view(kind, reviewer_label(&decider))
        } else if kind == WorkflowGateDeciderKind::Launcher {
            let by = match host.started_by(&ctx.run_id) {
                Some(WorkflowRunStartedBy::Thread { session_id }) => Some(session_id),
                _ => None,
            };
            let chat = match &by {
                Some(session_id) => self.launcher_chat(session_id).await,
                None => None,
            };
            match chat {
                Some(chat) => {
                    phase = WorkflowGatePhase::Agent;
                    WorkflowGateDeciderView { kind, label: chat, session_id: by, ..Default::default() }
                }
                None => {
                    let gone = "The chat that started this run is gone: the person decides.";
                    let none = "No chat started this run (run_workflow): the person decides.";
                    warnings.push(if by.is_some() { gone } else { none }.into());
                    person(kind)
                }
            }
        } else {
            person(WorkflowGateDeciderKind::Human)
        };
        let gate_id = (ctx.services.mint_id)();
        let deadline = match phase {
            WorkflowGatePhase::Agent => agent_deadline(now, max_minutes),
            WorkflowGatePhase::Person | WorkflowGatePhase::Unknown(_) => person_deadline(now, config.timeout.as_ref()),
        };
        let root = host.root_run_id(&ctx.run_id);
        let opened_at = now.to_iso_string()?;
        let gate = WorkflowGateState {
            gate_id: gate_id.clone(),
            run_id: ctx.run_id.clone(),
            workflow_id: ctx.workflow.id.clone(),
            root_run_id: (root != ctx.run_id).then_some(root),
            node_id: ctx.node.id.clone(),
            node_name: ctx.node.name.clone(),
            // A loop's later pass asks again with a gate of its own (spec 2026-11-10 §7.2).
            pass: ctx.r#loop.as_ref().map(|own| own.pass),
            source: WorkflowGateSource::Gate,
            question: question.text,
            details,
            choices: choice_views(config),
            decider: who,
            phase,
            opened_at: opened_at.clone(),
            phase_started_at: Some(opened_at),
            phase_deadline_at: Some(deadline.to_iso_string()?),
            escalated: false,
            test: test.then_some(true),
            ..WorkflowGateState::default()
        };
        *self.gate_id.borrow_mut() = gate_id.clone();
        host.put(&ctx.run_id, gate.clone());
        // Not stored: the engine is stopping (nothing more is recorded; the block re-runs after the restart).
        if self.gate().is_none() {
            return Err(EngineStoppedError.into());
        }
        // The record and the wait reach disk together, before anybody is told (an update first would save the record alone).
        let wait = waiting_on_for(&gate, &self.extras.borrow());
        ctx.set_waiting_on(Some(wait.into())).await?;
        let warnings = (!warnings.is_empty()).then_some(warnings);
        ctx.update(NodeRunPatch { gate_id: Some(gate_id), warnings, ..NodeRunPatch::default() });
        Ok(())
    }

    /// The launcher chat's label, or `None` when it is gone. Unreadable: asked anyway (a closed chat escalates).
    async fn launcher_chat(&self, session_id: &str) -> Option<String> {
        let sessions = match self.ctx.services.chat.api() {
            Ok(api) => list_sessions(&*api, None).await,
            Err(error) => Err(error),
        };
        match sessions {
            Ok(sessions) => {
                let title = sessions.into_iter().find(|candidate| candidate.id == session_id)?.title;
                Some(if title.is_empty() { "the launching chat".into() } else { format!("the launching chat “{title}”") })
            }
            Err(error) => {
                self.ctx.log.debug("gate: the launcher chat could not be looked up", json!({ "error": error.message() }));
                Some("the launching chat".into())
            }
        }
    }

    // Waiting

    async fn wait(self: &Rc<Self>) -> Result<NodeResult> {
        let Self { ctx, host, .. } = &**self;
        loop {
            let Some(gate) = self.gate() else {
                return Ok(failed(WorkflowBlockErrorKind::Internal, "The gate's record is gone."));
            };
            if let Some(decision) = &gate.decision {
                self.settled.set(true);
                return Ok(NodeResult::Succeeded {
                    output: Some(json::to_value(&gate_output(&gate))),
                    handle: Some(choice_handle(&decision.choice)),
                    warnings: None,
                });
            }
            if gate.expired == Some(true) {
                self.settled.set(true);
                let span = phase_span(&gate);
                let within = if span.is_finite() { minutes_text(span) } else { "the time allowed".into() };
                return Ok(failed(WorkflowBlockErrorKind::GateExpired, format!("Nobody decided “{}” within {within}.", gate.question)));
            }
            if gate.cancelled == Some(true) || ctx.signal.aborted() {
                self.stop_recorded_reviewer().await?;
                self.settled.set(true);
                host.cancel(&ctx.run_id, &self.id());
                return Ok(NodeResult::Cancelled);
            }
            match gate.phase {
                WorkflowGatePhase::Agent => self.agent_phase(&gate).await?,
                WorkflowGatePhase::Person | WorkflowGatePhase::Unknown(_) => self.person_phase(&gate).await?,
            }
        }
    }

    async fn person_phase(self: &Rc<Self>, gate: &WorkflowGateState) -> Result<()> {
        let round = Linked::new(&self.ctx.signal);
        let result = self.ask_person(gate, &round.controller.signal()).await;
        round.controller.abort();
        round.dispose();
        result
    }

    /// The `try` block of [`Self::person_phase`].
    async fn ask_person(self: &Rc<Self>, gate: &WorkflowGateState, signal: &AbortSignal) -> Result<()> {
        let (run_id, gate_id) = (&self.ctx.run_id, self.id());
        // Listen before the push's save: a decision made meanwhile is never missed.
        let change = self.change_of(signal);
        self.host.notify_person(run_id, &gate_id).await?;
        if !self.gate().is_some_and(|now| is_waiting(&now) && now.phase == WorkflowGatePhase::Person) {
            return Ok(());
        }
        if let RoundOutcome::Deadline = self.race(gate, signal, None, change).await? {
            let then = self.config.timeout.as_ref().map(|timeout| timeout.then.clone());
            self.host.expire(run_id, &gate_id, then.unwrap_or(WorkflowGateTimeoutThen::Fail { extra: Map::new() })).await?;
        }
        Ok(())
    }

    async fn agent_phase(self: &Rc<Self>, gate: &WorkflowGateState) -> Result<()> {
        let work = Linked::new(&self.ctx.signal);
        let round = Linked::new(&self.ctx.signal);
        let detach = Rc::new(Cell::new(false));
        let task = {
            let (this, gate, signal, detach) = (self.clone(), gate.clone(), work.controller.signal(), detach.clone());
            rt::spawn(async move {
                let asked = match gate.decider.kind {
                    WorkflowGateDeciderKind::Launcher => this.launcher_task(&gate, signal).await,
                    _ => this.reviewer_task(gate, signal, detach).await,
                };
                asked.unwrap_or_else(TaskOutcome::Error)
            })
        };
        let result = self.ask_decider(gate, &round.controller.signal(), &work, &detach, task).await;
        round.controller.abort();
        round.dispose();
        if !detach.get() {
            work.dispose();
        }
        result
    }

    /// The `try` block of [`Self::agent_phase`].
    async fn ask_decider(
        self: &Rc<Self>,
        gate: &WorkflowGateState,
        signal: &AbortSignal,
        work: &Linked,
        detach: &Cell<bool>,
        task: Promise<TaskOutcome>,
    ) -> Result<()> {
        // Stop the decider's work: the reviewer's turn is interrupted (its executor's cancel).
        let stop_work = async || {
            work.controller.abort();
            task.clone().await;
        };
        match self.race(gate, signal, Some(task.clone()), self.change_of(signal)).await? {
            RoundOutcome::Aborted => stop_work().await,
            RoundOutcome::Change { by_decider: true } if gate.decider.kind == WorkflowGateDeciderKind::Agent => {
                // The reviewer decided or escalated itself: its turn ends on its own, never interrupted.
                detach.set(true);
                work.dispose();
            }
            RoundOutcome::Change { .. } => stop_work().await,
            RoundOutcome::Deadline => {
                stop_work().await;
                self.escalate(&format!("{} did not decide within {}.", gate.decider.label, minutes_text(phase_span(gate)))).await?;
            }
            RoundOutcome::Task(outcome) => self.after_task(gate, outcome).await?,
        }
        Ok(())
    }

    async fn escalate(&self, reason: &str) -> Result<()> {
        self.host.escalate(&self.ctx.run_id, &self.id(), reason, false).await?;
        Ok(())
    }

    /// The decider's work ended before a decision.
    async fn after_task(&self, gate: &WorkflowGateState, outcome: TaskOutcome) -> Result<()> {
        let label = &gate.decider.label;
        if let TaskOutcome::Error(error) = outcome {
            if error.is::<EngineStoppedError>() {
                return Err(error);
            }
            if error.is::<GateSettledError>() {
                return Ok(());
            }
            return self.escalate(&format!("{label} could not be asked: {}", error.message())).await;
        }
        // The gate may have been decided while the work was finishing.
        if !self.gate().is_some_and(|now| is_waiting(&now) && now.phase == WorkflowGatePhase::Agent) {
            return Ok(());
        }
        let result = match outcome {
            TaskOutcome::Launcher(LauncherDelivery::Delivered) => {
                if let Some(launcher) = self.extras.borrow_mut().launcher.as_mut() {
                    launcher.delivered = Some(true);
                }
                return self.persist_extras().await;
            }
            TaskOutcome::Launcher(LauncherDelivery::Closed) => return self.escalate("The launching chat was closed.").await,
            TaskOutcome::Launcher(LauncherDelivery::Refused { message }) => {
                return self.escalate(&format!("The launching chat refused the message: {message}")).await;
            }
            // The deadline (or the run's end) is the loop's to act on.
            TaskOutcome::Launcher(LauncherDelivery::Timeout | LauncherDelivery::Cancelled) | TaskOutcome::Error(_) => return Ok(()),
            TaskOutcome::Reviewer(result) => result,
        };
        match result {
            NodeResult::Succeeded { .. } => {
                if self.extras.borrow().reminders.unwrap_or(0) < 1 {
                    // One reminder in the same chat (§6.3), persisted before it is sent.
                    let rest = GateExtras { agent: None, turn_ended: None, ..self.extras.take() };
                    self.extras.replace(GateExtras { reminders: Some(1), ..rest });
                    return self.persist_extras().await;
                }
                self.escalate(&format!("{label} ended its turn twice without deciding.")).await
            }
            NodeResult::Failed { error, .. } => self.escalate(&format!("{label} failed: {}", error.message)).await,
            NodeResult::Cancelled if self.ctx.signal.aborted() => Ok(()),
            NodeResult::Cancelled | NodeResult::Stopped { .. } => self.escalate(&format!("{label} stopped without deciding.")).await,
        }
    }

    /// The gate's next change, as a round outcome (register it before any await that could miss one).
    fn change_of(&self, signal: &AbortSignal) -> Promise<RoundOutcome> {
        let change = self.host.next_change(&self.ctx.run_id, &self.id(), signal);
        rt::spawn(async move {
            change.await.map_or(RoundOutcome::Aborted, |change| RoundOutcome::Change { by_decider: change.by_decider })
        })
    }

    /// Until the gate changes, its phase deadline passes, the run aborts or the decider's work ends.
    async fn race(
        &self,
        gate: &WorkflowGateState,
        signal: &AbortSignal,
        task: Option<Promise<TaskOutcome>>,
        change: Promise<RoundOutcome>,
    ) -> Result<RoundOutcome> {
        let deadline = match &gate.phase_deadline_at {
            Some(at) => at.clone(),
            None => person_deadline(Date::parse(phase_start(gate)), self.config.timeout.as_ref()).to_iso_string()?,
        };
        let reached = sleep_until(&self.ctx.services.clock, Date::parse(&deadline), signal);
        let slept = rt::spawn(async move { if reached.await { RoundOutcome::Deadline } else { RoundOutcome::Aborted } });
        let mut branches = vec![change, slept];
        if let Some(task) = task {
            branches.push(rt::spawn(async move { RoundOutcome::Task(task.await) }));
        }
        Ok(rt::promise::race(branches).await)
    }

    async fn persist_extras(&self) -> Result<()> {
        let Some(gate) = self.gate() else { return Ok(()) };
        let wait = waiting_on_for(&gate, &self.extras.borrow());
        self.ctx.set_waiting_on(Some(wait.into())).await
    }

    /// A reviewer turn recorded before a restart that this execution never resumed (a loop's stopped pass is resumed under an aborted
    /// signal only to stop what it started): resumed once more under an aborted signal, which interrupts its turn (the agent executor's
    /// cancel). Nothing it records is kept.
    async fn stop_recorded_reviewer(&self) -> Result<()> {
        let ctx = &self.ctx;
        let GateExtras { agent: resume, reminders, .. } = self.extras.borrow().clone();
        let decider = ReviewerDecider::of(&self.config.decider);
        let (false, Some(resume), Some(decider), Some(agent)) = (self.reviewer_asked.get(), resume, decider, self.agent.clone()) else {
            return Ok(());
        };
        self.reviewer_asked.set(true);
        let Some(gate) = self.gate() else { return Ok(()) };
        let session_id = gate.decider.session_id.clone();
        let reminded = reminders.unwrap_or(0) >= 1 && session_id.is_some();
        let stop = AbortController::new();
        stop.abort();
        let input = ReviewerRunInput {
            ctx: ctx.clone(),
            agent,
            decider,
            mode: if reminded { ReviewerMode::Reminder } else { ReviewerMode::New },
            session_id,
            deadline_at: gate.phase_deadline_at.as_deref().map_or_else(|| ctx.services.clock.now(), Date::parse),
            gate,
            resume: Some(resume),
            signal: stop.signal(),
            persist: Rc::new(|_| Box::pin(async { Ok(()) })),
            on_session: Rc::new(|_| {}),
            settled: Rc::new(|| false),
        };
        if let Err(error) = run_reviewer(input).await {
            if error.is::<EngineStoppedError>() {
                return Err(error);
            }
            ctx.log.warn("gate: the reviewer agent could not be stopped", json!({ "error": error.message() }));
        }
        Ok(())
    }

    // The deciders' work

    async fn launcher_task(&self, gate: &WorkflowGateState, signal: AbortSignal) -> Result<TaskOutcome> {
        let Self { ctx, host, .. } = self;
        let asked = self.extras.borrow().launcher.clone();
        let command_id = match asked {
            Some(GateWaitLauncher { delivered: Some(true), .. }) => {
                // Asked already: wait for the decision, the deadline or the person.
                signal.wait().await;
                return Ok(TaskOutcome::Launcher(LauncherDelivery::Cancelled));
            }
            Some(launcher) => launcher.command_id,
            None => {
                // The command id is on disk before the first post: a restart re-posts under it (deduped).
                let command_id = (ctx.services.mint_id)();
                self.extras.borrow_mut().launcher = Some(GateWaitLauncher { command_id: command_id.clone(), delivered: None });
                self.persist_extras().await?;
                command_id
            }
        };
        let max_minutes = num::max(1.0, num::round(phase_span(gate) / 60_000.0)) as i64;
        let root_run_id = host.root_run_id(&ctx.run_id);
        let message = LauncherMessageInput {
            workflow_name: ctx.workflow.name.clone(),
            root_workflow_name: (root_run_id != ctx.run_id)
                .then(|| host.root_workflow_name(&ctx.run_id).unwrap_or_else(|| ctx.workflow.name.clone())),
            root_run_id,
            max_minutes: match &self.config.decider {
                WorkflowGateDecider::Launcher { max_minutes: own, .. } => max_minutes.min(*own),
                _ => max_minutes,
            },
        };
        let text = launcher_message(gate, &message, None);
        let delivery = deliver_to_launcher(DeliverToLauncherInput {
            api: ctx.services.chat.api()?,
            session_id: gate.decider.session_id.clone().unwrap_or_default(),
            command_id,
            text,
            clock: ctx.services.clock.clone(),
            signal,
            until: Date::parse(gate.phase_deadline_at.as_deref().unwrap_or_default()),
            log: Some(ctx.log.clone()),
        })
        .await?;
        Ok(TaskOutcome::Launcher(delivery))
    }

    async fn reviewer_task(self: Rc<Self>, gate: WorkflowGateState, signal: AbortSignal, detach: Rc<Cell<bool>>) -> Result<TaskOutcome> {
        let (Some(decider), Some(agent)) = (ReviewerDecider::of(&self.config.decider), self.agent.clone()) else {
            return Err(Error::new("no reviewer agent is configured"));
        };
        self.reviewer_asked.set(true);
        let GateExtras { agent: resume, reminders, turn_ended, .. } = self.extras.borrow().clone();
        // Its turn ended before a restart that came before the gate acted on it: acted on now (the turn's own result is gone: it settled
        // without deciding).
        if turn_ended == Some(true) && resume.is_none() {
            return Ok(TaskOutcome::Reviewer(NodeResult::succeeded(Map::new())));
        }
        let mode = if reminders.unwrap_or(0) >= 1 { ReviewerMode::Reminder } else { ReviewerMode::New };
        let session_id = gate.decider.session_id.clone();
        if mode == ReviewerMode::Reminder && session_id.is_none() {
            return Err(Error::new("its chat is unknown, so it cannot be reminded"));
        }
        let settled: Rc<dyn Fn() -> bool> = {
            let this = self.clone();
            Rc::new(move || this.settled.get() || detach.get())
        };
        let (persisting, session, over) = (self.clone(), self.clone(), settled.clone());
        let result = run_reviewer(ReviewerRunInput {
            ctx: self.ctx.clone(),
            agent,
            decider,
            mode,
            session_id,
            deadline_at: Date::parse(gate.phase_deadline_at.as_deref().unwrap_or_default()),
            gate,
            resume,
            signal,
            persist: Rc::new(move |state| {
                let (this, over) = (persisting.clone(), over.clone());
                Box::pin(async move {
                    if over() {
                        return Err(GateSettledError.into());
                    }
                    // A cleared state is the turn's end, recorded in the same write (a restart before the gate acts on it must not start
                    // a second reviewer chat).
                    let turn_ended = state.is_none().then_some(true);
                    let rest = this.extras.take();
                    this.extras.replace(GateExtras { agent: state, turn_ended, ..rest });
                    this.persist_extras().await
                })
            }),
            on_session: Rc::new(move |id| {
                let Some(mut current) = session.gate().filter(is_waiting) else { return };
                if current.decider.session_id.as_deref() == Some(id) {
                    return;
                }
                // The chat that may decide is the reviewer's current one (a failover moves it).
                current.decider.session_id = Some(id.to_owned());
                session.host.put(&session.ctx.run_id, current);
            }),
            settled,
        })
        .await?;
        Ok(TaskOutcome::Reviewer(result))
    }
}
