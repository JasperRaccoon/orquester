import assert from "node:assert/strict";
import { beforeEach, describe, it } from "node:test";

import {
  KNOWLEDGE_CHANGED_EVENT,
  KNOWLEDGE_CHANNEL,
  KNOWLEDGE_GRAPHS_EVENT,
  KNOWLEDGE_GRAPH_CHANGED_EVENT,
  KNOWLEDGE_GRAPH_STATUS_EVENT,
  KNOWLEDGE_STATUS_EVENT,
  type KnowledgeCollectionsResponse,
  type KnowledgeGraphsResponse,
  type KnowledgeStatus
} from "@orquester/api";

import {
  applyKnowledgeEvent,
  createKnowledgeCollection,
  createKnowledgeGraph,
  deleteKnowledgeCollection,
  deleteKnowledgeGraph,
  isMissingRoute,
  selectKnowledgeGraph,
  type KnowledgeGraphsApi,
  knowledgeStore,
  loadKnowledge,
  loadKnowledgeCollections,
  loadKnowledgeStatus,
  mergeKnowledgeEntries,
  resetKnowledge,
  undoKnowledgeConceptMerge,
  updateKnowledgeCollection,
  updateKnowledgeEntry,
  type KnowledgeApi
} from "./store.ts";
import { collection, collections, event, flush, graph, graphs, legalGraph, status } from "./fixtures.test-helpers.ts";
import { type Deferred, deferred } from "../deferred.test-helpers.ts";

/** A fake whose reads answer from queues of deferreds (or at once with `auto`). */
function fakeApi(id = "c1") {
  const calls: string[] = [];
  const statusReads: Deferred<KnowledgeStatus>[] = [];
  const collectionReads: Deferred<KnowledgeCollectionsResponse>[] = [];
  let auto: { status: KnowledgeStatus; collections: KnowledgeCollectionsResponse } | null = null;
  const api: KnowledgeApi = {
    connection: { id },
    getKnowledgeStatus: () => {
      calls.push("status");
      if (auto) return Promise.resolve(auto.status);
      const d = deferred<KnowledgeStatus>();
      statusReads.push(d);
      return d.promise;
    },
    listKnowledgeCollections: () => {
      calls.push("collections");
      if (auto) return Promise.resolve(auto.collections);
      const d = deferred<KnowledgeCollectionsResponse>();
      collectionReads.push(d);
      return d.promise;
    },
    createKnowledgeCollection: async (req) => (calls.push(`create:${req.name}`), {}),
    updateKnowledgeCollection: async (cid) => (calls.push(`update:${cid}`), {}),
    deleteKnowledgeCollection: async (cid) => (calls.push(`delete:${cid}`), {}),
    updateKnowledgeEntry: async (eid) => (calls.push(`patch:${eid}`), {}),
    deleteKnowledgeEntry: async (eid) => (calls.push(`remove:${eid}`), {}),
    mergeKnowledgeEntries: async (req) => (calls.push(`merge:${req.ids.join(",")}`), {})
  };
  return {
    api,
    calls,
    statusReads,
    collectionReads,
    answerAll(value: { status: KnowledgeStatus; collections: KnowledgeCollectionsResponse }) {
      auto = value;
    }
  };
}

const state = () => knowledgeStore.getState();

beforeEach(() => resetKnowledge());

