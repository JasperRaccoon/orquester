import assert from "node:assert/strict";
import { mkdtemp, readFile, readdir, readlink, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test, { type TestContext } from "node:test";
import type { KnowledgeConceptMergeRecord, KnowledgeConceptMergeRejection } from "@orquester/config";
import { EMBEDDING_MODEL_ID } from "../install/pins.ts";
import {
  type ConceptMergeThresholds,
  type PlanConcept,
  KnowledgeConceptMerges,
  commonNameWords,
  compoundBacking,
  compoundParts,
  conceptBacks,
  conceptMergeId,
  conceptMergeRefusal,
  conceptNameNumbers,
  conceptThresholdsFor,
  keptConcept,
  planConceptMerges
} from "./concept-merges.ts";
import { KnowledgeGraph } from "./graph.ts";
import { FakeEmbedder, FakeEmbedderSource, FakeStore, loadGraph, node, silentLogger } from "./test-fakes.ts";
import { knowledgeScope } from "./visibility.ts";

const BARS: ConceptMergeThresholds = { merge: 0.91, similar: 0.93 };
const T = (name: string, type = "Tactic") => ({ type, name });

// ---------------------------------------------------------------------------
// The rule
// ---------------------------------------------------------------------------

test("the rule: same type, the merge bar, and the name guards", () => {
  const ok = (a: string, b: string, type = "Tactic") => conceptMergeRefusal(T(a, type), T(b, type), 0.95, BARS);
  // Live-graph pairs it merges.
  assert.equal(ok("Warm up TikTok account", "Warm up the TikTok account"), null);
  assert.equal(ok("Card-required trial", "Card-required trials"), null);
  assert.equal(ok("Transparent upstream proxy on the router", "Upstream proxy on router"), null);
  assert.equal(ok("Submit an MCP server to ChatGPT as a plugin", "Submit your MCP server as a plugin in ChatGPT"), null);
  // Type and similarity.
  assert.equal(conceptMergeRefusal(T("Stripe", "Tool"), T("Stripe", "Organization"), 0.99, BARS), "type");
  assert.equal(conceptMergeRefusal(T("Warm up TikTok account"), T("Warm up the TikTok account"), 0.909, BARS), "similarity");
  // Lexical: a name inside a longer one that says more, word swaps, little overlap.
  assert.equal(ok("App Store", "Mac App Store", "Channel"), "lexical");
  assert.equal(ok("TikTok", "TikTok slideshows", "Channel"), "lexical");
  assert.equal(ok("Vercel citations on Gemini", "Replit citations on Gemini", "Result"), "lexical");
  assert.equal(ok("Utah age assurance / parental consent law", "Louisiana age assurance / parental consent law", "Regulation"), "lexical");
  assert.equal(ok("Opt-in visitor-to-trial", "Opt-out visitor-to-trial", "Result"), "lexical");
  assert.equal(ok("Toyota", "Tabari", "Organization"), "lexical");
  // Numbers and item marks.
  assert.equal(ok("48-hour trial", "72-hour trial"), "numbers");
  assert.equal(ok("Guideline 2.4.5(v)", "Guideline 2.4.5(ix)", "Guideline"), "numbers");
  assert.equal(ok("App Completeness (b)", "App Completeness", "Guideline"), "numbers");
  assert.equal(ok("Rejection under 5.1.1", "Rejection under 5.1.1(iii)", "Rejection"), "numbers");
  // Negations and lists.
  assert.equal(ok("Paywall placement with blurred preview", "Paywall placement without blurred preview"), "negation");
  assert.equal(ok("Offer a free trial", "Do not offer a free trial"), "negation");
  assert.equal(ok("Backtrack reminder upsell", "Backtrack reminder and upsell"), "list");
  assert.equal(ok("AI Overviews", "AI Overviews and AI Mode", "Channel"), "lexical");
  // Person: only equal names after normalization.
  assert.equal(ok("Om Patel", "om  patel", "Person"), null);
  assert.equal(ok("Om Patel", "Om Patel Jr", "Person"), "person");
  assert.equal(ok("KCodes7777", "person-personkcodes7777", "Person"), "person");
});

test("the rule reads names in any script, and the marks that tell two of them apart", () => {
  const ok = (a: string, b: string, type = "Tactic") => conceptMergeRefusal(T(a, type), T(b, type), 0.95, BARS);
  assert.equal(ok("Реклама у блогеров", "реклама  у блогеров"), null);
  assert.equal(ok("Реклама у блогеров", "Отзывы в магазине"), "lexical");
  assert.equal(ok("広告", "広告"), null);
  assert.equal(ok("バス", "パス"), "lexical", "only the voicing mark differs");
  assert.equal(ok("Иван Петров", "ИВАН ПЕТРОВ", "Person"), null);
  assert.equal(ok("Иван Петров", "Мария Орлова", "Person"), "person");
  assert.equal(ok("राम", "रमा", "Person"), "person", "only the place of a vowel sign differs");
  assert.equal(conceptBacks(T("Прогрев нового аккаунта"), T("Прогрев нового аккаунта перед публикацией"), 0.95, BARS), true);
});

test("numbers and item marks are read from names", () => {
  assert.deepEqual([...conceptNameNumbers("Guideline 2.4.5(iii)")].sort(), ["(iii)", "2.4.5"]);
  assert.deepEqual([...conceptNameNumbers("Warm up for 5-7 days")].sort(), ["5", "7"]);
  assert.deepEqual([...conceptNameNumbers("Parasite SEO (free)")], []);
});

test("thresholds exist for the calibrated model only", () => {
  assert.deepEqual(conceptThresholdsFor(EMBEDDING_MODEL_ID), { ...BARS, contained: 0.85 });
  assert.equal(conceptThresholdsFor("Xenova/all-MiniLM-L6-v2"), null);
});

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/** A unit vector at `similarity` to axis 0, leaning towards `axis`. */
function around(similarity: number, axis: number, dims = 8): Float32Array {
  const v = new Float32Array(dims);
  v[0] = similarity;
  v[axis] = Math.sqrt(1 - similarity * similarity);
  return v;
}

const c = (id: string, name: string, entryCount = 1, type = "Tactic"): PlanConcept => ({ id, type, name, entryCount });
const noPause = async (): Promise<void> => undefined;

test("merges are transitive within a type; the kept concept has the most entries, then the shortest name, then the smallest id", async () => {
  const concepts = [
    c("tactic-a", "Warm up the TikTok account", 1),
    c("tactic-b", "Warm up TikTok account", 1),
    c("tactic-c", "Warm up the TikTok account for days", 2),
    c("tool-x", "Warm up TikTok account", 5, "Tool")
  ];
  // a·b and b·c pass, a·c is below the bar: one group through b. The Tool never joins.
  const vectors = new Map([
    ["tactic-a", around(1, 1)],
    ["tactic-b", around(0.97, 1)],
    ["tactic-c", around(0.9, 2)],
    ["tool-x", around(1, 1)]
  ]);
  const vb = vectors.get("tactic-b")!;
  const vc = new Float32Array(8);
  // c is 0.95 from b and 0.9 from a.
  vc[0] = 0.9;
  vc[1] = (0.95 - 0.9 * vb[0]!) / vb[1]!;
  vc[2] = Math.sqrt(1 - vc[0] * vc[0] - vc[1] * vc[1]);
  vectors.set("tactic-c", vc);
  const { merges, changed } = await planConceptMerges({ concepts, vectors, thresholds: BARS, existing: [], rejected: [], now: "2026-10-27T12:00:00.000Z", pause: noPause });
  assert.equal(changed, true);
  assert.equal(merges.length, 1);
  const [merge] = merges;
  assert.equal(merge!.into, "tactic-c", "the most entries");
  assert.deepEqual(merge!.merged, ["tactic-b", "tactic-a"]);
  assert.equal(merge!.type, "Tactic");
  assert.equal(merge!.id, conceptMergeId("Tactic", ["tactic-a", "tactic-b", "tactic-c"]));
  assert.ok(Math.abs(merge!.similarity - 0.95) < 1e-3, `lowest joining similarity ${merge!.similarity}`);
  assert.equal(merge!.createdAt, "2026-10-27T12:00:00.000Z");

  assert.equal(keptConcept([c("tactic-z", "Longer name", 2), c("tactic-y", "Short", 2)]).id, "tactic-y");
  assert.equal(keptConcept([c("tactic-z", "Same", 2), c("tactic-y", "Same", 2)]).id, "tactic-y");
});

test("an undone merge is never made again, not even through a third concept; existing merges stay as they are", async () => {
  const concepts = [c("tactic-a", "Warm up TikTok account"), c("tactic-b", "Warm up the TikTok account"), c("tactic-c", "Warm up TikTok accounts"), c("tactic-d", "Card-required trial"), c("tactic-e", "Card-required trials")];
  const same = around(1, 1);
  const vectors = new Map(concepts.map((concept) => [concept.id, concept.id === "tactic-d" || concept.id === "tactic-e" ? around(0.2, 3) : same]));
  const existing: KnowledgeConceptMergeRecord[] = [
    { id: "cm_old", type: "Tactic", into: "tactic-d", merged: ["tactic-e"], similarity: 0.97, createdAt: "2026-10-01T00:00:00.000Z" },
    { id: "cm_gone", type: "Tactic", into: "tactic-x", merged: ["tactic-y"], similarity: 0.95, createdAt: "2026-10-02T00:00:00.000Z" }
  ];
  const { merges, changed } = await planConceptMerges({
    concepts,
    vectors,
    thresholds: BARS,
    existing,
    rejected: [{ id: "cm_undone", type: "Tactic", concepts: ["tactic-a", "tactic-b"], rejectedAt: "t" }],
    now: "now",
    pause: noPause
  });
  assert.equal(changed, true);
  assert.equal(merges[0], existing[0], "an unchanged merge keeps its record");
  assert.ok(!merges.includes(existing[1]!), "a merge whose concepts are gone goes while the graph has concepts");
  assert.equal(merges.length, 2);
  const added = merges[1]!;
  // a·c merge (or b·c), but never a and b together.
  const group = [added.into, ...added.merged].sort();
  assert.ok(!(group.includes("tactic-a") && group.includes("tactic-b")), `group ${group.join(",")}`);
  assert.equal(group.length, 2);

  // Planning again changes nothing.
  const again = await planConceptMerges({ concepts, vectors, thresholds: BARS, existing: merges, rejected: [{ id: "cm_undone", type: "Tactic", concepts: ["tactic-a", "tactic-b"], rejectedAt: "t" }], now: "later", pause: noPause });
  assert.equal(again.changed, false);
  assert.deepEqual(again.merges, merges);
});

test("with no concept loaded, a merge whose concepts are gone is kept for when they are back", async () => {
  const existing: KnowledgeConceptMergeRecord[] = [{ id: "cm_gone", type: "Tactic", into: "tactic-x", merged: ["tactic-y"], similarity: 0.95, createdAt: "t" }];
  const { merges } = await planConceptMerges({ concepts: [], vectors: new Map(), thresholds: BARS, existing, rejected: [], now: "now", pause: noPause });
  assert.deepEqual(merges, existing);
});

test("a pair a check confirmed is merged again after myKG renamed its concepts, found by type and name", async () => {
  // Checked as "obligation-confidentiality" / "obligation-keep-confidential"; a later run named them anew (accents, ids).
  const concepts = [c("obligation-confidencialidad", "Confidencialidad"), c("obligation-mantener-la-confidencialidad", "Mantener la confidencialidad")];
  const vectors = new Map(concepts.map((concept, i) => [concept.id, around(0.1 + i, 2)]));
  const checked = [{ a: "obligation-old-a", b: "obligation-old-b", similarity: 0.9, keep: "obligation-old-b", type: "Tactic", nameA: "Confidencialidad", nameB: "Mantener la Confidencialidad" }];
  const { merges } = await planConceptMerges({ concepts, vectors, thresholds: BARS, existing: [], rejected: [], checked, now: "now", pause: noPause });
  assert.equal(merges.length, 1);
  assert.equal(merges[0]!.source, "checked");
  assert.equal(merges[0]!.into, "obligation-mantener-la-confidencialidad", "the kept one, by name");
  assert.deepEqual(merges[0]!.merged, ["obligation-confidencialidad"]);
});

test("an undone merge stays undone after myKG renamed its concepts' ids, checked pair or not", async () => {
  const concepts = [c("tactic-go-to-market", "Go to market"), c("tactic-launch-plan", "Launch plan"), c("tactic-trial-new", "Card-required trial"), c("tactic-trials-new", "Card-required trials"), c("tactic-cold-e-mail", "Cold e-mail"), c("tactic-cold-email-2", "Cold E-mail")];
  const vectors = new Map(concepts.map((concept, i) => [concept.id, i < 4 ? around(i < 2 ? 0.1 + i : 1, 2) : around(0, 4)]));
  const checked = [{ a: "tactic-gotomarket", b: "tactic-launchplan", similarity: 0.9, keep: null, type: "Tactic", nameA: "Go-to-market", nameB: "Launch plan" }];
  const rejected: KnowledgeConceptMergeRejection[] = [
    // Undone by a build that stored no names: they come from the pair's check.
    { id: "cm_checked", type: "Tactic", concepts: ["tactic-gotomarket", "tactic-launchplan"], rejectedAt: "t" },
    { id: "cm_rule", type: "Tactic", concepts: ["tactic-trial", "tactic-trials"], names: ["Card-required trial", "Card-required trials"], rejectedAt: "t" },
    // Two spellings of one name: each new concept answers to both.
    { id: "cm_spelling", type: "Tactic", concepts: ["tactic-e", "tactic-e-2"], names: ["Cold e-mail", "Cold E-mail"], rejectedAt: "t" }
  ];
  const plan = async (undone: KnowledgeConceptMergeRejection[]) =>
    (await planConceptMerges({ concepts, vectors, thresholds: BARS, existing: [], rejected: undone, checked, now: "now", pause: noPause })).merges;
  assert.equal((await plan([])).length, 3);
  assert.deepEqual(await plan(rejected), []);
});

test("a merge that grows becomes a new merge replacing the old one", async () => {
  const concepts = [c("tactic-a", "Warm up TikTok account", 3), c("tactic-b", "Warm up the TikTok account"), c("tactic-c", "Warm up TikTok accounts")];
  const vectors = new Map(concepts.map((concept) => [concept.id, around(1, 1)]));
  const existing: KnowledgeConceptMergeRecord[] = [{ id: "cm_old", type: "Tactic", into: "tactic-a", merged: ["tactic-b"], similarity: 0.93, createdAt: "t0" }];
  const { merges } = await planConceptMerges({ concepts, vectors, thresholds: BARS, existing, rejected: [], now: "t1", pause: noPause });
  assert.deepEqual(
    merges.map((m) => [m.into, m.merged.sort(), m.similarity, m.createdAt]),
    [["tactic-a", ["tactic-b", "tactic-c"], 0.93, "t1"]]
  );
});

// ---------------------------------------------------------------------------
// The service part: plan after a load, apply, list, undo
// ---------------------------------------------------------------------------

const eA = "ke_aaaaaaaaaaaa";
const eB = "ke_bbbbbbbbbbbb";
const A = "kc_aaaaaaaaaa";
const B = "kc_bbbbbbbbbb";
const NODES = [
  node("tactic-warm-up", "Warm up TikTok account", [`${eA}.md`, `${eB}.md`]),
  node("tactic-warm-up-the", "Warm up the TikTok account", [`${eB}.md`]),
  node("tactic-alternatives", "Alternatives pages", [`${eA}.md`]),
  node("tactic-alternative", "The alternatives pages", [`${eA}.md`]),
  node("tactic-annual", "Annual billing discount", [`${eB}.md`])
];

async function coordinator(t: TestContext, options: { file?: unknown; thresholds?: ConceptMergeThresholds | null } = {}) {
  const dir = await mkdtemp(join(tmpdir(), "kg-concept-merges-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const path = join(dir, "concept-merges.json");
  if (options.file !== undefined) await writeFile(path, typeof options.file === "string" ? options.file : JSON.stringify(options.file));
  const store = new FakeStore();
  store.collection(A, "A");
  store.collection(B, "B");
  store.put(eA, "a", [A], {}, true);
  store.put(eB, "b", [B], {}, true);
  const logger = silentLogger();
  const graph = new KnowledgeGraph({ entries: store, logger });
  const embedder = new FakeEmbedder({ dimensions: 64, groups: [] });
  const source = new FakeEmbedderSource(embedder);
  let clock = Date.parse("2026-10-27T12:00:00.000Z");
  const merges = new KnowledgeConceptMerges({
    graph,
    embedders: source,
    path,
    vectorsDir: join(dir, "index", "concepts"),
    logger,
    now: () => new Date((clock += 1000)),
    thresholds: () => (options.thresholds === undefined ? { merge: 0.85, similar: 0.5 } : options.thresholds),
    pause: noPause
  });
  const changes: number[] = [];
  merges.onChange(() => changes.push(graph.revision()));
  t.after(() => merges.stop());
  return {
    path,
    graph,
    merges,
    embedder,
    source,
    logger,
    changes,
    all: knowledgeScope({ kind: "all" }, [A, B]),
    profile: knowledgeScope({ kind: "collections", ids: [A] }, [A, B]),
    readFile: async () => JSON.parse(await readFile(path, "utf8")) as { merges: KnowledgeConceptMergeRecord[]; rejected: KnowledgeConceptMergeRejection[] }
  };
}

test("after a load the concepts are embedded and merged: written to the file, applied to the graph, announced", async (t) => {
  const h = await coordinator(t);
  await h.merges.start();
  await loadGraph(h.graph, NODES);
  await h.merges.idle();
  const file = await h.readFile();
  assert.deepEqual(
    file.merges.map((m) => [m.into, m.merged]).sort(),
    [
      ["tactic-alternatives", ["tactic-alternative"]],
      ["tactic-warm-up", ["tactic-warm-up-the"]]
    ]
  );
  assert.equal(h.merges.count(), 2);
  assert.equal(h.changes.length, 1, "one change for the plan");
  assert.equal(h.graph.hasConcept("tactic-warm-up-the"), false);
  assert.ok(h.embedder.calls >= 1);
  // The kept concept lists what was folded into it, and similar (unmerged) concepts.
  const view = h.graph.concept("tactic-warm-up", h.all)!;
  assert.deepEqual(view.mergedFrom.map((c) => c.id), ["tactic-warm-up-the"]);
  assert.ok(view.similarConcepts.every((s) => s.concept.id !== "tactic-warm-up-the" && s.similarity >= 0.5));
  // A reload re-applies the merges at once, before any vector is recomputed.
  const calls = h.embedder.calls;
  await loadGraph(h.graph, NODES);
  assert.equal(h.graph.hasConcept("tactic-warm-up-the"), false);
  await h.merges.idle();
  assert.equal(h.embedder.calls, calls, "cached vectors: nothing embedded again");
  assert.equal(h.changes.length, 1);
});

test("list is scoped; undo takes the merge apart, records it as rejected, and it is never made again", async (t) => {
  const h = await coordinator(t);
  await h.merges.start();
  await loadGraph(h.graph, NODES);
  await h.merges.idle();
  assert.equal(h.merges.list(h.all).length, 2);
  // The profile sees eA only: the warm-up merge folded a concept only eB backs.
  assert.deepEqual(
    h.merges.list(h.profile).map((m) => m.into.id),
    ["tactic-alternatives"]
  );
  const warmUp = h.merges.list(h.all).find((m) => m.into.id === "tactic-warm-up")!;
  assert.equal(await h.merges.undo(warmUp.id, h.profile), false, "not visible to the profile");
  assert.equal(await h.merges.undo("cm_nope", h.all), false);
  const before = h.graph.revision();
  assert.equal(await h.merges.undo(warmUp.id, h.all), true);
  assert.ok(h.graph.revision() > before);
  assert.equal(h.graph.hasConcept("tactic-warm-up-the"), true);
  assert.equal(h.merges.count(), 1);
  const file = await h.readFile();
  assert.deepEqual(
    file.rejected.map((r) => [r.id, r.concepts, r.names]),
    [[warmUp.id, ["tactic-warm-up", "tactic-warm-up-the"], ["Warm up TikTok account", "Warm up the TikTok account"]]]
  );
  // Another load and plan: still apart.
  await loadGraph(h.graph, [...NODES, node("tactic-annual-2", "The annual billing discount", [`${eB}.md`])]);
  await h.merges.idle();
  assert.equal(h.graph.hasConcept("tactic-warm-up-the"), true);
  assert.equal(h.graph.hasConcept("tactic-annual-2"), false, "new duplicates still merge");
});

test("merges from the file apply before the first load; stale ones stay on disk; no calibrated model, no new merges", async (t) => {
  const record = { id: "cm_file", type: "tactic", into: "tactic-annual", merged: ["tactic-alternatives"], similarity: 0.95, createdAt: "t", extra: 1 };
  const stale = { id: "cm_stale", type: "tactic", into: "tactic-gone", merged: ["tactic-alternative"], similarity: 0.95, createdAt: "t" };
  const file = { version: 1, merges: [record, stale], rejected: [], future: true };
  const h = await coordinator(t, { file, thresholds: null });
  await h.merges.start();
  await loadGraph(h.graph, NODES);
  await h.merges.idle();
  assert.deepEqual(
    h.graph.conceptMerges().map((m) => m.id),
    ["cm_file"]
  );
  assert.equal(h.graph.hasConcept("tactic-warm-up-the"), true, "no thresholds for the model: nothing new is merged");
  assert.deepEqual(h.graph.concept("tactic-annual", h.all)!.similarConcepts, []);
  assert.deepEqual(await h.readFile(), file);
});

test("a newer build's file is left alone: nothing applies, nothing is written, undo refuses", async (t) => {
  const raw = JSON.stringify({ version: 2, merges: [{ id: "cm_x", type: "tactic", into: "tactic-annual", merged: ["tactic-alternatives"] }] });
  const h = await coordinator(t, { file: raw });
  await h.merges.start();
  await loadGraph(h.graph, NODES);
  await h.merges.idle();
  assert.equal(h.merges.count(), 0);
  assert.equal(await h.merges.undo("cm_x", h.all), false);
  assert.equal(await readFile(h.path, "utf8"), raw);
  assert.ok(h.logger.lines.some((line) => line.includes("newer version")));
});

test("a file that cannot be read is not written over: nothing is merged", async (t) => {
  const h = await coordinator(t);
  // A link to itself: reading it fails (ELOOP) whoever runs the test, renaming a file over it does not.
  await symlink(h.path, h.path);
  await h.merges.start();
  await loadGraph(h.graph, NODES);
  await h.merges.idle();
  assert.equal(h.merges.count(), 0);
  assert.equal(await readlink(h.path), h.path);
  assert.ok(h.logger.lines.some((line) => /concept-merges\.json could not be read.*ELOOP/.test(line)));
});

test("an unreadable file is moved aside and merging starts afresh", async (t) => {
  const h = await coordinator(t, { file: "{not json" });
  await h.merges.start();
  await loadGraph(h.graph, NODES);
  await h.merges.idle();
  assert.equal(h.merges.count(), 2);
  const aside = (await readdir(dirname(h.path))).find((name) => name.startsWith("concept-merges.json.corrupt-"));
  assert.ok(aside);
  assert.equal(await readFile(join(dirname(h.path), aside), "utf8"), "{not json");
});

test("backing: the same claim in other words on the graph's concepts; never a different number, a one-word swap or another type", async (t) => {
  // Cosine bars that let every pair through, so only the name rules decide.
  const h = await coordinator(t, { thresholds: { merge: 0.9999, similar: 0.01, contained: 0.01 } });
  await h.merges.start();
  const before = h.graph.backingRevision();
  await loadGraph(h.graph, [
    node("tactic-limit", "Create TikTok accounts with a 2-3 account limit per device", [`${eA}.md`]),
    node("tactic-short", "2–3 accounts per device", [`${eB}.md`]),
    node("tactic-five", "Create TikTok accounts with a 5 account limit per device", [`${eB}.md`]),
    node("metric-short", "2–3 accounts per device", [`${eB}.md`]),
    node("tactic-apple", "Create a US Apple ID verified with a US number", [`${eA}.md`]),
    node("tactic-apple-email", "Create a US Apple ID using the US phone number and new email", [`${eB}.md`]),
    node("tactic-allow", "Allow OAI-SearchBot", [`${eA}.md`]),
    node("tactic-block", "Block OAI-SearchBot", [`${eB}.md`]),
    node("tactic-bumble", "Bumble annual revenue", [`${eA}.md`]),
    node("tactic-candy", "Candy Crush annual revenue", [`${eB}.md`])
  ]);
  assert.deepEqual(h.graph.backingConcepts("tactic-limit"), [], "nothing before the concept vectors are complete");
  await h.merges.idle();
  assert.ok(h.graph.backingRevision() > before, "complete vectors move the backing revision (insights' cache key)");
  assert.deepEqual(h.graph.backingConcepts("tactic-limit"), ["tactic-short"], "every word of the shorter name; not 5 accounts, not a Metric");
  assert.deepEqual(h.graph.backingConcepts("tactic-short"), ["tactic-limit"]);
  assert.deepEqual(h.graph.backingConcepts("tactic-apple"), ["tactic-apple-email"], "half their words shared");
  assert.deepEqual(h.graph.backingConcepts("tactic-allow"), [], "a one-word swap says the opposite");
  assert.deepEqual(h.graph.backingConcepts("tactic-bumble"), [], "fewer than half their words shared");
});

test("backing: one name substantially containing the other with two telling words, or very close with two words shared; never shared common words alone", () => {
  const bars: ConceptMergeThresholds = { merge: 0.91, similar: 0.93, contained: 0.85 };
  // Common words: on more than 1% of the names (here: tiktok, account, us, trial, card, free).
  const common = commonNameWords([
    ...Array.from({ length: 60 }, (_, i) => `TikTok account step ${i}`),
    ...Array.from({ length: 30 }, (_, i) => `US free trial card ${i}`),
    "Set language and region to target country"
  ]);
  for (const word of ["tiktok", "account", "us", "trial", "card", "free"]) assert.ok(common.has(word), word);
  assert.ok(!common.has("language") && !common.has("0"), "a number is never common; nor a word of few names");
  const backs = (x: string, y: string, cos: number) => conceptBacks(T(x), T(y), cos, bars, common);
  // jason's step holds set, language and country of "Set language and region to target country" (3 of 5).
  assert.equal(backs("Set language to English and country to United States on the setup screens, then connect to wifi", "Set language and region to target country", 0.914), true);
  assert.equal(backs("Set language to English and country to United States on the setup screens, then connect to wifi", "Set language and region to target country", 0.89), false, "below the bar");
  assert.equal(backs("Card-free trial", "Card-required (opt-out) trials", 0.93), false, "shared common words alone");
  assert.equal(backs("Buy a used iPhone for the US TikTok account", "US eSIM for US TikTok account", 0.93), false);
  assert.equal(backs("Bidding on competitor names as paid-search keywords", "Bid on bottom-of-funnel (competitor-name) keywords", 0.972), true, "very close, two words shared");
  assert.equal(backs("Upload a custom EULA in the EULA field", "Use Apple's own EULA link", 0.961), false);
  assert.equal(backs("Allow OAI-SearchBot", "Block OAI-SearchBot", 0.99), false, "a one-word swap, however close");
  assert.equal(backs("Warm up the account for 48 hours", "Warm up the account for 3 days", 0.99), false, "different numbers");
});

test("backing: a compound claim whose main steps other entries' claims say", () => {
  assert.deepEqual(compoundParts("Buy a used iPhone 12 (~$50), factory reset it and take the SIM out"), ["Buy a used iPhone 12 (~$50)", "factory reset it", "take the SIM out"]);
  assert.deepEqual(compoundParts("Set language and region to target country"), ["Set language", "region to target country"]);
  assert.deepEqual(compoundParts("Loot boxes (odds, prices and caps)"), ["Loot boxes (odds, prices and caps)"], "never inside parentheses");
  const compound = { name: "Buy a used iPhone 12 (~$50), factory reset it and take the SIM out", entryIds: ["ke_jason"] };
  const other = (id: string, name: string, entryIds = ["ke_other"], type = "Tactic", similarity = 0.9) => ({ id, type, name, entryIds, similarity });
  const reset = other("t-reset", "Factory reset the iPhone");
  const buy = other("t-buy", "Buy a used iPhone for the US TikTok account");
  assert.deepEqual(compoundBacking(compound, [reset, buy], 0.85).sort(), ["t-buy", "t-reset"], "two of three steps, most of its words");
  assert.deepEqual(compoundBacking(compound, [reset], 0.85), [], "one step is not its main steps");
  assert.deepEqual(compoundBacking(compound, [reset, other("t-buy3", "Buy 3 used iPhones (~$100 each)")], 0.85), [], "another figure backs no step");
  assert.deepEqual(compoundBacking(compound, [reset, { ...buy, entryIds: ["ke_jason"] }], 0.85), [], "a claim on the same entry backs nothing");
  assert.deepEqual(compoundBacking(compound, [reset, { ...buy, similarity: 0.8 }], 0.85), [], "far by concept vector");
  assert.deepEqual(compoundBacking({ name: "Post twice a day, then once a day", entryIds: ["ke_p"] }, [other("t-3x", "Post 3x a day on 5 accounts")], 0.85), [], "twice is a number");
  const inject = { name: "Use constructor injection and factory reset the iPhone", entryIds: ["ke_p"] };
  assert.deepEqual(compoundBacking(inject, [reset, other("t-property", "Use property injection")], 0.85), [], "constructor is a word, not a number");
  assert.deepEqual(compoundBacking({ name: "Factory reset the iPhone", entryIds: ["ke_p"] }, [reset], 0.85), [], "not compound");
});
