//! Port of apps/daemon/src/knowledge/service.graph-update.test.ts
//!
//! Which graph a graph file updates, as the service decides it on import: lineage ids minted by an export and
//! kept, a copy's record and baseline written by its import, and the refusals that never offer an update (the source's own graph, a graph made here, a copy of another
//! lineage, a file two graphs could be the copy of). The preview and the update themselves are tested with `update_preview.rs` and `update_build.rs`.
use super::service_test::Harness;
use super::*;
use orq_api_5::api_pkg::KnowledgeGraphUpdateMode;
use orq_config_3::config_pkg::{knowledge_graph_plugin_dir, knowledge_graphs_dir};
use orq_knowledge_search_3::knowledge::search::test_fakes::silent_logger;
use rt::fs::{read_file_to_string, write_file};
use rt::json::Value;
use rt::testing::{TempDir, read_json, temp_dir};

const A: &str = "ke_aaaaaaaaaaaa";
const B: &str = "ke_bbbbbbbbbbbb";
const C: &str = "ke_cccccccccccc";
const SOURCE: &str = "kl_aaaaaaaaaaaaaaaa";
const OTHER: &str = "kl_bbbbbbbbbbbbbbbb";
const CONTRACTS: &str = "kc_aaaaaaaaaa";
const GONE: &str = "0b9a1f3e-0000-4000-8000-000000000000";

fn entry_file(id: &str, collections: &[&str]) -> String {
    let listed = match collections {
        [] => String::new(),
        ids => format!("collections:\n{}\n", ids.iter().map(|id| format!("  - {id}")).collect::<Vec<_>>().join("\n")),
    };
    let hash = "ab".repeat(32);
    format!("---\nid: {id}\ntitle: Document {id}\nkind: contract\nsavedAt: 2026-11-01T08:00:00.000Z\n{listed}contentHash: {hash}\n---\nThe text of {id}.\n")
}

/// These entries, all in `collections`, in the graph at `graph_dir`.
async fn put_entries(appdir: &str, graph_dir: &str, ids: &[&str], collections: &[&str]) {
    let entries = knowledge_entries_dir(appdir, Some(graph_dir));
    mkdir(&entries, MkdirOptions::RECURSIVE).await.unwrap();
    for id in ids {
        write_file(&join(&[&entries, &format!("{id}.md")]), entry_file(id, collections)).await.unwrap();
    }
}

/// Adds `fields` to a graph's record.
async fn patch_record(graph_dir: &str, fields: Value) {
    let path = knowledge_graph_record_path(graph_dir);
    let mut record = read_json(&path);
    record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    write_file(&path, json::stringify(&record)).await.unwrap();
}

/// The names in a directory, sorted.
async fn names(dir: &str) -> Vec<String> {
    let mut names = readdir(dir).await.unwrap();
    names.sort();
    names
}

