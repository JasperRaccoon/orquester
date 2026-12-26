//! Port of apps/daemon/src/knowledge/linking/context.ts
//!
//! Knowledge Graph linking: neighbour context for Pass 2 (phase 2 spec, "Neighbour context").
//!
//! myKG extracts each entry on its own (one Pass 2 task per entry, `batch_per_file`), so it never sees what similar entries already said and names
//! the same thing in slightly different ways. A worker is therefore shown, after myKG's prompt, a block naming up to [`CONTEXT_CONCEPTS_MAX`]
//! concepts of the entry's [`CONTEXT_NEIGHBOURS`] nearest neighbours, with the instruction to reuse a listed name only for the same thing at the same
//! specificity (a different number, duration, quantity, tool or condition keeps a concept of its own) and never to extract a listed concept the
//! document does not mention. It is added by `InboxBroker`'s view only: the task file, its id and myKG's answer cache are untouched (the prompt
//! overlay, whose digest forces a reinstall, is not changed).
//!
//! Neighbours: entries with vectors from the current model AND at least one concept (one without concepts has nothing to offer), at cosine ≥ the
//! model's `minimum` (an unrelated entry's concepts would only cost tokens), closest first by entry vector. Concepts: ranked by the summed similarity
//! of the neighbours that have them (shared by several close entries first), then by the closest neighbour's order, then by name.
//!
//! The entry a task is for: myKG's Pass 2 prompt ends with `DOCUMENT\n========\n<text>` (`pass2.py` `_build_extraction_prompt`; a retry prefixes the
//! same prompt). The label (`pass2 chunk <batch>`) does not name the file, so the document is matched against the mirror files, exactly: the whole
//! mirror, or, for an entry longer than one chunk, its chunk windows as myKG cuts them (`chunker.py` `chunk_file`: [`MYKG_CHUNK_TOKENS`]-token
//! windows, overlapping, the first at the mirror's start; `pass2_batch.py` joins a file's windows that fit one batch with a blank line). Text one
//! entry quotes from another never makes it that entry's.
//!
//! Search is reached only through [`KnowledgeLinkGraphView`], injected by `knowledge/service.rs`. Every length is in UTF-16 units.
use super::inbox::InboxContextFor;
use super::mykg_config::MYKG_CHUNK_TOKENS;
use crate::knowledge::ports::{KnowledgeEntryMirror, KnowledgeVectorIndex};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConceptRef, knowledge_worker_text_size};
use rt::{LocalBoxFuture, Promise, Result, fs, path, re, sort, str16};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

/// The linking-context version recorded per entry (`KnowledgeStorePort::set_link_context`); bump it when the context changes: every entry linked at
/// an older one is re-linked once (`relink.rs`). 2: a listed name is reused only at the same specificity; a different number, duration, quantity,
/// tool or condition keeps a concept of its own (version 1 folded "warm it up for 48 hours" into a listed generic warm-up whose description said 1-2
/// days).
pub const LINK_CONTEXT_VERSION: i64 = 2;
pub const CONTEXT_NEIGHBOURS: usize = 5;
pub const CONTEXT_CONCEPTS_MAX: usize = 40;
pub const CONTEXT_HEADING: &str = "KNOWN CONCEPTS FROM SIMILAR ENTRIES";
/// The steps whose view carries the context.
pub const CONTEXT_STEPS: &[&str] = &["pass2"];

const DOCUMENT_MARKER: &str = "\n\nDOCUMENT\n========\n";
/// The fewest characters (UTF-16 units) a full chunk window holds: [`MYKG_CHUNK_TOKENS`] tokens of at least one UTF-8 byte each, at most 4 bytes
/// (2 units) or 3 bytes (1 unit) per character. A mirror shorter than this is never cut into windows, and every window but a file's last is longer.
pub const WINDOW_MIN_CHARS: usize = MYKG_CHUNK_TOKENS as usize / 4;
/// How much of a window's start is looked up in a mirror before it is compared in full.
const PROBE_CHARS: usize = 64;
/// What a UTF-8 decode puts where a window cut a character in two.
const REPLACEMENT: u16 = 0xfffd;
/// The blank line between two windows, in UTF-16 units.
const SEPARATOR: [u16; 2] = [0x0a, 0x0a];

