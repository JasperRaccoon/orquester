// The Knowledge Graph plugin's graphs (spec
// docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Storage"): several
// independent knowledge bases side by side. Each graph's directory holds its own record,
// `graph.json` (`knowledgeGraphRecordPath`), so there is no central list to lose.
//
// This module imports only zod: `@orquester/config` does not depend on `@orquester/api`, so the
// id format is MIRRORED from `packages/api/src/knowledge.ts`; keep them in step.
//
// Tolerance (AGENTS.md): the record is `passthrough`, so a field a newer build added survives this
// build's rewrite. A record this build cannot read THROWS: the daemon moves the file aside and
// brings the graph back private (it fails closed) rather than writing over it.
//
// **Any change to an existing field's TYPE or MEANING must bump the record `version`.**

import { z } from "zod";

/** `kg_` + 10 lowercase characters (minted as base32, read as any lowercase alphanumeric). Also the graph's directory name. */
export const KNOWLEDGE_GRAPH_ID_PATTERN = /^kg_[a-z0-9]{10}$/;

/**
 * The root graph: the knowledge base from before graphs existed, whose files are the plugin
 * directory itself. A fixed id, so it never changes even when its record is lost. Never minted:
 * base32 has no `0`.
 */
export const KNOWLEDGE_ROOT_GRAPH_ID = "kg_root000000";

/** A graph's lineage id (`kl_` + 16 lowercase characters): see the record's `lineageId`. */
export const KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN = /^kl_[a-z0-9]{16}$/;

/** `prompts` of a graph record: the prompts written for the first knowledge base (the root graph's). */
export const KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS = "original";
/** `prompts` of a graph record: the subject-neutral prompts, with the graph's subject. */
export const KNOWLEDGE_GRAPH_NEUTRAL_PROMPTS = "neutral";

export function isKnowledgeGraphId(value: unknown): value is string {
  return typeof value === "string" && KNOWLEDGE_GRAPH_ID_PATTERN.test(value);
}

const timestamp = z.string().datetime({ offset: true });

/**
 * Checks SHAPE, not the service's limits (name length, uniqueness): a read that re-applied this
 * build's limits would hide a graph another build stored.
 *
 * `globalChats` that is not a boolean reads as false: a graph is never opened to chats without a
 * profile by a value this build cannot read.
 */
export const knowledgeGraphRecordSchema = z
  .object({
    version: z.literal(1).default(1),
    id: z.string().regex(KNOWLEDGE_GRAPH_ID_PATTERN, "not a graph id"),
    name: z.string().min(1),
    description: z.string().catch("").default(""),
    /** "Visible to chats without a profile". */
    globalChats: z.boolean().catch(false).default(false),
    /** What the material is and what is worth modelling in it (the indexing prompts' subject). */
    subject: z.string().catch("").default(""),
    /**
     * The indexing prompts the graph is linked with, when its place does not say: an imported
     * graph keeps the set it was built with ({@link KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS} for one that
     * was a root graph where it came from). Absent: the root graph's are the original ones, every
     * other graph's the subject-neutral ones. Kept as written, so a newer build's value survives a
     * rewrite; a value this build does not know reads as absent.
     */
    prompts: z.string().optional().catch(undefined),
    /**
     * The graph's lineage id (update-from-file spec): random, minted the first time the graph is
     * exported or imported, never changed. A graph file carries it; a copy names its source by it.
     * Absent: never exported nor imported.
     */
    lineageId: z.string().regex(KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN).optional().catch(undefined),
    /** A copy: the lineage id of the graph it was imported from (and last updated from). */
    sourceLineageId: z.string().regex(KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN).optional().catch(undefined),
    /** Made by an import (from now on; older imports are told by an explicit `prompts`). */
    imported: z.boolean().optional().catch(undefined),
    createdAt: timestamp,
    updatedAt: timestamp,
    /** Set while the graph is being deleted: a daemon that finds it finishes the deletion. */
    deletedAt: timestamp.optional().catch(undefined)
  })
  .passthrough();

export type KnowledgeGraphRecordConfig = z.infer<typeof knowledgeGraphRecordSchema>;

/** The record in a graph's `graph.json`; throws when this build cannot read it. */
export function parseKnowledgeGraphRecord(raw: unknown): KnowledgeGraphRecordConfig {
  const parsed = knowledgeGraphRecordSchema.safeParse(raw);
  if (parsed.success) return parsed.data;
  const issue = parsed.error.issues[0];
  const where = issue && issue.path.length > 0 ? issue.path.join(".") : "the file";
  throw new Error(`Not a version-1 knowledge graph record (${where}: ${issue?.message ?? "invalid"})`);
}
