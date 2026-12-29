//! Port of apps/daemon/src/knowledge/transfer/update-preview.test.ts
use super::{ComputeUpdatePreviewOptions, ComputedUpdatePreview, collection_id_for_copy, compute_update_preview};
use crate::knowledge::store::entry_file::serialize_entry_file;
use crate::knowledge::transfer::baseline::{BaselineOfOptions, baseline_of, read_graph_entry_body};
use crate::knowledge::transfer::graph_file::{GraphFileCollectionName, UnpackedGraphCollection, UnpackedGraphCounts, UnpackedGraphFile, UnpackedGraphRecord};
use crate::knowledge::transfer::update_plan::{KnowledgeGraphUpdatePlan, KnowledgeGraphUpdatePlanCounts};
use orq_api_5::api_pkg::{
    KNOWLEDGE_GRAPH_UPDATE_LIST_MAX, KnowledgeEntryMeta, KnowledgeEntrySource, KnowledgeGraphPrompts, KnowledgeLinkState, KnowledgeProfileRef, KnowledgeSavedBy,
};
use orq_config_3::config_pkg::KnowledgeGraphBaselineRecord;
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, mkdir, rm, write_file};
use rt::json::{self, Value};
use rt::path::join;
use rt::testing::temp_dir;
use rt::{Result, crypto, sort};
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::rc::Rc;

const NOW: &str = "2026-12-01T10:00:00.000Z";
const LINEAGE: &str = "kl_sourcesourcesour";

fn eid(name: &str) -> String {
    format!("ke_{name:0<12}")
}
fn cid(name: &str) -> String {
    format!("kc_{name:0<10}")
}

#[derive(Clone, Default)]
struct Doc {
    id: String,
    title: Option<String>,
    body: Option<String>,
    kind: Option<&'static str>,
    author: Option<&'static str>,
    collections: Vec<String>,
}
impl Doc {
    fn new(name: &str, title: &str) -> Doc {
        Doc { id: eid(name), title: Some(title.to_owned()), ..Doc::default() }
    }
    fn body(&self, body: &str) -> Doc {
        Doc { body: Some(body.to_owned()), ..self.clone() }
    }
    fn within(&self, collections: &[&String]) -> Doc {
        Doc { collections: collections.iter().map(ToString::to_string).collect(), ..self.clone() }
    }
}

fn meta_of(doc: &Doc, body: &str) -> KnowledgeEntryMeta {
    KnowledgeEntryMeta {
        id: doc.id.clone(),
        title: doc.title.clone().unwrap_or_else(|| format!("Title of {}", doc.id)),
        kind: doc.kind.unwrap_or("note").to_owned(),
        author: doc.author.map(str::to_owned),
        saved_at: NOW.to_owned(),
        updated_at: NOW.to_owned(),
        saved_from: KnowledgeEntrySource { by: KnowledgeSavedBy::User, ..Default::default() },
        collections: doc.collections.clone(),
        content_hash: crypto::sha256_hex(body),
        link_state: KnowledgeLinkState::Linked,
        ..Default::default()
    }
}

fn named(id: &str, name: &str) -> GraphFileCollectionName {
    GraphFileCollectionName { id: id.to_owned(), name: name.to_owned() }
}

/// A graph directory holding exactly these entries and collections.
async fn write_graph(dir: &str, docs: &[Doc], collections: &[GraphFileCollectionName]) {
    rm(dir, RmOptions::RECURSIVE_FORCE).await.unwrap();
    mkdir(&join(&[dir, "entries"]), MkdirOptions::RECURSIVE).await.unwrap();
    for doc in docs {
        let body = doc.body.clone().unwrap_or_else(|| format!("Body of {}.\n", doc.id));
        let text = serialize_entry_file(&meta_of(doc, &body), &Default::default(), &body).unwrap();
        write_file(&join(&[dir, "entries", &format!("{}.md", doc.id)]), text).await.unwrap();
    }
    let records = collections.iter().map(|c| json!({ "id": c.id, "name": c.name, "description": "", "color": "chart-1", "createdAt": NOW, "updatedAt": NOW }));
    let file = json!({ "version": 1, "collections": records.collect::<Vec<_>>() });
    write_file(&join(&[dir, "collections.json"]), json::stringify(&file)).await.unwrap();
}

