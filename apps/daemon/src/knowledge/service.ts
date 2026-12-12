/**
 * The Knowledge Graph plugin's daemon service (spec
 * docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md): it composes the modules
 * behind `ports.ts` and owns their lifetimes.
 *
 * - **Always** (cheap): the settings over the plugin record, the runtime tracker, chat visibility,
 *   the session-tools manifest read, the status, and the Agent Profile cache the collection views
 *   read.
 * - **From the first time the plugin is on** (the "opening", kept until the daemon stops): the
 *   store, the in-memory graph, search (BM25, the embedder, the vector cache) and linking
 *   (`linking/service.ts`, built by the `linking` factory with the opening's store and graph; its
 *   store changes are forwarded to it). With the plugin off since boot nothing of it is read. When
 *   the plugin is switched off later the data routes answer 409 `KNOWLEDGE_DISABLED`, linking
 *   pauses itself (a run in flight is cancelled), and the embedder is released: nothing indexes,
 *   embeds or links; the entries stay in memory for the next switch-on.
 * - **Failures never crash the daemon**: a store that cannot be opened leaves the data routes
 *   answering 500 `KNOWLEDGE_ERROR` (retried on the next request) and the status naming the error;
 *   a linking module that cannot be built or started leaves linking paused with the error.
 *
 * Routes ({@link KnowledgeService.registerRoutes}): settings, the data routes, and linking's status,
 * rebuild and worker routes (`routes-linking.ts`; the worker is only ever the stamped agent principal).
 *
 * Updating a copy from a graph file (spec
 * docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md): an import whose
 * file's graph is a copy here is unpacked and compared with it, and the preview is held (one per
 * copy, for `KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS`, dropped at stop) until it is applied or
 * cancelled. Applying refuses a preview whose copy changed since: the preview records the copy's
 * store and a fingerprint of its entries' metadata without their link state and of its collections
 * ({@link copyFingerprint}); any save, edit, delete or collection change moves the fingerprint, and
 * another update (or any reopening) replaces the store. Linking marking entries linked or failed
 * moves neither.
 */

