//! Port of apps/daemon/src/workflows/service.ts
//!
//! The definitions store, `<appdir>/daemon/workflows.json` (spec §3.1, §8.1). Durability is the saved-prompts model, record for record:
//!
//! - the parse is entry-wise tolerant (`parse_workflows_file`): a record this build cannot read (a newer shape, a repeated id) and every
//!   unknown top-level key are written back VERBATIM on every save: never listed, never counted, never touched;
//! - a file that does not parse, or names a version this build does not know, is MOVED ASIDE to `workflows.json.corrupt-<stamp>` and the store
//!   starts empty: it is never overwritten;
//! - a file that cannot even be READ (EACCES, EMFILE, …), or a corrupt one that cannot be moved, may hold the user's workflows, so it is left
//!   alone and every mutation answers 503 `WORKFLOWS_UNAVAILABLE` before memory is touched;
//! - writes are chained and atomic (0600), each serializing the map when it RUNS, so the last write carries the latest state; a failed write
//!   is logged and the next one catches the file up.
//!
//! Every write is revision-checked (409 `REVISION_CONFLICT` naming the current revision), bumps the revision and `updatedAt`, and answers
//! `{workflow, problems}` from `validate_workflow`. A definition with errors may be SAVED, but only while it is disabled: a write that would
//! leave one enabled with errors is refused whole (400 `INVALID_WORKFLOW` with the problems), enabling included. Records are never mutated in
//! place: a change replaces the map entry, so an `Rc` already handed out stays what it was.
//!
//! The reference index (`references`) changes in the same synchronous step as the map, so it never answers for a state the map has left. A
//! patch or delete may carry `expectCallers` (the callers an approval card showed), checked against the index in that same step (409
//! `CALLERS_CHANGED`). Its answers are unknown, never "none", before `load`, while the file cannot be read (`blocked`), if `load` fails
//! part-way, and for any id a record this build cannot read mentions. A QUARANTINED file (corrupt, moved aside) deliberately leaves a known,
//! empty index: the workflows in it no longer exist for this daemon, so "nobody runs this one" is true.
//!
//! In this port a request body is the JSON the client sent (as `apply_workflow_patch` and `create_workflow_from_request` take it), every
//! refusal a `WorkflowError`.
use super::errors::{WorkflowError, excerpt_max, invalid_request};
use super::run_context::json_bytes;
use super::secrets::WorkflowSecretsService;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    PatchEnvironment, ValidateWorkflowOptions, WORKFLOW_LIMITS, WORKFLOWS_CHANNEL, Workflow, WorkflowAgentCatalog, WorkflowDeletedPayload,
    WorkflowErrorCode, WorkflowPatchError, WorkflowProblem, WorkflowProblemSeverity, WorkflowSummary, WorkflowUpsertedPayload,
    WorkflowWriteResponse, WorkflowsEventType, apply_workflow_patch, create_workflow_from_request, validate_workflow,
};
use orq_config_3::config_pkg::parse_workflows_file;
use orq_root_1::agent_hooks::write_file_atomic;
use orq_root_3::broadcaster::EventPublisher;
use orq_workflows_1::workflows::contracts::WorkflowStore;
use orq_workflows_1::workflows::reference_index::{ReferenceIndexSource, WorkflowReferenceIndex, callers_key};
use rt::console::{Logger, console};
use rt::events::{Emitter, Subscription};
use rt::json::{self, Map, Value};
use rt::{Error, Promise, Result, crypto, date, fs, str16};
use serde::Serialize;
use std::cell::RefCell;
use std::rc::Rc;

/// What [`WorkflowService::new`] takes. The functions are validation context, read at every use.
#[derive(Clone, Default)]
pub struct WorkflowServiceOptions {
    /// `workflows_path(base_dir)`.
    pub file: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
    /// Secret names a workflow can read (global + its own). `None`: none.
    pub secret_names: Option<Rc<dyn Fn(Option<&str>) -> Vec<String>>>,
    /// Saved prompt ids. `None`: none.
    pub saved_prompt_ids: Option<Rc<dyn Fn() -> Vec<String>>>,
    /// Agent Profile ids; answers `None` (as an absent function does) while not known: nothing is checked then.
    pub session_profile_ids: Option<Rc<dyn Fn() -> Option<Vec<String>>>>,
    /// The host's agent catalogue (agent/validation_catalog.rs), when read.
    pub agent_catalog: Option<Rc<dyn Fn() -> Option<Rc<WorkflowAgentCatalog>>>>,
}

