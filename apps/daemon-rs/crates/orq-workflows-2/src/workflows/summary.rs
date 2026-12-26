//! Port of apps/daemon/src/workflows/summary.ts
//!
//! A workflow's rail row (`WorkflowSummary`, spec §7.1, §8.1): ONE derivation for every place a summary is built (the list route, the
//! `workflow.upserted` event, and the engine's `summarize`, which delegates here, adding its live trigger state).
use orq_api_5::api_pkg::{
    TriggerSummaryOptions, ValidateWorkflowOptions, Workflow, WorkflowRunSummary, WorkflowSummary, WorkflowSummaryErrors, WorkflowSummaryNotify,
    WorkflowTriggerSummary, is_trigger_type, manual_trigger_for, repo_display_name, trigger_summary_text, validate_workflow,
    workflow_agent_catalog_key, workflow_run_inputs, workflow_summary_errors,
};
use orq_config_3::config_pkg::{WorkflowProject, WorkflowProjectSource};
use rt::date::Date;
use rt::{json, path, sort};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

/// A trigger's live state. `None` is absent, `Some(None)` is null.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriggerState {
    pub next_run_at: Option<Option<String>>,
    pub last_poll_at: Option<Option<String>>,
    pub last_error: Option<Option<String>>,
}

/// `Pick<RunStore, "latestForWorkflow" | "activeForWorkflow">`; `Rc<FileRunStore>` coerces to `Rc<dyn RunSummaries>`.
pub trait RunSummaries {
    /// The workflow's newest run.
    fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary>;
    /// The workflow's queued and running runs.
    fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary>;
}

/// What [`build_workflow_summary`] reads.
#[derive(Clone)]
pub struct WorkflowSummaryDeps {
    pub run_store: Rc<dyn RunSummaries>,
    /// The engine's live trigger state (schedule cursors, git poller), when it runs: `(workflow_id, node_id)`.
    pub trigger_state: Option<Rc<dyn Fn(&str, &str) -> Option<TriggerState>>>,
    /// How a project-repo trigger names the project; derived from the definition when absent.
    pub project_name: Option<String>,
    /// Validation context (secret names, saved prompt ids, workflow ids, agent catalogue) for the errors.
    pub validation: Option<ValidateWorkflowOptions>,
    /// "Today" for the next-run text.
    pub now: Option<Date>,
}
impl WorkflowSummaryDeps {
    /// The run store alone.
    pub fn new(run_store: Rc<dyn RunSummaries>) -> Self {
        Self { run_store, trigger_state: None, project_name: None, validation: None, now: None }
    }
}

struct CachedErrors {
    /// Held, so that no other definition ever gets this one's address.
    workflow: Weak<Workflow>,
    key: String,
    value: WorkflowSummaryErrors,
}
thread_local! {
    /// By the definition's address: TS's `WeakMap` keyed by the object.
    static ERROR_CACHE: RefCell<HashMap<*const Workflow, CachedErrors>> = RefCell::default();
}

fn validation_key(workflow: &Workflow, options: &ValidateWorkflowOptions) -> String {
    let list = |values: &Option<Vec<String>>| {
        let Some(values) = values else { return "-".to_owned() };
        let mut values: Vec<&str> = values.iter().map(String::as_str).collect();
        sort::sort(&mut values);
        values.join("\0")
    };
    [
        workflow.id.clone(),
        workflow.revision.to_string(),
        workflow.updated_at.clone(),
        list(&options.secret_names),
        list(&options.saved_prompt_ids),
        list(&options.session_profile_ids),
        list(&options.known_workflow_ids),
        if options.strict_schedule_intervals == Some(true) { "strict" } else { "-" }.to_owned(),
        workflow_agent_catalog_key(options.catalog.as_deref()),
    ]
    .join("\u{1}")
}

