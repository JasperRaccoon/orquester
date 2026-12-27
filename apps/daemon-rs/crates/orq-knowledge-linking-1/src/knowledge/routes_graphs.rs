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
use super::store::errors::{KnowledgeError, KnowledgeLogger, knowledge_framework_error};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    ApplyKnowledgeGraphUpdateRequest, ApplyKnowledgeGraphUpdateResponse, CreateKnowledgeGraphRequest, ImportKnowledgeGraphResponse,
    KNOWLEDGE_GRAPH_IMPORT_OFFER_UPDATE_QUERY, KNOWLEDGE_GRAPH_UPDATE_MODES, KnowledgeErrorCode, KnowledgeGraphUpdateOffer, KnowledgeGraphView,
    KnowledgeGraphsResponse, MAX_UPLOAD_BYTES, UpdateKnowledgeGraphRequest, knowledge_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_root_2::download::content_disposition;
use orq_root_5::upload_stream::{declared_length_exceeds_cap, discard_upload, is_upload_too_large, receive_upload};
use rt::console::console;
use rt::fs::{self, ReadStreamOptions};
use rt::json::{self, Value};
use rt::{Error, LocalBoxFuture, Result, str16};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::rc::Rc;
use zod::{Schema, z};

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

zod::schema! {
    // The service checks limits and meaning (name length and uniqueness, the caps).
    static CREATE_SCHEMA = z::object([
        ("name", z::string()),
        ("description", z::string().optional()),
        ("subject", z::string().optional()),
        ("globalChats", z::boolean().optional()),
    ]);
    static UPDATE_SCHEMA = z::object([
        ("name", z::string().optional()),
        ("description", z::string().optional()),
        ("subject", z::string().optional()),
        ("globalChats", z::boolean().optional()),
    ]);
    static LIST_QUERY_SCHEMA = z::object([("sessionId", z::string().min(1).max(200).optional())]);
    static APPLY_UPDATE_SCHEMA = z::object([
        ("previewId", z::string().min(1).max(200)),
        ("mode", z::enum_(KNOWLEDGE_GRAPH_UPDATE_MODES.iter().map(|mode| mode.as_str()))),
    ])
    .strict();
}

/// `value ?? {}` as `schema` reads it.
fn parse<T: DeserializeOwned>(schema: &Schema, value: Option<Value>, what: &str) -> Result<T> {
    let value = value.filter(|value| !value.is_null()).unwrap_or_else(|| json!({}));
    let parsed = schema.safe_parse(&value).map_err(|error| {
        let issue = error.first();
        let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(String::new, |issue| format!("{}: ", issue.path_join(".")));
        let message = issue.map_or("invalid", |issue| &issue.message);
        KnowledgeError::new(KnowledgeErrorCode::Invalid, format!("Invalid {what} — {place}{message}."))
    })?;
    json::from_value(parsed)
}

/// `?offerUpdate=1` (or `true`): the client can show an update instead of the refusal.
fn offers_update(request: &Request) -> bool {
    matches!(request.query().get(KNOWLEDGE_GRAPH_IMPORT_OFFER_UPDATE_QUERY), Some("1" | "true"))
}

/// The in-chat agent that calls.
fn agent_of(request: &Request) -> Option<String> {
    match request.get::<CallerPrincipal>("principal") {
        Some(CallerPrincipal::Agent(agent)) => Some(agent.thread_id),
        _ => None,
    }
}

/// Graphs are the user's to create, change and delete: an in-chat agent is refused.
fn user_only(request: &Request) -> Result<()> {
    if agent_of(request).is_none() {
        return Ok(());
    }
    let message = "Knowledge graphs are created, changed and deleted by the user in the Knowledge tab.";
    Err(KnowledgeError::with_status(KnowledgeErrorCode::Invalid, message, 403).into())
}