struct Setup {
    h: Harness,
    elsewhere: TempDir,
}
impl std::ops::Deref for Setup {
    type Target = Harness;
    fn deref(&self) -> &Harness {
        &self.h
    }
}
impl Setup {
    fn new() -> Self {
        Self { h: Harness::on(temp_dir("kg-update-"), true, KnowledgeRoutesMode::Local, |_| {}), elsewhere: temp_dir("kg-update-source-") }
    }
    /// The graphs on disk before the service reads them.
    async fn registry(&self) -> Rc<KnowledgeGraphRegistry> {
        let options = KnowledgeGraphRegistryOptions { appdir: self.appdir.clone(), now: None, logger: Some(silent_logger()) };
        KnowledgeGraphRegistry::open(options).await.unwrap()
    }
    /// A graph file another server exported: these entries (all in one collection), under this lineage id (none: from before updates).
    async fn file_of(&self, name: &str, ids: &[&str], lineage_id: Option<&str>, source_lineage_id: Option<&str>) -> String {
        let elsewhere = self.elsewhere.path();
        let graph_dir = join(&[elsewhere, name]);
        put_entries(elsewhere, &graph_dir, ids, &[CONTRACTS]).await;
        let at = "2026-12-01T00:00:00.000Z";
        let contracts = json!({ "id": CONTRACTS, "name": "Contracts", "description": "", "color": "chart-1", "createdAt": at, "updatedAt": at });
        let collections = json::stringify(&json!({ "version": 1, "collections": [contracts] }));
        write_file(&knowledge_collections_path(elsewhere, Some(&graph_dir)), collections).await.unwrap();
        let path = join(&[elsewhere, &format!("{name}.orquester-graph.zip")]);
        write_graph_file(WriteGraphFileOptions {
            path: path.clone(),
            appdir: elsewhere.to_owned(),
            graph_dir,
            graph: WriteGraphFileGraph {
                name: "Legal".to_owned(),
                description: "Company legal documents.".to_owned(),
                subject: "Contracts.".to_owned(),
                prompts: KnowledgeGraphPrompts::Neutral,
                lineage_id: lineage_id.map(str::to_owned),
                source_lineage_id: source_lineage_id.map(str::to_owned),
            },
            concepts: 0,
            mykg_version: None,
            exclusive: Rc::new(|task| task),
            max_bytes: 10 * 1024 * 1024,
            now: Date::parse("2026-12-10T10:00:00.000Z"),
        })
        .await
        .unwrap();
        path
    }
    async fn record(&self, graph_id: &str) -> Value {
        read_json(&knowledge_graph_record_path(&knowledge_graph_dir(&self.appdir, graph_id)))
    }
    /// The graph the file became.
    async fn imported(&self, file: &str, offer_update: bool) -> KnowledgeGraphView {
        match self.knowledge.import_graph(file, offer_update).await.unwrap() {
            KnowledgeGraphImportResult::Imported(done) => done.graph,
            KnowledgeGraphImportResult::Offer(offer) => panic!("an update was offered: {offer:?}"),
        }
    }
    /// The update the file offers.
    async fn offer(&self, file: &str) -> KnowledgeGraphUpdatePreview {
        match self.knowledge.import_graph(file, true).await.unwrap() {
            KnowledgeGraphImportResult::Offer(offer) => offer.update,
            KnowledgeGraphImportResult::Imported(done) => panic!("imported as a graph: {done:?}"),
        }
    }
    /// The refusal of importing the file as a new graph: its message.
    async fn refused_import(&self, file: &str, offer_update: bool) -> String {
        let refused = self.knowledge.import_graph(file, offer_update).await;
        refusal(refused, KnowledgeErrorCode::GraphExists)
    }
    async fn refused_as_here(&self, file: &str, offer_update: bool, graph: &str) {
        let message = self.refused_import(file, offer_update).await;
        assert!(message.contains(&format!("in the graph \"{graph}\"")), "{message}");
    }
    async fn apply(&self, graph_id: &str, preview_id: &str, mode: KnowledgeGraphUpdateMode) -> Result<ApplyKnowledgeGraphUpdateResponse> {
        self.knowledge.apply_graph_update(graph_id, ApplyKnowledgeGraphUpdateRequest { preview_id: preview_id.to_owned(), mode }).await
    }
    /// The unpacked files in the graphs' directory.
    async fn scratch(&self) -> Vec<String> {
        let mut names = readdir(&knowledge_graphs_dir(&self.appdir)).await.unwrap();
        names.retain(|name| name.starts_with(".transfer-"));
        names
    }
    async fn close(self) {
        self.h.close().await;
    }
}

/// The error's message, which is a [`KnowledgeError`] of this code.
#[track_caller]
fn refusal<T: std::fmt::Debug>(result: Result<T>, code: KnowledgeErrorCode) -> String {
    let error = result.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap_or_else(|| panic!("{error:?}"));
    assert_eq!(error.code, code, "{}", error.message);
    error.message.clone()
}

fn is_lineage_id(value: &str) -> bool {
    re!(r"^kl_[a-z2-7]{16}$").test(value)
}

use KnowledgeGraphUpdateMode::{KeepOwn, Mirror};

