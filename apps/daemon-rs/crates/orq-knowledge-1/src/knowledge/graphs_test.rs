//! Port of apps/daemon/src/knowledge/graphs.test.ts
//!
//! The graphs on disk: the knowledge base from before graphs becomes the root graph where it is, every graph directory describes
//! itself, a lost record never hides a graph nor opens a private one, and deleting a graph removes that graph only.
use super::*;
use orq_config_3::config_pkg::{knowledge_graph_transfer_path, knowledge_runtime_dir};
use orq_knowledge_search_3::knowledge::search::test_fakes::silent_logger;
use rt::fs::{MkdirOptions, exists, mkdir, read_file_to_string, readdir, rename, rm, write_file};
use rt::path::join;
use rt::re;
use rt::testing::{temp_dir, write as put};
use serde_json::{Value, json};
use std::cell::Cell;

const SOURCE: &str = "kl_aaaaaaaaaaaaaaaa";
const IMPORTED_ENTRY: &str = "---\nid: ke_bbbbbbbbbbbb\n---\nbody\n";

async fn open(appdir: &str) -> Rc<KnowledgeGraphRegistry> {
    KnowledgeGraphRegistry::open(KnowledgeGraphRegistryOptions { appdir: appdir.to_owned(), now: None, logger: Some(silent_logger()) }).await.unwrap()
}

async fn read(path: &str) -> String {
    read_file_to_string(path).await.unwrap()
}

/// The names in a directory, sorted.
async fn names(dir: &str) -> Vec<String> {
    let mut names = readdir(dir).await.unwrap();
    names.sort();
    names
}

fn sorted<const N: usize>(items: [&str; N]) -> Vec<String> {
    let mut items: Vec<String> = items.map(str::to_owned).to_vec();
    items.sort();
    items
}

fn graph_names(registry: &KnowledgeGraphRegistry) -> Vec<String> {
    registry.list().into_iter().map(|graph| graph.info.name).collect()
}

fn named(name: &str) -> CreateKnowledgeGraphRequest {
    CreateKnowledgeGraphRequest { name: name.to_owned(), ..Default::default() }
}

fn rename_to(name: &str) -> UpdateKnowledgeGraphRequest {
    UpdateKnowledgeGraphRequest { name: Some(name.to_owned()), ..Default::default() }
}

fn subject(subject: &str) -> UpdateKnowledgeGraphRequest {
    UpdateKnowledgeGraphRequest { subject: Some(subject.to_owned()), ..Default::default() }
}

fn unpacked(name: &str, description: &str, subject: &str, prompts: KnowledgeGraphPrompts) -> UnpackedGraphRecord {
    UnpackedGraphRecord { name: name.to_owned(), description: description.to_owned(), subject: subject.to_owned(), prompts }
}

fn patch(description: &str, prompts: KnowledgeGraphPrompts, source_lineage_id: Option<&str>) -> KnowledgeGraphReplacePatch {
    KnowledgeGraphReplacePatch { description: description.to_owned(), subject: String::new(), prompts, source_lineage_id: source_lineage_id.map(str::to_owned) }
}

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: &str) {
    assert_eq!(result.unwrap_err().code(), Some(code));
}

/// The single knowledge base as a build from before graphs left it: entries, collections, the runtime. Answers the entry's and the runtime marker's paths.
async fn legacy_base(appdir: &str) -> (String, String) {
    let dir = knowledge_graph_plugin_dir(appdir);
    let entry = join(&[&dir, "entries", "ke_aaaaaaaaaaaa.md"]);
    let runtime = join(&[&knowledge_runtime_dir(appdir), "versions", "marker"]);
    put(&entry, "---\nid: ke_aaaaaaaaaaaa\n---\nbody\n");
    put(&join(&[&dir, "collections.json"]), r#"{"version":1,"collections":[]}"#);
    put(&join(&[&dir, "state.json"]), "{}");
    put(&runtime, "runtime");
    (entry, runtime)
}

/// the knowledge base from before graphs opens as the root graph, open to chats without a profile, with no file moved
#[rt::test]
async fn the_knowledge_base_from_before_graphs_opens_as_the_root_graph() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let (entry, _) = legacy_base(appdir).await;
    let plugin_dir = knowledge_graph_plugin_dir(appdir);
    let mut expected = names(&plugin_dir).await;

    let registry = open(appdir).await;
    let list = registry.list();
    assert_eq!(list.len(), 1);
    let main = &list[0];
    assert_eq!((main.info.id.as_str(), main.info.name.as_str(), main.info.root, main.info.global_chats), (KNOWLEDGE_ROOT_GRAPH_ID, "Main", true, true));
    assert_eq!(main.dir, plugin_dir, "its files are the plugin directory itself");
    assert_eq!(read(&entry).await, "---\nid: ke_aaaaaaaaaaaa\n---\nbody\n");
    expected.extend(["graph.json".to_owned(), "graphs".to_owned()]);
    expected.sort();
    assert_eq!(names(&plugin_dir).await, expected, "only the record and graphs/ were added");
    assert!(registry.notices().is_empty());

    // The record is stable: a second start reads it back, switch and name included.
    let change = UpdateKnowledgeGraphRequest { global_chats: Some(false), ..rename_to("Apps and SaaS") };
    registry.update(KNOWLEDGE_ROOT_GRAPH_ID, change).await.unwrap();
    let again: Vec<_> = open(appdir).await.list().into_iter().map(|graph| (graph.info.id, graph.info.name, graph.info.global_chats)).collect();
    assert_eq!(again, [(KNOWLEDGE_ROOT_GRAPH_ID.to_owned(), "Apps and SaaS".to_owned(), false)]);
}