/// The baseline a copy got when it received `received` (entries and collections under the copy's ids).
async fn baseline_for(
    root: &str,
    received: &[Doc],
    received_collections: &[GraphFileCollectionName],
    collections: &[(&String, &String)],
    exported_at: &str,
) -> KnowledgeGraphBaselineRecord {
    let dir = join(&[root, "received"]);
    write_graph(&dir, received, received_collections).await;
    let options = BaselineOfOptions {
        appdir: root.to_owned(),
        graph_dir: dir,
        file_entry_ids: received.iter().map(|doc| doc.id.clone()).collect(),
        collections: collections.iter().map(|(source, local)| (source.to_string(), local.to_string())).collect(),
        source_lineage_id: Some(LINEAGE.to_owned()),
        exported_at: Some(exported_at.to_owned()),
        received_at: Date::parse("2026-12-01T12:00:00.000Z"),
    };
    baseline_of(options).await.unwrap()
}

#[derive(Clone)]
struct Scenario {
    baseline: Option<KnowledgeGraphBaselineRecord>,
    copy: Vec<Doc>,
    copy_collections: Vec<GraphFileCollectionName>,
    /// The file's entries, under the ids its collections take in the unpacked directory.
    file: Vec<Doc>,
    /// The file's collections by their source ids.
    file_collections: Vec<GraphFileCollectionName>,
    lineage_id: Option<&'static str>,
    exported_at: Option<&'static str>,
    profiles: HashMap<String, Vec<KnowledgeProfileRef>>,
    /// An entry of the copy that is there and cannot be read.
    unreadable: Option<String>,
}
impl Default for Scenario {
    fn default() -> Self {
        Scenario {
            baseline: None,
            copy: vec![],
            copy_collections: vec![],
            file: vec![],
            file_collections: vec![],
            lineage_id: Some(LINEAGE),
            exported_at: Some("2026-12-10T09:00:00.000Z"),
            profiles: HashMap::new(),
            unreadable: None,
        }
    }
}

/// Unpacks the scenario's file as an update would (collection ids from `collection_id_for_copy`, else minted), then previews it.
async fn preview(root: &str, scenario: Scenario) -> ComputedUpdatePreview {
    try_preview(root, scenario).await.unwrap()
}
async fn try_preview(root: &str, scenario: Scenario) -> Result<ComputedUpdatePreview> {
    let id_for = collection_id_for_copy(scenario.baseline.as_ref(), &scenario.copy_collections);
    let unpack = |c: &GraphFileCollectionName| {
        let id = id_for(c).unwrap_or_else(|| cid(&format!("new{}", &c.id[3..9])));
        UnpackedGraphCollection { source_id: c.id.clone(), id, name: c.name.clone() }
    };
    let collections: Vec<_> = scenario.file_collections.iter().map(unpack).collect();
    let copy_dir = join(&[root, "copy"]);
    let unpacked_dir = join(&[root, "unpacked"]);
    write_graph(&copy_dir, &scenario.copy, &scenario.copy_collections).await;
    if let Some(id) = &scenario.unreadable {
        mkdir(&join(&[&copy_dir, "entries", &format!("{id}.md")]), MkdirOptions::RECURSIVE).await.unwrap();
    }
    write_graph(&unpacked_dir, &scenario.file, &collections.iter().map(|c| named(&c.id, &c.name)).collect::<Vec<_>>()).await;
    let mut entry_ids: Vec<String> = scenario.file.iter().map(|doc| doc.id.clone()).collect();
    sort::sort(&mut entry_ids);
    let unpacked = UnpackedGraphFile {
        graph: UnpackedGraphRecord {
            name: "Legal".to_owned(),
            description: String::new(),
            subject: String::new(),
            prompts: KnowledgeGraphPrompts::Neutral,
        },
        entry_ids,
        counts: UnpackedGraphCounts { entries: scenario.file.len() as i64, collections: collections.len() as i64, concepts: 420 },
        source_lineage_id: None,
        lineage_id: scenario.lineage_id.map(str::to_owned),
        exported_at: scenario.exported_at.map(str::to_owned),
        collections,
    };
    let profiles = scenario.profiles;
    let options = ComputeUpdatePreviewOptions {
        appdir: root.to_owned(),
        copy_dir,
        unpacked_dir,
        unpacked,
        baseline: scenario.baseline,
        profiles_for: Rc::new(move |id| profiles.get(id).cloned().unwrap_or_default()),
        concepts_before: 300,
    };
    compute_update_preview(options).await
}

