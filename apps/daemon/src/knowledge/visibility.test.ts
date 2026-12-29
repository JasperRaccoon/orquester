/**
 * Knowledge Graph — what a calling chat sees: no session and Global chats see
 * everything of an open graph, a profile chat exactly what it selects, a worker
 * nothing, an unknown session or an unreadable profile nothing (fail closed) —
 * read fresh on every call — and the manifest's knowledge view built from it. A
 * private graph does not exist for a chat that selects nothing in it.
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  createKnowledgeForSession,
  knowledgeGraphAccess,
  KnowledgeSessionVisibility,
  ownerKindOf,
  type KnowledgeManifestGraph,
  type KnowledgeSessionRecord
} from "./visibility.ts";

function world() {
  const sessions = new Map<string, KnowledgeSessionRecord>([
    ["global", {}],
    ["global-null", { profileId: null }],
    ["workflow", { ownerKind: "workflow" }],
    ["saas", { profileId: "p-saas" }],
    ["blind", { profileId: "p-blind" }],
    ["legal", { profileId: "p-legal" }],
    ["contracts", { profileId: "p-contracts" }],
    ["both", { profileId: "p-both" }],
    ["orphan", { profileId: "p-deleted" }],
    ["broken", { profileId: "p-broken" }],
    ["worker", { profileId: "p-indexer", ownerKind: "knowledge-indexer" }]
  ]);
  const profiles = new Map<string, { collections: readonly string[]; graphs: readonly string[] }>([
    ["p-saas", { collections: ["kc_seo", "kc_saas", "kc_seo"], graphs: [] }],
    ["p-blind", { collections: [], graphs: [] }],
    ["p-legal", { collections: [], graphs: ["kg_legal"] }],
    ["p-contracts", { collections: ["kc_contracts"], graphs: [] }],
    ["p-both", { collections: ["kc_seo"], graphs: ["kg_legal"] }],
    ["p-indexer", { collections: ["kc_seo"], graphs: ["kg_legal"] }]
  ]);
  const reads: string[] = [];
  const warnings: string[] = [];
  const visibility = new KnowledgeSessionVisibility({
    session: async (id) => (id === "throws" ? Promise.reject(new Error("tabs unreadable")) : (sessions.get(id) ?? null)),
    profileSelection: async (id) => {
      reads.push(id);
      if (id === "p-broken") throw new Error("profile.json is not JSON");
      return profiles.get(id) ?? "missing";
    },
    logger: { warn: (message) => warnings.push(message) }
  });
  return { sessions, profiles, reads, warnings, visibility };
}

/** An open graph (the knowledge base as it always was) and a private one. */
const MAIN: KnowledgeManifestGraph = {
  id: "kg_main",
  name: "Main",
  globalChats: true,
  collections: [
    { id: "kc_seo", name: "SEO" },
    { id: "kc_ads", name: "Ads" },
    { id: "kc_saas", name: "SaaS" }
  ]
};
const LEGAL: KnowledgeManifestGraph = {
  id: "kg_legal",
  name: "Legal",
  globalChats: false,
  collections: [
    { id: "kc_contracts", name: "Contracts" },
    { id: "kc_bylaws", name: "Bylaws" }
  ]
};

test("access: no session is the user, a chat without a profile Global, a profile chat its ticked ids; an unknown session and an unreadable profile select nothing", async () => {
  const { visibility, warnings } = world();
  for (const id of [undefined, ""]) assert.deepEqual(await visibility.access(id), { kind: "user" }, String(id));
  for (const id of ["global", "global-null", "workflow"]) assert.deepEqual(await visibility.access(id), { kind: "global" }, id);
  assert.deepEqual(await visibility.access("worker"), { kind: "worker" });
  assert.deepEqual(await visibility.access("saas"), { kind: "profile", collections: ["kc_seo", "kc_saas"], graphs: [] });
  // A chat whose profile was deleted still runs that profile's kit until its next start re-homes it
  // as Global (the daemon then records no profile) — and an unattended one never does: it sees
  // nothing meanwhile, never everything.
  for (const id of ["blind", "orphan", "nobody", "throws", "broken"]) assert.deepEqual(await visibility.access(id), { kind: "profile", collections: [], graphs: [] }, id);
  assert.equal(warnings.length, 2, "an unreadable session and an unreadable profile are warned");
});

test("access is fresh: a profile edit or a profile switch shows on the next call", async () => {
  const { visibility, profiles, sessions, reads } = world();
  assert.deepEqual(await visibility.access("saas"), { kind: "profile", collections: ["kc_seo", "kc_saas"], graphs: [] });
  profiles.set("p-saas", { collections: ["kc_ads"], graphs: [] });
  assert.deepEqual(await visibility.access("saas"), { kind: "profile", collections: ["kc_ads"], graphs: [] });
  sessions.set("saas", { profileId: null });
  assert.deepEqual(await visibility.access("saas"), { kind: "global" });
  assert.deepEqual(reads, ["p-saas", "p-saas"]);
});

test("isWorker and ownerKindOf read the owner's kind whatever the owner union holds", async () => {
  const { visibility } = world();
  assert.equal(await visibility.isWorker("worker"), true);
  for (const id of ["global", "workflow", "saas", "nobody", "throws"]) assert.equal(await visibility.isWorker(id), false, id);
  assert.equal(ownerKindOf({ kind: "knowledge-indexer", runId: "r1" }), "knowledge-indexer");
  assert.equal(ownerKindOf({ kind: "workflow", workflowId: "w", runId: "r" }), "workflow");
  for (const owner of [undefined, null, "workflow", { kind: 3 }, {}]) assert.equal(ownerKindOf(owner), undefined);
});