/// a new graph is private, lives in graphs/<id>, and comes back with its record; names are unique and the root graph has no subject
#[rt::test]
async fn a_new_graph_is_private_and_comes_back_with_its_record() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    let request = CreateKnowledgeGraphRequest {
        name: "  Legal  ".to_owned(),
        description: Some("Company documents".to_owned()),
        subject: Some("Contracts.\nBylaws.".to_owned()),
        global_chats: None,
    };
    let legal = registry.create(request).await.unwrap();
    assert!(re!(r"^kg_[a-z2-7]{10}$").test(&legal.info.id));
    assert_eq!((legal.info.name.as_str(), legal.info.global_chats, legal.info.root, legal.info.subject.as_str()), ("Legal", false, false, "Contracts.\nBylaws."));
    assert_eq!(legal.dir, join(&[&knowledge_graphs_dir(appdir), &legal.info.id]));
    assert_eq!(registry.default_id(), KNOWLEDGE_ROOT_GRAPH_ID, "the root graph stays the default");
    assert_eq!(registry.find("legal").unwrap().info.id, legal.info.id, "found by name, whatever the case");

    refused(registry.create(named("legal")).await, "KNOWLEDGE_GRAPH_EXISTS");
    refused(registry.update(KNOWLEDGE_ROOT_GRAPH_ID, rename_to("LEGAL")).await, "KNOWLEDGE_GRAPH_EXISTS");
    refused(registry.create(named("")).await, "KNOWLEDGE_INVALID");
    // The root graph keeps the prompts written for it.
    assert_eq!(registry.update(KNOWLEDGE_ROOT_GRAPH_ID, subject("anything")).await.unwrap().unwrap().info.subject, "");

    let again = open(appdir).await;
    assert_eq!(graph_names(&again), ["Main", "Legal"]);
    assert_eq!(again.get(&legal.info.id).unwrap().info.subject, "Contracts.\nBylaws.");
}

/// a graph whose record is lost or unreadable is still a graph, and comes back private
#[rt::test]
async fn a_graph_whose_record_is_lost_or_unreadable_comes_back_private() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    legacy_base(appdir).await;
    let first = open(appdir).await;
    let legal = first.create(CreateKnowledgeGraphRequest { global_chats: Some(true), ..named("Legal") }).await.unwrap();
    let entry = join(&[&legal.dir, "entries", "ke_bbbbbbbbbbbb.md"]);
    put(&entry, "x");

    // Both records are damaged after graphs existed: Main was open, Legal was open.
    let plugin_dir = knowledge_graph_plugin_dir(appdir);
    write_file(&knowledge_graph_record_path(&plugin_dir), "{ not json").await.unwrap();
    rm(&knowledge_graph_record_path(&legal.dir), RmOptions::default()).await.unwrap();

    let registry = open(appdir).await;
    let list: Vec<_> = registry.list().into_iter().map(|graph| (graph.info.id, graph.info.name, graph.info.global_chats)).collect();
    assert_eq!(
        list,
        [(KNOWLEDGE_ROOT_GRAPH_ID.to_owned(), "Main".to_owned(), false), (legal.info.id.clone(), legal.info.id.clone(), false)],
        "neither is opened to chats without a profile by a record this build cannot read"
    );
    assert_eq!(registry.notices().len(), 2);
    let kept = names(&plugin_dir).await;
    assert!(kept.iter().any(|name| name.starts_with("graph.json.corrupt-")), "the unreadable record is kept beside the new one");
    assert_eq!(read(&entry).await, "x");
}

