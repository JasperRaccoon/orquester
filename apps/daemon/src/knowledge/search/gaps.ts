/**
 * Link gaps: pairs of linked entries that are very close in meaning but
 * share no concept, so linking missed what ties them. The re-linker queues both entries; insights
 * lists the pairs. Pure over the ports; yields to the event loop on large sets.
 *
 * Two artefacts are left out:
 *
 * - Concepts are compared by name ({@link linkGapConceptKey}): myKG can extract one thing under two
 *   types ("App Store" as a Channel and as a Platform), and two entries linked to it that way are
 *   linked.
 * - Hubs: a long guide or a survey is close to nearly everything (its mean vector sits in the
 *   middle of the base), so a pair counts only when it is about as close as each entry's own
 *   nearest neighbours are to it: 2·cos − r(a) − r(b) ≥ −{@link HUB_MARGIN}, r = the mean
 *   similarity to an entry's {@link HUB_NEIGHBOURS} nearest (CSLS, the usual hubness correction).
 */

import type { KnowledgeVectorIndex } from "../ports.ts";
import { TopSimilarities } from "./similarity.ts";
import { oneLine } from "./text.ts";

export interface KnowledgeLinkGapPair {
  /** Sorted: `a` < `b`. */
  a: string;
  b: string;
  similarity: number;
}

export interface FindLinkGapsOptions {
  /** Candidate entries (already scoped by the caller); only those with vectors and concepts count. */
  ids: readonly string[];
  index: KnowledgeVectorIndex;
  /** The concepts linked to an entry, as {@link linkGapConceptKey}s (empty: not linked yet, never a gap). */
  conceptsOf: (entryId: string) => readonly string[];
  /** Similarity at or above which a pair must share a concept (the model's `strong` threshold). */
  minimum: number;
  /** At most this many pairs, closest first (after `exclude`). */
  limit: number;
  /** Pairs left out before the limit applies (`a` < `b`): e.g. the ones a caller already handled. */
  exclude?: (a: string, b: string) => boolean;
  /**
   * Whether two entries are about the same thing beyond their closeness (`a` < `b`; e.g. claims of
   * theirs close in meaning): a pair it refuses is no gap. Absent: every pair is.
   */
  related?: (a: string, b: string) => boolean;
}

const YIELD_EVERY_MS = 40;
/** Each entry's nearest neighbours considered. */
const NEIGHBOURS = 5;
/** Nearest entries whose mean similarity is an entry's usual closeness (`r` of the hubness correction). */
const HUB_NEIGHBOURS = 10;
/** How far below its two entries' usual closeness a pair may be and still be a gap. */
const HUB_MARGIN = 0.025;

/** A concept as link gaps compare it: by name, without case, accents or spacing. */
export function linkGapConceptKey(concept: { name: string }): string {
  return oneLine(concept.name.normalize("NFKD").replace(/\p{M}+/gu, "").toLowerCase());
}

export async function findLinkGaps(options: FindLinkGapsOptions): Promise<KnowledgeLinkGapPair[]> {
  const rows: { id: string; vector: Float32Array; concepts: ReadonlySet<string> }[] = [];
  for (const id of options.ids) {
    const vector = options.index.entryVector(id);
    const concepts = new Set(options.conceptsOf(id));
    if (vector && concepts.size > 0) rows.push({ id, vector, concepts });
  }
  const pairs = new Map<string, KnowledgeLinkGapPair>();
  let since = performance.now();
  const pause = async (): Promise<void> => {
    if (performance.now() - since < YIELD_EVERY_MS) return;
    await new Promise<void>((resolve) => setImmediate(resolve));
    since = performance.now();
  };
  // Each row's nearest neighbours at or above `minimum`, and its usual closeness.
  const near: { j: number; similarity: number }[][] = [];
  const usual = new Float64Array(rows.length);
  for (let i = 0; i < rows.length; i += 1) {
    const row = rows[i]!;
    const best: { j: number; similarity: number }[] = [];
    const top = new TopSimilarities(HUB_NEIGHBOURS);
    for (let j = 0; j < rows.length; j += 1) {
      if (j === i) continue;
      const other = rows[j]!.vector;
      let dot = 0;
      for (let d = 0; d < row.vector.length; d += 1) dot += row.vector[d]! * other[d]!;
      top.offer(dot);
      if (dot >= options.minimum) best.push({ j, similarity: dot });
    }
    best.sort((x, y) => y.similarity - x.similarity || x.j - y.j);
    near.push(best.slice(0, NEIGHBOURS));
    usual[i] = top.mean();
    await pause();
  }
  for (let i = 0; i < rows.length; i += 1) {
    const row = rows[i]!;
    for (const { j, similarity } of near[i]!) {
      const other = rows[j]!;
      if (2 * similarity - usual[i]! - usual[j]! < -HUB_MARGIN) continue;
      let shared = false;
      for (const concept of other.concepts) {
        if (row.concepts.has(concept)) {
          shared = true;
          break;
        }
      }
      if (shared) continue;
      const [a, b] = row.id < other.id ? [row.id, other.id] : [other.id, row.id];
      const key = `${a} ${b}`;
      if (pairs.has(key) || options.exclude?.(a, b) || (options.related && !options.related(a, b))) continue;
      pairs.set(key, { a, b, similarity });
    }
    await pause();
  }
  return [...pairs.values()].sort((x, y) => y.similarity - x.similarity || (x.a < y.a ? -1 : x.a > y.a ? 1 : x.b < y.b ? -1 : 1)).slice(0, options.limit);
}
