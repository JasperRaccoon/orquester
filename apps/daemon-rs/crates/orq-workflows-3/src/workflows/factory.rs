//! Port of apps/daemon/src/workflows/factory.ts
//!
//! Builds the workflow engine, executors, services and sweepers for daemon_wiring.rs. Attach the daemon API before starting: agent and project
//! operations use its route gates.
use super::engine::{EngineServiceDeps, PublishWorkflowEvent, SummarizeWorkflow, WorkflowEngineOptions, WorkflowRuntimeEngine, create_workflow_engine};
use super::sweepers::{WorkflowSweepers, WorkflowSweepersDeps, create_workflow_sweepers};
use orq_boxes_remote_2::boxes::remote::exec::sandbox::{BoxSandboxDeps, create_box_aware_sandbox_runner};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_html_preview_1::workflows::sandbox::sandbox::{SandboxRunnerOptions, create_sandbox_runner};
use orq_mcp_7::workflows::agent::preview::{AccountPreviewDeps, create_account_preview};
use orq_workflows_1::workflows::contracts::{
    AccountsReader, ChatClient, Clock, ClockTimer, CooldownStore, MintId, ProjectOps, RunStore, SecretResolver, UsageReader, WorkflowEngine,
    WorkflowLogger, WorkflowStore,
};
use orq_workflows_1::workflows::notifier::{WorkflowNotifierDeps, WorkflowPushSender, create_workflow_notifier};
use orq_workflows_1::workflows::projects::{ProjectGit, ProjectOpsDeps, create_project_ops};
use orq_workflows_1::workflows::prompt_renderer::{PromptGit, PromptRendererDeps, SavedPromptLookup, create_prompt_renderer};
use orq_workflows_agent_3::workflows::agent::executor::{AgentExecutorDeps, create_agent_executor};
use orq_workflows_nodes_1::workflows::nodes::{NodeExecutorsOptions, create_node_executors};
use rt::date::Date;
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `Pick<GitService, "status" | "workingDiff" | "currentBranch">`: [`WorkflowRuntimeDeps::git`]. Every type with both halves is one.
pub trait WorkflowGit: ProjectGit + PromptGit {}
impl<T: ProjectGit + PromptGit> WorkflowGit for T {}

/// What [`create_workflow_runtime`] runs on.
pub struct WorkflowRuntimeDeps {
    /// Definitions (storage's WorkflowService).
    pub store: Rc<dyn WorkflowStore>,
    /// Runs on disk (storage's RunStore).
    pub run_store: Rc<dyn RunStore>,
    /// Secret values (storage's WorkflowSecrets).
    pub secrets: Rc<dyn SecretResolver>,
    /// The WORKFLOWS_CHANNEL broadcaster.
    pub publish: PublishWorkflowEvent,
    /// The rail's summary of a workflow: BUILD it (`build_workflow_summary` of summary.rs), never `summarize_workflow` of routes.rs, which
    /// delegates to the engine's `summarize` once the engine is attached (the engine refuses the loop).
    pub summarize: SummarizeWorkflow,
    /// The in-memory usage cache.
    pub usage: Rc<dyn UsageReader>,
    /// The managed agent accounts.
    pub accounts: Rc<dyn AccountsReader>,
    /// Shared by every run and chat.
    pub cooldowns: Rc<dyn CooldownStore>,
    /// The daemon's GitService.
    pub git: Rc<dyn WorkflowGit>,
    /// The saved-prompts service (`get(id)`).
    pub saved_prompts: SavedPromptLookup,
    /// Read at every use: `PUT /api/config/daemon` moves both roots in place.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub fs_root: Rc<dyn Fn() -> String>,
    /// `<appdir>/tmp`: the sandbox attempts' TMPDIR.
    pub appdir_tmp: Option<String>,
    /// Shell/code blocks of box projects run in their box (Ephemeral AI VMs spec §8.8). Absent = host only.
    pub box_sandbox: Option<BoxSandboxDeps>,
    /// The daemon's PushService; `None` disables pushes.
    pub push: Option<Rc<dyn WorkflowPushSender>>,
    pub logger: Rc<dyn WorkflowLogger>,
    /// Default: [`real_clock`].
    pub clock: Option<Rc<dyn Clock>>,
}

type AttachedApi = Rc<RefCell<Option<Rc<dyn DaemonApi>>>>;

/// The workflow runtime: everything `daemon_wiring.rs` starts and stops.
pub struct WorkflowRuntime {
    pub engine: Rc<WorkflowRuntimeEngine>,
    pub projects: Rc<dyn ProjectOps>,
    pub sweepers: Rc<WorkflowSweepers>,
    api: AttachedApi,
    started: Cell<bool>,
}

impl WorkflowRuntime {
    /// Hand the engine the daemon's own client (the unix app is built after the services).
    pub fn attach_api(&self, api: Rc<dyn DaemonApi>) {
        self.api.replace(Some(api));
    }

    /// Resume unfinished runs, then start the queue and the sweepers. Call once, after `attach_api`.
    pub async fn start(&self) -> Result<()> {
        if self.started.get() {
            return Ok(());
        }
        if self.api.borrow().is_none() {
            return Err(Error::new("Attach the daemon API before starting the workflow engine."));
        }
        self.started.set(true);
        self.engine.resume().await?;
        self.engine.start();
        self.sweepers.start();
        Ok(())
    }

    /// Fast: stops the sweepers and the engine (which persists, and kills nothing).
    pub async fn stop(&self) -> Result<()> {
        self.sweepers.stop();
        self.engine.stop().await
    }
}

