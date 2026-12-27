//! Port of apps/daemon/src/knowledge/routes-graphs.test.ts
//!
//! The graph file routes (export/import spec): they are the user's, the upload is a raw body the route streams to the scratch path it was given and
//! removes, and an export's scratch file is gone once it is sent. The files themselves are `transfer/graph_file_test.rs`'s; the whole trip between two
//! servers is the end-to-end tools test's.
use super::search::test_fakes::silent_logger;
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{
    ApplyKnowledgeGraphUpdateRequest, ApplyKnowledgeGraphUpdateResponse, CreateKnowledgeGraphRequest, ImportKnowledgeGraphResponse,
    KNOWLEDGE_GRAPH_IMPORT_OFFER_UPDATE_QUERY, KnowledgeErrorCode, KnowledgeGraphImported, KnowledgeGraphInfo, KnowledgeGraphUpdateApplied,
    KnowledgeGraphUpdateMode, KnowledgeGraphUpdateOffer, KnowledgeGraphUpdatePreview, KnowledgeGraphView, KnowledgeGraphsResponse, MAX_UPLOAD_BYTES,
    UpdateKnowledgeGraphRequest, knowledge_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal};
use orq_knowledge_linking_1::knowledge::routes_graphs::{
    KnowledgeGraphExportFile, KnowledgeGraphImportResult, KnowledgeGraphRoutesDeps, register_knowledge_graph_routes,
};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger};
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// What reached the graph service.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    exports: Vec<String>,
    uploads: Vec<String>,
    offers: Vec<bool>,
    applied: Vec<(String, ApplyKnowledgeGraphUpdateRequest)>,
    cancelled: Vec<(String, String)>,
}

#[derive(Default)]
struct Options {
    disabled: bool,
    import_fails: Option<&'static str>,
    copy_here: bool,
}

struct Service {
    options: Options,
    dir: String,
    seen: Rc<RefCell<Seen>>,
}

fn view(id: &str, name: &str) -> KnowledgeGraphView {
    KnowledgeGraphView { info: KnowledgeGraphInfo { id: id.into(), name: name.into(), ..Default::default() }, ..Default::default() }
}

#[async_trait(?Send)]
impl KnowledgeGraphRoutesDeps for Service {
    fn enabled(&self) -> bool {
        !self.options.disabled
    }
    async fn list(&self, _session_id: Option<&str>) -> Result<KnowledgeGraphsResponse> {
        Ok(KnowledgeGraphsResponse::default())
    }
    async fn create(&self, _request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        panic!("not called")
    }
    async fn update(&self, _graph_id: &str, _request: UpdateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        panic!("not called")
    }
    async fn remove(&self, _graph_id: &str) -> Result<()> {
        panic!("not called")
    }
    async fn export_graph(&self, graph_id: &str) -> Result<KnowledgeGraphExportFile> {
        self.seen.borrow_mut().exports.push(graph_id.into());
        let path = rt::path::join(&[&self.dir, "export.zip"]);
        fs::write_file(&path, "zip bytes of the graph").await?;
        let scratch = path.clone();
        let discard = Rc::new(move || -> rt::LocalBoxFuture<'static, Result<()>> {
            let scratch = scratch.clone();
            Box::pin(async move { fs::rm(&scratch, fs::RmOptions::new().force(true)).await })
        });
        Ok(KnowledgeGraphExportFile { file_name: "Contratos ñ.orquester-graph.zip".into(), path, bytes: 22, discard })
    }
    async fn upload_path(&self, _offer_update: bool) -> Result<String> {
        Ok(rt::path::join(&[&self.dir, "upload.part"]))
    }
    async fn import_graph(&self, file: &str, offer_update: bool) -> Result<KnowledgeGraphImportResult> {
        let text = fs::read_file_to_string(file).await?;
        let mut seen = self.seen.borrow_mut();
        seen.uploads.push(text);
        seen.offers.push(offer_update);
        if let Some(message) = self.options.import_fails {
            return Err(KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into());
        }
        if self.options.copy_here && offer_update {
            let update = KnowledgeGraphUpdatePreview { preview_id: "p-1".into(), graph: view("kg_cccccccccc", ""), ..Default::default() };
            return Ok(KnowledgeGraphImportResult::Offer(Box::new(KnowledgeGraphUpdateOffer { update })));
        }
        if self.options.copy_here {
            return Err(KnowledgeError::new(KnowledgeErrorCode::GraphExists, "This graph is already on this server.").into());
        }
        let imported = KnowledgeGraphImported { entries: 2, collections: 1, concepts: 3 };
        Ok(KnowledgeGraphImportResult::Imported(Box::new(ImportKnowledgeGraphResponse { graph: view("kg_bbbbbbbbbb", "Legal"), imported })))
    }
    async fn apply_update(&self, graph_id: &str, request: ApplyKnowledgeGraphUpdateRequest) -> Result<ApplyKnowledgeGraphUpdateResponse> {
        let mode = request.mode;
        self.seen.borrow_mut().applied.push((graph_id.into(), request));
        let applied = KnowledgeGraphUpdateApplied { added: 1, updated: 2, removed: 3, linking: 4 };
        Ok(ApplyKnowledgeGraphUpdateResponse { graph: view(graph_id, ""), mode, applied })
    }
    async fn cancel_update(&self, graph_id: &str, preview_id: &str) -> Result<()> {
        self.seen.borrow_mut().cancelled.push((graph_id.into(), preview_id.into()));
        Ok(())
    }
    fn logger(&self) -> Option<Rc<dyn KnowledgeLogger>> {
        Some(silent_logger())
    }
}