/// A workflow's errors as its rail row carries them: the count, the first few, how many are left out. Cached per definition (the `Rc`: a
/// write replaces it) and validation context: the rail lists every workflow on each `GET` and on every event, and the errors validate the
/// whole workflow.
pub fn summary_errors_of(workflow: &Rc<Workflow>, options: &ValidateWorkflowOptions) -> WorkflowSummaryErrors {
    let (id, key) = (Rc::as_ptr(workflow), validation_key(workflow, options));
    let cached = ERROR_CACHE.with_borrow(|cache| cache.get(&id).filter(|cached| cached.key == key).map(|cached| cached.value.clone()));
    if let Some(value) = cached {
        return value;
    }
    let value = workflow_summary_errors(&validate_workflow(&json::to_value(&**workflow), options).problems);
    ERROR_CACHE.with_borrow_mut(|cache| {
        cache.retain(|_, cached| cached.workflow.strong_count() > 0);
        cache.insert(id, CachedErrors { workflow: Rc::downgrade(workflow), key, value: value.clone() });
    });
    value
}

/// The project a workflow's triggers name: an existing project's directory name, a temp clone's repo.
fn workflow_project_name(workflow: &Workflow) -> Option<String> {
    match &workflow.project {
        WorkflowProject::Existing { project_path, .. } => Some(path::basename(project_path)).filter(|name| !name.is_empty()),
        WorkflowProject::Temp { source: WorkflowProjectSource::Clone { url, .. }, .. } => Some(repo_display_name(url)),
        WorkflowProject::Temp { source: WorkflowProjectSource::Empty { .. }, .. } => None,
    }
}

/// The rail row.
pub fn build_workflow_summary(workflow: &Rc<Workflow>, deps: &WorkflowSummaryDeps) -> WorkflowSummary {
    let project_name = deps.project_name.clone().or_else(|| workflow_project_name(workflow));
    let run_trigger = manual_trigger_for(&workflow.nodes, None).map(|trigger| &trigger.node.id);
    let mut triggers = Vec::new();
    for node in workflow.nodes.iter().filter(|node| is_trigger_type(node.node_type())) {
        let state = deps.trigger_state.as_ref().and_then(|state| state(&workflow.id, &node.id)).unwrap_or_default();
        let text = TriggerSummaryOptions {
            project_name: project_name.clone(),
            next_run_at: state.next_run_at.clone().flatten(),
            time_zone: Some(workflow.settings.timezone.clone()),
            now: deps.now,
        };
        // What a run must pass (spec 2026-11-10 §8), on the manual trigger a run starts from: the Run now form and `list_workflows` read it
        // here.
        let inputs = if run_trigger == Some(&node.id) { workflow_run_inputs(&workflow.nodes, Some(&node.id)) } else { None };
        triggers.push(WorkflowTriggerSummary {
            node_id: node.id.clone(),
            r#type: node.node_type(),
            text: trigger_summary_text(node, &text),
            next_run_at: state.next_run_at,
            last_poll_at: state.last_poll_at,
            last_error: state.last_error,
            inputs: inputs.map(<[_]>::to_vec),
        });
    }
    let errors = match &deps.validation {
        Some(validation) => summary_errors_of(workflow, validation),
        None => summary_errors_of(workflow, &ValidateWorkflowOptions::default()),
    };
    let notify = &workflow.settings.notify;
    WorkflowSummary {
        id: workflow.id.clone(),
        name: workflow.name.clone(),
        description: workflow.description.clone(),
        enabled: workflow.enabled,
        revision: workflow.revision,
        project: workflow.project.clone(),
        triggers,
        node_count: workflow.nodes.len(),
        error_count: errors.error_count,
        errors: errors.errors,
        errors_omitted: errors.errors_omitted,
        last_run: deps.run_store.latest_for_workflow(&workflow.id),
        active_runs: deps.run_store.active_for_workflow(&workflow.id),
        notify: Some(WorkflowSummaryNotify { on_failure: notify.on_failure, on_success: notify.on_success }),
        created_at: workflow.created_at.clone(),
        updated_at: workflow.updated_at.clone(),
    }
}