/// an export gives the graph a lineage id once and every later file carries the same one; its own file is never an update of it
#[rt::test]
async fn an_export_gives_the_graph_a_lineage_id_once() {
    let h = Setup::new();
    h.registry().await;
    put_entries(&h.appdir, &knowledge_graph_plugin_dir(&h.appdir), &[A], &[]).await;
    h.start().await;

    let first = h.knowledge.export_graph(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap();
    let lineage_id = peek_graph_file(&first.path).await.unwrap().lineage_id.unwrap();
    assert!(is_lineage_id(&lineage_id), "{lineage_id}");
    assert_eq!(h.record(KNOWLEDGE_ROOT_GRAPH_ID).await["lineageId"], lineage_id, "kept in the graph's record");
    let second = h.knowledge.export_graph(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap();
    assert_eq!(peek_graph_file(&second.path).await.unwrap().lineage_id, Some(lineage_id));

    // Imported back where it came from, it is refused as today, even by a client that can show an update.
    h.refused_as_here(&second.path, true, "Main").await;
    (first.discard)().await.unwrap();
    (second.discard)().await.unwrap();
    h.close().await;
}

/// an import records the copy's source lineage and a lineage of its own, and a baseline of exactly what it received
#[rt::test]
async fn an_import_records_the_copys_lineages_and_a_baseline() {
    let h = Setup::new();
    h.start().await;
    let copy = h.imported(&h.file_of("legal", &[A, B], Some(SOURCE), None).await, false).await;
    let record = h.record(&copy.info.id).await;
    assert_eq!((&record["imported"], &record["sourceLineageId"]), (&json!(true), &json!(SOURCE)));
    let own = record["lineageId"].as_str().unwrap();
    assert!(is_lineage_id(own), "{own}");
    assert_ne!(own, SOURCE);

    let copy_dir = knowledge_graph_dir(&h.appdir, &copy.info.id);
    let baseline = read_graph_baseline(&copy_dir).await.unwrap();
    let collections = read_json(&knowledge_collections_path(&h.appdir, Some(&copy_dir)))["collections"].clone();
    let contracts = collections.as_array().unwrap().iter().find(|collection| collection["name"] == "Contracts").unwrap()["id"].as_str().unwrap();
    assert_eq!(
        baseline.collections,
        IndexMap::from([(CONTRACTS.to_owned(), contracts.to_owned())]),
        "the source's collection id → the copy's"
    );
    let expected = baseline_of(BaselineOfOptions {
        appdir: h.appdir.clone(),
        graph_dir: copy_dir,
        file_entry_ids: IndexSet::from([A.to_owned(), B.to_owned()]),
        collections: baseline.collections.clone(),
        source_lineage_id: Some(SOURCE.to_owned()),
        exported_at: Some("2026-12-10T10:00:00.000Z".to_owned()),
        received_at: Date::parse(&baseline.received_at),
    });
    assert_eq!(baseline, expected.await.unwrap());
    let mut entries: Vec<&str> = baseline.entries.keys().map(String::as_str).collect();
    entries.sort();
    assert_eq!(entries, [A, B]);

    // A file from before updates: a copy that names no source.
    let old = h.imported(&h.file_of("notes", &[C], None, None).await, false).await;
    let record = h.record(&old.info.id).await;
    assert_eq!((&record["imported"], record.get("sourceLineageId")), (&json!(true), None));
    assert_eq!(read_graph_baseline(&knowledge_graph_dir(&h.appdir, &old.info.id)).await.unwrap().source_lineage_id, None);
    h.close().await;
}

/// a file is the update of a copy of its lineage only: another graph's file never matches the copy, and one holding the copy's documents is refused
#[rt::test]
async fn a_file_is_the_update_of_a_copy_of_its_lineage_only() {
    let h = Setup::new();
    h.start().await;
    let copy = h.imported(&h.file_of("legal", &[A, B], Some(SOURCE), None).await, false).await;

    // A client that cannot show an update is refused as today.
    h.refused_as_here(&h.file_of("legal-again", &[A, B], Some(SOURCE), None).await, false, &copy.info.name).await;
    // Another server's graph (another lineage) with documents of its own is a new graph, not an update of the copy.
    let other = h.imported(&h.file_of("other", &[C], Some(OTHER), None).await, true).await;
    assert_ne!(other.info.id, copy.info.id);
    // A file of another lineage holding the copy's documents (a copy of a copy, sent by someone else) is refused, never offered.
    h.refused_as_here(&h.file_of("copy-of-copy", &[A], Some("kl_cccccccccccccccc"), None).await, true, &copy.info.name).await;
    // The copy exported here and imported back: the copy's own lineage, not its source's.
    let own = h.knowledge.export_graph(&copy.info.id).await.unwrap();
    h.refused_as_here(&own.path, true, &copy.info.name).await;
    (own.discard)().await.unwrap();
    let here: Vec<String> = h.knowledge.graphs().into_iter().map(|entry| entry.info.name).collect();
    assert_eq!(here, ["Main".to_owned(), copy.info.name, other.info.name], "no refusal made or changed a graph");
    h.close().await;
}

/// a graph made here, or two graphs a file could update, refuse the file; an import from before updates counts as a copy
#[rt::test]
async fn a_graph_made_here_or_two_candidates_refuse_the_file() {
    let h = Setup::new();
    let registry = h.registry().await;
    let create = async |name: &str| registry.create(CreateKnowledgeGraphRequest { name: name.to_owned(), ..Default::default() }).await.unwrap();
    let made = create("Made here").await;
    put_entries(&h.appdir, &made.dir, &[A], &[]).await;
    // Two imports from before this feature (their records name their prompts and nothing more), each with documents of one file.
    for (name, id) in [("Old copy 1", B), ("Old copy 2", C)] {
        let entry = create(name).await;
        patch_record(&entry.dir, json!({ "prompts": "neutral" })).await;
        put_entries(&h.appdir, &entry.dir, &[id], &[]).await;
    }
    // Two graphs naming one source (a copy's directory copied by hand).
    for name in ["Twin 1", "Twin 2"] {
        let entry = create(name).await;
        patch_record(&entry.dir, json!({ "prompts": "neutral", "imported": true, "sourceLineageId": OTHER })).await;
    }
    h.start().await;

    // The graph made here holds one of the file's documents: refused (the user's own export, or a copy sent back).
    h.refused_as_here(&h.file_of("made", &[A, B], Some(SOURCE), None).await, true, "Made here").await;
    // Both old copies could be the copy of this file; a file from before updates too.
    for (name, lineage_id) in [("old", Some(SOURCE)), ("old-no-lineage", None)] {
        let message = h.refused_import(&h.file_of(name, &[B, C], lineage_id, None).await, true).await;
        assert!(message.contains(r#"more than one graph here ("Old copy 1", "Old copy 2")"#), "{name}: {message}");
    }
    // Two graphs name the file's lineage, though neither holds its documents.
    let message = h.refused_import(&h.file_of("twins", &["ke_dddddddddddd"], Some(OTHER), None).await, true).await;
    assert!(message.contains(r#""Twin 1", "Twin 2""#), "{message}");
    assert_eq!(h.knowledge.graphs().len(), 6, "nothing was imported");
    h.close().await;
}

/// an update whose preview is not held is refused, and cancelling one that is gone is no error
#[rt::test]
async fn an_update_whose_preview_is_not_held_is_refused() {
    let h = Setup::new();
    h.start().await;
    let copy = h.imported(&h.file_of("legal", &[A], Some(SOURCE), None).await, false).await.info.id;
    let message = refusal(h.apply(&copy, GONE, KeepOwn).await, KnowledgeErrorCode::NotFound);
    assert_eq!(message, "This update is no longer available. Import the file again.");
    h.knowledge.cancel_graph_update(&copy, GONE).await.unwrap();
    let here: Vec<String> = h.knowledge.graphs().into_iter().map(|entry| entry.info.id).collect();
    assert_eq!(here, [KNOWLEDGE_ROOT_GRAPH_ID.to_owned(), copy]);
    h.close().await;
}

/// an update asked while the copy is being linked is refused and its preview kept; a newer preview replaces it, and a cancelled one is gone
#[rt::test]
async fn an_update_asked_while_the_copy_is_being_linked_is_refused_and_its_preview_kept() {
    let h = Setup::new();
    h.start().await;
    let copy = h.imported(&h.file_of("legal", &[A], Some(SOURCE), None).await, false).await.info.id;
    let newer = h.file_of("legal-2", &[A, B], Some(SOURCE), None).await;
    let first = h.offer(&newer).await;
    assert_eq!(h.scratch().await.len(), 1);
    // A newer preview of the same copy replaces the first, whose unpacked file goes.
    let preview = h.offer(&newer).await;
    assert_eq!(h.scratch().await.len(), 1);
    refusal(h.apply(&copy, &first.preview_id, KeepOwn).await, KnowledgeErrorCode::NotFound);

    // A linking run is recorded on the copy.
    let state_path = knowledge_state_path(&h.appdir, Some(&knowledge_graph_dir(&h.appdir, &copy)));
    let idle = read_file_to_string(&state_path).await.unwrap();
    let mut running = json::parse(&idle).unwrap();
    running["currentRun"] = json!({
        "id": "kr_1", "mode": "update", "startedAt": "2026-12-12T10:00:00.000Z", "session": null, "entryIds": [], "entryHashes": {},
        "tasks": 0, "tokensIn": 0, "tokensOut": 0, "pid": null, "pidStartTime": null,
    });
    write_file(&state_path, json::stringify(&running)).await.unwrap();
    refusal(h.apply(&copy, &preview.preview_id, KeepOwn).await, KnowledgeErrorCode::Busy);
    let listed = h.knowledge.list_graphs(None).await.unwrap().graphs;
    assert_eq!(listed.iter().find(|graph| graph.info.id == copy).unwrap().entries, 1, "the copy is as it was");
    // A state that cannot be read may record one too.
    rm(&state_path, RmOptions::default()).await.unwrap();
    mkdir(&state_path, MkdirOptions::default()).await.unwrap();
    let message = refusal(h.apply(&copy, &preview.preview_id, KeepOwn).await, KnowledgeErrorCode::Busy);
    assert!(message.contains("could not be read (EISDIR)"), "{message}");
    rm(&state_path, RmOptions::RECURSIVE_FORCE).await.unwrap();
    // Linking finished: the same preview is applied.
    write_file(&state_path, idle).await.unwrap();
    let done = h.apply(&copy, &preview.preview_id, KeepOwn).await.unwrap();
    assert_eq!((&done.graph.info.id, done.graph.entries), (&copy, 2));
    assert_eq!(done.applied, KnowledgeGraphUpdateApplied { added: 1, updated: 0, removed: 0, linking: 0 });
    assert!(h.scratch().await.is_empty(), "the unpacked file became the copy");

    // A cancelled preview is gone, its unpacked file too.
    let cancelled = h.offer(&newer).await;
    h.knowledge.cancel_graph_update(&copy, &cancelled.preview_id).await.unwrap();
    assert!(h.scratch().await.is_empty());
    refusal(h.apply(&copy, &cancelled.preview_id, Mirror).await, KnowledgeErrorCode::NotFound);
    h.close().await;
}

/// a copy's file sent back to a graph that is itself an import from before updates is refused, not offered as an update of it
#[rt::test]
async fn a_copys_file_sent_back_to_an_import_from_before_updates_is_refused() {
    let h = Setup::new();
    let registry = h.registry().await;
    // "Original" here is an import made before updates: it counts as a copy, with no source known.
    let original = registry.create(CreateKnowledgeGraphRequest { name: "Original".to_owned(), ..Default::default() }).await.unwrap();
    patch_record(&original.dir, json!({ "prompts": "neutral" })).await;
    put_entries(&h.appdir, &original.dir, &[A, B], &[]).await;
    h.start().await;
    // It is exported (it gets a lineage id), a partner imports it, and exports their copy back.
    let exported = h.knowledge.export_graph(&original.info.id).await.unwrap();
    let lineage = peek_graph_file(&exported.path).await.unwrap().lineage_id.unwrap();
    (exported.discard)().await.unwrap();
    let sent_back = h.file_of("partner-copy", &[A, B], Some(OTHER), Some(&lineage)).await;
    h.refused_as_here(&sent_back, true, "Original").await;
    // The same documents from an original's file (no source of its own) are still an update of it.
    let update = h.offer(&h.file_of("original-again", &[A, B], Some(OTHER), None).await).await;
    assert_eq!(update.graph.info.id, original.info.id);
    h.knowledge.cancel_graph_update(&original.info.id, &update.preview_id).await.unwrap();
    h.close().await;
}

/// an update is never built from an unpacked file that went away, and a copy holding what this build cannot read is not offered one
#[rt::test]
async fn an_update_is_never_built_from_an_unpacked_file_that_went_away() {
    let h = Setup::new();
    h.start().await;
    let copy = h.imported(&h.file_of("legal", &[A, B], Some(SOURCE), None).await, false).await.info.id;
    let entries = knowledge_entries_dir(&h.appdir, Some(&knowledge_graph_dir(&h.appdir, &copy)));
    let newer = h.file_of("legal-2", &[A, B, C], Some(SOURCE), None).await;
    let update = h.offer(&newer).await;
    // The unpacked file loses its documents (what a drop racing with the update would do).
    let unpacked = h.scratch().await.remove(0);
    let graphs = knowledge_graphs_dir(&h.appdir);
    rm(&join(&[&graphs, &unpacked, "entries"]), RmOptions::new().recursive(true).force(true)).await.unwrap();
    refusal(h.apply(&copy, &update.preview_id, Mirror).await, KnowledgeErrorCode::NotFound);
    assert_eq!(names(&entries).await, [format!("{A}.md"), format!("{B}.md")], "the copy is as it was");

    // A document of the copy that this build cannot read.
    write_file(&join(&[&entries, "ke_zzzzzzzzzzzz.md"]), "---\nid: ke_zzzzzzzzzzzz\nlinkState: [newer]\n---\n").await.unwrap();
    let message = refusal(h.knowledge.import_graph(&newer, true).await, KnowledgeErrorCode::Invalid);
    assert!(message.contains("cannot read"), "{message}");
    let mut left = names(&graphs).await;
    left.retain(|name| name.starts_with('.'));
    assert!(left.is_empty(), "nothing left unpacked: {left:?}");
    h.close().await;
}
