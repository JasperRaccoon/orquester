//! Port of apps/daemon/src/workflows/agent/testing/scenario.ts
//!
//! One agent-block test scenario: a fake clock, a fake chat host, the shared readers and a way to run (and restart) the executor the way the
//! engine does. Nothing sleeps: `clock.drive` jumps from one timer to the next whenever everything else is waiting.
use super::fake_context::{
    CrashAt, FakeContext, FakeContextOptions, MemoryCooldowns, SimulatedCrash, StaticUsage, agent_node, create_fake_context, fake_prompts,
    static_accounts, static_usage, test_workflow,
};
use crate::workflows::agent::executor::{AgentBlockOutput, AgentExecutorDeps, create_agent_executor};
use orq_api_5::api_pkg::{AgentAccount, UsageResponse, Workflow, WorkflowBlockError};
use orq_workflows_1::workflows::contracts::{AccountsReader, MintId, NodeExecutor, NodeResult, PromptRenderer, WaitingOn};
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{FakeAgent, FakeBehaviour, FakeChatHost, FakeChatHostOptions};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::{Result, json, json::Value};
use std::cell::Cell;
use std::rc::Rc;

pub use super::fake_context::RunOptions;

/// [`Scenario::new`]'s options.
#[derive(Clone, Default)]
pub struct ScenarioOptions {
    pub accounts: Option<Vec<AgentAccount>>,
    pub agents: Option<Vec<FakeAgent>>,
    pub behaviour: Option<FakeBehaviour>,
    pub usage: Option<UsageResponse>,
    pub prompts: Option<Rc<dyn PromptRenderer>>,
    /// When the clock starts (ISO).
    pub start: Option<String>,
    /// What selection reads (default: the host's own accounts).
    pub accounts_reader: Option<Rc<dyn AccountsReader>>,
}

/// [`Scenario::run`]'s answer.
pub struct ScenarioRun {
    pub result: NodeResult,
    pub fc: FakeContext,
}

/// Which persisted wait a restart resumes from: every persisted value, and the one the crash followed.
pub type PickResume = Rc<dyn Fn(&[Option<WaitingOn>], Option<&WaitingOn>) -> Option<WaitingOn>>;

/// [`Scenario::run_with_restart`]'s options.
#[derive(Clone, Default)]
pub struct RestartOptions {
    pub extra: RunOptions,
    /// Default: the value the crashed run persisted last (the engine's behaviour).
    pub pick_resume: Option<PickResume>,
}

/// [`Scenario::run_with_restart`]'s answer.
pub struct RestartedRun {
    pub result: NodeResult,
    pub crashed: bool,
    pub first: FakeContext,
    pub second: Option<FakeContext>,
}

