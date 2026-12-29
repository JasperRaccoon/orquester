import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import {
  KNOWLEDGE_CHANGED_EVENT,
  KNOWLEDGE_CHANNEL,
  knowledgeRoutes,
  type KnowledgeConceptMergesResponse,
  type KnowledgeItemResponse,
  type KnowledgeSaveResponse
} from "@orquester/api";
import { knowledgeConceptMergesPath, knowledgeIndexDir } from "@orquester/config";
import { ok, refused, routesHarness } from "./routes-data.testing.ts";
import { KnowledgeConceptMerges } from "./search/concept-merges.ts";
import { FakeEmbedder, loadGraph, node, silentLogger } from "./search/test-fakes.ts";

// The concept merge routes: GET list scoped to what the caller
// sees, DELETE undoes (KNOWLEDGE_NOT_FOUND for unknown or hidden ones) and publishes
// `knowledge.changed {graph: true}`; concept details carry `mergedFrom` and `similarConcepts`.

async function harness(t: TestContext) {
  let merges!: KnowledgeConceptMerges;
  const h = await routesHarness(t, new FakeEmbedder({ dimensions: 64, groups: [] }), (graph, embedders, appdir) => {
    merges = new KnowledgeConceptMerges({
      graph,
      embedders,
      path: knowledgeConceptMergesPath(appdir),
      vectorsDir: join(knowledgeIndexDir(appdir), "concepts"),
      logger: silentLogger(),
      thresholds: () => ({ merge: 0.85, similar: 0.3 }),
      pause: async () => undefined
    });
    return merges;
  });
  const save = (await h.inject({
    method: "POST",
    url: knowledgeRoutes.save,
    payload: {
      entries: [
        { body: "Warm up the account for a week.", title: "Warm-up", collections: ["SEO"] },
        { body: "Warm up TikTok accounts before posting.", title: "TikTok", collections: ["SaaS"] }
      ],
      newCollections: [
        { name: "SEO", description: "Search engines" },
        { name: "SaaS", description: "Running SaaS" }
      ]
    }
  })).json() as KnowledgeSaveResponse;
  const [seo] = save.createdCollections;
  const [a, b] = save.results.map((r) => r.entryId);
  h.state.visibilities.set("seo-chat", { kind: "collections", ids: [seo!.id] });
  await merges.start();
  await loadGraph(h.graph, [
    node("tactic-warm-up", "Warm up TikTok account", [`${a}.md`, `${b}.md`]),
    node("tactic-warm-up-the", "Warm up the TikTok account", [`${b}.md`]),
    node("tactic-pages", "Alternatives pages", [`${a}.md`]),
    node("tactic-pages-the", "The alternatives pages", [`${a}.md`]),
    node("tactic-account", "Warm up account on TikTok daily", [`${a}.md`])
  ]);
  await merges.idle();
  h.events.length = 0;
  return h;
}

test("GET lists the merges in effect, scoped to the concepts the caller can see", async (t) => {
  const h = await harness(t);
  const all = ok<KnowledgeConceptMergesResponse>(await h.inject({ method: "GET", url: knowledgeRoutes.conceptMerges }));
  assert.deepEqual(
    all.merges.map((m) => [m.into.id, m.merged.map((c) => c.id)]).sort(),
    [
      ["tactic-pages", ["tactic-pages-the"]],
      ["tactic-warm-up", ["tactic-warm-up-the"]]
    ]
  );
  const merge = all.merges[0]!;
  assert.match(merge.id, /^cm_[0-9a-f]{12}$/);
  assert.ok(merge.similarity >= 0.85 && merge.similarity <= 1);
  assert.ok(!Number.isNaN(Date.parse(merge.createdAt)));
  assert.deepEqual(Object.keys(merge.into).sort(), ["id", "name", "type"]);
  // The SEO chat sees entry a only: the warm-up merge folded a concept only b backs.
  const scoped = ok<KnowledgeConceptMergesResponse>(await h.inject({ method: "GET", url: `${knowledgeRoutes.conceptMerges}?sessionId=seo-chat` }));
  assert.deepEqual(
    scoped.merges.map((m) => m.into.id),
    ["tactic-pages"]
  );
});