/// What linking reads of search and the concept graph (`knowledge/service.rs` builds it). A method with a default body is one TS leaves out.
pub trait KnowledgeLinkGraphView {
    /// The vector index of the moment (entry vectors, the model's thresholds).
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex>;
    /// The concepts linked to an entry in the loaded graph.
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]>;
    /// Concept ids joined to this one by a `contradicts` edge, either direction.
    fn contradicting(&self, concept_id: &str) -> Vec<String>;
    /// Moves whenever an entry's concepts may have changed (`KnowledgeGraph::content_revision`); `None`: unknown (every link-gap scan runs).
    fn graph_revision(&self) -> Option<i64> {
        None
    }
    /// Resolves once the vector index has loaded its cache and finished embedding (a start, or a new embedder): linking looks again then, since
    /// re-linking and pair checks need entry vectors. `None`: linking only looks again on its own changes.
    fn vectors_settled(&self) -> Option<LocalBoxFuture<'static, Result<()>>> {
        None
    }
    /// A concept's vector from a calibrated model (concept merges' concept vectors), `None` while there is none (pair checks' "numbers" tier finds
    /// nothing).
    fn concept_vector(&self, _concept_id: &str) -> Option<Rc<[f32]>> {
        None
    }
    /// Whether two concepts answer the same question (`KnowledgeGraph::same_question`: concept families when injected, else close concept vectors
    /// with a telling name word in common); by default never (pair checks' "numbers" tier then pairs only names that differ in their numbers alone).
    fn same_question(&self, _a: &KnowledgeConceptRef, _b: &KnowledgeConceptRef) -> bool {
        false
    }
}

/// Whether neighbour context can be built: an embedder is loaded.
pub fn context_ready(view: Option<&dyn KnowledgeLinkGraphView>) -> bool {
    view.is_some_and(|view| view.vectors().thresholds().is_some())
}

/// An entry close to another one.
#[derive(Clone, Debug, PartialEq)]
pub struct Neighbour {
    pub entry_id: String,
    pub similarity: f64,
}

/// The `k` entries closest to `entry_id` by entry vector that `accept` passes, at cosine ≥ `minimum`.
pub fn nearest_neighbours(
    index: &dyn KnowledgeVectorIndex,
    entry_id: &str,
    k: usize,
    minimum: f64,
    accept: &dyn Fn(&str) -> bool,
) -> Vec<Neighbour> {
    let Some(vector) = index.entry_vector(entry_id) else { return Vec::new() };
    let mut out: Vec<Neighbour> = Vec::new();
    for id in index.embedded_ids().iter() {
        if id == entry_id || !accept(id) {
            continue;
        }
        let Some(other) = index.entry_vector(id).filter(|other| other.len() == vector.len()) else { continue };
        let mut dot = 0.0;
        for (a, b) in vector.iter().zip(other.iter()) {
            dot += f64::from(*a) * f64::from(*b);
        }
        if dot >= minimum {
            out.push(Neighbour { entry_id: id.clone(), similarity: dot });
        }
    }
    sort::sort_by(&mut out, |a, b| {
        let by_similarity = b.similarity.partial_cmp(&a.similarity).unwrap_or(Ordering::Equal);
        by_similarity.then_with(|| name_order(&a.entry_id, &b.entry_id))
    });
    out.truncate(k);
    out
}

/// TS `a < b ? -1 : 1`.
fn name_order(a: &str, b: &str) -> Ordering {
    if str16::compare(a, b) == Ordering::Less { Ordering::Less } else { Ordering::Greater }
}

