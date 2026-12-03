/**
 * Knowledge Graph — the client as ONE graph's (multiple graphs spec, "Knowledge tab"): every
 * knowledge call the Knowledge tab makes is for the graph it shows. The tab's views and the
 * knowledge store call the same methods they always did; this names the graph on each
 * (`?graph=`), so nothing below the tab's root knows there are several.
 *
 * `graphId` null — a daemon that predates graphs, or the list not read yet — is the client
 * itself: the daemon then answers from its default graph.
 *
 * One facade per client and graph, so the views' effects and per-client caches keyed on `api` see
 * a stable object.
 */

import type {
  CreateKnowledgeCollectionRequest,
  KnowledgeEntriesQuery,
  KnowledgeFacetsRequest,
  KnowledgeGraphQuery,
  KnowledgeInsightsQuery,
  KnowledgeMergeRequest,
  KnowledgeSaveRequest,
  KnowledgeSearchRequest,
  KnowledgeSimilarityGraphQuery,
  UpdateKnowledgeCollectionRequest,
  UpdateKnowledgeEntryRequest
} from "@orquester/api";

import type { ApiClient } from "../api-client";

/** The `ApiClient` calls that are for one graph. */
type GraphCall =
  | "getKnowledgeStatus"
  | "listKnowledgeCollections"
  | "createKnowledgeCollection"
  | "updateKnowledgeCollection"
  | "deleteKnowledgeCollection"
  | "listKnowledgeEntries"
  | "updateKnowledgeEntry"
  | "deleteKnowledgeEntry"
  | "mergeKnowledgeEntries"
  | "getKnowledgeItem"
  | "getKnowledgeGraph"
  | "getKnowledgeSimilarityGraph"
  | "getKnowledgeInsights"
  | "listKnowledgeConceptMerges"
  | "undoKnowledgeConceptMerge"
  | "searchKnowledge"
  | "getKnowledgeFacets"
  | "saveKnowledge"
  | "rebuildKnowledge"
  | "getKnowledgeRebuildEstimate";

/** What the facade needs of the client (`ApiClient` is it; tests pass a part of it). */
export type KnowledgeGraphClient = Pick<ApiClient, GraphCall> & { readonly connection?: { readonly id: string } };

