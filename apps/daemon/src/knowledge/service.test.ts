/**
 * `KnowledgeService` lifecycle and seams: nothing opens while the plugin is off; the first switch-on
 * opens the knowledge base and builds and starts linking with its store and graph; switching off
 * releases the embedder and gates the routes (linking pauses itself); a knowledge base that cannot
 * open answers cleanly and is retried; a linking module that cannot be built or started leaves
 * linking paused; the worker routes take the worker from the stamped principal only; the profile
 * cache behind the collection views. Stop is idempotent and stops linking first.
 */

import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdir, mkdtemp, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import Fastify from "fastify";
import {
  KNOWLEDGE_CHANGED_EVENT,
  KNOWLEDGE_CHANNEL,
  KNOWLEDGE_ROOT_GRAPH_ID,
  KNOWLEDGE_STATUS_EVENT,
  knowledgeRoutes,
  withKnowledgeGraph,
  type KnowledgeGraphsResponse,
  type KnowledgeLinkingState,
  type KnowledgeStatus,
  type SessionOwner
} from "@orquester/api";
import { knowledgeEntriesDir, knowledgeGraphPluginDir, knowledgeMykgDir, knowledgeMykgInputDir } from "@orquester/config";

import { KnowledgeGraphRegistry } from "./graphs.ts";

import { FAKE_RUNTIME } from "./linking/testing.ts";
import type { KnowledgeEntryChange, KnowledgePairCheck, KnowledgePairChecksPort } from "./ports.ts";
import { FakeVectorIndex } from "./search/fake-vector-index.ts";
import { type ConceptMergeOverlay, KnowledgeGraph } from "./search/graph.ts";
import { FakeStore as SearchFakeStore, edge, loadGraph, node, silentLogger } from "./search/test-fakes.ts";
import { KnowledgeService, linkGraphView, type KnowledgeLinking, type KnowledgeLinkingFactory, type KnowledgeServiceOptions } from "./service.ts";
import { KnowledgeError } from "./store/errors.ts";
import { FakeKnowledgePlugins, FakeRuntime, fakeEmbedders } from "./test-fakes.ts";
import { writeGraphFile } from "./transfer/graph-file.ts";

async function harness(t: TestContext, options: { enabled?: boolean; over?: Partial<KnowledgeServiceOptions>; mode?: "local" | "remote" } = {}) {
  const appdir = await mkdtemp(join(tmpdir(), "kg-service-"));
  const plugins = new FakeKnowledgePlugins(options.enabled ?? false);
  const runtime = new FakeRuntime();
  runtime.set(FAKE_RUNTIME);
  const embedders = fakeEmbedders();
  const events: { channel: string; type: string; payload: unknown }[] = [];
  let pushes = 0;
  const knowledge = new KnowledgeService({
    appdir,
    plugins,
    accounts: { list: () => ({ accounts: [] }) },
    session: () => null,
    profiles: {
      list: async () => ({ profiles: [], errors: [] }),
      read: async () => {
        throw new Error("no profiles");
      }
    },
    publisher: { publish: (channel: string, type: string, payload: unknown) => void events.push({ channel, type, payload }) },
    toolsChanged: () => {
      pushes += 1;
    },
    runtime,
    embedders: embedders.factory,
    logger: silentLogger(),
    ...options.over
  });
  const app = Fastify();
  // The principal hook's part: an in-chat call is stamped with its chat (here from a test header).
  app.addHook("onRequest", async (request) => {
    const agent = request.headers["x-test-agent"];
    if (typeof agent === "string") (request as unknown as { principal: unknown }).principal = { kind: "agent", threadId: agent, projectPath: "" };
  });
  knowledge.registerRoutes(app, options.mode);
  t.after(async () => {
    await app.close();
    await knowledge.stop();
    await rm(appdir, { recursive: true, force: true });
  });
  const inject = async (method: "GET" | "POST" | "DELETE", url: string, payload?: object, agent?: string) => {
    const res = await app.inject({ method, url, ...(payload ? { payload } : {}), ...(agent ? { headers: { "x-test-agent": agent } } : {}) });
    return { status: res.statusCode, body: res.body ? (JSON.parse(res.body) as Record<string, unknown>) : null };
  };
  const statuses = () => events.filter((e) => e.channel === KNOWLEDGE_CHANNEL && e.type === KNOWLEDGE_STATUS_EVENT).map((e) => e.payload as KnowledgeStatus);
  return { appdir, plugins, runtime, embedders, knowledge, inject, events, statuses, pushes: () => pushes };
}