/// an empty graph whose record is unreadable is not removed, and comes back private with a notice
#[rt::test]
async fn an_empty_graph_whose_record_is_unreadable_is_not_removed() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let request = CreateKnowledgeGraphRequest { description: Some("Company documents".to_owned()), global_chats: Some(true), ..named("Legal") };
    let legal = open(appdir).await.create(request).await.unwrap();
    write_file(&knowledge_graph_record_path(&legal.dir), r#"{"version":2,"name":"Legal"}"#).await.unwrap();

    let registry = open(appdir).await;
    let list: Vec<_> = registry.list().into_iter().map(|graph| (graph.info.name, graph.info.global_chats)).collect();
    assert_eq!(list, [("Main".to_owned(), true), (legal.info.id, false)]);
    assert_eq!(registry.notices().len(), 1);
    assert!(names(&legal.dir).await.iter().any(|name| name.starts_with("graph.json.corrupt-")), "the record is kept beside the new one");
}

/// a start cut short while it replaces an unreadable record keeps the empty graph for the next one
#[rt::test]
async fn a_start_cut_short_while_it_replaces_an_unreadable_record_keeps_the_empty_graph() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let legal = open(appdir).await.create(named("Legal")).await.unwrap();
    write_file(&knowledge_graph_record_path(&legal.dir), "{ not json").await.unwrap();

    // The unreadable record is copied aside; the new one is never written.
    let asked = Cell::new(false);
    let now: Rc<dyn Fn() -> Date> = Rc::new(move || if asked.replace(true) { Date::new(f64::NAN) } else { Date::now() });
    let options = KnowledgeGraphRegistryOptions { appdir: appdir.to_owned(), now: Some(now), logger: Some(silent_logger()) };
    assert!(KnowledgeGraphRegistry::open(options).await.is_err());
    assert!(names(&legal.dir).await.iter().any(|name| name.starts_with("graph.json.corrupt-")));

    let list: Vec<_> = open(appdir).await.list().into_iter().map(|graph| (graph.info.id, graph.info.global_chats)).collect();
    assert_eq!(list, [(KNOWLEDGE_ROOT_GRAPH_ID.to_owned(), true), (legal.info.id, false)]);
}

/// an empty private root graph comes back private with a notice when its record is unreadable, or lost with no other graph left
#[rt::test]
async fn an_empty_private_root_graph_comes_back_private() {
    for (unreadable, beside) in [(true, vec![]), (true, vec!["Legal"]), (false, vec![])] {
        let home = temp_dir("kg-graphs-");
        let appdir = home.path();
        let first = open(appdir).await;
        for name in &beside {
            first.create(named(name)).await.unwrap();
        }
        let private = UpdateKnowledgeGraphRequest { global_chats: Some(false), ..Default::default() };
        first.update(KNOWLEDGE_ROOT_GRAPH_ID, private).await.unwrap();
        let record = knowledge_graph_record_path(&knowledge_graph_plugin_dir(appdir));
        if unreadable {
            write_file(&record, "{ not json").await.unwrap();
        } else {
            rm(&record, RmOptions::default()).await.unwrap();
        }

        let registry = open(appdir).await;
        let list: Vec<_> = registry.list().into_iter().map(|graph| (graph.info.name, graph.info.global_chats)).collect();
        let expected: Vec<_> = ["Main"].into_iter().chain(beside).map(|name| (name.to_owned(), false)).collect();
        assert_eq!(list, expected);
        assert_eq!(registry.notices().len(), 1);
    }
}

