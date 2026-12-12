/**
 * Knowledge Graph plugin — updating a copy from a newer graph file (spec
 * docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md): the plan a preview
 * computes (`update-preview.ts`) and an update applies (`update-build.ts`). Both read the same
 * unpacked file and the same copy, so what the preview says is what the update does.
 */

import type { KnowledgeGraphBaselineRecord } from "@orquester/config";

export interface KnowledgeGraphUpdatePlan {
  /** Every entry the file has (all of them land in the copy, as the file has them). */
  fileEntryIds: string[];
  /**
   * The copy's own entries: in the copy, not in the file, and not in the baseline (without a
   * baseline: every entry of the copy the file does not have). Kept under keep-own, gone under mirror.
   */
  ownEntryIds: string[];
  /** The copy's entries the file removed: in the baseline, not in the file. Gone under both choices. */
  removedEntryIds: string[];
  /** Collections created here (the copy's ids): kept, with every membership in them, under keep-own. */
  hereCollectionIds: string[];
  /**
   * The copy's collections the file removed (the copy's ids): gone under both choices, except under
   * keep-own one that holds one of the copy's own entries.
   */
  removedCollectionIds: string[];
  /** Source collection id → the copy's id, for every collection of the file (the new baseline's mapping). */
  collections: Record<string, string>;
  sourceLineageId: string | null;
  exportedAt: string | null;
  /** For the apply answer (`ApplyKnowledgeGraphUpdateResponse.applied`): what the file adds, updates and removes. */
  counts: { added: number; updated: number; removed: number };
}

/** What a preview keeps between the upload and the update. */
export interface HeldKnowledgeGraphUpdate {
  previewId: string;
  graphId: string;
  /** The unpacked file (a `graphs/.transfer-…` directory), already with the copy's collection ids. */
  dir: string;
  plan: KnowledgeGraphUpdatePlan;
  /** The copy's baseline when the preview was made (null: none). */
  baseline: KnowledgeGraphBaselineRecord | null;
  expiresAt: number;
}
