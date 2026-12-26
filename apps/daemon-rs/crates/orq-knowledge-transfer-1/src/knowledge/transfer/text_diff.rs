//! Port of apps/daemon/src/knowledge/transfer/text-diff.ts
//!
//! Knowledge Graph plugin: a document body's diff for an update preview (update-from-file spec, "The comparison"): paragraphs removed and
//! added between the copy's text and the file's, the unchanged ones collapsed to a count. Paragraphs are separated by blank lines; within a
//! changed stretch, runs of removed and added text are kept in order. Cut at `max_chars` of removed and added text (`truncated`).
//!
//! The diff is Myers' over paragraphs, after the common start and end are set aside. Its work grows with the paragraphs times the edits
//! between them: past `MAX_EDITS` or `MAX_WORK`, the changed middle is shown as wholly replaced (removed, then added) rather than computed.
use orq_api_5::api_pkg::KnowledgeTextDiff;

/// The diff from `before` to `after`. `max_chars` (UTF-16 units): `None` is `KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS`, `Some(usize::MAX)` TS's
/// `Infinity`.
pub fn paragraph_diff(before: &str, after: &str, max_chars: Option<usize>) -> KnowledgeTextDiff {
    todo!()
}
