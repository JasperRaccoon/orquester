//! Port of apps/daemon/src/knowledge/linking/relink.ts
//!
//! Knowledge Graph linking: automatic re-linking (phase 2 spec, "Automatic re-linking", "Link gaps").
//!
//! Entries linked before neighbour context existed (frontmatter `linkContext` absent or below [`LINK_CONTEXT_VERSION`]) and the entries of link gaps
//! (pairs very close in meaning that share no concept, `search/gaps.rs`) are linked again, with context, through the normal run cadence:
//!
//! - Only while no save waits: a run with pending entries links those (plus the batch in flux, below); a run with none takes up to [`relink_batch_max`]
//!   backlog entries (`update` mode). Re-linked entries are not new content: they never count toward schema growth.
//! - Only while neighbour context can be built (an embedder is loaded), and only entries with a vector (no vector, no neighbours: re-linking it would buy
//!   nothing, so a model install or a backfill in progress never spends tokens on context-less re-links).
//! - Once per entry, linking-context version and content hash (`relink.attempts`): an entry re-linked at the current version and hash is not taken again
//!   even if its version could not be recorded (no context block for it, a write that failed, a file that does not read), so nothing loops.
//! - An entry a run failed to extract (myKG's `failed_chunks.json`, or a Pass 2 batch myKG failed: it is out of the graph) is re-linked too, the same as a
//!   re-link that failed: tried again up to [`RELINK_RETRIES_MAX`] more times at that version and hash, then given up on (the run's `lastError` names it; an
//!   edit tries again). Re-linking clears its cached answer, so the answer that failed is not given to myKG again.
//! - The order: the batch in flux (`prepared`), then failed re-links due a retry, then gap-queued entries, then outdated ones, oldest save first.
//!
//! myKG would not re-extract an unchanged entry, and would answer it from its cache if it did, so before the child of a run with a batch is spawned
//! ([`prepare_relink_batch`]):
//! 1. the entries' keys are dropped from `file_manifest.json` and the committed copy (`mykg_files.rs` `drop_manifest_entries`): myKG's `--update` sees them
//!    as new, evicts their shards (per-file and `pass2_raw_batches`) and extracts them again;
//! 2. their cached Pass 2 answers are removed (`inbox.rs` `clear_answered_tasks`, each task's document matched to exactly one entry, `context.rs`): myKG asks
//!    again under the same task id, and the worker's view of that task carries the context. myKG's prompt is unchanged, so this is the only way the new prompt
//!    is used.
//!
//! Step 2 runs once per entry (`prepared`, persisted before the spawn): a resumed or retried run keeps the answers it already got WITH context. Step 1 runs
//! every time (idempotent). An entry leaves `prepared` once a run that succeeded gave it a verdict.
//!
//! Resumable and idempotent: the backlog is read from the entries themselves; the run record keeps its batch (`relink_entry_ids`); pauses are the run queue's
//! own (plugin off, not installed, usage limit, no account, error retry).
use indexmap::IndexSet;
use orq_api_5::api_pkg::{KnowledgeEntryMeta, KnowledgeLinkState, KnowledgeRelinkProgress};
use orq_config_3::config_pkg::{KnowledgeRelinkAttemptRecord, KnowledgeRelinkStateRecord};
use orq_knowledge_linking_1::knowledge::linking::context::document_of;
use orq_knowledge_linking_1::knowledge::linking::inbox::clear_answered_tasks;
use orq_knowledge_linking_1::knowledge::linking::mykg_files::{MykgSessionPaths, drop_manifest_entries};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryMirror, KnowledgeStorePort, KnowledgeVectorIndex};
use orq_knowledge_search_3::knowledge::search::gaps::{FindLinkGapsOptions, KnowledgeLinkGapPair, find_link_gaps};
use rt::{Result, sort, str16};
use serde_json::Map;
use std::rc::Rc;

pub use orq_knowledge_linking_1::knowledge::linking::context::LINK_CONTEXT_VERSION;

/// Entries re-linked by one run at most, with few worker chats ([`relink_batch_max`]).
pub const RELINK_BATCH_MAX: usize = 25;
/// Re-linked entries per worker chat in one run: each run pays myKG's whole pipeline once, so more chats take a larger batch.
pub const RELINK_ENTRIES_PER_CHAT: usize = 5;