/// The events of [`WorkflowService::lifecycle`], each after its write landed.
#[derive(Clone, Default)]
pub struct WorkflowLifecycle {
    /// "upserted": the whole definition.
    pub upserted: Emitter<Rc<Workflow>>,
    /// "deleted".
    pub deleted: Emitter<WorkflowDeletedPayload>,
}

/// What the spawned writes share with the store.
struct Inner {
    file: String,
    logger: Rc<dyn Logger>,
    workflows: RefCell<IndexMap<String, Rc<Workflow>>>,
    /// The file's entries this build cannot read, written back verbatim after the workflows.
    rejected: RefCell<Vec<Value>>,
    /// The file's unknown top-level keys, written back verbatim.
    extra: RefCell<Map<String, Value>>,
    /// The tail of the write chain.
    writes: RefCell<Promise<()>>,
    blocked_reason: RefCell<Option<String>>,
}

/// `workflows.json` as written.
#[derive(Serialize)]
struct FileOut<'a> {
    version: i64,
    workflows: Vec<RecordOut<'a>>,
    #[serde(flatten)]
    extra: &'a Map<String, Value>,
}
#[derive(Serialize)]
#[serde(untagged)]
enum RecordOut<'a> {
    Workflow(&'a Workflow),
    Rejected(&'a Value),
}

impl Inner {
    fn block(&self, reason: String, error: impl std::fmt::Display) {
        self.logger.error(&format!("{reason}: {error}. Workflows are read-only until it is fixed and the daemon restarts."));
        *self.blocked_reason.borrow_mut() = Some(reason);
    }

    async fn read(&self) {
        let text = match fs::read_file_to_string(&self.file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                let code = error.code().unwrap_or("unknown error");
                return self.block(format!("workflows.json could not be read ({code})"), &error);
            }
        };
        let parsed = match json::parse(&text).and_then(|raw| parse_workflows_file(&raw)) {
            Ok(parsed) => parsed,
            Err(error) => return self.quarantine(error.message()).await,
        };
        *self.workflows.borrow_mut() = parsed.workflows.into_iter().map(|workflow| (workflow.id.clone(), Rc::new(workflow))).collect();
        let rejected = parsed.rejected.len();
        *self.rejected.borrow_mut() = parsed.rejected;
        *self.extra.borrow_mut() = parsed.extra;
        if rejected > 0 {
            self.logger.warn(&format!(
                "workflows.json: {rejected} workflow(s) this build cannot read (malformed, a newer shape, or a repeated id) are not listed; \
                 they stay in the file untouched."
            ));
        }
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.file, date::now_iso().replace([':', '.'], "-"));
        let detail = excerpt_max(detail, 300);
        if let Err(error) = fs::rename(&self.file, &aside).await {
            let code = error.code().unwrap_or("unknown error");
            return self.block(format!("workflows.json is corrupt and could not be moved aside ({code})"), format!("{detail}; {error}"));
        }
        self.logger.warn(&format!("workflows.json is corrupt ({detail}); moved it to {aside} and started with no workflows."));
    }

    async fn write(&self) {
        if self.blocked_reason.borrow().is_some() {
            return;
        }
        let content = {
            let (workflows, rejected) = (self.workflows.borrow(), self.rejected.borrow());
            let records = workflows.values().map(|workflow| RecordOut::Workflow(workflow));
            let workflows = records.chain(rejected.iter().map(RecordOut::Rejected)).collect();
            format!("{}\n", json::stringify_pretty(&FileOut { version: 1, workflows, extra: &self.extra.borrow() }, 2))
        };
        if let Err(error) = write_file_atomic(&self.file, &content, 0o600, false, Default::default()).await {
            self.logger.error(&format!("Failed to persist workflows {error:?}"));
        }
    }
}

fn patch_error(error: &Error, what: &str) -> Error {
    let Some(refusal) = error.downcast_ref::<WorkflowPatchError>() else {
        return WorkflowError::new(400, WorkflowErrorCode::InvalidWorkflow, error.message()).into();
    };
    let message = format!("{what} {}: {}", refusal.op_index, refusal.message);
    WorkflowError { op_index: Some(refusal.op_index), ..WorkflowError::new(400, WorkflowErrorCode::InvalidWorkflow, message) }.into()
}

fn patch_environment() -> PatchEnvironment {
    PatchEnvironment::new(crypto::random_uuid, date::Date::now)
}

