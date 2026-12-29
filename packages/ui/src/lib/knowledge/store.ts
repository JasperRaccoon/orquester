/**
 * Knowledge Graph — this client's copy of the plugin's shared daemon state:
 * the status (counts and linking state) and the collections. Entries, the
 * graph and item details are read by the Knowledge view itself, on demand; this
 * store tells it when to read them again through revision counters.
 *
 * It converges on the daemon three ways, which race freely:
 *
 * - a **load** per connection (connect, reconnect and the plugin turning on —
 *   the app store), and the view's own retries;
 * - a refetch after each **mutation** (collection and entry edits are not
 *   applied optimistically: the daemon's answer is the only truth);
 * - `KNOWLEDGE_CHANNEL` **events**, routed here by the app store's
 *   `applyEvent`: `knowledge.status` replaces the status, `knowledge.changed`
 *   refetches what it names (collections; entries, which also move collection
 *   counts, and with `collections` the graph's colours; the graph).
 *
 * Every write is validated first (`validate.ts`). An answer never undoes a
 * change that landed while it was in flight: each slot carries a sequence
 * number that every event and load bumps, and a read whose slot moved
 * meanwhile drops its answer.
 *
 * Per connection: `resetKnowledge()` runs on a connection switch and when the
 * plugin turns off (the app store), and a call through a client of another
 * connection resets first.
 *
 * **Graphs**: the daemon keeps several independent knowledge bases.
 * `graphs` is their list and `graphId` the one the Knowledge tab shows; the
 * status, the collections and the revision counters above are that graph's
 * alone. Reads and edits go through that graph's facade (`graph-api.ts`:
 * `?graph=` on every call), and events of another graph only refresh its
 * line in the list. The graph shown is remembered per connection. A daemon
 * that predates graphs has no list: `graphs` stays null, `graphId` null,
 * and everything reads as the one knowledge base it has.
 */

import { useSyncExternalStore } from "react";
import { createStore } from "zustand/vanilla";