/// Entries one run re-links at most with `concurrency` worker chats: [`RELINK_ENTRIES_PER_CHAT`] each, at least [`RELINK_BATCH_MAX`].
pub fn relink_batch_max(concurrency: i64) -> usize {
    RELINK_BATCH_MAX.max(usize::try_from(concurrency).unwrap_or(0).saturating_mul(RELINK_ENTRIES_PER_CHAT))
}

/// Link-gap pairs considered after a graph load, closest first.
pub const LINK_GAPS_MAX: usize = 200;
/// Re-links of an entry whose re-link failed to extract it, at one version and content hash, after the first.
pub const RELINK_RETRIES_MAX: i64 = 2;

/// What re-linking reads of the entries. An `Rc<dyn KnowledgeStorePort>` is one.
pub trait RelinkStore {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]>;
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>>;
    fn link_context(&self, id: &str) -> Option<i64>;
}
impl RelinkStore for Rc<dyn KnowledgeStorePort> {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        KnowledgeEntryMirror::list_meta(&**self)
    }
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>> {
        KnowledgeStorePort::get_meta(&**self, id)
    }
    fn link_context(&self, id: &str) -> Option<i64> {
        KnowledgeStorePort::link_context(&**self, id)
    }
}

/// Linked with an older (or no) context version.
pub fn is_outdated(store: &dyn RelinkStore, meta: &KnowledgeEntryMeta) -> bool {
    meta.link_state == KnowledgeLinkState::Linked && store.link_context(&meta.id).unwrap_or(0) < LINK_CONTEXT_VERSION
}

/// The entry's last re-link, when it was at the current linking-context version and its current content.
fn attempt_now<'a>(relink: &'a KnowledgeRelinkStateRecord, id: &str, content_hash: &str) -> Option<&'a KnowledgeRelinkAttemptRecord> {
    relink.attempts.get(id).filter(|attempt| attempt.version == LINK_CONTEXT_VERSION && attempt.content_hash == content_hash)
}

/// A failed entry due another try: one no re-link took at this version and content yet (a run failed to extract it), or one whose re-link failed and has
/// retries left.
pub fn relink_retry_due(relink: &KnowledgeRelinkStateRecord, meta: &KnowledgeEntryMeta) -> bool {
    meta.link_state == KnowledgeLinkState::Failed
        && attempt_now(relink, &meta.id, &meta.content_hash).is_none_or(|attempt| attempt.failures <= RELINK_RETRIES_MAX)
}

/// Entries still to re-link, in the order they are taken (see the module header). `exclude`: the pending entries (a save's run links them anyway).
/// `candidates`: whether new entries may join (false while context cannot be built: only the batch in flux is kept). `has_vector`: whether the entry has a
/// vector from the current model (one without is never taken; TS's default says yes). `linked`: whether linked entries are re-linked (gap-queued and
/// outdated ones; the `relink` setting; TS's default is true): off, only the batch in flux and failed entries due a retry are taken.
pub fn relink_backlog(
    relink: &KnowledgeRelinkStateRecord,
    store: &dyn RelinkStore,
    exclude: &IndexSet<String>,
    candidates: bool,
    has_vector: &dyn Fn(&str) -> bool,
    linked: bool,
) -> Vec<String> {
    let mut out: IndexSet<String> = relink.prepared.iter().filter(|id| store.get_meta(id).is_some() && !exclude.contains(*id)).cloned().collect();
    if !candidates {
        return out.into_iter().collect();
    }
    let metas: Vec<Rc<KnowledgeEntryMeta>> = store.list_meta().iter().filter(|meta| !exclude.contains(&meta.id) && has_vector(&meta.id)).cloned().collect();
    // Oldest save first.
    let by_save = |wanted: &dyn Fn(&KnowledgeEntryMeta) -> bool| -> Vec<String> {
        let mut found: Vec<&Rc<KnowledgeEntryMeta>> = metas.iter().filter(|meta| wanted(meta)).collect();
        sort::sort_by(&mut found, |a, b| str16::compare(&a.saved_at, &b.saved_at).then_with(|| str16::compare(&a.id, &b.id)));
        found.into_iter().map(|meta| meta.id.clone()).collect()
    };
    out.extend(by_save(&|meta| relink_retry_due(relink, meta)));
    if !linked {
        return out.into_iter().collect();
    }
    for id in &relink.gap_queue {
        let is_linked = store.get_meta(id).is_some_and(|meta| meta.link_state == KnowledgeLinkState::Linked);
        if is_linked && !exclude.contains(id) && has_vector(id) {
            out.insert(id.clone());
        }
    }
    // Re-linked at this version and content already: its version could not be recorded (no context block for it, or the write failed); taking it again would
    // only loop.
    out.extend(by_save(&|meta| is_outdated(store, meta) && attempt_now(relink, &meta.id, &meta.content_hash).is_none()));
    out.into_iter().collect()
}

