import assert from "node:assert/strict";
import test from "node:test";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import type { KnowledgeConceptRef } from "@orquester/api";
import { workClock } from "../search/test-fakes.ts";
import { FakeVectorIndex } from "../search/fake-vector-index.ts";
import type { KnowledgeLinkGraphView } from "./context.ts";
import { pairCheckCandidates } from "./pair-checks.ts";

// Pair-check candidates over ~3,000 linked entries at the real model's 384 dimensions: every pair
// is compared once, but what is kept stays bounded (each entry's nearest few, the close pairs), and
// the event loop keeps turning when a deterministic clock says a work slice is due.

const ENTRIES = 3_000;
const DIMS = 384;
const CLUSTER = 40;
const TACTICS = 12;
const CHECKS_PER_SLICE = 1_024;
/** Every pair both ways (the old neighbour lists) would be 9 million objects, several hundred MB. */
const HEAP_LIMIT = 150 * 2 ** 20;

setFlagsFromString("--expose-gc");
const collectGarbage = runInNewContext("gc") as () => void;

function prng(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

test("pair-check candidates at 3,000 entries: bounded memory, and the event loop keeps turning", async (t) => {
  const random = prng(11);
  const index = new FakeVectorIndex(); // good = 0.5
  const concepts = new Map<string, KnowledgeConceptRef[]>();
  const centres = Array.from({ length: Math.ceil(ENTRIES / CLUSTER) }, () => Array.from({ length: DIMS }, () => random() - 0.5));
  const ids: string[] = [];
  for (let i = 0; i < ENTRIES; i += 1) {
    const id = `ke_${i.toString(36).padStart(6, "0")}`;
    ids.push(id);
    const cluster = Math.floor(i / CLUSTER);
    index.set(id, centres[cluster]!.map((x) => x + (random() - 0.5) * 0.3));
    // Claims of one cluster share words, some turned around: every close pair runs the negation test.
    concepts.set(
      id,
      Array.from({ length: TACTICS }, (_, t) => ({
        id: `tactic-${i}-${t}`,
        type: "Tactic",
        name: `${t % 3 === 0 ? "Never post" : "Post"} topic ${cluster} angle ${t} with proxy ${i % 7}`
      }))
    );
  }
  const view: KnowledgeLinkGraphView = { vectors: () => index, conceptsOf: (id) => concepts.get(id) ?? [], contradicting: () => [] };
  // Entry vectors are computed once by the index, before the measurement.
  for (const id of ids) index.entryVector(id);
  collectGarbage();
  const baseline = process.memoryUsage().heapUsed;
  let peak = 0;
  // What is kept: garbage is collected before a reading over the limit counts.
  const sample = (): void => {
    let grown = process.memoryUsage().heapUsed - baseline;
    if (grown >= HEAP_LIMIT) {
      collectGarbage();
      grown = process.memoryUsage().heapUsed - baseline;
    }
    peak = Math.max(peak, grown);
  };
  workClock(t, CHECKS_PER_SLICE);
  let turns = 0;
  let running = true;
  const tick = (): void => {
    turns += 1;
    sample();
    if (running) setImmediate(tick);
  };
  setImmediate(tick);
  const candidates = await pairCheckCandidates({ ids, view, hashOf: (id) => `h-${id}`, isChecked: () => false, limit: 30 });
  running = false;
  sample();

  assert.equal(candidates.length, 30);
  assert.ok(candidates.every((c) => c.reason === "negation"), "close pairs whose claims turn each other around come first");
  // The clock is read at least once per 64 vectors compared and once per close pair, so no loop runs past its slice unseen.
  const compared = (ENTRIES * (ENTRIES - 1)) / 2;
  const close = (ENTRIES * (CLUSTER - 1)) / 2;
  const slices = Math.floor((compared / 64 + close) / CHECKS_PER_SLICE);
  assert.ok(turns >= slices, `the event loop turned ${turns} times in ${slices} slices of work`);
  assert.ok(peak < HEAP_LIMIT, `the heap grew by ${(peak / 2 ** 20).toFixed(0)} MB`);
});