fn limit_exceeded(message: String) -> Error {
    WorkflowError::new(400, WorkflowErrorCode::LimitExceeded, message).into()
}

fn require_revision(current: &Workflow, revision: Option<&Value>) -> Result<()> {
    let Some(revision) = revision.and_then(Value::as_f64).filter(|revision| revision.fract() == 0.0) else {
        return Err(invalid_request("revision must be the integer revision the edit was based on.").into());
    };
    if revision == current.revision as f64 {
        return Ok(());
    }
    let message = format!(
        "The workflow changed since it was read: the current revision is {} (the edit was based on {}). Reload it and apply the change again.",
        current.revision,
        rt::num::to_string(revision)
    );
    Err(WorkflowError::new(409, WorkflowErrorCode::RevisionConflict, message).into())
}

/// The definitions store. Shared as `Rc<WorkflowService>`, which coerces to `Rc<dyn WorkflowStore>`.
pub struct WorkflowService {
    pub lifecycle: WorkflowLifecycle,
    /// Who runs whom, and which workflows use which saved prompt: kept in step with every write.
    pub references: Rc<WorkflowReferenceIndex>,
    inner: Rc<Inner>,
    secret_names: Option<Rc<dyn Fn(Option<&str>) -> Vec<String>>>,
    saved_prompt_ids: Option<Rc<dyn Fn() -> Vec<String>>>,
    session_profile_ids: Option<Rc<dyn Fn() -> Option<Vec<String>>>>,
    agent_catalog: Option<Rc<dyn Fn() -> Option<Rc<WorkflowAgentCatalog>>>>,
}

impl WorkflowService {
    /// An empty store; [`WorkflowService::load`] reads the file.
    pub fn new(options: WorkflowServiceOptions) -> Rc<Self> {
        let inner = Inner {
            file: options.file,
            logger: options.logger.unwrap_or_else(console),
            workflows: RefCell::default(),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            blocked_reason: RefCell::default(),
        };
        Rc::new(Self {
            lifecycle: WorkflowLifecycle::default(),
            references: Rc::new(WorkflowReferenceIndex::new()),
            inner: Rc::new(inner),
            secret_names: options.secret_names,
            saved_prompt_ids: options.saved_prompt_ids,
            session_profile_ids: options.session_profile_ids,
            agent_catalog: options.agent_catalog,
        })
    }

    /// Reads the file. A missing, unreadable or corrupt one is no failure: see the module's notes. The index stays unknown until the whole
    /// file is read, also when this future is dropped part-way.
    pub async fn load(&self) -> Result<()> {
        let inner = &self.inner;
        inner.workflows.borrow_mut().clear();
        inner.rejected.borrow_mut().clear();
        inner.extra.borrow_mut().clear();
        *inner.blocked_reason.borrow_mut() = None;
        // Until the file is read, nobody may learn "no callers" from an empty map.
        let unavailable = Some("the workflow definitions are being read");
        self.references.rebuild(ReferenceIndexSource { workflows: &[], unreadable: &[], unavailable });
        inner.read().await;
        self.references.rebuild(ReferenceIndexSource {
            workflows: &self.list(),
            unreadable: &inner.rejected.borrow(),
            unavailable: self.blocked().as_deref(),
        });
        Ok(())
    }

    /// Why mutations are refused this run, or `None`.
    pub fn blocked(&self) -> Option<String> {
        self.inner.blocked_reason.borrow().clone()
    }

    /// Every definition, in stored order.
    pub fn list(&self) -> Vec<Rc<Workflow>> {
        self.inner.workflows.borrow().values().cloned().collect()
    }

    /// One definition.
    pub fn get(&self, id: &str) -> Option<Rc<Workflow>> {
        self.inner.workflows.borrow().get(id).cloned()
    }

    /// Fires after a definition is persisted (create, replace, patch, duplicate).
    pub fn on_changed(&self, listener: Rc<dyn Fn(&Rc<Workflow>)>) -> Subscription {
        self.lifecycle.upserted.on(move |workflow| listener(workflow))
    }

    /// Fires with its id after a definition is deleted.
    pub fn on_deleted(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.lifecycle.deleted.on(move |payload| listener(&payload.id))
    }

    /// One definition, or 404 `WORKFLOW_NOT_FOUND`.
    pub fn require(&self, id: &str) -> Result<Rc<Workflow>> {
        self.get(id).ok_or_else(|| super::errors::workflow_not_found(id).into())
    }