/** One graph's knowledge calls, with the signatures the views always used (no graph to name). */
export interface KnowledgeGraphApi {
  readonly connection?: { readonly id: string };
  /** The graph every call is for; null: the daemon's default graph. */
  readonly knowledgeGraphId: string | null;
  getKnowledgeStatus(signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeStatus"]>;
  listKnowledgeCollections(signal?: AbortSignal): ReturnType<ApiClient["listKnowledgeCollections"]>;
  createKnowledgeCollection(req: CreateKnowledgeCollectionRequest): Promise<unknown>;
  updateKnowledgeCollection(id: string, req: UpdateKnowledgeCollectionRequest): Promise<unknown>;
  deleteKnowledgeCollection(id: string): Promise<unknown>;
  listKnowledgeEntries(query?: KnowledgeEntriesQuery, signal?: AbortSignal): ReturnType<ApiClient["listKnowledgeEntries"]>;
  updateKnowledgeEntry(id: string, req: UpdateKnowledgeEntryRequest): Promise<unknown>;
  deleteKnowledgeEntry(id: string): Promise<unknown>;
  mergeKnowledgeEntries(req: KnowledgeMergeRequest): Promise<unknown>;
  getKnowledgeItem(id: string, signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeItem"]>;
  getKnowledgeGraph(query?: KnowledgeGraphQuery, signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeGraph"]>;
  getKnowledgeSimilarityGraph(query?: KnowledgeSimilarityGraphQuery, signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeSimilarityGraph"]>;
  getKnowledgeInsights(query?: KnowledgeInsightsQuery, signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeInsights"]>;
  listKnowledgeConceptMerges(signal?: AbortSignal): ReturnType<ApiClient["listKnowledgeConceptMerges"]>;
  undoKnowledgeConceptMerge(id: string): Promise<unknown>;
  searchKnowledge(req: KnowledgeSearchRequest, signal?: AbortSignal): ReturnType<ApiClient["searchKnowledge"]>;
  getKnowledgeFacets(req: KnowledgeFacetsRequest, signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeFacets"]>;
  saveKnowledge(req: KnowledgeSaveRequest): ReturnType<ApiClient["saveKnowledge"]>;
  rebuildKnowledge(): Promise<unknown>;
  getKnowledgeRebuildEstimate(signal?: AbortSignal): ReturnType<ApiClient["getKnowledgeRebuildEstimate"]>;
}

const facades = new WeakMap<object, Map<string, KnowledgeGraphApi>>();

/** `client`'s knowledge calls for graph `graphId` (null: the daemon's default graph). The same object for the same client and graph. */
export function knowledgeGraphApi(client: KnowledgeGraphClient, graphId: string | null): KnowledgeGraphApi {
  let byGraph = facades.get(client);
  if (!byGraph) {
    byGraph = new Map();
    facades.set(client, byGraph);
  }
  const key = graphId ?? "";
  const known = byGraph.get(key);
  if (known) return known;
  const graph = graphId;
  // A call the client does not have (a part of it in a test, a build without a route) is absent
  // here too: the views ask before they offer what depends on it.
  const has = (name: GraphCall): boolean => typeof (client as Partial<KnowledgeGraphClient>)[name] === "function";
  const calls: { [K in GraphCall]: KnowledgeGraphApi[K] } = {
    getKnowledgeStatus: (signal) => client.getKnowledgeStatus(signal, graph),
    listKnowledgeCollections: (signal) => client.listKnowledgeCollections(signal, graph),
    createKnowledgeCollection: (req) => client.createKnowledgeCollection(req, graph),
    updateKnowledgeCollection: (id, req) => client.updateKnowledgeCollection(id, req, graph),
    deleteKnowledgeCollection: (id) => client.deleteKnowledgeCollection(id, graph),
    listKnowledgeEntries: (query, signal) => client.listKnowledgeEntries(query, signal, graph),
    updateKnowledgeEntry: (id, req) => client.updateKnowledgeEntry(id, req, graph),
    deleteKnowledgeEntry: (id) => client.deleteKnowledgeEntry(id, graph),
    mergeKnowledgeEntries: (req) => client.mergeKnowledgeEntries(req, graph),
    getKnowledgeItem: (id, signal) => client.getKnowledgeItem(id, signal, graph),
    getKnowledgeGraph: (query, signal) => client.getKnowledgeGraph(query, signal, graph),
    getKnowledgeSimilarityGraph: (query, signal) => client.getKnowledgeSimilarityGraph(query, signal, graph),
    getKnowledgeInsights: (query, signal) => client.getKnowledgeInsights(query, signal, graph),
    listKnowledgeConceptMerges: (signal) => client.listKnowledgeConceptMerges(signal, graph),
    undoKnowledgeConceptMerge: (id) => client.undoKnowledgeConceptMerge(id, graph),
    searchKnowledge: (req, signal) => client.searchKnowledge(req, signal, graph),
    getKnowledgeFacets: (req, signal) => client.getKnowledgeFacets(req, signal, graph),
    saveKnowledge: (req) => client.saveKnowledge(req, graph),
    rebuildKnowledge: () => client.rebuildKnowledge(graph),
    getKnowledgeRebuildEstimate: (signal) => client.getKnowledgeRebuildEstimate(signal, graph)
  };
  const api = {
    get connection() {
      return client.connection;
    },
    knowledgeGraphId: graph,
    ...Object.fromEntries(Object.entries(calls).filter(([name]) => has(name as GraphCall)))
  } as KnowledgeGraphApi;
  byGraph.set(key, api);
  return api;
}
