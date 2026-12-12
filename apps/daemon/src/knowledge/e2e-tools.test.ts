/**
 * The knowledge tools end to end (Knowledge Graph plugin spec, "Agent tools", goal 2): the real
 * `KnowledgeService` behind the daemon's own app (`createServer`, unix transport), driven through
 * the catalog executor and the in-process client with each chat's principal, as an in-chat call
 * runs. Real store, search (a fake embedder), Agent Profiles and visibility; the chats' tab records
 * are a map. Covers: collections, saving from a Global and a profile chat, visibility in search and
 * get, a relabel leaving the myKG mirror alone, deletes, the manifest read and the manifests the
 * session-tools refresher builds from it, the manifest pushes, the plugin switch — and a linking
 * run: the real linking service and a fake `mykg` child (`linking/fixtures/fake-mykg.mjs`), its
 * tasks answered by fake worker chats calling the real worker tools (executor → in-process client
 * with the worker's principal → worker routes → inbox broker), ending with the graph loaded and
 * `knowledge_search` returning concept hits, scoped like entries.
 */

import assert from "node:assert/strict";
import { createWriteStream, realpathSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import {
  AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE,
  KNOWLEDGE_CHANGED_EVENT,
  KNOWLEDGE_GRAPH_CHANGED_EVENT,
  KNOWLEDGE_GRAPH_STATUS_EVENT,
  KNOWLEDGE_ROOT_GRAPH_ID,
  KNOWLEDGE_STATUS_EVENT,
  knowledgeRoutes,
  withKnowledgeGraph,
  type KnowledgeChangedEvent,
  type KnowledgeCollectionView,
  type KnowledgeEntriesResponse,
  type KnowledgeEntryDetail,
  type KnowledgeGraphView,
  type ApplyKnowledgeGraphUpdateResponse,
  type ImportKnowledgeGraphResponse,
  type KnowledgeGraphUpdateOffer,
  type KnowledgeGraphsResponse,
  type KnowledgeStatus,
  type KnowledgeWorkerNextResponse,
  type KnowledgeWorkerSubmitResponse,
  type KnowledgeWorkerTask
} from "@orquester/api";
import {
  createDefaultClientConfig,
  createDefaultDaemonConfig,
  knowledgeEntriesDir,
  knowledgeGraphDir,
  knowledgeGraphPluginDir,
  knowledgeGraphsDir,
  knowledgeMykgDir,
  knowledgeMykgInputDir,
  knowledgeStatePath
} from "@orquester/config";
import yauzl from "yauzl";

import { createServer } from "../index.ts";
import { catalogFor } from "../mcp/catalog/index.ts";
import type { ThreadCaller } from "../mcp/catalog/contract.ts";
import { InjectDaemonApi } from "../mcp/daemon-api.ts";
import { executeToolCall } from "../mcp/executor.ts";
import { chatSummary } from "../mcp/fixtures.ts";
import { FakeDaemonApi } from "../mcp/testing.ts";
import { SessionProfileService } from "../session-profiles/service.ts";
import { SessionProfileStore } from "../session-profiles/store.ts";
import { KNOWLEDGE_WORKER_TOOLS } from "../session-tools/manifest.ts";
import { SessionToolsRefresher } from "../session-tools/session-tools-refresh.ts";
import { FakeClock } from "../workflows/agent/testing/fake-clock.ts";
import { KNOWLEDGE_INDEXER_PROFILE_ID } from "./linking/indexer-profile.ts";
import { KnowledgeLinkingService } from "./linking/service.ts";
import { FAKE_RUNTIME, FakeWorkerPort, fakeSpawn } from "./linking/testing.ts";
import { silentLogger } from "./search/test-fakes.ts";
import { KnowledgeService, type KnowledgeSessionInfo } from "./service.ts";
import { FakeKnowledgePlugins, FakeRuntime, fakeEmbedders } from "./test-fakes.ts";

type CreateServerArgs = Parameters<typeof createServer>;

async function harness(t: TestContext) {
  const root = realpathSync(await mkdtemp(join(tmpdir(), "kg-e2e-")));
  const appdir = join(root, "appdir");
  const workspacesDir = join(root, "workspaces");
  const plugins = new FakeKnowledgePlugins(true);
  const profileStore = new SessionProfileStore({ appdir });
  await profileStore.init();
  const profiles = new SessionProfileService({ store: profileStore });
  const sessions = new Map<string, KnowledgeSessionInfo>();
  const embedders = fakeEmbedders();
  let pushes = 0;
  const logger = { ...silentLogger(), log() {} };
  const runtime = new FakeRuntime();
  runtime.set(FAKE_RUNTIME);
  const clock = new FakeClock("2026-10-24T09:00:00.000Z");
  // The indexing chats: they work the inbox through the real worker tools (`workerTools` below).
  const workers = new FakeWorkerPort(["acct-1"], () => clock.now(), { "acct-1": { invalidFirst: true } }, answerFor, {
    next: (id) => workerTools.next(id),
    submit: (id, taskId, answer) => workerTools.submit(id, taskId, answer)
  });
  /** A worker chat's tab: owned by the plugin for its run, on the managed indexer profile. */
  const workerTab = (id: string): KnowledgeSessionInfo | null => {
    const worker = workers.sessions.find((session) => session.id === id);
    return worker ? { profileId: KNOWLEDGE_INDEXER_PROFILE_ID, owner: { kind: "knowledge-indexer", runId: worker.runId } } : null;
  };
  let linking: KnowledgeLinkingService | null = null;
  /** Every graph's linking service, by graph id. */
  const linkings = new Map<string, KnowledgeLinkingService>();
  /** Per graph: whether its linking was given the subject-neutral prompts (else it keeps myKG's own). */
  const neutralPrompts = new Map<string, boolean>();
  /** What the service published on the `/events` channel. */
  const events: { type: string; payload: unknown }[] = [];
  /** myKG children alive now, and the most there ever were at once. */
  const mykg = { live: 0, most: 0 };
  const countingSpawn: typeof fakeSpawn = (file, args, options) => {
    const child = fakeSpawn(file, args, options);
    mykg.live += 1;
    mykg.most = Math.max(mykg.most, mykg.live);
    child.once("exit", () => {
      mykg.live -= 1;
    });
    return child;
  };
  const knowledge = new KnowledgeService({
    appdir,
    plugins,
    accounts: { list: () => ({ accounts: [] }) },
    session: (id) => sessions.get(id) ?? workerTab(id),
    profiles: profileStore,
    onProfileChange: (listener) => {
      const on = ({ profileId }: { profileId: string }) => listener(profileId);
      profiles.events.on("changed", on);
      profiles.events.on("deleted", on);
      return () => {
        profiles.events.off("changed", on);
        profiles.events.off("deleted", on);
      };
    },
    publisher: { publish: (_channel, type, payload) => void events.push({ type, payload }) },
    toolsChanged: () => {
      pushes += 1;
    },
    linking: (ports) => {
      const built = new KnowledgeLinkingService({ appdir, ...ports, workers, clock, spawn: countingSpawn, processProbe: { cmdline: async () => null, startTime: async () => null, signal: () => false } });
      linkings.set(ports.graphId, built);
      neutralPrompts.set(ports.graphId, ports.systemPromptFor !== undefined);
      // The first one built is the default graph's.
      linking ??= built;
      return built;
    },
    runtime,
    embedders: embedders.factory,
    logger
  });
  const resolved = { daemonDir: join(appdir, "daemon"), baseDir: appdir, workspacesDir, workspacesMetaFile: join(root, "workspaces.json"), fsRoot: workspacesDir };
  const app = createServer(
    createDefaultDaemonConfig({ env: {} }),
    resolved as unknown as CreateServerArgs[1],
    createDefaultClientConfig(join(root, "daemon.sock")),
    createWriteStream("/dev/null"),
    { knowledge } as unknown as CreateServerArgs[4],
    { authRequired: false, mode: "local" }
  );
  t.after(async () => {
    await app.close();
    await knowledge.stop();
    await rm(root, { recursive: true, force: true });
  });
  const api = new InjectDaemonApi({ app, authorization: undefined, agentChat: null, broadcaster: { add() {}, remove() {} } as never, fsRoot: workspacesDir, workspacesDir });
  // As in the daemon: started once the in-process API exists.
  await knowledge.start();
  const chat = (threadId: string): ThreadCaller => ({
    kind: "thread", threadId, title: "Landing page", projectPath: workspacesDir, workspace: "acme", cwd: workspacesDir, agentId: "claude", callId: "c1",
    runtimeMode: "approval-required", planning: false, workflowOwned: false, exchange: null
  });
  const call = (threadId: string, name: string, args: Record<string, unknown>): Promise<CallToolResult> =>
    executeToolCall({ approvals: null }, { name, arguments: args }, { caller: chat(threadId), api, signal: new AbortController().signal });
  const text = async (threadId: string, name: string, args: Record<string, unknown>): Promise<string> => {
    const result = await call(threadId, name, args);
    const out = result.content.map((part) => (part.type === "text" ? part.text : "")).join("");
    assert.equal(result.isError, undefined, `${name}: ${out}`);
    return out;
  };
  const refusal = async (threadId: string, name: string, args: Record<string, unknown>): Promise<string> => {
    const result = await call(threadId, name, args);
    assert.equal(result.isError, true, `${name} succeeded`);
    return (result.structuredContent as { code: string }).code;
  };
  // The worker chat's two tool calls, through the executor like an in-chat call; the rendered text
  // is read back into the protocol the fake chat works with.
  const toolCalls = { next: 0, submit: 0, refused: 0 };
  const workerTools = {
    next: async (sessionId: string): Promise<KnowledgeWorkerNextResponse> => {
      toolCalls.next += 1;
      return parseWorkerText(await text(sessionId, "knowledge_worker_next_task", {}));
    },
    submit: async (sessionId: string, taskId: string, answer: string): Promise<KnowledgeWorkerSubmitResponse> => {
      toolCalls.submit += 1;
      const result = await call(sessionId, "knowledge_worker_submit", { taskId, answer });
      const out = result.content.map((part) => (part.type === "text" ? part.text : "")).join("");
      if (result.isError) {
        toolCalls.refused += 1;
        assert.equal((result.structuredContent as { code: string }).code, "KNOWLEDGE_INVALID", out);
        return { accepted: false, error: out };
      }
      assert.ok(out.startsWith("Accepted.\n"), out);
      return { accepted: true, next: parseWorkerText(out.slice("Accepted.\n".length)) };
    }
  };
  // The manifests the session-tools refresher builds for these chats from the service's read.
  const hostApi = new FakeDaemonApi()
    .on("GET", AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, { status: 200, body: { servers: [] } })
    .on("GET", "/api/sessions", () => ({
      status: 200,
      body: [...sessions.keys(), ...workers.sessions.map((w) => w.id)].map((id) => chatSummary({ id, ...(workerTab(id) ? { owner: workerTab(id)!.owner } : {}) }))
    }));
  const refresher = new SessionToolsRefresher({
    thread: () => ({ agentId: "claude", home: "system", projectPath: "" }),
    openThreads: () => [],
    catalog: () => catalogFor("chat"),
    knowledgeForSession: (id) => knowledge.knowledgeForSession(id),
    api: () => hostApi,
    pushToHost: async () => null
  });
  const toolsOf = async (threadId: string): Promise<string[]> => {
    const manifest = await refresher.manifest(threadId);
    assert.ok(manifest && manifest !== "unavailable");
    return manifest.tools;
  };
  const user = async (method: "GET" | "POST" | "PATCH" | "DELETE", url: string, payload?: unknown) => {
    const res = await app.inject({ method, url, ...(payload !== undefined ? { payload: payload as object } : {}) });
    return { status: res.statusCode, body: res.body ? (JSON.parse(res.body) as unknown) : null };
  };
  const linkingOf = (): KnowledgeLinkingService => {
    assert.ok(linking, "linking was built");
    return linking;
  };
  /** Resolves once `predicate` holds, re-checked on every linking status event (never a sleep). */
  const until = (predicate: () => boolean): Promise<void> =>
    new Promise((resolve) => {
      const check = (): void => {
        if (!predicate()) return;
        linkingOf().events.off("status", check);
        resolve();
      };
      linkingOf().events.on("status", check);
      check();
    });
  /** A refused tool call's code and text. */
  const refused = async (threadId: string, name: string, args: Record<string, unknown>): Promise<{ code: string; message: string }> => {
    const result = await call(threadId, name, args);
    assert.equal(result.isError, true, `${name} succeeded`);
    return { code: (result.structuredContent as { code: string }).code, message: result.content.map((part) => (part.type === "text" ? part.text : "")).join("") };
  };
  return { app, appdir, plugins, profiles, sessions, knowledge, embedders, clock, workers, toolCalls, text, refusal, refused, user, toolsOf, linkingOf, linkings, neutralPrompts, events, mykg, until, pushes: () => pushes };
}

/** Pass 2 answers: one concept per entry file, named after what the entry is about. */
const CONCEPTS: Record<string, { id: string; type: string; name: string }> = {
  "Ads learning phase": { id: "tactic-learningphase", type: "Tactic", name: "Learning phase budget cap" },
  "Alternatives pages": { id: "tactic-alternativespages", type: "Tactic", name: "Alternatives pages" },
  Screenshots: { id: "tactic-storescreenshots", type: "Tactic", name: "Outcome-first store screenshots" }
};

function answerFor(task: KnowledgeWorkerTask): string {
  const file = /^FILE (\S+)/m.exec(task.input)?.[1];
  if (task.step !== "pass2" || !file) return JSON.stringify({ concepts: [], properties: [] });
  const title = Object.keys(CONCEPTS).find((key) => task.input.includes(key));
  const concept = title ? CONCEPTS[title]! : { id: `topic-${file.slice(3, 15)}`, type: "Topic", name: file };
  return JSON.stringify({
    nodes: [{ id: concept.id, type: concept.type, confidence: 0.9, attributes: { name: { value: concept.name, confidence: 0.9 } }, source_files: [file] }],
    edges: []
  });
}

/** The worker tools' text, read back into the protocol (`renderWorkerNext`). */
function parseWorkerText(out: string): KnowledgeWorkerNextResponse {
  const done = /^No task \((run-finished|session-budget|run-cancelled)\)\./.exec(out);
  if (done) return { kind: "done", reason: done[1] as "run-finished" };
  const head = /^Task (\S+) · step (\S+) · answer ≤ (\d+) tokens · (\d+) more waiting/.exec(out);
  assert.ok(head, out);
  const same = /\nInstructions: the same as task (\S+)\.\n/.exec(out);
  const inputAt = out.indexOf("\n\nInput:\n");
  const replyAt = out.lastIndexOf("\n\nReply with knowledge_worker_submit");
  return {
    kind: "task",
    task: {
      taskId: head[1]!,
      step: head[2]!,
      instructions: same ? null : out.slice(out.indexOf("\nInstructions:\n") + "\nInstructions:\n".length, inputAt),
      sameInstructionsAs: same ? same[1]! : null,
      input: out.slice(inputAt + "\n\nInput:\n".length, replyAt),
      maxTokens: Number(head[3]),
      remaining: Number(head[4])
    }
  };
}

const savedIds = (out: string): string[] => [...out.matchAll(/(?:saved|already saved as) (ke_[a-z0-9]{12})/g)].map((match) => match[1]!);

test("knowledge tools end to end: save from Global and profile chats, visibility in search and get, relabel, delete, manifests, the plugin switch, and a linking run through the worker tools", async (t) => {
  const h = await harness(t);

  // --- collections, as the user makes them in the Knowledge tab ------------------------------
  const make = async (name: string, description: string) => {
    const res = await h.user("POST", knowledgeRoutes.collections, { name, description });
    assert.equal(res.status, 201, JSON.stringify(res.body));
    return res.body as KnowledgeCollectionView;
  };
  const seo = await make("SEO", "Ranking in search engines and AI answers.");
  const ads = await make("Ads", "Paid acquisition.");
  const saas = await make("SaaS", "Running a SaaS.");
  await h.knowledge.settled();
  assert.equal(h.pushes(), 3, "every new collection name pushes the chats' manifests");

  // --- chats: Global, an Ads-only profile, a profile without collections, a worker -----------
  const adsExpert = await h.profiles.create({ name: "Ads expert", settings: { knowledgeCollections: [ads.id] } });
  const plain = await h.profiles.create({ name: "Plain" });
  await h.knowledge.settled();
  assert.equal(h.pushes(), 4, "a profile that ticks collections pushes the manifests; one that ticks none does not");
  h.sessions.set("global", { profileId: null });
  h.sessions.set("ads-chat", { profileId: adsExpert.id });
  h.sessions.set("plain-chat", { profileId: plain.id });
  // A chat that says it is an indexer, but of no run in flight.
  h.sessions.set("worker", { owner: { kind: "knowledge-indexer", runId: "kr_000000000000" } });

  assert.deepEqual(await h.knowledge.knowledgeForSession("global"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["SEO", "Ads", "SaaS"] });
  assert.deepEqual(await h.knowledge.knowledgeForSession("ads-chat"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["Ads"] });
  assert.deepEqual(await h.knowledge.knowledgeForSession("plain-chat"), { enabled: true, worker: false, searchable: false, visibleCollectionNames: [] });
  assert.equal((await h.knowledge.knowledgeForSession("worker")).worker, true);

  // --- saving ----------------------------------------------------------------------------------
  const cloudflare = "Case study: Cloudflare got cited by AI answer engines after publishing original data and comparison tables.";
  const fromGlobal = await h.text("global", "knowledge_save", {
    entries: [{ body: cloudflare, title: "Cloudflare case study", author: "Kevin", handle: "@kev", kind: "case study", collections: ["SEO"] }]
  });
  assert.match(fromGlobal, /^Saved 1 entry; linking queued\./, "no runtime: linking is paused as not installed, reported as queued");
  const [cloudflareId] = savedIds(fromGlobal);
  assert.ok(cloudflareId);

  // A profile chat files by content: into SEO, which it cannot see, and into a collection it creates.
  const fromAds = await h.text("ads-chat", "knowledge_save", {
    entries: [
      { body: "Cap the daily budget while a campaign learns; raise spend after 50 conversions.", title: "Ads learning phase", collections: ["Ads"] },
      { body: "Alternatives pages: one page per competitor, [competitor] vs [you], with honest tables.", title: "Alternatives pages", collections: ["seo"] },
      { body: "App store screenshots: lead with the outcome, not the feature list.", title: "Screenshots", collections: ["Mobile apps"] }
    ],
    newCollections: [{ name: "Mobile apps", description: "Building and publishing mobile apps." }]
  });
  assert.match(fromAds, /Created collection "Mobile apps": tell the user\./);
  const [learningId, alternativesId, screenshotsId] = savedIds(fromAds);
  assert.ok(learningId && alternativesId && screenshotsId);
  await h.knowledge.settled();
  assert.equal(h.pushes(), 5, "a collection created by a save pushes the manifests too");

  // knowledge_collections lists every collection, for choosing where to save.
  const listed = await h.text("ads-chat", "knowledge_collections", {});
  for (const name of ["SEO (2)", "Ads (1)", "SaaS (0)", "Mobile apps (1)"]) assert.ok(listed.includes(`- ${name}`), listed);

  // --- visibility in search and get ------------------------------------------------------------
  const globalHits = await h.text("global", "knowledge_search", { query: "ranking in chatgpt" });
  assert.ok(globalHits.includes(cloudflareId!), `by meaning, not words: ${globalHits}`);
  const adsHits = await h.text("ads-chat", "knowledge_search", { query: "comparison tables competitor cloudflare budget" });
  assert.ok(adsHits.includes(learningId!), adsHits);
  assert.ok(!adsHits.includes(cloudflareId!) && !adsHits.includes(alternativesId!), `no SEO entry for the Ads chat: ${adsHits}`);
  assert.match(adsHits, /over Ads\)/);
  assert.equal(await h.refusal("ads-chat", "knowledge_get", { id: cloudflareId! }), "KNOWLEDGE_NOT_FOUND", "a hidden entry answers like an unknown one");
  assert.equal(await h.refusal("ads-chat", "knowledge_search", { query: "tables", collections: ["SEO"] }), "KNOWLEDGE_UNKNOWN_COLLECTION");
  const read = await h.text("ads-chat", "knowledge_get", { id: learningId! });
  assert.match(read, /cite: \[Ads learning phase\]\(orquester-knowledge:entry\/ke_/);
  assert.ok(read.endsWith("Cap the daily budget while a campaign learns; raise spend after 50 conversions."));
  // A chat whose profile ticks nothing, and a session the daemon does not know, see nothing.
  assert.match(await h.text("plain-chat", "knowledge_search", { query: "budget" }), /^No knowledge found \(over no collection\)/);
  assert.match(await h.text("stranger", "knowledge_search", { query: "budget" }), /^No knowledge found/);

  // --- relabelling never touches the myKG mirror -----------------------------------------------
  const mirror = join(knowledgeMykgInputDir(h.appdir), `${cloudflareId}.md`);
  const mirrorBefore = await readFile(mirror, "utf8");
  const mtimeBefore = (await stat(mirror)).mtimeMs;
  assert.match(mirrorBefore, /^Author: Kevin \(@kev\)/);
  assert.ok(!mirrorBefore.includes("SEO"), "collections are not in the mirror");
  // A duplicate save (same text) adds its collections to the entry that exists.
  const duplicate = await h.text("global", "knowledge_save", { entries: [{ body: cloudflare, collections: ["SEO", "SaaS"] }] });
  assert.match(duplicate, /already saved as ke_[a-z0-9]{12} \(not saved again; the collections it is in now\) · in SEO, SaaS/);
  assert.deepEqual(savedIds(duplicate), [cloudflareId]);
  // The user ticks Ads on it in the Knowledge tab.
  const patched = await h.user("PATCH", knowledgeRoutes.entry(cloudflareId!), { collections: [seo.id, saas.id, ads.id] });
  assert.equal(patched.status, 200, JSON.stringify(patched.body));
  assert.equal(await readFile(mirror, "utf8"), mirrorBefore);
  assert.equal((await stat(mirror)).mtimeMs, mtimeBefore, "the mirror file was not rewritten");
  // …and the Ads chat sees it on its next call.
  assert.ok((await h.text("ads-chat", "knowledge_search", { query: "cloudflare" })).includes(cloudflareId!));

  // --- a profile's collections change: the next call sees it, and manifests are pushed ----------
  const pushesBefore = h.pushes();
  await h.profiles.update(adsExpert.id, { revision: adsExpert.revision, settings: { knowledgeCollections: [ads.id, seo.id] } });
  await h.knowledge.settled();
  assert.equal(h.pushes(), pushesBefore + 1);
  assert.ok((await h.text("ads-chat", "knowledge_search", { query: "alternatives pages competitor" })).includes(alternativesId!));
  const views = (await h.user("GET", knowledgeRoutes.collections)).body as { collections: KnowledgeCollectionView[] };
  assert.deepEqual(views.collections.find((c) => c.id === seo.id)!.profiles, [{ id: adsExpert.id, name: "Ads expert" }], "the profile cache was refreshed by the event");
  // A profile edit that leaves its collections alone pushes nothing.
  const renamed = await h.profiles.update(plain.id, { revision: plain.revision, name: "Plain 2" });
  await h.knowledge.settled();
  assert.equal(renamed.name, "Plain 2");
  assert.equal(h.pushes(), pushesBefore + 1);

  // --- deletes -----------------------------------------------------------------------------------
  assert.equal((await h.user("DELETE", knowledgeRoutes.collection(saas.id))).status, 204);
  await h.knowledge.settled();
  assert.equal(h.pushes(), pushesBefore + 2, "a deleted collection pushes the manifests");
  assert.deepEqual((await h.knowledge.knowledgeForSession("global")).visibleCollectionNames, ["SEO", "Ads", "Mobile apps"]);
  assert.equal((await h.user("DELETE", knowledgeRoutes.entry(cloudflareId!))).status, 204);
  assert.ok(!(await h.text("global", "knowledge_search", { query: "cloudflare" })).includes(cloudflareId!));
  assert.equal(await h.refusal("global", "knowledge_get", { id: cloudflareId! }), "KNOWLEDGE_NOT_FOUND");
  await assert.rejects(stat(mirror), { code: "ENOENT" }, "the mirror file goes with the entry");

  // --- worker routes: only the indexing chats of the run in flight ------------------------------
  for (const who of ["worker", "global", "ads-chat"]) {
    assert.equal(await h.refusal(who, "knowledge_worker_next_task", {}), "KNOWLEDGE_NOT_A_WORKER", who);
    assert.equal(await h.refusal(who, "knowledge_worker_submit", { taskId: "t1", answer: "{}" }), "KNOWLEDGE_NOT_A_WORKER", who);
  }
  // The manifests: knowledge tools by what each chat sees; an indexer gets the two worker tools alone.
  const globalTools = await h.toolsOf("global");
  for (const name of ["knowledge_search", "knowledge_get", "knowledge_save", "knowledge_collections", "knowledge_insights"]) assert.ok(globalTools.includes(name), name);
  assert.ok(!globalTools.some((name) => KNOWLEDGE_WORKER_TOOLS.includes(name)));
  const plainTools = await h.toolsOf("plain-chat");
  assert.ok(plainTools.includes("knowledge_save") && !plainTools.includes("knowledge_search") && !plainTools.includes("knowledge_insights"), "a profile that ticks nothing can save, not search");
  assert.deepEqual(await h.toolsOf("worker"), [...KNOWLEDGE_WORKER_TOOLS]);

  // --- the plugin switch -----------------------------------------------------------------------
  const before = h.pushes();
  h.plugins.set(false);
  await h.knowledge.settled();
  assert.equal(h.pushes(), before + 1, "switching off pushes the manifests (the tools go)");
  assert.equal(h.embedders.released, 1, "the embedder is released");
  assert.equal(await h.refusal("global", "knowledge_search", { query: "budget" }), "KNOWLEDGE_DISABLED");
  assert.deepEqual(await h.knowledge.knowledgeForSession("global"), { enabled: false, worker: false, searchable: false, visibleCollectionNames: [] });
  assert.deepEqual(await h.toolsOf("worker"), [...KNOWLEDGE_WORKER_TOOLS], "an indexer keeps only its two tools with the plugin off too");
  assert.ok(!(await h.toolsOf("global")).some((name) => name.startsWith("knowledge_")));
  const off = (await h.user("GET", knowledgeRoutes.status)).body as KnowledgeStatus;
  assert.equal(off.enabled, false);
  assert.equal(off.linking.state === "paused" && off.linking.reason, "plugin-off");

  h.plugins.set(true);
  await h.knowledge.settled();
  assert.equal(h.pushes(), before + 2);
  assert.equal(h.embedders.made.length, 1, "the same knowledge base, not reopened");
  assert.ok((await h.text("ads-chat", "knowledge_search", { query: "budget campaign" })).includes(learningId!));
  const on = (await h.user("GET", knowledgeRoutes.status)).body as KnowledgeStatus;
  assert.equal(on.entries, 3);
  assert.equal(on.collections, 3);
  assert.equal(on.linking.state, "queued", "the saves wait for the debounce");

  // --- a linking run: fake myKG, answered through the worker tools --------------------------------
  const linking = h.linkingOf();
  await h.clock.advance(20_000);
  await h.until(() => linking.snapshot().recentRuns.some((run) => run.outcome !== "running"));
  const run = linking.snapshot().lastRun!;
  assert.equal(run.outcome, "ok", JSON.stringify(linking.snapshot()));
  assert.equal(run.mode, "full");
  assert.ok(h.workers.sessions.length >= 1);
  assert.ok(h.toolCalls.next >= 1 && h.toolCalls.submit >= 4, JSON.stringify(h.toolCalls));
  assert.equal(h.toolCalls.refused, h.workers.sessions.length, "each chat's invalid first answer was refused through the tool and redone");
  assert.ok(h.workers.sessions[0]!.seenInstructions.slice(1).some((instructions) => instructions === null), "instructions are sent once per step and chat");
  await h.knowledge.settled();
  const linked = (await h.user("GET", knowledgeRoutes.status)).body as KnowledgeStatus;
  assert.equal(linked.concepts, 3);
  assert.equal(linked.linking.state, "idle");
  // The concepts are searchable, scoped like their entries.
  const conceptHits = await h.text("ads-chat", "knowledge_search", { query: "learning phase budget cap" });
  assert.match(conceptHits, /concept tactic-learningphase "Learning phase budget cap" \(Tactic\)/, conceptHits);
  assert.match(conceptHits, new RegExp(`entries ${learningId}`));
  assert.doesNotMatch(await h.text("ads-chat", "knowledge_search", { query: "outcome-first store screenshots" }), /tactic-storescreenshots/, "a concept only a hidden entry supports is hidden");
  assert.match(await h.text("global", "knowledge_search", { query: "outcome-first store screenshots" }), /concept tactic-storescreenshots/);
  const concept = await h.text("ads-chat", "knowledge_get", { id: "tactic-learningphase" });
  assert.match(concept, /^concept tactic-learningphase "Learning phase budget cap" \(Tactic\)/);
  assert.ok(concept.includes(learningId!));
  const entry = await h.text("ads-chat", "knowledge_get", { id: learningId! });
  assert.match(entry, /Concepts: Learning phase budget cap \(Tactic\) \[tactic-learningphase\]/);
  assert.doesNotMatch(entry.split("\n")[1]!, /linking pending/, "the entry is linked");
  // The run's worker chats are refused once it is over.
  assert.equal(await h.refusal(h.workers.sessions[0]!.id, "knowledge_worker_next_task", {}), "KNOWLEDGE_NOT_A_WORKER");
});

test("knowledge_update and knowledge_delete end to end: edits by collection name, clearing a field, visibility, per-id delete outcomes, and who is advertised them", async (t) => {
  const h = await harness(t);
  const make = async (name: string) => {
    const res = await h.user("POST", knowledgeRoutes.collections, { name, description: `${name} notes.` });
    assert.equal(res.status, 201, JSON.stringify(res.body));
    return res.body as KnowledgeCollectionView;
  };
  await make("SEO");
  const ads = await make("Ads");
  const adsOnly = await h.profiles.create({ name: "Ads only", settings: { knowledgeCollections: [ads.id] } });
  const plain = await h.profiles.create({ name: "Plain" });
  await h.knowledge.settled();
  h.sessions.set("global", { profileId: null });
  h.sessions.set("ads-chat", { profileId: adsOnly.id });
  h.sessions.set("plain-chat", { profileId: plain.id });

  const saved = await h.text("global", "knowledge_save", {
    entries: [
      { body: "Playbook v1: boost proven posts with paid reach.", title: "Playbook v1", author: "Claude", handle: "claude", collections: ["SEO"] },
      { body: "Cap the daily budget while a campaign learns.", title: "Learning phase", collections: ["Ads"] },
      { body: "Search pages answer the question in the first 100 words.", title: "Answer first", collections: ["SEO"] }
    ]
  });
  const [playbookId, learningId, answerId] = savedIds(saved);
  assert.ok(playbookId && learningId && answerId, saved);

  // An edit in place: collections by name (any case), text, title; the next read shows it.
  const edited = await h.text("global", "knowledge_update", { id: playbookId, title: "Playbook v2", body: "Playbook v2: organic only.", collections: ["seo", "Ads"] });
  assert.match(edited, /^Updated title, body, collections\.\n/);
  assert.match(edited, /in SEO, Ads/);
  assert.match(edited, /cite: \[Playbook v2 · @claude\]\(orquester-knowledge:entry\/ke_/, "the citation carries the new title");
  const read = await h.text("ads-chat", "knowledge_get", { id: playbookId! });
  assert.ok(read.endsWith("Playbook v2: organic only."), read);
  assert.match(read, /Claude \(@claude\)/);
  assert.ok((await h.text("global", "knowledge_search", { query: "organic only playbook" })).includes(playbookId!), "the new text is searchable");
  // null clears a metadata field.
  await h.text("global", "knowledge_update", { id: playbookId, author: null, handle: null });
  assert.doesNotMatch((await h.text("global", "knowledge_get", { id: playbookId! })).split("\n")[1]!, /Claude|@claude/);
  assert.equal(await h.refusal("global", "knowledge_update", { id: playbookId, collections: ["Nope"] }), "KNOWLEDGE_UNKNOWN_COLLECTION");
  assert.equal(await h.refusal("global", "knowledge_update", { id: playbookId }), "INVALID_ARGUMENT");

  // A chat edits and deletes only what it can see: an SEO-only entry is unknown to the Ads chat.
  assert.equal(await h.refusal("ads-chat", "knowledge_update", { id: answerId, title: "x" }), "KNOWLEDGE_NOT_FOUND");
  assert.equal(await h.refusal("ads-chat", "knowledge_delete", { ids: [answerId] }), "KNOWLEDGE_NOT_FOUND");
  const mixed = await h.text("ads-chat", "knowledge_delete", { ids: [learningId, answerId, learningId] });
  assert.match(mixed, /^Deleted 1 entry; 1 not deleted\./);
  assert.ok(mixed.includes(`- deleted ${learningId} "Learning phase"`), mixed);
  assert.ok(mixed.includes(`- not deleted ${answerId}: No such entry.`), mixed);
  assert.equal(await h.refusal("global", "knowledge_get", { id: learningId! }), "KNOWLEDGE_NOT_FOUND");
  assert.ok((await h.text("global", "knowledge_get", { id: answerId! })).endsWith("Search pages answer the question in the first 100 words."), "the hidden entry is untouched");

  // Advertised with search and get: to a chat that sees a collection, not to one that sees none.
  const globalTools = await h.toolsOf("global");
  for (const name of ["knowledge_update", "knowledge_delete"]) assert.ok(globalTools.includes(name), name);
  const plainTools = await h.toolsOf("plain-chat");
  assert.ok(plainTools.includes("knowledge_save") && !plainTools.includes("knowledge_update") && !plainTools.includes("knowledge_delete"));
});

test("knowledge_merge end to end: a hidden id refuses the whole merge; the kept entry gets every collection, the rest leave search; who is advertised it", async (t) => {
  const h = await harness(t);
  const make = async (name: string) => {
    const res = await h.user("POST", knowledgeRoutes.collections, { name, description: `${name} notes.` });
    assert.equal(res.status, 201, JSON.stringify(res.body));
    return res.body as KnowledgeCollectionView;
  };
  const seo = await make("SEO");
  const ads = await make("Ads");
  const adsOnly = await h.profiles.create({ name: "Ads only", settings: { knowledgeCollections: [ads.id] } });
  const plain = await h.profiles.create({ name: "Plain" });
  await h.knowledge.settled();
  h.sessions.set("global", { profileId: null });
  h.sessions.set("ads-chat", { profileId: adsOnly.id });
  h.sessions.set("plain-chat", { profileId: plain.id });

  const first = savedIds(await h.text("global", "knowledge_save", { entries: [{ body: "Cap the daily budget while a campaign learns.", title: "Learning phase", collections: ["Ads"] }] }))[0];
  const second = savedIds(await h.text("global", "knowledge_save", { entries: [{ body: "Comparison pages win high-intent searches every time.", title: "Comparison pages", collections: ["SEO"] }] }))[0];
  assert.ok(first && second);

  // The Ads chat cannot see the SEO entry: the merge is refused and nothing changes.
  assert.equal(await h.refusal("ads-chat", "knowledge_merge", { ids: [first, second] }), "KNOWLEDGE_NOT_FOUND");
  assert.ok((await h.text("global", "knowledge_get", { id: second! })).endsWith("Comparison pages win high-intent searches every time."));
  const unchanged = await h.user("GET", knowledgeRoutes.entry(first!));
  assert.equal(unchanged.status, 200);
  assert.deepEqual((unchanged.body as KnowledgeEntryDetail).entry.collections, [ads.id]);

  // The whole-base chat merges: the kept entry gets both collections and the combined text.
  await h.text("global", "knowledge_merge", { ids: [second, first], keep: first, body: "Cap the budget while learning; comparison pages win high-intent searches." });
  const merged = await h.user("GET", knowledgeRoutes.entry(first!));
  assert.equal(merged.status, 200);
  assert.deepEqual((merged.body as KnowledgeEntryDetail).entry.collections, [ads.id, seo.id]);
  assert.equal(await h.refusal("global", "knowledge_get", { id: second! }), "KNOWLEDGE_NOT_FOUND");
  assert.ok(!(await h.text("global", "knowledge_search", { query: "comparison pages high-intent" })).includes(second!), "the deleted entry left search");
  assert.ok((await h.text("ads-chat", "knowledge_get", { id: first! })).endsWith("comparison pages win high-intent searches."), "still visible where it was");

  assert.ok((await h.toolsOf("global")).includes("knowledge_merge"));
  assert.ok(!(await h.toolsOf("plain-chat")).includes("knowledge_merge"));
});

test("several graphs end to end: a private graph exists only for the chats whose profile selects it, and nothing crosses between graphs", async (t) => {
  const h = await harness(t);
  const graphsOf = async (sessionId?: string): Promise<KnowledgeGraphsResponse> => {
    const res = await h.user("GET", `${knowledgeRoutes.graphs}${sessionId ? `?sessionId=${sessionId}` : ""}`);
    assert.equal(res.status, 200, JSON.stringify(res.body));
    return res.body as KnowledgeGraphsResponse;
  };
  const collection = async (name: string, graphId?: string): Promise<KnowledgeCollectionView> => {
    const res = await h.user("POST", withKnowledgeGraph(knowledgeRoutes.collections, graphId), { name, description: `${name} notes.` });
    assert.equal(res.status, 201, JSON.stringify(res.body));
    return res.body as KnowledgeCollectionView;
  };

  // --- the knowledge base as it always was is the default graph, open -------------------------
  const start = await graphsOf();
  assert.equal(start.graphs.length, 1);
  const main = start.graphs[0]!;
  assert.deepEqual({ id: main.id, name: main.name, root: main.root, globalChats: main.globalChats }, { id: KNOWLEDGE_ROOT_GRAPH_ID, name: "Main", root: true, globalChats: true });
  assert.equal(start.defaultGraphId, main.id);
  const seo = await collection("SEO");

  // --- a new graph is private -----------------------------------------------------------------
  const created = await h.user("POST", knowledgeRoutes.graphs, { name: "Legal", description: "Company legal documents.", subject: "Contracts and bylaws: parties, obligations, dates." });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  const legal = created.body as KnowledgeGraphView;
  assert.deepEqual({ root: legal.root, globalChats: legal.globalChats, entries: legal.entries }, { root: false, globalChats: false, entries: 0 });
  assert.equal((await h.user("POST", knowledgeRoutes.graphs, { name: "legal" })).status, 409, "graph names are unique");
  const contracts = await collection("Contracts", legal.id);
  await h.knowledge.settled();

  // --- chats: no profile, a profile that sees Legal whole, one that sees both, one of Main only ---
  const legalExpert = await h.profiles.create({ name: "Legal expert", settings: { knowledgeGraphs: [legal.id] } });
  const counsel = await h.profiles.create({ name: "Counsel", settings: { knowledgeGraphs: [legal.id], knowledgeCollections: [seo.id] } });
  const seoExpert = await h.profiles.create({ name: "SEO expert", settings: { knowledgeCollections: [seo.id] } });
  await h.knowledge.settled();
  h.sessions.set("global", { profileId: null });
  h.sessions.set("legal-chat", { profileId: legalExpert.id });
  h.sessions.set("counsel-chat", { profileId: counsel.id });
  h.sessions.set("seo-chat", { profileId: seoExpert.id });

  // A chat that searches one graph reads exactly as with the single knowledge base: no graph is named.
  assert.deepEqual(await h.knowledge.knowledgeForSession("global"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["SEO"] });
  assert.deepEqual(await h.knowledge.knowledgeForSession("legal-chat"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["Contracts"] });
  assert.deepEqual((await h.knowledge.knowledgeForSession("counsel-chat")).graphs, [
    { name: "Main", collections: ["SEO"] },
    { name: "Legal", collections: ["Contracts"] }
  ]);

  // --- saving: each chat's own graph, with no graph named ---------------------------------------
  const agreement = "The supplier shall deliver the service; either party pays a termination fee of 12,000 EUR when it ends the agreement early.";
  const [legalId] = savedIds(await h.text("legal-chat", "knowledge_save", { entries: [{ body: agreement, title: "Supplier agreement", kind: "contract", collections: ["Contracts"] }] }));
  const [mainId] = savedIds(
    await h.text("global", "knowledge_save", { entries: [{ body: "Alternatives pages: one page per competitor with honest comparison tables.", title: "Alternatives pages", collections: ["SEO"] }] })
  );
  assert.ok(legalId && mainId);
  // Each entry is in its own graph's directory, and only there.
  assert.deepEqual(await readdir(knowledgeEntriesDir(h.appdir)), [`${mainId}.md`]);
  assert.deepEqual(await readdir(knowledgeEntriesDir(h.appdir, knowledgeGraphDir(h.appdir, legal.id))), [`${legalId}.md`]);
  // The same text may be saved in two graphs: duplicates are per graph.
  const [copyId] = savedIds(await h.text("counsel-chat", "knowledge_save", { graph: "Main", entries: [{ body: agreement, title: "Supplier agreement", collections: ["SEO"] }] }));
  assert.ok(copyId && copyId !== legalId, "saved again in Main, not reported as a duplicate of Legal's");

  // --- a chat that does not see the private graph never learns it exists --------------------------
  for (const chat of ["global", "seo-chat", "stranger"]) {
    assert.deepEqual((await graphsOf(chat)).graphs.map((graph) => graph.name), ["Main"], chat);
    const hits = await h.text(chat, "knowledge_search", { query: "supplier termination fee agreement" });
    assert.ok(!hits.includes(legalId!), `${chat}: ${hits}`);
    assert.doesNotMatch(await h.text(chat, "knowledge_collections", {}), /Legal|Contracts/, chat);
    // By id, by graph name and by graph id: all answered exactly like something that does not exist.
    assert.equal(await h.refusal(chat, "knowledge_get", { id: legalId! }), "KNOWLEDGE_NOT_FOUND", chat);
    assert.equal(await h.refusal(chat, "knowledge_delete", { ids: [legalId!] }), "KNOWLEDGE_NOT_FOUND", chat);
    assert.equal(await h.refusal(chat, "knowledge_update", { id: legalId!, title: "Mine now" }), "KNOWLEDGE_NOT_FOUND", chat);
    const unknown = await h.refused(chat, "knowledge_search", { query: "supplier", graph: "No such graph" });
    for (const graph of ["Legal", legal.id]) assert.deepEqual(await h.refused(chat, "knowledge_search", { query: "supplier", graph }), unknown, `${chat} ${graph}`);
    assert.deepEqual(await h.refused(chat, "knowledge_save", { graph: "Legal", entries: [{ body: "x y z", title: "t", collections: ["Contracts"] }] }), { ...unknown }, chat);
    assert.equal(await h.refusal(chat, "knowledge_insights", { graph: "Legal" }), "KNOWLEDGE_NOT_FOUND", chat);
  }
  assert.equal(await h.refusal("legal-chat", "knowledge_get", { id: legalId! }).catch(() => "read"), "read", "…while the chat that sees it reads it");

  // --- the chat that sees Legal whole: searched with no graph named; Main is known for saving only ---
  const legalHits = await h.text("legal-chat", "knowledge_search", { query: "termination fee supplier" });
  assert.ok(legalHits.includes(legalId!) && !legalHits.includes(mainId!) && !legalHits.includes(copyId!), legalHits);
  const legalListed = await h.text("legal-chat", "knowledge_collections", {});
  assert.match(legalListed, /Graph "Main" \(save only: this chat does not search it\)/);
  assert.match(legalListed, /Graph "Legal": Company legal documents\.\n1 collection, 1 entries/);
  assert.equal(await h.refusal("legal-chat", "knowledge_get", { id: mainId! }), "KNOWLEDGE_NOT_FOUND", "an open graph's entry is still hidden from a chat that selects none of its collections");

  // --- a chat that searches two graphs names the one it means ------------------------------------
  const ambiguous = await h.refused("counsel-chat", "knowledge_search", { query: "termination fee" });
  assert.equal(ambiguous.code, "KNOWLEDGE_INVALID");
  assert.match(ambiguous.message, /Name the knowledge graph \(graph\): Main, Legal\./);
  const inLegal = await h.text("counsel-chat", "knowledge_search", { query: "termination fee supplier", graph: "legal" });
  assert.ok(inLegal.includes(legalId!) && !inLegal.includes(copyId!), inLegal);
  const inMain = await h.text("counsel-chat", "knowledge_search", { query: "termination fee supplier", graph: main.id });
  assert.ok(inMain.includes(copyId!) && !inMain.includes(legalId!), inMain);
  // An entry id names its graph: no `graph` needed to read, edit or delete it.
  assert.match(await h.text("counsel-chat", "knowledge_get", { id: legalId! }), /Supplier agreement/);
  assert.match(await h.text("counsel-chat", "knowledge_update", { id: legalId!, kind: "agreement" }), /agreement/);
  // An id no graph holds answers like one a hidden graph holds: never "name the graph".
  assert.equal(await h.refusal("counsel-chat", "knowledge_get", { id: "ke_zzzzzzzzzzzz" }), "KNOWLEDGE_NOT_FOUND");
  assert.deepEqual(await h.refused("global", "knowledge_get", { id: "ke_zzzzzzzzzzzz" }), await h.refused("global", "knowledge_get", { id: legalId! }));
  // Nothing crosses between graphs: no merge, no search by example.
  assert.equal(await h.refusal("counsel-chat", "knowledge_merge", { ids: [legalId!, copyId!] }), "KNOWLEDGE_NOT_FOUND");
  assert.notEqual((await h.refused("counsel-chat", "knowledge_search", { similarTo: [legalId!], graph: "Main" })).code, undefined);

  // --- the user's routes, per graph; an older client's (no graph) are the default graph's -----------
  const entriesOf = async (graphId?: string) => ((await h.user("GET", withKnowledgeGraph(knowledgeRoutes.entries, graphId))).body as KnowledgeEntriesResponse).entries.map((entry) => entry.id).sort();
  assert.deepEqual(await entriesOf(), [copyId, mainId].sort());
  assert.deepEqual(await entriesOf(legal.id), [legalId]);
  const legalStatus = (await h.user("GET", withKnowledgeGraph(knowledgeRoutes.status, legal.id))).body as KnowledgeStatus;
  assert.deepEqual({ graphId: legalStatus.graphId, entries: legalStatus.entries, collections: legalStatus.collections }, { graphId: legal.id, entries: 1, collections: 1 });
  const defaultStatus = (await h.user("GET", knowledgeRoutes.status)).body as KnowledgeStatus;
  assert.deepEqual({ graphId: defaultStatus.graphId, entries: defaultStatus.entries }, { graphId: main.id, entries: 2 });
  // Events: the default graph's as the events an older client knows, every other graph's as their own.
  await h.knowledge.settled();
  const changedOf = (type: string) => h.events.filter((event) => event.type === type).map((event) => (event.payload as KnowledgeChangedEvent).graphId);
  assert.ok(changedOf(KNOWLEDGE_CHANGED_EVENT).length > 0 && changedOf(KNOWLEDGE_CHANGED_EVENT).every((id) => id === main.id));
  assert.ok(changedOf(KNOWLEDGE_GRAPH_CHANGED_EVENT).length > 0 && changedOf(KNOWLEDGE_GRAPH_CHANGED_EVENT).every((id) => id === legal.id));
  const statusOf = (type: string) => h.events.filter((event) => event.type === type).map((event) => (event.payload as KnowledgeStatus).graphId);
  assert.ok(statusOf(KNOWLEDGE_STATUS_EVENT).every((id) => id === main.id) && statusOf(KNOWLEDGE_GRAPH_STATUS_EVENT).every((id) => id === legal.id));
  assert.ok(statusOf(KNOWLEDGE_GRAPH_STATUS_EVENT).length > 0);

  // --- the switch: opening Legal to chats without a profile takes effect on the next call -----------
  const pushes = h.pushes();
  assert.equal((await h.user("PATCH", knowledgeRoutes.graphItem(legal.id), { globalChats: true })).status, 200);
  assert.ok(h.pushes() > pushes, "the chats' manifests are pushed");
  assert.deepEqual((await graphsOf("global")).graphs.map((graph) => graph.name), ["Main", "Legal"]);
  assert.match(await h.text("global", "knowledge_search", { query: "termination fee supplier", graph: "Legal" }), new RegExp(legalId!));
  assert.equal((await h.user("PATCH", knowledgeRoutes.graphItem(legal.id), { globalChats: false })).status, 200);
  assert.equal(await h.refusal("global", "knowledge_search", { query: "termination fee", graph: "Legal" }), "KNOWLEDGE_NOT_FOUND");

  // --- deleting a graph removes that graph only -----------------------------------------------------
  assert.equal((await h.user("DELETE", knowledgeRoutes.graphItem(legal.id))).status, 204);
  assert.equal(await stat(knowledgeGraphDir(h.appdir, legal.id)).then(() => true, () => false), false);
  assert.deepEqual((await graphsOf()).graphs.map((graph) => graph.name), ["Main"]);
  assert.deepEqual(await entriesOf(), [copyId, mainId].sort(), "the other graph is untouched");
  assert.ok((await readdir(knowledgeGraphPluginDir(h.appdir))).includes("entries"));
  assert.equal(await h.refusal("counsel-chat", "knowledge_get", { id: legalId! }), "KNOWLEDGE_NOT_FOUND");
  // The profile's stale selection is ignored: one graph left, so no graph need be named.
  assert.match(await h.text("counsel-chat", "knowledge_search", { query: "alternatives pages competitor" }), new RegExp(mainId!));
  const last = await h.user("DELETE", knowledgeRoutes.graphItem(main.id));
  assert.equal(last.status, 400, "the last graph cannot be deleted");
  assert.equal((await h.user("PATCH", knowledgeRoutes.graphItem(legal.id), { name: "Gone" })).status, 404);
});

test("one graph links at a time: a second graph's run waits behind the first, says so, and runs when it is done", async (t) => {
  const h = await harness(t);
  const legal = (await h.user("POST", knowledgeRoutes.graphs, { name: "Legal", globalChats: true })).body as KnowledgeGraphView;
  for (const graphId of [KNOWLEDGE_ROOT_GRAPH_ID, legal.id]) {
    assert.equal((await h.user("POST", withKnowledgeGraph(knowledgeRoutes.collections, graphId), { name: "Notes", description: "Notes." })).status, 201);
  }
  h.sessions.set("global", { profileId: null });
  await h.text("global", "knowledge_save", { graph: "Main", entries: [{ body: "Alternatives pages: one page per competitor.", title: "Alternatives pages", collections: ["Notes"] }] });
  await h.text("global", "knowledge_save", { graph: "Legal", entries: [{ body: "The supplier shall deliver the service.", title: "Supplier agreement", collections: ["Notes"] }] });
  const mainLinking = h.linkings.get(KNOWLEDGE_ROOT_GRAPH_ID)!;
  const legalLinking = h.linkings.get(legal.id)!;
  assert.ok(mainLinking && legalLinking && mainLinking !== legalLinking, "each graph has its own linking");

  // Both debounces end at the same moment.
  const finished = (linking: KnowledgeLinkingService): boolean => linking.snapshot().recentRuns.some((run) => run.outcome !== "running");
  const bothDone = new Promise<void>((resolve) => {
    const check = (): void => {
      if (!finished(mainLinking) || !finished(legalLinking)) return;
      mainLinking.events.off("status", check);
      legalLinking.events.off("status", check);
      resolve();
    };
    mainLinking.events.on("status", check);
    legalLinking.events.on("status", check);
  });
  await h.clock.advance(20_000);
  await bothDone;

  assert.equal(mainLinking.snapshot().lastRun?.outcome, "ok", JSON.stringify(mainLinking.snapshot()));
  assert.equal(legalLinking.snapshot().lastRun?.outcome, "ok", JSON.stringify(legalLinking.snapshot()));
  assert.equal(h.mykg.most, 1, "two graphs never ran myKG at the same time");
  // Their worker chats belonged to different runs, one after the other.
  const runs = [...new Set(h.workers.sessions.map((session) => session.runId))];
  assert.equal(runs.length, 2);
  // While it waited, the second graph's status named the graph it waited behind.
  await h.knowledge.settled();
  const waited = h.events
    .filter((event) => event.type === KNOWLEDGE_STATUS_EVENT || event.type === KNOWLEDGE_GRAPH_STATUS_EVENT)
    .map((event) => event.payload as KnowledgeStatus)
    .filter((status) => status.linking.state === "queued" && status.linking.behind !== undefined);
  assert.ok(waited.length > 0, "a waiting graph says which graph it waits behind");
  for (const status of waited) assert.notEqual(status.linking.state === "queued" && status.linking.behind?.graphId, status.graphId);
  // Each graph has its own concepts.
  const statusOf = async (graphId: string) => (await h.user("GET", withKnowledgeGraph(knowledgeRoutes.status, graphId))).body as KnowledgeStatus;
  assert.equal((await statusOf(KNOWLEDGE_ROOT_GRAPH_ID)).concepts, 1);
  assert.equal((await statusOf(legal.id)).concepts, 1);
});

/** A zip's files as text, read from memory. */
async function unzipped(data: Buffer): Promise<Map<string, string>> {
  const zip = await yauzl.fromBufferPromise(data, { lazyEntries: true });
  const files = new Map<string, string>();
  for await (const entry of zip.eachEntry()) {
    const chunks: Buffer[] = [];
    for await (const chunk of await zip.openReadStreamPromise(entry)) chunks.push(chunk as Buffer);
    files.set(entry.fileName, Buffer.concat(chunks).toString("utf8"));
  }
  return files;
}

test("a graph file end to end: exported on one server, it imports on another as a new private graph that answers at once, links nothing again, and links only what is saved after", async (t) => {
  type Server = Awaited<ReturnType<typeof harness>>;
  const exportOf = async (server: Server, graphId: string): Promise<{ name: string; data: Buffer }> => {
    const res = await server.app.inject({ method: "GET", url: knowledgeRoutes.graphExport(graphId) });
    assert.equal(res.statusCode, 200, res.body.slice(0, 300));
    assert.equal(res.headers["content-type"], "application/zip");
    return { name: /filename="([^"]+)"/.exec(String(res.headers["content-disposition"]))![1]!, data: res.rawPayload };
  };
  const importInto = async (server: Server, data: Buffer, contentType = "application/octet-stream") => {
    const res = await server.app.inject({ method: "POST", url: knowledgeRoutes.graphImport, headers: { "content-type": contentType }, payload: data });
    return { status: res.statusCode, body: JSON.parse(res.body) as unknown };
  };
  const graphNames = async (server: Server): Promise<string[]> => ((await server.user("GET", knowledgeRoutes.graphs)).body as KnowledgeGraphsResponse).graphs.map((graph) => graph.name);
  const scratch = async (server: Server): Promise<string[]> => (await readdir(knowledgeGraphsDir(server.appdir))).filter((name) => name.startsWith("."));
  const statusOf = async (server: Server, graphId: string) => (await server.user("GET", withKnowledgeGraph(knowledgeRoutes.status, graphId))).body as KnowledgeStatus;
  const finished = (linking: KnowledgeLinkingService, runs: number) => (): boolean => linking.snapshot().recentRuns.filter((run) => run.outcome !== "running").length >= runs;
  const linked = (linking: KnowledgeLinkingService, runs: number): Promise<void> =>
    new Promise((resolve) => {
      const check = (): void => {
        if (!finished(linking, runs)()) return;
        linking.events.off("status", check);
        resolve();
      };
      linking.events.on("status", check);
      check();
    });

  // --- the source server: "Main" linked, "Legal" (its own subject) saved and not linked yet ---------
  const a = await harness(t);
  const legalA = (await a.user("POST", knowledgeRoutes.graphs, { name: "Legal", description: "Company legal documents.", subject: "Contracts: parties, obligations, dates." })).body as KnowledgeGraphView;
  const notesA: Record<string, KnowledgeCollectionView> = {};
  for (const graphId of [KNOWLEDGE_ROOT_GRAPH_ID, legalA.id]) {
    const made = await a.user("POST", withKnowledgeGraph(knowledgeRoutes.collections, graphId), { name: "Notes", description: "Notes." });
    assert.equal(made.status, 201);
    notesA[graphId] = made.body as KnowledgeCollectionView;
  }
  const author = await a.profiles.create({ name: "Author", settings: { knowledgeGraphs: [KNOWLEDGE_ROOT_GRAPH_ID, legalA.id] } });
  a.sessions.set("chat-7f3a2c", { profileId: author.id });
  const mainIds = savedIds(
    await a.text("chat-7f3a2c", "knowledge_save", {
      graph: "Main",
      entries: [
        { body: "Alternatives pages: one page per competitor with honest comparison tables.", title: "Alternatives pages", collections: ["Notes"] },
        { body: "Screenshots: lead with the outcome, not the feature list.", title: "Screenshots", collections: ["Notes"] }
      ]
    })
  );
  const [legalEntry] = savedIds(await a.text("chat-7f3a2c", "knowledge_save", { graph: "Legal", entries: [{ body: "The supplier shall deliver the service.", title: "Supplier agreement", collections: ["Notes"] }] }));
  assert.ok(mainIds.length === 2 && legalEntry);
  // Saved and not linked yet: it exports as its documents, to be linked where it lands.
  const legalFile = await exportOf(a, legalA.id);
  assert.equal(legalFile.name, "Legal.orquester-graph.zip");
  const mainLinkingA = a.linkings.get(KNOWLEDGE_ROOT_GRAPH_ID)!;
  await a.clock.advance(20_000);
  await Promise.all([linked(mainLinkingA, 1), linked(a.linkings.get(legalA.id)!, 1)]);
  assert.equal(mainLinkingA.snapshot().lastRun?.outcome, "ok", JSON.stringify(mainLinkingA.snapshot()));
  // Its entries are then linked once more with their neighbours as context (phase 2): the graph is settled after that.
  await a.clock.advance(20_000);
  await linked(mainLinkingA, 2);
  assert.deepEqual({ outcome: mainLinkingA.snapshot().lastRun?.outcome, relink: mainLinkingA.snapshot().relink }, { outcome: "ok", relink: null }, JSON.stringify(mainLinkingA.snapshot()));
  await a.knowledge.settled();
  const sourceStatus = await statusOf(a, KNOWLEDGE_ROOT_GRAPH_ID);
  assert.equal(sourceStatus.concepts, 2);
  const sourceSession = JSON.parse(await readFile(knowledgeStatePath(a.appdir), "utf8")).session as string;

  const mainFile = await exportOf(a, KNOWLEDGE_ROOT_GRAPH_ID);
  assert.equal(mainFile.name, "Main.orquester-graph.zip");
  assert.deepEqual(await scratch(a), [], "the export left nothing on the server");
  // Nothing of the source server is in the file: not its directory, not the chat that saved, not its runs.
  const zipped = await unzipped(mainFile.data);
  for (const [name, content] of zipped) {
    assert.ok(!content.includes(a.appdir), `${name} names the server's directory`);
    assert.ok(!content.includes("chat-7f3a2c"), `${name} names the saving chat`);
  }
  assert.ok(zipped.has(`mykg/mykg_sessions/${sourceSession}/output/nodes.jsonl`));
  assert.ok(![...zipped.keys()].some((name) => /raw_input_folder|working_directory|run\.log|graph\.json|^index\/|^mykg\/input\//.test(name)), [...zipped.keys()].join(" "));
  // Exporting changed nothing: the graph still answers, and its next save still links as an update.
  assert.deepEqual(await statusOf(a, KNOWLEDGE_ROOT_GRAPH_ID), sourceStatus);

  // --- the receiving server -------------------------------------------------------------------------
  const b = await harness(t);
  // A profile here already ticks the collection's id as the source server knows it (the same graph
  // was imported before and deleted, or the profile itself came from the source server).
  const stale = await b.profiles.create({ name: "Stale", settings: { knowledgeCollections: [notesA[KNOWLEDGE_ROOT_GRAPH_ID]!.id] } });
  b.sessions.set("stale-chat", { profileId: stale.id });
  const done = await importInto(b, mainFile.data);
  assert.equal(done.status, 201, JSON.stringify(done.body));
  const { graph: imported, imported: brought } = done.body as ImportKnowledgeGraphResponse;
  assert.deepEqual(
    { name: imported.name, root: imported.root, globalChats: imported.globalChats, prompts: imported.prompts, subject: imported.subject, profiles: imported.profiles, error: imported.error },
    { name: "Main (2)", root: false, globalChats: false, prompts: "original", subject: "", profiles: [], error: null }
  );
  assert.notEqual(imported.id, KNOWLEDGE_ROOT_GRAPH_ID);
  assert.deepEqual(brought, { entries: 2, collections: 1, concepts: 2 });
  assert.deepEqual(await graphNames(b), ["Main", "Main (2)"]);
  assert.deepEqual(await scratch(b), [], "the upload and the unpacked file are gone");
  assert.ok(b.events.some((event) => event.type === "knowledge.graphs"), "open clients are told there is a new graph");
  // It keeps the prompts it was built with, though it is not this server's root graph.
  assert.equal(b.neutralPrompts.get(imported.id), false);
  // It answers at once, concepts included.
  const status = await statusOf(b, imported.id);
  assert.deepEqual({ entries: status.entries, collections: status.collections, concepts: status.concepts }, { entries: 2, collections: 1, concepts: 2 });
  const entries = ((await b.user("GET", withKnowledgeGraph(knowledgeRoutes.entries, imported.id))).body as KnowledgeEntriesResponse).entries;
  assert.deepEqual(entries.map((entry) => entry.id).sort(), [...mainIds].sort());
  assert.ok(entries.every((entry) => entry.linkState === "linked" && entry.savedFrom.by === "agent" && entry.savedFrom.sessionId === undefined));
  // No chat sees it until its owner says who does.
  b.sessions.set("global", { profileId: null });
  await b.knowledge.settled();
  for (const chat of ["global", "stale-chat"]) {
    assert.equal(await b.refusal(chat, "knowledge_get", { id: mainIds[0]! }), "KNOWLEDGE_NOT_FOUND", chat);
    assert.equal(await b.refusal(chat, "knowledge_search", { query: "screenshots", graph: "Main (2)" }), "KNOWLEDGE_NOT_FOUND", chat);
  }
  // …not even the profile that ticked its collection where it came from: here it has a new id.
  const collectionsB = ((await b.user("GET", withKnowledgeGraph(knowledgeRoutes.collections, imported.id))).body as { collections: KnowledgeCollectionView[] }).collections;
  assert.deepEqual(collectionsB.map((collection) => [collection.name, collection.entryCount, collection.id === notesA[KNOWLEDGE_ROOT_GRAPH_ID]!.id]), [["Notes", 2, false]]);
  const partner = await b.profiles.create({ name: "Partner", settings: { knowledgeGraphs: [imported.id] } });
  b.sessions.set("partner-chat", { profileId: partner.id });
  await b.knowledge.settled();
  const hits = await b.text("partner-chat", "knowledge_search", { query: "outcome-first store screenshots" });
  assert.match(hits, /concept tactic-storescreenshots "Outcome-first store screenshots" \(Tactic\)/, hits);

  const linkingB = b.linkings.get(imported.id)!;
  assert.deepEqual({ runs: linkingB.snapshot().recentRuns, tokens: linkingB.snapshot().tokens.total }, { runs: [], tokens: { in: 0, out: 0 } }, "the source server's runs and token count did not travel");
  // However long it sits, nothing of it is linked again; a document saved after the import is linked
  // on top. So the first and only myKG run it ever has here updates the same session, for that document alone.
  await b.clock.advance(5 * 60_000);
  await b.text("partner-chat", "knowledge_save", { entries: [{ body: "Ads learning phase: cap the budget until the campaign exits learning.", title: "Ads learning phase", collections: ["Notes"] }] });
  await b.clock.advance(20_000);
  await linked(linkingB, 1);
  const run = linkingB.snapshot().lastRun!;
  assert.deepEqual({ outcome: run.outcome, mode: run.mode, tasks: run.tasks, entries: run.entries }, { outcome: "ok", mode: "update", tasks: 1, entries: 1 }, JSON.stringify(linkingB.snapshot()));
  assert.equal(linkingB.snapshot().recentRuns.length, 1);
  const importedDir = knowledgeGraphDir(b.appdir, imported.id);
  const invocations = (await readFile(join(knowledgeMykgDir(b.appdir, importedDir), "fake-mykg.log"), "utf8")).trim().split("\n").map((line) => (JSON.parse(line) as { argv: string[] }).argv);
  assert.deepEqual(invocations, [["extract-graph", knowledgeMykgInputDir(b.appdir, importedDir), "--session", sourceSession, "--update"]]);
  await b.knowledge.settled();
  assert.equal((await statusOf(b, imported.id)).concepts, 3);
  assert.match(await b.text("partner-chat", "knowledge_search", { query: "learning phase budget cap" }), /concept tactic-learningphase/);

  // --- a graph file is imported once ----------------------------------------------------------------
  const again = await importInto(b, mainFile.data);
  assert.equal(again.status, 409);
  assert.deepEqual({ code: (again.body as { code: string }).code, names: /"Main \(2\)"/.test((again.body as { message: string }).message) }, { code: "KNOWLEDGE_GRAPH_EXISTS", names: true });
  const atHome = await importInto(a, mainFile.data);
  assert.equal(atHome.status, 409, "nor on the server it came from, while the graph is there");
  assert.match((atHome.body as { message: string }).message, /"Main"/);

  // --- what is no graph file is refused, and a refusal leaves everything as it was ------------------
  const garbage = await importInto(b, Buffer.from("these are my notes"));
  assert.deepEqual({ status: garbage.status, code: (garbage.body as { code: string }).code }, { status: 400, code: "KNOWLEDGE_INVALID" });
  assert.equal((await importInto(b, mainFile.data, "application/json")).status, 415);
  assert.deepEqual(await graphNames(b), ["Main", "Main (2)"]);
  assert.deepEqual(await scratch(b), []);
  assert.deepEqual(await scratch(a), []);
  assert.equal((await statusOf(b, imported.id)).concepts, 3, "the graph already there is untouched");

  // --- a graph that was never linked: its documents arrive, with its subject, and are linked here ---
  const legal = await importInto(b, legalFile.data);
  assert.equal(legal.status, 201, JSON.stringify(legal.body));
  const { graph: legalB, imported: legalBrought } = legal.body as ImportKnowledgeGraphResponse;
  assert.deepEqual(
    { name: legalB.name, description: legalB.description, subject: legalB.subject, prompts: legalB.prompts, globalChats: legalB.globalChats },
    { name: "Legal", description: "Company legal documents.", subject: "Contracts: parties, obligations, dates.", prompts: "neutral", globalChats: false }
  );
  assert.deepEqual(legalBrought, { entries: 1, collections: 1, concepts: 0 });
  assert.equal(b.neutralPrompts.get(legalB.id), true);
  const legalLinking = b.linkings.get(legalB.id)!;
  await b.clock.advance(3 * 60_000);
  await linked(legalLinking, 1);
  assert.deepEqual({ outcome: legalLinking.snapshot().lastRun?.outcome, mode: legalLinking.snapshot().lastRun?.mode }, { outcome: "ok", mode: "full" });
  await b.knowledge.settled();
  assert.equal((await statusOf(b, legalB.id)).concepts, 1);
  // Meanwhile the first imported graph linked its new document once more with its neighbours as
  // context, as any graph does: that document alone, never the ones that arrived linked.
  await linked(linkingB, 2);
  const relinked = linkingB.snapshot().lastRun!;
  assert.deepEqual({ outcome: relinked.outcome, mode: relinked.mode, entries: relinked.entries }, { outcome: "ok", mode: "update", entries: 1 }, JSON.stringify(linkingB.snapshot()));
});

test("updating a copy from a newer graph file end to end: the preview says what changed on each side, keep-own updates it and links only its own documents, mirror makes it the file", async (t) => {
  type Server = Awaited<ReturnType<typeof harness>>;
  const exportOf = async (server: Server, graphId: string): Promise<Buffer> => {
    const res = await server.app.inject({ method: "GET", url: knowledgeRoutes.graphExport(graphId) });
    assert.equal(res.statusCode, 200, res.body.slice(0, 300));
    return res.rawPayload;
  };
  const importInto = async (server: Server, data: Buffer, offerUpdate: boolean) => {
    const res = await server.app.inject({ method: "POST", url: `${knowledgeRoutes.graphImport}${offerUpdate ? "?offerUpdate=1" : ""}`, headers: { "content-type": "application/octet-stream" }, payload: data });
    return { status: res.statusCode, body: JSON.parse(res.body) as unknown };
  };
  const finished = (linking: KnowledgeLinkingService, runs: number) => (): boolean => linking.snapshot().recentRuns.filter((run) => run.outcome !== "running").length >= runs;
  const linked = (linking: KnowledgeLinkingService, runs: number): Promise<void> =>
    new Promise((resolve) => {
      const check = (): void => {
        if (!finished(linking, runs)()) return;
        linking.events.off("status", check);
        resolve();
      };
      linking.events.on("status", check);
      check();
    });
  /** Every run of a graph's linking is over (the saves' run, and the re-link with context that follows it). */
  const settle = async (server: Server, linking: KnowledgeLinkingService): Promise<void> => {
    for (let i = 0; i < 6; i += 1) {
      await server.knowledge.settled();
      if (linking.status().state === "idle") return;
      const done = linking.snapshot().recentRuns.filter((run) => run.outcome !== "running").length;
      // The debounce ends; wait for the run it starts to be over (or for nothing to be left to run).
      const over = new Promise<void>((resolve) => {
        const check = (): void => {
          const now = linking.snapshot().recentRuns.filter((run) => run.outcome !== "running").length;
          if (now <= done && linking.status().state !== "idle") return;
          linking.events.off("status", check);
          resolve();
        };
        linking.events.on("status", check);
      });
      await server.clock.advance(20_000);
      await over;
    }
    assert.fail(`linking did not settle: ${JSON.stringify(linking.snapshot().linking)}`);
  };
  const entriesOf = async (server: Server, graphId: string) =>
    ((await server.user("GET", `${withKnowledgeGraph(knowledgeRoutes.entries, graphId)}&limit=200`)).body as KnowledgeEntriesResponse).entries;
  const byTitle = (entries: { title: string }[]): string[] => entries.map((entry) => entry.title).sort();
  const collectionsOf = async (server: Server, graphId: string) =>
    ((await server.user("GET", withKnowledgeGraph(knowledgeRoutes.collections, graphId))).body as { collections: KnowledgeCollectionView[] }).collections;
  const mykgRuns = async (server: Server, graphId: string): Promise<string[][]> => {
    const log = join(knowledgeMykgDir(server.appdir, knowledgeGraphDir(server.appdir, graphId)), "fake-mykg.log");
    return (await readFile(log, "utf8").catch(() => ""))
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((line) => (JSON.parse(line) as { argv: string[] }).argv);
  };

  // --- the source: "Main", linked, exported -----------------------------------------------------
  const a = await harness(t);
  const notes = (await a.user("POST", knowledgeRoutes.collections, { name: "Notes", description: "Notes." })).body as KnowledgeCollectionView;
  a.sessions.set("author", { profileId: null });
  const [pricing, onboarding, cold] = savedIds(
    await a.text("author", "knowledge_save", {
      entries: [
        { body: "Annual plans should be 20% cheaper than monthly.\n\nShow prices per month.", title: "Pricing page teardown", collections: ["Notes"] },
        { body: "Onboarding checklist: three steps, one of them optional.", title: "Onboarding checklist", collections: ["Notes"] },
        { body: "Cold email templates: short, one question, no links.", title: "Cold email templates", collections: ["Notes"] }
      ]
    })
  );
  assert.ok(pricing && onboarding && cold);
  const mainA = a.linkings.get(KNOWLEDGE_ROOT_GRAPH_ID)!;
  await settle(a, mainA);
  const first = await exportOf(a, KNOWLEDGE_ROOT_GRAPH_ID);

  // --- the partner imports it, and works in the copy ---------------------------------------------
  const b = await harness(t);
  const imported = await importInto(b, first, true);
  assert.equal(imported.status, 201, JSON.stringify(imported.body));
  const copy = (imported.body as ImportKnowledgeGraphResponse).graph;
  const copyNotes = (await collectionsOf(b, copy.id)).find((collection) => collection.name === "Notes")!;
  // An Agent Profile that selects the copy's "Notes", and one that sees the whole copy.
  const notesFan = await b.profiles.create({ name: "Notes fan", settings: { knowledgeCollections: [copyNotes.id] } });
  const partner = await b.profiles.create({ name: "Partner", settings: { knowledgeGraphs: [copy.id] } });
  b.sessions.set("notes-chat", { profileId: notesFan.id });
  b.sessions.set("partner-chat", { profileId: partner.id });
  const mine = (await b.user("POST", withKnowledgeGraph(knowledgeRoutes.collections, copy.id), { name: "Mine", description: "The partner's." })).body as KnowledgeCollectionView;
  const [own] = savedIds(await b.text("partner-chat", "knowledge_save", { entries: [{ body: "Call notes: the agency wants a revenue share.", title: "Agency call", collections: ["Mine"] }] }));
  assert.ok(own);
  // The partner files the source's pricing teardown into their own collection, edits the onboarding checklist, deletes the cold emails.
  assert.equal((await b.user("PATCH", withKnowledgeGraph(knowledgeRoutes.entry(pricing!), copy.id), { collections: [copyNotes.id, mine.id] })).status, 200);
  assert.equal((await b.user("PATCH", withKnowledgeGraph(knowledgeRoutes.entry(onboarding!), copy.id), { title: "Onboarding checklist (ours)" })).status, 200);
  assert.equal((await b.user("DELETE", withKnowledgeGraph(knowledgeRoutes.entry(cold!), copy.id))).status, 204);
  const copyLinking = b.linkings.get(copy.id)!;
  await settle(b, copyLinking);

  // --- the source works on: one edit, one new document in a new collection, a rename -------------
  assert.equal((await a.user("PATCH", knowledgeRoutes.entry(pricing!), { body: "Annual plans convert best at two months free.\n\nShow prices per month." })).status, 200);
  const ops = (await a.user("POST", knowledgeRoutes.collections, { name: "Ops", description: "Operations." })).body as KnowledgeCollectionView;
  const [paywall] = savedIds(await a.text("author", "knowledge_save", { entries: [{ body: "Paywall after onboarding beats a day-3 paywall.", title: "Paywall placement test", collections: ["Ops"] }] }));
  assert.ok(paywall && ops);
  assert.equal((await a.user("PATCH", knowledgeRoutes.collection(notes.id), { name: "Notes & ideas" })).status, 200);
  await settle(a, mainA);
  const second = await exportOf(a, KNOWLEDGE_ROOT_GRAPH_ID);

  // An older client is refused as before; one that can show an update gets the preview.
  assert.equal((await importInto(b, second, false)).status, 409);
  const offered = await importInto(b, second, true);
  assert.equal(offered.status, 200, JSON.stringify(offered.body));
  const preview = (offered.body as KnowledgeGraphUpdateOffer).update;
  assert.equal(preview.graph.id, copy.id);
  assert.deepEqual({ exact: preview.exact, older: preview.older, nothing: preview.nothingToUpdate }, { exact: true, older: false, nothing: false });
  assert.deepEqual(preview.fileChanges.added.items.map((doc) => doc.title), ["Paywall placement test"]);
  assert.deepEqual(preview.fileChanges.updated.items.map((doc) => [doc.title, doc.changedIn, doc.fields.includes("body")]), [["Pricing page teardown", "file", true]]);
  const diff = preview.fileChanges.updated.items[0]!.body!;
  assert.deepEqual(diff.parts.filter((part) => part.kind !== "same"), [
    { kind: "removed", text: "Annual plans should be 20% cheaper than monthly." },
    { kind: "added", text: "Annual plans convert best at two months free." }
  ]);
  assert.deepEqual(preview.fileChanges.removed.count, 0);
  assert.deepEqual(preview.fileChanges.collections.added.map((collection) => collection.name), ["Ops"]);
  assert.deepEqual(preview.fileChanges.collections.renamed.map((collection) => [collection.name, collection.nameHere, collection.id]), [["Notes & ideas", "Notes", copyNotes.id]]);
  assert.deepEqual(preview.localChanges.own.items.map((doc) => doc.title), ["Agency call"]);
  assert.deepEqual(preview.localChanges.edited.items.map((doc) => [doc.id, doc.changedIn, doc.titleHere]), [[onboarding, "here", "Onboarding checklist (ours)"]]);
  assert.deepEqual(preview.localChanges.deleted.items.map((doc) => doc.title), ["Cold email templates"]);
  assert.deepEqual(preview.localChanges.collections.map((collection) => collection.name), ["Mine"]);
  assert.deepEqual(preview.outcomes["keep-own"].entries, { before: 3, after: 5 });
  assert.deepEqual(preview.outcomes.mirror.entries, { before: 3, after: 4 });
  assert.equal(preview.outcomes["keep-own"].linking.entries, 1);
  assert.deepEqual(preview.outcomes.mirror.linking, { entries: 0, tasks: 0 });
  assert.deepEqual(preview.outcomes.mirror.collectionsRemoved.map((collection) => collection.name), ["Mine"]);
  // Nothing has changed yet.
  assert.deepEqual(byTitle(await entriesOf(b, copy.id)), ["Agency call", "Onboarding checklist (ours)", "Pricing page teardown"]);

  // A save in the copy makes the preview stale.
  const [late] = savedIds(await b.text("partner-chat", "knowledge_save", { entries: [{ body: "A late note saved while the preview was open.", title: "Late note", collections: ["Mine"] }] }));
  const stale = await b.user("POST", knowledgeRoutes.graphUpdate(copy.id), { previewId: preview.previewId, mode: "keep-own" });
  assert.deepEqual({ status: stale.status, code: (stale.body as { code: string }).code }, { status: 409, code: "KNOWLEDGE_INVALID" });
  assert.equal((await b.user("DELETE", withKnowledgeGraph(knowledgeRoutes.entry(late!), copy.id))).status, 204);
  await settle(b, copyLinking);

  // --- keep-own ----------------------------------------------------------------------------------
  const again = (await importInto(b, second, true)).body as KnowledgeGraphUpdateOffer;
  const applied = await b.user("POST", knowledgeRoutes.graphUpdate(copy.id), { previewId: again.update.previewId, mode: "keep-own" });
  assert.equal(applied.status, 200, JSON.stringify(applied.body));
  const result = applied.body as ApplyKnowledgeGraphUpdateResponse;
  assert.deepEqual({ id: result.graph.id, name: result.graph.name, globalChats: result.graph.globalChats, applied: result.applied }, { id: copy.id, name: copy.name, globalChats: false, applied: { added: 1, updated: 1, removed: 0, linking: 1 } });
  const after = await entriesOf(b, copy.id);
  assert.deepEqual(byTitle(after), ["Agency call", "Cold email templates", "Onboarding checklist", "Paywall placement test", "Pricing page teardown"]);
  const pricingAfter = after.find((entry) => entry.id === pricing)!;
  const collectionsAfter = await collectionsOf(b, copy.id);
  const named = (id: string) => collectionsAfter.find((collection) => collection.id === id)?.name;
  assert.deepEqual(pricingAfter.collections.map(named).sort(), ["Mine", "Notes & ideas"], "the source's renamed collection keeps the copy's id, and the partner's own filing stays");
  assert.deepEqual(collectionsAfter.map((collection) => collection.name).sort(), ["Mine", "Notes & ideas", "Ops"]);
  // The profile that selected "Notes" still sees it, renamed; its documents are the source's version.
  const detail = await b.text("notes-chat", "knowledge_get", { id: pricing! });
  assert.match(detail, /two months free/);
  // Only the partner's own document is linked, as an update of the source's concept graph (the
  // copy's directory is the file's now: every myKG run in it is since the update).
  // The copy reopened with the new directory: its linking is a new one.
  const linkingAfter = b.linkings.get(copy.id)!;
  assert.notEqual(linkingAfter, copyLinking);
  await settle(b, linkingAfter);
  const runs = await mykgRuns(b, copy.id);
  assert.ok(runs.length >= 1 && runs.every((argv) => argv.includes("--update")), JSON.stringify(runs));
  const updateRun = linkingAfter.snapshot().recentRuns.find((run) => run.mode === "update" && run.entries === 1 && run.tasks === 1);
  assert.ok(updateRun, JSON.stringify(linkingAfter.snapshot().recentRuns));
  assert.equal((await entriesOf(b, copy.id)).find((entry) => entry.id === own)!.linkState, "linked");

  // --- mirror: the next file makes the copy exactly the source -----------------------------------
  await a.text("author", "knowledge_save", { entries: [{ body: "Retention: weekly digest emails lift week-4 retention.", title: "Weekly digest", collections: ["Ops"] }] });
  await settle(a, mainA);
  const third = await exportOf(a, KNOWLEDGE_ROOT_GRAPH_ID);
  const mirrorOffer = (await importInto(b, third, true)).body as KnowledgeGraphUpdateOffer;
  assert.deepEqual(mirrorOffer.update.localChanges.own.items.map((doc) => doc.title), ["Agency call"]);
  const mirrored = await b.user("POST", knowledgeRoutes.graphUpdate(copy.id), { previewId: mirrorOffer.update.previewId, mode: "mirror" });
  assert.equal(mirrored.status, 200, JSON.stringify(mirrored.body));
  assert.equal((mirrored.body as ApplyKnowledgeGraphUpdateResponse).applied.linking, 0);
  assert.deepEqual(byTitle(await entriesOf(b, copy.id)), byTitle(await entriesOf(a, KNOWLEDGE_ROOT_GRAPH_ID)));
  assert.deepEqual((await collectionsOf(b, copy.id)).map((collection) => collection.name).sort(), ["Notes & ideas", "Ops"]);
  assert.ok((await collectionsOf(b, copy.id)).some((collection) => collection.id === copyNotes.id), "the profile's collection keeps its id");
  await settle(b, b.linkings.get(copy.id)!);
  assert.deepEqual(await mykgRuns(b, copy.id), [], "mirror links nothing");
  // The same file again: nothing to update.
  const same = (await importInto(b, third, true)).body as KnowledgeGraphUpdateOffer;
  assert.equal(same.update.nothingToUpdate, true);
  assert.equal((await b.user("DELETE", knowledgeRoutes.graphUpdatePreview(copy.id, same.update.previewId))).status, 204);
  assert.deepEqual((await readdir(knowledgeGraphsDir(b.appdir))).filter((name) => name.startsWith(".")), [], "no scratch left");
});
