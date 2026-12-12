/**
 * Knowledge Graph plugin — a document body's diff for an update preview (update-from-file spec,
 * "The comparison"): paragraphs removed and added between the copy's text and the file's, the
 * unchanged ones collapsed to a count. Paragraphs are separated by blank lines; within a changed
 * stretch, runs of removed and added text are kept in order. Cut at `maxChars` of removed and added
 * text (`truncated`).
 */

import { KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, type KnowledgeTextDiff } from "@orquester/api";

export function paragraphDiff(before: string, after: string, maxChars: number = KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS): KnowledgeTextDiff {
  void before;
  void after;
  void maxChars;
  throw new Error("paragraphDiff: not implemented");
}
