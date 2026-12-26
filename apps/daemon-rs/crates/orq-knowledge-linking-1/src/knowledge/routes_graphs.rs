//! Port of apps/daemon/src/knowledge/routes-graphs.ts
//!
//! Knowledge Graph plugin: the graph routes (paths from `knowledge_routes`; spec
//! docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Routes and events"). Both transports, behind the same bearer hook as
//! every `/api` route. Every refusal is `{ code, message }` with a `KnowledgeErrorCode`; every route refuses with 409 `KNOWLEDGE_DISABLED` while
//! the plugin is off.
//!
//! - `GET graphs`: `KnowledgeGraphsResponse`: every graph for the user; for a chat (an in-chat agent's server-stamped principal, else
//!   `?sessionId=`), only the graphs it knows.
//! - `POST graphs`, `PATCH graphs/:id`, `DELETE graphs/:id`: the USER's only: an in-chat agent is refused (agents do not create, rename or delete
//!   graphs; the user does that in the Knowledge tab).
//! - `GET graphs/:id/export`: the graph as one graph file (`application/zip`, an attachment), and `POST graphs/import`: a NEW graph from one, 201
//!   (spec 2026-12-03-knowledge-graph-export-import-design.md). The USER's only. The upload is the raw `application/octet-stream` body (never
//!   base64 in JSON), streamed to a scratch file capped at `MAX_UPLOAD_BYTES` and removed before the answer; a refusal that leaves the body unread
//!   closes the connection.
//! - Updating a copy (spec 2026-12-12-knowledge-graph-update-from-file-design.md): `POST graphs/import?offerUpdate=1` answers 200
//!   `KnowledgeGraphUpdateOffer` when the file's graph is a copy here (without the flag: 409 `KNOWLEDGE_GRAPH_EXISTS`); `POST graphs/:id/update`
//!   applies the preview, 200; `DELETE graphs/:id/update/:previewId` drops it, 204 (also for one already gone). The USER's only.
use super::store::errors::KnowledgeLogger;
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{
    ApplyKnowledgeGraphUpdateRequest, ApplyKnowledgeGraphUpdateResponse, CreateKnowledgeGraphRequest, ImportKnowledgeGraphResponse,
    KnowledgeGraphUpdateOffer, KnowledgeGraphView, KnowledgeGraphsResponse, UpdateKnowledgeGraphRequest,
};
use rt::{LocalBoxFuture, Result};
use serde::Serialize;
use std::rc::Rc;

/// What [`KnowledgeGraphRoutesDeps::export_graph`] wrote.
#[derive(Clone)]
pub struct KnowledgeGraphExportFile {
    pub file_name: String,
    pub path: String,
    pub bytes: i64,
    /// Removes the file once it was sent (or could not be). The route calls it twice: once it is open, and when the stream closes.
    pub discard: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<()>>>,
}

/// What an import answers.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum KnowledgeGraphImportResult {
    /// A new graph: 201.
    Imported(Box<ImportKnowledgeGraphResponse>),
    /// The preview of updating the copy that is here; nothing was changed yet: 200.
    Offer(Box<KnowledgeGraphUpdateOffer>),
}

/// The graph service, as the routes use it.
#[async_trait(?Send)]
pub trait KnowledgeGraphRoutesDeps {
    /// `settings.enabled()`: whether the plugin is on.
    fn enabled(&self) -> bool;
    /// The graphs the caller knows (`session_id` `None`: the user, every graph).
    async fn list(&self, session_id: Option<&str>) -> Result<KnowledgeGraphsResponse>;
    async fn create(&self, request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphView>;
    async fn update(&self, graph_id: &str, request: UpdateKnowledgeGraphRequest) -> Result<KnowledgeGraphView>;
    async fn remove(&self, graph_id: &str) -> Result<()>;
    /// The graph's file, written to `path`.
    async fn export_graph(&self, graph_id: &str) -> Result<KnowledgeGraphExportFile>;
    /// A scratch path the upload is streamed to (its directory exists). `offer_update`: the client can be offered an update.
    async fn upload_path(&self, offer_update: bool) -> Result<String>;
    /// A new graph from the graph file at `file`, or (`offer_update`) the preview of updating its copy here.
    async fn import_graph(&self, file: &str, offer_update: bool) -> Result<KnowledgeGraphImportResult>;
    /// Apply a held preview to its copy.
    async fn apply_update(&self, graph_id: &str, request: ApplyKnowledgeGraphUpdateRequest) -> Result<ApplyKnowledgeGraphUpdateResponse>;
    /// Drop a held preview (none: nothing to do).
    async fn cancel_update(&self, graph_id: &str, preview_id: &str) -> Result<()>;
    /// `console` when `None`.
    fn logger(&self) -> Option<Rc<dyn KnowledgeLogger>> {
        None
    }
}

/// Declares the graph routes in a scope of their own.
pub fn register_knowledge_graph_routes(app: &Fastify, deps: Rc<dyn KnowledgeGraphRoutesDeps>) {
    todo!()
}