test("one graph per caller: a private graph does not exist for a chat that selects nothing in it; an open one may still be saved into", async () => {
  const { visibility } = world();
  const of = async (session: string | undefined, graph: KnowledgeManifestGraph) =>
    knowledgeGraphAccess(await visibility.access(session), graph, graph.collections.map((collection) => collection.id));
  const nothing = { knows: false, searchable: false, visibility: { kind: "collections", ids: [] } };
  const all = { knows: true, searchable: true, visibility: { kind: "all" } };

  // The user sees every graph whole.
  assert.deepEqual(await of(undefined, MAIN), all);
  assert.deepEqual(await of(undefined, LEGAL), all);
  // A chat without a profile: the open graph whole, the private one not at all.
  assert.deepEqual(await of("global", MAIN), all);
  assert.deepEqual(await of("global", LEGAL), nothing);
  // A profile selecting a graph whole sees all of it, open or private.
  assert.deepEqual(await of("legal", LEGAL), all);
  // …and, selecting nothing in the open graph, may still save into it but searches nothing there.
  assert.deepEqual(await of("legal", MAIN), { knows: true, searchable: false, visibility: { kind: "collections", ids: [] } });
  // Ticked collections: exactly those, in the graph that has them.
  assert.deepEqual(await of("contracts", LEGAL), { knows: true, searchable: true, visibility: { kind: "collections", ids: ["kc_contracts"] } });
  assert.deepEqual(await of("saas", MAIN), { knows: true, searchable: true, visibility: { kind: "collections", ids: ["kc_seo", "kc_saas"] } });
  assert.deepEqual(await of("saas", LEGAL), nothing);
  // Nothing selected, a deleted or unreadable profile, an unknown session: no private graph.
  for (const session of ["blind", "orphan", "broken", "nobody", "throws"]) assert.deepEqual(await of(session, LEGAL), nothing, session);
  // A worker knows no graph at all, whatever its profile ticks.
  assert.deepEqual(await of("worker", MAIN), nothing);
  assert.deepEqual(await of("worker", LEGAL), nothing);
  // A ticked collection that no longer exists in the graph counts for nothing.
  assert.deepEqual(knowledgeGraphAccess(await visibility.access("contracts"), LEGAL, ["kc_bylaws"]), nothing);
});

test("createKnowledgeForSession: off, Global, a profile with and without collections, deleted ids dropped, a worker", async () => {
  const { visibility } = world();
  let enabled = true;
  const forSession = createKnowledgeForSession({ enabled: () => enabled, visibility, graphs: async () => [MAIN] });
  assert.deepEqual(await forSession("global"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["SEO", "Ads", "SaaS"] });
  assert.deepEqual(await forSession("saas"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["SEO", "SaaS"] });
  assert.deepEqual(await forSession("blind"), { enabled: true, worker: false, searchable: false, visibleCollectionNames: [] });
  assert.deepEqual(await forSession("worker"), { enabled: true, worker: true, searchable: false, visibleCollectionNames: [] });
  // A deleted profile: nothing to search until the chat restarts as Global.
  assert.deepEqual(await forSession("orphan"), { enabled: true, worker: false, searchable: false, visibleCollectionNames: [] });
  // Only deleted collections ticked: nothing to search.
  const stale = createKnowledgeForSession({ enabled: () => true, visibility, graphs: () => [{ ...MAIN, collections: [{ id: "kc_ads", name: "Ads" }] }] });
  assert.deepEqual(await stale("saas"), { enabled: true, worker: false, searchable: false, visibleCollectionNames: [] });
  enabled = false;
  assert.deepEqual(await forSession("global"), { enabled: false, worker: false, searchable: false, visibleCollectionNames: [] });
  // A worker stays a worker with the plugin off: it keeps only its two tools.
  assert.deepEqual(await forSession("worker"), { enabled: false, worker: true, searchable: false, visibleCollectionNames: [] });
});

test("createKnowledgeForSession with several graphs: a chat is told only of graphs it knows, and names them only when it searches several", async () => {
  const { visibility } = world();
  const forSession = createKnowledgeForSession({ enabled: () => true, visibility, graphs: () => [MAIN, LEGAL] });
  // A chat without a profile reads exactly as with the single knowledge base: the private graph is not named.
  assert.deepEqual(await forSession("global"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["SEO", "Ads", "SaaS"] });
  assert.deepEqual(await forSession("saas"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["SEO", "SaaS"] });
  // A "Legal" profile searches one graph: its collections, no graph named.
  assert.deepEqual(await forSession("legal"), { enabled: true, worker: false, searchable: true, visibleCollectionNames: ["Contracts", "Bylaws"] });
  // A chat that searches two graphs is told both by name.
  assert.deepEqual(await forSession("both"), {
    enabled: true,
    worker: false,
    searchable: true,
    visibleCollectionNames: ["SEO", "Contracts", "Bylaws"],
    graphs: [
      { name: "Main", collections: ["SEO"] },
      { name: "Legal", collections: ["Contracts", "Bylaws"] }
    ]
  });
  // With only a private graph on the server, a chat without a profile has no knowledge tools at all.
  const onlyPrivate = createKnowledgeForSession({ enabled: () => true, visibility, graphs: () => [LEGAL] });
  assert.deepEqual(await onlyPrivate("global"), { enabled: false, worker: false, searchable: false, visibleCollectionNames: [] });
  assert.deepEqual(await onlyPrivate("saas"), { enabled: false, worker: false, searchable: false, visibleCollectionNames: [] });
});
