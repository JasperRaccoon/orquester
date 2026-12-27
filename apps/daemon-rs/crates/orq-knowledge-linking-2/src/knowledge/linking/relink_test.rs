//! Port of apps/daemon/src/knowledge/linking/relink.test.ts
use super::*;
use indexmap::IndexMap;
use orq_config_3::config_pkg::{KnowledgeRelinkAttemptRecord, empty_knowledge_relink_state};
use orq_knowledge_linking_1::knowledge::linking::context::EntryDocumentLocator;
use orq_knowledge_linking_1::knowledge::linking::mykg_files::{COMMITTED_MANIFEST_FILE, MYKG_MANIFEST_FILE, mykg_session_paths};
use orq_knowledge_linking_1::knowledge::linking::testing::mykg_task_id;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeEntryMirror;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{FakeVectorIndex, around, axis};
use rt::testing::temp_dir;
use rt::{fs, json, path};
use serde_json::json;
use std::cell::RefCell;

fn id(n: usize) -> String {
    format!("ke_{n:012}")
}

/// An entry of [`store`]: what differs from a linked one with no context version.
#[derive(Default)]
struct Entry {
    id: String,
    link_state: Option<KnowledgeLinkState>,
    context: Option<i64>,
    saved_at: Option<&'static str>,
}
fn entry(n: usize) -> Entry {
    Entry { id: id(n), ..Default::default() }
}

#[derive(Default)]
struct Store {
    metas: RefCell<IndexMap<String, Rc<KnowledgeEntryMeta>>>,
    contexts: RefCell<IndexMap<String, i64>>,
}
impl Store {
    fn change(&self, id: &str, change: impl FnOnce(&mut KnowledgeEntryMeta)) {
        let mut meta = (*self.metas.borrow()[id]).clone();
        change(&mut meta);
        self.metas.borrow_mut().insert(id.to_owned(), Rc::new(meta));
    }
}
impl RelinkStore for Store {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        self.metas.borrow().values().cloned().collect()
    }
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>> {
        self.metas.borrow().get(id).cloned()
    }
    fn link_context(&self, id: &str) -> Option<i64> {
        self.contexts.borrow().get(id).copied()
    }
}

fn store(entries: Vec<Entry>) -> Store {
    let store = Store::default();
    for (i, entry) in entries.into_iter().enumerate() {
        let meta = KnowledgeEntryMeta {
            id: entry.id.clone(),
            title: entry.id.clone(),
            kind: "note".into(),
            saved_at: entry.saved_at.map_or_else(|| format!("2026-10-{:02}T00:00:00.000Z", 10 + i), str::to_owned),
            updated_at: "t".into(),
            content_hash: format!("hash-{}", entry.id),
            link_state: entry.link_state.unwrap_or(KnowledgeLinkState::Linked),
            ..Default::default()
        };
        if let Some(context) = entry.context {
            store.contexts.borrow_mut().insert(entry.id.clone(), context);
        }
        store.metas.borrow_mut().insert(entry.id, Rc::new(meta));
    }
    store
}

fn attempt(version: i64, id: &str, failures: i64) -> KnowledgeRelinkAttemptRecord {
    KnowledgeRelinkAttemptRecord { version, content_hash: format!("hash-{id}"), failures, extra: Default::default() }
}
fn settled(n: usize, failed: bool) -> SettledRelink {
    SettledRelink { id: id(n), content_hash: format!("hash-{}", id(n)), failed }
}
fn none() -> IndexSet<String> {
    IndexSet::new()
}
fn every(_: &str) -> bool {
    true
}
fn ids(numbers: &[usize]) -> Vec<String> {
    numbers.iter().map(|n| id(*n)).collect()
}
const FAILED: Option<KnowledgeLinkState> = Some(KnowledgeLinkState::Failed);

// the re-link backlog