describe("the knowledge store", () => {
  it("loads the status and the collections", async () => {
    const fake = fakeApi();
    fake.answerAll({ status: status(), collections: collections() });
    await loadKnowledge(fake.api);
    assert.equal(state().status?.entries, 2);
    assert.deepEqual(state().collections?.collections.map((c) => c.id), ["kc_seo", "kc_ads"]);
  });

  it("a status event replaces the status, and a read in flight from before it is dropped", async () => {
    const fake = fakeApi();
    const read = loadKnowledgeStatus(fake.api);
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_STATUS_EVENT, status({ entries: 9 })));
    assert.equal(state().status?.entries, 9);
    fake.statusReads[0]!.resolve(status({ entries: 1 }));
    await read;
    assert.equal(state().status?.entries, 9);
  });

  it("ignores a malformed status event", () => {
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_STATUS_EVENT, status({ entries: 4 })));
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_STATUS_EVENT, { entries: 7 }));
    assert.equal(state().status?.entries, 4);
  });

  it("keeps a failed read's error, and clears it with the next good one", async () => {
    const fake = fakeApi();
    const read = loadKnowledgeStatus(fake.api);
    fake.statusReads[0]!.reject(new Error("down"));
    await assert.rejects(read, /down/);
    assert.match(String(state().statusError), /down/);
    const again = loadKnowledgeStatus(fake.api);
    fake.statusReads[1]!.resolve(status());
    await again;
    assert.equal(state().statusError, null);
  });

  it("coalesces collection reads asked for while one is in flight into one more", async () => {
    const fake = fakeApi();
    const first = loadKnowledgeCollections(fake.api);
    void loadKnowledgeCollections(fake.api);
    void loadKnowledgeCollections(fake.api);
    assert.equal(fake.collectionReads.length, 1);
    fake.collectionReads[0]!.resolve(collections([collection({ name: "old" })]));
    await flush();
    assert.equal(fake.collectionReads.length, 2, "one more read, for the calls made meanwhile");
    fake.collectionReads[1]!.resolve(collections([collection({ name: "new" })]));
    await first;
    assert.equal(state().collections?.collections[0]?.name, "new");
    assert.equal(fake.collectionReads.length, 2);
  });

  it("a change event naming entries bumps the entries revision and refetches the collections (their counts)", async () => {
    const fake = fakeApi();
    fake.answerAll({ status: status(), collections: collections() });
    await loadKnowledge(fake.api);
    const before = fake.calls.length;
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { entryIds: ["ke_1"] }));
    assert.equal(state().entriesRevision, 1);
    assert.deepEqual(state().changedEntryIds, ["ke_1"]);
    assert.equal(state().graphRevision, 0);
    await flush();
    assert.deepEqual(fake.calls.slice(before), ["collections"]);
  });

  it("a graph change bumps only the graph revision; a collections change only refetches them", async () => {
    const fake = fakeApi();
    fake.answerAll({ status: status(), collections: collections() });
    await loadKnowledge(fake.api);
    const before = fake.calls.length;
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { graph: true }));
    assert.equal(state().graphRevision, 1);
    assert.equal(state().entriesRevision, 0);
    await flush();
    assert.equal(fake.calls.length, before, "no refetch for a graph change");
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { collections: true }));
    await flush();
    assert.deepEqual(fake.calls.slice(before), ["collections"]);
    assert.equal(state().entriesRevision, 0);
  });

  it("entries relabelled or deleted elsewhere (entry ids with collections) recolour the graph at once", () => {
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { entryIds: ["ke_1"], collections: true }));
    assert.equal(state().entriesRevision, 1);
    assert.equal(state().graphRevision, 1, "as this client's own relabel or delete does");
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { entryIds: ["ke_1"] }));
    assert.equal(state().graphRevision, 1, "a text edit re-links later");
  });

  it("an entries change with no ids means any entry", () => {
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { entryIds: [] }));
    assert.equal(state().changedEntryIds, null);
  });

  it("mutations refetch instead of applying anything, and say what changed", async () => {
    const fake = fakeApi();
    fake.answerAll({ status: status(), collections: collections() });
    await updateKnowledgeEntry(fake.api, "ke_1", { title: "New" });
    assert.deepEqual(fake.calls, ["patch:ke_1", "collections"]);
    assert.equal(state().entriesRevision, 1);
    assert.deepEqual(state().changedEntryIds, ["ke_1"]);
    assert.equal(state().graphRevision, 0, "a text edit re-links later; the graph has not changed yet");

    await updateKnowledgeEntry(fake.api, "ke_1", { collections: ["kc_ads"] });
    assert.equal(state().graphRevision, 1, "a relabel recolours at once");

    await deleteKnowledgeCollection(fake.api, "kc_seo");
    assert.equal(state().changedEntryIds, null, "every entry may have lost the label");
    assert.equal(state().graphRevision, 2);

    await mergeKnowledgeEntries(fake.api, { ids: ["ke_1", "ke_2"], keep: "ke_1" });
    assert.ok(fake.calls.includes("merge:ke_1,ke_2"), "the merge reaches the daemon API");
    assert.deepEqual(state().changedEntryIds, ["ke_1", "ke_2"], "the kept entry and the deleted one");
    assert.equal(state().graphRevision, 3, "a deleted entry's concepts go at once");
  });

  it("undoing a concept merge reads only the status (its merges count); the daemon's graph event reloads the graph", async () => {
    const fake = fakeApi();
    fake.answerAll({ status: status({ conceptMerges: 2 }), collections: collections() });
    const api = { ...fake.api, undoKnowledgeConceptMerge: async (id: string) => (fake.calls.push(`undo:${id}`), {}) };
    await undoKnowledgeConceptMerge(api, "cm_1");
    assert.deepEqual(fake.calls, ["undo:cm_1", "status"], "no collections reload");
    assert.equal(state().status?.conceptMerges, 2, "Settings → Plugins reads the new count");
    assert.equal(state().graphRevision, 0, "no local graph bump");
    assert.equal(state().entriesRevision, 0);

    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { graph: true }));
    assert.equal(state().graphRevision, 1, "the daemon's knowledge.changed { graph } reloads it once");

    const refused = { ...fake.api, undoKnowledgeConceptMerge: async () => Promise.reject(new Error("busy")) };
    fake.calls.length = 0;
    await assert.rejects(undoKnowledgeConceptMerge(refused, "cm_1"), /busy/);
    assert.deepEqual(fake.calls, [], "a refused undo reads nothing");
  });

  it("a refused mutation rejects and refetches nothing", async () => {
    const fake = fakeApi();
    fake.api.updateKnowledgeCollection = async () => {
      throw Object.assign(new Error("exists"), { body: { code: "KNOWLEDGE_COLLECTION_EXISTS", message: "Taken" } });
    };
    await assert.rejects(updateKnowledgeCollection(fake.api, "kc_seo", { name: "Ads" }), /exists/);
    assert.deepEqual(fake.calls, []);
  });

  it("a reset drops answers still in flight, and another connection's client resets first", async () => {
    const fake = fakeApi("c1");
    const read = loadKnowledgeStatus(fake.api);
    resetKnowledge();
    fake.statusReads[0]!.resolve(status());
    await read;
    assert.equal(state().status, null);

    const other = fakeApi("c2");
    other.answerAll({ status: status({ entries: 5 }), collections: collections() });
    fake.answerAll({ status: status({ entries: 1 }), collections: collections() });
    await loadKnowledge(fake.api);
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, { entryIds: ["x"] }));
    assert.equal(state().entriesRevision, 1);
    await loadKnowledgeStatus(other.api);
    assert.equal(state().entriesRevision, 0, "the switch reset the store");
    assert.equal(state().status?.entries, 5);
  });
});