import {
  KNOWLEDGE_CHANGED_EVENT,
  KNOWLEDGE_GRAPHS_EVENT,
  KNOWLEDGE_GRAPH_CHANGED_EVENT,
  KNOWLEDGE_GRAPH_ID_PATTERN,
  KNOWLEDGE_GRAPH_STATUS_EVENT,
  KNOWLEDGE_STATUS_EVENT,
  type CreateKnowledgeCollectionRequest,
  type CreateKnowledgeGraphRequest,
  type ApplyKnowledgeGraphUpdateRequest,
  type ApplyKnowledgeGraphUpdateResponse,
  type EventMessage,
  type KnowledgeCollectionsResponse,
  type KnowledgeGraphView,
  type KnowledgeGraphsResponse,
  type KnowledgeMergeRequest,
  type KnowledgeStatus,
  type UpdateKnowledgeCollectionRequest,
  type UpdateKnowledgeEntryRequest,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";

import type { BinaryBody } from "../transporter";
import { knowledgeGraphApi, type KnowledgeGraphApi, type KnowledgeGraphClient } from "./graph-api";
import { parseKnowledgeChangedEvent, parseKnowledgeStatus, type ImportKnowledgeGraphResult } from "./validate";
import { errorStatus } from "../error-text";
import { listenerSet } from "../listeners";

/** The routes this store calls — `ApiClient` satisfies it; tests pass a fake. */
export interface KnowledgeApi {
  /** The connection the client talks to; a different id resets the store. */
  readonly connection?: { readonly id: string };
  getKnowledgeStatus(signal?: AbortSignal): Promise<KnowledgeStatus>;
  listKnowledgeCollections(signal?: AbortSignal): Promise<KnowledgeCollectionsResponse>;
  createKnowledgeCollection(req: CreateKnowledgeCollectionRequest): Promise<unknown>;
  updateKnowledgeCollection(id: string, req: UpdateKnowledgeCollectionRequest): Promise<unknown>;
  deleteKnowledgeCollection(id: string): Promise<unknown>;
  updateKnowledgeEntry(id: string, req: UpdateKnowledgeEntryRequest): Promise<unknown>;
  deleteKnowledgeEntry(id: string): Promise<unknown>;
  mergeKnowledgeEntries(req: KnowledgeMergeRequest): Promise<unknown>;
  /** The graphs (the whole client has it, a graph's facade does not); a daemon that predates graphs rejects. */
  listKnowledgeGraphs?(signal?: AbortSignal): Promise<KnowledgeGraphsResponse>;
}

/** The graph routes — the whole `ApiClient` satisfies it (not a graph's facade). */
export interface KnowledgeGraphsApi extends KnowledgeApi {
  listKnowledgeGraphs(signal?: AbortSignal): Promise<KnowledgeGraphsResponse>;
  createKnowledgeGraph(req: CreateKnowledgeGraphRequest): Promise<KnowledgeGraphView>;
  updateKnowledgeGraph(id: string, req: UpdateKnowledgeGraphRequest): Promise<KnowledgeGraphView>;
  deleteKnowledgeGraph(id: string): Promise<unknown>;
}

export interface KnowledgeState {
  /** Null until it first loads on this connection. */
  status: KnowledgeStatus | null;
  /** Why the last status read failed (cleared by the next good one). */
  statusError: unknown;
  /** Null until it first loads on this connection. */
  collections: KnowledgeCollectionsResponse | null;
  collectionsError: unknown;
  /**
   * Bumped whenever entries changed (an event naming them, an edit or delete
   * here): entry lists read again, and detail panels whose entries are in
   * `changedEntryIds` (null = any) do too.
   */
  entriesRevision: number;
  changedEntryIds: readonly string[] | null;
  /** Bumped when the graph was reloaded (after a linking run) or entries were deleted. */
  graphRevision: number;
  /** Every graph; null until first read on this connection, and for good on a daemon that predates graphs. */
  graphs: KnowledgeGraphsResponse | null;
  /** Why the last read of the graphs failed (cleared by the next good one, which a daemon that predates graphs also gives). */
  graphsError: unknown;
  /**
   * The graph the Knowledge tab shows (what `status`, `collections` and the revisions above are of);
   * null: the daemon's default graph (the list not read yet, or a daemon that predates graphs).
   */
  graphId: string | null;
}

const INITIAL: KnowledgeState = {
  status: null,
  statusError: null,
  collections: null,
  collectionsError: null,
  entriesRevision: 0,
  changedEntryIds: null,
  graphRevision: 0,
  graphs: null,
  graphsError: null,
  graphId: null
};

export const knowledgeStore = createStore<KnowledgeState>(() => INITIAL);

// ---------------------------------------------------------------------------
// Module state (per connection; cleared by `resetKnowledge`)
// ---------------------------------------------------------------------------

/** Bumped by a reset: an answer from before it is dropped, never applied. */
let generation = 0;
let connectionId: string | null = null;
/** The client events refetch through (the last one a load came from): the shown graph's facade once the graphs are known. */
let client: KnowledgeApi | null = null;
/** The whole client (not a graph's facade): the graphs list is read through it, and facades are made from it. */
let root: KnowledgeApi | null = null;
const seq = { status: 0, collections: 0, graphs: 0 };
/** Single-flight collection reads: one in flight, at most one more queued behind it. */
let collectionsInFlight: Promise<void> | null = null;
let collectionsAgain = false;

const resetListeners = listenerSet();

/**
 * Run `listener` on every {@link resetKnowledge} (connection switch, plugin
 * off) — for caches kept beside this store, such as the citation answers. The
 * state alone cannot say so: a reset before any entry changed leaves the
 * revision counters where they were.
 */
export const onKnowledgeReset = resetListeners.subscribe;

/** Forget everything (connection switch, plugin off). */
export function resetKnowledge(): void {
  generation += 1;
  connectionId = null;
  client = null;
  root = null;
  seq.status += 1;
  seq.collections += 1;
  seq.graphs += 1;
  collectionsInFlight = null;
  collectionsAgain = false;
  knowledgeStore.setState(INITIAL, true);
  resetListeners.emit();
}

const isFacade = (api: KnowledgeApi): api is KnowledgeApi & KnowledgeGraphApi => "knowledgeGraphId" in api;

/**
 * `api` as the shown graph's: a graph's facade is used as it is; the whole client is narrowed to
 * the graph shown (itself while that is the daemon's default graph, `graphId` null).
 */
function scoped(api: KnowledgeApi): KnowledgeApi {
  if (isFacade(api)) return api;
  const graphId = knowledgeStore.getState().graphId;
  return graphId === null ? api : (knowledgeGraphApi(api as unknown as KnowledgeGraphClient, graphId) as unknown as KnowledgeApi);
}

/** Adopt `api`; a client of another connection resets the store first. Answers it as the shown graph's. */
function adopt(api: KnowledgeApi): KnowledgeApi {
  const id = api.connection?.id ?? null;
  if (connectionId !== null && id !== connectionId) resetKnowledge();
  connectionId = id;
  if (!isFacade(api)) root = api;
  // A facade of a graph no longer shown (a view about to be replaced): reads are still the shown graph's.
  const stale = isFacade(api) && api.knowledgeGraphId !== knowledgeStore.getState().graphId && root !== null;
  client = scoped(stale ? root! : api);
  return client;
}

// ---------------------------------------------------------------------------
// The graph shown, remembered per connection
// ---------------------------------------------------------------------------

const rememberedKey = (): string => `orquester:knowledge-graph:${connectionId ?? ""}`;

/** The graph this client last showed on this connection, when that is still a graph id (checked against the list by the caller). */
function rememberedGraphId(): string | null {
  try {
    const raw = globalThis.localStorage?.getItem(rememberedKey());
    return typeof raw === "string" && KNOWLEDGE_GRAPH_ID_PATTERN.test(raw) ? raw : null;
  } catch {
    return null;
  }
}

function rememberGraphId(graphId: string): void {
  try {
    globalThis.localStorage?.setItem(rememberedKey(), graphId);
  } catch {
    // Storage is unavailable (private mode, quota): the default graph is shown next time.
  }
}

// ---------------------------------------------------------------------------
// Loads
// ---------------------------------------------------------------------------

/** Read the status; rejects with the request's error (also kept in `statusError`). */
export async function loadKnowledgeStatus(api: KnowledgeApi): Promise<void> {
  const graph = adopt(api);
  const gen = generation;
  const mine = ++seq.status;
  try {
    const status = await graph.getKnowledgeStatus();
    if (gen !== generation || mine !== seq.status) return;
    knowledgeStore.setState({ status, statusError: null });
  } catch (error) {
    if (gen === generation && mine === seq.status) knowledgeStore.setState({ statusError: error });
    throw error;
  }
}

async function readCollections(api: KnowledgeApi): Promise<void> {
  const gen = generation;
  const mine = ++seq.collections;
  try {
    const collections = await api.listKnowledgeCollections();
    if (gen !== generation || mine !== seq.collections) return;
    knowledgeStore.setState({ collections, collectionsError: null });
  } catch (error) {
    if (gen === generation && mine === seq.collections) knowledgeStore.setState({ collectionsError: error });
    throw error;
  }
}

/**
 * Read the collections. Calls while a read is in flight coalesce into one more
 * read after it (whose answer then reflects every change before the call).
 */
export function loadKnowledgeCollections(api: KnowledgeApi): Promise<void> {
  api = adopt(api);
  if (collectionsInFlight) {
    collectionsAgain = true;
    return collectionsInFlight;
  }
  // A reset or another graph shown lets go of this run: it then reads no more and clears nothing.
  let run!: Promise<void>;
  run = (async () => {
    try {
      await readCollections(api);
      while (collectionsAgain && collectionsInFlight === run) {
        collectionsAgain = false;
        await readCollections(api);
      }
    } finally {
      if (collectionsInFlight === run) {
        collectionsInFlight = null;
        collectionsAgain = false;
      }
    }
  })();
  collectionsInFlight = run;
  return run;
}

/** The shown graph's status and collections. Rejects with the first failure. */
async function loadShownGraph(api: KnowledgeApi): Promise<void> {
  const results = await Promise.allSettled([loadKnowledgeStatus(api), loadKnowledgeCollections(api)]);
  const failed = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
  if (failed) throw failed.reason;
}

/**
 * Whether a refused request means the daemon has no such route (one that
 * predates it): a 404 without a knowledge error code. A refusal the knowledge
 * routes made themselves (`KNOWLEDGE_NOT_FOUND`, …) carries one.
 */
export function isMissingRoute(error: unknown): boolean {
  if (errorStatus(error) !== 404) return false;
  const body = (error as { body?: unknown }).body;
  const inner = body && typeof body === "object" ? ((body as { error?: unknown }).error ?? body) : null;
  const code = inner && typeof inner === "object" ? (inner as { code?: unknown }).code : undefined;
  return !(typeof code === "string" && code.startsWith("KNOWLEDGE_"));
}

/**
 * Read the graphs through the whole client and settle which one is shown: the one shown now while
 * it still exists, else the one remembered for this connection, else the daemon's default. A
 * daemon that predates graphs (no such route) leaves `graphs` null and shows its one knowledge
 * base. Answers whether the graph shown changed. Rejects with any other failure (also kept in
 * `graphsError`).
 */
export async function loadKnowledgeGraphs(api: KnowledgeApi): Promise<boolean> {
  adopt(api);
  const whole = root;
  if (!whole?.listKnowledgeGraphs) return false;
  const gen = generation;
  const mine = ++seq.graphs;
  let graphs: KnowledgeGraphsResponse | null;
  try {
    graphs = await whole.listKnowledgeGraphs();
  } catch (error) {
    if (gen !== generation || mine !== seq.graphs) return false;
    if (!isMissingRoute(error)) {
      knowledgeStore.setState({ graphsError: error });
      throw error;
    }
    graphs = null;
  }
  if (gen !== generation || mine !== seq.graphs) return false;
  const before = knowledgeStore.getState().graphId;
  const exists = (id: string | null): id is string => id !== null && graphs !== null && graphs.graphs.some((graph) => graph.id === id);
  const remembered = rememberedGraphId();
  const graphId = graphs === null ? null : exists(before) ? before : exists(remembered) ? remembered : graphs.defaultGraphId;
  knowledgeStore.setState({ graphs, graphsError: null });
  if (graphId === before) return false;
  show(graphId);
  return true;
}

/** Show `graphId`: its status and collections start unread, and reads in flight for the graph shown before are dropped. */
function show(graphId: string | null): void {
  seq.status += 1;
  seq.collections += 1;
  collectionsInFlight = null;
  collectionsAgain = false;
  knowledgeStore.setState((state) => ({
    graphId,
    status: null,
    statusError: null,
    collections: null,
    collectionsError: null,
    changedEntryIds: null,
    entriesRevision: state.entriesRevision + 1,
    graphRevision: state.graphRevision + 1
  }));
  if (root) client = scoped(root);
}

/**
 * The graphs, then the shown graph's status and collections — as on connect and when the plugin
 * turns on, and the view's own retries. Rejects with the first failure.
 */
export async function loadKnowledge(api: KnowledgeApi): Promise<void> {
  let graphsFailed: unknown = null;
  await loadKnowledgeGraphs(api).catch((error: unknown) => {
    graphsFailed = error;
  });
  await loadShownGraph(api);
  if (graphsFailed !== null) throw graphsFailed;
}

/**
 * Show another graph in the Knowledge tab (remembered for this connection) and read it. A graph
 * that is not in the list is ignored. Rejects with the read's first failure.
 */
export async function selectKnowledgeGraph(api: KnowledgeApi, graphId: string): Promise<void> {
  adopt(api);
  const state = knowledgeStore.getState();
  if (!state.graphs?.graphs.some((graph) => graph.id === graphId)) return;
  rememberGraphId(graphId);
  if (state.graphId === graphId) return;
  show(graphId);
  if (root) await loadShownGraph(root);
}

const quietly = (promise: Promise<unknown>): void => void promise.catch(() => undefined);

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

function bumpEntries(ids: readonly string[] | null): void {
  knowledgeStore.setState((state) => ({ entriesRevision: state.entriesRevision + 1, changedEntryIds: ids }));
}

function bumpGraph(): void {
  knowledgeStore.setState((state) => ({ graphRevision: state.graphRevision + 1 }));
}

/**
 * Whether an event is about the graph shown. The daemon sends the default graph's status and
 * changes as the events a client from before graphs knows (`defaultGraphEvent`) and every other
 * graph's as their own; each names its graph. An event that names none is a daemon's that
 * predates graphs: its one knowledge base, which is what is shown.
 */
function aboutShownGraph(graphId: string | undefined, defaultGraphEvent: boolean): boolean {
  const shown = knowledgeStore.getState().graphId;
  if (graphId === undefined || shown === null) return defaultGraphEvent;
  return graphId === shown;
}

/** A graph's line in the list follows its status (counts, linking, tokens), whichever graph is shown. */
function patchGraph(status: KnowledgeStatus): void {
  const graphs = knowledgeStore.getState().graphs;
  if (!graphs || status.graphId === undefined || !graphs.graphs.some((graph) => graph.id === status.graphId)) return;
  knowledgeStore.setState({
    graphs: {
      ...graphs,
      graphs: graphs.graphs.map((graph) =>
        graph.id === status.graphId
          ? { ...graph, entries: status.entries, concepts: status.concepts, collections: status.collections, failedEntries: status.failedEntries, linking: status.linking, tokens: status.tokens }
          : graph
      )
    }
  });
}

/** The graphs changed (one created, renamed, switched, deleted): read the list; a shown graph that is gone gives way to the default. */
function graphsChanged(): void {
  const whole = root;
  if (!whole) return;
  quietly(
    loadKnowledgeGraphs(whole).then((moved) => {
      if (moved && root === whole) return loadShownGraph(whole);
    })
  );
}

/** One `KNOWLEDGE_CHANNEL` event (the app store routes them here). A malformed payload is ignored. */
export function applyKnowledgeEvent(event: EventMessage): void {
  if (event.type === KNOWLEDGE_GRAPHS_EVENT) {
    graphsChanged();
    return;
  }
  if (event.type === KNOWLEDGE_STATUS_EVENT || event.type === KNOWLEDGE_GRAPH_STATUS_EVENT) {
    const status = parseKnowledgeStatus(event.payload);
    if (!status) return;
    patchGraph(status);
    if (!aboutShownGraph(status.graphId, event.type === KNOWLEDGE_STATUS_EVENT)) return;
    // Newer than any read in flight: that read's answer is dropped.
    seq.status += 1;
    knowledgeStore.setState({ status, statusError: null });
    return;
  }
  if (event.type !== KNOWLEDGE_CHANGED_EVENT && event.type !== KNOWLEDGE_GRAPH_CHANGED_EVENT) return;
  const change = parseKnowledgeChangedEvent(event.payload);
  if (!change) return;
  // Another graph's entries and collections are read when it is shown.
  if (!aboutShownGraph(change.graphId, event.type === KNOWLEDGE_CHANGED_EVENT)) return;
  const entriesChanged = change.entryIds !== undefined;
  if (entriesChanged) bumpEntries(change.entryIds!.length > 0 ? change.entryIds! : null);
  // Entries relabelled or deleted (anywhere: `collections` comes with them) recolour or drop
  // concepts at once, as this client's own edits do; a linking run reloads the graph.
  if (change.graph || (entriesChanged && change.collections)) bumpGraph();
  // Entry changes move collection counts (added, relabelled, deleted).
  if ((change.collections || entriesChanged) && client) quietly(loadKnowledgeCollections(client));
}

// ---------------------------------------------------------------------------
// Mutations (no optimistic writes: each refetches what it changed)
// ---------------------------------------------------------------------------

/**
 * Run `call`, then refetch; rejects with the call's error (an ApiError carrying `{ code, message }`).
 * `after.done` runs once the call succeeded and before anything refetches, so a view can let go of
 * what the call removed first.
 */
async function mutate(
  api: KnowledgeApi,
  /** The edit, made through the shown graph's calls (whichever client the caller holds). */
  call: (graph: KnowledgeApi) => Promise<unknown>,
  after: { entries?: readonly string[] | null; graph?: boolean; done?: () => void }
): Promise<void> {
  const graph = adopt(api);
  const gen = generation;
  const shown = knowledgeStore.getState().graphId;
  await call(graph);
  // Another connection, or another graph shown meanwhile: what this call changed is read when it is shown again.
  if (gen !== generation || knowledgeStore.getState().graphId !== shown) return;
  after.done?.();
  if (after.entries !== undefined) bumpEntries(after.entries);
  if (after.graph) bumpGraph();
  await loadKnowledgeCollections(api).catch(() => undefined);
}

export function createKnowledgeCollection(api: KnowledgeApi, req: CreateKnowledgeCollectionRequest): Promise<void> {
  return mutate(api, (graph) => graph.createKnowledgeCollection(req), {});
}

export function updateKnowledgeCollection(api: KnowledgeApi, id: string, req: UpdateKnowledgeCollectionRequest): Promise<void> {
  return mutate(api, (graph) => graph.updateKnowledgeCollection(id, req), {});
}

/**
 * Its entries lose the label (those with no other collection become Unfiled), so entry lists and the
 * graph's colours move too. `onDeleted` runs once it is gone and before those refetch: a view
 * filtered to it falls back first, so no read names a collection that no longer exists.
 */
export function deleteKnowledgeCollection(api: KnowledgeApi, id: string, onDeleted?: (id: string) => void): Promise<void> {
  return mutate(api, (graph) => graph.deleteKnowledgeCollection(id), { entries: null, graph: true, ...(onDeleted ? { done: () => onDeleted(id) } : {}) });
}

export function updateKnowledgeEntry(api: KnowledgeApi, id: string, req: UpdateKnowledgeEntryRequest): Promise<void> {
  // Relabelling recolours its concepts at once (collections are not part of the graph).
  return mutate(api, (graph) => graph.updateKnowledgeEntry(id, req), { entries: [id], graph: req.collections !== undefined });
}

export function deleteKnowledgeEntry(api: KnowledgeApi, id: string): Promise<void> {
  return mutate(api, (graph) => graph.deleteKnowledgeEntry(id), { entries: [id], graph: true });
}

/** The kept entry is relabelled (or edited) and the others deleted, so their panels, lists and the graph read again. */
export function mergeKnowledgeEntries(api: KnowledgeApi, req: KnowledgeMergeRequest): Promise<void> {
  return mutate(api, (graph) => graph.mergeKnowledgeEntries(req), { entries: req.ids, graph: true });
}

/** The concept-merge routes (phase 2) — `ApiClient` satisfies it. */
export interface KnowledgeConceptMergeApi extends KnowledgeApi {
  undoKnowledgeConceptMerge(id: string): Promise<unknown>;
}

/**
 * Undo one automatic concept merge, then read the status (Settings → Plugins shows its merges count).
 * No local graph bump and no collections read: the daemon's `knowledge.changed { graph }` reloads the
 * graph and every panel showing a concept, and the collections did not change.
 */
export async function undoKnowledgeConceptMerge(api: KnowledgeConceptMergeApi, id: string): Promise<void> {
  const graph = adopt(api) as KnowledgeConceptMergeApi;
  const gen = generation;
  await graph.undoKnowledgeConceptMerge(id);
  if (gen !== generation) return;
  await loadKnowledgeStatus(api).catch(() => undefined);
}

// ---------------------------------------------------------------------------
// Graphs (the user's: created, changed and deleted in the Knowledge tab)
// ---------------------------------------------------------------------------

/** A graph the daemon just made (created or imported): read the list and show it. */
async function showNewGraph(api: KnowledgeGraphsApi, gen: number, made: KnowledgeGraphView): Promise<void> {
  if (gen !== generation) return;
  await loadKnowledgeGraphs(api).catch(() => undefined);
  if (gen !== generation) return;
  // The list read here may have given way to the one the daemon's `knowledge.graphs` event asked
  // for, still in flight: the new graph is listed from its own answer meanwhile, so it can be shown.
  const graphs = knowledgeStore.getState().graphs;
  if (graphs && !graphs.graphs.some((graph) => graph.id === made.id)) {
    knowledgeStore.setState({ graphs: { ...graphs, graphs: [...graphs.graphs, made] } });
  }
  await selectKnowledgeGraph(api, made.id).catch(() => undefined);
}

/** Create a graph, read the list, and show the new graph. Rejects with the call's error (`{ code, message }`). */
export async function createKnowledgeGraph(api: KnowledgeGraphsApi, req: CreateKnowledgeGraphRequest): Promise<KnowledgeGraphView> {
  adopt(api);
  const gen = generation;
  const created = await api.createKnowledgeGraph(req);
  await showNewGraph(api, gen, created);
  return created;
}

/**
 * The graph calls plus a graph's file: exported from one Orquester, imported on another as a new
 * graph, or as an update of the copy already there.
 */
export interface KnowledgeGraphFilesApi extends KnowledgeGraphsApi {
  exportKnowledgeGraph(id: string, signal?: AbortSignal, onProgress?: (received: number, total: number | null) => void): Promise<ArrayBuffer>;
  importKnowledgeGraph(data: BinaryBody, onProgress?: (sent: number, total: number) => void): Promise<ImportKnowledgeGraphResult>;
  applyKnowledgeGraphUpdate(graphId: string, req: ApplyKnowledgeGraphUpdateRequest): Promise<ApplyKnowledgeGraphUpdateResponse>;
  cancelKnowledgeGraphUpdate(graphId: string, previewId: string): Promise<unknown>;
}

/**
 * Import a graph file: a new graph is read into the list and shown; an update offer changes nothing
 * (the caller shows it). Rejects with the call's error (`{ code, message }`).
 */
export async function importKnowledgeGraph(
  api: KnowledgeGraphFilesApi,
  file: BinaryBody,
  onProgress?: (sent: number, total: number) => void
): Promise<ImportKnowledgeGraphResult> {
  adopt(api);
  const gen = generation;
  const done = await api.importKnowledgeGraph(file, onProgress);
  if (done.kind === "imported") await showNewGraph(api, gen, done.graph);
  return done;
}

/**
 * Apply an update preview to its copy, then read the list and show the copy: its entries, graph,
 * status and collections are read again (it changed wholesale). Rejects with the call's error
 * (`{ code, message }`: the copy being linked, the preview expired or out of date).
 */
export async function applyKnowledgeGraphUpdate(api: KnowledgeGraphFilesApi, graphId: string, req: ApplyKnowledgeGraphUpdateRequest): Promise<ApplyKnowledgeGraphUpdateResponse> {
  adopt(api);
  const gen = generation;
  const done = await api.applyKnowledgeGraphUpdate(graphId, req);
  if (gen !== generation) return done;
  if (knowledgeStore.getState().graphId !== graphId) {
    await showNewGraph(api, gen, done.graph);
    return done;
  }
  bumpEntries(null);
  bumpGraph();
  await Promise.allSettled([loadKnowledgeGraphs(api), loadShownGraph(api)]);
  return done;
}

/** Drop an update preview without updating; nothing here changes, and a failure is not reported (it expires on its own). */
export function cancelKnowledgeGraphUpdate(api: KnowledgeGraphFilesApi, graphId: string, previewId: string): void {
  quietly(api.cancelKnowledgeGraphUpdate(graphId, previewId));
}

/** Change a graph's name, description, subject or switch, then read the list. */
export async function updateKnowledgeGraph(api: KnowledgeGraphsApi, id: string, req: UpdateKnowledgeGraphRequest): Promise<void> {
  adopt(api);
  const gen = generation;
  await api.updateKnowledgeGraph(id, req);
  if (gen !== generation) return;
  await loadKnowledgeGraphs(api).catch(() => undefined);
}

/** Delete a graph for good, then read the list: when it was the one shown, the default graph is shown instead. */
export async function deleteKnowledgeGraph(api: KnowledgeGraphsApi, id: string): Promise<void> {
  adopt(api);
  const gen = generation;
  await api.deleteKnowledgeGraph(id);
  if (gen !== generation) return;
  const moved = await loadKnowledgeGraphs(api).catch(() => false);
  if (moved) await loadShownGraph(api).catch(() => undefined);
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

const subscribe = (listener: () => void) => knowledgeStore.subscribe(listener);

/** A slot of the store; the selector must return a value stable between changes. */
export function useKnowledgeState<T>(select: (state: KnowledgeState) => T): T {
  const snapshot = () => select(knowledgeStore.getState());
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

export function useKnowledgeCollections(): KnowledgeCollectionsResponse | null {
  return useKnowledgeState((state) => state.collections);
}