    /// The validation context for a workflow (its visible secret names, saved prompts, workflow ids, and the host's agent catalogue when one
    /// has been read).
    pub fn validation_options(&self, workflow_id: Option<&str>) -> ValidateWorkflowOptions {
        ValidateWorkflowOptions {
            catalog: self.catalog(),
            secret_names: Some(self.secret_names.as_ref().map(|names| names(workflow_id)).unwrap_or_default()),
            saved_prompt_ids: Some(self.saved_prompt_ids.as_ref().map(|ids| ids()).unwrap_or_default()),
            session_profile_ids: self.profile_ids(),
            known_workflow_ids: Some(self.inner.workflows.borrow().keys().cloned().collect()),
            strict_schedule_intervals: None,
        }
    }

    /// The Agent Profile ids validation checks agent blocks against, or `None` while not known.
    pub fn profile_ids(&self) -> Option<Vec<String>> {
        self.session_profile_ids.as_ref().and_then(|ids| ids())
    }

    /// The host's agent catalogue as validation last read it, or `None`.
    pub fn catalog(&self) -> Option<Rc<WorkflowAgentCatalog>> {
        self.agent_catalog.as_ref().and_then(|catalog| catalog())
    }

    /// What `validate_workflow` finds in a stored definition.
    pub fn problems(&self, workflow: &Workflow) -> Vec<WorkflowProblem> {
        validate_workflow(&json::to_value(workflow), &self.validation_options(Some(&workflow.id))).problems
    }

    /// Adds a definition from a `CreateWorkflowRequest`.
    pub async fn create(&self, request: &Value) -> Result<WorkflowWriteResponse> {
        self.require_writable()?;
        if !request.is_object() {
            return Err(invalid_request("The request body must be a JSON object.").into());
        }
        self.require_room()?;
        let draft = create_workflow_from_request(request, &patch_environment()).map_err(|error| patch_error(&error, "Item"))?;
        self.write(self.check(&json::to_value(&draft))?).await
    }

    /// Replaces a definition: a `ReplaceWorkflowRequest`.
    pub async fn replace(&self, id: &str, body: &Value) -> Result<WorkflowWriteResponse> {
        self.require_writable()?;
        let Some(workflow) = body.get("workflow").and_then(Value::as_object) else {
            return Err(invalid_request("The body must be {revision, workflow}.").into());
        };
        let current = self.require(id)?;
        require_revision(&current, body.get("revision"))?;
        let mut candidate = workflow.clone();
        candidate.insert("id".into(), current.id.as_str().into());
        candidate.insert("revision".into(), (current.revision + 1).into());
        candidate.insert("createdAt".into(), current.created_at.as_str().into());
        candidate.insert("updatedAt".into(), date::now_iso().into());
        self.write(self.check(&candidate.into())?).await
    }

