//! Port of apps/daemon/src/knowledge/routes-linking.ts
//!
//! Knowledge Graph plugin: the linking routes (paths from `knowledge_routes`) and the status event. Both transports, behind the same bearer hook as every
//! `/api` route. Every refusal is `{ code, message }` with a `KnowledgeErrorCode`.
//!
//! - `GET status`: `KnowledgeStatus`: the linking parts (`KnowledgeLinkingService::snapshot`) plus the counts the caller injects (entries, concepts, edges,
//!   collections, enabled, installed). It, the rebuild and the estimate take `?graph=` (a graph id or name; absent: the default graph).
//! - `POST rebuild`: asks for a full re-extraction (now, or after the run in flight); answers the status. 409 `KNOWLEDGE_DISABLED` / `KNOWLEDGE_NOT_INSTALLED`.
//! - `GET rebuildEstimate`: `KnowledgeRebuildEstimate` (information only).
//! - `POST workerNext` / `POST workerSubmit` `KnowledgeWorkerSubmitRequest`: the worker protocol, on the unix-socket app only (`worker_routes`): in-chat tools
//!   reach it through the in-process client, and nothing on the remote transport could ever be a worker. The calling session is ONLY the request's agent
//!   principal (the identity the daemon stamps on an in-chat tool call); a body `sessionId` is never trusted. It must be a session whose `owner` is
//!   `{kind: "knowledge-indexer"}` for the run in flight, else 403 `KNOWLEDGE_NOT_A_WORKER`. `workerNext` long-polls (see `linking/inbox.rs`); a client that
//!   goes away ends the wait. `workerNext` with a body `taskId` (`KnowledgeWorkerNextRequest`) answers the task the chat holds at once, for a later part of it,
//!   or 400 `KNOWLEDGE_INVALID`.
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    KnowledgeErrorCode, KnowledgeRebuildEstimate, KnowledgeStatus, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, SessionOwner, knowledge_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger};
use orq_knowledge_linking_2::knowledge::linking::service::{KnowledgeLinkingService, KnowledgeLinkingSnapshot, KnowledgeRebuildRequested};
use rt::abort::{AbortController, AbortSignal};
use rt::json::Value;
use rt::{Error, LocalBoxFuture, Result, str16};
use serde_json::json;
use std::rc::Rc;

/// Largest worker answer accepted, in UTF-16 code units (myKG's own cap is `max_tokens` = 32k).
pub const KNOWLEDGE_WORKER_ANSWER_MAX: usize = 1_000_000;

/// The counts a status carries besides the linking parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeStatusCounts {
    pub enabled: bool,
    pub installed: bool,
    pub entries: i64,
    pub concepts: i64,
    pub edges: i64,
    pub collections: i64,
    /// Entries with `linkState: "failed"`.
    pub failed_entries: i64,
    /// Whether the embedding model is installed and loadable (`KnowledgeStatus::embedding_model_ready`).
    pub embedding_model_ready: Option<bool>,
    /// Automatic concept merges in effect (`KnowledgeStatus::concept_merges`).
    pub concept_merges: Option<i64>,
}

/// What the routes call of one linking service ([`KnowledgeLinkingService`] is one).
#[async_trait(?Send)]
pub trait KnowledgeLinkingRouteService {
    fn snapshot(&self) -> KnowledgeLinkingSnapshot;
    async fn rebuild(&self) -> Result<KnowledgeRebuildRequested>;
    async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate>;
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool;
    async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse>;
    async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse>;
}
#[async_trait(?Send)]
impl KnowledgeLinkingRouteService for KnowledgeLinkingService {
    fn snapshot(&self) -> KnowledgeLinkingSnapshot {
        KnowledgeLinkingService::snapshot(self)
    }
    async fn rebuild(&self) -> Result<KnowledgeRebuildRequested> {
        KnowledgeLinkingService::rebuild(self).await
    }
    async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate> {
        KnowledgeLinkingService::rebuild_estimate(self).await
    }
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        KnowledgeLinkingService::is_active_worker(self, owner)
    }
    async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        KnowledgeLinkingService::worker_next(self, session_id, signal, task_id).await
    }
    async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        KnowledgeLinkingService::worker_submit(self, session_id, task_id, answer, signal).await
    }
}