/** A linking module that records what the service does with it. */
function recordingLinking(options: { failStart?: boolean } = {}) {
  const log: string[] = [];
  // What linking hands insights: one recorded check, one queued entry.
  const check: KnowledgePairCheck = { a: "ke_aaaaaaaaaaaa", b: "ke_bbbbbbbbbbbb", verdict: "contradicts", note: "48 h vs 72 h", checkedAt: "2026-10-27T10:00:00.000Z" };
  const pairChecks: KnowledgePairChecksPort = { all: () => [check], get: (a, b) => (a === check.a && b === check.b ? check : null), onChange: () => () => {} };
  const queued = new Set(["ke_aaaaaaaaaaaa"]);
  const ports: Parameters<KnowledgeLinkingFactory>[0][] = [];
  const changes: KnowledgeEntryChange[] = [];
  const factory: KnowledgeLinkingFactory = (given) => {
    const n = ports.push(given);
    log.push(`build ${n}`);
    const linking: KnowledgeLinking = {
      events: new EventEmitter<{ status: [] }>(),
      start: async () => {
        log.push(`start ${n}`);
        if (options.failStart) throw new Error("state.json is unreadable");
      },
      stop: async () => void log.push(`stop ${n}`),
      status: (): KnowledgeLinkingState => ({ state: "idle" }),
      entriesChanged: (change) => void changes.push(change),
      pairChecks,
      gapQueued: () => queued,
      snapshot: () => ({ linking: { state: "idle" }, lastRun: null, recentRuns: [], workers: [], tokens: { week: { in: 1, out: 2 }, total: { in: 3, out: 4 } }, lastError: null }),
      rebuild: async () => undefined,
      rebuildEstimate: async () => ({ entries: 7, tasks: 12 }),
      isActiveWorker: (owner: SessionOwner | undefined) => owner?.kind === "knowledge-indexer" && owner.runId === "kr_1",
      workerNext: async (sessionId) => {
        log.push(`next ${sessionId}`);
        return { kind: "done", reason: "run-finished" };
      },
      workerSubmit: async () => ({ accepted: false, error: "x" })
    };
    return linking;
  };
  return { log, ports, changes, factory, pairChecks, check, queued };
}

test("with the plugin off nothing opens: no store directory, no embedder, no linking; data routes 409, settings and status answer", async (t) => {
  const linking = recordingLinking();
  const h = await harness(t, { over: { linking: linking.factory } });
  await h.knowledge.start();
  await h.knowledge.settled();
  await assert.rejects(stat(knowledgeGraphPluginDir(h.appdir)), { code: "ENOENT" });
  assert.equal(h.embedders.made.length, 0);
  assert.deepEqual(linking.log, []);
  const search = await h.inject("POST", knowledgeRoutes.search, { query: "x" });
  assert.equal(search.status, 409);
  assert.equal(search.body!.code, "KNOWLEDGE_DISABLED");
  assert.equal((await h.inject("GET", knowledgeRoutes.collections)).status, 409);
  assert.equal((await h.inject("GET", knowledgeRoutes.settings)).status, 200);
  const status = (await h.inject("GET", knowledgeRoutes.status)).body as unknown as KnowledgeStatus;
  assert.equal(status.enabled, false);
  assert.equal(status.installed, true);
  assert.equal(status.linking.state === "paused" && status.linking.reason, "plugin-off");
  assert.equal(status.entries, 0);
});

