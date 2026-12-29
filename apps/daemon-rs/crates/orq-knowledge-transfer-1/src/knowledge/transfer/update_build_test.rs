//! Port of apps/daemon/src/knowledge/transfer/update-build.test.ts
use super::{BuildUpdatedGraphOptions, BuiltUpdatedGraph, build_updated_graph};
use crate::knowledge::store::entry_file::{ParsedEntryFile, parse_entry_file, serialize_entry_file};
use crate::knowledge::transfer::baseline::{fingerprint_knowledge_entry, read_graph_baseline};
use crate::knowledge::transfer::update_plan::{KnowledgeGraphUpdatePlan, KnowledgeGraphUpdatePlanCounts};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeEntryMeta, KnowledgeEntrySource, KnowledgeGraphUpdateMode, KnowledgeLinkState, KnowledgeSavedBy};
use orq_config_3::config_pkg::{
    KnowledgeLinkingStateRecord, empty_knowledge_linking_state, parse_knowledge_collections_config, parse_knowledge_concept_merges_file,
    parse_knowledge_linking_state, serialize_knowledge_linking_state,
};
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions, mkdir, read_file_to_string, readdir, readdir_types, rm, stat, write_file_with};
use rt::json::{self, Value};
use rt::path::{dirname, join};
use rt::testing::{TempDir, temp_dir};
use rt::Result;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

const NOW: &str = "2026-12-12T10:00:00.000Z";
const SESSION: &str = "2026-12-01T03-33-47";

// The file's entries, the copy's own ones, one the file removed and one the plan names that is gone.
const FILE_A: &str = "ke_fileaaaaaaaa";
const FILE_B: &str = "ke_filebbbbbbbb";
const OWN_A: &str = "ke_ownaaaaaaaaa";
const OWN_B: &str = "ke_ownbbbbbbbbb";
const REMOVED: &str = "ke_removedaaaaa";
const VANISHED: &str = "ke_vanishedaaaa";

// The file's collections under the copy's ids (one the copy had, one the file adds), the copy's own, and two the file removed: one an own
// entry is in, one only the file's entries are in.
const CONTRACTS: &str = "kc_contractsa";
const FILE_NOTES: &str = "kc_filenotesa";
const HERE_NOTES: &str = "kc_herenotesa";
const HERE_MINE: &str = "kc_heremineaa";
const REMOVED_KEPT: &str = "kc_removedkpt";
const REMOVED_GONE: &str = "kc_removedgon";
const SOURCE_CONTRACTS: &str = "kc_srccontrac";
const SOURCE_NOTES: &str = "kc_srcnotesaa";

fn collection(id: &str, name: &str, color: &str) -> Value {
    json!({
        "id": id, "name": name, "description": format!("About {name}"), "color": color,
        "createdAt": "2026-11-01T08:00:00.000Z", "updatedAt": "2026-11-02T08:00:00.000Z"
    })
}