/// deleting a graph removes that graph only; the root graph's own files go without the runtime or the other graphs; the last graph stays
#[rt::test]
async fn deleting_a_graph_removes_that_graph_only() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let (entry, runtime) = legacy_base(appdir).await;
    let registry = open(appdir).await;
    let legal = registry.create(named("Legal")).await.unwrap();
    let legal_entry = join(&[&legal.dir, "entries", "ke_bbbbbbbbbbbb.md"]);
    put(&legal_entry, "x");

    put(&join(&[&knowledge_graph_plugin_dir(appdir), "origin.json"]), "{}");

    // The root graph goes: its entries, collections, state and baseline, never runtime/ or graphs/.
    assert!(registry.remove(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap());
    registry.remove_files(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap();
    assert!(!exists(&entry).await);
    assert_eq!(names(&knowledge_graph_plugin_dir(appdir)).await, ["graphs", "runtime"]);
    assert_eq!(read(&runtime).await, "runtime");
    assert_eq!(read(&legal_entry).await, "x");
    assert_eq!(graph_names(&registry), ["Legal"]);
    assert_eq!(registry.default_id(), legal.info.id);

    refused(registry.remove(&legal.info.id).await, "KNOWLEDGE_INVALID");
    // No root graph comes back by itself, and a new graph is never created in the plugin directory.
    let again = open(appdir).await;
    assert_eq!(again.list().into_iter().map(|graph| graph.info.id).collect::<Vec<_>>(), [legal.info.id.clone()]);
    let other = again.create(named("Other")).await.unwrap();
    assert_ne!(other.dir, knowledge_graph_plugin_dir(appdir));

    // A non-root graph's directory goes whole.
    assert!(again.remove(&legal.info.id).await.unwrap());
    again.remove_files(&legal.info.id).await.unwrap();
    assert!(!exists(&legal.dir).await);
}

/// a deletion the daemon did not finish is finished at the next start, not undone
#[rt::test]
async fn a_deletion_the_daemon_did_not_finish_is_finished_at_the_next_start() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    let legal = registry.create(named("Legal")).await.unwrap();
    put(&join(&[&legal.dir, "entries", "ke_bbbbbbbbbbbb.md"]), "x");
    // Marked deleted, then the daemon stops before the files go.
    assert!(registry.remove(&legal.info.id).await.unwrap());
    assert!(exists(&legal.dir).await);

    let again = open(appdir).await;
    assert_eq!(graph_names(&again), ["Main"]);
    assert!(!exists(&legal.dir).await);
}

/// a graph's files are moved aside in one step before they go: what a removal cut short leaves is never read as a graph
#[rt::test]
async fn what_a_removal_cut_short_leaves_is_never_read_as_a_graph() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let graphs_dir = knowledge_graphs_dir(appdir);
    let registry = open(appdir).await;
    let legal = registry.create(named("Legal")).await.unwrap();
    // The daemon stopped while removing the moved-aside directory: its record is gone, its entries are not.
    let aside = format!(".deleted-{}-1", legal.info.id);
    put(&join(&[&graphs_dir, &aside, "entries", "ke_bbbbbbbbbbbb.md"]), "x");
    registry.remove(&legal.info.id).await.unwrap();
    registry.remove_files(&legal.info.id).await.unwrap();
    assert_eq!(names(&graphs_dir).await, [aside], "the graph's own directory is gone whole");

    let again = open(appdir).await;
    assert_eq!(graph_names(&again), ["Main"]);
    assert!(names(&graphs_dir).await.is_empty(), "the leftover is removed, not brought back as a graph");
    assert!(again.notices().is_empty());
}

/// at most ${KNOWLEDGE_GRAPHS_MAX} graphs
#[rt::test]
async fn at_most_so_many_graphs() {
    let home = temp_dir("kg-graphs-");
    let registry = open(home.path()).await;
    for n in registry.list().len()..KNOWLEDGE_GRAPHS_MAX {
        registry.create(named(&format!("Graph {n}"))).await.unwrap();
    }
    refused(registry.create(named("One too many")).await, "KNOWLEDGE_INVALID");
}

/// A graph file unpacked where an import leaves it: a `graphs/.transfer-…` directory with the graph's own files.
async fn unpacked_import(appdir: &str, name: &str) -> String {
    let dir = knowledge_graph_transfer_path(appdir, name);
    put(&join(&[&dir, "entries", "ke_bbbbbbbbbbbb.md"]), IMPORTED_ENTRY);
    dir
}

/// Each graph's name, prompts and switch.
fn told(registry: &KnowledgeGraphRegistry) -> Value {
    let of = |graph: KnowledgeGraphEntry| (graph.info.name, json!([graph.info.prompts, graph.info.global_chats]));
    Value::Object(registry.list().into_iter().map(of).collect())
}

/// a graph name cut to fit its number never ends in half an emoji
#[rt::test]
async fn a_graph_name_cut_to_fit_its_number_never_ends_in_half_an_emoji() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    // " (2)" leaves 56 units: the last one is the emoji's first half.
    let name = format!("{}😀 and", "a".repeat(55));
    let given = || unpacked(&name, "", "", KnowledgeGraphPrompts::Neutral);
    registry.adopt_imported(&unpacked_import(appdir, "one").await, given(), None).await.unwrap();
    let second = registry.adopt_imported(&unpacked_import(appdir, "two").await, given(), None).await.unwrap();
    assert_eq!(second.info.name, format!("{} (2)", "a".repeat(55)));
}