/// Declares the graph routes in a scope of their own.
pub fn register_knowledge_graph_routes(app: &Fastify, deps: Rc<dyn KnowledgeGraphRoutesDeps>) {
    app.register(|scope| async move {
        register_graph_routes(&scope, Routes { logger: deps.logger().unwrap_or_else(console), deps });
        Ok(())
    });
}

#[derive(Clone)]
struct Routes {
    deps: Rc<dyn KnowledgeGraphRoutesDeps>,
    logger: Rc<dyn KnowledgeLogger>,
}
impl Routes {
    fn fail(&self, reply: &Reply, error: &Error) -> Result<Payload> {
        if let Some(refused) = error.downcast_ref::<KnowledgeError>() {
            return reply.code(refused.status.into()).send(json!({ "code": refused.code, "message": refused.message }));
        }
        self.logger.error(&format!("knowledge: a graph request failed ({})", error.message()));
        reply.code(500).send(json!({ "code": KnowledgeErrorCode::Error, "message": "The knowledge request failed." }))
    }
    /// What the framework refused, as this module's own refusals.
    fn on_error(&self, app: &Fastify) {
        let routes = self.clone();
        app.set_error_handler(move |error, _request, reply| {
            let routes = routes.clone();
            async move { routes.fail(&reply, &knowledge_framework_error(&error).map_or(error, Error::from)) }
        });
    }
    fn check_enabled(&self) -> Result<()> {
        if self.deps.enabled() {
            return Ok(());
        }
        Err(KnowledgeError::new(KnowledgeErrorCode::Disabled, "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.").into())
    }
    /// A route's handler: refused while the plugin is off, and its errors answered.
    fn handle<F: Future<Output = Result<Payload>> + 'static>(
        &self,
        run: impl Fn(Rc<dyn KnowledgeGraphRoutesDeps>, Request, Reply) -> F + 'static,
    ) -> impl Fn(Request, Reply) -> LocalBoxFuture<'static, Result<Payload>> + 'static {
        let (routes, run) = (self.clone(), Rc::new(run));
        move |request, reply| {
            let (routes, run) = (routes.clone(), run.clone());
            Box::pin(async move {
                let answered = match routes.check_enabled() {
                    Ok(()) => run(routes.deps.clone(), request, reply.clone()).await,
                    Err(refused) => Err(refused),
                };
                answered.or_else(|error| routes.fail(&reply, &error))
            })
        }
    }
}