fn as_json(value: &impl Serialize) -> Value {
    json::to_value(value)
}

fn profile(id: &str, name: &str) -> KnowledgeProfileRef {
    json::from_value(json!({ "id": id, "name": name })).unwrap()
}

/// Source collection ids (in the file) and the copy's ids for them.
struct Ids {
    src_contracts: String,
    src_customers: String,
    src_suppliers: String,
    src_drafts: String,
    src_evidence: String,
    contracts: String,
    customers: String,
    drafts: String,
    evidence: String,
    mine: String,
}
fn collection_ids() -> Ids {
    Ids {
        src_contracts: cid("srccontr"),
        src_customers: cid("srccustom"),
        src_suppliers: cid("srcsuppl"),
        src_drafts: cid("srcdrafts"),
        src_evidence: cid("srcevid"),
        contracts: cid("contracts"),
        customers: cid("customers"),
        drafts: cid("drafts"),
        evidence: cid("evidence"),
        mine: cid("mine"),
    }
}

#[rt::test]
async fn an_exact_copy_every_row_of_the_comparison_table_with_collections_profiles_and_both_choices_outcomes() {
    let root = temp_dir("kg-update-preview-");
    let c = collection_ids();
    let same = Doc::new("same", "Same").within(&[&c.contracts]);
    let filechg = Doc::new("filechg", "Changed in file").body("Intro.\n\nOld clause.\n\nOutro.\n");
    let herechg = Doc::new("herechg", "Edited here");
    let bothchg = Doc { kind: Some("note"), ..Doc::new("bothchg", "Both changed") };
    let alike = Doc::new("alike", "Changed alike").body("v1\n");
    let moved = Doc::new("moved", "Moved").within(&[&c.contracts]);
    let filed = Doc::new("filed", "Filed here").within(&[&c.contracts]);
    let deleted = Doc::new("deleted", "Deleted here");
    let removed = Doc::new("removed", "Removed in file").within(&[&c.drafts]);
    let gone = Doc::new("gone", "Gone from both");
    let received = [&same, &filechg, &herechg, &bothchg, &alike, &moved, &filed, &deleted, &removed, &gone].map(Doc::clone);
    let received_collections =
        [named(&c.contracts, "Contracts"), named(&c.customers, "Customers"), named(&c.drafts, "Drafts"), named(&c.evidence, "Evidence")];
    let mapping =
        [(&c.src_contracts, &c.contracts), (&c.src_customers, &c.customers), (&c.src_drafts, &c.drafts), (&c.src_evidence, &c.evidence)];
    let baseline = baseline_for(root.path(), &received, &received_collections, &mapping, "2026-12-01T09:00:00.000Z").await;
    let (sales, personal) = (profile("sp_sales", "Sales"), profile("sp_personal", "Personal"));
    let scenario = Scenario {
        baseline: Some(baseline),
        copy_collections: [received_collections.to_vec(), vec![named(&c.mine, "Mine")]].concat(),
        copy: vec![
            same.clone(),
            filechg.clone(),
            Doc { title: Some("Edited here (my title)".to_owned()), ..herechg.clone() },
            Doc { author: Some("Partner"), ..bothchg.clone() },
            alike.body("v2\n"),
            moved.clone(),
            filed.within(&[&c.contracts, &c.mine]),
            removed.clone(),
            Doc::new("own", "Own note").body(&"x".repeat(130_000)).within(&[&c.evidence, &c.mine]),
            Doc::new("ownsmall", "Another own note"),
        ],
        file_collections: vec![named(&c.src_contracts, "Contracts"), named(&c.src_customers, "Clients"), named(&c.src_suppliers, "Suppliers")],
        file: vec![
            same.clone(),
            filechg.body("Intro.\n\nNew clause.\n\nOutro.\n"),
            herechg.clone(),
            Doc { kind: Some("contract"), ..bothchg.clone() },
            alike.body("v2\n"),
            moved.within(&[&c.customers]),
            filed.clone(),
            deleted.clone(),
            Doc::new("added", "Added in file"),
        ],
        profiles: [(c.drafts.clone(), vec![sales.clone()]), (c.mine.clone(), vec![personal.clone()]), (c.customers.clone(), vec![sales.clone()])].into(),
        ..Scenario::default()
    };
    let ComputedUpdatePreview { preview: result, plan } = preview(root.path(), scenario).await;
    let (sales, personal) = (as_json(&sales), as_json(&personal));

    assert!(result.exact);
    assert!(!result.older);
    assert!(!result.nothing_to_update);
    assert_eq!(as_json(&result.file), json!({ "graphName": "Legal", "exportedAt": "2026-12-10T09:00:00.000Z" }));
    assert_eq!(as_json(&result.last_received), json!({ "exportedAt": "2026-12-01T09:00:00.000Z", "at": "2026-12-01T12:00:00.000Z" }));

    assert_eq!(as_json(&result.file_changes.added), json!({ "count": 1, "items": [{ "id": eid("added"), "title": "Added in file" }] }));
    assert_eq!(as_json(&result.file_changes.removed), json!({ "count": 1, "items": [{ "id": eid("removed"), "title": "Removed in file" }] }));
    assert_eq!(
        as_json(&result.file_changes.updated),
        json!({
            "count": 3,
            "items": [
                { "id": eid("bothchg"), "title": "Both changed", "changedIn": "both", "fields": ["kind", "author"], "body": null },
                {
                    "id": eid("filechg"),
                    "title": "Changed in file",
                    "changedIn": "file",
                    "fields": ["body"],
                    "body": {
                        "parts": [
                            { "kind": "same", "paragraphs": 1 },
                            { "kind": "removed", "text": "Old clause." },
                            { "kind": "added", "text": "New clause." },
                            { "kind": "same", "paragraphs": 1 }
                        ],
                        "truncated": false
                    }
                },
                { "id": eid("moved"), "title": "Moved", "changedIn": "file", "fields": ["collections"], "body": null }
            ]
        })
    );
    assert_eq!(
        as_json(&result.local_changes.edited),
        json!({
            "count": 1,
            "items": [{
                "id": eid("herechg"), "title": "Edited here", "changedIn": "here", "fields": ["title"], "titleHere": "Edited here (my title)", "body": null
            }]
        })
    );
    assert_eq!(as_json(&result.local_changes.deleted), json!({ "count": 1, "items": [{ "id": eid("deleted"), "title": "Deleted here" }] }));
    assert_eq!(
        as_json(&result.local_changes.own),
        json!({ "count": 2, "items": [{ "id": eid("ownsmall"), "title": "Another own note" }, { "id": eid("own"), "title": "Own note" }] })
    );

    let suppliers_id = plan.collections[&c.src_suppliers].clone();
    assert_eq!(
        as_json(&result.file_changes.collections),
        json!({
            "added": [{ "id": null, "name": "Suppliers", "profiles": [] }],
            "renamed": [{ "id": c.customers, "name": "Clients", "nameHere": "Customers", "profiles": [sales] }],
            "removed": [
                { "id": c.drafts, "name": "Drafts", "profiles": [sales] },
                { "id": c.evidence, "name": "Evidence", "profiles": [] }
            ]
        })
    );
    assert_eq!(as_json(&result.local_changes.collections), json!([{ "id": c.mine, "name": "Mine", "profiles": [personal] }]));

    // 10 entries here; the file has 9; 2 of them are the copy's own (the big one is 3 myKG tasks).
    assert_eq!(
        as_json(&result.outcomes.keep_own),
        json!({
            "entries": { "before": 10, "after": 11 },
            "concepts": { "before": 300, "after": 420 },
            "linking": { "entries": 2, "tasks": 4 },
            "collectionsRemoved": [{ "id": c.drafts, "name": "Drafts", "profiles": [sales] }],
            "entriesRemoved": 1
        })
    );
    assert_eq!(
        as_json(&result.outcomes.mirror),
        json!({
            "entries": { "before": 10, "after": 9 },
            "concepts": { "before": 300, "after": 420 },
            "linking": { "entries": 0, "tasks": 0 },
            "collectionsRemoved": [
                { "id": c.drafts, "name": "Drafts", "profiles": [sales] },
                { "id": c.evidence, "name": "Evidence", "profiles": [] },
                { "id": c.mine, "name": "Mine", "profiles": [personal] }
            ],
            "entriesRemoved": 3
        })
    );

    assert_eq!(
        plan,
        KnowledgeGraphUpdatePlan {
            file_entry_ids: ["added", "alike", "bothchg", "deleted", "filechg", "filed", "herechg", "moved", "same"].map(eid).into(),
            own_entry_ids: ["own", "ownsmall"].map(eid).into(),
            here_collection_ids: vec![c.mine],
            removed_collection_ids: vec![c.drafts, c.evidence],
            collections: [(c.src_contracts, c.contracts), (c.src_customers, c.customers), (c.src_suppliers, suppliers_id)].into(),
            source_lineage_id: Some(LINEAGE.to_owned()),
            exported_at: Some("2026-12-10T09:00:00.000Z".to_owned()),
            counts: KnowledgeGraphUpdatePlanCounts { added: 1, updated: 3, removed: 1 },
        }
    );
}