test("the first switch-on opens the knowledge base and builds and starts linking on its store and graph; switching off releases the embedder; on again serves without reopening", async (t) => {
  const linking = recordingLinking();
  const h = await harness(t, { over: { linking: linking.factory } });
  await h.knowledge.start();
  assert.deepEqual(h.knowledge.pairChecks().all(), [], "no pair checks before the knowledge base opens");
  assert.equal(h.knowledge.gapQueued().size, 0);
  h.plugins.set(true);
  await h.knowledge.settled();
  assert.deepEqual(linking.log, ["build 1", "start 1"]);
  assert.equal(h.knowledge.pairChecks(), linking.pairChecks, "insights read linking's pair checks");
  assert.deepEqual([...h.knowledge.gapQueued()], ["ke_aaaaaaaaaaaa"]);
  assert.equal(h.pushes(), 1, "switching on pushes the manifests");
  assert.equal(h.embedders.made.length, 1);
  const ports = linking.ports[0]!;
  assert.equal(ports.runtime, h.runtime);
  assert.equal(ports.settings, h.knowledge.settings);
  assert.equal(ports.store.mykgInputDir.startsWith(h.appdir), true);

  // Store changes reach linking; the status follows, with linking's run history.
  const saved = await h.inject("POST", knowledgeRoutes.save, { entries: [{ body: "Budget caps while a campaign learns.", collections: ["Ads"] }], newCollections: [{ name: "Ads", description: "Paid." }] });
  assert.equal(saved.status, 200, JSON.stringify(saved.body));
  assert.deepEqual(linking.changes.map((c) => c.kind), ["added"]);
  await h.knowledge.settled();
  assert.equal(h.pushes(), 2, "the new collection pushed the manifests");
  const status = h.statuses().at(-1)!;
  assert.equal(status.entries, 1);
  assert.equal(status.collections, 1);
  assert.deepEqual(status.tokens, { week: { in: 1, out: 2 }, total: { in: 3, out: 4 } }, "the run history is linking's");
  assert.deepEqual((await h.inject("GET", knowledgeRoutes.rebuildEstimate)).body, { entries: 7, tasks: 12 });

  // A graph load announced by linking (counts moved) → knowledge.changed {graph: true}.
  await loadGraph(ports.graph, [{ id: "tactic-x", name: "X", type: "Tactic", source_files: [] }], []);
  (h.knowledge.linking()!.events as EventEmitter).emit("status");
  await h.knowledge.settled();
  assert.ok(h.events.some((e) => e.type === "knowledge.changed" && (e.payload as { graph?: boolean }).graph === true));
  // A run that reloads a graph of the same size (an edited entry re-linked) still announces it.
  const graphEvents = () => h.events.filter((e) => e.type === "knowledge.changed" && (e.payload as { graph?: boolean }).graph === true).length;
  const before = graphEvents();
  await loadGraph(ports.graph, [{ id: "tactic-y", name: "Y", type: "Tactic", source_files: [] }], []);
  (h.knowledge.linking()!.events as EventEmitter).emit("status");
  await h.knowledge.settled();
  assert.equal(graphEvents(), before + 1, "a reload of the same size is announced");
  (h.knowledge.linking()!.events as EventEmitter).emit("status");
  await h.knowledge.settled();
  assert.equal(graphEvents(), before + 1, "a status move without a reload is not");
  // A run's verdict on its entries (linked / failed) reaches the UI's entry lists and panels.
  const entryId = (saved.body!.results as { entryId: string }[])[0]!.entryId;
  await ports.store.setLinkState([entryId], "linked");
  await h.knowledge.settled();
  assert.ok(
    h.events.some((e) => e.type === "knowledge.changed" && JSON.stringify((e.payload as { entryIds?: string[] }).entryIds) === JSON.stringify([entryId])),
    "link states moved → knowledge.changed {entryIds}"
  );
  // An entry a run could not link is counted in the status, which is published again.
  assert.equal(h.knowledge.status().failedEntries, 0);
  const statusEvents = () => h.statuses().length;
  const statusBefore = statusEvents();
  await ports.store.setLinkState([entryId], "failed");
  await h.knowledge.settled();
  assert.equal(h.knowledge.status().failedEntries, 1);
  assert.ok(statusEvents() > statusBefore, "a link-state move publishes knowledge.status");
  assert.equal(h.statuses().at(-1)!.failedEntries, 1);

  h.plugins.set(false);
  await h.knowledge.settled();
  assert.equal(h.embedders.released, 1, "the model is released at once");
  assert.equal(h.pushes(), 3);
  assert.deepEqual(linking.log, ["build 1", "start 1"], "linking follows the switch itself (it pauses); it is not rebuilt");
  assert.equal((await h.inject("POST", knowledgeRoutes.search, { query: "budget" })).body!.code, "KNOWLEDGE_DISABLED");

  h.plugins.set(true);
  await h.knowledge.settled();
  assert.equal(h.pushes(), 4);
  assert.deepEqual(linking.log, ["build 1", "start 1"]);
  assert.equal(h.embedders.made.length, 1, "the same knowledge base, not reopened");
  const hits = await h.inject("POST", knowledgeRoutes.search, { query: "budget" });
  assert.equal((hits.body!.hits as unknown[]).length, 1);

  await h.knowledge.stop();
  await h.knowledge.stop();
  assert.deepEqual(linking.log, ["build 1", "start 1", "stop 1"], "stop stops linking once");
  assert.equal(h.embedders.disposed, 1);
});

test("the status says whether the embedding model is installed and loadable", async (t) => {
  const h = await harness(t, { enabled: true });
  await h.knowledge.start();
  await h.knowledge.settled();
  assert.equal(h.knowledge.status().embeddingModelReady, true);
  assert.equal(((await h.inject("GET", knowledgeRoutes.status)).body as unknown as KnowledgeStatus).embeddingModelReady, true);

  // An install from before a model change: myKG links, the model still has to be fetched.
  h.runtime.set({ ...FAKE_RUNTIME, embeddingModelReady: false });
  await h.knowledge.settled();
  assert.equal(h.knowledge.status().installed, true);
  assert.equal(h.knowledge.status().embeddingModelReady, false);
  assert.equal(h.statuses().at(-1)?.embeddingModelReady, false, "a runtime change publishes it");

  h.runtime.set(null);
  assert.equal(h.knowledge.status().embeddingModelReady, false);

  // Installed, but the model fails to load: not ready.
  h.runtime.set(FAKE_RUNTIME);
  await h.knowledge.settled();
  assert.equal(h.knowledge.status().embeddingModelReady, true);
  h.embedders.made[0]!.failWith = new Error("the model file is corrupt");
  assert.equal((await h.inject("POST", knowledgeRoutes.search, { query: "anything" })).status, 200);
  assert.equal(h.knowledge.status().embeddingModelReady, false);
});

test("before start a request is told the plugin is starting; start opens it", async (t) => {
  const h = await harness(t, { enabled: true });
  const early = await h.inject("GET", knowledgeRoutes.collections);
  assert.equal(early.status, 409);
  assert.equal(early.body!.code, "KNOWLEDGE_BUSY");
  await h.knowledge.start();
  assert.equal((await h.inject("GET", knowledgeRoutes.collections)).status, 200);
  await stat(knowledgeEntriesDir(h.appdir));
});

