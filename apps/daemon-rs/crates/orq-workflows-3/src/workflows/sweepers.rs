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
use indexmap::IndexSet;
use orq_api_5::api_pkg::{WORKFLOW_LIMITS, WorkflowRunTempProject, is_run_active};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadItem, ThreadMessageRole, ThreadSnapshotPayload};
use orq_chat_client_1::chat_client::read_thread;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, ListRunsOptions, ProjectOps, RunStore, WorkflowLogger, WorkflowStore};
use rt::json::{self, Value};
use rt::uri::encode_uri_component;
use rt::{Promise, Result, date};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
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

const DAY_MS: f64 = 24.0 * 60.0 * 60_000.0;
const INTERVAL_MS: i64 = 60 * 60_000;

impl WorkflowSweepers {
    /// Sweeps an hour from now, and an hour after each sweep ends. Harmless once started.
    pub fn start(self: &Rc<Self>) {
        if !self.stopped.replace(false) {
            return;
        }
        self.arm();
    }

    /// No more timed sweeps; one going on finishes.
    pub fn stop(&self) {
        self.stopped.set(true);
        let timer = self.timer.take();
        if let Some(timer) = timer {
            timer.cancel();
        }
    }

    /// Sweeps now, awaited or not; while a sweep goes on, that one. It never fails: what went wrong is in the report.
    pub fn sweep_now(self: &Rc<Self>) -> Promise<SweepReport> {
        let going_on = self.running.borrow().clone();
        if let Some(running) = going_on {
            return running;
        }
        let this = self.clone();
        let running = rt::spawn(async move {
            let report = this.sweep().await;
            // Never within this call: `running` below must be set before it is cleared.
            rt::promise::after_microtasks(1).await;
            this.running.replace(None);
            report
        });
        self.running.replace(Some(running.clone()));
        running
    }

    fn arm(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        let this = self.clone();
        let sweep = move || {
            this.timer.replace(None);
            rt::spawn(async move {
                this.sweep_now().await;
                this.arm();
            })
            .detach();
        };
        let timer = self.deps.clock.set_timeout(Box::new(sweep), INTERVAL_MS);
        self.timer.replace(Some(timer));
    }

    async fn sweep(&self) -> SweepReport {
        let mut report = SweepReport::default();
        if let Err(error) = self.sweep_temp_projects(&mut report).await {
            report.errors.push(format!("temp projects: {}", error.message()));
        }
        if let Err(error) = self.deps.run_store.sweep().await {
            report.errors.push(format!("run retention: {}", error.message()));
        }
        if let Err(error) = self.sweep_tabs(&mut report).await {
            report.errors.push(format!("tabs: {}", error.message()));
        }
        if !report.errors.is_empty() {
            if let Some(logger) = &self.deps.logger {
                logger.warn("workflow sweep had errors", json!({ "errors": report.errors }));
            }
        }
        report
    }

    async fn sweep_temp_projects(&self, report: &mut SweepReport) -> Result<()> {
        let now = self.deps.clock.now().get_time();
        let active: HashSet<String> = (self.deps.active_run_ids)().into_iter().collect();
        // A deleted workflow's runs whose temporary project its delete could not remove are kept on record, due now: sweep those too.
        let mut workflow_ids: IndexSet<String> = self.deps.store.list().iter().map(|workflow| workflow.id.clone()).collect();
        workflow_ids.extend(self.deps.run_store.workflow_ids());
        for workflow_id in workflow_ids {
            let mut before: Option<String> = None;
            for _page in 0..20 {
                let listing = self.deps.run_store.list_for_workflow(&workflow_id, ListRunsOptions { before: before.take(), limit: 100 }).await?;
                for summary in &listing.runs {
                    let Some(temp) = summary.temp_project.as_ref().filter(|temp| !temp.deleted) else { continue };
                    let Some(delete_after) = &temp.delete_after else { continue };
                    if active.contains(&summary.id) || is_run_active(summary.status) || date::parse(delete_after) > now {
                        continue;
                    }
                    match self.delete_temp_project(&summary.id, &temp.path).await {
                        Ok(()) => report.temp_projects_deleted.push(temp.path.clone()),
                        Err(error) => report.errors.push(format!("temp project {}: {}", temp.path, error.message())),
                    }
                }
                if listing.before.is_none() {
                    break;
                }
                before = listing.before;
            }
        }
        Ok(())
    }

