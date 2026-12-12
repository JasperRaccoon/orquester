/**
 * Knowledge Graph plugin — building an updated copy (update-from-file spec, "Keep their own",
 * "Mirror"): the unpacked file, made into the copy's new graph directory, in place. The service then
 * swaps it with the copy's directory (`graphs.ts`) and writes the record.
 */

import type { KnowledgeGraphUpdateMode } from "@orquester/api";

import type { KnowledgeGraphUpdatePlan } from "./update-plan.ts";

export interface BuildUpdatedGraphOptions {
  appdir: string;
  /** The copy's graph directory (read only: the copy stays as it is until the swap). */
  copyDir: string;
  /** The unpacked file (`unpackGraphFile` with the copy's collection ids): made into the new directory in place. */
  dir: string;
  plan: KnowledgeGraphUpdatePlan;
  mode: KnowledgeGraphUpdateMode;
  now: Date;
}

/**
 * Makes `dir` the copy's new graph directory, without its record (`graph.json`, the service's):
 * - both choices: the new baseline (`baseline.ts` `baselineOf`, over the file's entries as they
 *   now are in `dir`, with the plan's collections mapping, lineage id and export date);
 * - keep-own: the copy's own entries copied in unchanged but `pending` (and listed pending in
 *   `state.json`), the collections created here and the removed ones that hold an own entry added
 *   to `collections.json`, every file entry's memberships in those collections carried over from
 *   the copy, and the merges undone in the copy kept undone in `concept-merges.json`;
 * - mirror: nothing more.
 * Answers how many entries it left to be linked.
 */
export async function buildUpdatedGraph(options: BuildUpdatedGraphOptions): Promise<{ linking: number }> {
  void options;
  throw new Error("buildUpdatedGraph: not implemented");
}