/// Linking as the routes reach it: the status and rebuild routes name a graph (`?graph=`, an id or a name; `None`: the default graph; one there is not is an
/// error), and the worker routes find the graph a worker chat's run belongs to. Every [`KnowledgeLinkingRouteService`] is one (it ignores the graph).
#[async_trait(?Send)]
pub trait KnowledgeLinkingRoutePort {
    fn snapshot(&self, graph: Option<&str>) -> Result<KnowledgeLinkingSnapshot>;
    async fn rebuild(&self, graph: Option<&str>) -> Result<()>;
    async fn rebuild_estimate(&self, graph: Option<&str>) -> Result<KnowledgeRebuildEstimate>;
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool;
    async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse>;
    async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse>;
}
#[async_trait(?Send)]
impl<T: KnowledgeLinkingRouteService> KnowledgeLinkingRoutePort for T {
    fn snapshot(&self, _graph: Option<&str>) -> Result<KnowledgeLinkingSnapshot> {
        Ok(KnowledgeLinkingRouteService::snapshot(self))
    }
    async fn rebuild(&self, _graph: Option<&str>) -> Result<()> {
        KnowledgeLinkingRouteService::rebuild(self).await.map(|_| ())
    }
    async fn rebuild_estimate(&self, _graph: Option<&str>) -> Result<KnowledgeRebuildEstimate> {
        KnowledgeLinkingRouteService::rebuild_estimate(self).await
    }
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        KnowledgeLinkingRouteService::is_active_worker(self, owner)
    }
    async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        KnowledgeLinkingRouteService::worker_next(self, session_id, signal, task_id).await
    }
    async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        KnowledgeLinkingRouteService::worker_submit(self, session_id, task_id, answer, signal).await
    }
}

/// What the linking routes need.
#[derive(Clone)]
pub struct KnowledgeLinkingRoutesDeps {
    pub linking: Rc<dyn KnowledgeLinkingRoutePort>,
    /// An error is the refusal answered (no such graph).
    pub counts: Rc<dyn Fn(Option<&str>) -> Result<KnowledgeStatusCounts>>,
    /// The whole status of a graph; `None`: built from `linking.snapshot` and `counts`.
    pub status: Option<Rc<dyn Fn(Option<&str>) -> Result<KnowledgeStatus>>>,
    /// The session's `owner` (`SessionSummary::owner`), or `None` for no such session.
    pub session_owner: Rc<dyn Fn(&str) -> Option<SessionOwner>>,
    /// Register the worker routes (the unix-socket app; TS's default). The remote app passes false.
    pub worker_routes: bool,
    /// Nothing is logged when `None`; only `error` is used.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// The linking parts and the counts as one status (no `graph_id`).
pub fn build_knowledge_status(snapshot: KnowledgeLinkingSnapshot, counts: KnowledgeStatusCounts) -> KnowledgeStatus {
    KnowledgeStatus {
        graph_id: None,
        enabled: counts.enabled,
        installed: counts.installed,
        entries: counts.entries,
        concepts: counts.concepts,
        edges: counts.edges,
        collections: counts.collections,
        failed_entries: counts.failed_entries,
        linking: snapshot.linking,
        last_run: snapshot.last_run,
        recent_runs: snapshot.recent_runs,
        workers: snapshot.workers,
        tokens: snapshot.tokens,
        last_error: snapshot.last_error,
        embedding_model_ready: counts.embedding_model_ready,
        relink: snapshot.relink,
        concept_merges: counts.concept_merges,
    }
}

fn not_a_worker() -> Error {
    KnowledgeError::new(KnowledgeErrorCode::NotAWorker, "Only the Knowledge Graph indexer's worker chats of the run in flight may call this.").into()
}

fn invalid(message: &str) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into()
}

/// The calling chat: the agent principal's thread (server-stamped), never a body field.
fn caller_session(request: &Request) -> Result<String> {
    match request.get::<CallerPrincipal>("principal") {
        Some(CallerPrincipal::Agent(agent)) if !agent.thread_id.is_empty() => Ok(agent.thread_id),
        _ => Err(not_a_worker()),
    }
}

/// A field of the request's JSON object body; `None` for a body that is no object.
fn body_field(request: &Request, name: &str) -> Option<Value> {
    request.body_value()?.as_object()?.get(name).cloned()
}

/// `value` as a task id, or `None`.
fn task_id_of(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|id| !str16::trim(id).is_empty() && str16::len(id) <= 200)
}

/// Aborts when the client goes away before the answer is sent.
fn client_gone(reply: &Reply) -> AbortSignal {
    let controller = AbortController::new();
    let signal = controller.signal();
    let raw = reply.raw().downgrade();
    reply.raw().once_close(move || {
        if raw.upgrade().is_some_and(|raw| !raw.writable_finished()) {
            controller.abort();
        }
    });
    signal
}

/// `?graph=`: the graph a status or rebuild request is for.
fn graph_of(request: &Request) -> Result<Option<String>> {
    match request.query().to_value().get("graph") {
        None => Ok(None),
        Some(Value::String(graph)) if !graph.is_empty() && str16::len(graph) <= 200 => Ok(Some(graph.clone())),
        Some(_) => Err(invalid("graph must be a graph id or name.")),
    }
}