    /// Applies a `PatchWorkflowRequest`, whole or not at all.
    pub async fn patch(&self, id: &str, body: &Value) -> Result<WorkflowWriteResponse> {
        self.require_writable()?;
        let Some(ops) = body.get("ops").filter(|ops| ops.is_array()) else {
            return Err(invalid_request("The body must be {revision, ops}.").into());
        };
        let current = self.require(id)?;
        require_revision(&current, body.get("revision"))?;
        if let Some(expected) = body.get("expectCallers") {
            let ids = expected.as_array().and_then(|ids| ids.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
            let Some(ids) = ids else { return Err(invalid_request("expectCallers must be a list of workflow ids.").into()) };
            self.require_callers(id, &ids)?;
        }
        let next = apply_workflow_patch(&current, ops, &patch_environment()).map_err(|error| patch_error(&error, "Operation"))?;
        let candidate =
            Workflow { id: current.id.clone(), revision: current.revision + 1, created_at: current.created_at.clone(), ..next };
        self.write(self.check(&json::to_value(&candidate))?).await
    }

    /// A copy under new ids (workflow, blocks, connections), named "<name> (copy)", disabled.
    pub async fn duplicate(&self, id: &str) -> Result<WorkflowWriteResponse> {
        self.require_writable()?;
        let source = self.require(id)?;
        self.require_room()?;
        let mut copy = (*source).clone();
        let node_ids: IndexMap<String, String> = copy.nodes.iter().map(|node| (node.id.clone(), crypto::random_uuid())).collect();
        let renamed = |id: &str| node_ids.get(id).map_or(id, String::as_str).to_owned();
        for node in &mut copy.nodes {
            node.id = renamed(&node.id);
        }
        for edge in &mut copy.edges {
            edge.id = crypto::random_uuid();
            edge.source = renamed(&edge.source);
            edge.target = renamed(&edge.target);
        }
        copy.pinned = copy.pinned.map(|pinned| pinned.into_iter().map(|(node_id, value)| (renamed(&node_id), value)).collect());
        let suffix = " (copy)";
        let kept = str16::slice(&source.name, 0, (WORKFLOW_LIMITS.max_name_length - suffix.len()) as i64);
        copy.id = crypto::random_uuid();
        copy.name = format!("{}{suffix}", str16::trim_end(&kept));
        copy.enabled = false;
        copy.revision = 0;
        copy.created_at = date::now_iso();
        copy.updated_at = copy.created_at.clone();
        self.write(self.check(&json::to_value(&copy))?).await
    }

    /// Remove a definition (the caller cascades runs and secrets) and answer it. `revision` and `expect_callers`, when given, are checked.
    pub async fn delete(&self, id: &str, revision: Option<i64>, expect_callers: Option<&[String]>) -> Result<Rc<Workflow>> {
        self.require_writable()?;
        let current = self.require(id)?;
        if let Some(revision) = revision {
            require_revision(&current, Some(&revision.into()))?;
        }
        if let Some(expected) = expect_callers {
            self.require_callers(id, expected)?;
        }
        // The map and the reference index in one synchronous step, as in `write`: the only places either changes.
        self.inner.workflows.borrow_mut().shift_remove(id);
        self.references.delete(id);
        self.persist().await;
        self.lifecycle.deleted.emit(&WorkflowDeletedPayload { id: id.to_owned() });
        Ok(current)
    }

    /// Waits for every write started so far. Never fails.
    pub async fn flush(&self) {
        let writes = self.inner.writes.borrow().clone();
        writes.await
    }

    /// Validates a candidate definition and applies the write rules (limits, schema, enabled ⇒ no errors).
    fn check(&self, candidate: &Value) -> Result<WorkflowWriteResponse> {
        let count = |key: &str| candidate.get(key).and_then(Value::as_array).map_or(0, Vec::len);
        let (nodes, edges, bytes) = (count("nodes"), count("edges"), json_bytes(Some(candidate)));
        let limits = &WORKFLOW_LIMITS;
        if nodes > limits.max_nodes {
            return Err(limit_exceeded(format!("A workflow has at most {} blocks (this one has {nodes}).", limits.max_nodes)));
        }
        if edges > limits.max_edges {
            return Err(limit_exceeded(format!("A workflow has at most {} connections (this one has {edges}).", limits.max_edges)));
        }
        if bytes > limits.max_definition_bytes {
            let (size, limit) = (bytes.div_ceil(1024), limits.max_definition_bytes / 1024);
            return Err(limit_exceeded(format!("The definition is {size} KiB; the limit is {limit} KiB.")));
        }
        // A save is strict: an "every N" preset that cannot run evenly is an error here, a warning on a stored definition (which keeps
        // running).
        let options = ValidateWorkflowOptions {
            strict_schedule_intervals: Some(true),
            ..self.validation_options(candidate.get("id").and_then(Value::as_str))
        };
        let result = validate_workflow(candidate, &options);
        let errors: Vec<_> = result.problems.iter().filter(|problem| problem.severity == WorkflowProblemSeverity::Error).collect();
        let message = match &result.workflow {
            None => {
                let first = errors.first().map_or("it does not match the workflow schema", |problem| &problem.message);
                format!("The workflow cannot be saved: {first}")
            }
            Some(workflow) if workflow.enabled && !errors.is_empty() => {
                format!("An enabled workflow cannot have errors ({}). Fix them, or save it disabled.", errors.len())
            }
            Some(workflow) => return Ok(WorkflowWriteResponse { workflow: workflow.clone(), problems: result.problems }),
        };
        let problems = Some(result.problems);
        Err(WorkflowError { problems, ..WorkflowError::new(400, WorkflowErrorCode::InvalidWorkflow, message) }.into())
    }

    /// The map and the reference index change in one synchronous step, before the file.
    async fn write(&self, response: WorkflowWriteResponse) -> Result<WorkflowWriteResponse> {
        let workflow = Rc::new(response.workflow.clone());
        self.inner.workflows.borrow_mut().insert(workflow.id.clone(), workflow.clone());
        self.references.set(&workflow);
        self.persist().await;
        self.lifecycle.upserted.emit(&workflow);
        Ok(response)
    }

    /// `expected` must be exactly the workflows that run `id` now, and they must be known.
    fn require_callers<S: AsRef<str>>(&self, id: &str, expected: &[S]) -> Result<()> {
        let refuse = |message: String| Err(WorkflowError::new(409, WorkflowErrorCode::CallersChanged, message).into());
        let now = self.references.callers(id);
        let Some(callers) = now.callers else {
            let reason = now.unknown_reason.unwrap_or_default();
            return refuse(format!(
                "Orquester cannot tell which workflows run this one as a sub-workflow ({reason}); nothing was saved."
            ));
        };
        let ids: Vec<&str> = callers.iter().map(|caller| caller.workflow_id.as_str()).collect();
        if callers_key(&ids) != callers_key(expected) {
            return refuse(
                "The workflows that run this one as a sub-workflow changed since it was read; nothing was saved. Read them again.".into(),
            );
        }
        Ok(())
    }

    fn require_room(&self) -> Result<()> {
        let max = WORKFLOW_LIMITS.max_workflows;
        if self.inner.workflows.borrow().len() < max {
            return Ok(());
        }
        Err(limit_exceeded(format!("There are already {max} workflows, the most this daemon keeps. Delete one to add another.")))
    }

    fn require_writable(&self) -> Result<()> {
        let Some(reason) = self.blocked() else { return Ok(()) };
        let message = format!("Workflows are read-only: {reason}. Nothing is saved until the file is fixed and the daemon restarts.");
        Err(WorkflowError::new(503, WorkflowErrorCode::WorkflowsUnavailable, message).into())
    }

    /// Chained after the writes before it; it writes the map as it is when it runs.
    fn persist(&self) -> Promise<()> {
        let (inner, writes) = (self.inner.clone(), self.inner.writes.borrow().clone());
        let write = rt::spawn(async move {
            writes.await;
            inner.write().await;
        });
        *self.inner.writes.borrow_mut() = write.clone();
        write
    }
}

impl WorkflowStore for WorkflowService {
    fn list(&self) -> Vec<Rc<Workflow>> {
        WorkflowService::list(self)
    }
    fn get(&self, id: &str) -> Option<Rc<Workflow>> {
        WorkflowService::get(self, id)
    }
    fn on_changed(&self, listener: Rc<dyn Fn(&Rc<Workflow>)>) -> Subscription {
        WorkflowService::on_changed(self, listener)
    }
    fn on_deleted(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        WorkflowService::on_deleted(self, listener)
    }
}

/// [`publish_workflow_events`]'s input.
#[derive(Clone)]
pub struct WorkflowEventsInput<'a> {
    pub service: &'a WorkflowService,
    pub secrets: Option<&'a WorkflowSecretsService>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// An error is logged and that event dropped.
    pub summarize: Rc<dyn Fn(&Rc<Workflow>) -> Result<WorkflowSummary>>,
}