#[rt::test]
async fn a_copy_without_a_baseline_collections_matched_by_name_differences_of_unknown_origin_the_copys_extras_its_own() {
    let root = temp_dir("kg-update-preview-");
    let c = collection_ids();
    let personal = profile("sp_personal", "Personal");
    let scenario = Scenario {
        copy_collections: vec![named(&c.contracts, " contracts"), named(&c.mine, "Mine")],
        copy: vec![
            Doc::new("same", "Same").within(&[&c.contracts, &c.mine]),
            Doc::new("differs", "Differs").body("Old.\n"),
            Doc::new("onlyhere", "Only here"),
        ],
        file_collections: vec![named(&c.src_contracts, "Contracts"), named(&c.src_suppliers, "Suppliers")],
        file: vec![
            Doc::new("same", "Same").within(&[&c.contracts]),
            Doc::new("differs", "Differs").body("New.\n"),
            Doc::new("onlyfile", "Only in the file"),
        ],
        lineage_id: None,
        profiles: [(c.mine.clone(), vec![personal.clone()])].into(),
        ..Scenario::default()
    };
    let ComputedUpdatePreview { preview: result, plan } = preview(root.path(), scenario).await;
    let personal = as_json(&personal);
    let nothing = json!({ "count": 0, "items": [] });

    assert!(!result.exact);
    assert_eq!(result.last_received, None);
    assert!(!result.older);
    let ids = |docs: &[orq_api_5::api_pkg::KnowledgeGraphUpdateDoc]| docs.iter().map(|doc| doc.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&result.file_changes.added.items), [eid("onlyfile")]);
    let updated: Vec<_> = result.file_changes.updated.items.iter().map(|item| json!([item.doc.id, item.changed_in, item.fields])).collect();
    assert_eq!(updated, [json!([eid("differs"), "unknown", ["body"]])]);
    assert_eq!(as_json(&result.file_changes.removed), nothing);
    assert_eq!(as_json(&result.local_changes.edited), nothing);
    assert_eq!(as_json(&result.local_changes.deleted), nothing);
    assert_eq!(ids(&result.local_changes.own.items), [eid("onlyhere")]);
    assert_eq!(
        as_json(&result.file_changes.collections),
        json!({
            "added": [{ "id": null, "name": "Suppliers", "profiles": [] }],
            "renamed": [{ "id": c.contracts, "name": "Contracts", "nameHere": " contracts", "profiles": [] }],
            "removed": []
        })
    );
    let mine = json!([{ "id": c.mine, "name": "Mine", "profiles": [personal] }]);
    assert_eq!(as_json(&result.local_changes.collections), mine);
    assert_eq!(plan.collections[&c.src_contracts], c.contracts);
    assert!(plan.removed_collection_ids.is_empty());
    assert_eq!(plan.own_entry_ids, [eid("onlyhere")]);
    assert_eq!(plan.here_collection_ids, [c.mine]);
    assert_eq!(plan.source_lineage_id, None);
    assert_eq!(as_json(&result.outcomes.keep_own.entries), json!({ "before": 3, "after": 4 }));
    assert_eq!(as_json(&result.outcomes.mirror.collections_removed), mine);
}