fn meta(id: &str, collections: &[&str]) -> KnowledgeEntryMeta {
    KnowledgeEntryMeta {
        id: id.to_owned(),
        title: format!("Title of {id}"),
        kind: "contract".to_owned(),
        saved_at: "2026-11-01T08:00:00.000Z".to_owned(),
        updated_at: "2026-11-01T08:00:00.000Z".to_owned(),
        saved_from: KnowledgeEntrySource { by: KnowledgeSavedBy::User, ..Default::default() },
        collections: strings(collections),
        content_hash: "ab".repeat(32),
        link_state: KnowledgeLinkState::Linked,
        ..Default::default()
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// Private, as the unpack and the store leave a graph directory.
async fn put(path: impl AsRef<str>, content: impl AsRef<[u8]>) {
    mkdir(&dirname(path.as_ref()), MkdirOptions { recursive: true, mode: 0o700 }).await.unwrap();
    write_file_with(path.as_ref(), content, WriteFileOptions::new().mode(0o600)).await.unwrap();
}

/// `extra`: more frontmatter lines, as a newer build would leave them.
async fn put_entry(graph_dir: &str, entry: KnowledgeEntryMeta, body: &str, extra: &str) {
    let text = serialize_entry_file(&entry, &Default::default(), body).unwrap().replacen("\n---\n", &format!("\n{extra}---\n"), 1);
    put(join(&[graph_dir, "entries", &format!("{}.md", entry.id)]), text).await;
}

/// Every file under `root`, by relative path: its bytes and mode.
async fn snapshot(root: &str) -> BTreeMap<String, (String, u32)> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![String::new()];
    while let Some(dir) = dirs.pop() {
        for item in readdir_types(&join(&[root, &dir])).await.unwrap() {
            let rel = join(&[&dir, &item.name]);
            let path = join(&[root, &rel]);
            if item.is_directory() {
                dirs.push(rel);
            } else {
                out.insert(rel, (read_file_to_string(&path).await.unwrap(), mode_of(&path).await));
            }
        }
    }
    out
}

async fn mode_of(path: &str) -> u32 {
    (stat(path).await.unwrap().mode & 0o777) as u32
}

async fn read_entry(graph_dir: &str, id: &str) -> ParsedEntryFile {
    parse_entry_file(&read_file_to_string(&join(&[graph_dir, "entries", &format!("{id}.md")])).await.unwrap(), id).unwrap()
}
async fn read_json(dir: &str, name: &str) -> Value {
    json::parse(&read_file_to_string(&join(&[dir, name])).await.unwrap()).unwrap()
}

struct Fixture {
    _root: TempDir,
    appdir: String,
    copy_dir: String,
    dir: String,
    plan: KnowledgeGraphUpdatePlan,
}
impl Fixture {
    async fn build(&self, mode: KnowledgeGraphUpdateMode) -> BuiltUpdatedGraph {
        self.try_build(mode).await.unwrap()
    }
    async fn try_build(&self, mode: KnowledgeGraphUpdateMode) -> Result<BuiltUpdatedGraph> {
        let options = BuildUpdatedGraphOptions {
            appdir: self.appdir.clone(),
            copy_dir: self.copy_dir.clone(),
            dir: self.dir.clone(),
            plan: self.plan.clone(),
            mode,
            now: Date::parse(NOW),
        };
        build_updated_graph(options).await
    }
}

/// A copy (its own entries and collections, merges it undid) and a newer file unpacked for it (the copy's collection ids applied), with the
/// plan a preview would make for them.
async fn fixture() -> Fixture {
    let root = temp_dir("kg-update-build-");
    let appdir = root.join("appdir");
    let copy_dir = join(&[&appdir, "graphs", "kg_copyaaaaaa"]);
    let dir = join(&[&appdir, "graphs", ".transfer-update"]);
    let state = |session: &str| KnowledgeLinkingStateRecord { session: Some(session.to_owned()), ..empty_knowledge_linking_state() };

    // The copy.
    let collections = json!({
        "version": 1,
        "collections": [
            collection(CONTRACTS, "Contracts", "chart-2"),
            collection(HERE_NOTES, "notes", "chart-5"),
            collection(HERE_MINE, "Mine", "chart-2"),
            collection(REMOVED_KEPT, "Old kept", "chart-2"),
            collection(REMOVED_GONE, "Old gone", "chart-2")
        ]
    });
    put(join(&[&copy_dir, "collections.json"]), json::stringify(&collections)).await;
    let edited = KnowledgeEntryMeta { title: "Edited here".to_owned(), ..meta(FILE_A, &[CONTRACTS, HERE_NOTES, REMOVED_GONE]) };
    put_entry(&copy_dir, edited, "A body edited here.\n", "").await;
    put_entry(&copy_dir, meta(FILE_B, &[HERE_MINE]), "B body.\n", "").await;
    let saved_from = KnowledgeEntrySource { by: KnowledgeSavedBy::Agent, session_id: Some("chat-1".to_owned()), ..Default::default() };
    let own = KnowledgeEntryMeta { saved_from, ..meta(OWN_A, &[REMOVED_KEPT, HERE_MINE]) };
    put_entry(&copy_dir, own, "My own note.\n", "linkContext: 3\nfuture:\n  x: 1\n").await;
    let failed = KnowledgeEntryMeta { link_state: KnowledgeLinkState::Failed, ..meta(OWN_B, &[]) };
    put_entry(&copy_dir, failed, "Another own note.\n", "").await;
    put_entry(&copy_dir, meta(REMOVED, &[CONTRACTS]), "Removed in the file.\n", "").await;
    put(join(&[&copy_dir, "state.json"]), serialize_knowledge_linking_state(&state("2026-11-01T00-00-00"), None)).await;
    let merges = json!({
        "version": 1,
        "merges": [],
        "rejected": [
            { "id": "cm_undone1", "type": "Party", "concepts": ["party-acme", "party-acme-inc"], "rejectedAt": "2026-12-05T00:00:00.000Z" },
            { "id": "cm_shared", "type": "Party", "concepts": ["party-x", "party-y"], "rejectedAt": "2026-11-05T00:00:00.000Z" }
        ]
    });
    put(join(&[&copy_dir, "concept-merges.json"]), json::stringify(&merges)).await;

    // The file, as `unpack_graph_file` leaves it.
    let collections = json!({
        "version": 1,
        "collections": [collection(CONTRACTS, "Contracts", "chart-1"), collection(FILE_NOTES, "Notes", "chart-3")],
        "future": true
    });
    put(join(&[&dir, "collections.json"]), json::stringify(&collections)).await;
    put_entry(&dir, meta(FILE_A, &[CONTRACTS, FILE_NOTES]), "A body from the file.\n\nSecond paragraph.\n", "linkContext: 2\n").await;
    let pending = KnowledgeEntryMeta { content_hash: "cd".repeat(32), link_state: KnowledgeLinkState::Pending, ..meta(FILE_B, &[]) };
    put_entry(&dir, pending, "B body from the file.\n", "").await;
    let state = KnowledgeLinkingStateRecord { pending_entry_ids: strings(&[FILE_B]), pending_since: None, ..state(SESSION) };
    put(join(&[&dir, "state.json"]), serialize_knowledge_linking_state(&state, None)).await;
    let output = join(&[&dir, "mykg", "mykg_sessions", SESSION, "output"]);
    put(join(&[&output, "nodes.jsonl"]), "{\"id\":\"party-acme\"}\n").await;
    put(join(&[&output, "edges.jsonl"]), "").await;
    let merges = json!({
        "version": 1,
        "merges": [
            {
                "id": "cm_again", "type": "Party", "into": "party-acme", "merged": ["party-acme-inc", "party-acme-llc"], "similarity": 0.9,
                "createdAt": "", "note": "kept field"
            },
            { "id": "cm_fine", "type": "Party", "into": "party-acme", "merged": ["party-acme-llc"], "similarity": 0.9, "createdAt": "" }
        ],
        "rejected": [
            { "id": "cm_shared", "type": "Party", "concepts": ["party-x", "party-y"], "rejectedAt": "2026-11-05T00:00:00.000Z" },
            "unreadable"
        ],
        "future": { "kept": true }
    });
    put(join(&[&dir, "concept-merges.json"]), json::stringify(&merges)).await;

    let plan = KnowledgeGraphUpdatePlan {
        file_entry_ids: strings(&[FILE_A, FILE_B]),
        own_entry_ids: strings(&[OWN_B, OWN_A, VANISHED]),
        here_collection_ids: strings(&[HERE_NOTES, HERE_MINE]),
        removed_collection_ids: strings(&[REMOVED_KEPT, REMOVED_GONE]),
        collections: [(SOURCE_CONTRACTS, CONTRACTS), (SOURCE_NOTES, FILE_NOTES)].map(|(source, local)| (source.to_owned(), local.to_owned())).into(),
        source_lineage_id: Some("kl_sourceaaaaaa".to_owned()),
        exported_at: Some("2026-12-11T09:00:00.000Z".to_owned()),
        counts: KnowledgeGraphUpdatePlanCounts { added: 0, updated: 2, removed: 1 },
    };
    Fixture { _root: root, appdir, copy_dir, dir, plan }
}

/// The baseline an update must write: the file's entries as the file has them, fingerprinted over the source's collections.
async fn expected_baseline_entries(dir: &str, plan: &KnowledgeGraphUpdatePlan) -> IndexMap<String, String> {
    let source_of: HashMap<&String, &String> = plan.collections.iter().map(|(source, local)| (local, source)).collect();
    let mut out = IndexMap::new();
    for id in &plan.file_entry_ids {
        let entry = read_entry(dir, id).await;
        out.insert(id.clone(), fingerprint_knowledge_entry(&entry.meta, |local| source_of.get(&local.to_owned()).map(ToString::to_string)));
    }
    out
}

#[rt::test]
async fn keep_own_the_copys_own_entries_come_in_unchanged_but_waiting_to_be_linked_and_only_they_are_listed_to_be_linked() {
    let f = fixture().await;
    let copy_before = snapshot(&f.copy_dir).await;

    assert_eq!(f.build(KnowledgeGraphUpdateMode::KeepOwn).await, BuiltUpdatedGraph { linking: 2 });

    let (in_copy, built) = (read_entry(&f.copy_dir, OWN_A).await, read_entry(&f.dir, OWN_A).await);
    assert_eq!(built.meta, KnowledgeEntryMeta { link_state: KnowledgeLinkState::Pending, ..in_copy.meta });
    assert_eq!(in_copy.extra.len(), 2);
    assert_eq!(built.extra, in_copy.extra);
    assert_eq!(built.body, in_copy.body);
    assert_eq!(read_entry(&f.dir, OWN_B).await.meta.link_state, KnowledgeLinkState::Pending);
    let mut names = readdir(&join(&[&f.dir, "entries"])).await.unwrap();
    names.sort();
    assert_eq!(names, [FILE_A, FILE_B, OWN_A, OWN_B].map(|id| format!("{id}.md")));

    let state = parse_knowledge_linking_state(&read_json(&f.dir, "state.json").await).unwrap();
    assert_eq!(state.session.as_deref(), Some(SESSION));
    assert_eq!(state.pending_entry_ids, [FILE_B, OWN_B, OWN_A]);
    assert_eq!(state.pending_since.as_deref(), Some(NOW));

    for (path, (_, mode)) in snapshot(&f.dir).await {
        if path.starts_with("entries/") || path.ends_with(".json") {
            assert_eq!(mode, 0o600, "{path}");
        }
    }
    assert_eq!(snapshot(&f.copy_dir).await, copy_before);
}

#[rt::test]
async fn keep_own_collections_created_here_keep_their_memberships_on_the_files_entries_a_clashing_name_is_numbered_a_removed_one_stays_only_while_an_own_entry_is_in_it()
{
    let f = fixture().await;
    let (a_before, b_before) = (read_entry(&f.dir, FILE_A).await, read_entry(&f.dir, FILE_B).await);
    let copy_before = snapshot(&f.copy_dir).await;

    f.build(KnowledgeGraphUpdateMode::KeepOwn).await;

    let raw = read_json(&f.dir, "collections.json").await;
    assert_eq!(raw["future"], true);
    let file = parse_knowledge_collections_config(&raw).unwrap();
    assert!(file.rejected.is_empty());
    let shown: Vec<_> = file.collections.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.color.as_str())).collect();
    assert_eq!(
        shown,
        [
            (CONTRACTS, "Contracts", "chart-1"),
            (FILE_NOTES, "Notes", "chart-3"),
            (HERE_NOTES, "notes (2)", "chart-5"),
            (HERE_MINE, "Mine", "chart-2"),
            (REMOVED_KEPT, "Old kept", "chart-2"),
        ]
    );
    let mine = file.collections.iter().find(|c| c.id == HERE_MINE).unwrap();
    assert_eq!(json::to_value(mine), collection(HERE_MINE, "Mine", "chart-2"));

    // The file's entries gain the copy's memberships in kept collections, nothing else of theirs changes.
    let a = read_entry(&f.dir, FILE_A).await;
    assert_eq!(a.meta, KnowledgeEntryMeta { collections: strings(&[CONTRACTS, FILE_NOTES, HERE_NOTES]), ..a_before.meta });
    assert_eq!(a.extra, a_before.extra);
    assert_eq!(a.body, a_before.body);
    let b = read_entry(&f.dir, FILE_B).await;
    assert_eq!(b.meta, KnowledgeEntryMeta { collections: strings(&[HERE_MINE]), ..b_before.meta });
    assert_eq!(b.body, b_before.body);

    assert_eq!(snapshot(&f.copy_dir).await, copy_before);
}

