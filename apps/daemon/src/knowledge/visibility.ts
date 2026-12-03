/**
 * Knowledge Graph plugin — what a calling chat can see (specs
 * docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md, goal 2 and "Collections and
 * profiles", and docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Who sees
 * what").
 *
 * Who the caller is ({@link KnowledgeChatAccess}):
 * - no session (the user in the Knowledge tab) → `user`: every graph, all of it;
 * - a chat without an Agent Profile (Global) → `global`;
 * - a chat with a profile → `profile`, with the collections it ticks (`knowledgeCollections`) and
 *   the graphs it selects whole (`knowledgeGraphs`); ids of collections and graphs deleted since
 *   are passed on (what does not exist is ignored);
 * - a chat whose profile was deleted, a session the daemon does not know, a profile that cannot be
 *   read → a profile that selects nothing (fail closed). A chat whose profile was deleted still
 *   runs that profile's kit until its next start, when the daemon re-homes an interactive chat as
 *   Global; an unattended chat is never re-homed;
 * - one of the plugin's own worker sessions (`owner.kind === "knowledge-indexer"`) → `worker`: it
 *   works through the two worker tools only and knows no graph.
 *
 * What that caller has of ONE graph ({@link knowledgeGraphAccess}):
 *
 * | caller                         | open graph                         | private graph   |
 * |--------------------------------|------------------------------------|-----------------|
 * | user                           | all                                | all             |
 * | global                         | all, Unfiled included              | nothing         |
 * | profile selecting it whole     | all, Unfiled included              | the same        |
 * | profile ticking collections    | those collections                  | the same        |
 * | profile selecting nothing      | no collection, but may save into it| nothing         |
 * | worker                         | nothing                            | nothing         |
 *
 * A chat **knows** a graph it has anything of (searching it, or only saving into it); a graph it
 * does not know is never named to it. Fresh on every call: a profile edit or a graph's switch takes
 * effect on the chat's next tool call, and nothing is cached in the chat (spec).
 */

import type { KnowledgeVisibility } from "@orquester/api";

import type { ManifestKnowledge } from "../session-tools/manifest.ts";
import type { KnowledgeVisibilityPort } from "./ports.ts";

/** `KnowledgeSessionOwner.kind`: a session the plugin started to answer myKG's inbox. */
export const KNOWLEDGE_WORKER_OWNER_KIND = "knowledge-indexer";

/** What the daemon's records say about one session, as visibility reads it. */
export interface KnowledgeSessionRecord {
  /** Its Agent Profile; absent or null = Global. */
  profileId?: string | null;
  /** Its owner's `kind` (`"workflow"`, `"knowledge-indexer"`, …), read as a plain string; absent = none. */
  ownerKind?: string;
}

/** Who is asking, before any one graph is looked at. */
export type KnowledgeChatAccess =
  | { kind: "user" }
  | { kind: "worker" }
  | { kind: "global" }
  | { kind: "profile"; collections: readonly string[]; graphs: readonly string[] };

/** What a caller has of one graph. */
export interface KnowledgeGraphAccess {
  /** The caller may be told the graph exists, list its collections and save into it. */
  knows: boolean;
  /** The caller can search something in it. */
  searchable: boolean;
  /** What it sees of the graph's entries (no collection when it only knows the graph). */
  visibility: KnowledgeVisibility;
}

export interface KnowledgeVisibilityDeps {
  /** The session now, or null when the daemon knows no such session. */
  session(sessionId: string): KnowledgeSessionRecord | null | Promise<KnowledgeSessionRecord | null>;
  /**
   * What the profile selects now (`{collections: [], graphs: []}` for nothing), or `"missing"` when
   * there is no such profile (also nothing: the chat is not Global until it restarts as Global). A
   * throw (unreadable) counts as nothing. The session-profiles helper
   * `profileKnowledgeSelection(store, id)` is this read.
   */
  profileSelection(profileId: string): Promise<{ collections: readonly string[]; graphs: readonly string[] } | "missing">;
  logger?: { warn?(message: string, detail?: unknown): void };
}

/** An owner record's `kind`, whatever the owner union holds (`WorkflowSessionOwner`, `KnowledgeSessionOwner`, a newer one). */
export function ownerKindOf(owner: unknown): string | undefined {
  if (owner === null || typeof owner !== "object") return undefined;
  const kind = (owner as { kind?: unknown }).kind;
  return typeof kind === "string" ? kind : undefined;
}

const NONE: KnowledgeVisibility = { kind: "collections", ids: [] };
const NOTHING_SELECTED: KnowledgeChatAccess = { kind: "profile", collections: [], graphs: [] };
const NOTHING: KnowledgeGraphAccess = { knows: false, searchable: false, visibility: NONE };

/**
 * What `access` has of one graph. `collectionIds`: the collections that exist in it (a ticked id
 * no collection has any more counts for nothing).
 */
export function knowledgeGraphAccess(
  access: KnowledgeChatAccess,
  graph: { id: string; globalChats: boolean },
  collectionIds: Iterable<string>
): KnowledgeGraphAccess {
  if (access.kind === "user") return { knows: true, searchable: true, visibility: { kind: "all" } };
  if (access.kind === "worker") return NOTHING;
  if (access.kind === "global") return graph.globalChats ? { knows: true, searchable: true, visibility: { kind: "all" } } : NOTHING;
  if (access.graphs.includes(graph.id)) return { knows: true, searchable: true, visibility: { kind: "all" } };
  const existing = new Set(collectionIds);
  const ticked = [...new Set(access.collections)].filter((id) => existing.has(id));
  if (ticked.length > 0) return { knows: true, searchable: true, visibility: { kind: "collections", ids: ticked } };
  // Nothing of it is selected: an open graph may still be saved into (collections are chosen by
  // content, not by the chat's profile); a private one does not exist for this chat.
  return graph.globalChats ? { knows: true, searchable: false, visibility: NONE } : NOTHING;
}