#[rt::test]
async fn collection_id_for_copy_keeps_the_baselines_id_while_the_copy_has_it_and_matches_by_name_only_without_a_baseline() {
    let root = temp_dir("kg-update-preview-");
    let c = collection_ids();
    let baseline = baseline_for(root.path(), &[], &[], &[(&c.src_contracts, &c.contracts), (&c.src_drafts, &c.drafts)], "").await;
    let copy = [named(&c.contracts, "Contracts"), named(&c.mine, "Suppliers")];
    let exact = collection_id_for_copy(Some(&baseline), &copy);
    assert_eq!(exact(&named(&c.src_contracts, "Renamed")), Some(c.contracts.clone()));
    assert_eq!(exact(&named(&c.src_drafts, "Drafts")), None, "the copy deleted it");
    assert_eq!(exact(&named(&c.src_suppliers, "Suppliers")), None, "no name matching with a baseline");
    assert_eq!(exact(&named("constructor", "x")), None);

    let inexact = collection_id_for_copy(None, &copy);
    assert_eq!(inexact(&named(&c.src_contracts, "  CONTRACTS ")), Some(c.contracts));
    assert_eq!(inexact(&named(&c.src_drafts, "Drafts")), None);
}

#[rt::test]
async fn a_file_as_received_with_only_the_copys_own_additions_nothing_to_update_an_older_file_says_so() {
    let root = temp_dir("kg-update-preview-");
    let c = collection_ids();
    let (one, two) = (Doc::new("one", "One").within(&[&c.contracts]), Doc::new("two", "Two"));
    let received = vec![one.clone(), two.clone()];
    let contracts = named(&c.contracts, "Contracts");
    let mapping = [(&c.src_contracts, &c.contracts)];
    let baseline = baseline_for(root.path(), &received, std::slice::from_ref(&contracts), &mapping, "2026-12-05T00:00:00.000Z").await;
    let scenario = Scenario {
        baseline: Some(baseline),
        copy_collections: vec![contracts, named(&c.mine, "Mine")],
        copy: vec![one.within(&[&c.contracts, &c.mine]), two, Doc::new("own", "Own")],
        file_collections: vec![named(&c.src_contracts, "Contracts")],
        file: received,
        lineage_id: None,
        exported_at: Some("2026-12-04T00:00:00.000Z"),
        ..Scenario::default()
    };
    let ComputedUpdatePreview { preview: result, plan } = preview(root.path(), scenario.clone()).await;
    assert!(result.nothing_to_update);
    assert!(result.older);
    assert_eq!(plan.source_lineage_id.as_deref(), Some(LINEAGE), "the baseline's lineage when the file has none");

    let mut without_two = scenario.clone();
    without_two.copy.retain(|doc| doc.id != eid("two"));
    let deleted = preview(root.path(), without_two).await;
    assert!(!deleted.preview.nothing_to_update, "a file's document deleted here is a change");

    let newer = preview(root.path(), Scenario { exported_at: Some("2026-12-06T00:00:00.000Z"), ..scenario }).await;
    assert!(!newer.preview.older);
}