/// an imported graph becomes a new private graph in one step, keeps the prompts it was built with, and a taken name is numbered
#[rt::test]
async fn an_imported_graph_becomes_a_new_private_graph_in_one_step() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    legacy_base(appdir).await;
    let registry = open(appdir).await;

    let dir = unpacked_import(appdir, "one").await;
    let first = registry.adopt_imported(&dir, unpacked("Main", "Apps and SaaS.", "", KnowledgeGraphPrompts::Original), None).await.unwrap();
    assert_eq!((first.info.name.as_str(), first.info.description.as_str()), ("Main (2)", "Apps and SaaS."));
    assert_eq!((first.info.root, first.info.global_chats, first.info.prompts), (false, false, Some(KnowledgeGraphPrompts::Original)));
    assert_ne!(first.info.id, KNOWLEDGE_ROOT_GRAPH_ID);
    assert_eq!(first.dir, join(&[&knowledge_graphs_dir(appdir), &first.info.id]));
    assert_eq!(read(&join(&[&first.dir, "entries", "ke_bbbbbbbbbbbb.md"])).await, IMPORTED_ENTRY);
    assert!(!exists(&dir).await, "the unpacked directory IS the graph now");
    // The original prompts take no subject: one cannot be set on it, as on the root graph.
    assert_eq!(registry.update(&first.info.id, subject("Legal documents.")).await.unwrap().unwrap().info.subject, "");

    let dir = unpacked_import(appdir, "two").await;
    let second = registry.adopt_imported(&dir, unpacked("Legal", "", "Contracts.", KnowledgeGraphPrompts::Neutral), None).await.unwrap();
    assert_eq!((second.info.name.as_str(), second.info.subject.as_str(), second.info.prompts), ("Legal", "Contracts.", Some(KnowledgeGraphPrompts::Neutral)));
    assert_eq!(registry.update(&second.info.id, subject("Contracts and bylaws.")).await.unwrap().unwrap().info.subject, "Contracts and bylaws.");

    // Each graph says its prompts; a graph made here says them by its place.
    let made = registry.create(named("Notes")).await.unwrap();
    let expected = json!({ "Main": ["original", true], "Main (2)": ["original", false], "Legal": ["neutral", false], "Notes": ["neutral", false] });
    assert_eq!(told(&registry), expected);
    // All of it survives a restart.
    let again = open(appdir).await;
    assert_eq!(told(&again), expected);
    assert_eq!(again.get(&made.info.id).unwrap().info.subject, "");
}

/// an import is refused at the most graphs the plugin keeps, and what an import or export that did not finish left is removed at the next start
#[rt::test]
async fn an_import_is_refused_at_the_most_graphs_and_leftovers_are_removed() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    for i in 1..KNOWLEDGE_GRAPHS_MAX {
        registry.create(named(&format!("Graph {i}"))).await.unwrap();
    }
    let dir = unpacked_import(appdir, "over").await;
    let error = registry.adopt_imported(&dir, unpacked("One more", "", "", KnowledgeGraphPrompts::Neutral), None).await.unwrap_err();
    assert!(re!(r"already 20 graphs").test(error.message()));
    assert_eq!(registry.list().len(), KNOWLEDGE_GRAPHS_MAX);
    assert!(!exists(&join(&[&dir, "graph.json"])).await, "no record was written for it");

    // The daemon stopped with an upload, an unpacked file and an export in flight.
    write_file(&knowledge_graph_transfer_path(appdir, "abc.upload"), "zip bytes").await.unwrap();
    write_file(&knowledge_graph_transfer_path(appdir, "abc.zip"), "zip bytes").await.unwrap();
    let again = open(appdir).await;
    assert_eq!(again.list().len(), KNOWLEDGE_GRAPHS_MAX, "none of them is read as a graph");
    assert!(names(&knowledge_graphs_dir(appdir)).await.iter().all(|name| !name.starts_with('.')));
    assert!(again.notices().is_empty());
}

// Lineage and updates of a copy

fn is_lineage(id: &str) -> bool {
    re!(r"^kl_[a-z2-7]{16}$").test(id)
}

async fn record_of(dir: &str) -> Value {
    rt::json::parse(&read(&knowledge_graph_record_path(dir)).await).unwrap()
}