/// What a block that succeeded answered.
pub fn output_of(result: &NodeResult) -> AgentBlockOutput {
    match result {
        NodeResult::Succeeded { output: Some(output), .. } => json::from_ref(output).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// What a block that failed answered.
pub fn error_of(result: &NodeResult) -> &WorkflowBlockError {
    match result {
        NodeResult::Failed { error, .. } => error,
        other => panic!("{other:?}"),
    }
}

/// Runs a workflow of the one block `n1`.
pub async fn run_one(sc: &Scenario, config: Value, extra: RunOptions) -> ScenarioRun {
    sc.run(&test_workflow(vec![agent_node("n1", config, None)], Value::Null), "n1", extra).await.unwrap()
}

/// The fakes one test shares between its runs.
pub struct Scenario {
    pub clock: Rc<FakeClock>,
    pub host: Rc<FakeChatHost>,
    pub cooldowns: Rc<MemoryCooldowns>,
    pub usage: Rc<StaticUsage>,
    pub prompts: Rc<dyn PromptRenderer>,
    accounts_reader: Option<Rc<dyn AccountsReader>>,
    ids: Rc<Cell<u64>>,
}

impl Scenario {
    pub fn new(opts: ScenarioOptions) -> Self {
        let clock = opts.start.as_deref().map_or_else(FakeClock::new, FakeClock::starting_at);
        let host = FakeChatHost::new(FakeChatHostOptions {
            accounts: opts.accounts,
            agents: opts.agents,
            behaviour: opts.behaviour,
            ..FakeChatHostOptions::new(clock.clone())
        });
        Self {
            cooldowns: MemoryCooldowns::new(clock.clone()),
            usage: static_usage(opts.usage.unwrap_or_default()),
            prompts: opts.prompts.unwrap_or_else(|| fake_prompts(Default::default())),
            accounts_reader: opts.accounts_reader,
            ids: Rc::default(),
            clock,
            host,
        }
    }

    /// The ids the executors mint: `cmd-1`, `cmd-2`, …, counted across the scenario.
    pub fn mint_id(&self) -> MintId {
        let ids = self.ids.clone();
        Rc::new(move || {
            ids.set(ids.get() + 1);
            format!("cmd-{}", ids.get())
        })
    }

    /// A new executor over the scenario's fakes, as a restarted daemon builds one.
    pub fn executor(&self) -> Rc<dyn NodeExecutor> {
        create_agent_executor(AgentExecutorDeps {
            usage: self.usage.clone(),
            accounts: self.accounts_reader.clone().unwrap_or_else(|| static_accounts(self.host.clone())),
            cooldowns: self.cooldowns.clone(),
            prompts: self.prompts.clone(),
            clock: self.clock.clone(),
            mint_id: self.mint_id(),
        })
    }

    /// A context for the block `node_id` of `workflow`.
    pub fn context(&self, workflow: &Rc<Workflow>, node_id: &str, extra: RunOptions) -> FakeContext {
        create_fake_context(FakeContextOptions {
            host: self.host.clone(),
            clock: self.clock.clone(),
            workflow: workflow.clone(),
            node_id: node_id.into(),
            run: extra,
        })
    }

    /// Executes `fc`'s block with a new executor, to its end.
    async fn execute(&self, fc: &FakeContext) -> Result<NodeResult> {
        let (executor, ctx) = (self.executor(), fc.ctx.clone());
        self.clock.drive(async move { executor.execute(ctx).await }).await
    }

    /// Run a block to its end.
    pub async fn run(&self, workflow: &Rc<Workflow>, node_id: &str, extra: RunOptions) -> Result<ScenarioRun> {
        let fc = self.context(workflow, node_id, extra);
        Ok(ScenarioRun { result: self.execute(&fc).await?, fc })
    }

    /// Run with a crash after a persist, then resume with a NEW executor from the wait `opts.pick_resume` picks. Returns the resumed run's result,
    /// or the first run's when it never crashed.
    pub async fn run_with_restart(
        &self,
        workflow: &Rc<Workflow>,
        node_id: &str,
        crash_at: CrashAt,
        opts: RestartOptions,
    ) -> Result<RestartedRun> {
        let first = self.context(workflow, node_id, RunOptions { crash_at: Some(crash_at), ..opts.extra.clone() });
        let error = match self.execute(&first).await {
            Ok(result) => return Ok(RestartedRun { result, crashed: false, first, second: None }),
            Err(error) => error,
        };
        let Some(crash) = error.downcast_ref::<SimulatedCrash>() else { return Err(error) };
        let resume_from = match &opts.pick_resume {
            Some(pick) => {
                let persisted = first.persisted.borrow().clone();
                pick(&persisted, crash.waiting_on.as_ref())
            }
            None => crash.waiting_on.clone(),
        };
        let resume_from = resume_from.or_else(|| opts.extra.resume_from.clone());
        let second = self.context(workflow, node_id, RunOptions { resume_from, ..opts.extra });
        let result = self.execute(&second).await?;
        Ok(RestartedRun { result, crashed: true, first, second: Some(second) })
    }
}
