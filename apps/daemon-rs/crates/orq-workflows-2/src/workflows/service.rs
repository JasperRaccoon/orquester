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
use super::secrets::WorkflowSecretsService;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    ValidateWorkflowOptions, Workflow, WorkflowAgentCatalog, WorkflowDeletedPayload, WorkflowProblem, WorkflowSummary, WorkflowWriteResponse,
};
use orq_root_3::broadcaster::EventPublisher;
use orq_workflows_1::workflows::contracts::WorkflowStore;
use orq_workflows_1::workflows::reference_index::WorkflowReferenceIndex;
use rt::console::{Logger, console};
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::{Promise, Result};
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

    /// Reads the file. A missing, unreadable or corrupt one is no failure: see the module's notes.
    pub async fn load(&self) -> Result<()> {
        todo!()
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
        todo!("{workflow_id:?}")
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
        todo!("{}", workflow.id)
    }

    /// Adds a definition from a `CreateWorkflowRequest`.
    pub async fn create(&self, request: &Value) -> Result<WorkflowWriteResponse> {
        todo!("{request}")
    }

    /// Replaces a definition: a `ReplaceWorkflowRequest`.
    pub async fn replace(&self, id: &str, body: &Value) -> Result<WorkflowWriteResponse> {
        todo!("{id} {body}")
    }

    /// Applies a `PatchWorkflowRequest`, whole or not at all.
    pub async fn patch(&self, id: &str, body: &Value) -> Result<WorkflowWriteResponse> {
        todo!("{id} {body}")
    }

    /// A copy under new ids (workflow, blocks, connections), named "<name> (copy)", disabled.
    pub async fn duplicate(&self, id: &str) -> Result<WorkflowWriteResponse> {
        todo!("{id}")
    }

    /// Remove a definition (the caller cascades runs and secrets) and answer it. `revision` and `expect_callers`, when given, are checked.
    pub async fn delete(&self, id: &str, revision: Option<i64>, expect_callers: Option<&[String]>) -> Result<Rc<Workflow>> {
        todo!("{id} {revision:?} {expect_callers:?}")
    }

    /// Waits for every write started so far. Never fails.
    pub async fn flush(&self) {
        let writes = self.inner.writes.borrow().clone();
        writes.await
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
    todo!("{} {}", input.service.inner.file, input.secrets.is_some())
}
