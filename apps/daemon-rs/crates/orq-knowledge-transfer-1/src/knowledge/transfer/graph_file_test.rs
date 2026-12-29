//! Port of apps/daemon/src/knowledge/transfer/graph-file.test.ts
use super::{
    PeekedGraphFile, UnpackGraphFileOptions, UnpackedGraphCounts, UnpackedGraphFile, UnpackedGraphRecord, WriteGraphFileGraph, WriteGraphFileOptions,
    peek_graph_file, unpack_graph_file, write_graph_file,
};
use crate::knowledge::store::entry_file::parse_entry_file;
use crate::knowledge::transfer::zip_writer::{ZipFileWriter, ZipFileWriterOptions};
use futures::StreamExt;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    KNOWLEDGE_GRAPH_DESCRIPTION_MAX, KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_GRAPH_SUBJECT_MAX, KnowledgeEntrySource, KnowledgeErrorCode,
    KnowledgeGraphPrompts, KnowledgeLinkState, KnowledgeSavedBy,
};
use orq_config_3::config_pkg::{
    KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE, KnowledgeLinkingStateRecord, empty_knowledge_linking_state, knowledge_graph_dir, knowledge_state_path,
    parse_knowledge_collections_config, parse_knowledge_linking_state, serialize_knowledge_linking_state,
};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeError;
use rt::date::Date;
use rt::fs::{self, RmOptions, read_file_to_string, readdir, rm, stat, write_file};
use rt::json::{self, Value};
use rt::path::join;
use rt::testing::{TempDir, read_json, temp_dir, write as put};
use rt::{Regex, Result, re};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;
use zip_js::ReadStreamOptions;

const SESSION: &str = "2026-10-27T03-33-47";
const ENTRY_A: &str = "ke_aaaaaaaaaaaa";
const ENTRY_B: &str = "ke_bbbbbbbbbbbb";
const COLLECTION: &str = "kc_aaaaaaaaaa";
const CHAT: &str = "chat-7f3a2c";
const NOW: &str = "2026-12-03T10:00:00.000Z";
const BY_USER: &str = "savedFrom:\n  by: user";
const MARKER: &str = KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE;

fn entry_text(id: &str, saved_from: &str, link_state: &str) -> String {
    let hash = "ab".repeat(32);
    format!(
        "---\nid: {id}\ntitle: Supplier agreement\nkind: contract\nauthor: null\nhandle: null\nurl: null\npostedAt: null\n\
         savedAt: 2026-11-01T08:00:00.000Z\nupdatedAt: 2026-11-01T08:00:00.000Z\n{saved_from}\ncollections:\n  - {COLLECTION}\n\
         contentHash: {hash}\nlinkState: {link_state}\nlinkContext: 2\n---\nThe supplier shall deliver the service.\n"
    )
}

async fn read(path: impl AsRef<str>) -> String {
    read_file_to_string(path.as_ref()).await.unwrap()
}

struct Source {
    root: TempDir,
    appdir: String,
    graph_dir: String,
}

/// The source's linking state, all of it.
fn full_state(graph_dir: &str) -> KnowledgeLinkingStateRecord {
    let value = json!({
        "version": 1,
        "session": SESSION,
        "pendingEntryIds": [ENTRY_B, "ke_gonegonegone"],
        "pendingSince": "2026-12-01T00:00:00.000Z",
        "rebuildRequested": true,
        "resumeSession": "2026-11-30T00-00-00",
        "schema": { "entriesAtChange": 2, "changedSince": 1 },
        "currentRun": null,
        "pause": { "reason": "error", "message": format!("myKG failed in {graph_dir}"), "resumesAt": "2026-12-03T11:00:00.000Z" },
        "recentRuns": [{ "id": "kr_1", "mode": "full", "startedAt": NOW, "durationMs": 5, "outcome": "failed" }],
        "workers": [{ "sessionId": CHAT, "accountId": "acct-9", "runId": "kr_1", "state": "done", "startedAt": NOW }],
        "tokens": { "total": { "in": 145_000_000, "out": 6_000_000 }, "byDay": { "2026-12-01": { "in": 5, "out": 6 } } },
        "lastError": { "message": format!("myKG failed in {graph_dir}"), "at": NOW },
        "relink": relink()
    });
    parse_knowledge_linking_state(&value).unwrap()
}
fn relink() -> Value {
    json!({
        "done": 1, "gapQueue": [ENTRY_A], "gapPairs": { format!("{ENTRY_A} {ENTRY_B}"): "h1 h2" }, "prepared": [],
        "attempts": { ENTRY_A: { "version": 2, "contentHash": "ab".repeat(32), "failures": 0 } }
    })
}

