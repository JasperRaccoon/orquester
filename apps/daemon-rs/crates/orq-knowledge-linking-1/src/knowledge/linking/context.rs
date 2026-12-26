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
use orq_api_5::api_pkg::KnowledgeConceptRef;
use rt::{LocalBoxFuture, Result};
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
const REPLACEMENT: char = '\u{fffd}';
const SEPARATOR: &str = "\n\n";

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
    todo!()
}

/// The context block for an entry's Pass 2 task, or `None` when it has no embedded neighbour with concepts. `room`: the most the block may take
/// (`knowledge_worker_text_size`; the broker's `context_room`; `None`: no limit): the lowest-ranked concepts are left out to fit, and `None` when not
/// even one fits.
pub fn neighbour_context_block(entry_id: &str, view: &dyn KnowledgeLinkGraphView, room: Option<usize>) -> Option<String> {
    todo!()
}

/// The document a Pass 2 prompt extracts from (after its last `DOCUMENT` header), or `None`.
pub fn document_of(user: &str) -> Option<&str> {
    user.rfind(DOCUMENT_MARKER).map(|at| &user[at + DOCUMENT_MARKER.len()..])
}

/// Whether `document` is the mirror file `mirror`, or windows of it as myKG cuts a long entry (see the header).
pub fn document_matches(document: &str, mirror: &str) -> bool {
    todo!()
}

/// Finds the entry a Pass 2 prompt (or its document) is for among the mirror files. The mirrors are read once, and again at most once on a miss (an
/// entry saved since): one locator serves one run. `None` when none or more than one matches.
pub struct EntryDocumentLocator {
    store: Rc<dyn KnowledgeEntryMirror>,
}
impl EntryDocumentLocator {
    pub fn new(store: Rc<dyn KnowledgeEntryMirror>) -> Self {
        todo!()
    }
    /// The entry the prompt `user` is for.
    pub async fn entry_of(&self, user: &str) -> Option<String> {
        todo!()
    }
    /// Reads the mirrors (on first use only).
    pub async fn load(&self) {
        todo!()
    }
    /// The entry a document is from, over the mirrors [`load`](Self::load) read; `None` before that, when none or ambiguous.
    pub fn locate(&self, document: &str) -> Option<String> {
        todo!()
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
    todo!()
}