/// "a document of the copy that cannot be read refuses the preview: the update would lose it unsaid"
#[rt::test]
async fn a_document_of_the_copy_that_cannot_be_read_refuses_the_preview() {
    let root = temp_dir("kg-update-preview-");
    let scenario = Scenario { unreadable: Some(eid("own")), ..Scenario::default() };
    let refused = try_preview(root.path(), scenario).await.map(|_| ()).unwrap_err();
    assert_eq!(refused.code(), Some("EISDIR"));
}

/// a document's text that cannot be read is an error, not an empty text; one that is gone is empty
#[rt::test]
async fn a_documents_text_that_cannot_be_read_is_an_error() {
    let dir = temp_dir("kg-update-preview-");
    let root = dir.path();
    let (malformed, unreadable) = (eid("malformed"), eid("unreadable"));
    mkdir(&join(&[root, "entries", &format!("{unreadable}.md")]), MkdirOptions::RECURSIVE).await.unwrap();
    write_file(&join(&[root, "entries", &format!("{malformed}.md")]), "no frontmatter").await.unwrap();
    assert_eq!(read_graph_entry_body(root, root, &unreadable).await.unwrap_err().code(), Some("EISDIR"));
    read_graph_entry_body(root, root, &malformed).await.unwrap_err();
    assert_eq!(read_graph_entry_body(root, root, &eid("gone")).await.unwrap(), "");
}