/// takes the batch in flux, then gap-queued, then outdated entries by save date; never pending, unlinked or current ones
#[rt::test]
async fn the_backlog_takes_the_batch_in_flux_then_gaps_then_outdated_by_save_date() {
    let current = Some(LINK_CONTEXT_VERSION);
    let s = store(vec![
        Entry { saved_at: Some("2026-10-03T00:00:00.000Z"), ..entry(1) },
        Entry { saved_at: Some("2026-10-01T00:00:00.000Z"), ..entry(2) },
        Entry { context: current, ..entry(3) },
        Entry { context: Some(0), ..entry(4) },
        Entry { link_state: Some(KnowledgeLinkState::Pending), ..entry(5) },
        Entry { link_state: FAILED, ..entry(6) },
        Entry { context: current, ..entry(7) },
        entry(8),
    ]);
    let mut relink = empty_knowledge_relink_state();
    relink.prepared = vec![id(8), "ke_gone0000000".into()];
    relink.gap_queue = ids(&[7, 6]);
    // 6 failed and was given up on: neither a retry nor a gap.
    relink.attempts.insert(id(6), attempt(LINK_CONTEXT_VERSION, &id(6), RELINK_RETRIES_MAX + 1));
    assert_eq!(relink_backlog(&relink, &s, &IndexSet::from([id(1)]), true, &every, true), ids(&[8, 7, 2, 4]));
    assert_eq!(relink_backlog(&relink, &s, &none(), false, &every, true), ids(&[8]), "without context only the batch in flux stays");
}

/// never takes an entry without a vector, nor one already re-linked at this version and content; retries an entry a run failed to extract, twice more if its
/// re-link fails
#[rt::test]
async fn the_backlog_takes_an_entry_once_and_retries_a_failed_one_twice() {
    let s = store(vec![entry(1), entry(2), entry(3), Entry { link_state: FAILED, ..entry(4) }]);
    let mut relink = empty_knowledge_relink_state();
    let has_vector = |entry: &str| entry != id(3);
    let backlog = |relink: &KnowledgeRelinkStateRecord| relink_backlog(relink, &s, &none(), true, &has_vector, true);
    assert_eq!(backlog(&relink), ids(&[4, 1, 2]), "a run failed to extract 4: it goes first; 3 has no vector");
    // 1 linked (its version not saved), 4 failed to extract again.
    assert!(record_relink_attempts(&mut relink, &[settled(1, false), settled(4, true)]).is_empty());
    assert_eq!(backlog(&relink), ids(&[4, 2]), "the failed re-link first; 1 is not taken again");
    assert!(record_relink_attempts(&mut relink, &[settled(4, true)]).is_empty());
    assert_eq!(backlog(&relink), ids(&[4, 2]), "second retry");
    assert_eq!(record_relink_attempts(&mut relink, &[settled(4, true)]), ids(&[4]), "given up on after the third failure");
    assert_eq!(relink.attempts[&id(4)].failures, RELINK_RETRIES_MAX + 1);
    assert_eq!(backlog(&relink), ids(&[2]));
    // An edit (a new content hash) makes both worth a try again.
    s.change(&id(1), |meta| meta.content_hash = "edited".into());
    s.change(&id(4), |meta| {
        meta.content_hash = "edited".into();
        meta.link_state = KnowledgeLinkState::Linked;
    });
    assert_eq!(backlog(&relink), ids(&[1, 2, 4]));
    // A deleted entry's record goes when a run settles.
    settle_relink(&mut relink, &[], &[], &|entry| entry != id(4));
    assert_eq!(relink.attempts.keys().cloned().collect::<Vec<_>>(), ids(&[1]));
}

/// entries linked and re-linked at context version 1 are re-linked once more at version 2, then not again
#[rt::test]
async fn entries_at_context_version_1_are_relinked_once_more() {
    // The live state after the first wave: every entry at linkContext 1, its re-link recorded at version 1.
    assert_eq!(LINK_CONTEXT_VERSION, 2);
    let s = store(vec![
        Entry { context: Some(1), ..entry(1) },
        Entry { context: Some(1), ..entry(2) },
        Entry { context: Some(LINK_CONTEXT_VERSION), ..entry(3) },
    ]);
    let mut relink = empty_knowledge_relink_state();
    for id in ids(&[1, 2, 3]) {
        let record = attempt(1, &id, 0);
        relink.attempts.insert(id, record);
    }
    assert_eq!(relink_backlog(&relink, &s, &none(), true, &every, true), ids(&[1, 2]));
    record_relink_attempts(&mut relink, &[settled(1, false), settled(2, false)]);
    assert!(relink_backlog(&relink, &s, &none(), true, &every, true).is_empty(), "once per version and content, even if the version could not be recorded");
}