/// One entry of [`record_relink_attempts`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettledRelink {
    pub id: String,
    pub content_hash: String,
    /// Its extraction failed.
    pub failed: bool,
}

/// Records the re-link of each of a successful run's batch entries that got a verdict at the current version and its content hash then. Answers the
/// entries given up on now (failed past [`RELINK_RETRIES_MAX`] retries).
pub fn record_relink_attempts(relink: &mut KnowledgeRelinkStateRecord, settled: &[SettledRelink]) -> Vec<String> {
    let mut given_up = Vec::new();
    for SettledRelink { id, content_hash, failed } in settled {
        let before = attempt_now(relink, id, content_hash).map_or(0, |attempt| attempt.failures);
        let failures = if *failed { before + 1 } else { 0 };
        let record = KnowledgeRelinkAttemptRecord { version: LINK_CONTEXT_VERSION, content_hash: content_hash.clone(), failures, extra: Map::new() };
        relink.attempts.insert(id.clone(), record);
        if failures == RELINK_RETRIES_MAX + 1 {
            given_up.push(id.clone());
        }
    }
    given_up
}

/// The next run's batch: everything in flux, then the backlog up to `max` ([`relink_batch_max`]; TS's default is [`RELINK_BATCH_MAX`]). `with_pending`: a
/// save's run carries only the batch in flux.
pub fn pick_relink_batch(relink: &KnowledgeRelinkStateRecord, backlog: &[String], with_pending: bool, max: usize) -> Vec<String> {
    let prepared: IndexSet<&String> = relink.prepared.iter().collect();
    let (mut batch, rest): (Vec<String>, Vec<String>) = backlog.iter().cloned().partition(|id| prepared.contains(id));
    // A save's run carries only the batch in flux (myKG re-extracts it anyway): saves are served first.
    if !with_pending {
        let room = max.saturating_sub(batch.len());
        batch.extend(rest.into_iter().take(room));
    }
    batch
}

/// Status `relink`: `None` when nothing is left.
pub fn relink_status(relink: &KnowledgeRelinkStateRecord, pending: usize) -> Option<KnowledgeRelinkProgress> {
    (pending > 0).then(|| KnowledgeRelinkProgress { pending: pending as i64, done: relink.done, total: pending as i64 + relink.done })
}

/// A successful run's verdicts: `settled` entries (linked or failed) leave the gap queue and the batch in flux; the batch's settled entries count as done.
/// Ids no longer stored are dropped everywhere.
pub fn settle_relink(relink: &mut KnowledgeRelinkStateRecord, settled: &[String], batch: &[String], exists: &dyn Fn(&str) -> bool) {
    let gone: IndexSet<&String> = settled.iter().collect();
    let in_batch: IndexSet<&String> = batch.iter().collect();
    relink.done += settled.iter().filter(|id| in_batch.contains(id)).count() as i64;
    relink.gap_queue.retain(|id| !gone.contains(id) && exists(id));
    relink.prepared.retain(|id| !gone.contains(id) && exists(id));
    relink.gap_pairs.retain(|key, _| {
        let mut ids = key.split(' ');
        let mut stored = || ids.next().is_some_and(|id| !id.is_empty() && exists(id));
        stored() && stored()
    });
    relink.attempts.retain(|id, _| exists(id));
}

/// Nothing is left: the next wave counts from zero.
pub fn reset_relink_wave(relink: &mut KnowledgeRelinkStateRecord, backlog: usize) {
    if backlog == 0 {
        relink.done = 0;
    }
}