/// A linked graph as its server keeps it: a finished concept graph, and everything of that server around it.
async fn source_graph(change: impl FnOnce(&mut KnowledgeLinkingStateRecord)) -> Source {
    let root = temp_dir("kg-file-");
    let appdir = root.join("source-appdir");
    let graph_dir = knowledge_graph_dir(&appdir, "kg_aaaaaaaaaa");
    let at = |parts: &str| join(&[&graph_dir, parts]);
    put(&at("graph.json"), r#"{"version":1,"id":"kg_aaaaaaaaaa","name":"Legal","globalChats":true}"#);
    let agent = format!("savedFrom:\n  by: agent\n  sessionId: {CHAT}\n  account: acct-9");
    put(&at(&format!("entries/{ENTRY_A}.md")), entry_text(ENTRY_A, &agent, "linked"));
    put(&at(&format!("entries/{ENTRY_B}.md")), entry_text(ENTRY_B, BY_USER, "linked"));
    let collection = json!({ "id": COLLECTION, "name": "Contracts", "description": "", "color": "chart-1", "createdAt": NOW, "updatedAt": NOW });
    put(&at("collections.json"), json::stringify(&json!({ "version": 1, "collections": [collection] })));
    for name in ["concept-merges.json", "pair-checks.json", "cluster-labels.json", "concept-summaries.json", "concept-families.json"] {
        put(&at(name), json::stringify(&json!({ "version": 1, "name": name })));
    }
    let session = |file: &str| at(&format!("mykg/mykg_sessions/{SESSION}/{file}"));
    let manifest = json::stringify(&json!({ format!("{ENTRY_A}.md"): { "sha256": "x" } }));
    let input = at("mykg/input");
    put(&session("output/nodes.jsonl"), "{\"id\":\"party-acme\"}\n");
    put(&session("output/edges.jsonl"), "");
    put(&session("intermediate/file_manifest.json"), &manifest);
    put(&session("intermediate/agent_outbox/t1.answer.json"), r#"{"task_id":"t1","answer":"{}"}"#);
    let folders = json!({ "original_input_dir": input, "folders": [{ "path": input, "mirror_prefix": "" }] });
    put(&session("intermediate/raw_input_folder.json"), json::stringify(&folders));
    put(&session("intermediate/working_directory.json"), json::stringify(&json!({ "working_directory": at("mykg") })));
    put(&session("run.log"), format!("Command: mykg extract-graph {input}\n"));
    put(&session("orquester-committed-manifest.json"), &manifest);
    // A session an interrupted rebuild left, and what never belongs to a copy.
    put(&at("mykg/mykg_sessions/2026-11-30T00-00-00/intermediate/pipeline_state.json"), "{}");
    put(&at(&format!("mykg/input/{ENTRY_A}.md")), "# Supplier agreement\n");
    put(&at("mykg/mykg_config.yaml"), "profile: x\n");
    put(&at("index/vectors.json"), "{}");
    put(&at("pair-checks/agent_inbox/p1.task.json"), "{}");
    let mut state = full_state(&graph_dir);
    change(&mut state);
    put(&knowledge_state_path(&appdir, Some(&graph_dir)), serialize_knowledge_linking_state(&state, None));
    Source { root, appdir, graph_dir }
}

async fn export(source: &Source, name: &str, lineage_id: Option<&str>) -> Result<String> {
    let path = source.root.join(name);
    let options = WriteGraphFileOptions {
        path: path.clone(),
        appdir: source.appdir.clone(),
        graph_dir: source.graph_dir.clone(),
        graph: WriteGraphFileGraph {
            name: "Legal".into(),
            description: "Company legal documents.".into(),
            subject: "Contracts of my company.".into(),
            prompts: KnowledgeGraphPrompts::Neutral,
            lineage_id: lineage_id.map(str::to_owned),
            source_lineage_id: None,
        },
        concepts: 1,
        mykg_version: Some("0.4.10".into()),
        exclusive: Rc::new(|task| task),
        max_bytes: 50 * 1024 * 1024,
        now: Date::parse(NOW),
    };
    write_graph_file(options).await.map(|_| path)
}
async fn exported(source: &Source) -> String {
    export(source, "legal.zip", None).await.unwrap()
}

type Files = IndexMap<String, String>;

async fn unzip(path: &str) -> Files {
    let zip = zip_js::open(path, zip_js::Options::default()).await.unwrap();
    let mut files = Files::new();
    let mut entries = zip.each_entry().unwrap();
    while let Some(entry) = entries.next().await.unwrap() {
        let mut content = Vec::new();
        let mut stream = zip.open_read_stream(&entry, ReadStreamOptions::default()).await.unwrap();
        while let Some(chunk) = stream.next().await {
            content.extend_from_slice(&chunk.unwrap());
        }
        files.insert(entry.file_name.clone(), String::from_utf8(content).unwrap());
    }
    files
}
async fn zip_of(path: String, files: &Files) -> String {
    let zip = ZipFileWriter::create(&path, ZipFileWriterOptions { max_bytes: 10 * 1024 * 1024, when: None }).await.unwrap();
    for (name, content) in files {
        zip.add(name, content.as_bytes()).await.unwrap();
    }
    zip.finish().await.unwrap();
    path
}
fn with(files: &Files, changed: &[(&str, &str)]) -> Files {
    let mut files = files.clone();
    files.extend(changed.iter().map(|(name, content)| ((*name).to_owned(), (*content).to_owned())));
    files
}
fn without(files: &Files, name: &str) -> Files {
    files.iter().filter(|(key, _)| *key != name).map(|(key, content)| (key.clone(), content.clone())).collect()
}

/// Every file under `dir`, as paths in it, sorted a directory at a time.
fn tree(dir: &str) -> rt::LocalBoxFuture<'_, Vec<String>> {
    Box::pin(async move {
        let mut out = Vec::new();
        let mut names = readdir(dir).await.unwrap();
        names.sort();
        for name in names {
            let path = join(&[dir, &name]);
            if stat(&path).await.unwrap().is_directory() {
                out.extend(tree(&path).await.iter().map(|child| format!("{name}/{child}")));
            } else {
                out.push(name);
            }
        }
        out
    })
}

fn unpacking(file: &str, dir: &str) -> UnpackGraphFileOptions {
    UnpackGraphFileOptions { file: file.to_owned(), dir: dir.to_owned(), now: Date::parse(NOW), id_taken: None, collection_id_for: None, logger: None }
}
async fn unpack(file: &str, dir: &str) -> UnpackedGraphFile {
    unpack_graph_file(unpacking(file, dir)).await.unwrap()
}
async fn unpacked_state(dir: &str) -> KnowledgeLinkingStateRecord {
    parse_knowledge_linking_state(&read_json(&join(&[dir, "state.json"]))).unwrap()
}

#[track_caller]
fn refusal<T: std::fmt::Debug>(result: Result<T>, says: &Regex, name: &str) {
    let error = result.expect_err(name);
    let error = error.downcast_ref::<KnowledgeError>().unwrap_or_else(|| panic!("{name}: {error}"));
    assert_eq!(error.code, KnowledgeErrorCode::Invalid, "{name}");
    assert!(says.test(&error.message), "{name}: {}", error.message);
}

fn session_file(file: &str) -> String {
    format!("mykg/mykg_sessions/{SESSION}/{file}")
}
/// The files a copy of the source holds, sorted.
fn graph_files() -> Vec<String> {
    let names = ["cluster-labels.json", "collections.json", "concept-families.json", "concept-merges.json", "concept-summaries.json"];
    let mut files: Vec<String> = names.map(str::to_owned).into();
    files.extend([format!("entries/{ENTRY_A}.md"), format!("entries/{ENTRY_B}.md")]);
    files.extend(
        ["intermediate/agent_outbox/t1.answer.json", "intermediate/file_manifest.json", "orquester-committed-manifest.json", "output/edges.jsonl", "output/nodes.jsonl"]
            .map(session_file),
    );
    files.extend(["pair-checks.json".to_owned(), "state.json".to_owned()]);
    files
}

/// "a graph's file holds the graph and nothing of its server: no chat, run, worker, token, path, index or other session"
#[rt::test]
async fn a_graphs_file_holds_the_graph_and_nothing_of_its_server() {
    let source = source_graph(|_| ()).await;
    let files = unzip(&exported(&source).await).await;
    let mut names: Vec<&String> = files.keys().collect();
    names.sort();
    let mut expected = graph_files();
    expected.push(MARKER.to_owned());
    expected.sort();
    assert_eq!(names, expected.iter().collect::<Vec<_>>());
    for (name, content) in &files {
        assert!(!content.contains(&source.appdir), "{name} names the server's directory");
        assert!(!content.contains(CHAT) && !content.contains("acct-9"), "{name} names a chat or an account");
    }
    // The entry is the same entry, saved "by an agent" still, its linking context kept.
    let entry = parse_entry_file(&files[&format!("entries/{ENTRY_A}.md")], ENTRY_A).unwrap();
    assert_eq!(entry.meta.saved_from, KnowledgeEntrySource { by: KnowledgeSavedBy::Agent, session_id: None });
    assert!(!entry.extra.contains_key("savedFrom"));
    assert_eq!(entry.meta.title, "Supplier agreement");
    assert_eq!(entry.meta.collections, [COLLECTION]);
    assert_eq!(entry.meta.link_state, KnowledgeLinkState::Linked);
    assert_eq!(entry.extra["linkContext"].as_i64(), Some(2));
    assert_eq!(entry.body, "The supplier shall deliver the service.\n");
    // The state: where the concept graph is and what still waits; never what would make the copy link again from zero.
    let state = parse_knowledge_linking_state(&json::parse(&files["state.json"]).unwrap()).unwrap();
    let mut expected = empty_knowledge_linking_state();
    expected.session = Some(SESSION.into());
    expected.pending_entry_ids = vec![ENTRY_B.into(), "ke_gonegonegone".into()];
    expected.pending_since = Some("2026-12-01T00:00:00.000Z".into());
    expected.schema.entries_at_change = 2;
    expected.schema.changed_since = 1;
    expected.relink = json::from_value(relink()).unwrap();
    assert_eq!(state, expected);
    let marker = json::parse(&files[MARKER]).unwrap();
    assert_eq!(
        marker,
        json!({
            "format": "orquester-knowledge-graph",
            "version": 1,
            "exportedAt": NOW,
            "graph": { "name": "Legal", "description": "Company legal documents.", "subject": "Contracts of my company.", "prompts": "neutral" },
            "counts": { "entries": 2, "collections": 1, "concepts": 1 },
            "mykg": { "version": "0.4.10", "session": SESSION }
        })
    );
}

/// "a graph with a linking run recorded is not exported; one whose concept graph was never finished exports its documents only"
#[rt::test]
async fn a_graph_with_a_linking_run_recorded_is_not_exported_one_never_finished_exports_its_documents_only() {
    let run = json!({
        "id": "kr_2", "mode": "update", "startedAt": NOW, "session": SESSION, "entryIds": [ENTRY_B], "entryHashes": {}, "tasks": 0, "tokensIn": 0,
        "tokensOut": 0, "pid": null, "pidStartTime": null
    });
    let busy = source_graph(|state| state.current_run = Some(json::from_value(run).unwrap())).await;
    let error = export(&busy, "legal.zip", None).await.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap();
    assert_eq!(error.code, KnowledgeErrorCode::Busy);
    assert!(error.message.contains("once linking has finished"));
    assert!(!fs::exists(&busy.root.join("legal.zip")).await, "no half-written file is left");

    let unlinked = source_graph(|state| {
        state.session = None;
        state.pending_entry_ids = vec![ENTRY_B.into()];
    })
    .await;
    // As a rebuild that failed before any concept graph was finished left it.
    put(&join(&[&unlinked.graph_dir, &format!("entries/{ENTRY_A}.md")]), entry_text(ENTRY_A, BY_USER, "failed"));
    let file = exported(&unlinked).await;
    let files = unzip(&file).await;
    assert!(!files.keys().any(|name| name.starts_with("mykg/")), "an unfinished session is not a concept graph");
    assert_eq!(parse_knowledge_linking_state(&json::parse(&files["state.json"]).unwrap()).unwrap().session, None);
    let marker = json::parse(&files[MARKER]).unwrap();
    assert_eq!(marker["counts"], json!({ "entries": 2, "collections": 1, "concepts": 0 }));
    assert_eq!(marker["mykg"], json!({ "version": null, "session": null }));
    // Imported, every document waits to be linked there.
    let dir = unlinked.root.join("unpacked");
    assert_eq!(unpack(&file, &dir).await.counts.concepts, 0);
    let state = unpacked_state(&dir).await;
    assert_eq!(state.session, None);
    assert_eq!(state.pending_entry_ids, [ENTRY_A, ENTRY_B]);
    assert_eq!(state.pending_since.as_deref(), Some("2026-12-01T00:00:00.000Z"));
    for id in [ENTRY_A, ENTRY_B] {
        let entry = parse_entry_file(&read(join(&[&dir, &format!("entries/{id}.md")])).await, id).unwrap();
        assert_eq!(entry.meta.link_state, KnowledgeLinkState::Pending, "{id}");
    }
}

#[rt::test]
async fn a_graph_whose_entries_cannot_be_listed_is_not_exported() {
    let source = source_graph(|_| ()).await;
    let entries = join(&[&source.graph_dir, "entries"]);
    rm(&entries, RmOptions::RECURSIVE_FORCE).await.unwrap();
    write_file(&entries, "not a directory").await.unwrap();
    assert_eq!(export(&source, "legal.zip", None).await.unwrap_err().code(), Some("ENOTDIR"));
    assert!(!fs::exists(&source.root.join("legal.zip")).await, "no file without its documents is left");
}

#[rt::test]
async fn a_graph_that_passes_what_an_import_accepts_is_not_exported() {
    let source = source_graph(|_| ()).await;
    let path = source.root.join("legal.zip");
    let graph = WriteGraphFileGraph {
        name: "Legal".into(),
        description: String::new(),
        subject: String::new(),
        prompts: KnowledgeGraphPrompts::Neutral,
        lineage_id: None,
        source_lineage_id: None,
    };
    let options = WriteGraphFileOptions {
        path: path.clone(),
        appdir: source.appdir.clone(),
        graph_dir: source.graph_dir.clone(),
        graph,
        concepts: 1,
        mykg_version: None,
        exclusive: Rc::new(|task| task),
        max_bytes: 700,
        now: Date::parse(NOW),
    };
    let error = write_graph_file(options).await.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap();
    assert_eq!(error.code, KnowledgeErrorCode::TooLarge);
    assert_eq!(error.message, "This graph's file would be larger than 0 MB, the most an import accepts.");
    assert!(!fs::exists(&path).await);
}

/// "a graph file unpacks into a graph directory ready for its record: the same documents and concept graph, private files, nothing that
/// ties it to another server"
#[rt::test]
async fn a_graph_file_unpacks_into_a_graph_directory_ready_for_its_record() {
    let source = source_graph(|_| ()).await;
    let file = exported(&source).await;
    let dir = source.root.join("unpacked");
    let at = |parts: &str| join(&[&dir, parts]);
    let mut unpacked = unpack(&file, &dir).await;
    let collections = std::mem::take(&mut unpacked.collections);
    let expected = UnpackedGraphFile {
        graph: UnpackedGraphRecord {
            name: "Legal".into(),
            description: "Company legal documents.".into(),
            subject: "Contracts of my company.".into(),
            prompts: KnowledgeGraphPrompts::Neutral,
        },
        entry_ids: vec![ENTRY_A.into(), ENTRY_B.into()],
        counts: UnpackedGraphCounts { entries: 2, collections: 1, concepts: 1 },
        lineage_id: None,
        source_lineage_id: None,
        exported_at: Some(NOW.into()),
        collections: vec![],
    };
    assert_eq!(unpacked, expected);
    let [renamed] = &collections[..] else { panic!("{collections:?}") };
    assert_eq!((renamed.source_id.as_str(), renamed.name.as_str()), (COLLECTION, "Contracts"));
    assert_ne!(renamed.id, COLLECTION);
    assert_eq!(tree(&dir).await, graph_files());
    assert_eq!(read(at(&session_file("output/nodes.jsonl"))).await, "{\"id\":\"party-acme\"}\n");
    assert_eq!(stat(&at(&format!("entries/{ENTRY_A}.md"))).await.unwrap().mode & 0o777, 0o600);
    assert_eq!(stat(&at(&session_file("output"))).await.unwrap().mode & 0o777, 0o700);
    // An entry the file says waits but does not hold is dropped from what waits.
    let state = unpacked_state(&dir).await;
    assert_eq!(state.session.as_deref(), Some(SESSION));
    assert_eq!(state.pending_entry_ids, [ENTRY_B]);
    assert!(!state.rebuild_requested);
    assert_eq!(state.current_run, None);
    // The collection is the same collection under a new id, and its entries name it by that id: no Agent Profile of this server that ticked
    // the old id selects anything of the new graph.
    let kept = parse_knowledge_collections_config(&read_json(&at("collections.json"))).unwrap().collections;
    let [collection] = &kept[..] else { panic!("{kept:?}") };
    assert_eq!((collection.name.as_str(), collection.color.as_str()), ("Contracts", "chart-1"));
    assert_eq!(collection.id, renamed.id);
    assert!(re!("^kc_[a-z0-9]{10}$").test(&collection.id));
    for id in [ENTRY_A, ENTRY_B] {
        assert_eq!(parse_entry_file(&read(at(&format!("entries/{id}.md"))).await, id).unwrap().meta.collections, [collection.id.clone()]);
    }
    // A new id that is in use on this server is not taken.
    let second = source.root.join("unpacked-again");
    let taken = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = taken.clone();
    let id_taken = move |id: &str| {
        let mut seen = seen.borrow_mut();
        let takes = seen.len() < 3;
        if takes {
            seen.push(id.to_owned());
        }
        takes
    };
    unpack_graph_file(UnpackGraphFileOptions { id_taken: Some(Rc::new(id_taken)), ..unpacking(&file, &second) }).await.unwrap();
    let minted = parse_knowledge_collections_config(&read_json(&join(&[&second, "collections.json"]))).unwrap().collections[0].id.clone();
    assert_eq!(taken.borrow().len(), 3);
    assert!(!taken.borrow().contains(&minted));
}

/// "what waits to be linked is read from the entries themselves, and an entry marked failed that the concept graph holds arrives linked"
#[rt::test]
async fn what_waits_to_be_linked_is_read_from_the_entries_and_a_failed_entry_the_concept_graph_holds_arrives_linked() {
    let source = source_graph(|state| {
        state.pending_entry_ids.clear();
        state.pending_since = None;
    })
    .await;
    let files = unzip(&exported(&source).await).await;
    let saved = "ke_cccccccccccc"; // saved while the graph was being exported: in the file, not in its state
    let never = "ke_dddddddddddd"; // marked failed, and never in the concept graph
    let gave_up = "ke_eeeeeeeeeeee"; // myKG could not extract it
    let md = |id: &str| format!("entries/{id}.md");
    let manifest = json!({ format!("{ENTRY_A}.md"): {}, format!("{ENTRY_B}.md"): {}, format!("{gave_up}.md"): {} });
    let files = with(
        &files,
        &[
            // A rebuild that failed marked every entry failed; A is in the concept graph all the same.
            (&md(ENTRY_A), &entry_text(ENTRY_A, BY_USER, "failed")),
            (&md(saved), &entry_text(saved, BY_USER, "pending")),
            (&md(never), &entry_text(never, BY_USER, "failed")),
            (&md(gave_up), &entry_text(gave_up, BY_USER, "failed")),
            (&session_file("orquester-committed-manifest.json"), &json::stringify(&manifest)),
            (&session_file("intermediate/failed_chunks.json"), &json::stringify(&json!([{ "filename": format!("{gave_up}.md") }]))),
        ],
    );
    let file = zip_of(source.root.join("states.zip"), &files).await;
    let dir = source.root.join("unpacked");
    unpack(&file, &dir).await;
    use KnowledgeLinkState::{Failed, Linked, Pending};
    for (id, expected) in [(ENTRY_A, Linked), (ENTRY_B, Linked), (saved, Pending), (never, Pending), (gave_up, Failed)] {
        assert_eq!(parse_entry_file(&read(join(&[&dir, &md(id)])).await, id).unwrap().meta.link_state, expected, "{id}");
    }
    let state = unpacked_state(&dir).await;
    assert_eq!(state.pending_entry_ids, [saved, never]);
    assert_eq!(state.pending_since.as_deref(), Some(NOW));
    assert_eq!(state.session.as_deref(), Some(SESSION));
}

/// "a file made by hand cannot carry what an export leaves out: the saving chat, runs and tokens, the other server's input folder, or a
/// prompt set this build does not know"
#[rt::test]
async fn a_file_made_by_hand_cannot_carry_what_an_export_leaves_out() {
    let source = source_graph(|_| ()).await;
    let files = unzip(&exported(&source).await).await;
    let mut state = json::to_value(&empty_knowledge_linking_state());
    state["session"] = SESSION.into();
    state["rebuildRequested"] = true.into();
    state["resumeSession"] = "other".into();
    state["tokens"] = json!({ "total": { "in": 9, "out": 9 }, "byDay": {} });
    state["workers"] = json!([{ "sessionId": CHAT, "accountId": "a", "runId": "r", "state": "done", "startedAt": NOW }]);
    let mut marker = json::parse(&files[MARKER]).unwrap();
    marker["graph"] = json!({ "name": "  kg_abcdefghij ", "description": "x".repeat(500), "subject": "s", "prompts": "something-else" });
    let agent = format!("savedFrom:\n  by: agent\n  sessionId: {CHAT}");
    let files = with(
        &files,
        &[
            (MARKER, &json::stringify(&marker)),
            (&format!("entries/{ENTRY_A}.md"), &entry_text(ENTRY_A, &agent, "linked")),
            ("state.json", &json::stringify(&state)),
            (&session_file("intermediate/raw_input_folder.json"), r#"{"original_input_dir":"/srv/other/mykg/input"}"#),
            (&session_file("intermediate/working_directory.json"), r#"{"working_directory":"/srv/other/mykg"}"#),
            (&session_file("run.log"), "Command: mykg extract-graph /srv/other/mykg/input\n"),
        ],
    );
    let file = zip_of(source.root.join("handmade.zip"), &files).await;
    let dir = source.root.join("unpacked");
    let graph = unpack(&file, &dir).await.graph;
    assert_eq!(
        graph,
        UnpackedGraphRecord { name: "Imported graph".into(), description: "x".repeat(200), subject: "s".into(), prompts: KnowledgeGraphPrompts::Neutral }
    );
    for name in tree(&dir).await {
        let content = read(join(&[&dir, &name])).await;
        assert!(!content.contains(CHAT) && !content.contains("/srv/other"), "{name}");
    }
    let state = unpacked_state(&dir).await;
    assert!(!state.rebuild_requested);
    assert_eq!(state.resume_session, None);
    assert_eq!((state.tokens.total.in_, state.tokens.total.out), (0, 0));
    assert!(state.workers.is_empty());
}

/// a graph's name, description and subject cut to this build's limits do not end in half an emoji
#[rt::test]
async fn a_graphs_fields_cut_to_the_limits_do_not_end_in_half_an_emoji() {
    let source = source_graph(|_| ()).await;
    let files = unzip(&exported(&source).await).await;
    let cut = |max: usize| "x".repeat(max - 1);
    let long = |max: usize| format!("{}\u{1F600} and more", cut(max));
    let (name, description, subject) = (KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_GRAPH_DESCRIPTION_MAX, KNOWLEDGE_GRAPH_SUBJECT_MAX);
    let mut marker = json::parse(&files[MARKER]).unwrap();
    marker["graph"] = json!({ "name": long(name), "description": long(description), "subject": long(subject), "prompts": "neutral" });
    let file = zip_of(source.root.join("long.zip"), &with(&files, &[(MARKER, &json::stringify(&marker))])).await;
    let graph = unpack(&file, &source.root.join("unpacked")).await.graph;
    assert_eq!(
        graph,
        UnpackedGraphRecord { name: cut(name), description: cut(description), subject: cut(subject), prompts: KnowledgeGraphPrompts::Neutral }
    );
}

#[rt::test]
async fn anything_that_is_not_a_graph_file_this_build_reads_refuses_the_whole_file_and_leaves_nothing_unpacked() {
    let source = source_graph(|_| ()).await;
    let files = unzip(&exported(&source).await).await;
    let mut later = json::parse(&files[MARKER]).unwrap();
    later["version"] = 2.into();
    let empty = json::to_value(&empty_knowledge_linking_state());
    let mut newer = empty.clone();
    newer["version"] = 2.into();
    let entry_a = format!("entries/{ENTRY_A}.md");
    let profile = r#"{"format":"orquester-session-profile","version":1}"#;
    let cases: Vec<(&str, Files, &Regex)> = vec![
        ("no marker", without(&files, MARKER), re!("not a graph exported from Orquester")),
        ("an Agent Profile export", with(&files, &[(MARKER, profile)]), re!("not a graph exported from Orquester")),
        ("a later format", with(&files, &[(MARKER, &json::stringify(&later))]), re!(r"newer Orquester made it\. Update this Orquester")),
        ("a foreign top-level file", with(&files, &[("graph.json", "{}")]), re!(r#""graph\.json", which is not part of a graph file"#)),
        ("a file among the entries that is no entry", with(&files, &[("entries/notes.txt", "x")]), re!(r#""entries/notes\.txt" is not an entry"#)),
        ("an entry that does not read", with(&files, &[(&entry_a, "no frontmatter here")]), re!("the entry ke_aaaaaaaaaaaa does not read")),
        ("an entry under another id", with(&files, &[("entries/ke_cccccccccccc.md", &files[&entry_a])]), re!("the entry ke_cccccccccccc does not read")),
        ("collections that do not parse", with(&files, &[("collections.json", "{")]), re!(r"collections\.json does not read")),
        ("a derived file that does not parse", with(&files, &[("concept-merges.json", "nope")]), re!(r"concept-merges\.json does not read")),
        ("a newer Orquester's state", with(&files, &[("state.json", &json::stringify(&newer))]), re!("newer Orquester made it")),
        ("a concept graph without its nodes", without(&files, &session_file("output/nodes.jsonl")), re!("concept graph is incomplete")),
        (
            "a second session",
            with(&files, &[("mykg/mykg_sessions/other/output/nodes.jsonl", "")]),
            re!("a concept graph its linking state does not name"),
        ),
        (
            "something else beside the concept graph",
            with(&files, &[("mykg/mykg_config.yaml", "x")]),
            re!(r#""mykg" holds more than the concept graph"#),
        ),
        (
            "a concept graph the state does not name",
            with(&files, &[("state.json", &json::stringify(&empty))]),
            re!("a concept graph its linking state does not name"),
        ),
    ];
    for (index, (name, files, says)) in cases.into_iter().enumerate() {
        let dir = source.root.join(&format!("refused-{index}"));
        let file = zip_of(source.root.join(&format!("refused-{index}.zip")), &files).await;
        refusal(unpack_graph_file(unpacking(&file, &dir)).await, says, name);
        assert!(!fs::exists(&dir).await, "{name}: nothing is left unpacked");
    }
    let not_zip = source.root.write("notes.zip", "these are my notes");
    let unpacked = unpack_graph_file(unpacking(&not_zip, &source.root.join("refused-notzip"))).await;
    refusal(unpacked, re!("not a readable zip file"), "not a zip");
}

/// "a graph file is peeked at without unpacking it: its lineage id and entry ids, or nothing for what is not a graph file"
#[rt::test]
async fn a_graph_file_is_peeked_at_without_unpacking_it() {
    let source = source_graph(|_| ()).await;
    let lineage_id = "kl_aaaaaaaaaaaaaaaa";
    let peeked = |lineage_id: Option<&str>| PeekedGraphFile {
        lineage_id: lineage_id.map(str::to_owned),
        source_lineage_id: None,
        entry_ids: vec![ENTRY_A.into(), ENTRY_B.into()],
    };
    let legal = export(&source, "legal.zip", Some(lineage_id)).await.unwrap();
    assert_eq!(peek_graph_file(&legal).await, Some(peeked(Some(lineage_id))));
    let before_updates = export(&source, "before-updates.zip", None).await.unwrap();
    assert_eq!(peek_graph_file(&before_updates).await, Some(peeked(None)), "a file from before updates has no lineage id");
    let mut names = readdir(source.root.path()).await.unwrap();
    names.sort();
    assert_eq!(names, ["before-updates.zip", "legal.zip", "source-appdir"], "nothing was written beside the files");

    let files = unzip(&legal).await;
    let marker = json::parse(&files[MARKER]).unwrap();
    let changed = |key: &str, value: Value| {
        let mut marker = marker.clone();
        marker[key] = value;
        with(&files, &[(MARKER, &json::stringify(&marker))])
    };
    let cases = [
        ("no marker", without(&files, MARKER)),
        ("an Agent Profile export", with(&files, &[(MARKER, r#"{"format":"orquester-session-profile","version":1}"#)])),
        ("a later format", changed("version", 2.into())),
        ("a marker that is not JSON", with(&files, &[(MARKER, "{")])),
        ("a path out of the file", with(&files, &[("entries/../../escape.md", "x")])),
        ("an oversized marker", changed("padding", "x".repeat(70 * 1024).into())),
    ];
    for (index, (name, files)) in cases.into_iter().enumerate() {
        assert_eq!(peek_graph_file(&zip_of(source.root.join(&format!("peek-{index}.zip")), &files).await).await, None, "{name}");
    }
    // A lineage id that is not one reads as none.
    let mut graph = marker["graph"].clone();
    graph["lineageId"] = "../kg_root000000".into();
    let odd = zip_of(source.root.join("odd.zip"), &changed("graph", graph)).await;
    assert_eq!(peek_graph_file(&odd).await, Some(peeked(None)));
    let not_zip = source.root.write("notes.zip", "these are my notes");
    assert_eq!(peek_graph_file(&not_zip).await, None);
    assert_eq!(peek_graph_file(&source.root.join("missing.zip")).await, None);
}