/// with re-linking off, takes only the batch in flux and failed entries due a retry, never gap-queued or outdated ones
#[rt::test]
async fn with_relinking_off_only_the_batch_in_flux_and_due_retries_are_taken() {
    let s = store(vec![entry(1), Entry { context: Some(0), ..entry(2) }, Entry { link_state: FAILED, ..entry(3) }, entry(4)]);
    let mut relink = empty_knowledge_relink_state();
    relink.prepared = ids(&[4]);
    relink.gap_queue = ids(&[1]);
    assert_eq!(relink_backlog(&relink, &s, &none(), true, &every, false), ids(&[4, 3]));
    assert_eq!(relink_backlog(&relink, &s, &none(), true, &every, true), ids(&[4, 3, 1, 2]), "on: gaps and outdated ones too");
}

/// a run takes at most 25 with few chats and 5 per chat with many, the batch in flux first; a save's run carries only the batch in flux
#[rt::test]
async fn a_run_takes_a_bounded_batch() {
    let mut relink = empty_knowledge_relink_state();
    relink.prepared = ids(&[99]);
    let backlog: Vec<String> = std::iter::once(id(99)).chain((0..1000).map(|i| id(i + 1000))).collect();
    for (concurrency, size) in [(4, RELINK_BATCH_MAX), (100, 500)] {
        let batch = pick_relink_batch(&relink, &backlog, false, relink_batch_max(concurrency));
        assert_eq!(batch.len(), size, "{concurrency} chats");
        assert_eq!(batch[0], id(99));
    }
    assert_eq!(pick_relink_batch(&relink, &backlog, true, relink_batch_max(100)), ids(&[99]));
}

/// status counts what is left and what this wave did; null when nothing is left, and the next wave starts at zero
#[rt::test]
async fn the_status_counts_what_is_left_and_what_this_wave_did() {
    let progress = |pending, done, total| Some(KnowledgeRelinkProgress { pending, done, total });
    let mut relink = empty_knowledge_relink_state();
    assert_eq!(relink_status(&relink, 0), None);
    assert_eq!(relink_status(&relink, 30), progress(30, 0, 30));
    relink.prepared = ids(&[1, 2, 3]);
    relink.gap_queue = ids(&[2, 9]);
    let pair = |a: usize, b: usize| format!("{} {}", id(a), id(b));
    relink.gap_pairs = IndexMap::from([(pair(2, 9), "h h".to_owned()), (pair(2, 77), "h h".to_owned())]);
    settle_relink(&mut relink, &ids(&[1, 2]), &ids(&[1, 2, 3]), &|entry| entry != id(77));
    assert_eq!(relink.prepared, ids(&[3]), "a run's verdict takes them out of flux");
    assert_eq!(relink.gap_queue, ids(&[9]));
    assert_eq!(relink.gap_pairs.keys().cloned().collect::<Vec<_>>(), [pair(2, 9)], "pairs of deleted entries go");
    assert_eq!(relink.done, 2);
    assert_eq!(relink_status(&relink, 5), progress(5, 2, 7));
    reset_relink_wave(&mut relink, 5);
    assert_eq!(relink.done, 2);
    reset_relink_wave(&mut relink, 0);
    assert_eq!(relink.done, 0);
}

// link gaps

async fn queue(
    relink: &RefCell<KnowledgeRelinkStateRecord>,
    ids: &[String],
    index: &FakeVectorIndex,
    concepts_of: &dyn Fn(&str) -> IndexSet<String>,
    hashes: &IndexMap<String, String>,
) -> Vec<String> {
    let options = QueueLinkGapsOptions { ids, index, concepts_of, hash_of: &|id| hashes.get(id).cloned(), minimum: 0.85 };
    queue_link_gaps(&|f| f(&mut relink.borrow_mut()), options).await
}