export class KnowledgeSessionVisibility implements KnowledgeVisibilityPort {
  constructor(private readonly deps: KnowledgeVisibilityDeps) {}

  private async record(sessionId: string): Promise<KnowledgeSessionRecord | null> {
    try {
      return await this.deps.session(sessionId);
    } catch (error) {
      this.deps.logger?.warn?.("knowledge: a session could not be read; it sees no collection", error instanceof Error ? error.message : String(error));
      return null;
    }
  }

  /** Who the session is (see the module comment). */
  async access(sessionId: string | undefined): Promise<KnowledgeChatAccess> {
    if (sessionId === undefined || sessionId === "") return { kind: "user" };
    const record = await this.record(sessionId);
    if (record === null) return NOTHING_SELECTED;
    if (record.ownerKind === KNOWLEDGE_WORKER_OWNER_KIND) return { kind: "worker" };
    const profileId = record.profileId;
    if (profileId === undefined || profileId === null || profileId === "") return { kind: "global" };
    try {
      const selection = await this.deps.profileSelection(profileId);
      if (selection === "missing") return NOTHING_SELECTED;
      return { kind: "profile", collections: [...new Set(selection.collections)], graphs: [...new Set(selection.graphs)] };
    } catch (error) {
      this.deps.logger?.warn?.("knowledge: an Agent Profile could not be read; its chat sees no collection", error instanceof Error ? error.message : String(error));
      return NOTHING_SELECTED;
    }
  }

  /**
   * The session's visibility in a knowledge base with no graphs to tell apart (the data routes when
   * the service resolves no graph for them): everything for the user and a Global chat, a
   * profile's ticked collections otherwise.
   */
  async forSession(sessionId: string | undefined): Promise<KnowledgeVisibility> {
    const access = await this.access(sessionId);
    if (access.kind === "user" || access.kind === "global") return { kind: "all" };
    if (access.kind === "worker") return NONE;
    return { kind: "collections", ids: [...access.collections] };
  }

  /** Whether the session is one of the plugin's worker sessions (`owner.kind === "knowledge-indexer"`). */
  async isWorker(sessionId: string): Promise<boolean> {
    return (await this.record(sessionId))?.ownerKind === KNOWLEDGE_WORKER_OWNER_KIND;
  }
}

/** One graph as the manifest read sees it. */
export interface KnowledgeManifestGraph {
  id: string;
  name: string;
  globalChats: boolean;
  /** Its collections, in the order chats are told about them. */
  collections: readonly { id: string; name: string }[];
}

export interface KnowledgeForSessionDeps {
  /** Whether the plugin is enabled on this server (`KnowledgeSettingsPort.enabled`). */
  enabled(): boolean;
  visibility: Pick<KnowledgeSessionVisibility, "access" | "isWorker">;
  /** Every graph that is open, in order (the default graph first). */
  graphs(): readonly KnowledgeManifestGraph[] | Promise<readonly KnowledgeManifestGraph[]>;
}

/**
 * The session-tools manifest's knowledge input for one chat (`SessionToolsRefreshDeps.knowledgeForSession`):
 * whether it has knowledge tools at all (the plugin is on and it knows a graph), whether it is a
 * worker, whether it can search, and what it searches by NAME: the collections it sees that exist
 * (deleted ids are dropped) and, when it searches several graphs, each graph with its collections.
 * A worker is a worker with the plugin off too (it keeps only its two tools); otherwise, with the
 * plugin off, nothing else is read.
 */
export function createKnowledgeForSession(deps: KnowledgeForSessionDeps): (sessionId: string) => Promise<ManifestKnowledge> {
  return async (sessionId) => {
    const enabled = deps.enabled();
    if (await deps.visibility.isWorker(sessionId)) return { enabled, worker: true, searchable: false, visibleCollectionNames: [] };
    if (!enabled) return { enabled: false, worker: false, searchable: false, visibleCollectionNames: [] };
    const [access, graphs] = await Promise.all([deps.visibility.access(sessionId), deps.graphs()]);
    let knows = false;
    const searched: { name: string; collections: string[] }[] = [];
    for (const graph of graphs) {
      const mine = knowledgeGraphAccess(access, graph, graph.collections.map((collection) => collection.id));
      if (!mine.knows) continue;
      knows = true;
      if (!mine.searchable) continue;
      const visibility = mine.visibility;
      const names =
        visibility.kind === "all"
          ? graph.collections.map((collection) => collection.name)
          : graph.collections.filter((collection) => visibility.ids.includes(collection.id)).map((collection) => collection.name);
      searched.push({ name: graph.name, collections: names });
    }
    // A chat that knows no graph has no knowledge tools: there is nothing it could search or save into.
    if (!knows) return { enabled: false, worker: false, searchable: false, visibleCollectionNames: [] };
    return {
      enabled: true,
      worker: false,
      searchable: searched.length > 0,
      visibleCollectionNames: searched.flatMap((graph) => graph.collections),
      // Only a chat that searches several graphs is told their names: one graph reads as it always did.
      ...(searched.length > 1 ? { graphs: searched } : {})
    };
  };
}
