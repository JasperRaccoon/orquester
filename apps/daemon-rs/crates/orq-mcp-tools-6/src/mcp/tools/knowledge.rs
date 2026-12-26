//! Port of apps/daemon/src/mcp/tools/knowledge.ts
//!
//! Catalog family `knowledge` (specs 2026-10-23-knowledge-graph-plugin-design, 2026-10-27-knowledge-retrieval-phase0-1-design,
//! 2026-10-27-knowledge-phase2-cross-graph-design, 2026-12-03-knowledge-multiple-graphs-design): the shared knowledge base for in-chat
//! agents (`knowledge_search`, `_get`, `_save`, `_update`, `_delete`, `_merge`, `_collections`, `_insights`) and the two tools of the
//! plugin's own indexing sessions, `knowledge_worker_next_task` and `knowledge_worker_submit`. Chat-only.
//!
//! - **Gating** is the manifest's (`session_tools/manifest.rs`): the family only while the plugin is on; search, get, insights, update,
//!   delete and merge only to a chat that sees a collection; the worker tools only, and alone, to a worker session. The routes enforce
//!   the same on the server (visibility, `KNOWLEDGE_NOT_A_WORKER`), and every refusal they answer comes back here as a clean tool error.
//! - **Visibility** is resolved by the daemon from the calling session: every request names it (`sessionId` in the body or the query)
//!   besides carrying the call's agent principal.
//! - **Graphs**: the tools not addressed by an entry id take `graph` (a name or id), sent as `?graph=`. Left out, the daemon answers from
//!   the one graph the chat can search (else the one it knows), and refuses in one line naming them when it could mean several. A tool
//!   addressed by entry id needs none. A graph the chat does not know answers exactly like one that does not exist.
//! - **Results are compact text**: a few short lines per hit (collections by name, how strongly and by which signals it matched, a
//!   one-line snippet, the entry's ready-made citation) and a paging footer; full text only through `knowledge_get`, in windows of a body.
//! - **Older daemons** answer without the retrieval fields (match, total, cursor, similar entries) or the phase 2 ones (disagreements,
//!   novelty, clusters, merged and similar concepts): whatever is absent is left out of the text, never guessed; a daemon without the
//!   insights route says so.
//! - **No card**: saving, editing, deleting and merging are Act; they change only the knowledge base, and saving must stay fast.
//! - **Worker tasks in parts**: a task whose instructions and input would make a result larger than `KNOWLEDGE_WORKER_RESULT_MAX` (Claude
//!   Code moves a larger one out of the model's sight) is shown in parts; `knowledge_worker_next_task` with `taskId` and `part` reads a
//!   part of the task the chat holds, which the daemon answers without waiting, leasing or counting anything.
//!
//! Everything goes through `DaemonApi` (D-1): this module uses types and pure contracts only.
use orq_api_5::api_pkg::KnowledgeWorkerTask;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use rt::Regex;
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use std::sync::LazyLock;

// --- Limits of what the tools render ---