thread_local!(static MOCKED_CLOCK: RefCell<Option<Rc<dyn Clock>>> = const { RefCell::new(None) });

fn mocked_clock() -> Option<Rc<dyn Clock>> {
    MOCKED_CLOCK.with_borrow(Clone::clone)
}

/// The wall clock and real timers.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealClock;
impl Clock for RealClock {
    fn now(&self) -> Date {
        match mocked_clock() {
            Some(clock) => clock.now(),
            None => Date::now(),
        }
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        match mocked_clock() {
            Some(clock) => clock.set_timeout(f, ms),
            None => rt::time::set_timeout(ms.clamp(0, i64::from(i32::MAX)), f).unref().into(),
        }
    }
}

/// TS `realClock`.
pub fn real_clock() -> Rc<dyn Clock> {
    Rc::new(RealClock)
}

/// [`real_clock`] is mocked until this is dropped ([`mock_real_clock`]).
#[must_use]
pub struct RealClockGuard(());
impl Drop for RealClockGuard {
    fn drop(&mut self) {
        let mocked = MOCKED_CLOCK.take();
        drop(mocked);
    }
}

/// A test's `t.mock.method(realClock, "now" | "setTimeout", …)`: every [`real_clock`] of this thread, one handed out before too, is `clock` until
/// the guard is dropped.
pub fn mock_real_clock(clock: Rc<dyn Clock>) -> RealClockGuard {
    let _old = MOCKED_CLOCK.replace(Some(clock));
    RealClockGuard(())
}

/// The daemon's client once attached.
struct LateChatClient {
    api: AttachedApi,
}
impl ChatClient for LateChatClient {
    fn api(&self) -> Result<Rc<dyn DaemonApi>> {
        self.api.borrow().clone().ok_or_else(|| Error::new("The workflow engine is not attached to the daemon yet."))
    }
}

/// The runtime over `deps`: nothing runs before [`WorkflowRuntime::start`].
pub fn create_workflow_runtime(deps: WorkflowRuntimeDeps) -> Rc<WorkflowRuntime> {
    let clock = deps.clock.unwrap_or_else(real_clock);
    let api = AttachedApi::default();
    let attached: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>> = {
        let api = api.clone();
        Rc::new(move || api.borrow().clone())
    };
    let projects = create_project_ops(ProjectOpsDeps {
        api: attached.clone(),
        git: deps.git.clone(),
        workspaces_dir: deps.workspaces_dir,
        fs_root: deps.fs_root,
    });
    let now = clock.clone();
    let prompts = create_prompt_renderer(PromptRendererDeps {
        git: deps.git,
        saved_prompts: deps.saved_prompts,
        now: Some(Rc::new(move || now.now())),
    });
    let host_sandbox = create_sandbox_runner(SandboxRunnerOptions {
        appdir_tmp: deps.appdir_tmp,
        clock: Some(clock.clone()),
        logger: Some(deps.logger.clone()),
    });
    // boxes: the box-aware runner routes box projects' attempts into their box.
    let sandbox = match deps.box_sandbox {
        Some(mut boxes) => {
            boxes.clock.get_or_insert_with(|| clock.clone());
            boxes.logger.get_or_insert_with(|| deps.logger.clone());
            create_box_aware_sandbox_runner(host_sandbox, boxes)
        }
        None => host_sandbox,
    };
    let notifier = create_workflow_notifier(WorkflowNotifierDeps { push: deps.push, clock: clock.clone(), logger: Some(deps.logger.clone()) });
    let mint_id: MintId = Rc::new(rt::crypto::random_uuid);
    let agent = create_agent_executor(AgentExecutorDeps {
        usage: deps.usage.clone(),
        accounts: deps.accounts.clone(),
        cooldowns: deps.cooldowns.clone(),
        prompts: prompts.clone(),
        clock: clock.clone(),
        mint_id: mint_id.clone(),
        logger: deps.logger.clone(),
    });
    let account_preview = create_account_preview(AccountPreviewDeps {
        usage: deps.usage.clone(),
        accounts: deps.accounts.clone(),
        cooldowns: deps.cooldowns.clone(),
        clock: clock.clone(),
        api: Some(attached.clone()),
    });

    let engine = create_workflow_engine(WorkflowEngineOptions {
        store: deps.store.clone(),
        run_store: deps.run_store.clone(),
        secrets: deps.secrets,
        executors: create_node_executors(NodeExecutorsOptions { agent: Some(agent) }),
        services: EngineServiceDeps {
            chat: Rc::new(LateChatClient { api: api.clone() }),
            usage: deps.usage,
            accounts: deps.accounts,
            cooldowns: deps.cooldowns,
            sandbox,
            projects: projects.clone(),
            prompts,
        },
        publish: deps.publish,
        notifier: Some(notifier),
        summarize: deps.summarize,
        account_preview: Some(account_preview),
        clock: clock.clone(),
        mint_id,
        logger: deps.logger.clone(),
    });

    let runs = engine.clone();
    let sweepers = create_workflow_sweepers(WorkflowSweepersDeps {
        clock,
        run_store: deps.run_store,
        store: deps.store,
        projects: projects.clone(),
        api: attached,
        active_run_ids: Rc::new(move || runs.active_run_ids()),
        logger: Some(deps.logger),
    });
    Rc::new(WorkflowRuntime { engine, projects, sweepers, api, started: Cell::new(false) })
}