/// Definition and secret changes → the `/events` bus, on `WORKFLOWS_CHANNEL`: `workflow.upserted` (the summary), `workflow.deleted` ({id}),
/// `workflowSecrets.changed` ({workflowId}, names never included: the client re-reads the list). Run events are the engine's.
pub fn publish_workflow_events(input: WorkflowEventsInput<'_>) {
    let WorkflowEventsInput { service, secrets, broadcaster, summarize } = input;
    let publish = broadcaster.clone();
    service.lifecycle.upserted.on(move |workflow| match summarize(workflow) {
        Ok(workflow) => {
            let payload = json::to_value(&WorkflowUpsertedPayload { workflow });
            publish.publish(WORKFLOWS_CHANNEL, WorkflowsEventType::WorkflowUpserted.as_str(), payload);
        }
        Err(error) => rt::console::error(&format!("Failed to summarize a workflow for its event {error:?}")),
    });
    let publish = broadcaster.clone();
    service.lifecycle.deleted.on(move |payload| {
        publish.publish(WORKFLOWS_CHANNEL, WorkflowsEventType::WorkflowDeleted.as_str(), json::to_value(payload));
    });
    if let Some(secrets) = secrets {
        secrets.lifecycle.changed.on(move |payload| {
            broadcaster.publish(WORKFLOWS_CHANNEL, WorkflowsEventType::WorkflowSecretsChanged.as_str(), json::to_value(payload));
        });
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