/// A snippet is shown on one line, at most this many characters.
const KNOWLEDGE_SNIPPET_CHARS: i64 = 280;
/// A concept description in a search hit or a list.
const DESCRIPTION_CHARS: i64 = 200;
/// A disagreement's note (an LLM checker's sentence of up to 500 characters, or a graph edge's context): long enough for the point of
/// disagreement, cut at a sentence or word end.
const NOTE_CHARS: i64 = 400;
/// A concept's own description in `knowledge_get` (myKG merges descriptions: they can grow).
const CONCEPT_DESCRIPTION_CHARS: i64 = 2_000;
/// A concept, type, edge or attribute name, or an alias, wherever it is shown (myKG's, unbounded).
const NAME_CHARS: i64 = 120;
/// `knowledge_get` shows at most this many UTF-8 bytes of body text, split across the entries it reads.
const KNOWLEDGE_GET_BODY_MAX_BYTES: i64 = 48_000;
/// A whole `knowledge_get` answer stays under this many bytes (text results are not capped by the executor; MAX_RESULT_BYTES is
/// 60 000): with several ids, the body window shrinks to leave room for what is around the bodies.
const KNOWLEDGE_GET_OUTPUT_MAX_BYTES: i64 = 57_000;
/// Room kept for a body window's footer line (its numbers are at most six digits each).
const WINDOW_FOOTER_BYTES: i64 = 100;
/// Ids one `knowledge_get` call reads.
const KNOWLEDGE_GET_MAX_IDS: usize = 5;
/// Lists inside one `knowledge_get` answer: reading one item, and each of several.
const GET_LIST_MAX: usize = 12;
const GET_LIST_MAX_SEVERAL: usize = 4;
/// A concept's summary positions and its family's, reading one item or several (a family's are written for up to 12 entries; a
/// summary's for up to 8): every one, the reader's own first.
const GET_POSITIONS_MAX: usize = 20;
/// Similar entries shown with an entry (the daemon sends up to 8): reading one, and each of several.
const GET_SIMILAR_MAX: usize = 8;
const GET_SIMILAR_MAX_SEVERAL: usize = 4;
/// Entries it disagrees with shown with an entry (the daemon sends up to 20), each with its note: every one, reading one entry or
/// several (with several, compactly).
const GET_DISAGREEMENTS_MAX: usize = 20;
/// A disagreement's note when `knowledge_get` reads several entries (one line each).
const COMPACT_NOTE_CHARS: i64 = 240;
/// A title quoted in a list line (a search hit's own title line uses KNOWLEDGE_TITLE_MAX).
const LIST_TITLE_CHARS: i64 = 100;
/// A paging cursor, in characters (the daemon's is a short base64url token).
const KNOWLEDGE_CURSOR_MAX_CHARS: usize = 1_000;
/// A date bound: an ISO date or date-time (the daemon's filter rule, `knowledge/search/filters.rs`).
static ISO_DATE: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^\d{4}-\d{2}-\d{2}(?:[T ][\d:.]+(?:Z|[+-]\d{2}:?\d{2})?)?$"));
static YEAR: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^\d{4}$"));
/// A query, in characters (the search's own `KNOWLEDGE_QUERY_MAX`).
const KNOWLEDGE_QUERY_MAX_CHARS: usize = 1_000;
/// A save item's metadata, in characters: the store's limits (`knowledge/store/validate.rs`), which refuse the whole batch.
const KIND_MAX_CHARS: usize = 40;
const AUTHOR_MAX_CHARS: usize = 120;
const HANDLE_MAX_CHARS: usize = 64;
const URL_MAX_CHARS: usize = 2_048;
/// Collections an agent may create in one save.
const KNOWLEDGE_NEW_COLLECTIONS_MAX: usize = 10;
/// A worker answer, in characters.
const KNOWLEDGE_WORKER_ANSWER_MAX_CHARS: usize = 2_000_000;
/// A collection reference: a name (≤ 60) or an id.
const COLLECTION_REF_MAX: usize = 64;
/// Entries one `knowledge_delete` call removes.
const KNOWLEDGE_DELETE_MAX_IDS: usize = 50;
/// Items per `knowledge_insights` list: at most (the route takes up to 50), and by default.
const KNOWLEDGE_INSIGHTS_MAX_LIMIT: i64 = 20;
const KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT: i64 = 10;
/// Contradicting concept pairs shown for one disagreement; concepts shown for one bridge; an entry's new concepts (the daemon sends up
/// to 8).
const CONTRADICTION_PAIRS_MAX: usize = 3;
const INSIGHT_CONCEPTS_MAX: usize = 5;
const NOVELTY_CONCEPTS_MAX: usize = 8;
/// Entry ids a concept lists beyond the entries it shows in full.
const CONCEPT_ENTRY_IDS_MAX: usize = 200;

// --- Worker tasks in parts ---

/// One part of a worker task's instructions and input; `mid_line`: it stops inside a line the next part continues.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerTaskPart {
    pub text: String,
    pub mid_line: bool,
}

/// The task's body (its instructions and input) as one part when it fits one result, else in parts of at most
/// `KNOWLEDGE_WORKER_PART_MAX`.
pub fn worker_task_parts(task: &KnowledgeWorkerTask) -> Vec<WorkerTaskPart> {
    todo!()
}

/// `text` cut into parts of at most `max` serialized size (`knowledge_worker_text_size`): at line boundaries (the line break between
/// two parts falls away), and a line longer than a part at a character boundary (never inside a surrogate pair). Never empty.
pub fn split_worker_text(text: &str, max: usize) -> Vec<WorkerTaskPart> {
    todo!()
}

// --- The tools ---

fn knowledge_search() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_get() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_save() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_update() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_delete() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_merge() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_collections() -> AnyOrquesterTool {
    todo!()
}

fn knowledge_insights() -> AnyOrquesterTool {
    todo!()
}

fn worker_next_task() -> AnyOrquesterTool {
    todo!()
}

fn worker_submit() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        knowledge_search(), knowledge_get(), knowledge_save(), knowledge_update(), knowledge_delete(), knowledge_merge(),
        knowledge_collections(), knowledge_insights(), worker_next_task(), worker_submit(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn knowledge_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
