//! Port of apps/daemon/src/knowledge/store/store.test.ts
use super::{KnowledgeMergeNotDeleted, KnowledgeStore, KnowledgeStoreOptions};
use crate::knowledge::store::entry_file::parse_entry_file;
use crate::knowledge::store::normalize::normalize_knowledge_url;
use orq_api_5::api_pkg::{
    CreateKnowledgeCollectionRequest, KNOWLEDGE_ENTRY_MAX_BYTES, KNOWLEDGE_SAVE_MAX_ENTRIES, KNOWLEDGE_TITLE_MAX, KnowledgeCollection, KnowledgeColor,
    KnowledgeEntrySource, KnowledgeErrorCode, KnowledgeLinkState, KnowledgeMergeRequest, KnowledgeNewCollection, KnowledgeSaveItem, KnowledgeSaveRequest,
    KnowledgeSaveStatus, KnowledgeSavedBy, UpdateKnowledgeCollectionRequest, UpdateKnowledgeEntryRequest,
};
use orq_config_3::config_pkg::{knowledge_collections_path, knowledge_entries_dir, knowledge_mykg_input_dir};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChange, KnowledgeEntryChangeKind, KnowledgeEntryMirror, KnowledgeStorePort};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeError;
use rt::console::Logger;
use rt::fs::{MkdirOptions, RmOptions, mkdir, read_file_to_string, readdir, rm, write_file};
use rt::json::{self, Value};
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use rt::{Promise, Result, date, re, time};
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}
impl Warnings {
    fn any(&self, part: &str) -> bool {
        self.0.borrow().iter().any(|line| line.contains(part))
    }
}

type Changes = Rc<RefCell<Vec<KnowledgeEntryChange>>>;

struct Setup {
    appdir: TempDir,
    warnings: Rc<Warnings>,
}
fn setup() -> Setup {
    Setup { appdir: temp_dir("kg-store-"), warnings: Rc::default() }
}
impl Setup {
    async fn open(&self) -> (Rc<KnowledgeStore>, Changes) {
        let options = KnowledgeStoreOptions { appdir: self.appdir.path().to_owned(), logger: Some(self.warnings.clone()), ..Default::default() };
        let store = KnowledgeStore::open(options).await.unwrap();
        let changes = Changes::default();
        let seen = changes.clone();
        store.on_change(Rc::new(move |change| seen.borrow_mut().push(change.clone())));
        (store, changes)
    }
    fn entries(&self) -> String {
        knowledge_entries_dir(self.appdir.path(), None)
    }
    fn entry(&self, id: &str) -> String {
        join(&[&self.entries(), &format!("{id}.md")])
    }
    fn mirror(&self) -> String {
        knowledge_mykg_input_dir(self.appdir.path(), None)
    }
    fn mirror_of(&self, id: &str) -> String {
        join(&[&self.mirror(), &format!("{id}.md")])
    }
    fn collections(&self) -> String {
        knowledge_collections_path(self.appdir.path(), None)
    }
}

async fn read(path: impl AsRef<str>) -> String {
    read_file_to_string(path.as_ref()).await.unwrap()
}
async fn names(dir: impl AsRef<str>) -> Vec<String> {
    sorted(readdir(dir.as_ref()).await.unwrap())
}
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

fn item(body: &str, collections: &[&str]) -> KnowledgeSaveItem {
    KnowledgeSaveItem { body: body.to_owned(), collections: collections.iter().map(ToString::to_string).collect(), ..Default::default() }
}
fn save(entries: Vec<KnowledgeSaveItem>) -> KnowledgeSaveRequest {
    KnowledgeSaveRequest { entries, ..Default::default() }
}
fn with_new(entries: Vec<KnowledgeSaveItem>, name: &str, description: &str) -> KnowledgeSaveRequest {
    KnowledgeSaveRequest { new_collections: Some(vec![KnowledgeNewCollection { name: name.to_owned(), description: description.to_owned() }]), ..save(entries) }
}
fn named(name: &str) -> CreateKnowledgeCollectionRequest {
    CreateKnowledgeCollectionRequest { name: name.to_owned(), ..Default::default() }
}
fn in_collections(ids: &[&str]) -> UpdateKnowledgeEntryRequest {
    UpdateKnowledgeEntryRequest { collections: Some(ids.iter().map(ToString::to_string).collect()), ..Default::default() }
}
fn titled(title: &str) -> UpdateKnowledgeEntryRequest {
    UpdateKnowledgeEntryRequest { title: Some(title.to_owned()), ..Default::default() }
}
fn with_body(body: &str) -> UpdateKnowledgeEntryRequest {
    UpdateKnowledgeEntryRequest { body: Some(body.to_owned()), ..Default::default() }
}
fn with_url(url: &str) -> UpdateKnowledgeEntryRequest {
    UpdateKnowledgeEntryRequest { url: Some(Some(url.to_owned())), ..Default::default() }
}
fn merge(ids: &[&str]) -> KnowledgeMergeRequest {
    KnowledgeMergeRequest { ids: ids.iter().map(ToString::to_string).collect(), ..Default::default() }
}
fn change(kind: KnowledgeEntryChangeKind, ids: &[&str]) -> KnowledgeEntryChange {
    KnowledgeEntryChange { kind, entry_ids: ids.iter().map(ToString::to_string).collect() }
}
use KnowledgeEntryChangeKind::{Added, Deleted, Edited, Relabelled};

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: KnowledgeErrorCode) -> String {
    let error = result.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap_or_else(|| panic!("{error}"));
    assert_eq!(error.code, code, "{}", error.message);
    error.message.clone()
}

const POST: &str = "Alternatives pages convert well.\n\nWrite one per competitor: [competitor] vs [you], honest tables.";