impl KnowledgeLinkingRoutesDeps {
    fn fail(&self, reply: &Reply, error: &Error) -> Result<Payload> {
        if let Some(refused) = error.downcast_ref::<KnowledgeError>() {
            return reply.code(refused.status.into()).send(json!({ "code": refused.code, "message": refused.message }));
        }
        if let Some(logger) = &self.logger {
            logger.error(&format!("knowledge: a linking request failed ({})", error.name()));
        }
        reply.code(500).send(json!({ "code": KnowledgeErrorCode::Error, "message": "The request failed." }))
    }
    fn status_of(&self, graph: Option<&str>) -> Result<KnowledgeStatus> {
        match &self.status {
            Some(status) => status(graph),
            None => Ok(build_knowledge_status(self.linking.snapshot(graph)?, (self.counts)(graph)?)),
        }
    }
    fn require_worker(&self, session_id: &str) -> Result<()> {
        if self.linking.is_active_worker((self.session_owner)(session_id).as_ref()) { Ok(()) } else { Err(not_a_worker()) }
    }
    /// A route's handler, its errors answered.
    fn handle<F: Future<Output = Result<Payload>> + 'static>(
        &self,
        run: impl Fn(Self, Request, Reply) -> F + 'static,
    ) -> impl Fn(Request, Reply) -> LocalBoxFuture<'static, Result<Payload>> + 'static {
        let (deps, run) = (self.clone(), Rc::new(run));
        move |request, reply| {
            let (deps, run) = (deps.clone(), run.clone());
            Box::pin(async move { run(deps.clone(), request, reply.clone()).await.or_else(|error| deps.fail(&reply, &error)) })
        }
    }
}

/// Declares the linking routes on `app` itself.
pub fn register_knowledge_linking_routes(app: &Fastify, deps: KnowledgeLinkingRoutesDeps) {
    app.get(
        knowledge_routes::STATUS,
        deps.handle(|deps, request, _reply| async move { Ok(Payload::json(&deps.status_of(graph_of(&request)?.as_deref())?)) }),
    );

    app.post(
        knowledge_routes::REBUILD,
        deps.handle(|deps, request, _reply| async move {
            let graph = graph_of(&request)?;
            let graph = graph.as_deref();
            let counts = (deps.counts)(graph)?;
            if !counts.enabled {
                return Err(KnowledgeError::new(KnowledgeErrorCode::Disabled, "The Knowledge Graph plugin is off.").into());
            }
            if !counts.installed {
                return Err(KnowledgeError::new(KnowledgeErrorCode::NotInstalled, "myKG is not installed yet.").into());
            }
            deps.linking.rebuild(graph).await?;
            Ok(Payload::json(&deps.status_of(graph)?))
        }),
    );

    app.get(
        knowledge_routes::REBUILD_ESTIMATE,
        deps.handle(|deps, request, _reply| async move { Ok(Payload::json(&deps.linking.rebuild_estimate(graph_of(&request)?.as_deref()).await?)) }),
    );

    if !deps.worker_routes {
        return;
    }

    app.post(
        knowledge_routes::WORKER_NEXT,
        deps.handle(|deps, request, reply| async move {
            let task_id = body_field(&request, "taskId");
            let session_id = caller_session(&request)?;
            deps.require_worker(&session_id)?;
            if task_id.is_none() {
                return Ok(Payload::json(&deps.linking.worker_next(&session_id, Some(client_gone(&reply)), None).await?));
            }
            let task_id = task_id_of(task_id.as_ref()).ok_or_else(|| invalid("taskId must be the id of the task you hold."))?;
            Ok(Payload::json(&deps.linking.worker_next(&session_id, Some(client_gone(&reply)), Some(str16::trim(task_id))).await?))
        }),
    );

    app.post(
        knowledge_routes::WORKER_SUBMIT,
        deps.handle(|deps, request, reply| async move {
            let session_id = caller_session(&request)?;
            deps.require_worker(&session_id)?;
            let (task_id, answer) = (body_field(&request, "taskId"), body_field(&request, "answer"));
            let task_id = task_id_of(task_id.as_ref()).ok_or_else(|| invalid("taskId must be the id of the task you answer."))?;
            let Some(Value::String(answer)) = answer else { return Err(invalid("answer must be the JSON text the task asks for.")) };
            if str16::len(&answer) > KNOWLEDGE_WORKER_ANSWER_MAX {
                return Err(KnowledgeError::new(KnowledgeErrorCode::TooLarge, "The answer is too large.").into());
            }
            Ok(Payload::json(&deps.linking.worker_submit(&session_id, task_id, &answer, Some(client_gone(&reply))).await?))
        }),
    );
}

#[cfg(test)]
#[path = "routes_linking_test.rs"]
mod routes_linking_test;