/// Options of [`queue_link_gaps`].
#[derive(Clone, Copy)]
pub struct QueueLinkGapsOptions<'a> {
    /// Linked entries (all of them: re-linking is not scoped).
    pub ids: &'a [String],
    pub index: &'a dyn KnowledgeVectorIndex,
    /// The concepts linked to an entry, as `link_gap_concept_key`s.
    pub concepts_of: &'a dyn Fn(&str) -> IndexSet<String>,
    pub hash_of: &'a dyn Fn(&str) -> Option<String>,
    /// The model's `strong` threshold.
    pub minimum: f64,
}

/// Runs a closure on the live re-link state. [`queue_link_gaps`] reads it again after each await (the state moves meanwhile) and never calls anything else
/// from inside the closure, so it may borrow a `RefCell`: `&|f| f(&mut relink.borrow_mut())`.
pub type RelinkAccess<'a> = &'a dyn Fn(&mut dyn FnMut(&mut KnowledgeRelinkStateRecord));

/// Link gaps after a graph load: both entries of each NEW pair join the gap queue once. A pair is recorded with both content hashes, so it is queued again
/// only after one of them is edited. Answers the entries newly queued.
pub async fn queue_link_gaps(relink: RelinkAccess<'_>, options: QueueLinkGapsOptions<'_>) -> Vec<String> {
    // A pair already recorded at both entries' current hashes is left out inside the scan, so the limit counts new pairs only (else the queue would stop
    // growing after the first LINK_GAPS_MAX).
    let recorded = |a: &str, b: &str| -> bool {
        let (Some(hash_a), Some(hash_b)) = ((options.hash_of)(a), (options.hash_of)(b)) else { return false };
        let (key, hashes) = (format!("{a} {b}"), format!("{hash_a} {hash_b}"));
        let mut known = false;
        relink(&mut |relink| known = relink.gap_pairs.get(&key) == Some(&hashes));
        known
    };
    let pairs = find_link_gaps(FindLinkGapsOptions {
        ids: options.ids,
        index: options.index,
        concepts_of: options.concepts_of,
        minimum: options.minimum,
        limit: LINK_GAPS_MAX,
        exclude: Some(&recorded),
        neighbours: None,
        related: None,
    })
    .await;
    let hash_of = |id: &str| (options.hash_of)(id).filter(|hash| !hash.is_empty());
    let found: Vec<(KnowledgeLinkGapPair, String)> =
        pairs.into_iter().filter_map(|pair| hash_of(&pair.a).zip(hash_of(&pair.b)).map(|(a, b)| (pair, format!("{a} {b}")))).collect();
    let mut added: Vec<String> = Vec::new();
    relink(&mut |relink| {
        let mut queued: IndexSet<String> = relink.gap_queue.iter().cloned().collect();
        for (pair, hashes) in &found {
            let key = format!("{} {}", pair.a, pair.b);
            if relink.gap_pairs.get(&key) == Some(hashes) {
                continue;
            }
            relink.gap_pairs.insert(key, hashes.clone());
            for id in [&pair.a, &pair.b] {
                if queued.insert(id.clone()) {
                    added.push(id.clone());
                }
            }
        }
        relink.gap_queue = queued.into_iter().collect();
    });
    added
}

/// Before the child of a run with a re-link batch starts (see the module header): drops the batch's manifest keys (always) and clears the cached Pass 2
/// answers whose document `fresh` claims (one of the entries not yet `prepared`: the document located to exactly that entry, `context.rs`
/// `EntryDocumentLocator::locate`; `None`: none). The caller records them as `prepared` and persists that before spawning. Answers the task ids cleared.
pub async fn prepare_relink_batch(paths: &MykgSessionPaths, batch: &[String], fresh: Option<&dyn Fn(&str) -> bool>) -> Result<Vec<String>> {
    drop_manifest_entries(paths, batch).await?;
    let Some(fresh) = fresh else { return Ok(Vec::new()) };
    clear_answered_tasks(&paths.intermediate, &|envelope| envelope.step == "pass2" && document_of(&envelope.user).is_some_and(fresh)).await
}

#[cfg(test)]
#[path = "relink_test.rs"]
mod relink_test;