#[rt::test]
async fn save_writes_the_entry_the_frontmatter_round_trips_and_the_mirror_carries_the_header() {
    let env = setup();
    let (store, changes) = env.open().await;
    let entry = KnowledgeSaveItem {
        title: Some("Competitor page strategy".into()),
        kind: Some("thread".into()),
        author: Some("Om Patel".into()),
        handle: Some("@om_patel5".into()),
        posted_at: Some("2026-10-11".into()),
        url: Some("https://twitter.com/om_patel5/status/123?s=20".into()),
        ..item(POST, &["SEO"])
    };
    let request = KnowledgeSaveRequest { session_id: Some("sess-1".into()), ..with_new(vec![entry], "SEO", "Search engines") };
    let outcome = store.save(request).await.unwrap();
    assert_eq!(outcome.created_collections.len(), 1);
    let seo = &outcome.created_collections[0];
    assert!(re!("^kc_[a-z2-7]{10}$").test(&seo.id));
    assert_eq!(seo.color, KnowledgeColor::Chart1);
    assert_eq!(outcome.results.len(), 1);
    let result = &outcome.results[0];
    let id = &result.entry_id;
    assert_eq!(result.status, KnowledgeSaveStatus::Saved);
    assert!(re!("^ke_[a-z2-7]{12}$").test(id));
    assert_eq!(result.collections, [seo.id.clone()]);
    assert_eq!(result.citation, format!("[Competitor page strategy · @om_patel5](orquester-knowledge:entry/{id})"));
    assert_eq!(*changes.borrow(), [change(Added, &[id])]);

    let meta = store.get_meta(id).unwrap();
    assert_eq!(meta.handle.as_deref(), Some("om_patel5"));
    assert_eq!(meta.link_state, KnowledgeLinkState::Pending);
    assert_eq!(meta.saved_from, KnowledgeEntrySource { by: KnowledgeSavedBy::Agent, session_id: Some("sess-1".into()) });
    assert_eq!(store.get_entry(id).await.unwrap().unwrap().body, POST);

    let file = read(env.entry(id)).await;
    assert!(file.starts_with("---\n"));
    assert_eq!(parse_entry_file(&file, id).unwrap().body, POST);

    let mirror = read(env.mirror_of(id)).await;
    for metadata in ["Om Patel", "@om_patel5", "thread", "2026-10-11", "Competitor page strategy"] {
        assert!(mirror.contains(metadata), "{metadata}");
    }
    assert!(mirror.contains(POST), "the body reaches myKG verbatim");
    assert!(!mirror.contains(&seo.id) && !mirror.contains("SEO"));

    // Reopen: the same entries and collections load from disk.
    let (again, _) = env.open().await;
    assert_eq!(again.get_meta(id), Some(meta));
    assert_eq!(again.list_collections(), store.list_collections());
}

#[rt::test]
async fn the_mirror_keeps_a_handle_when_the_author_and_other_metadata_are_absent() {
    let env = setup();
    let (store, _) = env.open().await;
    store.create_collection(named("Notes")).await.unwrap();
    let entry = KnowledgeSaveItem { handle: Some("abc".into()), ..item("Another one entirely.", &["Notes"]) };
    let outcome = store.save(save(vec![entry])).await.unwrap();
    assert!(read(env.mirror_of(&outcome.results[0].entry_id)).await.contains("@abc"));
}