/// a graph's lineage id is minted once, on its first export, and kept across restarts
#[rt::test]
async fn a_lineage_id_is_minted_once_and_kept_across_restarts() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    legacy_base(appdir).await;
    let registry = open(appdir).await;
    let legal = registry.create(named("Legal")).await.unwrap();
    assert_eq!((registry.get(KNOWLEDGE_ROOT_GRAPH_ID).unwrap().lineage_id, &legal.lineage_id), (None, &None), "none until exported");

    let root = registry.ensure_lineage_id(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap();
    assert!(is_lineage(root.as_deref().unwrap()));
    assert_eq!(registry.ensure_lineage_id(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap(), root, "the next export keeps it");
    assert_ne!(registry.ensure_lineage_id(&legal.info.id).await.unwrap(), root, "every graph has its own");
    assert_eq!(registry.ensure_lineage_id("kg_nonenonene").await.unwrap(), None);

    let again = open(appdir).await;
    assert_eq!(again.get(KNOWLEDGE_ROOT_GRAPH_ID).unwrap().lineage_id, root);
    assert_eq!(again.ensure_lineage_id(KNOWLEDGE_ROOT_GRAPH_ID).await.unwrap(), root);
    let updated_at = |registry: &KnowledgeGraphRegistry| registry.get(KNOWLEDGE_ROOT_GRAPH_ID).unwrap().info.updated_at;
    assert_eq!(updated_at(&again), updated_at(&registry), "minting it is no change of the user's");
}

/// an imported graph is marked a copy with a lineage of its own and its source's; graphs made here and the root graph are not copies, imports from before lineage ids are
#[rt::test]
async fn an_imported_graph_is_marked_a_copy() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    legacy_base(appdir).await;
    let registry = open(appdir).await;
    let dir = unpacked_import(appdir, "one").await;
    let copy = registry.adopt_imported(&dir, unpacked("Legal", "", "", KnowledgeGraphPrompts::Neutral), Some(SOURCE)).await.unwrap();
    assert_eq!((copy.imported, copy.source_lineage_id.as_deref()), (true, Some(SOURCE)));
    let own = copy.lineage_id.as_deref().unwrap();
    assert!(is_lineage(own));
    assert_ne!(own, SOURCE);
    let record = record_of(&copy.dir).await;
    assert_eq!((&record["imported"], &record["sourceLineageId"], &record["lineageId"]), (&json!(true), &json!(SOURCE), &json!(own)));

    // A file from before lineage ids: the copy knows no source.
    let dir = unpacked_import(appdir, "two").await;
    let old = registry.adopt_imported(&dir, unpacked("Notes", "", "", KnowledgeGraphPrompts::Neutral), None).await.unwrap();
    assert_eq!((old.imported, old.source_lineage_id), (true, None));

    // An import made before this feature: its record names its prompts and nothing more.
    let made = registry.create(named("Made here")).await.unwrap();
    let before = registry.create(named("Imported before")).await.unwrap();
    let mut before_record = record_of(&before.dir).await;
    before_record["prompts"] = json!("neutral");
    write_file(&knowledge_graph_record_path(&before.dir), rt::json::stringify(&before_record)).await.unwrap();
    let again = open(appdir).await;
    // (Two graphs made in the same millisecond have no order between them: compared by name.)
    let imported: Value = Value::Object(again.list().into_iter().map(|graph| (graph.info.name, json!(graph.imported))).collect());
    assert_eq!(imported, json!({ "Main": false, "Legal": true, "Notes": true, "Made here": false, "Imported before": true }));
    assert_eq!(again.get(&made.info.id).unwrap().source_lineage_id, None);
}

/// A copy as an update builds it: a `graphs/.transfer-…` directory with the new files.
async fn built_update(appdir: &str, name: &str, body: &str) -> String {
    let dir = knowledge_graph_transfer_path(appdir, name);
    put(&join(&[&dir, "entries", "ke_cccccccccccc.md"]), body);
    dir
}