#[rt::test]
async fn keep_own_merges_undone_in_the_copy_stay_undone_and_the_files_merges_they_forbid_are_dropped() {
    let f = fixture().await;

    f.build(KnowledgeGraphUpdateMode::KeepOwn).await;

    let raw = read_json(&f.dir, "concept-merges.json").await;
    assert_eq!(raw["future"], json!({ "kept": true }));
    let merges = parse_knowledge_concept_merges_file(&raw).unwrap();
    assert_eq!(merges.merges.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["cm_fine"]);
    let rejected: Vec<_> = merges.rejected.iter().map(|r| (r.id.as_str(), r.concepts.clone())).collect();
    assert_eq!(rejected, [("cm_shared", strings(&["party-x", "party-y"])), ("cm_undone1", strings(&["party-acme", "party-acme-inc"]))]);
    assert_eq!(merges.unreadable.rejected, [json!("unreadable")]);
}

/// keep-own: a merge undone in the copy stays undone when the file's concepts have other ids
#[rt::test]
async fn keep_own_a_merge_undone_in_the_copy_stays_undone_when_the_files_concepts_have_other_ids() {
    let f = fixture().await;
    let state = KnowledgeLinkingStateRecord { session: Some(SESSION.into()), ..empty_knowledge_linking_state() };
    put(join(&[&f.copy_dir, "state.json"]), serialize_knowledge_linking_state(&state, None)).await;
    let undone = json!({
        "id": "cm_undone2", "type": "Party", "concepts": ["party-globex", "party-globexltd"], "names": ["Globex", "Globex Ltd."], "rejectedAt": ""
    });
    // Undone by a build that stored no names: one is in the copy's graph, the other only in a check.
    let mut unnamed = json!({ "id": "cm_undone3", "type": "Party", "concepts": ["party-initech", "party-initechinc"], "rejectedAt": "" });
    let check = json!({
        "a": "party-initechinc", "b": "party-other", "type": "Party", "nameA": "Initech Inc.", "nameB": "Other", "same": false, "keep": null,
        "reason": "", "similarity": 0.9, "checkedAt": ""
    });
    let merges = json!({ "version": 1, "merges": [], "rejected": [undone, unnamed], "checks": [check] });
    put(join(&[&f.copy_dir, "concept-merges.json"]), json::stringify(&merges)).await;
    let in_copy = [("party-initech", "Party", "Initech")];
    let in_file = [
        ("party-1", "Party", "GLOBEX"),
        ("party-2", "Party", "Globex Ltd"),
        ("party-3", "Party", "Globex Group"),
        ("brand-1", "Brand", "Globex Ltd"),
        ("party-4", "Party", "Initech"),
        ("party-5", "Party", "Initech Inc"),
    ];
    for (graph_dir, nodes) in [(&f.copy_dir, &in_copy[..]), (&f.dir, &in_file[..])] {
        let node = |(id, r#type, name): &(&str, &str, &str)| {
            json::stringify(&json!({ "id": id, "type": r#type, "attributes": { "name": { "value": name, "confidence": 1 } } }))
        };
        let nodes: Vec<String> = nodes.iter().map(node).collect();
        put(join(&[graph_dir, "mykg", "mykg_sessions", SESSION, "output", "nodes.jsonl"]), nodes.join("\n")).await;
    }
    let merge = |id: &str, into: &str, merged: &[&str]| json!({ "id": id, "type": "Party", "into": into, "merged": merged, "similarity": 0.9, "createdAt": "" });
    let merges = [
        merge("cm_again", "party-2", &["party-3", "party-1"]),
        merge("cm_again_unnamed", "party-4", &["party-5"]),
        merge("cm_fine", "party-1", &["party-3", "brand-1"]),
    ];
    put(join(&[&f.dir, "concept-merges.json"]), json::stringify(&json!({ "version": 1, "merges": merges }))).await;

    f.build(KnowledgeGraphUpdateMode::KeepOwn).await;

    let file = parse_knowledge_concept_merges_file(&read_json(&f.dir, "concept-merges.json").await).unwrap();
    assert_eq!(file.merges.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["cm_fine"]);
    unnamed["names"] = json!(["Initech", "Initech Inc."]);
    assert_eq!(json::to_value(&file.rejected), json!([undone, unnamed]));
}

/// keep-own: a merge undone in the copy that the file lists without its concepts' names gets the copy's names
#[rt::test]
async fn keep_own_an_undone_merge_the_file_lists_without_names_gets_the_copys_names() {
    let f = fixture().await;
    let undone = json!({
        "id": "cm_shared", "type": "Party", "concepts": ["party-x", "party-y"], "names": ["X", "Y"], "rejectedAt": "2026-11-05T00:00:00.000Z"
    });
    let merges = json!({ "version": 1, "merges": [], "rejected": [undone] });
    put(join(&[&f.copy_dir, "concept-merges.json"]), json::stringify(&merges)).await;

    f.build(KnowledgeGraphUpdateMode::KeepOwn).await;

    let file = parse_knowledge_concept_merges_file(&read_json(&f.dir, "concept-merges.json").await).unwrap();
    assert_eq!(json::to_value(&file.rejected), json!([undone]));
}

#[rt::test]
async fn both_choices_write_a_baseline_of_exactly_the_files_entries_as_the_file_has_them_over_the_sources_collections() {
    for mode in [KnowledgeGraphUpdateMode::KeepOwn, KnowledgeGraphUpdateMode::Mirror] {
        let f = fixture().await;
        let expected = expected_baseline_entries(&f.dir, &f.plan).await;

        f.build(mode).await;

        let baseline = read_graph_baseline(&f.dir).await.unwrap();
        assert_eq!(baseline.entries, expected, "{mode:?}");
        assert_eq!(baseline.collections, f.plan.collections, "{mode:?}");
        assert_eq!(baseline.source_lineage_id, f.plan.source_lineage_id, "{mode:?}");
        assert_eq!(Some(baseline.exported_at), f.plan.exported_at, "{mode:?}");
        assert_eq!(baseline.received_at, NOW, "{mode:?}");
        assert_eq!(mode_of(&join(&[&f.dir, "origin.json"])).await, 0o600, "{mode:?}");
    }
}

#[rt::test]
async fn keep_own_something_of_the_copy_that_cannot_be_read_refuses_the_update_instead_of_losing_it() {
    for unreadable in [format!("entries/{OWN_A}.md"), format!("entries/{FILE_A}.md"), "collections.json".to_owned(), "concept-merges.json".to_owned()] {
        let f = fixture().await;
        // A directory in the file's place: it is there, and reading it fails.
        let path = join(&[&f.copy_dir, &unreadable]);
        rm(&path, RmOptions::default()).await.unwrap();
        mkdir(&path, MkdirOptions::RECURSIVE).await.unwrap();

        let refused = f.try_build(KnowledgeGraphUpdateMode::KeepOwn).await.expect_err(&unreadable);
        assert_eq!(refused.code(), Some("EISDIR"), "{unreadable}");
    }
}

#[rt::test]
async fn mirror_the_new_directory_is_the_file_as_unpacked_plus_the_baseline() {
    let f = fixture().await;
    let copy_before = snapshot(&f.copy_dir).await;
    let file_before = snapshot(&f.dir).await;

    assert_eq!(f.build(KnowledgeGraphUpdateMode::Mirror).await, BuiltUpdatedGraph { linking: 0 });

    let mut after = snapshot(&f.dir).await;
    assert!(after.remove("origin.json").is_some());
    assert_eq!(after, file_before);
    assert_eq!(snapshot(&f.copy_dir).await, copy_before);
}
