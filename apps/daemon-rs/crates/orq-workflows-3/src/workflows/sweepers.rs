//! Port of apps/daemon/src/workflows/sweepers.ts
//!
//! The hourly sweepers (spec §5.8, §5.10):
//!
//! - run retention (`RunStore::sweep`: the newest 100 runs per workflow, nothing past 30 days, never an active run);
//! - temporary projects a failed run kept, once past their `delete_after`: deleted, and the run's `temp_project.deleted` set;
//! - workflow chat tabs (an owner of kind "workflow") in EXISTING projects, `workflow_tab_retention_days` after their run ended: never a tab
//!   the user wrote in after that end (the thread's last user message is read), never a tab whose run is still going. A tab whose run record is
//!   gone (swept by retention, or its workflow deleted) is judged by its own clock instead: closed once the retention window has passed since
//!   the later of its creation and the user's last message in it.
//!
//! Temporary projects are swept BEFORE run retention: the record is what names a kept project, and retention itself skips a run whose project
//! is still there (run_store.rs), so neither can leak it.
//!
//! Everything goes through the daemon's own routes ([`DaemonApi`]); a failure is logged and the next sweep tries again. Driven by the injected
//! clock (no sleeps).
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, ProjectOps, RunStore, WorkflowLogger, WorkflowStore};
use rt::Promise;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What [`create_workflow_sweepers`] runs on.
#[derive(Clone)]
pub struct WorkflowSweepersDeps {
    pub clock: Rc<dyn Clock>,
    pub run_store: Rc<dyn RunStore>,
    pub store: Rc<dyn WorkflowStore>,
    pub projects: Rc<dyn ProjectOps>,
    /// The daemon's own client, bound late. Without it the tab sweep is skipped.
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    /// Runs the engine holds right now (never swept).
    pub active_run_ids: Rc<dyn Fn() -> Vec<String>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

/// What one sweep did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Paths.
    pub temp_projects_deleted: Vec<String>,
    /// Session ids.
    pub tabs_closed: Vec<String>,
    pub errors: Vec<String>,
}

/// The hourly sweep.
pub struct WorkflowSweepers {
    deps: WorkflowSweepersDeps,
    timer: RefCell<Option<ClockTimer>>,
    /// The sweep going on.
    running: RefCell<Option<Promise<SweepReport>>>,
    stopped: Cell<bool>,
}

/// The sweepers, not started.
pub fn create_workflow_sweepers(deps: WorkflowSweepersDeps) -> Rc<WorkflowSweepers> {
    Rc::new(WorkflowSweepers { deps, timer: RefCell::default(), running: RefCell::default(), stopped: Cell::new(true) })
}

impl WorkflowSweepers {
    /// Sweeps an hour from now, and an hour after each sweep ends. Harmless once started.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }

    /// No more timed sweeps; one going on finishes.
    pub fn stop(&self) {
        todo!()
    }

    /// Sweeps now, awaited or not; while a sweep goes on, that one. It never fails: what went wrong is in the report.
    pub fn sweep_now(self: &Rc<Self>) -> Promise<SweepReport> {
        todo!()
    }
}