/// queues both entries of each new pair once per pair of content hashes; an edit queues the pair again
#[rt::test]
async fn a_gap_pair_is_queued_once_per_pair_of_content_hashes() {
    let index = FakeVectorIndex::new();
    index.set(&id(1), [axis(8, 0)]);
    index.set(&id(2), [around(8, 0, 1, 0.95)]); // close to 1, shares nothing: a gap
    index.set(&id(3), [around(8, 0, 2, 0.9)]); // close to 1 and 2, shares with 1
    index.set(&id(4), [axis(8, 5)]);
    let concepts = |entry: &str| -> IndexSet<String> {
        let names: &[&str] = match entry {
            entry if entry == id(1) => &["c-x"],
            entry if entry == id(2) => &["c-y"],
            entry if entry == id(3) => &["c-x", "c-y"],
            _ => &["c-z"],
        };
        names.iter().map(|name| (*name).to_owned()).collect()
    };
    let mut hashes: IndexMap<String, String> = (1..=4).map(|n| (id(n), format!("h{n}"))).collect();
    let relink = RefCell::new(empty_knowledge_relink_state());
    let all = ids(&[1, 2, 3, 4]);
    let pair = format!("{} {}", id(1), id(2));
    assert_eq!(queue(&relink, &all, &index, &concepts, &hashes).await, ids(&[1, 2]));
    assert_eq!(relink.borrow().gap_pairs, IndexMap::from([(pair.clone(), "h1 h2".to_owned())]));
    // A re-link took them out of the queue; the gap is still there: not queued again.
    relink.borrow_mut().gap_queue.clear();
    assert!(queue(&relink, &all, &index, &concepts, &hashes).await.is_empty());
    assert!(relink.borrow().gap_queue.is_empty());
    // Entry 2 is edited: the pair is worth another try.
    hashes.insert(id(2), "h2b".into());
    assert_eq!(queue(&relink, &all, &index, &concepts, &hashes).await, ids(&[1, 2]));
    assert_eq!(relink.borrow().gap_pairs[&pair], "h1 h2b");
}

/// keeps growing past the first LINK_GAPS_MAX pairs: recorded pairs never take up the limit
#[rt::test]
async fn the_gap_queue_keeps_growing_past_the_limit_of_one_scan() {
    // Pairs of entries close to each other only (one axis per pair), none sharing a concept: LINK_GAPS_MAX + 30 gaps, closer the lower the pair number.
    let pairs = LINK_GAPS_MAX + 30;
    let index = FakeVectorIndex::new();
    let dims = pairs + 1;
    let mut hashes = IndexMap::new();
    let mut all = Vec::new();
    for p in 0..pairs {
        let (x, y) = (id(2 * p + 1), id(2 * p + 2));
        index.set(&x, [axis(dims, p)]);
        index.set(&y, [around(dims, p, pairs, 0.99 - p as f64 * 0.0005)]);
        for entry in [x, y] {
            hashes.insert(entry.clone(), format!("h{entry}"));
            all.push(entry);
        }
    }
    let concepts = |entry: &str| IndexSet::from([format!("c-{entry}")]);
    let relink = RefCell::new(empty_knowledge_relink_state());
    assert_eq!(queue(&relink, &all, &index, &concepts, &hashes).await.len(), 2 * LINK_GAPS_MAX);
    // Re-linked meanwhile (the queue emptied), the gaps still there: the next scan queues the rest.
    relink.borrow_mut().gap_queue.clear();
    assert_eq!(queue(&relink, &all, &index, &concepts, &hashes).await.len(), 2 * 30);
    assert_eq!(relink.borrow().gap_pairs.len(), pairs);
    relink.borrow_mut().gap_queue.clear();
    assert!(queue(&relink, &all, &index, &concepts, &hashes).await.is_empty());
}

// prepareRelinkBatch

struct Mirror(String);
impl KnowledgeEntryMirror for Mirror {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        (1..=3).map(|n| Rc::new(KnowledgeEntryMeta { id: id(n), ..Default::default() })).collect()
    }
    fn mykg_input_dir(&self) -> &str {
        &self.0
    }
}

