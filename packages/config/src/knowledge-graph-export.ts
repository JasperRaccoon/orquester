// The Knowledge Graph plugin's graph file (spec
// docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md, "The graph file"): one
// graph, complete, as a `.zip` another Orquester imports as a new graph. This is its marker,
// `orquester-export.json`, which an import requires.
//
// This module imports only zod (`@orquester/config` does not depend on `@orquester/api`).
//
// **Any change to the meaning of the file's contents must bump `KNOWLEDGE_GRAPH_EXPORT_VERSION`:**
// an import refuses a file of a higher version instead of guessing at it.

import { z } from "zod";

export const KNOWLEDGE_GRAPH_EXPORT_FORMAT = "orquester-knowledge-graph";
export const KNOWLEDGE_GRAPH_EXPORT_VERSION = 1;
/** The marker's name at the top of the zip (the Agent Profile export's, with another `format`). */
export const KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE = "orquester-export.json";

const count = z.number().int().nonnegative().catch(0);

export const knowledgeGraphExportMarkerSchema = z
  .object({
    format: z.literal(KNOWLEDGE_GRAPH_EXPORT_FORMAT),
    version: z.literal(KNOWLEDGE_GRAPH_EXPORT_VERSION),
    exportedAt: z.string().catch(""),
    graph: z
      .object({
        name: z.string(),
        description: z.string().catch(""),
        subject: z.string().catch(""),
        /** A graph record's `prompts`, as the graph was linked where it came from. */
        prompts: z.string().catch(""),
        /**
         * The exporting graph's lineage id (update-from-file spec): a copy of it is updated by its
         * files. Absent from files exported before updates (and read as absent when malformed).
         */
        lineageId: z.string().regex(/^kl_[a-z0-9]{16}$/).optional().catch(undefined),
        /**
         * When the exporting graph is itself a copy: the lineage id of its source. A copy's file is
         * never taken for an update of a copy matched by its documents alone (it may be a partner's
         * copy sent back to the source, or a sibling copy). Absent: an original, or before updates.
         */
        sourceLineageId: z.string().regex(/^kl_[a-z0-9]{16}$/).optional().catch(undefined)
      })
      .passthrough(),
    /** What the file holds, for the import's notice; never trusted over the files themselves. */
    counts: z
      .object({ entries: count, collections: count, concepts: count })
      .passthrough()
      .catch({ entries: 0, collections: 0, concepts: 0 }),
    /** The myKG that wrote the concept graph (its version when known) and the session it is in; null: never linked. */
    mykg: z
      .object({ version: z.string().nullable().catch(null), session: z.string().nullable().catch(null) })
      .passthrough()
      .catch({ version: null, session: null })
  })
  .passthrough();

export type KnowledgeGraphExportMarker = z.infer<typeof knowledgeGraphExportMarkerSchema>;

export type KnowledgeGraphExportMarkerRead =
  | { kind: "marker"; marker: KnowledgeGraphExportMarker }
  /** A graph file of a later format version: a newer Orquester wrote it. */
  | { kind: "newer"; version: number }
  /** Not a graph file's marker (another export's, or no marker at all). */
  | { kind: "foreign" };

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function readKnowledgeGraphExportMarker(raw: unknown): KnowledgeGraphExportMarkerRead {
  if (!isPlainObject(raw) || raw.format !== KNOWLEDGE_GRAPH_EXPORT_FORMAT) return { kind: "foreign" };
  if (Number.isInteger(raw.version) && (raw.version as number) > KNOWLEDGE_GRAPH_EXPORT_VERSION) return { kind: "newer", version: raw.version as number };
  const parsed = knowledgeGraphExportMarkerSchema.safeParse(raw);
  return parsed.success ? { kind: "marker", marker: parsed.data } : { kind: "foreign" };
}