test("a knowledge base that cannot open: routes answer 500 KNOWLEDGE_ERROR, the status names it, and the next request retries", async (t) => {
  const linking = recordingLinking();
  const h = await harness(t, { enabled: true, over: { linking: linking.factory } });
  // `entries` is a file: the store cannot make its directory.
  await mkdir(knowledgeGraphPluginDir(h.appdir), { recursive: true });
  await writeFile(knowledgeEntriesDir(h.appdir), "not a directory");
  await h.knowledge.start();
  await h.knowledge.settled();
  const res = await h.inject("POST", knowledgeRoutes.search, { query: "x" });
  assert.equal(res.status, 500);
  assert.equal(res.body!.code, "KNOWLEDGE_ERROR");
  assert.match(String(res.body!.message), /could not be opened/);
  const status = (await h.inject("GET", knowledgeRoutes.status)).body as unknown as KnowledgeStatus;
  assert.equal(status.linking.state === "paused" && status.linking.reason, "error");
  assert.ok(status.lastError);
  assert.deepEqual(linking.log, [], "no linking without a store");
  // The manifest read treats it as "no collections", never a throw.
  assert.deepEqual((await h.knowledge.knowledgeForSession("unknown")).visibleCollectionNames, []);

  await rm(knowledgeEntriesDir(h.appdir));
  const retried = await h.inject("POST", knowledgeRoutes.search, { query: "x" });
  assert.equal(retried.status, 200, JSON.stringify(retried.body));
  assert.deepEqual(linking.log, ["build 1", "start 1"]);
  assert.equal(((await h.inject("GET", knowledgeRoutes.status)).body as unknown as KnowledgeStatus).lastError, null);
});

test("a graph that cannot open does not keep the user from the others, nor from deleting it", async (t) => {
  const h = await harness(t, { enabled: true });
  // Two graphs on disk; the default one's `entries` is a file, so its store cannot open.
  const legal = await (await KnowledgeGraphRegistry.open({ appdir: h.appdir, logger: silentLogger() })).create({ name: "Legal" });
  await writeFile(knowledgeEntriesDir(h.appdir), "not a directory");
  await h.knowledge.start();
  await h.knowledge.settled();

  const listed = await h.inject("GET", knowledgeRoutes.graphs);
  assert.equal(listed.status, 200, JSON.stringify(listed.body));
  const graphs = (listed.body as unknown as KnowledgeGraphsResponse).graphs;
  assert.deepEqual(graphs.map((graph) => [graph.name, graph.error !== null]), [["Main", true], ["Legal", false]], "the list says which graph could not be opened");
  // The broken graph answers its own error; the other one works.
  assert.equal((await h.inject("POST", knowledgeRoutes.search, { query: "x" })).status, 500);
  assert.equal((await h.inject("POST", withKnowledgeGraph(knowledgeRoutes.search, legal.info.id), { query: "x" })).status, 200);
  assert.equal((await h.inject("POST", knowledgeRoutes.graphs, { name: "Notes" })).status, 201, "a graph can still be created");
  // …and it can be deleted: the next graph is the default from then on.
  assert.equal((await h.inject("DELETE", knowledgeRoutes.graphItem(KNOWLEDGE_ROOT_GRAPH_ID))).status, 204);
  assert.equal((await h.inject("POST", knowledgeRoutes.search, { query: "x" })).status, 200);
  assert.deepEqual(((await h.inject("GET", knowledgeRoutes.graphs)).body as unknown as KnowledgeGraphsResponse).graphs.map((graph) => graph.name), ["Legal", "Notes"]);
});