/**
 * A whole client of a daemon with graphs: every knowledge read says which graph it was for (the
 * last argument, as `ApiClient` takes it), and answers that graph's own status and collections.
 */
function graphsApi(list: KnowledgeGraphsResponse = graphs(), id = "c1") {
  const calls: string[] = [];
  let current = list;
  const of = (graphId: string | null | undefined): string => graphId ?? "default";
  const api: KnowledgeGraphsApi = {
    connection: { id },
    listKnowledgeGraphs: async () => (calls.push("graphs"), current),
    createKnowledgeGraph: async (req) => {
      const created = legalGraph({ id: "kg_new0000000", name: req.name });
      current = { ...current, graphs: [...current.graphs, created] };
      return created;
    },
    updateKnowledgeGraph: async (graphId) => current.graphs.find((g) => g.id === graphId)!,
    deleteKnowledgeGraph: async (graphId) => {
      current = { graphs: current.graphs.filter((g) => g.id !== graphId), defaultGraphId: current.defaultGraphId };
      return {};
    },
    getKnowledgeStatus: (async (_signal?: AbortSignal, graphId?: string | null) => {
      calls.push(`status:${of(graphId)}`);
      return status({ graphId: graphId ?? current.defaultGraphId ?? undefined, entries: graphId === "kg_legal00000" ? 1 : 2 });
    }) as KnowledgeGraphsApi["getKnowledgeStatus"],
    listKnowledgeCollections: (async (_signal?: AbortSignal, graphId?: string | null) => {
      calls.push(`collections:${of(graphId)}`);
      return graphId === "kg_legal00000" ? collections([collection({ id: "kc_contracts", name: "Contracts" })]) : collections();
    }) as KnowledgeGraphsApi["listKnowledgeCollections"],
    createKnowledgeCollection: (async (req: { name: string }, graphId?: string | null) => (calls.push(`create:${req.name}@${of(graphId)}`), {})) as KnowledgeGraphsApi["createKnowledgeCollection"],
    updateKnowledgeCollection: async () => ({}),
    deleteKnowledgeCollection: async () => ({}),
    updateKnowledgeEntry: async () => ({}),
    deleteKnowledgeEntry: async () => ({}),
    mergeKnowledgeEntries: async () => ({})
  };
  return {
    api,
    calls,
    set(next: KnowledgeGraphsResponse) {
      current = next;
    }
  };
}