struct Setup {
    app: Fastify,
    dir: TempDir,
    seen: Rc<RefCell<Seen>>,
}
impl Setup {
    fn new(options: Options) -> Self {
        let dir = temp_dir("kg-routes-");
        let seen = Rc::<RefCell<Seen>>::default();
        let app = Fastify::new(FastifyOptions::default());
        // The daemon stamps the principal server-side; the test reads it off a header.
        app.on_request(|request, _reply| {
            let principal = match request.header("x-test-agent") {
                Some(thread) => CallerPrincipal::Agent(AgentPrincipal { thread_id: thread.into(), ..Default::default() }),
                None => CallerPrincipal::User,
            };
            request.set("principal", principal);
            async { Ok(()) }
        });
        register_knowledge_graph_routes(&app, Rc::new(Service { options, dir: dir.path().into(), seen: seen.clone() }));
        Self { app, dir, seen }
    }
    async fn inject(&self, request: Inject) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    /// Resolves once the scratch directory is empty: a route removes its file right after it answered.
    async fn emptied(&self) {
        while !fs::readdir(self.dir.path()).await.unwrap().is_empty() {
            rt::promise::tick().await;
        }
    }
}

fn upload(payload: &str) -> Inject {
    Inject::post(knowledge_routes::GRAPH_IMPORT).header("content-type", "application/octet-stream").payload(payload.as_bytes().to_vec())
}
fn offering(payload: &str) -> Inject {
    upload(payload).query(KNOWLEDGE_GRAPH_IMPORT_OFFER_UPDATE_QUERY, 1)
}
fn as_agent(request: Inject) -> Inject {
    request.header("x-test-agent", "thread-1")
}
fn code(response: &InjectResponse) -> Value {
    response.json().unwrap()["code"].clone()
}
fn answered(response: &InjectResponse) -> (i64, Value) {
    (response.status_code, code(response))
}