#[rt::test]
async fn lists_carry_at_most_the_list_max_by_title_with_the_whole_count() {
    let root = temp_dir("kg-update-preview-");
    let n = KNOWLEDGE_GRAPH_UPDATE_LIST_MAX + 5;
    let name = |i: usize| format!("doc{i:0>4}");
    let changed: Vec<Doc> = (0..n).map(|i| Doc::new(&format!("c{}", name(i)), &format!("Changed {}", name(n - 1 - i))).body("Before.\n")).collect();
    let added = (0..n).map(|i| Doc::new(&format!("a{}", name(i)), &format!("Added {}", name(n - 1 - i))));
    let file = changed.iter().map(|doc| doc.body("After.\n")).chain(added).collect();
    let result = preview(root.path(), Scenario { copy: changed, file, ..Scenario::default() }).await.preview;
    let (added, updated) = (&result.file_changes.added, &result.file_changes.updated);
    assert_eq!(added.count, n as i64);
    assert_eq!(added.items.len(), KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
    assert_eq!(added.items[0].title, format!("Added {}", name(0)));
    assert_eq!(updated.count, n as i64);
    assert_eq!(updated.items.len(), KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
    assert_eq!(updated.items.last().unwrap().doc.title, format!("Changed {}", name(KNOWLEDGE_GRAPH_UPDATE_LIST_MAX - 1)));
    assert!(updated.items.iter().all(|item| item.body.is_some()));
}
