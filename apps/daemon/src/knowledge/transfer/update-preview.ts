/**
 * Knowledge Graph plugin — an update's preview (update-from-file spec, "The comparison"): what a
 * newer graph file changes in a copy and what was changed in the copy, per choice, and the plan the
 * update applies (`update-plan.ts`).
 */

import type { KnowledgeGraphUpdatePreview } from "@orquester/api";
import type { KnowledgeGraphBaselineRecord } from "@orquester/config";

import type { UnpackedGraphFile } from "./graph-file.ts";
import type { KnowledgeGraphUpdatePlan } from "./update-plan.ts";

/**
 * The id a file's collection takes when the file is unpacked for an update of a copy (`unpackGraphFile`'s
 * `collectionIdFor`): with a baseline, the copy's id the baseline maps the source id to, while the
 * copy still has that collection; without one, the copy's collection of the same name
 * (case-insensitive, trimmed); else undefined (a new id is minted: a collection the file adds).
 * `copyCollections`: the copy's collections now.
 */
export function collectionIdForCopy(
  baseline: KnowledgeGraphBaselineRecord | null,
  copyCollections: readonly { id: string; name: string }[]
): (source: { id: string; name: string }) => string | undefined {
  void baseline;
  void copyCollections;
  throw new Error("collectionIdForCopy: not implemented");
}

export interface ComputeUpdatePreviewOptions {
  appdir: string;
  /** The copy's graph directory (read only). */
  copyDir: string;
  /** The file, unpacked with {@link collectionIdForCopy} (read only). */
  unpackedDir: string;
  unpacked: UnpackedGraphFile;
  /** The copy's baseline; null for a copy without one (imported before updates). */
  baseline: KnowledgeGraphBaselineRecord | null;
  /** The Agent Profiles that select a collection of the copy (by its id). */
  profilesFor(collectionId: string): { id: string; name: string }[];
  /** The concepts the copy shows now. */
  conceptsBefore: number;
}

/** The preview without what the service adds (`previewId`, `expiresAt`, `graph`), and the plan. */
export async function computeUpdatePreview(
  options: ComputeUpdatePreviewOptions
): Promise<{ preview: Omit<KnowledgeGraphUpdatePreview, "previewId" | "expiresAt" | "graph">; plan: KnowledgeGraphUpdatePlan }> {
  void options;
  throw new Error("computeUpdatePreview: not implemented");
}