describe("the knowledge store with several graphs", () => {
  const MAIN = "kg_root000000";
  const LEGAL = "kg_legal00000";

  it("reads the graphs, shows the default one, and shows another on request: its own status and collections, through its own calls", async () => {
    const fake = graphsApi();
    await loadKnowledge(fake.api);
    assert.deepEqual(state().graphs?.graphs.map((g) => g.name), ["Main", "Legal"]);
    assert.equal(state().graphId, MAIN);
    assert.deepEqual(fake.calls, ["graphs", `status:${MAIN}`, `collections:${MAIN}`]);
    const revisions = { entries: state().entriesRevision, graph: state().graphRevision };

    const shown = selectKnowledgeGraph(fake.api, LEGAL);
    // At once: nothing of the graph shown before is left on screen.
    assert.equal(state().graphId, LEGAL);
    assert.equal(state().status, null);
    assert.equal(state().collections, null);
    await shown;
    assert.equal(state().status?.entries, 1);
    assert.deepEqual(state().collections?.collections.map((c) => c.name), ["Contracts"]);
    assert.ok(state().entriesRevision > revisions.entries && state().graphRevision > revisions.graph, "the views read again");

    // An edit and its refetch are the shown graph's.
    await createKnowledgeCollection(fake.api, { name: "Bylaws" });
    assert.deepEqual(fake.calls.slice(-2), [`create:Bylaws@${LEGAL}`, `collections:${LEGAL}`]);
    // A graph that is not in the list is not shown.
    await selectKnowledgeGraph(fake.api, "kg_nope000000");
    assert.equal(state().graphId, LEGAL);
  });

  it("a collections read still in flight for the graph shown before neither reads again nor ends the shown graph's run", async () => {
    const fake = graphsApi();
    await loadKnowledge(fake.api);
    const reads: { graphId: string | null | undefined; answer: Deferred<KnowledgeCollectionsResponse> }[] = [];
    fake.api.listKnowledgeCollections = ((_signal?: AbortSignal, graphId?: string | null) => {
      const answer = deferred<KnowledgeCollectionsResponse>();
      reads.push({ graphId, answer });
      return answer.promise;
    }) as KnowledgeGraphsApi["listKnowledgeCollections"];
    void loadKnowledgeCollections(fake.api);
    const shown = selectKnowledgeGraph(fake.api, LEGAL);
    const again = loadKnowledgeCollections(fake.api);
    reads[0]!.answer.resolve(collections());
    await flush();
    assert.deepEqual(reads.map((read) => read.graphId), [MAIN, LEGAL]);

    reads[1]!.answer.resolve(collections([collection({ name: "Contracts" })]));
    await flush();
    assert.deepEqual(reads.map((read) => read.graphId), [MAIN, LEGAL, LEGAL], "the read asked for meanwhile is the shown graph's");
    reads[2]!.answer.resolve(collections([collection({ name: "Bylaws" })]));
    await Promise.all([shown, again]);
    assert.deepEqual(state().collections?.collections.map((c) => c.name), ["Bylaws"]);
  });

  it("another graph's events never touch what is shown; they only refresh its line in the list", async () => {
    const fake = graphsApi();
    await loadKnowledge(fake.api);
    const before = { status: state().status, entries: state().entriesRevision, graph: state().graphRevision, reads: fake.calls.length };

    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPH_STATUS_EVENT, status({ graphId: LEGAL, entries: 40, linking: { state: "running", runId: "kr_1", mode: "update", step: "pass2", progress: null, pendingEntries: 0 } })));
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPH_CHANGED_EVENT, { graphId: LEGAL, entryIds: ["ke_bbbbbbbbbbbb"], collections: true, graph: true }));
    await flush();
    assert.equal(state().status, before.status, "the shown graph's status is not replaced");
    assert.deepEqual([state().entriesRevision, state().graphRevision], [before.entries, before.graph], "nothing is read again");
    assert.equal(fake.calls.length, before.reads);
    const legal = state().graphs!.graphs.find((g) => g.id === LEGAL)!;
    assert.deepEqual([legal.entries, legal.linking.state], [40, "running"]);

    // The shown graph's own events still land, by either name.
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_STATUS_EVENT, status({ graphId: MAIN, entries: 9 })));
    assert.equal(state().status?.entries, 9);
    await selectKnowledgeGraph(fake.api, LEGAL);
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_STATUS_EVENT, status({ graphId: MAIN, entries: 10 })));
    assert.equal(state().status?.entries, 1, "the default graph's status is not the shown graph's any more");
    const revision = state().entriesRevision;
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPH_CHANGED_EVENT, { graphId: LEGAL, entryIds: ["ke_bbbbbbbbbbbb"] }));
    assert.equal(state().entriesRevision, revision + 1);
  });

  it("a graph created here is shown; when the graph shown is deleted (here or elsewhere) the default graph is shown instead", async () => {
    const fake = graphsApi();
    await loadKnowledge(fake.api);
    const created = await createKnowledgeGraph(fake.api, { name: "Notes" });
    assert.equal(state().graphId, created.id);
    assert.deepEqual(state().graphs?.graphs.map((g) => g.name), ["Main", "Legal", "Notes"]);

    await deleteKnowledgeGraph(fake.api, created.id);
    assert.equal(state().graphId, MAIN);
    assert.equal(state().status?.entries, 2, "the default graph was read");

    // Deleted elsewhere: the daemon says the graphs changed.
    await selectKnowledgeGraph(fake.api, LEGAL);
    fake.set(graphs([graph()]));
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPHS_EVENT, {}));
    await flush();
    assert.equal(state().graphId, MAIN);
    assert.deepEqual(state().graphs?.graphs.map((g) => g.name), ["Main"]);
    assert.equal(state().status?.entries, 2);
  });

  it("a graph created here is shown even when the daemon's own announcement overtakes this client's read of the list", async () => {
    const fake = graphsApi();
    await loadKnowledge(fake.api);
    // The list reads after the create answer on demand, in the order they were asked.
    const reads: Deferred<KnowledgeGraphsResponse>[] = [];
    const listed = fake.api.listKnowledgeGraphs;
    fake.api.listKnowledgeGraphs = () => {
      const read = deferred<KnowledgeGraphsResponse>();
      reads.push(read);
      return read.promise;
    };
    const creating = createKnowledgeGraph(fake.api, { name: "Notes" });
    await flush();
    assert.equal(reads.length, 1, "this client reads the list");
    // The daemon's event arrives before that read answers, and asks for a read of its own.
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPHS_EVENT, {}));
    await flush();
    assert.equal(reads.length, 2);
    const withNotes = await listed();
    reads[0]!.resolve(withNotes);
    const created = await creating;
    assert.equal(state().graphId, created.id, "the new graph is shown");
    reads[1]!.resolve(withNotes);
    await flush();
    assert.equal(state().graphId, created.id);
    assert.deepEqual(state().graphs?.graphs.map((g) => g.name), ["Main", "Legal", "Notes"]);
  });

  it("a daemon that predates graphs (no such route) reads as its one knowledge base", async () => {
    const fake = graphsApi();
    fake.api.listKnowledgeGraphs = async () => {
      throw Object.assign(new Error("Not Found"), { status: 404, body: { message: "Route GET:/api/knowledge/graphs not found", error: "Not Found", statusCode: 404 } });
    };
    await loadKnowledge(fake.api);
    assert.equal(state().graphs, null);
    assert.equal(state().graphId, null);
    assert.equal(state().status?.entries, 2);
    assert.deepEqual(fake.calls, ["status:default", "collections:default"], "its reads name no graph");
    // Its events (which name no graph) are that knowledge base's.
    applyKnowledgeEvent(event(KNOWLEDGE_CHANNEL, KNOWLEDGE_STATUS_EVENT, status({ entries: 5 })));
    assert.equal(state().status?.entries, 5);
  });

  it("keeps why the graphs could not be read, and clears it with the next good read", async () => {
    const fake = graphsApi();
    const read = fake.api.listKnowledgeGraphs;
    const failure = Object.assign(new Error("Internal"), { status: 500 });
    fake.api.listKnowledgeGraphs = async () => {
      throw failure;
    };
    await assert.rejects(loadKnowledge(fake.api), failure);
    assert.equal(state().graphsError, failure);
    assert.equal(state().status?.entries, 2, "the default graph is shown meanwhile");
    fake.api.listKnowledgeGraphs = read;
    await loadKnowledge(fake.api);
    assert.equal(state().graphsError, null);
    assert.equal(state().graphId, MAIN);
  });

  it("knows a daemon without the route from a refusal of its own", () => {
    assert.equal(isMissingRoute({ status: 404, body: { message: "Route GET:/api/knowledge/similarity-graph not found", error: "Not Found", statusCode: 404 } }), true);
    assert.equal(isMissingRoute({ status: 404 }), true);
    assert.equal(isMissingRoute({ status: 404, body: { code: "KNOWLEDGE_NOT_FOUND", message: "x" } }), false);
    assert.equal(isMissingRoute({ status: 404, body: { error: { code: "KNOWLEDGE_UNKNOWN_COLLECTION" } } }), false);
    assert.equal(isMissingRoute({ status: 500, body: {} }), false);
    assert.equal(isMissingRoute(new Error("offline")), false);
    assert.equal(isMissingRoute(null), false);
  });
});