/// updating a copy swaps its directory under the same id: name, visibility, creation date kept; description, subject, prompts and source from the file
#[rt::test]
async fn updating_a_copy_swaps_its_directory_under_the_same_id() {
    const NEWER_SOURCE: &str = "kl_bbbbbbbbbbbbbbbb";
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let clock = Rc::new(Cell::new(Date::parse("2026-12-12T10:00:00.000Z")));
    let now = clock.clone();
    let options = KnowledgeGraphRegistryOptions { appdir: appdir.to_owned(), now: Some(Rc::new(move || now.get())), logger: Some(silent_logger()) };
    let registry = KnowledgeGraphRegistry::open(options).await.unwrap();
    let dir = unpacked_import(appdir, "one").await;
    let copy = registry.adopt_imported(&dir, unpacked("Legal", "Old.", "Old subject.", KnowledgeGraphPrompts::Neutral), Some(SOURCE)).await.unwrap();
    let change = UpdateKnowledgeGraphRequest { global_chats: Some(true), ..rename_to("Legal (partner)") };
    registry.update(&copy.info.id, change).await.unwrap();
    clock.set(Date::parse("2026-12-12T11:00:00.000Z"));

    let dir = built_update(appdir, "update", "new").await;
    let updated = registry.replace_graph_dir(&copy.info.id, &dir, patch("New.", KnowledgeGraphPrompts::Original, Some(NEWER_SOURCE))).await.unwrap().unwrap();
    assert_eq!((&updated.info.id, updated.info.name.as_str(), updated.info.global_chats), (&copy.info.id, "Legal (partner)", true));
    assert_eq!((updated.info.created_at.as_str(), updated.info.updated_at.as_str()), (copy.info.created_at.as_str(), "2026-12-12T11:00:00.000Z"));
    assert_eq!((updated.info.description.as_str(), updated.info.prompts), ("New.", Some(KnowledgeGraphPrompts::Original)));
    assert_eq!((updated.source_lineage_id.as_deref(), &updated.lineage_id), (Some(NEWER_SOURCE), &copy.lineage_id));
    assert_eq!(names(&copy.dir).await, ["entries", "graph.json"]);
    assert_eq!(names(&join(&[&copy.dir, "entries"])).await, ["ke_cccccccccccc.md"], "the copy's directory is the new one");
    assert_eq!(names(&knowledge_graphs_dir(appdir)).await, [copy.info.id.clone()], "nothing is left aside");
    // A file without a source lineage keeps the one the copy has.
    let dir = built_update(appdir, "update-2", "newer").await;
    let kept = registry.replace_graph_dir(&copy.info.id, &dir, patch("", KnowledgeGraphPrompts::Neutral, None)).await.unwrap().unwrap();
    assert_eq!(kept.source_lineage_id.as_deref(), Some(NEWER_SOURCE));

    let again = open(appdir).await;
    let list: Vec<_> = again.list().into_iter().map(|graph| (graph.info.name, graph.source_lineage_id)).collect();
    assert_eq!(list, [("Main".to_owned(), None), ("Legal (partner)".to_owned(), Some(NEWER_SOURCE.to_owned()))]);
    assert_eq!(read(&join(&[&copy.dir, "entries", "ke_cccccccccccc.md"])).await, "newer");

    // Never the root graph, and nothing of it is touched.
    let other = built_update(appdir, "root", "x").await;
    let error = again.replace_graph_dir(KNOWLEDGE_ROOT_GRAPH_ID, &other, patch("", KnowledgeGraphPrompts::Original, None)).await.unwrap_err();
    assert!(re!(r"root graph cannot be replaced").test(error.message()));
    assert!(exists(&other).await);
    assert!(again.replace_graph_dir("kg_nonenonene", &other, patch("", KnowledgeGraphPrompts::Neutral, None)).await.unwrap().is_none());
}

/// an update the daemon did not finish: a copy moved aside with no graph in its place comes back as it was; one already replaced is removed
#[rt::test]
async fn an_update_the_daemon_did_not_finish() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    let dir = unpacked_import(appdir, "one").await;
    let stopped = registry.adopt_imported(&dir, unpacked("Stopped", "", "", KnowledgeGraphPrompts::Neutral), None).await.unwrap();
    let dir = unpacked_import(appdir, "two").await;
    let finished = registry.adopt_imported(&dir, unpacked("Finished", "", "", KnowledgeGraphPrompts::Neutral), None).await.unwrap();
    let graphs_dir = knowledge_graphs_dir(appdir);
    // "Stopped": moved aside, the daemon stopped before the new directory took its place (it is still being unpacked).
    rename(&stopped.dir, &join(&[&graphs_dir, &format!(".replaced-{}-1000", stopped.info.id)])).await.unwrap();
    built_update(appdir, "new-for-stopped", "new").await;
    // "Finished": both renames done, the daemon stopped before the aside copy was removed.
    let aside = join(&[&graphs_dir, &format!(".replaced-{}-1000", finished.info.id), "entries"]);
    mkdir(&aside, MkdirOptions::RECURSIVE).await.unwrap();

    let again = open(appdir).await;
    let mut listed = graph_names(&again);
    listed.sort();
    assert_eq!(listed, ["Finished", "Main", "Stopped"]);
    assert_eq!(read(&join(&[&stopped.dir, "entries", "ke_bbbbbbbbbbbb.md"])).await, IMPORTED_ENTRY, "the copy is back as it was");
    assert_eq!(names(&graphs_dir).await, sorted([&stopped.info.id, &finished.info.id]), "nothing is left aside, and the half-built update is gone");
    assert!(again.notices().is_empty());
}