/// drops the batch's keys from both manifests and clears only its cached Pass 2 answers, so myKG asks again
#[rt::test]
async fn preparing_a_batch_makes_only_its_entries_new_to_mykg() {
    let root = temp_dir("orq-relink-");
    let paths = mykg_session_paths(root.path(), "s1");
    let inbox = path::join(&[&paths.intermediate, "agent_inbox"]);
    let outbox = path::join(&[&paths.intermediate, "agent_outbox"]);
    fs::mkdir(&inbox, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::mkdir(&outbox, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let manifest =
        json!({ format!("{}.md", id(1)): { "sha256": "a" }, format!("input/{}.md", id(2)): { "sha256": "b" }, format!("{}.md", id(3)): { "sha256": "c" } });
    fs::write_file(&path::join(&[&paths.intermediate, MYKG_MANIFEST_FILE]), json::stringify(&manifest)).await.unwrap();
    fs::write_file(&path::join(&[&paths.root, COMMITTED_MANIFEST_FILE]), json::stringify(&manifest)).await.unwrap();
    // Entry 1 quotes entry 3 whole: entry 3's task is still entry 3's alone.
    let plain = |n: usize| format!("Author: A\n\n# Entry {n}\n\nBody {n}.\n");
    let mirror = |n: usize| if n == 1 { format!("Author: A\n\n# Entry 1\n\nBody 1, quoting entry 3:\n\n{}", plain(3)) } else { plain(n) };
    let input = root.join("input");
    fs::mkdir(&input, fs::MkdirOptions::RECURSIVE).await.unwrap();
    for n in 1..=3 {
        fs::write_file(&path::join(&[&input, &format!("{}.md", id(n))]), mirror(n)).await.unwrap();
    }
    let locator = EntryDocumentLocator::new(Rc::new(Mirror(input)));
    locator.load().await;
    let owns_one = |document: &str| locator.locate(document) == Some(id(1));
    let answer = async |step: &str, user: String, label: &str| -> String {
        let task = mykg_task_id("PASS2", &user, label);
        let envelope = json!({ "task_id": task, "step": step, "context_label": label, "system": "PASS2", "user": user });
        fs::write_file(&path::join(&[&inbox, &format!("{task}.task.json")]), json::stringify(&envelope)).await.unwrap();
        fs::write_file(&path::join(&[&outbox, &format!("{task}.answer.json")]), json::stringify(&json!({ "task_id": task, "answer": "{}" }))).await.unwrap();
        fs::write_file(&path::join(&[&outbox, &format!("{task}.done")]), "").await.unwrap();
        task
    };
    let doc = |n: usize| format!("SCHEMA\n\nDOCUMENT\n========\n{}", mirror(n).trim_end());
    let one = answer("pass2", doc(1), "pass2 chunk 1").await;
    let one_retry = answer("pass2", format!("Previous attempt had errors:\n- x\n\n{}", doc(1)), "pass2 chunk 1 retry-validation").await;
    let two = answer("pass2", doc(2), "pass2 chunk 2").await;
    let three = answer("pass2", doc(3), "pass2 chunk 3").await;
    let pass1 = answer("pass1", "CORPUS".into(), "pass1 batch 0/1").await;

    // Entry 2 was prepared by an earlier attempt: its answer (given WITH context) is kept.
    let mut cleared = prepare_relink_batch(&paths, &ids(&[1, 2]), Some(&owns_one)).await.unwrap();
    cleared.sort();
    let mut expected = vec![one.clone(), one_retry.clone()];
    expected.sort();
    assert_eq!(cleared, expected);
    for file in [MYKG_MANIFEST_FILE.to_owned(), format!("../{COMMITTED_MANIFEST_FILE}")] {
        let left = json::parse(&fs::read_file_to_string(&path::join(&[&paths.intermediate, &file])).await.unwrap()).unwrap();
        assert_eq!(json::keys(left.as_object().unwrap()), [format!("{}.md", id(3))], "{file}: the batch is new to myKG again");
    }
    let outs = fs::readdir(&outbox).await.unwrap();
    for task in [&two, &three, &pass1] {
        assert!(outs.contains(&format!("{task}.done")), "other answers stay cached (entry 3's too, though entry 1 quotes it)");
    }
    for task in [&one, &one_retry] {
        assert!(!outs.contains(&format!("{task}.done")) && !outs.contains(&format!("{task}.answer.json")));
    }
    // Idempotent.
    assert!(prepare_relink_batch(&paths, &ids(&[1, 2]), Some(&owns_one)).await.unwrap().is_empty());
}
