//! Port of apps/daemon/src/workflows/routes.ts
//!
//! The REST surface (spec §8.1), every path in `workflow_routes`. Registered on BOTH transports (the unix socket and the HTTP app, whose
//! global bearer hook gates `/api/*` already). Every refusal is `{error: {code, message, problems?}}` (`WorkflowError`).
//!
//! Definitions and secrets are served by their stores. Runs are the engine's while it is attached; before that, and whenever it is absent,
//! run history, a run's detail and a block's output are read from the run store alone (run.json), so the run view works during boot.
//! Everything that needs the engine to ACT (run, test a block, cancel, delete a temp project, the account preview) answers 503
//! `ENGINE_UNAVAILABLE` while there is none.
//!
//! The log route streams a block's stdout/stderr as plain text, ALWAYS through a redactor built from the workflow's secrets: `?follow=1`
//! holds the reply open (hijacked, like `/events`) and writes each redacted chunk as the file grows until the block's log is no longer live
//! or the client hangs up; without it one window is answered, its position in `X-Log-*` headers.
use super::run_store::FileRunStore;
use super::secrets::WorkflowSecretsService;
use super::service::WorkflowService;
use fastify::Fastify;
use orq_workflows_1::workflows::contracts::{ProjectOps, WorkflowEngine};
use rt::LocalBoxFuture;
use std::rc::Rc;

/// The project a `?projectPath=` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectPathTarget {
    /// Its path as stored.
    pub path: String,
    /// Its workspace's NAME.
    pub workspace: String,
}

/// What [`register_workflow_routes`] needs.
#[derive(Clone)]
pub struct WorkflowRouteDeps {
    pub service: Rc<WorkflowService>,
    pub secrets: Rc<WorkflowSecretsService>,
    pub run_store: Rc<FileRunStore>,
    /// The engine once attached, else `None`. Read per request.
    pub engine: Rc<dyn Fn() -> Option<Rc<dyn WorkflowEngine>>>,
    /// Saved prompt ids, for `POST /api/workflows/validate`.
    pub saved_prompt_ids: Rc<dyn Fn() -> Vec<String>>,
    /// Resolves `GET /api/workflows?projectPath=` to the project it names, or `None` when it is not a `<workspaces>/<ws>/<project>` path.
    /// Without it: the path's parent directory name is the workspace (for that filter only, never to NAME a workflow's workspace in an
    /// answer).
    pub project_path_filter: Option<Rc<dyn Fn(&str) -> Option<ProjectPathTarget>>>,
    /// Deletes a kept temporary project when the engine cannot (not attached yet, or its delete failed): the delete cascade must not drop
    /// the only record naming a directory it left behind. Only `delete_project` is used.
    pub projects: Option<Rc<dyn ProjectOps>>,
    /// Brings the agent catalogue validation reads (`service.catalog()`) up to date (bounded, never fails) before a write or a validate is
    /// judged against it.
    pub agent_catalog_ready: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>>,
}

/// Registers every workflow route. Who calls is `request.get::<CallerPrincipal>("principal")`, stamped server-side (the user when absent).
pub fn register_workflow_routes(app: &Fastify, deps: WorkflowRouteDeps) {
    todo!("{} {}", std::any::type_name_of_val(app), Rc::strong_count(&deps.service))
}