/// exporting a graph answers its file as a download and leaves no scratch file
#[rt::test]
async fn exporting_a_graph_answers_its_file() {
    let setup = Setup::new(Options::default());
    let res = setup.inject(Inject::get(knowledge_routes::graph_export("kg_aaaaaaaaaa"))).await;
    assert_eq!(res.status_code, 200);
    assert_eq!(res.body(), "zip bytes of the graph");
    assert_eq!(
        (res.header("content-type"), res.header("content-length"), res.header("cache-control")),
        (Some("application/zip"), Some("22"), Some("no-store"))
    );
    assert_eq!(
        res.header("content-disposition"),
        Some("attachment; filename=\"Contratos _.orquester-graph.zip\"; filename*=UTF-8''Contratos%20%C3%B1.orquester-graph.zip")
    );
    assert_eq!(setup.seen.borrow().exports, ["kg_aaaaaaaaaa"]);
    setup.emptied().await;
    setup.app.close().await.unwrap();
}

/// importing a graph streams the raw body to the scratch path, answers 201 with the new graph, and removes the upload whatever happens
#[rt::test]
async fn importing_a_graph_streams_the_raw_body() {
    let ok = Setup::new(Options::default());
    let res = ok.inject(upload("the graph file")).await;
    assert_eq!(res.status_code, 201);
    let expected = ImportKnowledgeGraphResponse {
        graph: view("kg_bbbbbbbbbb", "Legal"),
        imported: KnowledgeGraphImported { entries: 2, collections: 1, concepts: 3 },
    };
    assert_eq!(res.json_as::<ImportKnowledgeGraphResponse>().unwrap(), expected);
    assert_eq!(ok.seen.borrow().uploads, ["the graph file"]);
    ok.emptied().await;
    ok.app.close().await.unwrap();

    const REFUSED: &str = "The graph file was refused: it is not a graph exported from Orquester's Knowledge tab.";
    let refused = Setup::new(Options { import_fails: Some(REFUSED), ..Default::default() });
    let bad = refused.inject(upload("my notes")).await;
    assert_eq!((bad.status_code, bad.json().unwrap()), (400, json!({ "code": "KNOWLEDGE_INVALID", "message": REFUSED })));
    refused.emptied().await;
    refused.app.close().await.unwrap();
}

/// export and import are the user's: an agent chat is refused before anything is read or written, as is a body that is not a raw file
#[rt::test]
async fn export_and_import_are_the_users() {
    let setup = Setup::new(Options::default());
    let export = || Inject::get(knowledge_routes::graph_export("kg_aaaaaaaaaa"));
    let exported = setup.inject(as_agent(export())).await;
    assert_eq!(answered(&exported), (403, json!("KNOWLEDGE_INVALID")));
    let imported = setup.inject(as_agent(upload("the graph file"))).await;
    assert_eq!(answered(&imported), (403, json!("KNOWLEDGE_INVALID")));
    assert_eq!(imported.header("connection"), Some("close"));
    let json_body = setup.inject(Inject::post(knowledge_routes::GRAPH_IMPORT).payload(json!({ "file": "base64…" }))).await;
    assert_eq!(json_body.status_code, 415);
    assert_eq!(json_body.json().unwrap()["message"], "Send the graph file as an application/octet-stream body.");
    // A file declared larger than an upload may be is refused before a byte of it is read.
    let too_large = setup.inject(upload("x").header("content-length", (MAX_UPLOAD_BYTES + 1).to_string())).await;
    assert_eq!(answered(&too_large), (413, json!("KNOWLEDGE_TOO_LARGE")));
    assert_eq!(too_large.header("connection"), Some("close"));
    assert_eq!(*setup.seen.borrow(), Seen::default());
    setup.emptied().await;
    setup.app.close().await.unwrap();

    let off = Setup::new(Options { disabled: true, ..Default::default() });
    assert_eq!(code(&off.inject(export()).await), "KNOWLEDGE_DISABLED");
    assert_eq!(code(&off.inject(upload("the graph file")).await), "KNOWLEDGE_DISABLED");
    assert_eq!(*off.seen.borrow(), Seen::default());
    off.app.close().await.unwrap();
}