test("DELETE undoes a merge, publishes knowledge.changed {graph: true}, and the pair is never merged again", async (t) => {
  const h = await harness(t);
  const { merges } = ok<KnowledgeConceptMergesResponse>(await h.inject({ method: "GET", url: knowledgeRoutes.conceptMerges }));
  const warmUp = merges.find((m) => m.into.id === "tactic-warm-up")!;
  // Unknown, or hidden from the caller: like an unknown one.
  refused(await h.inject({ method: "DELETE", url: knowledgeRoutes.conceptMerge("cm_000000000000") }), 404, "KNOWLEDGE_NOT_FOUND");
  refused(await h.inject({ method: "DELETE", url: `${knowledgeRoutes.conceptMerge(warmUp.id)}?sessionId=seo-chat` }), 404, "KNOWLEDGE_NOT_FOUND");
  assert.deepEqual(h.events, []);

  const before = h.graph.revision();
  ok(await h.inject({ method: "DELETE", url: knowledgeRoutes.conceptMerge(warmUp.id) }), 204);
  assert.ok(h.graph.revision() > before);
  assert.deepEqual(h.events, [{ channel: KNOWLEDGE_CHANNEL, type: KNOWLEDGE_CHANGED_EVENT, payload: { graph: true } }]);
  const after = ok<KnowledgeConceptMergesResponse>(await h.inject({ method: "GET", url: knowledgeRoutes.conceptMerges }));
  assert.deepEqual(
    after.merges.map((m) => m.into.id),
    ["tactic-pages"]
  );
  const file = JSON.parse(await readFile(knowledgeConceptMergesPath(h.appdir), "utf8")) as { rejected: { id: string }[] };
  assert.deepEqual(
    file.rejected.map((r) => r.id),
    [warmUp.id]
  );
  // A second undo of the same merge: gone.
  assert.equal((await h.inject({ method: "DELETE", url: knowledgeRoutes.conceptMerge(warmUp.id) })).statusCode, 404);
});

test("a concept detail lists what was merged into it and similar concepts", async (t) => {
  const h = await harness(t);
  const item = ok<KnowledgeItemResponse>(await h.inject({ method: "GET", url: knowledgeRoutes.item("tactic-warm-up") }));
  assert.equal(item.kind, "concept");
  if (item.kind !== "concept") return;
  assert.deepEqual(item.concept.mergedFrom, [{ id: "tactic-warm-up-the", name: "Warm up the TikTok account", type: "tactic" }]);
  assert.ok(item.concept.concept.aliases.includes("Warm up the TikTok account"));
  const similar = item.concept.similarConcepts!;
  assert.ok(similar.length > 0 && similar.length <= 5);
  assert.equal(similar[0]!.concept.id, "tactic-account");
  assert.ok(similar.every((s) => s.concept.id !== "tactic-warm-up-the" && s.concept.id !== "tactic-warm-up"));
  assert.ok(similar.every((s, i) => i === 0 || similar[i - 1]!.similarity >= s.similarity));
  // The folded id answers the kept concept; a scoped caller sees no folded concept it cannot back.
  const folded = ok<KnowledgeItemResponse>(await h.inject({ method: "GET", url: knowledgeRoutes.item("tactic-warm-up-the") }));
  assert.equal(folded.kind === "concept" && folded.concept.concept.id, "tactic-warm-up");
  const scoped = ok<KnowledgeItemResponse>(await h.inject({ method: "GET", url: `${knowledgeRoutes.item("tactic-warm-up")}?sessionId=seo-chat` }));
  assert.equal(scoped.kind, "concept");
  if (scoped.kind === "concept") {
    assert.deepEqual(scoped.concept.mergedFrom, []);
    assert.equal(scoped.concept.concept.aliases.includes("Warm up the TikTok account"), false);
  }
});

test("without concept merges wired the list is empty and DELETE answers KNOWLEDGE_NOT_FOUND", async (t) => {
  const h = await routesHarness(t, null);
  assert.deepEqual(ok<KnowledgeConceptMergesResponse>(await h.inject({ method: "GET", url: knowledgeRoutes.conceptMerges })), { merges: [] });
  refused(await h.inject({ method: "DELETE", url: knowledgeRoutes.conceptMerge("cm_x") }), 404, "KNOWLEDGE_NOT_FOUND");
});
