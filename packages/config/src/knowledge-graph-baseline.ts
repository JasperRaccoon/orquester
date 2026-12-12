// The Knowledge Graph plugin's baseline of a copy (spec
// docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md, "The baseline"):
// what an imported graph received from its source the last time (the import, or the last update).
// One file in the copy's own directory (`knowledgeGraphBaselinePath`), never exported.
//
// This module imports only zod (`@orquester/config` does not depend on `@orquester/api`).
//
// Tolerance (AGENTS.md): unknown keys pass through. A file this build cannot read THROWS: the copy
// is then treated as one without a baseline (its next update is the inexact kind), never rewritten
// from a guess.

import { z } from "zod";

export const KNOWLEDGE_GRAPH_BASELINE_FILE = "origin.json";
export const KNOWLEDGE_GRAPH_BASELINE_VERSION = 1;

const stringRecord = z.record(z.string());

export const knowledgeGraphBaselineSchema = z
  .object({
    version: z.literal(KNOWLEDGE_GRAPH_BASELINE_VERSION),
    /** The source's lineage id; null when the file it came from had none (exported before updates). */
    sourceLineageId: z.string().nullable().catch(null),
    /** The `exportedAt` of the file last received (ISO), or "" when the file had none. */
    exportedAt: z.string().catch(""),
    /** When this copy last received a file (the import or the update). */
    receivedAt: z.string(),
    /** The source's collection id → this copy's collection id, for every collection the file had. */
    collections: stringRecord.catch({}),
    /** Entry id → its fingerprint as received (`fingerprintKnowledgeEntry` in the daemon), for every entry the file had. */
    entries: stringRecord
  })
  .passthrough();

export type KnowledgeGraphBaselineRecord = z.infer<typeof knowledgeGraphBaselineSchema>;

/** Throws when this build cannot read it. */
export function parseKnowledgeGraphBaseline(raw: unknown): KnowledgeGraphBaselineRecord {
  const parsed = knowledgeGraphBaselineSchema.safeParse(raw);
  if (parsed.success) return parsed.data;
  const issue = parsed.error.issues[0];
  throw new Error(`Not a version-${KNOWLEDGE_GRAPH_BASELINE_VERSION} graph baseline (${issue?.path.join(".") || "the file"}: ${issue?.message ?? "invalid"})`);
}

export function serializeKnowledgeGraphBaseline(record: KnowledgeGraphBaselineRecord): string {
  return `${JSON.stringify(record, null, 2)}\n`;
}