/// The context block for an entry's Pass 2 task, or `None` when it has no embedded neighbour with concepts. `room`: the most the block may take
/// (`knowledge_worker_text_size`; the broker's `context_room`; `None`: no limit): the lowest-ranked concepts are left out to fit, and `None` when not
/// even one fits.
pub fn neighbour_context_block(entry_id: &str, view: &dyn KnowledgeLinkGraphView, room: Option<usize>) -> Option<String> {
    let index = view.vectors();
    let thresholds = index.thresholds()?;
    let neighbours = nearest_neighbours(&*index, entry_id, CONTEXT_NEIGHBOURS, thresholds.minimum, &|id| !view.concepts_of(id).is_empty());
    struct Ranked {
        concept: KnowledgeConceptRef,
        score: f64,
        order: usize,
    }
    let mut ranked: IndexMap<String, Ranked> = IndexMap::new();
    for neighbour in &neighbours {
        for concept in view.concepts_of(&neighbour.entry_id).iter() {
            if let Some(seen) = ranked.get_mut(&concept.id) {
                seen.score += neighbour.similarity;
            } else {
                let order = ranked.len();
                ranked.insert(concept.id.clone(), Ranked { concept: concept.clone(), score: neighbour.similarity, order });
            }
        }
    }
    if ranked.is_empty() {
        return None;
    }
    let mut concepts: Vec<Ranked> = ranked.into_values().collect();
    sort::sort_by(&mut concepts, |a, b| {
        let by_score = b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal);
        by_score.then_with(|| a.order.cmp(&b.order)).then_with(|| name_order(&a.concept.name, &b.concept.name))
    });
    concepts.truncate(CONTEXT_CONCEPTS_MAX);
    let lines: Vec<String> = concepts.iter().map(|ranked| format!("- {}: {}", one_line(&ranked.concept.r#type), one_line(&ranked.concept.name))).collect();
    let head = [
        CONTEXT_HEADING,
        &"=".repeat(CONTEXT_HEADING.len()),
        "These concepts are already in the knowledge graph, taken from the entries most similar to the document above.",
        "Reuse a listed type and name only when the document states the same thing at the same specificity: then extract it under exactly that type and name instead of a variant of the name.",
        r#"Keep a concept of its own, named for what the document says, when the document states a different number, duration, quantity, tool or condition, or a more specific or more general version ("Warm up the account for 48 hours" is not "Post the first video after 1-2 days")."#,
        "Never reuse a listed name whose claim differs from the document's, and never extract a listed concept the document does not mention.",
    ]
    .join("\n");
    // Each concept line adds its own size and a line break (2 serialized).
    let mut size = knowledge_worker_text_size(&head);
    let mut fit = 0;
    for line in &lines {
        size += 2 + knowledge_worker_text_size(line);
        if room.is_some_and(|room| size > room) {
            break;
        }
        fit += 1;
    }
    if fit == 0 {
        return None;
    }
    let mut block = head;
    for line in &lines[..fit] {
        block.push('\n');
        block.push_str(line);
    }
    Some(block)
}

fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// The document a Pass 2 prompt extracts from (after its last `DOCUMENT` header), or `None`.
pub fn document_of(user: &str) -> Option<&str> {
    user.rfind(DOCUMENT_MARKER).map(|at| &user[at + DOCUMENT_MARKER.len()..])
}

/// Whether `document` is the mirror file `mirror`, or windows of it as myKG cuts a long entry (see the header).
pub fn document_matches(document: &str, mirror: &str) -> bool {
    let doc = str16::trim(document);
    if doc.is_empty() {
        return false;
    }
    let text = str16::trim(mirror);
    doc == text || is_windows_of(&str16::units(str16::trim_end(document)), &str16::units(text))
}

/// `text.indexOf(probe, from)` over units; `probe` is not empty.
fn index_of(text: &[u16], probe: &[u16], from: usize) -> Option<usize> {
    let first = *probe.first()?;
    let last = text.len().checked_sub(probe.len())?;
    let mut at = from;
    while at <= last {
        at += text[at..=last].iter().position(|unit| *unit == first)?;
        if text[at..].starts_with(probe) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// `doc.lastIndexOf("\n\n", from)` over units.
fn last_separator(doc: &[u16], from: usize) -> Option<usize> {
    let last = doc.len().checked_sub(SEPARATOR.len())?;
    (0..=from.min(last)).rev().find(|at| doc[*at..].starts_with(&SEPARATOR))
}

/// Whether `doc` is one or more consecutive chunk windows of `text` (a trimmed mirror at least a window long), joined by a blank line: each window is
/// found in `text` whole, starting inside the one before (they overlap), and is a full window (at least [`WINDOW_MIN_CHARS`]) unless it is the mirror's
/// last (it ends where the mirror does). A window cut inside a character carries U+FFFD at its edges, which is skipped.
fn is_windows_of(doc: &[u16], text: &[u16]) -> bool {
    if text.len() < WINDOW_MIN_CHARS {
        return false;
    }
    let mut pos = 0;
    // The window before: its start and end in `text`.
    let mut previous: Option<(usize, usize)> = None;
    while pos < doc.len() {
        while doc.get(pos) == Some(&REPLACEMENT) {
            pos += 1;
        }
        let probe = &doc[pos..(pos + PROBE_CHARS).min(doc.len())];
        if probe.is_empty() {
            return previous.is_some();
        }
        // The longest run of `doc` from `pos` that `text` holds, starting after the previous window's start.
        let mut found: Option<usize> = None;
        let mut run = 0;
        let mut next_at = index_of(text, probe, previous.map_or(0, |(start, _)| start + 1));
        while let Some(at) = next_at {
            let mut n = probe.len();
            while pos + n < doc.len() && at + n < text.len() && doc[pos + n] == text[at + n] {
                n += 1;
            }
            if n > run {
                found = Some(at);
                run = n;
            }
            if pos + n == doc.len() {
                break;
            }
            next_at = index_of(text, probe, at + 1);
        }
        let Some(start) = found else { return false };
        // Where this window ends: the document's end, or the blank line before the next window (the run may have gone past it where the mirror has a
        // blank line too).
        let mut end = pos + run;
        let next;
        if end == doc.len() {
            next = end;
        } else {
            let mut cut = end;
            while doc.get(cut) == Some(&REPLACEMENT) {
                cut += 1;
            }
            let separator = if doc[cut..].starts_with(&SEPARATOR) { Some(cut) } else { last_separator(doc, end) };
            let Some(separator) = separator.filter(|separator| *separator > pos) else { return false };
            end = end.min(separator);
            next = separator + SEPARATOR.len();
        }
        let length = end - pos;
        let window = (start, start + length);
        if previous.is_some_and(|(previous_start, previous_end)| window.0 <= previous_start || window.0 > previous_end) {
            return false;
        }
        let last = next >= doc.len();
        if length < WINDOW_MIN_CHARS && !(last && window.1 == text.len()) {
            return false;
        }
        previous = Some(window);
        pos = next;
    }
    previous.is_some()
}

/// The mirrors as a locator reads them: by whole (trimmed) text, and the ones long enough to have windows.
#[derive(Default)]
struct MirrorIndex {
    /// Trimmed mirror text: its entry (`None`: two entries have that text).
    exact: IndexMap<String, Option<String>>,
    /// Mirrors at least a window long, trimmed: the entry and its UTF-16 units.
    long: Vec<(String, Vec<u16>)>,
}

/// [`locate_document`]'s answer.
enum Located {
    Nowhere,
    /// More than one entry.
    Ambiguous,
    Entry(String),
}
impl Located {
    fn entry(self) -> Option<String> {
        match self {
            Located::Entry(id) => Some(id),
            Located::Nowhere | Located::Ambiguous => None,
        }
    }
}

/// The entry `document` is from: an entry whose whole mirror it is comes first (so another entry quoting it never claims it), else the one entry it is
/// windows of.
fn locate_document(document: &str, index: &MirrorIndex) -> Located {
    let exact = str16::trim(document);
    if exact.is_empty() {
        return Located::Nowhere;
    }
    if let Some(owner) = index.exact.get(exact) {
        return owner.clone().map_or(Located::Ambiguous, Located::Entry);
    }
    let doc = str16::units(str16::trim_end(document));
    let mut hit: Option<&str> = None;
    for (id, text) in &index.long {
        if !is_windows_of(&doc, text) {
            continue;
        }
        if hit.is_some() {
            return Located::Ambiguous;
        }
        hit = Some(id);
    }
    hit.map_or(Located::Nowhere, |id| Located::Entry(id.to_owned()))
}

/// Finds the entry a Pass 2 prompt (or its document) is for among the mirror files. The mirrors are read once, and again at most once on a miss (an
/// entry saved since): one locator serves one run. `None` when none or more than one matches.
pub struct EntryDocumentLocator {
    store: Rc<dyn KnowledgeEntryMirror>,
    index: RefCell<Option<Rc<MirrorIndex>>>,
    reloaded: Cell<bool>,
}
impl EntryDocumentLocator {
    pub fn new(store: Rc<dyn KnowledgeEntryMirror>) -> Self {
        Self { store, index: RefCell::new(None), reloaded: Cell::new(false) }
    }
    /// The entry the prompt `user` is for.
    pub async fn entry_of(&self, user: &str) -> Option<String> {
        let document = document_of(user)?;
        let found = locate_document(document, &*self.loaded().await);
        if !matches!(found, Located::Nowhere) || self.reloaded.get() {
            return found.entry();
        }
        self.reloaded.set(true);
        let index = self.read().await;
        self.index.replace(Some(index.clone()));
        locate_document(document, &index).entry()
    }
    /// Reads the mirrors (on first use only).
    pub async fn load(&self) {
        self.loaded().await;
    }
    /// The entry a document is from, over the mirrors [`load`](Self::load) read; `None` before that, when none or ambiguous.
    pub fn locate(&self, document: &str) -> Option<String> {
        let index = self.index.borrow().clone()?;
        locate_document(document, &index).entry()
    }

    async fn loaded(&self) -> Rc<MirrorIndex> {
        let index = self.index.borrow().clone();
        if let Some(index) = index {
            return index;
        }
        let index = self.read().await;
        self.index.replace(Some(index.clone()));
        index
    }
    async fn read(&self) -> Rc<MirrorIndex> {
        let mut index = MirrorIndex::default();
        for meta in self.store.list_meta().iter() {
            let id = &meta.id;
            let file = path::join(&[self.store.mykg_input_dir(), &format!("{id}.md")]);
            let Ok(raw) = fs::read_file_to_string(&file).await else { continue };
            let text = str16::trim(&raw);
            let owner = if index.exact.contains_key(text) { None } else { Some(id.clone()) };
            index.exact.insert(text.to_owned(), owner);
            let units = str16::units(text);
            if units.len() >= WINDOW_MIN_CHARS {
                index.long.push((id.clone(), units));
            }
        }
        Rc::new(index)
    }
}

/// The broker's `context_for` for one run: the block for Pass 2 tasks whose entry is found, else `None`; fitted to `room` (the broker's
/// `context_room`; no block when nothing fits; `usize::MAX`: TS's default, no limit). `on_context`: called with each entry a task was shown a block
/// for: only for a block it answers, and the broker shows every block it is answered (only those entries record [`LINK_CONTEXT_VERSION`] when the run
/// links them).
pub fn link_context_provider(
    store: Rc<dyn KnowledgeEntryMirror>,
    view: Rc<dyn KnowledgeLinkGraphView>,
    on_context: Option<Rc<dyn Fn(&str)>>,
) -> InboxContextFor {
    let locator = Rc::new(EntryDocumentLocator::new(store));
    // Once per task: a task handed out again (a released lease) gets the same block. (TS forgets a failed one; building one cannot fail here.)
    let blocks: RefCell<IndexMap<String, Promise<Option<String>>>> = RefCell::default();
    Rc::new(move |envelope, room| {
        if !CONTEXT_STEPS.contains(&envelope.step.as_str()) || !context_ready(Some(&*view)) || room == 0 {
            return Box::pin(async { Ok(None) });
        }
        let known = blocks.borrow().get(&envelope.task_id).cloned();
        let block = known.unwrap_or_else(|| {
            let task_id = envelope.task_id.clone();
            let (locator, view, on_context) = (locator.clone(), view.clone(), on_context.clone());
            let block = rt::spawn(async move {
                let entry_id = locator.entry_of(&envelope.user).await?;
                let block = neighbour_context_block(&entry_id, &*view, Some(room))?;
                if let Some(on_context) = &on_context {
                    on_context(&entry_id);
                }
                Some(block)
            });
            blocks.borrow_mut().insert(task_id, block.clone());
            block
        });
        Box::pin(async move { Ok(block.await) })
    })
}