/// a file whose graph is a copy here is offered as an update (200) to a client that asks; one that does not gets today's 409; a new graph stays 201
#[rt::test]
async fn a_copy_here_is_offered_as_an_update() {
    let copy = Setup::new(Options { copy_here: true, ..Default::default() });
    let offered = copy.inject(offering("the newer file")).await;
    assert_eq!(offered.status_code, 200);
    let update = KnowledgeGraphUpdatePreview { preview_id: "p-1".into(), graph: view("kg_cccccccccc", ""), ..Default::default() };
    assert_eq!(offered.json_as::<KnowledgeGraphUpdateOffer>().unwrap(), KnowledgeGraphUpdateOffer { update });
    let older = copy.inject(upload("the newer file")).await;
    assert_eq!(answered(&older), (409, json!("KNOWLEDGE_GRAPH_EXISTS")));
    assert_eq!(copy.seen.borrow().offers, [true, false]);
    copy.emptied().await;
    copy.app.close().await.unwrap();

    let fresh = Setup::new(Options::default());
    assert_eq!(fresh.inject(offering("a new file")).await.status_code, 201);
    fresh.app.close().await.unwrap();
}

/// applying and cancelling an update: a checked body, the user's only, refused while the plugin is off
#[rt::test]
async fn applying_and_cancelling_an_update() {
    let setup = Setup::new(Options::default());
    let apply = |payload: Value| Inject::post(knowledge_routes::graph_update("kg_cccccccccc")).payload(payload);
    let done = setup.inject(apply(json!({ "previewId": "p-1", "mode": "keep-own" }))).await;
    assert_eq!(done.status_code, 200);
    let expected = ApplyKnowledgeGraphUpdateResponse {
        graph: view("kg_cccccccccc", ""),
        mode: KnowledgeGraphUpdateMode::KeepOwn,
        applied: KnowledgeGraphUpdateApplied { added: 1, updated: 2, removed: 3, linking: 4 },
    };
    assert_eq!(done.json_as::<ApplyKnowledgeGraphUpdateResponse>().unwrap(), expected);
    for body in [
        json!({ "previewId": "p-1", "mode": "merge" }),
        json!({ "mode": "mirror" }),
        json!({ "previewId": "", "mode": "mirror" }),
        json!({ "previewId": "p-1", "mode": "mirror", "extra": true }),
    ] {
        let res = setup.inject(apply(body.clone())).await;
        assert_eq!(answered(&res), (400, json!("KNOWLEDGE_INVALID")), "{body}");
    }
    let cancel = || Inject::delete(knowledge_routes::graph_update_preview("kg_cccccccccc", "p-1"));
    assert_eq!(setup.inject(cancel()).await.status_code, 204);

    let mirror = || apply(json!({ "previewId": "p-1", "mode": "mirror" }));
    assert_eq!(setup.inject(as_agent(mirror())).await.status_code, 403);
    assert_eq!(setup.inject(as_agent(cancel())).await.status_code, 403);
    assert_eq!(setup.inject(as_agent(offering("the file"))).await.status_code, 403);
    let kept = ApplyKnowledgeGraphUpdateRequest { preview_id: "p-1".into(), mode: KnowledgeGraphUpdateMode::KeepOwn };
    assert_eq!(setup.seen.borrow().applied, [("kg_cccccccccc".to_owned(), kept)]);
    assert_eq!(setup.seen.borrow().cancelled, [("kg_cccccccccc".to_owned(), "p-1".to_owned())]);
    setup.app.close().await.unwrap();

    let off = Setup::new(Options { disabled: true, ..Default::default() });
    assert_eq!(code(&off.inject(mirror()).await), "KNOWLEDGE_DISABLED");
    assert_eq!(code(&off.inject(cancel()).await), "KNOWLEDGE_DISABLED");
    assert_eq!(*off.seen.borrow(), Seen::default());
    off.app.close().await.unwrap();
}