fn register_graph_routes(app: &Fastify, routes: Routes) {
    routes.on_error(app);

    app.get(
        knowledge_routes::GRAPHS,
        routes.handle(|deps, request, _reply| async move {
            let query: Value = parse(&LIST_QUERY_SCHEMA, Some(request.query().to_value()), "query")?;
            let session = agent_of(&request).or_else(|| json::get_str(&query, &["sessionId"]).map(str::to_owned));
            Ok(Payload::json(&deps.list(session.as_deref()).await?))
        }),
    );

    app.post(
        knowledge_routes::GRAPHS,
        routes.handle(|deps, request, reply| async move {
            user_only(&request)?;
            let body = parse(&CREATE_SCHEMA, request.body_value(), "graph")?;
            let created = deps.create(body).await?;
            reply.code(201).send_json(&created)
        }),
    );

    let graph_path = format!("{}/:id", knowledge_routes::GRAPHS);

    app.patch(
        &graph_path,
        routes.handle(|deps, request, _reply| async move {
            user_only(&request)?;
            let body = parse(&UPDATE_SCHEMA, request.body_value(), "graph")?;
            Ok(Payload::json(&deps.update(request.param("id"), body).await?))
        }),
    );

    app.delete(
        &graph_path,
        routes.handle(|deps, request, reply| async move {
            user_only(&request)?;
            deps.remove(request.param("id")).await?;
            reply.code(204).send(())
        }),
    );

    app.post(
        &format!("{graph_path}/update"),
        routes.handle(|deps, request, _reply| async move {
            user_only(&request)?;
            let body = parse(&APPLY_UPDATE_SCHEMA, request.body_value(), "update")?;
            Ok(Payload::json(&deps.apply_update(request.param("id"), body).await?))
        }),
    );

    app.delete(
        &format!("{graph_path}/update/:previewId"),
        routes.handle(|deps, request, reply| async move {
            user_only(&request)?;
            deps.cancel_update(request.param("id"), request.param("previewId")).await?;
            reply.code(204).send(())
        }),
    );

    app.get(
        &format!("{graph_path}/export"),
        routes.handle(|deps, request, reply| async move {
            user_only(&request)?;
            let file = deps.export_graph(request.param("id")).await?;
            let handle = fs::open(&file.path, "r").await;
            // Once it is open the scratch file is unlinked: its bytes are read from the open handle, and nothing is left on disk whether the
            // download finishes, is abandoned, or the daemon stops.
            (file.discard)().await?;
            let stream = handle?.create_read_stream(ReadStreamOptions::default());
            // Where an open file cannot be unlinked, it goes when the stream closes (sent or abandoned).
            let discard = file.discard.clone();
            stream.once_close(move || rt::spawn(discard()).detach());
            reply
                .code(200)
                .header("content-type", "application/zip")
                .header("content-disposition", content_disposition(&file.file_name))
                .header("content-length", file.bytes)
                .header("cache-control", "no-store")
                .header("x-content-type-options", "nosniff")
                .send(Payload::Stream(stream.into()))
        }),
    );

    // The upload, in its own scope: only here is a body handed over as the raw stream, whatever its media type, so the route itself answers the one
    // it does not take (never a JSON parser's error).
    app.register(|upload| async move {
        upload.remove_all_content_type_parsers();
        upload.add_content_type_parser("*", |_request, payload| async move { Ok(payload) });
        routes.on_error(&upload);
        upload.post(knowledge_routes::GRAPH_IMPORT, move |request, reply| import_graph(routes.clone(), request, reply));
        Ok(())
    });
}

fn too_large() -> Error {
    KnowledgeError::new(KnowledgeErrorCode::TooLarge, format!("The file is larger than {} MB.", MAX_UPLOAD_BYTES / (1024 * 1024))).into()
}

async fn import_graph(routes: Routes, request: Request, reply: Reply) -> Result<Payload> {
    // A refusal before the body was read: the connection closes, so the rest of the upload is not sent.
    let refuse_unread = |error: &Error| routes.fail(reply.header("connection", "close"), error);
    let offer_update = offers_update(&request);
    let path = async {
        routes.check_enabled()?;
        user_only(&request)?;
        let content_type = request.header("content-type").unwrap_or_default();
        if str16::trim(content_type.split(';').next().unwrap_or_default()).to_lowercase() != "application/octet-stream" {
            let message = "Send the graph file as an application/octet-stream body.";
            return Err(KnowledgeError::with_status(KnowledgeErrorCode::Invalid, message, 415).into());
        }
        if declared_length_exceeds_cap(&request.headers()) {
            return Err(too_large());
        }
        routes.deps.upload_path(offer_update).await
    };
    let path = match path.await {
        Ok(path) => path,
        Err(error) => return refuse_unread(&error),
    };
    if let Err(error) = receive_upload(request.raw(), &path, Some(0o600)).await {
        // `receive_upload` removed the partial file; the body may be partly unread.
        return refuse_unread(&if is_upload_too_large(&error) { too_large() } else { error });
    }
    let answered = match routes.deps.import_graph(&path, offer_update).await {
        // An update is offered, nothing was created yet: 200; a new graph: 201.
        Ok(result) => reply.code(if matches!(result, KnowledgeGraphImportResult::Offer(_)) { 200 } else { 201 }).send_json(&result),
        Err(error) => Err(error),
    };
    let answered = answered.or_else(|error| routes.fail(&reply, &error));
    discard_upload(&path).await;
    answered
}
