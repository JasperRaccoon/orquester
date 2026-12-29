/** What the data route tests share: the routes over a real store, index and graph, and the fixture embeddings. */
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TestContext } from "node:test";
import Fastify, { type InjectOptions, type LightMyRequestResponse } from "fastify";
import { KNOWLEDGE_CHANGED_EVENT, KNOWLEDGE_CHANNEL, type KnowledgeLinkingState, type KnowledgeVisibility } from "@orquester/api";
import { knowledgeIndexDir } from "@orquester/config";
import { registerKnowledgeDataRoutes } from "./routes-data.ts";
import type { KnowledgeConceptMerges } from "./search/concept-merges.ts";
import type { KnowledgeEmbedder } from "./search/embedder.ts";
import { around, axis } from "./search/fake-vector-index.ts";
import { KnowledgeGraph } from "./search/graph.ts";
import { KnowledgeSearch } from "./search/search.ts";
import { FakeEmbedderSource, silentLogger } from "./search/test-fakes.ts";
import { KnowledgeStore } from "./store/store.ts";

/** The id of the harness's one graph. */
export const GRAPH_ID = "kg_test";

/**
 * The data routes over a real store, index and graph in a temp appdir. `embedder: null` is a runtime
 * without a model; `merges`: the concept merges the routes list, from the graph, the embedder source and the appdir.
 */
export async function routesHarness(
  t: TestContext,
  embedder: KnowledgeEmbedder | null,
  merges?: (graph: KnowledgeGraph, source: FakeEmbedderSource, appdir: string) => KnowledgeConceptMerges
) {
  const appdir = await mkdtemp(join(tmpdir(), "kg-routes-"));
  const logger = silentLogger();
  const store = await KnowledgeStore.open({ appdir, logger });
  const graph = new KnowledgeGraph({ entries: store, logger });
  const source = new FakeEmbedderSource(embedder);
  const search = new KnowledgeSearch({ store, graph, embedders: source, indexDir: knowledgeIndexDir(appdir), logger });
  await search.start();
  const conceptMerges = merges?.(graph, source, appdir) ?? null;
  const state = {
    enabled: true,
    visibilities: new Map<string, KnowledgeVisibility>(),
    linking: { state: "idle" } as KnowledgeLinkingState,
    profiles: new Map<string, { id: string; name: string }[]>()
  };
  const events: { channel: string; type: string; payload: unknown }[] = [];
  const app = Fastify();
  app.addHook("onRequest", async (request) => {
    const agent = request.headers["x-test-agent"];
    if (typeof agent === "string") (request as unknown as { principal: unknown }).principal = { kind: "agent", threadId: agent, projectPath: "" };
  });
  registerKnowledgeDataRoutes(app, {
    settings: { enabled: () => state.enabled },
    resolve: async ({ sessionId }) => ({
      store,
      search,
      conceptMerges,
      linking: { status: () => state.linking },
      visibility: (sessionId && state.visibilities.get(sessionId)) || { kind: "all" },
      graphId: GRAPH_ID,
      changed: (payload) => events.push({ channel: KNOWLEDGE_CHANNEL, type: KNOWLEDGE_CHANGED_EVENT, payload })
    }),
    profilesForCollection: async () => state.profiles,
    logger
  });
  t.after(async () => {
    await app.close();
    await conceptMerges?.stop();
    await search.stop();
    await store.idle();
    await rm(appdir, { recursive: true, force: true });
  });
  return { appdir, store, graph, search, state, events, app, inject: (request: InjectOptions) => app.inject(request) };
}

export type RoutesHarness = Awaited<ReturnType<typeof routesHarness>>;

const DIMS = 16;
/** Title → vector of every entry the similarity and insight tests save. */
const VECTORS: Record<string, number[]> = {
  "Alternatives pages": axis(DIMS, 0),
  "Annual billing": around(DIMS, 0, 1, 0.95),
  "Comparison pages": around(DIMS, 0, 2, 0.92),
  Unrelated: axis(DIMS, 3),
  "New alternatives": around(DIMS, 0, 4, 0.99),
  "New alternatives twin": around(DIMS, 0, 5, 0.995)
};

/** Embeds a passage as the vector of the entry title it starts with (the longest first). */
export const fixtureEmbedder: KnowledgeEmbedder = {
  modelId: "retrieval-route-fixture",
  dimensions: DIMS,
  thresholds: { minimum: 0.3, good: 0.5, strong: 0.7, duplicate: 0.9 },
  async embed(texts) {
    const titles = Object.keys(VECTORS).sort((a, b) => b.length - a.length);
    return texts.map((text) => {
      const title = titles.find((candidate) => text.startsWith(candidate));
      assert.ok(title, `Unexpected fixture passage: ${text}`);
      return new Float32Array(VECTORS[title]!);
    });
  }
};

export function ok<T>(response: LightMyRequestResponse, status = 200): T {
  assert.equal(response.statusCode, status, response.body);
  return (response.body ? response.json() : undefined) as T;
}

/** The refusal's message. */
export function refused(response: LightMyRequestResponse, status: number, code: string): string {
  assert.equal(response.statusCode, status, response.body);
  const body = response.json() as { code: string; message: string };
  assert.equal(body.code, code);
  assert.ok(typeof body.message === "string" && body.message.length > 0);
  return body.message;
}