    async fn delete_temp_project(&self, run_id: &str, path: &str) -> Result<()> {
        self.deps.projects.delete_project(path).await?;
        let Some(mut run) = self.deps.run_store.load(run_id).await? else { return Ok(()) };
        let Some(temp) = run.temp_project.take() else { return Ok(()) };
        run.temp_project = Some(WorkflowRunTempProject { path: temp.path, deleted: true, ..Default::default() });
        self.deps.run_store.save(&run).await
    }

    async fn sweep_tabs(&self, report: &mut SweepReport) -> Result<()> {
        let Some(api) = (self.deps.api)() else { return Ok(()) };
        let response = api.request(DaemonMethod::Get, "/api/sessions", DaemonRequestOptions::default()).await?;
        let sessions = match &response.body {
            Value::Array(sessions) if response.status < 400 => sessions,
            _ => {
                report.errors.push(format!("sessions: the daemon answered {}", response.status));
                return Ok(());
            }
        };
        let now = self.deps.clock.now().get_time();
        let active: HashSet<String> = (self.deps.active_run_ids)().into_iter().collect();
        for session in sessions {
            if json::get_str(session, &["owner", "kind"]) != Some("workflow") {
                continue;
            }
            let run_id = json::get_str(session, &["owner", "runId"]).unwrap_or_default();
            if active.contains(run_id) {
                continue;
            }
            let id = json::get_str(session, &["id"]).unwrap_or_default();
            match self.sweep_tab(&*api, session, id, run_id, now).await {
                Ok(TabSwept::Kept) => {}
                Ok(TabSwept::Closed) => report.tabs_closed.push(id.to_owned()),
                Ok(TabSwept::Refused(status)) => report.errors.push(format!("tab {id}: the daemon answered {status}")),
                Err(error) => report.errors.push(format!("tab {id}: {}", error.message())),
            }
        }
        Ok(())
    }

    /// One workflow tab whose run the engine does not hold: closed when its time has passed.
    async fn sweep_tab(&self, api: &dyn DaemonApi, session: &Value, id: &str, run_id: &str, now: f64) -> Result<TabSwept> {
        let retention_ms = WORKFLOW_LIMITS.workflow_tab_retention_days as f64 * DAY_MS;
        let is_chat = json::get_str(session, &["kind"]) == Some("agent-chat");
        match self.deps.run_store.load(run_id).await? {
            None => {
                // The record is gone: the tab's own clock decides (its creation, the user's last word).
                let mut since = json::get_str(session, &["createdAt"]).map_or(f64::NAN, date::parse);
                if !since.is_finite() || now - since < retention_ms {
                    return Ok(TabSwept::Kept);
                }
                if is_chat {
                    for at in user_messages(&read_thread(api, id).await?) {
                        if at.is_finite() && at > since {
                            since = at;
                        }
                    }
                    if now - since < retention_ms {
                        return Ok(TabSwept::Kept);
                    }
                }
            }
            Some(run) => {
                let Some(ended_at) = run.ended_at.as_ref().filter(|_| !is_run_active(run.status)) else { return Ok(TabSwept::Kept) };
                // A temp project's tabs go with the project.
                let project_path = json::get_str(session, &["projectPath"]);
                if run.temp_project.as_ref().is_some_and(|temp| Some(temp.path.as_str()) == project_path) {
                    return Ok(TabSwept::Kept);
                }
                let ended_at = date::parse(ended_at);
                if !ended_at.is_finite() || now - ended_at < retention_ms {
                    return Ok(TabSwept::Kept);
                }
                if is_chat && user_messages(&read_thread(api, id).await?).any(|at| at > ended_at) {
                    return Ok(TabSwept::Kept);
                }
            }
        }
        let path = format!("/api/sessions/{}", encode_uri_component(id));
        let closed = api.request(DaemonMethod::Delete, &path, DaemonRequestOptions::default()).await?;
        if closed.status >= 400 && closed.status != 404 {
            return Ok(TabSwept::Refused(closed.status));
        }
        Ok(TabSwept::Closed)
    }
}

enum TabSwept {
    Kept,
    Closed,
    /// The daemon's status.
    Refused(i64),
}

/// When the user wrote each of their own messages (a subagent's prompt is not one), in ms.
fn user_messages(thread: &ThreadSnapshotPayload) -> impl Iterator<Item = f64> {
    thread.items.iter().filter_map(|item| match item {
        ThreadItem::Message(message) if message.role == ThreadMessageRole::User && message.agent_id.as_deref().unwrap_or_default().is_empty() => {
            Some(date::parse(&message.created_at))
        }
        _ => None,
    })
}