import { createHash, randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import { mkdir, readdir, rm, stat } from "node:fs/promises";
import { dirname, join } from "node:path";
import type { FastifyInstance } from "fastify";
import {
  KNOWLEDGE_CHANGED_EVENT,
  KNOWLEDGE_CHANNEL,
  KNOWLEDGE_GRAPHS_EVENT,
  KNOWLEDGE_GRAPH_CHANGED_EVENT,
  KNOWLEDGE_GRAPHS_MAX,
  KNOWLEDGE_GRAPH_STATUS_EVENT,
  KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS,
  KNOWLEDGE_STATUS_EVENT,
  MAX_UPLOAD_BYTES,
  knowledgeGraphFileName,
  type ApplyKnowledgeGraphUpdateRequest,
  type ApplyKnowledgeGraphUpdateResponse,
  type CreateKnowledgeGraphRequest,
  type ImportKnowledgeGraphResponse,
  type KnowledgeChangedEvent,
  type KnowledgeGraphPrompts,
  type KnowledgeGraphUpdateOffer,
  type KnowledgeGraphView,
  type KnowledgeGraphsResponse,
  type KnowledgeLinkingState,
  type KnowledgeStatus,
  type SessionOwner,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";
import {
  KNOWLEDGE_ROOT_GRAPH_ID,
  knowledgeClusterLabelsPath,
  knowledgeConceptFamiliesPath,
  knowledgeConceptMergesPath,
  knowledgeCollectionsPath,
  knowledgeConceptSummariesPath,
  knowledgeEntriesDir,
  knowledgeGraphBaselinePath,
  knowledgeGraphDir,
  knowledgeGraphRecordPath,
  knowledgeGraphTransferPath,
  knowledgeIndexDir,
  knowledgeStatePath,
  parseKnowledgeCollectionsConfig,
  readKnowledgeLinkingState
} from "@orquester/config";

import { profileKnowledgeSelection, profilesForCollection } from "../session-profiles/knowledge.ts";
import type { SessionProfileStore } from "../session-profiles/store.ts";
import type { ManifestKnowledge } from "../session-tools/manifest.ts";
import { KNOWLEDGE_ROOT_GRAPH_NAME, KnowledgeGraphRegistry, type KnowledgeGraphEntry } from "./graphs.ts";
import { KnowledgeRuntimeTracker, type KnowledgeRuntimeTrackerOptions } from "./install/runtime.ts";
import type { KnowledgeLinkGraphView } from "./linking/context.ts";
import { graphSystemPrompt } from "./linking/prompts.ts";
import type { KnowledgeLinkingOptions, KnowledgeLinkingService, KnowledgeLinkingSnapshot } from "./linking/service.ts";
import { KnowledgeLinkingTurn } from "./linking/turn.ts";
import type { KnowledgePairChecksPort, KnowledgeRoundTaskSource, KnowledgeRuntimePort, KnowledgeSettingsPort } from "./ports.ts";
import { registerKnowledgeDataRoutes, type KnowledgeGraphRequest, type KnowledgeRequestContext } from "./routes-data.ts";
import { registerKnowledgeGraphRoutes } from "./routes-graphs.ts";
import { buildKnowledgeStatus, registerKnowledgeLinkingRoutes, type KnowledgeLinkingRouteService, type KnowledgeStatusCounts } from "./routes-linking.ts";
import { KnowledgeClusterLabels, type ClusterDescription } from "./search/cluster-labels.ts";
import { ConceptMergeCheckSource } from "./search/concept-merge-checks.ts";
import { KnowledgeConceptMerges, conceptThresholdsFor } from "./search/concept-merges.ts";
import { conceptAttributions } from "./search/concept-attribution.ts";
import { KnowledgeConceptFamilies } from "./search/concept-families.ts";
import { KnowledgeConceptFamilySummaries } from "./search/concept-family-summaries.ts";
import { KnowledgeConceptSummaries } from "./search/concept-summaries.ts";
import { findContradictions } from "./search/contradictions.ts";
import { runtimeEmbedderSource, type KnowledgeEmbedderSource } from "./search/embedder.ts";
import { KnowledgeGraph } from "./search/graph.ts";
import { KnowledgeSearch } from "./search/search.ts";
import { knowledgeScope } from "./search/visibility.ts";
import { registerKnowledgeSettingsRoutes } from "./settings-routes.ts";
import { KnowledgeSettingsService, type KnowledgeSettingsAccounts, type KnowledgeSettingsPlugins } from "./settings.ts";
import { KnowledgeError } from "./store/errors.ts";
import { readTextOrNull } from "./store/fs.ts";
import { KnowledgeStore } from "./store/store.ts";
import { baselineOf, readGraphBaseline, writeGraphBaseline } from "./transfer/baseline.ts";
import { peekGraphFile, unpackGraphFile, writeGraphFile } from "./transfer/graph-file.ts";
import { buildUpdatedGraph } from "./transfer/update-build.ts";
import type { HeldKnowledgeGraphUpdate } from "./transfer/update-plan.ts";
import { collectionIdForCopy, computeUpdatePreview } from "./transfer/update-preview.ts";
import {
  createKnowledgeForSession,
  knowledgeGraphAccess,
  KnowledgeSessionVisibility,
  ownerKindOf,
  type KnowledgeChatAccess,
  type KnowledgeGraphAccess
} from "./visibility.ts";

/** An entry id (`ke_…`) or a collection id (`kc_…`): ids that name their graph, being unique across graphs. */
const ENTRY_OR_COLLECTION_ID = /^k[ec]_[a-z0-9]+$/;

/** How long the Agent Profile read behind the collection views is reused (profile events clear it at once). */
export const KNOWLEDGE_PROFILES_CACHE_MS = 60_000;

type Logger = Pick<Console, "warn" | "error">;

/** The `/events` broadcaster (`Broadcaster` satisfies it). */
export interface KnowledgePublisher {
  publish(channel: string, type: string, payload: unknown): void;
}

/**
 * What the service runs of the linking module. `KnowledgeLinkingService` is it. `pairChecks` and
 * `gapQueued` are phase 2's seams for insights (the spec's "Shared seams").
 */
export type KnowledgeLinking = KnowledgeLinkingRouteService &
  Pick<KnowledgeLinkingService, "start" | "stop" | "status" | "entriesChanged" | "events" | "gapQueued"> & {
    readonly pairChecks: KnowledgePairChecksPort;
    /** Runs a task while no linking run starts on the graph, refusing while one is recorded (an export). Absent: nothing links. */
    withoutRuns?<T>(task: () => Promise<T>): Promise<T>;
    /** The graph is being deleted: cancel the run or round in flight and end their chats, then stop. Absent: `stop`. */
    discard?(): Promise<void>;
  };

/** Builds one graph's linking module, with that graph's store and concept graph (`KnowledgeLinkingOptions`). */
export type KnowledgeLinkingFactory = (ports: {
  /** The graph's id and its own directory (`KnowledgeLinkingOptions.graphDir`). */
  graphId: string;
  graphDir: string;
  /** The turn the graphs' linking modules share (`KnowledgeLinkingOptions.turn`). */
  turn: NonNullable<KnowledgeLinkingOptions["turn"]>;
  /** The prompt worker chats are shown for this graph's myKG tasks (`KnowledgeLinkingOptions.systemPromptFor`); absent: myKG's own. */
  systemPromptFor?: (system: string) => string;
  store: KnowledgeStore;
  graph: KnowledgeGraph;
  runtime: KnowledgeRuntimePort;
  settings: KnowledgeSettingsPort;
  /** Search and the concept graph as phase 2 linking reads them (`linkGraphView`). */
  graphView: KnowledgeLinkGraphView;
  /** LLM work for linking's idle rounds: concept merge checks, cluster names and concept summaries (`KnowledgeLinkingOptions.roundTasks`). */
  roundTasks: readonly KnowledgeRoundTaskSource[];
}) => KnowledgeLinking;

/** An embedder source over a runtime (the gated one: null while the plugin is off). */
export type KnowledgeEmbedderSourceFactory = (runtime: KnowledgeRuntimePort) => KnowledgeEmbedderSource & { dispose?(): Promise<void> };

/** What the daemon records about one session now. */
export interface KnowledgeSessionInfo {
  /** Its Agent Profile; null or absent = Global (what a chat whose profile was deleted becomes at its next start). */
  profileId?: string | null;
  /** `SessionSummary.owner`: a workflow's, or the plugin's own indexer chats' `{kind: "knowledge-indexer", runId}`. */
  owner?: SessionOwner;
}

export interface KnowledgeServiceOptions {
  /** The appdir base (`paths.baseDir`); every path comes from the `packages/config` helpers. */
  appdir: string;
  /** `PluginsService`: the plugin record (switch, settings, runtime version) and its `"changed"` events. */
  plugins: KnowledgeSettingsPlugins & KnowledgeRuntimeTrackerOptions["plugins"];
  /** `AgentAccountsService`: the indexing policy's accounts are checked to be Claude accounts. */
  accounts: KnowledgeSettingsAccounts;
  /** The session's record now (its tab), or null for a session the daemon does not know (it sees nothing). */
  session(sessionId: string): KnowledgeSessionInfo | null;
  /** The Agent Profiles' store: each chat's ticked collections, and the profiles per collection. */
  profiles: Pick<SessionProfileStore, "list" | "read">;
  /** Subscribe to Agent Profile changes and deletions (by profile id); answers the unsubscribe. */
  onProfileChange?(listener: (profileId: string) => void): () => void;
  /** The `/events` broadcaster. */
  publisher: KnowledgePublisher;
  /**
   * The knowledge tools a chat is advertised may have changed (the plugin was switched, a collection
   * was created, renamed or deleted, a profile's collections changed): push every open chat's manifest.
   */
  toolsChanged?(): void;
  /** Linking. Absent (tests of the rest): linking stays paused ("not built") and ignores changes. */
  linking?: KnowledgeLinkingFactory;
  /** Overrides the runtime tracker (tests). */
  runtime?: KnowledgeRuntimePort;
  /** Overrides the ONNX embedder over the runtime (tests pass a fake). */
  embedders?: KnowledgeEmbedderSourceFactory;
  logger?: Logger;
}

/** One graph's modules, open from the first switch-on (or the graph's creation) until the daemon stops or the graph is deleted. */
interface Opening {
  graphId: string;
  /** The graph's own directory. */
  dir: string;
  store: KnowledgeStore;
  graph: KnowledgeGraph;
  search: KnowledgeSearch;
  linking: KnowledgeLinking;
  /** The concept graph's revision last announced (`knowledge.changed {graph: true}` when it moves). */
  graphRevision: number;
  /**
   * The contradicting entry pairs (graph and pair checks, every entry) as last announced: a pair
   * check that changes them announces `knowledge.changed {graph: true}` (insights, edges, panels).
   */
  contradictionsKey: string | null;
  /** Automatic concept merges over the graph (phase 2 spec, "Concept merges"). */
  conceptMerges: KnowledgeConceptMerges;
  /** LLM topic names of similarity clusters (`search/cluster-labels.ts`). */
  clusterLabels: KnowledgeClusterLabels;
  unsubscribe: (() => void)[];
}

type ProfilesByCollection = Map<string, { id: string; name: string }[]>;

/** An update preview held for its update (see the header). */
interface HeldPreview {
  held: HeldKnowledgeGraphUpdate;
  /** What the copy's record takes from the file. */
  record: { description: string; subject: string; prompts: KnowledgeGraphPrompts };
  /** The copy's store when the preview was made: another update, or any reopening, replaces it. */
  store: KnowledgeStore;
  /** {@link copyFingerprint} of that store when the preview was made. */
  fingerprint: string;
  timer: ReturnType<typeof setTimeout>;
}

/**
 * What a preview must still find in its copy: every entry's metadata but its link state (a save or
 * delete changes the set, an edit its fields, `updatedAt` and hash) and every collection record.
 * Read from memory, where a change lands once it is written.
 */
function copyFingerprint(store: Pick<KnowledgeStore, "listMeta" | "listCollections">): string {
  const hash = createHash("sha256");
  const metas = [...store.listMeta()].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  for (const { linkState: _linkState, ...meta } of metas) hash.update(JSON.stringify(meta)).update("\n");
  hash.update(JSON.stringify(store.listCollections()));
  return hash.digest("hex");
}

/** Today's refusal of a graph file whose graph is already here (and the one a client that cannot show an update gets). */
function alreadyHere(holder: KnowledgeGraphEntry): KnowledgeError {
  return new KnowledgeError("KNOWLEDGE_GRAPH_EXISTS", `This graph is already on this server: its documents are in the graph "${holder.info.name}". A graph file is imported once.`);
}

/** Whether a graph's state on disk records a linking run (one a linking module that is not running would resume). */
/**
 * Refused when the copy holds documents or collection records this build cannot read: an update
 * would replace the copy's directory, and what it cannot read it could neither keep nor show.
 */
async function assertCopyReadable(appdir: string, copy: KnowledgeGraphEntry, readable: number): Promise<void> {
  const names = (await readdir(knowledgeEntriesDir(appdir, copy.dir)).catch(() => [] as string[])).filter((name) => /^ke_[a-z0-9]{12}\.md$/.test(name));
  let rejected = 0;
  const text = await readTextOrNull(knowledgeCollectionsPath(appdir, copy.dir)).catch(() => null);
  if (text !== null) {
    try {
      rejected = parseKnowledgeCollectionsConfig(JSON.parse(text)).rejected.length;
    } catch {
      rejected = 1;
    }
  }
  if (names.length > readable || rejected > 0) {
    throw new KnowledgeError(
      "KNOWLEDGE_INVALID",
      `The graph "${copy.info.name}" holds documents or collections this Orquester cannot read (written by a newer one?), so it cannot be updated from a file. Update Orquester first.`
    );
  }
}

/** The unpacked file of a held update still holds every entry the plan names (nothing dropped it meanwhile). */
async function assertUnpackedWhole(appdir: string, held: HeldKnowledgeGraphUpdate): Promise<void> {
  const names = new Set(await readdir(knowledgeEntriesDir(appdir, held.dir)).catch(() => [] as string[]));
  if (!held.plan.fileEntryIds.every((id) => names.has(`${id}.md`))) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", UPDATE_GONE_MESSAGE);
}

async function exists(path: string): Promise<boolean> {
  return stat(path).then(
    () => true,
    () => false
  );
}

async function runRecorded(statePath: string): Promise<boolean> {
  const text = await readTextOrNull(statePath).catch(() => null);
  if (text === null) return false;
  try {
    return readKnowledgeLinkingState(JSON.parse(text)).state.currentRun !== null;
  } catch {
    return false;
  }
}

const DISABLED_MESSAGE = "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.";
const UPDATE_GONE_MESSAGE = "This update is no longer available. Import the file again.";

const NO_TOKENS: KnowledgeStatus["tokens"] = { week: { in: 0, out: 0 }, total: { in: 0, out: 0 } };

/** Pair checks while no linking module checks pairs: none, and never a change. */
const NO_PAIR_CHECKS: KnowledgePairChecksPort = {
  all: () => [],
  get: () => null,
  onChange: () => () => {}
};

/**
 * What phase 2 linking reads of search and the concept graph (`linking/context.ts`): the vector
 * index of the moment, an entry's concepts, and the concepts a `contradicts` edge joins (unscoped:
 * linking sees every entry).
 */
export function linkGraphView(
  store: Pick<KnowledgeStore, "listCollections">,
  graph: KnowledgeGraph,
  search: Pick<KnowledgeSearch, "vectorIndex" | "vectorsIdle">,
  concepts?: Pick<KnowledgeConceptMerges, "vectors">
): KnowledgeLinkGraphView {
  const everything = () => knowledgeScope({ kind: "all" }, store.listCollections().map((collection) => collection.id));
  return {
    vectors: () => search.vectorIndex(),
    vectorsSettled: () => search.vectorsIdle(),
    graphRevision: () => graph.contentRevision(),
    // Concept vectors of a calibrated model only (what their closeness means is known).
    ...(concepts
      ? {
          conceptVector: (conceptId: string) => {
            const set = concepts.vectors.current();
            return set && conceptThresholdsFor(set.modelId) ? (set.vectors.get(conceptId) ?? null) : null;
          }
        }
      : {}),
    conceptsOf: (entryId) => graph.conceptsOfEntry(entryId, everything()),
    sameQuestion: (a, b) => graph.sameQuestion(a, b),
    // The graph's adjacency, not a concept detail (which also ranks similar concepts): read per concept of every linked entry.
    contradicting: (conceptId) => {
      const scope = everything();
      const self = graph.canonicalConceptId(conceptId);
      const out = new Set<string>();
      for (const edge of graph.visibleEdgesOfType("contradicts", scope, [self])) {
        const other = graph.conceptRef(edge.from === self ? edge.to : edge.from, scope);
        if (other) out.add(other.id);
      }
      return [...out];
    }
  };
}

/** Concept types that name a thing rather than a topic: a cluster name must not be one of them alone. */
const ENTITY_CONCEPT_TYPES: ReadonlySet<string> = new Set([
  "person",
  "organization",
  "company",
  "product",
  "tool",
  "app",
  "platform",
  "platformapi",
  "aiservice",
  "channel",
  "agentskill",
  "storefront"
]);
/** Concept types left out of a cluster's shown concepts (who wrote it, not what it is about). */
const AUTHOR_CONCEPT_TYPES: ReadonlySet<string> = new Set(["person", "organization", "company"]);

/**
 * A similarity cluster as its naming task shows it (`cluster-labels.ts`): member titles in the order
 * given (most central first) with syntheses last (hub notes that cite every topic), the concepts at
 * least two members share (by count; authors left out), and the names the label must not be alone
 * (authors, handles, entity concepts).
 */
export function describeCluster(
  store: Pick<KnowledgeStore, "getMeta">,
  graph: Pick<KnowledgeGraph, "conceptsOfEntry">,
  memberIds: readonly string[],
  scope: ReturnType<typeof knowledgeScope>
): ClusterDescription | null {
  const titles: string[] = [];
  const later: string[] = [];
  const forbidden = new Set<string>();
  const counts = new Map<string, { name: string; type: string; count: number }>();
  for (const id of memberIds) {
    const meta = store.getMeta(id);
    if (!meta) continue;
    (meta.kind === "synthesis" ? later : titles).push(meta.title);
    if (meta.author) forbidden.add(meta.author);
    if (meta.handle) forbidden.add(meta.handle);
    for (const concept of graph.conceptsOfEntry(id, scope)) {
      const type = concept.type.toLowerCase();
      if (ENTITY_CONCEPT_TYPES.has(type)) forbidden.add(concept.name);
      if (AUTHOR_CONCEPT_TYPES.has(type)) continue;
      const seen = counts.get(concept.id);
      if (seen) seen.count += 1;
      else counts.set(concept.id, { name: concept.name, type: concept.type, count: 1 });
    }
  }
  titles.push(...later);
  if (titles.length === 0) return null;
  const concepts = [...counts.values()]
    .filter((c) => c.count >= 2)
    .sort((a, b) => b.count - a.count || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
    .map(({ name, type }) => ({ name, type }));
  return { titles, concepts, forbidden: [...forbidden] };
}

/** Linking when none is built (tests) or building it failed: paused, with the reason; ignores changes. */
class NoLinking implements KnowledgeLinking {
  readonly events = new EventEmitter<{ status: [] }>();
  readonly pairChecks = NO_PAIR_CHECKS;

  constructor(
    private readonly settings: KnowledgeSettingsPort,
    private readonly message: string
  ) {}

  async start(): Promise<void> {}
  async stop(): Promise<void> {}
  entriesChanged(): void {}

  gapQueued(): ReadonlySet<string> {
    return new Set();
  }

  status(): KnowledgeLinkingState {
    if (!this.settings.enabled()) return { state: "paused", reason: "plugin-off", message: "The Knowledge Graph plugin is off.", resumesAt: null, pendingEntries: 0 };
    return { state: "paused", reason: "error", message: this.message, resumesAt: null, pendingEntries: 0 };
  }

  snapshot(): KnowledgeLinkingSnapshot {
    return { linking: this.status(), lastRun: null, recentRuns: [], workers: [], tokens: NO_TOKENS, lastError: null };
  }

  async rebuild(): Promise<{ queued: boolean; running: boolean }> {
    // The runtime is there (the route checked): linking itself failed, an unexpected error.
    throw new KnowledgeError("KNOWLEDGE_ERROR", this.message);
  }

  async rebuildEstimate(): Promise<{ entries: number; tasks: number }> {
    return { entries: 0, tasks: 0 };
  }

  isActiveWorker(): boolean {
    return false;
  }

  async workerNext(): Promise<{ kind: "done"; reason: "run-cancelled" }> {
    return { kind: "done", reason: "run-cancelled" };
  }

  async workerSubmit(): Promise<{ accepted: false; error: string }> {
    return { accepted: false, error: "No linking run is in flight; end your turn." };
  }
}

export class KnowledgeService {
  readonly settings: KnowledgeSettingsService;
  readonly runtime: KnowledgeRuntimePort;
  readonly visibility: KnowledgeSessionVisibility;
  /** `SessionToolsRefreshDeps.knowledgeForSession`. */
  readonly knowledgeForSession: (sessionId: string) => Promise<ManifestKnowledge>;

  private readonly options: KnowledgeServiceOptions;
  private readonly logger: Logger;
  private readonly tracker: KnowledgeRuntimeTracker | null;
  /** The runtime as the embedder sees it: none while the plugin is off, so the model is released. */
  private readonly embedderRuntime: KnowledgeRuntimePort;
  /** The graphs (multiple graphs spec, "Storage"); null until the plugin was first on. */
  private registry: KnowledgeGraphRegistry | null = null;
  /** Each open graph's modules, by graph id. */
  private readonly openings = new Map<string, Opening>();
  /** Why a graph's modules could not be opened, by graph id (retried on the next request for it). */
  private readonly openingErrors = new Map<string, { message: string; at: string }>();
  /** One embedder for every graph, so the model is loaded once. */
  private embedders: (KnowledgeEmbedderSource & { dispose?(): Promise<void> }) | null = null;
  /** One graph does LLM work at a time (`linking/turn.ts`). */
  private readonly turn = new KnowledgeLinkingTurn();
  /** Why the graphs could not be read at all. */
  private openError: { message: string; at: string } | null = null;
  /** Openings (and the closing at stop), one at a time. */
  private chain: Promise<void> = Promise.resolve();
  private readonly unsubscribers: (() => void)[] = [];
  private started = false;
  private stopped = false;
  private stopping: Promise<void> | null = null;
  /** The graphs (or "" for none yet) whose status is about to be published. */
  private readonly statusQueued = new Set<string>();
  /** The plugin switch the chats' manifests were last pushed for. */
  private toolsEnabled: boolean;
  /** The graphs and their collections (ids, names, switches, in order) the chats' manifests were last pushed for. */
  private manifestKey: string | null = null;
  private profiles: { at: number; map: ProfilesByCollection } | null = null;
  private profilesRead: { generation: number; promise: Promise<ProfilesByCollection> } | null = null;
  /** Bumped by every profile event: a read started before it is not cached. */
  private profileGeneration = 0;
  private profileChain: Promise<void> = Promise.resolve();
  /** Update previews held for their update, by preview id: at most one per copy. */
  private readonly previews = new Map<string, HeldPreview>();
  /** Graphs being exported or updated now: an export and an update of one graph never overlap. */
  private readonly transfersOf = new Set<string>();

  constructor(options: KnowledgeServiceOptions) {
    this.options = options;
    this.logger = options.logger ?? console;
    this.settings = new KnowledgeSettingsService({ plugins: options.plugins, accounts: options.accounts, logger: this.logger });
    this.tracker = options.runtime ? null : new KnowledgeRuntimeTracker({ baseDir: options.appdir, plugins: options.plugins, logger: this.logger });
    this.runtime = options.runtime ?? this.tracker!;
    const runtime = this.runtime;
    const settings = this.settings;
    this.embedderRuntime = {
      current: () => (settings.enabled() ? runtime.current() : null),
      onChange: (listener) => {
        const offRuntime = runtime.onChange(() => listener(this.embedderRuntime.current()));
        const offSettings = settings.onChange(() => listener(this.embedderRuntime.current()));
        return () => {
          offRuntime();
          offSettings();
        };
      }
    };
    this.visibility = new KnowledgeSessionVisibility({
      session: (sessionId) => {
        const session = options.session(sessionId);
        if (!session) return null;
        const ownerKind = ownerKindOf(session.owner);
        return { profileId: session.profileId ?? null, ...(ownerKind !== undefined ? { ownerKind } : {}) };
      },
      profileSelection: (profileId) => profileKnowledgeSelection(options.profiles, profileId),
      logger: this.logger
    });
    this.knowledgeForSession = createKnowledgeForSession({
      enabled: () => this.settings.enabled(),
      visibility: this.visibility,
      // The open graphs, in order, each with its collections in the store's order; none while they cannot open.
      graphs: async () => {
        await this.ready().catch(() => null);
        // Asked before the graphs were read (the daemon is still starting): one open graph with no
        // collection named yet, which is what every chat was told then. Tool calls resolve the real
        // graphs when they are made.
        if (this.registry === null) return [{ id: KNOWLEDGE_ROOT_GRAPH_ID, name: KNOWLEDGE_ROOT_GRAPH_NAME, globalChats: true, collections: [] }];
        return this.openGraphs().map(({ entry, opening }) => ({
          id: entry.info.id,
          name: entry.info.name,
          globalChats: entry.info.globalChats,
          collections: opening.store.listCollections()
        }));
      }
    });
    this.toolsEnabled = this.settings.enabled();
  }

  // -------------------------------------------------------------------------
  // Lifecycle
  // -------------------------------------------------------------------------

  /**
   * Follow the plugin record, the runtime and the Agent Profiles, and open the graphs when the
   * plugin is on (each graph's linking then loads its concept graph and resumes). Call after
   * `PluginsService.start` and once the daemon's in-process API exists (linking's worker chats use
   * it). Never rejects.
   */
  async start(): Promise<void> {
    if (this.started || this.stopped) return;
    this.started = true;
    this.unsubscribers.push(this.settings.onChange(() => this.settingsChanged()));
    this.unsubscribers.push(this.runtime.onChange(() => this.publishEveryStatus()));
    const unsubscribeProfiles = this.options.onProfileChange?.((profileId) => this.profileChanged(profileId));
    if (unsubscribeProfiles) this.unsubscribers.push(unsubscribeProfiles);
    await this.tracker?.start().catch((error) => this.logger.warn("knowledge: the runtime state could not be read", error));
    await this.openIfEnabled();
  }

  /** Stop following everything; per graph, linking stops first (its child is stopped, its chats left running), then search and the store; the embedder last. Idempotent; never rejects. */
  stop(): Promise<void> {
    this.stopping ??= (async () => {
      this.stopped = true;
      for (const unsubscribe of this.unsubscribers.splice(0)) unsubscribe();
      this.tracker?.stop();
      this.settings.dispose();
      await this.enqueue(() => this.close());
      await Promise.all([...this.previews.keys()].map((previewId) => this.dropPreview(previewId)));
      await this.profileChain;
    })();
    return this.stopping;
  }

  /** Every opening and profile event queued so far has been handled, and search is idle (tests). */
  async settled(): Promise<void> {
    await this.chain;
    await this.profileChain;
    for (const opening of [...this.openings.values()]) {
      await opening.search.idle();
      await opening.conceptMerges.idle();
    }
  }

  /** The graphs as the registry lists them (the default graph first); none until the plugin was first on. */
  graphs(): KnowledgeGraphEntry[] {
    return this.registry?.list() ?? [];
  }

  /** The graph a request that names none is answered from; null until the plugin was first on. */
  defaultGraphId(): string | null {
    return this.registry?.defaultId() ?? null;
  }

  /** One graph's modules (the default graph's when none is named); null while it is not open. */
  private opening(graphId?: string): Opening | null {
    const id = graphId ?? this.registry?.defaultId();
    return id === undefined ? null : (this.openings.get(id) ?? null);
  }

  /** The open graphs with their records, in the registry's order. */
  private openGraphs(): { entry: KnowledgeGraphEntry; opening: Opening }[] {
    const out: { entry: KnowledgeGraphEntry; opening: Opening }[] = [];
    for (const entry of this.graphs()) {
      const opening = this.openings.get(entry.info.id);
      if (opening) out.push({ entry, opening });
    }
    return out;
  }

  /** A graph's linking module (the default graph's when none is named; null until it opened). */
  linking(graphId?: string): KnowledgeLinking | null {
    return this.opening(graphId)?.linking ?? null;
  }

  /**
   * The LLM pair checks a graph's linking recorded (phase 2 spec, "Pair checks"), for insights: none
   * until the graph opened or without linking. Read it per use: an opening's linking can be replaced.
   */
  pairChecks(graphId?: string): KnowledgePairChecksPort {
    return this.opening(graphId)?.linking.pairChecks ?? NO_PAIR_CHECKS;
  }

  /** Entries link gaps queued for re-linking (an insights gap's `queued`): none until the graph opened. */
  gapQueued(graphId?: string): ReadonlySet<string> {
    return this.opening(graphId)?.linking.gapQueued() ?? new Set();
  }

  /**
   * The graphs, read first if the plugin is on. Throws the refusal the routes answer. No graph has
   * to be open for it: one that cannot be opened must not keep the user from the others, nor from
   * deleting it.
   */
  private async readyGraphs(): Promise<KnowledgeGraphRegistry> {
    if (this.registry === null) await this.openIfEnabled();
    if (this.registry) return this.registry;
    if (!this.settings.enabled() || this.stopped) {
      throw new KnowledgeError("KNOWLEDGE_DISABLED", "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.");
    }
    if (!this.started) throw new KnowledgeError("KNOWLEDGE_BUSY", "The Knowledge Graph plugin is still starting. Try again in a moment.");
    throw new KnowledgeError("KNOWLEDGE_ERROR", `The knowledge base could not be opened (${this.openError?.message ?? "unknown error"}). See the daemon log.`);
  }

  /**
   * One graph's open modules (the default graph's when none is named), opening the graphs first if
   * the plugin is on. Throws the refusal the routes answer.
   */
  private async ready(graphId?: string): Promise<Opening> {
    if (this.registry === null) await this.openIfEnabled();
    const registry = this.registry;
    if (registry) {
      const id = graphId ?? registry.defaultId();
      if (!registry.get(id)) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
      // A graph that could not be opened is tried again by the next request for it.
      if (!this.openings.has(id)) await this.enqueue(() => this.openGraph(id));
      const opening = this.openings.get(id);
      if (opening) return opening;
      if (!registry.get(id)) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
      throw new KnowledgeError("KNOWLEDGE_ERROR", `The knowledge base could not be opened (${this.openingErrors.get(id)?.message ?? "unknown error"}). See the daemon log.`);
    }
    if (!this.settings.enabled() || this.stopped) {
      throw new KnowledgeError("KNOWLEDGE_DISABLED", "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.");
    }
    if (!this.started) throw new KnowledgeError("KNOWLEDGE_BUSY", "The Knowledge Graph plugin is still starting. Try again in a moment.");
    throw new KnowledgeError("KNOWLEDGE_ERROR", `The knowledge base could not be opened (${this.openError?.message ?? "unknown error"}). See the daemon log.`);
  }

  private enqueue(task: () => Promise<void>): Promise<void> {
    const run = this.chain.then(task);
    this.chain = run.catch((error) => this.logger.error("knowledge: opening or closing the knowledge base failed", error));
    return this.chain;
  }

  /** Runs `task` on the queue graphs open and close on; answers what it answers, throws what it throws. */
  private async onQueue<T>(task: () => Promise<T>): Promise<T> {
    let outcome: { value: T } | { error: unknown } | null = null;
    await this.enqueue(async () => {
      try {
        outcome = { value: await task() };
      } catch (error) {
        outcome = { error };
      }
    });
    const settled = outcome as { value: T } | { error: unknown } | null;
    if (settled === null) throw new KnowledgeError("KNOWLEDGE_ERROR", "The knowledge base could not do this. See the daemon log.");
    if ("error" in settled) throw settled.error;
    return settled.value;
  }

  private openIfEnabled(): Promise<void> {
    return this.enqueue(async () => {
      if (this.started && !this.stopped && this.registry === null && this.settings.enabled()) await this.open();
    });
  }

  /** Read the graphs and open each one's modules. */
  private async open(): Promise<void> {
    let registry: KnowledgeGraphRegistry;
    try {
      registry = await KnowledgeGraphRegistry.open({ appdir: this.options.appdir, logger: this.logger });
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (this.openError?.message !== message) this.logger.error(`knowledge: the knowledge base could not be opened (${message})`);
      this.openError = { message, at: new Date().toISOString() };
      this.publishStatus("");
      return;
    }
    this.registry = registry;
    this.openError = null;
    this.embedders = (this.options.embedders ?? ((runtime) => runtimeEmbedderSource(runtime)))(this.embedderRuntime);
    for (const entry of registry.list()) await this.openGraph(entry.info.id);
    this.manifestKey = this.manifestKeyNow();
    // The collection and graph views read it; profile events then keep it current.
    void this.readProfiles().catch(() => undefined);
  }

  /** Open one graph's modules (no-op when open, gone, or the service stopped); a failure is kept as its error. */
  private async openGraph(graphId: string): Promise<void> {
    const entry = this.registry?.get(graphId);
    if (!entry || this.openings.has(graphId) || this.stopped || this.embedders === null) return;
    try {
      await this.openStack(entry);
      this.openingErrors.delete(graphId);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (this.openingErrors.get(graphId)?.message !== message) this.logger.error(`knowledge: the graph "${entry.info.name}" could not be opened (${message})`);
      this.openingErrors.set(graphId, { message, at: new Date().toISOString() });
      this.publishStatus(graphId);
    }
  }

  private async openStack(entry: KnowledgeGraphEntry): Promise<void> {
    const { appdir } = this.options;
    const graphId = entry.info.id;
    const dir = entry.dir;
    const store = await KnowledgeStore.open({
      appdir,
      graphDir: dir,
      // Entry and collection ids are unique across every graph.
      idTaken: (id) => [...this.openings.values()].some((other) => other.graphId !== graphId && other.store.usesId(id)),
      logger: this.logger
    });
    const graph = new KnowledgeGraph({ entries: store, logger: this.logger });
    const embedders = this.embedders!;
    const search = new KnowledgeSearch({ store, graph, embedders, indexDir: knowledgeIndexDir(appdir, dir), logger: this.logger });
    // Text indexing runs in the background; queries wait for it.
    void search.start().catch((error) => this.logger.warn("knowledge: indexing the entries failed", error));
    // The merge overlay is read and applied before linking loads the graph; concept vectors and
    // merge planning follow every load in the background.
    const conceptMerges = new KnowledgeConceptMerges({
      graph,
      embedders,
      path: knowledgeConceptMergesPath(appdir, dir),
      vectorsDir: join(knowledgeIndexDir(appdir, dir), "concepts"),
      logger: this.logger
    });
    // Concept families (concepts of one type answering one question), after every planning pass over
    // complete vectors; read through the graph (novelty, single-source claims, contradictions, search).
    const conceptFamilies = new KnowledgeConceptFamilies({
      concepts: () => graph.currentConcepts(),
      canonical: (id) => graph.canonicalConceptId(id),
      revision: () => graph.revision(),
      vectors: () => conceptMerges.vectors.current(),
      logger: this.logger
    });
    graph.setConceptFamilies(conceptFamilies);
    // LLM quality work answered in linking's idle rounds: concept pairs the name guards refused, and
    // topic names for the similarity clusters (read by the similarity graph).
    const everything = () => knowledgeScope({ kind: "all" }, store.listCollections().map((collection) => collection.id));
    const clusterLabels = new KnowledgeClusterLabels({
      path: knowledgeClusterLabelsPath(appdir, dir),
      describe: (memberIds) => describeCluster(store, graph, memberIds, everything()),
      refresh: async () => void (await search.similarity.graph({}, everything())),
      logger: this.logger
    });
    await clusterLabels.load();
    search.similarity.connectClusterLabels(clusterLabels);
    const conceptChecks = new ConceptMergeCheckSource({
      merges: conceptMerges,
      entry: async (id) => {
        const entry = await store.getEntry(id);
        return entry ? { title: entry.title, body: entry.body } : null;
      }
    });
    // A Person's own entry is a position source of what the graph links that Person as recommending
    // (`concept-attribution.ts`); read once per round by the summaries below.
    const attributed = () =>
      conceptAttributions({
        concepts: graph.currentConcepts(),
        edges: graph.baseEdges(),
        canonical: (id) => graph.canonicalConceptId(id),
        entries: store.listMeta(),
        conceptsOfEntry: (id) => graph.conceptIdsOfEntry(id)
      });
    // Neutral, attributed summaries of concepts with several entries (read by concept details).
    const conceptSummaries = new KnowledgeConceptSummaries({
      path: knowledgeConceptSummariesPath(appdir, dir),
      concepts: () => graph.currentConcepts(),
      meta: (id) => store.getMeta(id),
      body: async (id) => (await store.getEntry(id))?.body ?? null,
      attributed,
      contradicting: () =>
        findContradictions({ graph, scope: everything(), pairChecks: this.pairChecks(graphId), accept: () => true, entryMeta: (id) => store.getMeta(id) }).values(),
      onConceptsChange: (listener) => {
        const offLoad = graph.onLoad(listener);
        const offMerges = conceptMerges.onChange(listener);
        return () => {
          offLoad();
          offMerges();
        };
      },
      logger: this.logger
    });
    await conceptSummaries.load();
    search.connectConceptSummaries(conceptSummaries);
    // Each family's question, neutral summary and every member entry's position (read by concept details).
    const familySummaries = new KnowledgeConceptFamilySummaries({
      path: knowledgeConceptFamiliesPath(appdir, dir),
      families: conceptFamilies,
      concepts: () => graph.currentConcepts(),
      meta: (id) => store.getMeta(id),
      body: async (id) => (await store.getEntry(id))?.body ?? null,
      attributed,
      onFamiliesChange: (listener) => conceptFamilies.onChange(listener),
      logger: this.logger
    });
    await familySummaries.load();
    search.connectConceptFamilies(familySummaries);
    const linking = this.buildLinking(entry, store, graph, search, conceptMerges, [conceptChecks, clusterLabels, conceptSummaries, familySummaries]);
    await conceptMerges.start();
    const opening: Opening = { graphId, dir, store, graph, search, linking, graphRevision: 0, contradictionsKey: null, conceptMerges, clusterLabels, unsubscribe: [] };
    opening.unsubscribe.push(() => search.similarity.connectClusterLabels(null));
    opening.unsubscribe.push(() => search.connectConceptSummaries(null));
    opening.unsubscribe.push(() => search.connectConceptFamilies(null));
    // A newly named family changes concept details.
    opening.unsubscribe.push(familySummaries.onChange(() => this.publishChanged(opening, { graph: true })));
    // A new concept summary changes concept details.
    opening.unsubscribe.push(conceptSummaries.onChange(() => this.publishChanged(opening, { graph: true })));
    // Families follow every planning pass over complete vectors; a change of them changes concept details.
    opening.unsubscribe.push(conceptMerges.onPlanned(() => conceptFamilies.update()));
    opening.unsubscribe.push(conceptFamilies.onChange(() => this.publishChanged(opening, { graph: true })));
    opening.unsubscribe.push(() => {
      graph.setConceptFamilies(null);
      void conceptFamilies.stop();
    });
    // A new cluster name redraws the similarity layer.
    opening.unsubscribe.push(clusterLabels.onChange(() => this.publishChanged(opening, { graph: true })));
    // Insights and similar entries read linking's pair checks and queued link gaps (phase 2 spec,
    // "Shared seams"); the gap set is read on each use, so a linking swapped for NoLinking counts.
    const connectSearch = (): void =>
      search.connectLinking({
        pairChecks: opening.linking.pairChecks,
        linkGapQueued: (a, b) => {
          const queued = opening.linking.gapQueued();
          return queued.has(a) && queued.has(b);
        }
      });
    connectSearch();
    opening.unsubscribe.push(() => search.connectLinking({}));
    opening.unsubscribe.push(conceptMerges.onChange(() => this.linkingMoved(opening)));
    opening.unsubscribe.push(
      store.onChange((change) => {
        try {
          opening.linking.entriesChanged(change);
        } catch (error) {
          this.logger.warn("knowledge: linking could not take a change", error);
        }
        this.publishStatus(graphId);
      })
    );
    // A run's verdict on its entries: the entry lists and panels show the link state and count,
    // and the status its failed count. (A whole rebuild's worth is sent as `[]`, which clients
    // read as "refetch every entry".)
    opening.unsubscribe.push(
      store.onLinkStateChange((entryIds) => {
        this.publishChanged(opening, { entryIds: entryIds.length > 500 ? [] : [...entryIds] });
        this.publishStatus(graphId);
      })
    );
    const onLinkingStatus = (): void => this.linkingMoved(opening);
    linking.events.on("status", onLinkingStatus);
    opening.unsubscribe.push(() => linking.events.off("status", onLinkingStatus));
    this.openings.set(graphId, opening);
    try {
      // Loads state.json and the recorded graph, then resumes or schedules a run.
      await linking.start();
    } catch (error) {
      this.logger.error("knowledge: starting linking failed", error);
      opening.linking = new NoLinking(this.settings, `Linking could not start: ${error instanceof Error ? error.message : String(error)}`);
      connectSearch();
    }
    this.linkingMoved(opening);
    // Pair checks a round records (or an edit drops) may change which entries contradict: views
    // refetch insights, edges and panels then. Read after start: the checks on disk are loaded.
    opening.contradictionsKey = this.contradictionsNow(opening);
    const off = opening.linking.pairChecks.onChange(() => this.pairChecksMoved(opening));
    opening.unsubscribe.push(off);
    this.publishStatus(graphId);
  }

  /** Every contradicting entry pair of a graph now (the concept graph's and the pair checks'), as a comparable key. */
  private contradictionsNow(opening: Opening): string | null {
    const scope = knowledgeScope({ kind: "all" }, opening.store.listCollections().map((collection) => collection.id));
    const found = findContradictions({
      graph: opening.graph,
      scope,
      pairChecks: opening.linking.pairChecks,
      accept: () => true,
      entryMeta: (id) => opening.store.getMeta(id)
    });
    return [...found.keys()].sort().join("\n");
  }

  /** Pair checks moved: announce the graph when the set of contradicting pairs did. */
  private pairChecksMoved(opening: Opening): void {
    let key: string | null;
    try {
      key = this.contradictionsNow(opening);
    } catch (error) {
      this.logger.warn("knowledge: reading contradictions after a pair check failed", error);
      return;
    }
    if (key === opening.contradictionsKey) return;
    opening.contradictionsKey = key;
    this.publishChanged(opening, { graph: true });
    this.publishStatus(opening.graphId);
  }

  private buildLinking(
    entry: KnowledgeGraphEntry,
    store: KnowledgeStore,
    graph: KnowledgeGraph,
    search: KnowledgeSearch,
    conceptMerges: KnowledgeConceptMerges,
    roundTasks: readonly KnowledgeRoundTaskSource[]
  ): KnowledgeLinking {
    const factory = this.options.linking;
    if (!factory) return new NoLinking(this.settings, "Graph linking is not available in this build.");
    const graphId = entry.info.id;
    try {
      return factory({
        graphId,
        graphDir: entry.dir,
        turn: { turn: this.turn, graphId, graphName: () => this.registry?.get(graphId)?.info.name ?? entry.info.name },
        // A graph with the original prompts (the root graph, and an imported graph built with them)
        // keeps them; every other graph is indexed with subject-neutral prompts and its own subject,
        // read per task (an edit applies to the next one).
        ...(entry.info.prompts === "original" ? {} : { systemPromptFor: (system: string) => graphSystemPrompt(system, this.registry?.get(graphId)?.info.subject ?? "") }),
        store,
        graph,
        runtime: this.runtime,
        settings: this.settings,
        graphView: linkGraphView(store, graph, search, conceptMerges),
        roundTasks
      });
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.logger.error(`knowledge: the linking module could not be built (${message})`);
      return new NoLinking(this.settings, `Linking could not start: ${message}`);
    }
  }

  /** Close one graph's modules. `discard`: the graph is being deleted, so its run or round is cancelled and their chats ended. */
  private async closeOpening(opening: Opening, options: { discard: boolean } = { discard: false }): Promise<void> {
    if (this.openings.get(opening.graphId) === opening) this.openings.delete(opening.graphId);
    for (const unsubscribe of opening.unsubscribe.splice(0)) unsubscribe();
    const stopLinking = options.discard && opening.linking.discard ? opening.linking.discard() : opening.linking.stop();
    await stopLinking.catch((error: unknown) => this.logger.warn("knowledge: stopping linking failed", error));
    await opening.conceptMerges.stop().catch((error: unknown) => this.logger.warn("knowledge: stopping concept merges failed", error));
    await opening.search.stop().catch((error: unknown) => this.logger.warn("knowledge: stopping search failed", error));
    await opening.store.idle();
  }

  private async close(): Promise<void> {
    // No graph's linking starts work while the others stop.
    this.turn.close();
    for (const opening of [...this.openings.values()]) await this.closeOpening(opening);
    const embedders = this.embedders;
    this.embedders = null;
    this.registry = null;
    await embedders?.dispose?.().catch((error: unknown) => this.logger.warn("knowledge: releasing the embedder failed", error));
  }

  // -------------------------------------------------------------------------
  // Graphs (multiple graphs spec)
  // -------------------------------------------------------------------------

  /** What a caller has of one graph (`visibility.ts`): its collections are the open graph's (none while it is not open). */
  private accessOf(access: KnowledgeChatAccess, entry: KnowledgeGraphEntry): KnowledgeGraphAccess {
    const collections = this.openings.get(entry.info.id)?.store.listCollections() ?? [];
    return knowledgeGraphAccess(access, entry.info, collections.map((collection) => collection.id));
  }

  /**
   * The graph a caller's request is answered from when it names none: the user's is the default
   * graph; a chat's is the one graph it can search, else — when it searches none — the one graph it
   * knows. A chat that could mean several must name one (the refusal lists them); one that knows
   * none has no graph.
   */
  private defaultGraphFor(access: KnowledgeChatAccess): KnowledgeGraphEntry {
    const graphs = this.graphs();
    if (access.kind === "user") return graphs[0]!;
    const known = graphs.filter((entry) => this.accessOf(access, entry).knows);
    const searched = known.filter((entry) => this.accessOf(access, entry).searchable);
    const candidates = searched.length > 0 ? searched : known;
    if (candidates.length === 1) return candidates[0]!;
    if (candidates.length === 0) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "This chat has no knowledge graph.");
    throw new KnowledgeError("KNOWLEDGE_INVALID", `Name the knowledge graph (graph): ${candidates.map((entry) => entry.info.name).join(", ")}.`);
  }

  /**
   * The graph a request is for — `graph` (an id or a name; one the caller does not know answers
   * like one that does not exist), else the graph that holds one of `entryIds`, else the caller's
   * default graph — and what the caller is of it.
   */
  private async graphFor(request: KnowledgeGraphRequest): Promise<{ entry: KnowledgeGraphEntry; opening: Opening; mine: KnowledgeGraphAccess }> {
    const registry = await this.readyGraphs();
    const access = await this.visibility.access(request.sessionId);
    let entry: KnowledgeGraphEntry | null = null;
    if (request.graph !== undefined) {
      entry = registry.find(request.graph);
      if (!entry || !this.accessOf(access, entry).knows) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
    } else {
      // An entry (or collection) id names its graph: ids are unique across graphs. One held by a
      // graph the caller does not see is answered by that graph's routes like an unknown id.
      const ids = request.entryIds ?? [];
      for (const id of ids) {
        const holder = this.openGraphs().find(({ opening }) => opening.store.usesId(id));
        if (holder) {
          entry = holder.entry;
          break;
        }
      }
      // An entry or collection id no graph holds is answered by a graph's own routes, exactly as
      // one a hidden graph holds is: never by "name the graph", which would tell the two apart.
      if (!entry && ids.some((id) => ENTRY_OR_COLLECTION_ID.test(id))) {
        entry = this.graphs().find((candidate) => this.accessOf(access, candidate).knows) ?? this.graphs()[0]!;
      }
      entry ??= this.defaultGraphFor(access);
    }
    const opening = await this.ready(entry.info.id);
    return { entry, opening, mine: this.accessOf(access, entry) };
  }

  /** The data routes' `resolve` (`routes-data.ts`): one graph's modules for one request. */
  private async resolve(request: KnowledgeGraphRequest): Promise<KnowledgeRequestContext> {
    const { opening, mine } = await this.graphFor(request);
    return {
      store: opening.store,
      search: opening.search,
      conceptMerges: opening.conceptMerges,
      linking: { status: () => this.linkingStatus(opening.graphId) },
      visibility: mine.visibility,
      graphId: opening.graphId,
      changed: (event) => {
        // A route that moved the graph (a concept merge undone) announced it: not again; the status counts it.
        if (event.graph === true) this.graphAnnounced(opening, opening.graph.revision());
        this.publishChanged(opening, event);
        if (event.graph === true) this.publishStatus(opening.graphId);
        if (event.collections === true) this.manifestMaybeChanged();
      }
    };
  }

  private graphView(entry: KnowledgeGraphEntry, profiles: ProfilesByCollection, searchable: boolean): KnowledgeGraphView {
    const id = entry.info.id;
    const counts = this.counts(id);
    const snapshot = this.snapshot(id);
    return {
      ...entry.info,
      entries: counts.entries,
      concepts: counts.concepts,
      collections: counts.collections,
      failedEntries: counts.failedEntries,
      linking: snapshot.linking,
      tokens: snapshot.tokens,
      profiles: [...(profiles.get(id) ?? [])],
      searchable,
      error: this.openings.has(id) ? null : (this.openingErrors.get(id)?.message ?? null)
    };
  }

  /** `GET knowledgeRoutes.graphs`: every graph for the user; for a chat, the graphs it knows. */
  async listGraphs(sessionId?: string): Promise<KnowledgeGraphsResponse> {
    await this.readyGraphs();
    const access = await this.visibility.access(sessionId);
    const profiles = await this.profilesForCollection().catch(() => new Map() as ProfilesByCollection);
    const graphs: KnowledgeGraphView[] = [];
    for (const entry of this.graphs()) {
      const mine = this.accessOf(access, entry);
      if (!mine.knows) continue;
      const view = this.graphView(entry, access.kind === "user" ? profiles : new Map(), mine.searchable);
      // A chat is never named a graph it may not know: not the one this graph's linking waits behind either.
      if (access.kind !== "user" && view.linking.state === "queued" && view.linking.behind) {
        const { behind: _behind, ...linking } = view.linking;
        view.linking = linking;
      }
      graphs.push(view);
    }
    let defaultGraphId: string | null = null;
    try {
      defaultGraphId = this.defaultGraphFor(access).info.id;
    } catch {
      defaultGraphId = null;
    }
    return { graphs, defaultGraphId };
  }

  async createGraph(request: CreateKnowledgeGraphRequest): Promise<KnowledgeGraphView> {
    const registry = await this.readyGraphs();
    const entry = await registry.create(request);
    await this.enqueue(() => this.openGraph(entry.info.id));
    this.graphsChanged();
    return this.graphView(registry.get(entry.info.id) ?? entry, await this.profilesForCollection().catch(() => new Map() as ProfilesByCollection), true);
  }

  async updateGraph(graphId: string, request: UpdateKnowledgeGraphRequest): Promise<KnowledgeGraphView> {
    const registry = await this.readyGraphs();
    const entry = await registry.update(graphId, request);
    if (!entry) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
    this.graphsChanged();
    return this.graphView(entry, await this.profilesForCollection().catch(() => new Map() as ProfilesByCollection), true);
  }

  /**
   * Delete a graph for good: its linking run or round is cancelled and their chats ended, its
   * modules closed, then its files removed (the root graph's own files only). The last graph is
   * refused. Never touches another graph or the runtime.
   */
  async deleteGraph(graphId: string): Promise<void> {
    const registry = await this.readyGraphs();
    if (!registry.get(graphId)) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
    // Marked deleted first: a daemon that stops from here on finishes the deletion at its next start.
    if (!(await registry.remove(graphId))) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
    this.openingErrors.delete(graphId);
    await this.dropPreviewsOf(graphId);
    await this.enqueue(async () => {
      const opening = this.openings.get(graphId);
      if (opening) await this.closeOpening(opening, { discard: true });
      await registry.removeFiles(graphId);
    });
    this.graphsChanged();
  }

  /**
   * A graph's file (`transfer/graph-file.ts`), written to a scratch path the caller sends and then
   * discards. Refused while the graph has a linking run recorded; no run starts on it meanwhile.
   * The graph itself is not changed.
   */
  async exportGraph(graphRef: string): Promise<{ fileName: string; path: string; bytes: number; discard(): Promise<void> }> {
    const registry = await this.readyGraphs();
    const entry = registry.find(graphRef);
    if (!entry) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
    const opening = await this.ready(entry.info.id);
    // The file names its graph by lineage: a copy of it is updated by its later files.
    const lineageId = (await registry.ensureLineageId(entry.info.id)) ?? undefined;
    const path = knowledgeGraphTransferPath(this.options.appdir, `${randomUUID()}.zip`);
    await mkdir(dirname(path), { recursive: true, mode: 0o700 });
    const write = (): Promise<{ bytes: number }> =>
      writeGraphFile({
        path,
        appdir: this.options.appdir,
        graphDir: opening.dir,
        graph: {
          name: entry.info.name,
          description: entry.info.description,
          subject: entry.info.subject,
          prompts: entry.info.prompts ?? (entry.info.root ? "original" : "neutral"),
          ...(lineageId ? { lineageId } : {}),
          ...(entry.sourceLineageId ? { sourceLineageId: entry.sourceLineageId } : {})
        },
        concepts: opening.graph.counts().nodes,
        mykgVersion: this.runtime.current()?.mykgVersion ?? null,
        exclusive: (task) => opening.store.exclusive(task),
        maxBytes: MAX_UPLOAD_BYTES,
        now: new Date()
      });
    // Not while the graph is being updated (its directory is swapped); an update waits for this export.
    if (this.transfersOf.has(entry.info.id)) throw new KnowledgeError("KNOWLEDGE_BUSY", "This graph is being exported or updated. Try again once that has finished.");
    this.transfersOf.add(entry.info.id);
    let bytes: number;
    try {
      ({ bytes } = await (opening.linking.withoutRuns ? opening.linking.withoutRuns(write) : write()));
    } finally {
      this.transfersOf.delete(entry.info.id);
    }
    return { fileName: knowledgeGraphFileName(entry.info.name), path, bytes, discard: () => rm(path, { force: true }).catch(() => undefined) };
  }

  /** Refused before a graph file is uploaded or unpacked when the plugin already keeps its most graphs. */
  private assertRoomForGraph(registry: KnowledgeGraphRegistry): void {
    if (registry.list().length >= KNOWLEDGE_GRAPHS_MAX) {
      throw new KnowledgeError("KNOWLEDGE_INVALID", `There are already ${KNOWLEDGE_GRAPHS_MAX} graphs, the most the plugin keeps. Delete one first.`);
    }
  }

  /**
   * A scratch path for a graph file being uploaded (its directory exists); {@link importGraph} reads
   * it, the caller removes it. Refused at the most graphs, unless the client can be offered an update
   * (which adds no graph): its import is refused once the file is known to make a new one.
   */
  async graphUploadPath(options: { offerUpdate?: boolean } = {}): Promise<string> {
    const registry = await this.readyGraphs();
    if (options.offerUpdate !== true) this.assertRoomForGraph(registry);
    const path = knowledgeGraphTransferPath(this.options.appdir, `${randomUUID()}.upload`);
    await mkdir(dirname(path), { recursive: true, mode: 0o700 });
    return path;
  }

  /**
   * A graph file: a NEW graph, or — when its graph is a copy here and the client can show an update
   * (`offerUpdate`) — the update's preview ({@link offerUpdate}).
   *
   * A new graph is unpacked and checked where no graph is read from, given its baseline (what it
   * received, for its later updates), then made a graph in one step and opened. Always private, and
   * no Agent Profile selects anything of it: its collections arrive under new ids. Its entry ids are
   * the file's (the concept graph names them), so a file whose graph is already on this server is
   * refused ({@link copyFor}). Nothing is left behind by a refusal, and no other graph is touched.
   */
  importGraph(file: string, options?: { offerUpdate?: false }): Promise<ImportKnowledgeGraphResponse>;
  importGraph(file: string, options: { offerUpdate?: boolean }): Promise<ImportKnowledgeGraphResponse | KnowledgeGraphUpdateOffer>;
  async importGraph(file: string, options: { offerUpdate?: boolean } = {}): Promise<ImportKnowledgeGraphResponse | KnowledgeGraphUpdateOffer> {
    const registry = await this.readyGraphs();
    // Which graph it is, from the zip's directory and marker: a refusal or an update is decided before anything is unpacked.
    const peeked = await peekGraphFile(file);
    if (peeked) {
      const copy = await this.copyFor(peeked);
      if (copy) {
        if (options.offerUpdate !== true) throw alreadyHere(copy);
        return this.offerUpdate(registry, copy, file);
      }
    }
    this.assertRoomForGraph(registry);
    const dir = knowledgeGraphTransferPath(this.options.appdir, randomUUID());
    await mkdir(dirname(dir), { recursive: true, mode: 0o700 });
    const receivedAt = new Date();
    const unpacked = await unpackGraphFile({
      file,
      dir,
      now: receivedAt,
      // Its collections get new ids, free on this server like any id the store mints.
      idTaken: (id) => [...this.openings.values()].some((opening) => opening.store.usesId(id)),
      logger: { warn: (message) => this.logger.warn(message), error: (message) => this.logger.error(message) }
    });
    let made: KnowledgeGraphEntry;
    try {
      // What the copy received, so its next update tells the file's changes from the ones made here.
      const baseline = await baselineOf({
        appdir: this.options.appdir,
        graphDir: dir,
        fileEntryIds: new Set(unpacked.entryIds),
        collections: new Map(unpacked.collections.map((collection) => [collection.sourceId, collection.id])),
        sourceLineageId: unpacked.lineageId,
        exportedAt: unpacked.exportedAt,
        receivedAt
      });
      await writeGraphBaseline(dir, baseline);
      // On the queue graphs open and close on: no graph opens, and no other import lands, between the check and the adoption.
      made = await this.onQueue(async () => {
        if (this.registry !== registry) throw new KnowledgeError("KNOWLEDGE_DISABLED", DISABLED_MESSAGE);
        const copy = await this.copyFor(unpacked);
        if (copy) throw alreadyHere(copy);
        const adopted = await registry.adoptImported(dir, unpacked.graph, { sourceLineageId: unpacked.lineageId });
        await this.openGraph(adopted.info.id);
        return adopted;
      });
    } catch (error) {
      await rm(dir, { recursive: true, force: true }).catch(() => undefined);
      throw error;
    }
    this.graphsChanged();
    const view = this.graphView(registry.get(made.info.id) ?? made, new Map(), true);
    return {
      graph: view,
      // The concepts as the graph shows them once it is open; the file's own count when it could not be opened.
      imported: { entries: unpacked.counts.entries, collections: unpacked.counts.collections, concepts: view.error === null ? view.concepts : unpacked.counts.concepts }
    };
  }

  /**
   * The copy a graph file updates (update-from-file spec, "Which graph a file updates"), null when
   * it makes a new graph; throws the refusal otherwise:
   * 1. the graph whose `sourceLineageId` is the file's lineage id;
   * 2. else (the file or the copy from before lineage ids) a graph that came from an import, holds
   *    some of the file's entries, and names no source (and is not the file's own graph);
   * 3. any other graph holding the file's entries refuses it (`KNOWLEDGE_GRAPH_EXISTS`): the root
   *    graph, one made here, a copy of another lineage — and so does
   * 4. a file two graphs could be the copy of.
   */
  private async copyFor(file: { lineageId: string | null; sourceLineageId: string | null; entryIds: readonly string[] }): Promise<KnowledgeGraphEntry | null> {
    const holders = await this.graphsHolding(file.entryIds);
    const lineage = file.lineageId;
    const byLineage = lineage === null ? [] : this.graphs().filter((entry) => entry.sourceLineageId === lineage);
    // By documents alone (a copy from before lineage ids): only an original's file, never a copy's
    // (a partner's copy sent back to its source, or a sibling copy).
    const copies =
      byLineage.length > 0
        ? byLineage
        : file.sourceLineageId !== null
          ? []
          : holders.filter((entry) => entry.imported && entry.sourceLineageId === null && (lineage === null || entry.lineageId !== lineage));
    if (copies.length > 1) {
      throw new KnowledgeError(
        "KNOWLEDGE_GRAPH_EXISTS",
        `This graph file could update more than one graph here (${copies.map((entry) => `"${entry.info.name}"`).sort((x, y) => x.localeCompare(y)).join(", ")}). Delete the ones it should not update, then import it again.`
      );
    }
    const copy = copies[0] ?? null;
    const other = holders.find((entry) => entry.info.id !== copy?.info.id);
    if (other) throw alreadyHere(other);
    return copy;
  }

  /**
   * Every graph that already holds one of these entry ids: an open graph by its store; a graph that
   * could not be opened by its entry files, so its documents are not imported a second time beside it.
   */
  private async graphsHolding(ids: readonly string[]): Promise<KnowledgeGraphEntry[]> {
    const wanted = new Set(ids);
    const out: KnowledgeGraphEntry[] = [];
    for (const entry of this.graphs()) {
      const opening = this.openings.get(entry.info.id);
      if (opening) {
        if (ids.some((id) => opening.store.usesId(id))) out.push(entry);
        continue;
      }
      const names = await readdir(knowledgeEntriesDir(this.options.appdir, entry.dir)).catch(() => [] as string[]);
      if (names.some((name) => name.endsWith(".md") && wanted.has(name.slice(0, -3)))) out.push(entry);
    }
    return out;
  }

  /**
   * The preview of updating `copy` from the graph file: the file unpacked (its collections under the
   * copy's ids), compared with the copy, and held until it is applied or cancelled, it expires, a
   * newer preview of the copy replaces it, or the daemon stops. The copy is not changed.
   */
  private async offerUpdate(registry: KnowledgeGraphRegistry, copy: KnowledgeGraphEntry, file: string): Promise<KnowledgeGraphUpdateOffer> {
    const opening = await this.ready(copy.info.id);
    // Taken first, between two writes: anything saved while the preview is made makes it stale.
    const fingerprint = await opening.store.exclusive(async () => copyFingerprint(opening.store));
    await assertCopyReadable(this.options.appdir, copy, opening.store.listMeta().length);
    const baseline = await readGraphBaseline(opening.dir);
    const dir = knowledgeGraphTransferPath(this.options.appdir, randomUUID());
    await mkdir(dirname(dir), { recursive: true, mode: 0o700 });
    const unpacked = await unpackGraphFile({
      file,
      dir,
      now: new Date(),
      idTaken: (id) => [...this.openings.values()].some((other) => other.store.usesId(id)),
      collectionIdFor: collectionIdForCopy(baseline, opening.store.listCollections()),
      logger: { warn: (message) => this.logger.warn(message), error: (message) => this.logger.error(message) }
    });
    try {
      // The file as unpacked is still this copy's (nothing else took its documents meanwhile).
      const again = await this.copyFor(unpacked);
      if (again?.info.id !== copy.info.id) throw alreadyHere(again ?? copy);
      const profiles = await this.profilesForCollection().catch(() => new Map() as ProfilesByCollection);
      const { preview, plan } = await computeUpdatePreview({
        appdir: this.options.appdir,
        copyDir: opening.dir,
        unpackedDir: dir,
        unpacked,
        baseline,
        profilesFor: (collectionId) => [...(profiles.get(collectionId) ?? [])],
        conceptsBefore: opening.graph.counts().nodes
      });
      if (this.stopped || this.registry !== registry) throw new KnowledgeError("KNOWLEDGE_DISABLED", DISABLED_MESSAGE);
      const previewId = randomUUID();
      const expiresAt = Date.now() + KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS;
      // One preview per copy: the newer one replaces it.
      await this.dropPreviewsOf(copy.info.id);
      const timer = setTimeout(() => void this.dropPreview(previewId), KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS);
      timer.unref();
      this.previews.set(previewId, {
        held: { previewId, graphId: copy.info.id, dir, plan, baseline, expiresAt },
        record: { description: unpacked.graph.description, subject: unpacked.graph.subject, prompts: unpacked.graph.prompts },
        store: opening.store,
        fingerprint,
        timer
      });
      const graph = this.graphView(registry.get(copy.info.id) ?? copy, profiles, true);
      return { update: { ...preview, previewId, expiresAt: new Date(expiresAt).toISOString(), graph } };
    } catch (error) {
      await rm(dir, { recursive: true, force: true }).catch(() => undefined);
      throw error;
    }
  }

  /**
   * Apply a held preview to its copy (update-from-file spec, "Applying"). Refused when the preview is
   * gone, expired or of another graph (404), when the copy changed since it was made (409
   * `KNOWLEDGE_INVALID`), or while the copy has a linking run recorded (409 `KNOWLEDGE_BUSY`); no run
   * starts on the copy from the check to the swap. The new directory is built beside the copy, then
   * swapped in on the opening queue: the copy's modules close, the registry swaps the directories,
   * the modules reopen. A failure before the swap leaves the copy as it was, and open. The preview is
   * dropped either way.
   */
  async applyGraphUpdate(graphId: string, request: ApplyKnowledgeGraphUpdateRequest): Promise<ApplyKnowledgeGraphUpdateResponse> {
    const registry = await this.readyGraphs();
    const busy = (): KnowledgeError => new KnowledgeError("KNOWLEDGE_BUSY", "This graph is being linked. Update it once linking has finished.");
    // Asked first, before the preview is taken: a copy being linked keeps its preview, and the
    // update can be asked again once linking has finished.
    const copyEntry = registry.get(graphId);
    if (copyEntry && (await runRecorded(knowledgeStatePath(this.options.appdir, copyEntry.dir)))) throw busy();
    if (this.transfersOf.has(graphId)) {
      throw new KnowledgeError("KNOWLEDGE_BUSY", "This graph is being exported or updated. Try again once that has finished.");
    }
    // Looked up and taken in one step (no await between): a preview dropped meanwhile (expired,
    // replaced by a newer one, applied by another request) is never applied.
    const found = this.previews.get(request.previewId);
    if (!found || found.held.graphId !== graphId || found.held.expiresAt <= Date.now()) {
      if (found && found.held.expiresAt <= Date.now()) await this.dropPreview(request.previewId);
      throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", UPDATE_GONE_MESSAGE);
    }
    const preview = this.takePreview(request.previewId);
    if (preview !== found) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", UPDATE_GONE_MESSAGE);
    const { held } = preview;
    let linking: number;
    let keep = false;
    this.transfersOf.add(graphId);
    try {
      const entry = registry.get(graphId);
      if (!entry) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", UPDATE_GONE_MESSAGE);
      const stale = (): KnowledgeError => new KnowledgeError("KNOWLEDGE_INVALID", `The graph "${entry.info.name}" changed since this preview. Import the file again.`, 409);
      const opening = await this.ready(graphId);
      if (opening.store !== preview.store || copyFingerprint(opening.store) !== preview.fingerprint) throw stale();
      linking = await this.withoutRunsOn(opening, async () => {
        if (await runRecorded(knowledgeStatePath(this.options.appdir, opening.dir))) throw busy();
        // The unpacked file is still whole: never build a copy from what is not there.
        await assertUnpackedWhole(this.options.appdir, held);
        const built = await buildUpdatedGraph({ appdir: this.options.appdir, copyDir: opening.dir, dir: held.dir, plan: held.plan, mode: request.mode, now: new Date() });
        await assertUnpackedWhole(this.options.appdir, held);
        await this.onQueue(async () => {
          if (this.registry !== registry) throw new KnowledgeError("KNOWLEDGE_DISABLED", DISABLED_MESSAGE);
          if (this.openings.get(graphId) !== opening) throw stale();
          // The last check, between two writes; from then on the old store writes nothing.
          await opening.store.exclusive(async () => {
            if (copyFingerprint(opening.store) !== preview.fingerprint) throw stale();
            opening.store.retire();
          });
          await this.closeOpening(opening);
          try {
            const replaced = await registry.replaceGraphDir(graphId, held.dir, { ...preview.record, sourceLineageId: held.plan.sourceLineageId });
            if (!replaced) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
          } finally {
            // The new directory, or the copy as it was when the swap failed. Never a directory without
            // its record (a swap whose way back failed too): the next start puts the copy back.
            if (await readTextOrNull(knowledgeGraphRecordPath(knowledgeGraphDir(this.options.appdir, graphId))).catch(() => null)) await this.openGraph(graphId);
          }
        });
        return built.linking;
      });
    } catch (error) {
      // Refused only because linking was going on (nothing was built yet): the preview is held again.
      if (error instanceof KnowledgeError && error.code === "KNOWLEDGE_BUSY" && !(await exists(knowledgeGraphBaselinePath(held.dir))) && this.holdAgain(preview)) keep = true;
      throw error;
    } finally {
      this.transfersOf.delete(graphId);
      // Consumed by the swap, or left over by a refusal.
      if (!keep) await rm(held.dir, { recursive: true, force: true }).catch(() => undefined);
    }
    this.graphsChanged();
    const reopened = this.openings.get(graphId);
    if (reopened) this.publishChanged(reopened, { entryIds: [], collections: true, graph: true });
    this.publishStatus(graphId);
    const entry = registry.get(graphId);
    if (!entry) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
    const profiles = await this.profilesForCollection().catch(() => new Map() as ProfilesByCollection);
    return { graph: this.graphView(entry, profiles, true), mode: request.mode, applied: { ...held.plan.counts, linking } };
  }

  /** Drop a preview and its unpacked file without updating; one already gone (or of another graph) is no error. */
  async cancelGraphUpdate(graphId: string, previewId: string): Promise<void> {
    if (this.previews.get(previewId)?.held.graphId === graphId) await this.dropPreview(previewId);
  }

  /** Runs `task` while no linking run starts on the graph; refused (`KNOWLEDGE_BUSY`) while one is going on. */
  private async withoutRunsOn<T>(opening: Opening, task: () => Promise<T>): Promise<T> {
    const hold = opening.linking.withoutRuns?.bind(opening.linking);
    if (!hold) return task();
    let entered = false;
    try {
      return await hold(() => {
        entered = true;
        return task();
      });
    } catch (error) {
      if (!entered && error instanceof KnowledgeError && error.code === "KNOWLEDGE_BUSY") {
        throw new KnowledgeError("KNOWLEDGE_BUSY", "This graph is being linked. Update it once linking has finished.");
      }
      throw error;
    }
  }

  /** A preview taken for an update that was refused before anything was built: held again, under its expiry. False when it has expired or the service stopped. */
  private holdAgain(preview: HeldPreview): boolean {
    const left = preview.held.expiresAt - Date.now();
    if (left <= 0 || this.stopped || this.previews.has(preview.held.previewId)) return false;
    // A newer preview of the copy made meanwhile wins.
    if ([...this.previews.values()].some((other) => other.held.graphId === preview.held.graphId)) return false;
    const timer = setTimeout(() => void this.dropPreview(preview.held.previewId), left);
    timer.unref();
    this.previews.set(preview.held.previewId, { ...preview, timer });
    return true;
  }

  /** Take a preview out of the held ones, its unpacked file left for the caller. */
  private takePreview(previewId: string): HeldPreview | null {
    const preview = this.previews.get(previewId);
    if (!preview) return null;
    this.previews.delete(previewId);
    clearTimeout(preview.timer);
    return preview;
  }

  private async dropPreview(previewId: string): Promise<void> {
    const preview = this.takePreview(previewId);
    if (preview) await rm(preview.held.dir, { recursive: true, force: true }).catch(() => undefined);
  }

  private async dropPreviewsOf(graphId: string): Promise<void> {
    const ids = [...this.previews.values()].filter((preview) => preview.held.graphId === graphId).map((preview) => preview.held.previewId);
    await Promise.all(ids.map((previewId) => this.dropPreview(previewId)));
  }

  /** The set of graphs, or one's record, changed: tell the clients and, when it matters to them, the chats. */
  private graphsChanged(): void {
    this.publishGraphs();
    this.manifestMaybeChanged();
    // The default graph may have changed: every status says which graph it is of.
    this.publishEveryStatus();
  }

  private publishGraphs(): void {
    try {
      this.options.publisher.publish(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPHS_EVENT, {});
    } catch (error) {
      this.logger.warn("knowledge: publishing the graphs failed", error);
    }
  }

  // -------------------------------------------------------------------------
  // Status and events
  // -------------------------------------------------------------------------

  /** A graph's linking state (the default graph's when none is named): linking's own, or why there is none yet. Never throws. */
  linkingStatus(graphId?: string): KnowledgeLinkingState {
    return this.snapshot(graphId).linking;
  }

  private snapshot(graphId?: string): KnowledgeLinkingSnapshot {
    const id = graphId ?? this.registry?.defaultId();
    const opening = id === undefined ? null : (this.openings.get(id) ?? null);
    if (opening) {
      try {
        return opening.linking.snapshot();
      } catch (error) {
        this.logger.warn("knowledge: linking could not report its status", error);
      }
    }
    const openError = (id === undefined ? null : this.openingErrors.get(id)) ?? this.openError;
    const paused = (reason: "plugin-off" | "error", message: string): KnowledgeLinkingState => ({ state: "paused", reason, message, resumesAt: null, pendingEntries: 0 });
    const linking = !this.settings.enabled()
      ? paused("plugin-off", "The Knowledge Graph plugin is off.")
      : openError
        ? paused("error", `The knowledge base could not be opened: ${openError.message}`)
        : ({ state: "idle" } as const);
    return { linking, lastRun: null, recentRuns: [], workers: [], tokens: NO_TOKENS, lastError: openError };
  }

  private counts(graphId?: string): KnowledgeStatusCounts {
    const opening = this.opening(graphId);
    const graph = opening?.graph.counts() ?? { nodes: 0, edges: 0 };
    const metas = opening?.store.listMeta() ?? [];
    const runtime = this.runtime.current();
    // The model's files are in place, and — while the knowledge base is open — its embedder has not
    // failed to load (the vector index then answers no model).
    let embeddingModelReady = runtime !== null && runtime.embeddingModelReady !== false;
    if (embeddingModelReady && opening && this.settings.enabled()) embeddingModelReady = opening.search.vectorIndex().modelId() !== null;
    return {
      enabled: this.settings.enabled(),
      installed: runtime !== null,
      embeddingModelReady,
      entries: metas.length,
      failedEntries: metas.filter((meta) => meta.linkState === "failed").length,
      concepts: graph.nodes,
      edges: graph.edges,
      collections: opening?.store.listCollections().length ?? 0,
      conceptMerges: opening?.conceptMerges.count() ?? 0
    };
  }

  /**
   * `GET knowledgeRoutes.status`: one graph's counts and linking state (the default graph's when
   * none is named; zero before the plugin was first on). What loading the graphs had to repair (a
   * lost record) is the default graph's `lastError` until a newer error replaces it.
   */
  status(graphId?: string): KnowledgeStatus {
    const id = graphId ?? this.registry?.defaultId();
    const status = buildKnowledgeStatus(this.snapshot(id), this.counts(id));
    const notices = this.registry?.notices() ?? [];
    if (status.lastError === null && notices.length > 0 && id === this.registry?.defaultId()) {
      status.lastError = { message: notices.join(" "), at: this.registry!.list()[0]!.info.updatedAt };
    }
    return id === undefined ? status : { graphId: id, ...status };
  }

  /**
   * Publish one graph's status once for every burst of changes in one tick ("": no graph yet). The
   * default graph's goes out as `knowledge.status`, the others' as `knowledge.graph-status`, so a
   * client from before graphs existed only ever takes the default graph's.
   */
  private publishStatus(graphId: string): void {
    if (this.statusQueued.has(graphId)) return;
    this.statusQueued.add(graphId);
    queueMicrotask(() => {
      this.statusQueued.delete(graphId);
      const registry = this.registry;
      // A graph deleted meanwhile has no status any more.
      if (graphId !== "" && !registry?.get(graphId)) return;
      const isDefault = graphId === "" || graphId === registry?.defaultId();
      try {
        this.options.publisher.publish(KNOWLEDGE_CHANNEL, isDefault ? KNOWLEDGE_STATUS_EVENT : KNOWLEDGE_GRAPH_STATUS_EVENT, this.status(graphId === "" ? undefined : graphId));
      } catch (error) {
        this.logger.warn("knowledge: publishing the status failed", error);
      }
    });
  }

  /** The plugin switch or the runtime moved: every graph's status says so. */
  private publishEveryStatus(): void {
    const graphs = this.graphs();
    if (graphs.length === 0) this.publishStatus("");
    for (const entry of graphs) this.publishStatus(entry.info.id);
  }

  /** A graph's linking moved: its status, and `knowledge.changed {graph: true}` when a run (re)loaded the concept graph (whatever its size). */
  private linkingMoved(opening: Opening): void {
    const revision = opening.graph.revision();
    if (revision !== opening.graphRevision) {
      this.graphAnnounced(opening, revision);
      this.publishChanged(opening, { graph: true });
    }
    this.publishStatus(opening.graphId);
  }

  /** `knowledge.changed {graph: true}` goes out for this concept graph revision: later pair checks compare with its contradictions. */
  private graphAnnounced(opening: Opening, revision: number): void {
    opening.graphRevision = revision;
    if (opening.contradictionsKey !== null) opening.contradictionsKey = this.contradictionsNow(opening);
  }

  /** `knowledge.changed` for the default graph, `knowledge.graph-changed` for any other (see {@link publishStatus}). */
  private publishChanged(opening: Opening, event: KnowledgeChangedEvent): void {
    const isDefault = opening.graphId === this.registry?.defaultId();
    try {
      this.options.publisher.publish(KNOWLEDGE_CHANNEL, isDefault ? KNOWLEDGE_CHANGED_EVENT : KNOWLEDGE_GRAPH_CHANGED_EVENT, { graphId: opening.graphId, ...event });
    } catch (error) {
      this.logger.warn("knowledge: publishing a change failed", error);
    }
  }

  private toolsChanged(): void {
    try {
      this.options.toolsChanged?.();
    } catch (error) {
      this.logger.warn("knowledge: refreshing the chats' tools failed", error);
    }
  }

  private settingsChanged(): void {
    this.publishEveryStatus();
    // Switched off: the embedder source drops its model now (its runtime reads as none).
    if (!this.settings.enabled()) this.embedders?.current();
    void this.openIfEnabled().then(() => {
      const enabled = this.settings.enabled();
      if (enabled === this.toolsEnabled) return;
      this.toolsEnabled = enabled;
      this.toolsChanged();
    });
  }

  /** The graphs and their collections as the chats' manifests name them: ids, names, switches, in order. */
  private manifestKeyNow(): string {
    return JSON.stringify(
      this.graphs().map((entry) => [
        entry.info.id,
        entry.info.name,
        entry.info.globalChats,
        (this.openings.get(entry.info.id)?.store.listCollections() ?? []).map((collection) => [collection.id, collection.name])
      ])
    );
  }

  /** A graph or its collections changed: push manifests when a name, a switch or a set changed. */
  private manifestMaybeChanged(): void {
    if (this.registry === null) return;
    const key = this.manifestKeyNow();
    if (key === this.manifestKey) return;
    this.manifestKey = key;
    if (this.settings.enabled()) this.toolsChanged();
  }

  // -------------------------------------------------------------------------
  // Agent Profiles
  // -------------------------------------------------------------------------

  /** Per selected id (a ticked collection, a graph seen whole), the profiles that select it: one profile-store listing, reused until a profile event or the TTL. */
  profilesForCollection(): Promise<ProfilesByCollection> {
    const cached = this.profiles;
    if (cached && Date.now() - cached.at < KNOWLEDGE_PROFILES_CACHE_MS) return Promise.resolve(cached.map);
    return this.readProfiles();
  }

  private readProfiles(): Promise<ProfilesByCollection> {
    const generation = this.profileGeneration;
    if (this.profilesRead && this.profilesRead.generation === generation) return this.profilesRead.promise;
    const promise = profilesForCollection(this.options.profiles).then((map) => {
      if (this.profileGeneration === generation) this.profiles = { at: Date.now(), map };
      return map;
    });
    const read = { generation, promise };
    this.profilesRead = read;
    void promise
      .finally(() => {
        if (this.profilesRead === read) this.profilesRead = null;
      })
      .catch(() => undefined);
    return promise;
  }

  /**
   * A profile changed or was deleted: re-read the profiles, push manifests when what it selects
   * changed, and tell the collection and graph views (their profile chips) when what they show of
   * it moved.
   */
  private profileChanged(profileId: string): void {
    const run = this.profileChain.then(async () => {
      const before = this.profiles?.map ?? null;
      this.profileGeneration += 1;
      this.profiles = null;
      // With the plugin off no chat has knowledge tools; switching it on pushes every manifest.
      if (this.stopped || !this.settings.enabled()) return;
      const after = await this.readProfiles().catch((error: unknown) => {
        this.logger.warn("knowledge: the Agent Profiles could not be read", error);
        return null;
      });
      if (before === null || after === null || ticked(before, profileId) !== ticked(after, profileId)) this.toolsChanged();
      if (after !== null && (before === null || shown(before, profileId) !== shown(after, profileId))) {
        for (const opening of this.openings.values()) this.publishChanged(opening, { collections: true });
        this.publishGraphs();
      }
    });
    this.profileChain = run.catch(() => undefined);
  }

  // -------------------------------------------------------------------------
  // Routes
  // -------------------------------------------------------------------------

  /**
   * Every knowledge route on one transport (both register them; remote HTTP behind the bearer hook
   * like every `/api` route): settings, the graphs, the data routes (409 `KNOWLEDGE_DISABLED` while
   * off), and linking's status, rebuild and worker routes. In-chat tools reach them through the
   * unix app's in-process client with the agent's principal, which is all the worker routes accept.
   */
  /** `mode`: the app's transport; the worker routes are the unix-socket app's only. */
  registerRoutes(app: FastifyInstance, mode: "local" | "remote" = "local"): void {
    const logger = this.logger;
    const service = this;
    registerKnowledgeSettingsRoutes(app, { settings: this.settings, logger });
    registerKnowledgeGraphRoutes(app, {
      settings: { enabled: () => this.settings.enabled() },
      list: (sessionId) => this.listGraphs(sessionId),
      create: (request) => this.createGraph(request),
      update: (id, request) => this.updateGraph(id, request),
      remove: (id) => this.deleteGraph(id),
      exportGraph: (id) => this.exportGraph(id),
      uploadPath: (options) => this.graphUploadPath(options),
      importGraph: (file, options) => this.importGraph(file, options),
      applyUpdate: (id, request) => this.applyGraphUpdate(id, request),
      cancelUpdate: (id, previewId) => this.cancelGraphUpdate(id, previewId),
      logger
    });
    registerKnowledgeDataRoutes(app, {
      // The default graph's, for a caller of the routes that resolves no graph; `resolve` answers every request here.
      get store() {
        return service.opening()!.store;
      },
      get search() {
        return service.opening()!.search;
      },
      settings: { enabled: () => this.settings.enabled() },
      ready: async () => {
        await this.ready();
      },
      resolve: (request) => this.resolve(request),
      visibility: this.visibility,
      linking: { status: () => this.linkingStatus() },
      publisher: this.options.publisher,
      profilesForCollection: () => this.profilesForCollection(),
      logger,
      get conceptMerges() {
        return service.opening()?.conceptMerges ?? null;
      }
    });
    // Linking's routes read the module of the moment (none before the graph opened), of the graph the request names.
    const noLinking = (): KnowledgeLinkingRouteService => new NoLinking(this.settings, "The knowledge base is not open.");
    /** `?graph=` for the user's routes (status, rebuild): a graph id or name; absent: the default graph. */
    const graphIdOf = (ref: string | undefined): string | undefined => {
      if (ref === undefined || ref === "") return undefined;
      const entry = this.registry?.find(ref);
      if (!entry) throw new KnowledgeError("KNOWLEDGE_NOT_FOUND", "No such graph.");
      return entry.info.id;
    };
    /** The graph whose run or round the worker chat belongs to (run and round ids are unique). */
    const workerLinking = (owner: SessionOwner | undefined): KnowledgeLinkingRouteService | null => {
      for (const opening of this.openings.values()) if (opening.linking.isActiveWorker(owner)) return opening.linking;
      return null;
    };
    const workerOf = (sessionId: string): KnowledgeLinkingRouteService => workerLinking(this.options.session(sessionId)?.owner) ?? noLinking();
    registerKnowledgeLinkingRoutes(app, {
      linking: {
        snapshot: (graph) => this.snapshot(graphIdOf(graph)),
        rebuild: async (graph) => (await this.ready(graphIdOf(graph))).linking.rebuild(),
        rebuildEstimate: (graph) => (this.opening(graphIdOf(graph))?.linking ?? noLinking()).rebuildEstimate(),
        isActiveWorker: (owner) => workerLinking(owner) !== null,
        workerNext: (sessionId, signal, taskId) => workerOf(sessionId).workerNext(sessionId, signal, taskId),
        workerSubmit: (sessionId, taskId, answer, signal) => workerOf(sessionId).workerSubmit(sessionId, taskId, answer, signal)
      },
      status: (graph) => this.status(graphIdOf(graph)),
      counts: (graph) => this.counts(graphIdOf(graph)),
      sessionOwner: (sessionId) => this.options.session(sessionId)?.owner,
      workerRoutes: mode === "local",
      logger
    });
  }
}

/** What the collection views show of one profile (its name under each collection it ticks), as a comparable key. */
function shown(map: ProfilesByCollection, profileId: string): string {
  const parts: string[] = [];
  for (const [collectionId, profiles] of map) {
    const profile = profiles.find((p) => p.id === profileId);
    if (profile) parts.push(`${collectionId}=${profile.name}`);
  }
  return JSON.stringify(parts.sort());
}

/** The collection ids one profile ticks in a profiles-by-collection map, as a comparable key. */
function ticked(map: ProfilesByCollection, profileId: string): string {
  const ids: string[] = [];
  for (const [collectionId, profiles] of map) if (profiles.some((profile) => profile.id === profileId)) ids.push(collectionId);
  return ids.sort().join(",");
}