test("a graph file is refused when its documents are in a graph that could not be opened, and imported once that graph is deleted", async (t) => {
  const h = await harness(t, { enabled: true });
  const id = "ke_aaaaaaaaaaaa";
  const entryFile = `---\nid: ${id}\ntitle: Supplier agreement\nkind: contract\nsavedAt: 2026-11-01T08:00:00.000Z\ncontentHash: ${"ab".repeat(32)}\n---\nThe supplier shall deliver the service.\n`;
  // "Legal" holds the document, and cannot open: its myKG input folder is a file.
  const legal = await (await KnowledgeGraphRegistry.open({ appdir: h.appdir, logger: silentLogger() })).create({ name: "Legal" });
  await mkdir(knowledgeEntriesDir(h.appdir, legal.dir), { recursive: true });
  await writeFile(join(knowledgeEntriesDir(h.appdir, legal.dir), `${id}.md`), entryFile);
  await mkdir(knowledgeMykgDir(h.appdir, legal.dir), { recursive: true });
  await writeFile(knowledgeMykgInputDir(h.appdir, legal.dir), "not a directory");
  // The same graph as a file, exported while it still opened.
  const source = join(h.appdir, "exported-from");
  await mkdir(knowledgeEntriesDir(h.appdir, source), { recursive: true });
  await writeFile(join(knowledgeEntriesDir(h.appdir, source), `${id}.md`), entryFile);
  const file = join(h.appdir, "legal.orquester-graph.zip");
  await writeGraphFile({ path: file, appdir: h.appdir, graphDir: source, graph: { name: "Legal", description: "", subject: "", prompts: "neutral" }, concepts: 0, mykgVersion: null, exclusive: (task) => task(), maxBytes: 1024 * 1024, now: new Date("2026-12-03T10:00:00.000Z") });
  await h.knowledge.start();
  await h.knowledge.settled();
  const names = async () => ((await h.inject("GET", knowledgeRoutes.graphs)).body as unknown as KnowledgeGraphsResponse).graphs.map((graph) => [graph.name, graph.error !== null]);
  assert.deepEqual(await names(), [["Main", false], ["Legal", true]]);

  await assert.rejects(h.knowledge.importGraph(file), (error) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_GRAPH_EXISTS" && /in the graph "Legal"/.test(error.message));
  assert.deepEqual(await names(), [["Main", false], ["Legal", true]], "nothing was imported beside it");

  assert.equal((await h.inject("DELETE", knowledgeRoutes.graphItem(legal.info.id))).status, 204);
  const done = await h.knowledge.importGraph(file);
  assert.deepEqual({ name: done.graph.name, error: done.graph.error, imported: done.imported }, { name: "Legal", error: null, imported: { entries: 1, collections: 0, concepts: 0 } });
});

test("a graph file is refused when a graph that could not be opened cannot be read either", async (t) => {
  const h = await harness(t, { enabled: true });
  const legal = await (await KnowledgeGraphRegistry.open({ appdir: h.appdir, logger: silentLogger() })).create({ name: "Legal" });
  // A link to itself: opening the graph and listing its documents both fail.
  const entries = knowledgeEntriesDir(h.appdir, legal.dir);
  await rm(entries, { recursive: true, force: true });
  await symlink(entries, entries);
  const source = join(h.appdir, "exported-from");
  await mkdir(knowledgeEntriesDir(h.appdir, source), { recursive: true });
  const file = join(h.appdir, "notes.orquester-graph.zip");
  await writeGraphFile({ path: file, appdir: h.appdir, graphDir: source, graph: { name: "Notes", description: "", subject: "", prompts: "neutral" }, concepts: 0, mykgVersion: null, exclusive: (task) => task(), maxBytes: 1024 * 1024, now: new Date("2026-12-03T10:00:00.000Z") });
  await h.knowledge.start();
  await h.knowledge.settled();

  await assert.rejects(h.knowledge.importGraph(file), (error) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_ERROR" && /The graph "Legal" could not be read/.test(error.message));
  const { graphs } = (await h.inject("GET", knowledgeRoutes.graphs)).body as unknown as KnowledgeGraphsResponse;
  assert.deepEqual(graphs.map((graph) => graph.name), ["Main", "Legal"], "nothing was imported beside it");
});

test("search reads linking's pair checks and queued gaps: a checked contradiction reaches insights and the entry's similar list", async (t) => {
  const linking = recordingLinking();
  const h = await harness(t, { over: { linking: linking.factory } });
  await h.knowledge.start();
  h.plugins.set(true);
  await h.knowledge.settled();
  const saved = await h.inject("POST", knowledgeRoutes.save, {
    entries: [
      { title: "Short trials", body: "A 3-day free trial converts best for a subscription app.", collections: ["Apps"] },
      { title: "Long trials", body: "A 14-day free trial converts best for a subscription app.", collections: ["Apps"] }
    ],
    newCollections: [{ name: "Apps", description: "Apps." }]
  });
  assert.equal(saved.status, 200, JSON.stringify(saved.body));
  const [a, b] = (saved.body!.results as { entryId: string }[]).map((r) => r.entryId).sort();
  // The linking module now reports a check of exactly these two.
  Object.assign(linking.check, { a: a!, b: b! });
  await h.knowledge.settled();

  const insights = await h.inject("GET", knowledgeRoutes.insights);
  assert.equal(insights.status, 200, JSON.stringify(insights.body));
  const contradictions = insights.body!.contradictions as { a: { id: string }; b: { id: string }; source: string; note: string | null }[];
  assert.deepEqual(
    contradictions.map((c) => [c.a.id, c.b.id, c.source, c.note].sort()),
    [[a, b, "checked", "48 h vs 72 h"].sort()]
  );
  const item = await h.inject("GET", knowledgeRoutes.item(a!));
  const similar = ((item.body!.entry as { similar?: { entry: { id: string }; reasons: { kind: string }[] }[] }).similar ?? []);
  assert.ok(similar.some((s) => s.entry.id === b && s.reasons.some((r) => r.kind === "contradicts")), JSON.stringify(similar));

  // The two entries are close and share no concept: a link gap, queued once linking queued both of them.
  await loadGraph(linking.ports[0]!.graph, [node("tactic-3d", "3-day free trial", [`${a}.md`]), node("tactic-14d", "14-day free trial", [`${b}.md`])]);
  await h.knowledge.settled();
  const gaps = async () => {
    const body = (await h.inject("GET", knowledgeRoutes.insights)).body as { gaps: { a: { id: string }; b: { id: string }; queued: boolean }[] };
    return body.gaps.map((gap) => [...[gap.a.id, gap.b.id].sort(), gap.queued]);
  };
  linking.queued.add(a!);
  assert.deepEqual(await gaps(), [[a, b, false]], "one of the two is not enough");
  linking.queued.add(b!);
  assert.deepEqual(await gaps(), [[a, b, true]]);
});

test("a linking module that cannot be built, or cannot start, leaves linking paused with the error; the data routes still serve", async (t) => {
  const broken = await harness(t, { enabled: true, over: { linking: () => { throw new Error("no python"); } } });
  await broken.knowledge.start();
  const built = broken.knowledge.linkingStatus();
  assert.equal(built.state === "paused" && built.reason, "error");
  assert.match(built.state === "paused" ? built.message : "", /no python/);
  assert.equal((await broken.inject("GET", knowledgeRoutes.collections)).status, 200);
  const rebuild = await broken.inject("POST", knowledgeRoutes.rebuild);
  assert.equal(rebuild.status, 500);
  assert.equal(rebuild.body!.code, "KNOWLEDGE_ERROR");
  assert.match(String(rebuild.body!.message), /no python/);
  const none = broken.knowledge.pairChecks();
  assert.deepEqual(none.all(), [], "linking that could not be built checks no pairs");
  assert.equal(none.get("ke_aaaaaaaaaaaa", "ke_bbbbbbbbbbbb"), null);
  const unsubscribe = none.onChange(() => assert.fail("never changes"));
  unsubscribe();
  assert.equal(broken.knowledge.gapQueued().size, 0);

  const failing = recordingLinking({ failStart: true });
  const h = await harness(t, { enabled: true, over: { linking: failing.factory } });
  await h.knowledge.start();
  const started = h.knowledge.linkingStatus();
  assert.equal(started.state === "paused" && started.reason, "error");
  assert.match(started.state === "paused" ? started.message : "", /state\.json is unreadable/);
  assert.deepEqual(failing.log, ["build 1", "start 1", "stop 1"], "the module that did not start is stopped");
});

test("worker routes: the worker is the stamped principal only, and must be a worker chat of the run in flight", async (t) => {
  const linking = recordingLinking();
  const owners = new Map<string, SessionOwner>([
    ["w1", { kind: "knowledge-indexer", runId: "kr_1" }],
    ["w-old", { kind: "knowledge-indexer", runId: "kr_0" }]
  ]);
  const h = await harness(t, { enabled: true, over: { linking: linking.factory, session: (id) => (owners.has(id) ? { owner: owners.get(id)! } : { profileId: null }) } });
  await h.knowledge.start();
  assert.deepEqual((await h.inject("POST", knowledgeRoutes.workerNext, {}, "w1")).body, { kind: "done", reason: "run-finished" });
  assert.equal(linking.log.at(-1), "next w1");
  for (const [payload, agent] of [[{ sessionId: "w1" }, undefined], [{}, "chat-1"], [{}, "w-old"]] as const) {
    const refused = await h.inject("POST", knowledgeRoutes.workerNext, payload, agent);
    assert.equal(refused.status, 403, JSON.stringify([payload, agent]));
    assert.equal(refused.body!.code, "KNOWLEDGE_NOT_A_WORKER");
  }
  // Visibility agrees: a worker sees no collection.
  assert.equal((await h.knowledge.knowledgeForSession("w1")).worker, true);
});

test("the worker routes are the unix-socket app's only: the remote app serves the rest without them", async (t) => {
  const linking = recordingLinking();
  const session = (id: string) => (id === "w1" ? { owner: { kind: "knowledge-indexer", runId: "kr_1" } as SessionOwner } : { profileId: null });
  const h = await harness(t, { enabled: true, mode: "remote", over: { linking: linking.factory, session } });
  await h.knowledge.start();
  assert.equal((await h.inject("GET", knowledgeRoutes.status)).status, 200);
  assert.equal((await h.inject("GET", knowledgeRoutes.collections)).status, 200);
  for (const url of [knowledgeRoutes.workerNext, knowledgeRoutes.workerSubmit]) {
    assert.equal((await h.inject("POST", url, { taskId: "t", answer: "{}" }, "w1")).status, 404, url);
  }
  assert.equal(linking.log.includes("next w1"), false);
});

test("a profile ticking or unticking a collection (or renamed while it ticks one) refreshes the collection views; an unrelated edit does not", async (t) => {
  const listeners: ((profileId: string) => void)[] = [];
  const profiles = [{ manifest: { id: "p1", name: "SEO expert", settings: { knowledgeCollections: [] as string[] } } }];
  const h = await harness(t, {
    enabled: true,
    over: {
      onProfileChange: (listener) => (listeners.push(listener), () => undefined),
      profiles: { list: async () => ({ profiles: structuredClone(profiles) as never, errors: [] }), read: async () => structuredClone(profiles[0]) as never }
    }
  });
  await h.knowledge.start();
  await h.knowledge.settled();
  const collectionEvents = () => h.events.filter((e) => e.type === "knowledge.changed" && (e.payload as { collections?: boolean }).collections === true).length;
  const pushesBefore = h.pushes();

  profiles[0]!.manifest.settings.knowledgeCollections = ["kc_aaaaaaaaaa"];
  listeners[0]!("p1");
  await h.knowledge.settled();
  assert.equal(collectionEvents(), 1, "ticking a collection moves its profile chips");
  assert.equal(h.pushes(), pushesBefore + 1, "and the chats' manifests");

  profiles[0]!.manifest.name = "SEO lead";
  listeners[0]!("p1");
  await h.knowledge.settled();
  assert.equal(collectionEvents(), 2, "a rename shows under the collections it ticks");
  assert.equal(h.pushes(), pushesBefore + 1, "a rename changes no manifest");

  listeners[0]!("p1");
  await h.knowledge.settled();
  assert.equal(collectionEvents(), 2, "an edit that moves nothing the views show");
});

test("linking's graph view: the vector index of the moment, an entry's concepts, and `contradicts` neighbours either way", async () => {
  const store = new SearchFakeStore();
  const filed = "kc_aaaaaaaaaa";
  store.collection(filed, "SEO");
  store.put("ke_aaaaaaaaaaaa", "wait 48 hours", [filed], {}, true);
  store.put("ke_bbbbbbbbbbbb", "wait 72 hours", [], {}, true);
  const graph = new KnowledgeGraph({ entries: store, logger: silentLogger() });
  await loadGraph(
    graph,
    [node("tactic-48h", "Wait 48 hours", ["ke_aaaaaaaaaaaa.md"]), node("tactic-72h", "Wait 72 hours", ["ke_bbbbbbbbbbbb.md"]), node("tool-x", "X", ["ke_bbbbbbbbbbbb.md"])],
    [edge("e1", "tactic-48h", "tactic-72h", null, "contradicts"), edge("e2", "tactic-72h", "tool-x", null, "uses")]
  );
  let index = new FakeVectorIndex();
  const view = linkGraphView({ listCollections: () => store.listCollections() }, graph, { vectorIndex: () => index, vectorsIdle: async () => {} });
  assert.equal(view.vectors(), index);
  index = new FakeVectorIndex();
  assert.equal(view.vectors(), index, "read per call: a model change swaps the index");
  assert.deepEqual(view.conceptsOf("ke_bbbbbbbbbbbb").map((c) => c.id).sort(), ["tactic-72h", "tool-x"]);
  assert.deepEqual(view.contradicting("tactic-48h"), ["tactic-72h"]);
  assert.deepEqual(view.contradicting("tactic-72h"), ["tactic-48h"], "an unfiled entry's concept counts too");
  assert.deepEqual(view.contradicting("tool-x"), []);
  assert.deepEqual(view.contradicting("nope"), []);
});

test("linking's graph view follows the concept-merge overlay: a merged concept's entries and `contradicts` edges are the kept concept's", async () => {
  const store = new SearchFakeStore();
  store.put("ke_aaaaaaaaaaaa", "wait 48 hours", [], {}, true);
  store.put("ke_bbbbbbbbbbbb", "wait 72 hours", [], {}, true);
  store.put("ke_cccccccccccc", "wait three days", [], {}, true);
  const graph = new KnowledgeGraph({ entries: store, logger: silentLogger() });
  await loadGraph(
    graph,
    [node("tactic-48h", "Wait 48 hours", ["ke_aaaaaaaaaaaa.md"]), node("tactic-72h", "Wait 72 hours", ["ke_bbbbbbbbbbbb.md"]), node("tactic-3d", "Wait three days", ["ke_cccccccccccc.md"])],
    [edge("e1", "tactic-48h", "tactic-3d", null, "contradicts")]
  );
  const view = linkGraphView({ listCollections: () => store.listCollections() }, graph, { vectorIndex: () => new FakeVectorIndex(), vectorsIdle: async () => {} });
  assert.deepEqual(view.conceptsOf("ke_cccccccccccc").map((c) => c.id), ["tactic-3d"]);
  assert.deepEqual(view.contradicting("tactic-72h"), []);
  const merge: ConceptMergeOverlay = { id: "cm_wait", type: "tactic", into: "tactic-72h", merged: ["tactic-3d"], similarity: 0.95, createdAt: "2026-10-27T10:00:00.000Z" };
  graph.setConceptMerges([merge]);
  assert.deepEqual(view.conceptsOf("ke_cccccccccccc").map((c) => c.id), ["tactic-72h"], "the neighbour context names the kept concept");
  assert.deepEqual(view.conceptsOf("ke_bbbbbbbbbbbb").map((c) => c.id), ["tactic-72h"]);
  assert.deepEqual(view.contradicting("tactic-48h"), ["tactic-72h"], "the edge is re-pointed to the kept concept");
  assert.deepEqual(view.contradicting("tactic-72h"), ["tactic-48h"]);
  assert.deepEqual(view.contradicting("tactic-3d"), ["tactic-48h"], "a folded id answers its kept concept");
});

test("linking's `contradicting` reads the graph's adjacency, never a concept detail (no similar-concept ranking per concept)", async () => {
  const store = new SearchFakeStore();
  store.put("ke_aaaaaaaaaaaa", "wait 48 hours", [], {}, true);
  store.put("ke_bbbbbbbbbbbb", "wait 72 hours", [], {}, true);
  const graph = new KnowledgeGraph({ entries: store, logger: silentLogger() });
  await loadGraph(
    graph,
    [node("tactic-48h", "Wait 48 hours", ["ke_aaaaaaaaaaaa.md"]), node("tactic-72h", "Wait 72 hours", ["ke_bbbbbbbbbbbb.md"])],
    [edge("e1", "tactic-48h", "tactic-72h", null, "contradicts"), edge("e2", "tactic-72h", "tactic-48h", null, "contradicts")]
  );
  let similarCalls = 0;
  graph.setSimilarConcepts(() => {
    similarCalls += 1;
    return [];
  });
  const view = linkGraphView({ listCollections: () => store.listCollections() }, graph, { vectorIndex: () => new FakeVectorIndex(), vectorsIdle: async () => {} });
  assert.deepEqual(view.contradicting("tactic-48h"), ["tactic-72h"], "two edges, one concept");
  assert.deepEqual(view.contradicting("tactic-72h"), ["tactic-48h"]);
  assert.equal(similarCalls, 0);
});

test("pair checks that change which entries contradict announce the graph once; checks that change nothing announce nothing", async (t) => {
  let checks: KnowledgePairCheck[] = [];
  const listeners = new Set<() => void>();
  const pairChecks: KnowledgePairChecksPort = {
    all: () => checks,
    get: () => null,
    onChange: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    }
  };
  const record = (next: KnowledgePairCheck[]): void => {
    checks = next;
    for (const listener of [...listeners]) listener();
  };
  let ids: string[] = [];
  const factory: KnowledgeLinkingFactory = ({ store, graph }) => ({
    events: new EventEmitter<{ status: [] }>(),
    // Three entries; the graph says the first two contradict.
    start: async () => {
      const outcome = await store.save({
        entries: [
          { body: "Wait 48 hours.", collections: ["SEO"] },
          { body: "Wait 72 hours.", collections: ["SEO"] },
          { body: "Post daily.", collections: ["SEO"] }
        ],
        newCollections: [{ name: "SEO", description: "Search" }]
      });
      ids = outcome.results.map((r) => r.entryId!);
      await loadGraph(
        graph,
        [node("tactic-48h", "Wait 48 hours", [`${ids[0]}.md`]), node("tactic-72h", "Wait 72 hours", [`${ids[1]}.md`]), node("tactic-daily", "Post daily", [`${ids[2]}.md`])],
        [edge("x1", "tactic-48h", "tactic-72h", null, "contradicts")]
      );
    },
    stop: async () => undefined,
    status: () => ({ state: "idle" }),
    entriesChanged: () => undefined,
    pairChecks,
    gapQueued: () => new Set(),
    snapshot: () => ({ linking: { state: "idle" }, lastRun: null, recentRuns: [], workers: [], tokens: { week: { in: 0, out: 0 }, total: { in: 0, out: 0 } }, lastError: null }),
    rebuild: async () => undefined,
    rebuildEstimate: async () => ({ entries: 0, tasks: 0 }),
    isActiveWorker: () => false,
    workerNext: async () => ({ kind: "done", reason: "run-finished" }),
    workerSubmit: async () => ({ accepted: false, error: "x" })
  });
  const h = await harness(t, { enabled: true, over: { linking: factory } });
  await h.knowledge.start();
  await h.knowledge.settled();
  const graphEvents = () => h.events.filter((e) => e.channel === KNOWLEDGE_CHANNEL && e.type === KNOWLEDGE_CHANGED_EVENT && (e.payload as { graph?: boolean }).graph === true).length;
  const check = (x: string, y: string, verdict: KnowledgePairCheck["verdict"]): KnowledgePairCheck => {
    const [a, b] = x < y ? [x, y] : [y, x];
    return { a, b, verdict, note: null, checkedAt: "2026-10-27T10:00:00.000Z" };
  };
  const [e48, e72, daily] = ids as [string, string, string];
  let before = graphEvents();
  record([check(e48, e72, "contradicts")]);
  assert.equal(graphEvents() - before, 0, "it confirms what the graph said");
  record([check(e48, e72, "contradicts"), check(e72, daily, "unrelated")]);
  assert.equal(graphEvents() - before, 0, "nothing contradicted there");
  record([check(e48, e72, "contradicts"), check(e72, daily, "unrelated"), check(e48, daily, "contradicts")]);
  assert.equal(graphEvents() - before, 1, "a new contradiction");
  before = graphEvents();
  await h.knowledge.settled();
  const statusesBefore = h.statuses().length;
  record([check(e48, e72, "consistent"), check(e72, daily, "unrelated"), check(e48, daily, "contradicts")]);
  assert.equal(graphEvents() - before, 1, "the checker overrides the graph's guess");
  await h.knowledge.settled();
  assert.equal(h.statuses().length, statusesBefore + 1, "the status follows");
});