#[rt::test]
async fn unknown_collections_are_refused_with_the_valid_names_and_nothing_is_written() {
    let env = setup();
    let (store, changes) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    store.create_collection(named("Ads")).await.unwrap();
    let request = with_new(vec![item("first fine item", &["SEO"]), item("second item", &["Marketing"])], "SaaS", "Running SaaS");
    let message = refused(store.save(request).await, KnowledgeErrorCode::UnknownCollection);
    assert!(message.contains(r#""SEO", "Ads", "SaaS""#), "{message}");
    assert_eq!(store.list_meta().len(), 0);
    assert_eq!(store.list_collections().len(), 2);
    assert!(names(env.entries()).await.is_empty());
    assert!(changes.borrow().is_empty());
}

/// a title derived from a long first line never ends in half an emoji
#[rt::test]
async fn a_title_derived_from_a_long_first_line_never_ends_in_half_an_emoji() {
    let env = setup();
    let (store, _) = env.open().await;
    // The emoji's first half is the last unit that fits before the "…".
    let line = format!("{}😀 and more", "a".repeat(78));
    store.save(with_new(vec![item(&line, &["SEO"])], "SEO", "Search")).await.unwrap();
    assert_eq!(store.list_meta()[0].title, format!("{}…", "a".repeat(78)));
}

#[rt::test]
async fn limits_use_the_contracts_codes() {
    use KnowledgeErrorCode::{CollectionExists, Invalid, NotFound, TooLarge};
    let env = setup();
    let (store, _) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    refused(store.save(save(vec![])).await, Invalid);
    let many = (0..=KNOWLEDGE_SAVE_MAX_ENTRIES).map(|i| item(&format!("b{i}"), &["SEO"])).collect();
    refused(store.save(save(many)).await, TooLarge);
    refused(store.save(save(vec![item(&"x".repeat(KNOWLEDGE_ENTRY_MAX_BYTES + 1), &["SEO"])])).await, TooLarge);
    refused(store.save(save(vec![item("   ", &["SEO"])])).await, Invalid);
    refused(store.save(save(vec![item("ok", &[])])).await, Invalid);
    refused(store.save(save(vec![KnowledgeSaveItem { title: Some("t".repeat(201)), ..item("ok", &["SEO"]) }])).await, Invalid);
    refused(store.save(save(vec![KnowledgeSaveItem { url: Some("ftp://x".into()), ..item("ok", &["SEO"]) }])).await, Invalid);
    refused(store.save(save(vec![KnowledgeSaveItem { posted_at: Some("last week".into()), ..item("ok", &["SEO"]) }])).await, Invalid);
    refused(store.save(with_new(vec![item("ok", &["New"])], "New", "")).await, Invalid);
    refused(store.create_collection(named("seo")).await, CollectionExists);
    refused(store.create_collection(named(&"x".repeat(61))).await, Invalid);
    let rename = UpdateKnowledgeCollectionRequest { name: Some("y".into()), ..Default::default() };
    refused(store.update_collection("kc_aaaaaaaaaa", rename).await, NotFound);
}

#[rt::test]
async fn dedup_same_url_same_normalized_text_near_identical_text_new_collections_are_unioned_in() {
    let env = setup();
    let (store, changes) = env.open().await;
    let seo = store.create_collection(named("SEO")).await.unwrap().id;
    let ads = store.create_collection(named("Ads")).await.unwrap().id;
    let saas = store.create_collection(named("SaaS")).await.unwrap().id;
    let long = (0..60).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let at = |url: &str, item: KnowledgeSaveItem| KnowledgeSaveItem { url: Some(url.to_owned()), ..item };
    let first = store.save(save(vec![at("https://www.x.com/om/status/42/?utm_source=a", item(POST, &["SEO"])), item(&long, &[&seo])])).await.unwrap();
    let (a, b) = (&first.results[0].entry_id, &first.results[1].entry_id);
    changes.borrow_mut().clear();

    let second = store
        .save(save(vec![
            at("http://twitter.com/someone/status/42?s=20&t=abc", item("Entirely different text", &["Ads"])),
            item(&format!("  {}  ", POST.replacen("\n\n", "\n   \n", 1)), &["SEO"]),
            item(&long.replace("word59", "word59 extra"), &["SaaS"]),
        ]))
        .await
        .unwrap();
    let got: Vec<_> = second.results.iter().map(|result| (result.status, &result.entry_id)).collect();
    assert_eq!(got, [(KnowledgeSaveStatus::Duplicate, a), (KnowledgeSaveStatus::Duplicate, a), (KnowledgeSaveStatus::Duplicate, b)]);
    assert_eq!(store.get_meta(a).unwrap().collections, [seo.clone(), ads.clone()]);
    assert_eq!(store.get_meta(b).unwrap().collections, [seo.clone(), saas.clone()]);
    assert_eq!(second.results[0].collections, [seo, ads.clone()]);
    assert_eq!(*changes.borrow(), [change(Relabelled, &[a, b])]);
    assert_eq!(store.list_meta().len(), 2);

    // Inside one request: the later copy is a duplicate of the earlier new entry.
    changes.borrow_mut().clear();
    let idea = "A fresh idea about pricing pages";
    let third = store.save(save(vec![item(idea, &["SaaS"]), item(idea, &["Ads"])])).await.unwrap();
    assert_eq!(third.results[0].status, KnowledgeSaveStatus::Saved);
    assert_eq!(third.results[1].status, KnowledgeSaveStatus::Duplicate);
    assert_eq!(third.results[1].entry_id, third.results[0].entry_id);
    assert_eq!(store.get_meta(&third.results[0].entry_id).unwrap().collections, [saas, ads]);
    assert_eq!(*changes.borrow(), [change(Added, &[&third.results[0].entry_id])]);

    // Not near-identical: a substantially different text is a new entry.
    let backwards = long.split(' ').rev().collect::<Vec<_>>().join(" ");
    let fourth = store.save(save(vec![item(&format!("{long} {backwards}"), &["SEO"])])).await.unwrap();
    assert_eq!(fourth.results[0].status, KnowledgeSaveStatus::Saved);
}

/// "linkContext: absent reads null; recorded in the frontmatter, it survives relabels and a reopen; no change event"
#[rt::test]
async fn link_context_absent_reads_none_recorded_it_survives_relabels_and_a_reopen_no_change_event() {
    let env = setup();
    let (store, changes) = env.open().await;
    let entry = KnowledgeSaveItem { title: Some("Alt pages".into()), ..item(POST, &["SEO"]) };
    let id = store.save(with_new(vec![entry], "SEO", "Search")).await.unwrap().results[0].entry_id.clone();
    assert_eq!(store.link_context(&id), None, "an entry linked before neighbour context has none");
    assert_eq!(store.link_context("ke_000000000000"), None);
    changes.borrow_mut().clear();
    store.set_link_context(&[id.clone(), "ke_000000000000".into()], 1).await.unwrap();
    assert_eq!(store.link_context(&id), Some(1));
    assert!(changes.borrow().is_empty(), "nothing to re-link or re-index");
    let path = env.entry(&id);
    assert!(read(&path).await.contains("\nlinkContext: 1\n"));
    store.update_entry(&id, with_url("https://example.com/alt")).await.unwrap();
    store.set_link_state(std::slice::from_ref(&id), KnowledgeLinkState::Linked).await.unwrap();
    assert_eq!(store.link_context(&id), Some(1), "a rewrite that links nothing again carries it");
    let (reopened, _) = env.open().await;
    assert_eq!(reopened.link_context(&id), Some(1));
    // A value this build cannot read (a hand edit) reads as none; the file still loads.
    write_file(&path, read(&path).await.replacen("linkContext: 1", "linkContext: soon", 1)).await.unwrap();
    let (third, _) = env.open().await;
    assert_eq!(third.get_meta(&id).unwrap().url.as_deref(), Some("https://example.com/alt"));
    assert_eq!(third.link_context(&id), None);
}

/// "linkContext: an edit drops it (the entry is linked again, and that run records its own)"
#[rt::test]
async fn link_context_an_edit_drops_it() {
    let env = setup();
    let (store, _) = env.open().await;
    let entry = |body: &str, title: &str| KnowledgeSaveItem { title: Some(title.into()), ..item(body, &["SEO"]) };
    let entries = vec![entry(POST, "Alt pages"), entry("Annual billing lifts cash flow.", "Billing"), entry("A third note.", "Third")];
    let outcome = store.save(with_new(entries, "SEO", "Search")).await.unwrap();
    let ids: Vec<String> = outcome.results.into_iter().map(|result| result.entry_id).collect();
    let [body, title, merged] = [&ids[0], &ids[1], &ids[2]];
    store.set_link_context(&ids, 1).await.unwrap();
    store.update_entry(body, with_body(&format!("{POST}\n\nOne more line."))).await.unwrap();
    assert_eq!(store.link_context(body), None, "a body edit");
    assert!(!read(env.entry(body)).await.contains("linkContext"));
    store.update_entry(title, titled("Annual billing")).await.unwrap();
    assert_eq!(store.link_context(title), None, "a title edit (it reaches the mirror)");
    let request = KnowledgeMergeRequest { keep: Some(merged.clone()), body: Some("A third note, merged.".into()), ..merge(&[merged, title]) };
    store.merge_entries(request).await.unwrap();
    assert_eq!(store.link_context(merged), None, "a merge that changed the kept entry's text");
    assert_eq!(env.open().await.0.link_context(body), None, "and so after a reopen");
}

#[test]
fn url_normalization() {
    assert_eq!(normalize_knowledge_url("https://twitter.com/a/status/1?s=20").as_deref(), Some("https://x.com/i/status/1"));
    let messy = "http://www.Example.com/Path/?utm_medium=x&b=2&a=1#frag";
    assert_eq!(normalize_knowledge_url(messy).as_deref(), Some("https://example.com/Path?a=1&b=2"));
    assert_eq!(normalize_knowledge_url("https://example.com/").as_deref(), Some("https://example.com"));
    assert_eq!(normalize_knowledge_url("mailto:x@y"), None);
}

/// "edits: text edits are `edited` and rewrite the mirror; collection-only edits are `relabelled` and leave it alone"
#[rt::test]
async fn text_edits_are_edited_and_rewrite_the_mirror_collection_only_edits_are_relabelled_and_leave_it_alone() {
    let env = setup();
    let (store, changes) = env.open().await;
    let seo = store.create_collection(named("SEO")).await.unwrap().id;
    let ads = store.create_collection(named("Ads")).await.unwrap().id;
    let entry = KnowledgeSaveItem { title: Some("Alt pages".into()), ..item(POST, &["SEO"]) };
    let id = store.save(save(vec![entry])).await.unwrap().results[0].entry_id.clone();
    let hash_before = store.get_meta(&id).unwrap().content_hash.clone();
    store.set_link_state(std::slice::from_ref(&id), KnowledgeLinkState::Linked).await.unwrap();
    let mirror_path = env.mirror_of(&id);
    let mirror_before = read(&mirror_path).await;
    changes.borrow_mut().clear();

    store.update_entry(&id, in_collections(&[&seo, &ads])).await.unwrap();
    assert_eq!(*changes.borrow(), [change(Relabelled, &[&id])]);
    assert_eq!(read(&mirror_path).await, mirror_before);
    assert_eq!(store.get_meta(&id).unwrap().link_state, KnowledgeLinkState::Linked);

    store.update_entry(&id, with_url("https://example.com/a")).await.unwrap();
    assert_eq!(changes.borrow().last().unwrap().kind, Relabelled);

    // No-op edit: no event.
    store.update_entry(&id, titled("Alt pages")).await.unwrap();
    assert_eq!(changes.borrow().len(), 2);

    store.update_entry(&id, with_body(&format!("{POST}\n\nAnd one more line."))).await.unwrap();
    assert_eq!(changes.borrow().last(), Some(&change(Edited, &[&id])));
    assert_eq!(store.get_meta(&id).unwrap().link_state, KnowledgeLinkState::Pending);
    assert_ne!(store.get_meta(&id).unwrap().content_hash, hash_before);
    assert!(read(&mirror_path).await.contains("And one more line."));

    store.update_entry(&id, UpdateKnowledgeEntryRequest { author: Some(Some("Om".into())), ..Default::default() }).await.unwrap();
    assert_eq!(changes.borrow().last().unwrap().kind, Edited);
    assert!(read(&mirror_path).await.contains("Om"));

    refused(store.update_entry(&id, in_collections(&["kc_zzzzzzzzzz"])).await, KnowledgeErrorCode::UnknownCollection);
    refused(store.update_entry("ke_aaaaaaaaaaaa", titled("x")).await, KnowledgeErrorCode::NotFound);
}

/// an edit whose mirror file cannot be written changes nothing, and the same edit sent again is taken
#[rt::test]
async fn an_edit_whose_mirror_file_cannot_be_written_changes_nothing() {
    let env = setup();
    let (store, changes) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    let results = store.save(save(vec![item(POST, &["SEO"]), item("Something else entirely.", &["SEO"])])).await.unwrap().results;
    let (id, other) = (&results[0].entry_id, &results[1].entry_id);
    let mirror = env.mirror_of(id);
    let (file, entry) = (read(env.entry(id)).await, store.get_entry(id).await.unwrap());
    changes.borrow_mut().clear();

    // A directory stands in for any I/O error.
    rm(&mirror, RmOptions::default()).await.unwrap();
    mkdir(&mirror, MkdirOptions::default()).await.unwrap();
    store.update_entry(id, with_body("New text.")).await.unwrap_err();
    let request = KnowledgeMergeRequest { keep: Some(id.clone()), body: Some("New text.".to_owned()), ..merge(&[id, other]) };
    store.merge_entries(request).await.unwrap_err();
    assert_eq!(read(env.entry(id)).await, file);
    assert_eq!(store.get_entry(id).await.unwrap(), entry);
    assert!(store.get_meta(other).is_some(), "a merge deleted nothing");
    assert!(changes.borrow().is_empty());

    rm(&mirror, RmOptions::RECURSIVE_FORCE).await.unwrap();
    store.update_entry(id, with_body("New text.")).await.unwrap();
    assert_eq!(*changes.borrow(), [change(Edited, &[id])]);
    assert!(read(&mirror).await.contains("New text."));
}

/// a delete whose mirror file cannot be removed keeps the entry, and the same delete sent again is taken
#[rt::test]
async fn a_delete_whose_mirror_file_cannot_be_removed_keeps_the_entry() {
    let env = setup();
    let (store, changes) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    let results = store.save(save(vec![item(POST, &["SEO"]), item("Something else entirely.", &["SEO"])])).await.unwrap().results;
    let (id, other) = (&results[0].entry_id, &results[1].entry_id);
    let mirror = env.mirror_of(id);
    let before = store.get_entry(id).await.unwrap();
    changes.borrow_mut().clear();

    // A directory stands in for any I/O error.
    rm(&mirror, RmOptions::default()).await.unwrap();
    mkdir(&mirror, MkdirOptions::default()).await.unwrap();
    store.delete_entry(id).await.unwrap_err();
    let merged = store.merge_entries(KnowledgeMergeRequest { keep: Some(other.clone()), ..merge(&[id, other]) }).await.unwrap();
    assert_eq!(merged.not_deleted.iter().map(|kept| (&kept.id, kept.message.as_str())).collect::<Vec<_>>(), [(id, "It could not be deleted.")]);
    assert_eq!(store.get_entry(id).await.unwrap(), before);
    assert!(changes.borrow().is_empty());

    rm(&mirror, RmOptions::RECURSIVE_FORCE).await.unwrap();
    store.delete_entry(id).await.unwrap();
    assert!(store.get_entry(id).await.unwrap().is_none());
    assert_eq!(*changes.borrow(), [change(Deleted, &[id])]);
}

#[rt::test]
async fn deleting_a_collection_relabels_its_entries_deleting_an_entry_removes_its_mirror() {
    let env = setup();
    let (store, changes) = env.open().await;
    let seo = store.create_collection(named("SEO")).await.unwrap().id;
    store.create_collection(named("Ads")).await.unwrap();
    let results = store.save(save(vec![item("one about seo", &["SEO", "Ads"]), item("two about ads", &["Ads"])])).await.unwrap().results;
    changes.borrow_mut().clear();
    store.delete_collection(&seo).await.unwrap();
    assert_eq!(*changes.borrow(), [change(Relabelled, &[&results[0].entry_id])]);
    assert_eq!(store.list_collections().len(), 1);
    assert_eq!(store.get_meta(&results[0].entry_id).unwrap().collections.len(), 1);
    let file = json::parse(&read(env.collections()).await).unwrap();
    assert_eq!(file["collections"].as_array().unwrap().len(), 1);

    let id = &results[1].entry_id;
    store.delete_entry(id).await.unwrap();
    assert_eq!(changes.borrow().last(), Some(&change(Deleted, &[id])));
    assert_eq!(store.get_meta(id), None);
    assert!(!names(env.mirror()).await.contains(&format!("{id}.md")));
    assert!(!names(env.entries()).await.contains(&format!("{id}.md")));
}

#[rt::test]
async fn startup_malformed_entries_are_skipped_and_kept_unknown_fields_survive_the_mirror_is_reconciled() {
    let env = setup();
    let (first, _) = env.open().await;
    first.create_collection(named("SEO")).await.unwrap();
    let titled = KnowledgeSaveItem { title: Some("Saved title".into()), ..item("stale mirror", &["SEO"]) };
    let results = first.save(save(vec![item("keep me", &["SEO"]), titled])).await.unwrap().results;
    let (keep, stale) = (&results[0].entry_id, &results[1].entry_id);

    // A newer build's field, a malformed file, a stale and a missing mirror, an orphan, a temp file.
    let keep_path = env.entry(keep);
    write_file(&keep_path, read(&keep_path).await.replacen("---\n", "---\nfutureField:\n  nested: 1\n", 1)).await.unwrap();
    let broken = "ke_brokenbroken";
    let broken_text = "---\nid: [unclosed\n---\nbody";
    write_file(&env.entry(broken), broken_text).await.unwrap();
    write_file(&env.mirror_of(broken), "old mirror of the broken one").await.unwrap();
    write_file(&env.mirror_of(stale), "stale").await.unwrap();
    rm(&env.mirror_of(keep), RmOptions::default()).await.unwrap();
    write_file(&env.mirror_of("ke_orphanorphan"), "orphan").await.unwrap();
    write_file(&env.mirror_of("notes"), "stray").await.unwrap();
    write_file(&join(&[&env.entries(), &format!(".{keep}.md.abc.tmp")]), "partial").await.unwrap();

    let (store, _) = env.open().await;
    let ids = store.list_meta().iter().map(|meta| meta.id.clone()).collect();
    assert_eq!(sorted(ids), sorted(vec![keep.clone(), stale.clone()]));
    assert!(env.warnings.any(broken));
    assert_eq!(read(env.entry(broken)).await, broken_text);
    assert_eq!(names(env.mirror()).await, sorted(vec![format!("{broken}.md"), format!("{keep}.md"), format!("{stale}.md")]));
    assert!(read(env.mirror_of(stale)).await.contains("stale mirror"));
    assert!(!names(env.entries()).await.iter().any(|name| name.ends_with(".tmp")));

    // A rewrite (relabel) keeps the unknown field.
    let ads = store.create_collection(named("Ads")).await.unwrap().id;
    store.update_entry(keep, in_collections(&[&ads])).await.unwrap();
    assert!(read(&keep_path).await.contains("futureField:\n  nested: 1"));
}

#[rt::test]
async fn a_corrupt_collections_json_is_moved_aside_not_overwritten() {
    let env = setup();
    env.open().await;
    write_file(&env.collections(), "{not json").await.unwrap();
    let (store, _) = env.open().await;
    assert!(store.list_collections().is_empty());
    assert!(env.warnings.any("moved"));
    let names = names(env.appdir.join("daemon/plugins/knowledge-graph")).await;
    assert!(names.iter().any(|name| name.starts_with("collections.json.corrupt-")));
}

#[rt::test]
async fn collection_colours_go_round_robin_and_writes_are_serialized() {
    let env = setup();
    let (store, _) = env.open().await;
    let creates = (0..8).map(|i| {
        let store = store.clone();
        async move { store.create_collection(named(&format!("C{i}"))).await }
    });
    let colors: Vec<&str> = rt::promise::all(creates).await.unwrap().iter().map(|made| made.color.as_str()).collect();
    assert_eq!(colors, ["chart-1", "chart-2", "chart-3", "chart-4", "chart-5", "chart-6", "chart-1", "chart-2"]);
    let saves = (0..10).map(|i| {
        let store = store.clone();
        async move { store.save(save(vec![item(&format!("entry number {i} with its own words"), &["C0"])])).await }
    });
    let saved = rt::promise::all(saves).await.unwrap();
    assert_eq!(saved.iter().map(|outcome| &outcome.results[0].entry_id).collect::<HashSet<_>>().len(), 10);
    assert_eq!(store.list_meta().len(), 10);
}

#[rt::test]
async fn a_save_is_all_or_nothing_even_when_relabelling_a_duplicate_fails_after_the_new_entries_were_written() {
    let env = setup();
    let (store, changes) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    store.create_collection(named("Ads")).await.unwrap();
    let at = |url: &str, item: KnowledgeSaveItem| KnowledgeSaveItem { url: Some(url.to_owned()), ..item };
    let first = store.save(save(vec![at("https://x.com/om/status/42", item(POST, &["SEO"]))])).await.unwrap();
    let existing = &first.results[0].entry_id;
    changes.borrow_mut().clear();
    // The existing entry's file can no longer be rewritten (a directory stands in for any I/O error).
    let path = env.entry(existing);
    rm(&path, RmOptions::default()).await.unwrap();
    mkdir(&path, MkdirOptions::default()).await.unwrap();
    let request =
        vec![item("A brand new note about ad budgets.", &["Ads"]), at("https://twitter.com/om/status/42?s=20", item("Different words", &["Ads"]))];
    store.save(save(request)).await.unwrap_err();
    assert_eq!(store.list_meta().len(), 1, "the new entry was not kept");
    assert!(changes.borrow().is_empty());
    let markdown = |names: Vec<String>| names.into_iter().filter(|name| name.ends_with(".md")).collect::<Vec<_>>();
    assert_eq!(markdown(names(env.entries()).await), [format!("{existing}.md")]);
    assert_eq!(markdown(names(env.mirror()).await), [format!("{existing}.md")]);
}

#[rt::test]
async fn a_save_whose_write_fails_takes_back_what_it_wrote() {
    // The TS test above stops at reading the duplicate; this one fails a write, after the collections and an entry were written.
    let env = setup();
    let (store, changes) = env.open().await;
    let mirror = env.mirror();
    rm(&mirror, RmOptions::RECURSIVE_FORCE).await.unwrap();
    write_file(&mirror, "a file where the mirror goes").await.unwrap();
    store.save(with_new(vec![item(POST, &["SEO"])], "SEO", "Search")).await.unwrap_err();
    assert_eq!(store.list_meta().len(), 0);
    assert!(store.list_collections().is_empty());
    assert!(names(env.entries()).await.is_empty());
    assert_eq!(json::parse(&read(env.collections()).await).unwrap(), json!({ "version": 1, "collections": [] }));
    assert!(changes.borrow().is_empty());
}

#[rt::test]
async fn bodies_without_a_single_word_are_only_duplicates_when_identical() {
    let env = setup();
    let (store, _) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    let outcome = store.save(save(vec![item("🔥🔥🔥", &["SEO"]), item("→ ✅ ✅", &["SEO"])])).await.unwrap();
    assert!(outcome.results.iter().all(|result| result.status == KnowledgeSaveStatus::Saved));
    let again = store.save(save(vec![item("👀", &["SEO"]), item("🔥🔥🔥", &["SEO"])])).await.unwrap();
    let statuses: Vec<_> = again.results.iter().map(|result| result.status).collect();
    assert_eq!(statuses, [KnowledgeSaveStatus::Saved, KnowledgeSaveStatus::Duplicate]);
    assert_eq!(again.results[1].entry_id, outcome.results[0].entry_id);
}

#[rt::test]
async fn a_collections_json_from_a_newer_version_is_left_in_place_and_never_written_over() {
    let env = setup();
    env.open().await;
    let newer = format!("{}\n", json::stringify_pretty(&json!({ "version": 2, "collections": [{ "key": "seo", "label": "SEO" }] }), 2));
    write_file(&env.collections(), &newer).await.unwrap();
    let (store, _) = env.open().await;
    assert!(store.list_collections().is_empty());
    assert!(env.warnings.any("newer"));
    assert!(refused(store.create_collection(named("Ads")).await, KnowledgeErrorCode::Invalid).contains("newer"));
    let saved = store.save(with_new(vec![item("A note", &["Ads"])], "Ads", "Ads")).await;
    assert!(refused(saved, KnowledgeErrorCode::Invalid).contains("newer"));
    assert_eq!(read(env.collections()).await, newer);
    let names = names(env.appdir.join("daemon/plugins/knowledge-graph")).await;
    assert!(!names.iter().any(|name| name.contains("corrupt")));
    assert_eq!(store.list_meta().len(), 0);
}

#[rt::test]
async fn a_collection_colour_this_build_does_not_know_shows_as_a_palette_colour_and_stays_on_disk_through_rewrites() {
    let env = setup();
    env.open().await;
    let at = "2026-10-23T09:00:00.000Z";
    let id = "kc_abcdefghij";
    let record = json!({ "id": id, "name": "SEO", "description": "", "color": "chart-9", "createdAt": at, "updatedAt": at });
    write_file(&env.collections(), json::stringify(&json!({ "version": 1, "collections": [record] }))).await.unwrap();
    let (store, _) = env.open().await;
    let on_disk = async || {
        let file: Value = json::parse(&read(env.collections()).await).unwrap();
        file["collections"].as_array().unwrap().iter().find(|record| record["id"] == id).unwrap().clone()
    };
    assert_eq!(store.get_collection(id).unwrap().color, KnowledgeColor::Chart1);
    store.update_collection(id, UpdateKnowledgeCollectionRequest { name: Some("Search".into()), ..Default::default() }).await.unwrap();
    store.create_collection(named("Ads")).await.unwrap();
    let kept = on_disk().await;
    assert_eq!(kept["name"], "Search");
    assert_eq!(kept["color"], "chart-9");
    // Recolouring it is an ordinary change.
    store.update_collection(id, UpdateKnowledgeCollectionRequest { color: Some(KnowledgeColor::Chart3), ..Default::default() }).await.unwrap();
    assert_eq!(on_disk().await["color"], "chart-3");
}

#[rt::test]
async fn saved_from_unknown_keys_and_an_unknown_by_are_read_tolerantly_and_written_back_as_found() {
    let env = setup();
    let (first, _) = env.open().await;
    first.create_collection(named("SEO")).await.unwrap();
    let ads = first.create_collection(named("Ads")).await.unwrap().id;
    let bodies = ["an agent saved this one", "a workflow saved this one", "something else saved this one"];
    let request = KnowledgeSaveRequest { session_id: Some("sess-1".into()), ..save(bodies.iter().map(|body| item(body, &["SEO"])).collect()) };
    let ids: Vec<String> = first.save(request).await.unwrap().results.into_iter().map(|result| result.entry_id).collect();
    let found = ["  by: agent\n  sessionId: sess-1\n  via: mcp\n", "  by: workflow\n  sessionId: sess-1\n  runId: run-7\n", "  by: schedule\n"];
    for (id, saved_from) in ids.iter().zip(found) {
        let text = read(env.entry(id)).await;
        let swapped = re!(r"savedFrom:\n(?: {2}.*\n)+").replace(&text, format!("savedFrom:\n{saved_from}").as_str());
        assert_ne!(swapped, text);
        write_file(&env.entry(id), swapped).await.unwrap();
    }

    let (store, _) = env.open().await;
    assert_eq!(sorted(store.list_meta().iter().map(|meta| meta.id.clone()).collect()), sorted(ids.clone()));
    assert!(!env.warnings.any("skipped"), "{:?}", env.warnings.0.borrow());
    let agent = KnowledgeEntrySource { by: KnowledgeSavedBy::Agent, session_id: Some("sess-1".into()) };
    let user = KnowledgeEntrySource { by: KnowledgeSavedBy::User, session_id: None };
    for (id, saved_from) in ids.iter().zip([&agent, &agent, &user]) {
        assert_eq!(store.get_meta(id).unwrap().saved_from, *saved_from);
    }

    let written = [json!({ "by": "agent", "sessionId": "sess-1", "via": "mcp" }), json!({ "by": "workflow", "sessionId": "sess-1", "runId": "run-7" }), json!({ "by": "schedule" })];
    for (id, saved_from) in ids.iter().zip(written) {
        store.update_entry(id, in_collections(&[&ads])).await.unwrap();
        let text = read(env.entry(id)).await;
        let front = yaml_js::parse(text.split("---\n").nth(1).unwrap(), &yaml_js::Options::default()).unwrap();
        assert_eq!(front.to_json()["savedFrom"], saved_from);
    }
}

// Merging

const TEN: &str = "2026-10-23T10:00:00.000Z";

struct Three {
    env: Setup,
    store: Rc<KnowledgeStore>,
    changes: Changes,
    seo: KnowledgeCollection,
    ads: KnowledgeCollection,
    growth: KnowledgeCollection,
    oldest: String,
    middle: String,
    newest: String,
}
/// Three entries saved one after the other (oldest first), in SEO, Ads and Growth+SEO.
async fn three_to_merge() -> Three {
    let ten = date::parse_ms(TEN).unwrap();
    time::mock_now(ten);
    let env = setup();
    let (store, changes) = env.open().await;
    let seo = store.create_collection(named("SEO")).await.unwrap();
    let ads = store.create_collection(named("Ads")).await.unwrap();
    let growth = store.create_collection(named("Growth")).await.unwrap();
    let save_one = async |body: &str, collections: &[&str]| {
        let entry = KnowledgeSaveItem { title: Some(body[..20].to_owned()), ..item(body, collections) };
        store.save(save(vec![entry])).await.unwrap().results[0].entry_id.clone()
    };
    let oldest = save_one("Alternatives pages convert well for every competitor.", &["SEO"]).await;
    time::mock_now(ten + 1000);
    let middle = save_one("Comparison tables beat feature lists on landing pages.", &["Ads"]).await;
    time::mock_now(ten + 2000);
    let newest = save_one("Programmatic SEO needs one honest page per competitor.", &["Growth", "SEO"]).await;
    changes.borrow_mut().clear();
    Three { env, store, changes, seo, ads, growth, oldest, middle, newest }
}

/// "merge: keeps the oldest by default, unions collections (its own first, then the others' in order), deletes the rest"
#[rt::test(paused)]
async fn merge_keeps_the_oldest_by_default_unions_collections_deletes_the_rest() {
    let Three { env, store, changes, seo, ads, growth, oldest, middle, newest } = three_to_merge().await;
    let before = store.get_meta(&oldest).unwrap();
    let outcome = store.merge_entries(merge(&[&newest, &middle, &oldest])).await.unwrap();
    let collections = [seo.id, growth.id, ads.id];
    assert_eq!(outcome.kept.meta.id, oldest);
    assert_eq!(outcome.kept.meta.collections, collections);
    assert_eq!(outcome.deleted, [newest.clone(), middle.clone()]);
    assert_eq!(outcome.not_deleted, []);
    assert!(outcome.kept_changed);
    assert!(outcome.collections_changed);
    // A collections-only change: relabelled, the text untouched.
    assert_eq!(outcome.kept.meta.title, before.title);
    assert_eq!(outcome.kept.meta.content_hash, before.content_hash);
    assert_eq!(*changes.borrow(), [change(Relabelled, &[&oldest]), change(Deleted, &[&newest]), change(Deleted, &[&middle])]);
    assert_eq!(store.get_meta(&newest), None);
    assert_eq!(store.get_meta(&middle), None);
    assert_eq!(store.get_meta(&oldest).unwrap().collections, collections);
    assert_eq!(names(env.entries()).await, [format!("{oldest}.md")]);
    assert!(!names(env.mirror()).await.contains(&format!("{newest}.md")));
}

#[rt::test(paused)]
async fn merge_an_explicit_keep_a_new_title_and_a_combined_body_are_applied_to_the_kept_entry() {
    let Three { env, store, changes, seo, ads, oldest, middle, .. } = three_to_merge().await;
    let request = KnowledgeMergeRequest {
        keep: Some(middle.clone()),
        title: Some("Comparison pages".into()),
        body: Some("Both posts, combined.".into()),
        ..merge(&[&oldest, &middle])
    };
    let outcome = store.merge_entries(request).await.unwrap();
    assert_eq!(outcome.kept.meta.id, middle);
    assert_eq!(outcome.kept.meta.collections, [ads.id, seo.id]);
    assert_eq!(outcome.kept.meta.title, "Comparison pages");
    assert_eq!(outcome.kept.body, "Both posts, combined.");
    assert_eq!(outcome.kept.meta.link_state, KnowledgeLinkState::Pending);
    assert_eq!(outcome.deleted, [oldest.clone()]);
    assert_eq!(*changes.borrow(), [change(Edited, &[&middle]), change(Deleted, &[&oldest])]);
    assert!(read(env.mirror_of(&middle)).await.contains("Both posts, combined."));
}

#[rt::test(paused)]
async fn merge_a_kept_entry_that_already_has_every_collection_and_gets_no_new_title_or_text_is_not_rewritten() {
    let Three { env, store, changes, seo, growth, oldest, newest, .. } = three_to_merge().await;
    store.update_entry(&oldest, in_collections(&[&seo.id, &growth.id])).await.unwrap();
    changes.borrow_mut().clear();
    let file_before = read(env.entry(&oldest)).await;
    let meta_before = store.get_meta(&oldest).unwrap();
    let request = KnowledgeMergeRequest { title: Some(meta_before.title.clone()), ..merge(&[&oldest, &newest]) };
    let outcome = store.merge_entries(request).await.unwrap();
    assert!(!outcome.kept_changed);
    assert!(!outcome.collections_changed);
    assert_eq!(outcome.deleted, [newest.clone()]);
    assert_eq!(*changes.borrow(), [change(Deleted, &[&newest])]);
    assert_eq!(read(env.entry(&oldest)).await, file_before);
    assert_eq!(store.get_meta(&oldest).unwrap().updated_at, meta_before.updated_at);
}

#[rt::test(paused)]
async fn merge_an_entry_that_cannot_be_deleted_is_reported_after_the_edit_landed() {
    let Three { env, store, oldest, middle, newest, .. } = three_to_merge().await;
    let path = env.entry(&middle);
    rm(&path, RmOptions::default()).await.unwrap();
    mkdir(&path, MkdirOptions::default()).await.unwrap();
    let outcome = store.merge_entries(merge(&[&oldest, &middle, &newest])).await.unwrap();
    assert_eq!(outcome.deleted, [newest]);
    assert_eq!(outcome.not_deleted, [KnowledgeMergeNotDeleted { id: middle.clone(), message: "It could not be deleted.".into() }]);
    assert!(env.warnings.any(&format!("knowledge: merging into {oldest}, {middle} could not be deleted (")));
}

#[rt::test]
async fn merge_entries_saved_at_the_same_instant_keep_the_smaller_id() {
    let env = setup();
    let (store, _) = env.open().await;
    store.create_collection(named("SEO")).await.unwrap();
    let bodies = ["Alternatives pages convert well for every competitor.", "Comparison tables beat feature lists on landing pages."];
    let results = store.save(save(bodies.iter().map(|body| item(body, &["SEO"])).collect())).await.unwrap().results;
    let ids = sorted(results.into_iter().map(|result| result.entry_id).collect());
    assert_eq!(store.get_meta(&ids[0]).unwrap().saved_at, store.get_meta(&ids[1]).unwrap().saved_at);
    let outcome = store.merge_entries(merge(&[&ids[1], &ids[0]])).await.unwrap();
    assert_eq!(outcome.kept.meta.id, ids[0]);
}

#[rt::test(paused)]
async fn merge_refusals_are_checked_before_anything_changes() {
    use KnowledgeErrorCode::{Invalid, NotFound, TooLarge};
    let Three { env, store, changes, oldest, middle, newest, .. } = three_to_merge().await;
    let files_before = names(env.entries()).await;
    let metas_before = store.list_meta();
    let others: Vec<String> = (0..10).map(|i| format!("ke_{i:012}")).collect();
    let eleven: Vec<&str> = std::iter::once(&oldest).chain(&others).map(String::as_str).collect();
    let two = || merge(&[&oldest, &middle]);
    assert!(refused(store.merge_entries(merge(&[&oldest])).await, Invalid).contains("2 to 10"));
    assert!(refused(store.merge_entries(merge(&eleven)).await, Invalid).contains("2 to 10"));
    assert!(refused(store.merge_entries(merge(&[&oldest, &middle, &oldest])).await, Invalid).contains("named twice"));
    let keep = KnowledgeMergeRequest { keep: Some(newest), ..two() };
    assert!(refused(store.merge_entries(keep).await, Invalid).contains("keep must be one of"));
    assert!(refused(store.merge_entries(merge(&[&oldest, "ke_zzzzzzzzzzzz"])).await, NotFound).contains("ke_zzzzzzzzzzzz"));
    refused(store.merge_entries(KnowledgeMergeRequest { title: Some("x".repeat(KNOWLEDGE_TITLE_MAX + 1)), ..two() }).await, Invalid);
    refused(store.merge_entries(KnowledgeMergeRequest { body: Some("   ".into()), ..two() }).await, Invalid);
    refused(store.merge_entries(KnowledgeMergeRequest { body: Some("x".repeat(KNOWLEDGE_ENTRY_MAX_BYTES + 1)), ..two() }).await, TooLarge);
    assert!(changes.borrow().is_empty());
    assert_eq!(names(env.entries()).await, files_before);
    assert_eq!(store.list_meta(), metas_before);
}

/// "a retired store (its graph's directory is being replaced) writes nothing more: a write queued behind the retirement is refused busy"
#[rt::test]
async fn a_retired_store_writes_nothing_more_a_write_queued_behind_the_retirement_is_refused_busy() {
    let env = setup();
    let (store, _) = env.open().await;
    let entry = KnowledgeSaveItem { title: Some("Kept".into()), ..item(POST, &["SEO"]) };
    let request = KnowledgeSaveRequest { session_id: Some("sess-1".into()), ..with_new(vec![entry], "SEO", "Search engines") };
    let id = store.save(request).await.unwrap().results[0].entry_id.clone();
    let queued: Rc<RefCell<Vec<Promise<Result<()>>>>> = Rc::default();
    let task = {
        let (store, id, queued) = (store.clone(), id.clone(), queued.clone());
        async move {
            // Asked while the retirement holds the store: it runs after it.
            let (updating, creating) = (store.clone(), store.clone());
            let late = CreateKnowledgeCollectionRequest { description: Some("Too late".into()), ..named("Late") };
            queued.borrow_mut().push(rt::spawn(async move { updating.update_entry(&id, titled("Lost")).await.map(drop) }));
            queued.borrow_mut().push(rt::spawn(async move { creating.create_collection(late).await.map(drop) }));
            store.retire();
            Ok(())
        }
    };
    store.exclusive(task).await.unwrap();
    let writes = queued.take();
    assert_eq!(writes.len(), 2);
    for write in writes {
        refused(write.await, KnowledgeErrorCode::Busy);
    }
    assert_eq!(parse_entry_file(&read(env.entry(&id)).await, &id).unwrap().meta.title, "Kept");
    assert_eq!(store.list_collections().iter().map(|collection| collection.name.as_str()).collect::<Vec<_>>(), ["SEO"]);
}
