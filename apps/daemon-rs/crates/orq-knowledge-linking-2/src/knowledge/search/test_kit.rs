//! What the two summary tests share.
use orq_api_5::api_pkg::{KnowledgeConceptDetail, KnowledgeEntryMeta, KnowledgeVisibility};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeRoundTask;
use orq_knowledge_search_1::knowledge::search::concept_attribution::ConceptAttribution;
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use orq_knowledge_search_3::knowledge::search::search::{KnowledgeSearch, KnowledgeSearchOptions, KnowledgeSearchStore};
use orq_knowledge_search_3::knowledge::search::test_fakes::{FakeEmbedderSource, FakeStore, node, silent_logger};
use rt::date::Date;
use rt::json::{self, Value};
use rt::testing::TempDir;
use rt::{LocalBoxFuture, Result, fs};
use serde_json::json;
use std::rc::Rc;

/// An entry's metadata: `None` leaves the title its body gives, no author, no handle.
pub(crate) fn by(title: Option<&str>, author: Option<&str>, handle: Option<&str>, kind: &str) -> impl FnOnce(&mut KnowledgeEntryMeta) {
    move |meta| {
        if let Some(title) = title {
            meta.title = title.into();
        }
        meta.author = author.map(str::to_owned);
        meta.handle = handle.map(str::to_owned);
        meta.kind = kind.into();
    }
}

/// A graph node of `type` naming these entries.
pub(crate) fn concept(id: &str, name: &str, entries: &[&str], r#type: &str) -> Value {
    node(id, name, &entries.iter().map(|id| format!("{id}.md")).collect::<Vec<_>>(), json!({ "type": r#type }))
}

/// The ids in ascending order.
pub(crate) fn sorted<T: AsRef<str>>(ids: impl IntoIterator<Item = T>) -> Vec<String> {
    let mut ids: Vec<String> = ids.into_iter().map(|id| id.as_ref().to_owned()).collect();
    ids.sort();
    ids
}

/// The `ENTRY <id>` headings of a task, in order.
pub(crate) fn entries_shown(task: &KnowledgeRoundTask) -> Vec<&str> {
    task.user.lines().filter_map(|line| line.strip_prefix("ENTRY ")).collect()
}
/// What a task shows of `id`: from its heading to the next one.
pub(crate) fn entry_shown<'t>(task: &'t KnowledgeRoundTask, id: &str) -> &'t str {
    let from = &task.user[task.user.find(&format!("ENTRY {id}")).unwrap()..];
    &from[..6 + from[6..].find("ENTRY").unwrap_or(from.len() - 6)]
}

/// A string list of a task's payload.
pub(crate) fn listed(task: &KnowledgeRoundTask, key: &str) -> Vec<String> {
    json::from_value(task.payload[key].clone()).unwrap()
}
/// The ids of its payload's members, sorted.
pub(crate) fn member_ids(task: &KnowledgeRoundTask) -> Vec<String> {
    sorted(task.payload["members"].as_array().unwrap().iter().map(|member| member["id"].as_str().unwrap()))
}

/// `entry_id`, linked through `person_id` by `basis`.
pub(crate) fn attribution(entry_id: &str, person_id: &str, basis: &str) -> ConceptAttribution {
    ConceptAttribution { entry_id: entry_id.into(), person_id: person_id.into(), basis: vec![basis.into()] }
}

pub(crate) fn graph_over(store: &Rc<FakeStore>) -> Rc<KnowledgeGraph> {
    KnowledgeGraph::new(KnowledgeGraphOptions { entries: store.lookup(), logger: Some(silent_logger()) })
}
/// The summaries' `meta`, `body` and `now` options over a store.
pub(crate) type MetaOf = Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>;
pub(crate) type BodyOf = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<String>>>>;
pub(crate) fn meta_of(store: &Rc<FakeStore>) -> MetaOf {
    let store = store.clone();
    Rc::new(move |id| store.get_meta(id))
}
pub(crate) fn body_of(store: &Rc<FakeStore>) -> BodyOf {
    let store = store.clone();
    Rc::new(move |id| {
        let (store, id) = (store.clone(), id.to_owned());
        Box::pin(async move { Ok(store.get_entry(&id).await?.map(|entry| entry.body)) })
    })
}
pub(crate) fn fixed_now() -> Rc<dyn Fn() -> Date> {
    Rc::new(|| Date::parse("2026-10-28T00:00:00.000Z"))
}

/// A started search over the store and graph, without an embedder; its index is under `dir`.
pub(crate) async fn search_over(store: &Rc<FakeStore>, graph: &Rc<KnowledgeGraph>, dir: &TempDir) -> Rc<KnowledgeSearch> {
    let search = KnowledgeSearch::new(KnowledgeSearchOptions {
        store: store.clone(),
        graph: graph.clone(),
        embedders: FakeEmbedderSource::new(None),
        index_dir: dir.join("index"),
        logger: Some(silent_logger()),
    });
    search.start().await;
    search
}
/// The concept as the user sees it, and as a caller of these collections does.
pub(crate) async fn detail(search: &KnowledgeSearch, id: &str) -> KnowledgeConceptDetail {
    search.concept_detail(id, &KnowledgeVisibility::All).await.unwrap()
}
pub(crate) async fn seen_from(search: &KnowledgeSearch, id: &str, collection: &str) -> Option<KnowledgeConceptDetail> {
    search.concept_detail(id, &KnowledgeVisibility::Collections { ids: vec![collection.into()] }).await
}

pub(crate) async fn read_file(path: &str) -> Value {
    json::parse(&fs::read_file_to_string(path).await.unwrap()).unwrap()
}
/// Whether an unreadable `name` was moved aside in `dir`.
pub(crate) async fn moved_aside(dir: &TempDir, name: &str) -> bool {
    fs::readdir(dir.path()).await.unwrap().iter().any(|file| file.starts_with(&format!("{name}.unreadable-")))
}