/// deleting a copy removes what an update of it left aside: the next start does not bring it back
#[rt::test]
async fn deleting_a_copy_removes_what_an_update_of_it_left_aside() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    let dir = unpacked_import(appdir, "one").await;
    let copy = registry.adopt_imported(&dir, unpacked("Copy", "", "", KnowledgeGraphPrompts::Neutral), None).await.unwrap();
    let graphs_dir = knowledge_graphs_dir(appdir);
    // The replaced directory could not be removed when the update was applied.
    let replaced = join(&[&graphs_dir, &format!(".replaced-{}-1000", copy.info.id)]);
    for file in ["graph.json", "entries/ke_bbbbbbbbbbbb.md"] {
        put(&join(&[&replaced, file]), &read(&join(&[&copy.dir, file])).await);
    }
    registry.remove(&copy.info.id).await.unwrap();
    registry.remove_files(&copy.info.id).await.unwrap();

    assert_eq!(graph_names(open(appdir).await.as_ref()), ["Main"]);
    assert!(names(&graphs_dir).await.is_empty());
}

/// an update whose swap and way back both failed: the place a store opened without a record gives way to the copy moved aside
#[rt::test]
async fn an_update_whose_swap_and_way_back_both_failed() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    let dir = unpacked_import(appdir, "one").await;
    let copy = registry.adopt_imported(&dir, unpacked("Copy", "", "", KnowledgeGraphPrompts::Neutral), None).await.unwrap();
    let graphs_dir = knowledge_graphs_dir(appdir);
    rename(&copy.dir, &join(&[&graphs_dir, &format!(".replaced-{}-1000", copy.info.id)])).await.unwrap();
    // A store opened the empty place: an entries directory, no record.
    mkdir(&join(&[&copy.dir, "entries"]), MkdirOptions::RECURSIVE).await.unwrap();

    let again = open(appdir).await;
    let mut listed = graph_names(&again);
    listed.sort();
    assert_eq!(listed, ["Copy", "Main"]);
    assert_eq!(read(&join(&[&copy.dir, "entries", "ke_bbbbbbbbbbbb.md"])).await, IMPORTED_ENTRY, "the copy is back, not deleted");
    assert!(names(&graphs_dir).await.iter().all(|name| !name.starts_with('.')));
}

/// No TS counterpart: `{ ...current, lineageId }` puts what the record did not have after what it had; the next read gives the
/// schema's order again.
#[rt::test]
async fn a_key_the_record_did_not_have_is_written_last() {
    let home = temp_dir("kg-graphs-");
    let appdir = home.path();
    let registry = open(appdir).await;
    let graph = registry.create(named("Legal")).await.unwrap();
    let keys = async || record_of(&graph.dir).await.as_object().unwrap().keys().skip(6).cloned().collect::<Vec<_>>().join(",");
    assert_eq!(keys().await, "createdAt,updatedAt");
    registry.ensure_lineage_id(&graph.info.id).await.unwrap();
    assert_eq!(keys().await, "createdAt,updatedAt,lineageId");
    let dir = built_update(appdir, "update", "new").await;
    registry.replace_graph_dir(&graph.info.id, &dir, patch("New.", KnowledgeGraphPrompts::Neutral, Some(SOURCE))).await.unwrap();
    assert_eq!(keys().await, "createdAt,updatedAt,lineageId,prompts,sourceLineageId,imported");

    let again = open(appdir).await;
    again.update(&graph.info.id, rename_to("Contracts")).await.unwrap();
    assert_eq!(keys().await, "prompts,lineageId,sourceLineageId,imported,createdAt,updatedAt");
    again.remove(&graph.info.id).await.unwrap();
    assert_eq!(keys().await, "prompts,lineageId,sourceLineageId,imported,createdAt,updatedAt,deletedAt");
}
