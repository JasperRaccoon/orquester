/**
 * Catalog family `knowledge` (Knowledge Graph plugin spec
 * docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md, "Agent tools", "Citations";
 * retrieval spec docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md, "Agent tools (A1)"):
 * the shared knowledge base for in-chat agents — `knowledge_search`, `knowledge_get`,
 * `knowledge_save`, `knowledge_update`, `knowledge_delete`, `knowledge_merge`, `knowledge_collections`,
 * `knowledge_insights` (phase 2 spec docs/superpowers/specs/2026-10-27-knowledge-phase2-cross-graph-design.md,
 * "Agent tools") — and the two tools of the plugin's own indexing sessions, `knowledge_worker_next_task` and
 * `knowledge_worker_submit`. Chat-only.
 *
 * - **Gating** is the manifest's (`session-tools/manifest.ts`): the family only while the plugin is
 *   on; search, get, insights, update, delete and merge only to a chat that sees a collection; the worker tools
 *   only — and alone — to a worker session. The routes enforce the same on the server (visibility,
 *   `KNOWLEDGE_NOT_A_WORKER`), and every refusal they answer comes back here as a clean tool error.
 * - **Visibility** is resolved by the daemon from the calling session: every request names it
 *   (`sessionId` in the body or the query) besides carrying the call's agent principal.
 * - **Graphs** (multiple graphs spec docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md,
 *   "Agent tools"): the tools not addressed by an entry id take `graph` (a name or id), sent as
 *   `?graph=`. Left out, the daemon answers from the one graph the chat can search (else the one
 *   it knows), and refuses in one line naming them when it could mean several. A tool addressed
 *   by entry id needs none: the daemon finds the entry's graph. A graph the chat does not know
 *   answers exactly like one that does not exist.
 * - **Results are compact text** (spec "Light on tokens"): a few short lines per hit — collections by
 *   name, how strongly and by which signals it matched, a one-line snippet, the entry's ready-made
 *   citation — and a paging footer; full text only through `knowledge_get`, in windows of a body.
 * - **Older daemons** answer without the retrieval fields (match, total, cursor, similar entries) or
 *   the phase 2 ones (disagreements, novelty, clusters, merged and similar concepts): whatever is
 *   absent is left out of the text, never guessed; a daemon without the insights route says so.
 * - **No card**: saving, editing, deleting and merging are Act; they change only the knowledge base,
 *   and saving must stay fast. Editing, deleting and merging reach the same routes as the Knowledge tab.
 * - **Worker tasks in parts**: a task whose instructions and input would make a result larger than
 *   `KNOWLEDGE_WORKER_RESULT_MAX` (Claude Code moves a larger one out of the model's sight) is shown
 *   in parts; `knowledge_worker_next_task` with `taskId` and `part` reads a part of the task the
 *   chat holds, which the daemon answers without waiting, leasing or counting anything.
 *
 * Everything goes through `DaemonApi` (D-1): this module imports types and pure contracts only.
 */

import { z } from "zod";
import {
  KNOWLEDGE_COLLECTION_DESCRIPTION_MAX,
  KNOWLEDGE_COLLECTION_NAME_MAX,
  KNOWLEDGE_COLLECTIONS_MAX,
  KNOWLEDGE_ENTRY_MAX_BYTES,
  KNOWLEDGE_FILTER_MAX_VALUES,
  KNOWLEDGE_GRAPH_NAME_MAX,
  KNOWLEDGE_MERGE_MAX_ENTRIES,
  KNOWLEDGE_SAVE_MAX_ENTRIES,
  KNOWLEDGE_SEARCH_MAX_LIMIT,
  KNOWLEDGE_SIMILAR_MAX_EXAMPLES,
  KNOWLEDGE_TITLE_MAX,
  KNOWLEDGE_WORKER_PART_MAX,
  knowledgeCitation,
  knowledgeRoutes,
  knowledgeWorkerCharSize,
  knowledgeWorkerTextSize,
  type KnowledgeCollectionsResponse,
  type KnowledgeConceptDetail,
  type KnowledgeConceptSummary,
  type KnowledgeConceptRef,
  type KnowledgeDisagreement,
  type KnowledgeEntryDetail,
  type KnowledgeEntryMeta,
  type KnowledgeEntrySummary,
  type KnowledgeGraphView,
  type KnowledgeGraphsResponse,
  type KnowledgeInsightsResponse,
  type KnowledgeItemResponse,
  type KnowledgeNovelty,
  type KnowledgeMergeRequest,
  type KnowledgeMergeResponse,
  type KnowledgeRelatedReason,
  type KnowledgeSaveItem,
  type KnowledgeSaveRequest,
  type KnowledgeSaveResponse,
  type KnowledgeSearchHit,
  type KnowledgeSearchRequest,
  type KnowledgeSearchFilters,
  type KnowledgeSearchResponse,
  type KnowledgeSimilarEntry,
  type KnowledgeWorkerNextRequest,
  type KnowledgeWorkerNextResponse,
  type KnowledgeWorkerSubmitRequest,
  type KnowledgeWorkerTask,
  type KnowledgeWorkerSubmitResponse,
  type UpdateKnowledgeEntryRequest
} from "@orquester/api";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";

import { closedWorld, defineTool, DESTRUCTIVE, MUTATING, READ_ONLY, type AnyOrquesterTool, type CallContext, type ScopeClaim, type ToolCaller } from "../catalog/contract.ts";
import type { DaemonApi, DaemonMethod } from "../daemon-api.ts";
import { daemonError, ToolError } from "../errors.ts";
import { capText, clipText } from "../result.ts";

// ---------------------------------------------------------------------------
// Limits of what the tools render
// ---------------------------------------------------------------------------

/** A snippet is shown on one line, at most this many characters. */
const KNOWLEDGE_SNIPPET_CHARS = 280;
/** A concept description in a search hit or a list. */
const DESCRIPTION_CHARS = 200;
/**
 * A disagreement's note (an LLM checker's sentence of up to 500 characters, or a graph edge's
 * context): long enough for the point of disagreement, cut at a sentence or word end.
 */
const NOTE_CHARS = 400;
/** A concept's own description in `knowledge_get` (myKG merges descriptions: they can grow). */
const CONCEPT_DESCRIPTION_CHARS = 2_000;
/** A concept, type, edge or attribute name, or an alias, wherever it is shown (myKG's, unbounded). */
const NAME_CHARS = 120;
/** `knowledge_get` shows at most this many UTF-8 bytes of body text, split across the entries it reads. */
const KNOWLEDGE_GET_BODY_MAX_BYTES = 48_000;
/**
 * A whole `knowledge_get` answer stays under this many bytes (text results are not capped by the
 * executor; MAX_RESULT_BYTES is 60 000): with several ids, the body window shrinks to leave room
 * for what is around the bodies.
 */
const KNOWLEDGE_GET_OUTPUT_MAX_BYTES = 57_000;
/** Ids one `knowledge_get` call reads. */
const KNOWLEDGE_GET_MAX_IDS = 5;
/** Lists inside one `knowledge_get` answer: reading one item, and each of several. */
const GET_LIST_MAX = 12;
const GET_LIST_MAX_SEVERAL = 4;
/**
 * A concept's summary positions and its family's, reading one item or several (a family's are
 * written for up to 12 entries; a summary's for up to 8): every one, the reader's own first.
 */
const GET_POSITIONS_MAX = 20;
/** Similar entries shown with an entry (the daemon sends up to 8): reading one, and each of several. */
const GET_SIMILAR_MAX = 8;
const GET_SIMILAR_MAX_SEVERAL = 4;
/**
 * Entries it disagrees with shown with an entry (the daemon sends up to 20), each with its note:
 * every one, reading one entry or several (with several, compactly: {@link compactDisagreementLines}).
 */
const GET_DISAGREEMENTS_MAX = 20;
/** A disagreement's note when `knowledge_get` reads several entries (one line each). */
const COMPACT_NOTE_CHARS = 240;
/** A title quoted in a list line (a search hit's own title line uses KNOWLEDGE_TITLE_MAX). */
const LIST_TITLE_CHARS = 100;
/** A paging cursor, in characters (the daemon's is a short base64url token). */
const KNOWLEDGE_CURSOR_MAX_CHARS = 1_000;
/** A date bound: an ISO date or date-time (the daemon's filter rule, `knowledge/search/filters.ts`). */
const ISO_DATE = /^\d{4}-\d{2}-\d{2}(?:[T ][\d:.]+(?:Z|[+-]\d{2}:?\d{2})?)?$/;
const YEAR = /^\d{4}$/;
/** A query, in characters (the search's own `KNOWLEDGE_QUERY_MAX`). */
const KNOWLEDGE_QUERY_MAX_CHARS = 1_000;
/** A save item's metadata, in characters: the store's limits (`knowledge/store/validate.ts`), which refuse the whole batch. */
const KIND_MAX_CHARS = 40;
const AUTHOR_MAX_CHARS = 120;
const HANDLE_MAX_CHARS = 64;
const URL_MAX_CHARS = 2_048;
/** Collections an agent may create in one save. */
const KNOWLEDGE_NEW_COLLECTIONS_MAX = 10;
/** A worker answer, in characters. */
const KNOWLEDGE_WORKER_ANSWER_MAX_CHARS = 2_000_000;
/** A collection reference: a name (≤ 60) or an id. */
const COLLECTION_REF_MAX = 64;
/** Entries one `knowledge_delete` call removes. */
const KNOWLEDGE_DELETE_MAX_IDS = 50;
/** Items per `knowledge_insights` list: at most (the route takes up to 50), and by default. */
const KNOWLEDGE_INSIGHTS_MAX_LIMIT = 20;
const KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT = 10;
/** Contradicting concept pairs shown for one disagreement; concepts shown for one bridge; an entry's new concepts (the daemon sends up to 8). */
const CONTRADICTION_PAIRS_MAX = 3;
const INSIGHT_CONCEPTS_MAX = 5;
const NOVELTY_CONCEPTS_MAX = 8;
/** Entry ids a concept lists beyond the entries it shows in full. */
const CONCEPT_ENTRY_IDS_MAX = 200;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/** The calling chat: every knowledge route resolves visibility (and workers) from it. */
function sessionIdOf(caller: ToolCaller, tool: string): string {
  if (caller.kind !== "thread") throw new ToolError("TOOL_NOT_FOUND", `${tool} is a chat tool.`);
  return caller.threadId;
}

/** The knowledge base is the daemon's own state and belongs to no project: nothing for the gate to classify. */
const knowledgeScope = (reads: ScopeClaim["reads"], writes: boolean): ScopeClaim => ({ projects: [], sessions: [], reads, writes, causesTurnIn: [] });

const text = (body: string): CallToolResult => ({ content: [{ type: "text", text: body }] });

async function call<T>(api: DaemonApi, method: DaemonMethod, path: string, opts: { body?: unknown; query?: Record<string, string> } = {}): Promise<T> {
  const res = await api.request(method, path, opts);
  if (res.status >= 400) throw daemonError(res);
  return res.body as T;
}

/** `?graph=` of a knowledge route: the graph a tool call names; none: the daemon resolves the chat's own. */
const graphQuery = (graph: string | undefined): Record<string, string> => (graph !== undefined ? { graph } : {});

/** The graphs the calling chat knows (multiple graphs spec, "Who sees what"); none on a failed read. */
async function knownGraphs(api: DaemonApi): Promise<KnowledgeGraphView[]> {
  try {
    const res = await api.request("GET", knowledgeRoutes.graphs);
    if (res.status >= 400) return [];
    const graphs = (res.body as Partial<KnowledgeGraphsResponse> | null)?.graphs;
    return Array.isArray(graphs) ? graphs.filter((graph) => typeof graph?.id === "string" && typeof graph?.name === "string") : [];
  } catch {
    return [];
  }
}

async function collectionsOf(api: DaemonApi, graph: string | undefined): Promise<readonly KnowledgeCollectionsResponse["collections"][number][]> {
  try {
    const res = await api.request("GET", knowledgeRoutes.collections, { query: graphQuery(graph) });
    if (res.status >= 400) return [];
    const collections = (res.body as Partial<KnowledgeCollectionsResponse> | null)?.collections;
    return Array.isArray(collections) ? collections : [];
  } catch {
    return [];
  }
}

/**
 * id → name of every collection of every graph the chat knows (collection ids are unique across
 * graphs, so an entry read by its id needs no graph); on a failed read the ids stand for
 * themselves (the answer still goes out).
 */
async function collectionNames(api: DaemonApi): Promise<Map<string, string>> {
  const graphs = await knownGraphs(api);
  // One graph (or a daemon answering none): the chat's own, as the daemon resolves it.
  const lists = graphs.length > 1 ? await Promise.all(graphs.map((graph) => collectionsOf(api, graph.id))) : [await collectionsOf(api, undefined)];
  return new Map(lists.flat().map((collection) => [collection.id, collection.name] as const));
}

const oneLine = (value: string): string => value.replace(/\s+/g, " ").trim();
/** A graph name on one line, clipped: concept, type, edge and attribute names come from myKG unbounded. */
const label = (value: string): string => clipText(oneLine(value), NAME_CHARS);

/**
 * A note on one line in at most {@link NOTE_CHARS} code points; a longer one is cut after its last
 * sentence that ends past half of that, else at its last word, and ends in "…".
 */
function noteText(note: string, max = NOTE_CHARS): string {
  const text = oneLine(note);
  const { text: head, truncated } = capText(text, max - 1);
  if (!truncated) return text;
  const half = Math.floor(head.length / 2);
  let sentence = -1;
  for (const match of head.matchAll(/[.!?;](?=\s)/g)) sentence = match.index;
  if (sentence >= half) return `${head.slice(0, sentence + 1)} …`;
  const space = head.lastIndexOf(" ");
  return `${(space >= half ? head.slice(0, space) : head).replace(/[\s,;:—–-]+$/u, "")}…`;
}

/** "Om Patel (@om_patel5)", "@om_patel5", "Om Patel" or "". */
function authorLabel(meta: Pick<KnowledgeEntryMeta, "author" | "handle">): string {
  const author = meta.author ? oneLine(meta.author) : "";
  const handle = meta.handle ? `@${oneLine(meta.handle).replace(/^@+/, "")}` : "";
  if (author && handle) return `${author} (${handle})`;
  return author || handle;
}

function inCollections(ids: readonly string[], names: ReadonlyMap<string, string>): string {
  if (ids.length === 0) return "Unfiled";
  return `in ${ids.map((id) => names.get(id) ?? id).join(", ")}`;
}

/** An entry's head line: id · kind · author · date · collections (· linking state when not linked). */
function entryHead(meta: KnowledgeEntryMeta, names: ReadonlyMap<string, string>): string {
  const parts = [meta.id, oneLine(meta.kind) || "note"];
  const who = authorLabel(meta);
  if (who) parts.push(who);
  if (meta.postedAt) parts.push(meta.postedAt.slice(0, 10));
  parts.push(inCollections(meta.collections, names));
  if (meta.linkState !== "linked") parts.push(`linking ${meta.linkState}`);
  return parts.join(" · ");
}

/** An entry summary in three short lines: head, snippet, citation. */
function entryBlock(entry: KnowledgeEntrySummary, names: ReadonlyMap<string, string>, indent = "   "): string[] {
  const lines = [entryHead(entry, names)];
  const snippet = clipText(oneLine(entry.snippet ?? ""), KNOWLEDGE_SNIPPET_CHARS);
  if (snippet) lines.push(`${indent}${snippet}`);
  lines.push(`${indent}cite: ${entry.citation}`);
  return lines;
}

/** A title quoted on one line, clipped. */
const quotedTitle = (title: string, max = LIST_TITLE_CHARS): string => `"${clipText(oneLine(title), max)}"`;

function hitLines(hit: KnowledgeSearchHit, index: number, names: ReadonlyMap<string, string>): string[] {
  const n = `${index + 1}. `;
  if (hit.kind === "entry") {
    const entry = hit.entry;
    const head = [entryHead(entry, names)];
    // An older daemon sends no match: the head stays as it was.
    if (hit.match) {
      head.push(hit.match.band);
      if (hit.match.via.length > 0) head.push(`via ${hit.match.via.join("+")}`);
    }
    const lines = [`${n}${head.join(" · ")}`, `   ${quotedTitle(entry.title, KNOWLEDGE_TITLE_MAX)}`];
    const snippet = clipText(oneLine(entry.snippet ?? ""), KNOWLEDGE_SNIPPET_CHARS);
    if (snippet) lines.push(`   ${snippet}`);
    const passage = hit.match?.passage;
    if (passage) lines.push(`   passage: chars ${passage.start}–${passage.end} (chunk ${passage.chunk + 1}/${passage.chunks})`);
    lines.push(`   cite: ${entry.citation}`);
    return lines;
  }
  const concept = hit.concept;
  const description = concept.description ? `: ${clipText(oneLine(concept.description), DESCRIPTION_CHARS)}` : "";
  // An older daemon sends the ids only.
  const listed = hit.entries && hit.entries.length > 0 ? hit.entries.map((entry) => `${entry.id} ${quotedTitle(entry.title)}`) : hit.entryIds;
  const entries = listed.length > 0 ? ` · entries ${listed.join(", ")}` : "";
  return [`${n}concept ${concept.id} "${label(concept.name)}" (${label(concept.type)})${description}${entries}`];
}

/** The offset of the page a cursor asks for (the daemon's base64url `{v, o, h}`), or null when it cannot be read. */
function cursorOffset(cursor: string): number | null {
  try {
    const value = JSON.parse(Buffer.from(cursor, "base64url").toString("utf8")) as { o?: unknown } | null;
    const offset = value?.o;
    return typeof offset === "number" && Number.isInteger(offset) && offset >= 0 ? offset : null;
  } catch {
    return null;
  }
}

/**
 * Where this page's entries sit among every matching entry (`total` counts entries only: concept
 * hits come on top of them), the next page's cursor, and a hint to narrow a long list.
 */
function pagingFooter(total: number, shown: number, concepts: number, nextCursor: string | null | undefined, cursor: string | undefined): string[] {
  const lines: string[] = [];
  if (shown > 0) {
    // The last page ends at the total even when its cursor cannot be read.
    const start = cursor === undefined ? 0 : (cursorOffset(cursor) ?? (nextCursor ? null : Math.max(0, total - shown)));
    const range = start === null ? `${shown}` : `${start + 1}–${start + shown}`;
    lines.push(`Showing entries ${range} of ${total} matching${concepts > 0 ? ` (the ${concepts} concept${concepts === 1 ? "" : "s"} not counted)` : ""}.`);
  }
  if (nextCursor) lines.push(`Next page: cursor "${nextCursor}".`);
  if (total > shown) lines.push("Too many to read? Narrow it: a more specific query, collections, kinds, authors, years or dates.");
  return lines;
}

/** What the call asked beyond its words: the cursor it paged with, and whether filters narrowed it. */
interface KnowledgeSearchAsked {
  cursor?: string;
  filtered: boolean;
}

/** The search answer as the agent reads it. */
function renderSearch(response: KnowledgeSearchResponse, names: ReadonlyMap<string, string>, asked: KnowledgeSearchAsked = { filtered: false }): string {
  const searched = response.searched.map((id) => names.get(id) ?? id);
  const over = searched.length > 0 ? `over ${searched.join(", ")}` : "over no collection";
  if (response.hits.length === 0) {
    return `No knowledge found (${over}${asked.filtered ? ", with these filters" : ""}). Don't answer as if it came from the knowledge base.`;
  }
  const entries = response.hits.filter((hit) => hit.kind === "entry").length;
  const concepts = response.hits.length - entries;
  const counted = [
    ...(entries > 0 || concepts === 0 ? [`${entries} entr${entries === 1 ? "y" : "ies"}`] : []),
    ...(concepts > 0 ? [`${concepts} concept${concepts === 1 ? "" : "s"}`] : [])
  ].join(" and ");
  const lines = [`${counted} (${over}). Read one whole with knowledge_get; cite each entry you use with its cite link, verbatim.`];
  if (response.hits.some((hit) => hit.kind === "entry" && hit.match?.band === "weak")) lines.push("Weak hits may be unrelated: never cite one as evidence.");
  response.hits.forEach((hit, index) => lines.push(...hitLines(hit, index, names)));
  // An older daemon sends no total: no footer.
  if (typeof response.total === "number") lines.push(...pagingFooter(response.total, entries, concepts, response.nextCursor, asked.cursor));
  return lines.join("\n");
}

const isHighSurrogate = (code: number): boolean => code >= 0xd800 && code <= 0xdbff;
const isLowSurrogate = (code: number): boolean => code >= 0xdc00 && code <= 0xdfff;

/** Where a window asked to start at `from` starts: within the body, and never between the halves of a surrogate pair. */
function windowStart(body: string, from: number): number {
  const start = Math.min(Math.max(0, from), body.length);
  return start > 0 && start < body.length && isLowSurrogate(body.charCodeAt(start)) && isHighSurrogate(body.charCodeAt(start - 1)) ? start - 1 : start;
}

/**
 * The window of `body` from `start` (character offsets: UTF-16 code units, as the daemon's passage
 * offsets are) holding at most `maxBytes` UTF-8 bytes, never splitting a surrogate pair. A lone
 * surrogate counts as the 3 bytes its replacement character takes.
 */
function bodyWindow(body: string, start: number, maxBytes: number): { text: string; end: number } {
  let end = start;
  let bytes = 0;
  while (end < body.length) {
    const code = body.codePointAt(end)!;
    const size = code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
    if (bytes + size > maxBytes) break;
    bytes += size;
    end += code > 0xffff ? 2 : 1;
  }
  return { text: body.slice(start, end), end };
}

/** Split `budget` bytes across bodies that need `needs` bytes: none gets more than it needs; what is left is shared evenly. */
function splitBudget(needs: readonly number[], budget: number): number[] {
  const shares = needs.map(() => 0);
  const order = needs.map((need, index) => ({ need, index })).sort((a, b) => a.need - b.need || a.index - b.index);
  let left = Math.max(0, budget);
  order.forEach(({ need, index }, position) => {
    const share = Math.min(need, Math.floor(left / (order.length - position)));
    shares[index] = share;
    left -= share;
  });
  return shares;
}

/** A body window's footer: where it sits, and the offset to continue from when it is cut. */
function windowFooter(start: number, end: number, length: number, from: number): string | null {
  if (from > length) return `[from=${from} is past the end: the body has ${length} chars]`;
  if (end < length) return `[chars ${start}–${end} of ${length} — continue with from=${end}]`;
  return start > 0 ? `[chars ${start}–${end} of ${length}, the end]` : null;
}

/**
 * Concept names as one list shows them: a name that repeats in it (compared without case) carries
 * its type, so "TikTok, TikTok" reads "TikTok (Channel), TikTok (Organization)".
 */
function conceptLabels(concepts: readonly KnowledgeConceptRef[]): string[] {
  const key = (concept: KnowledgeConceptRef) => oneLine(concept.name).toLowerCase();
  const counts = new Map<string, number>();
  for (const concept of concepts) counts.set(key(concept), (counts.get(key(concept)) ?? 0) + 1);
  return concepts.map((concept) => (counts.get(key(concept))! > 1 ? conceptName(concept) : label(concept.name)));
}

/** "meaning 0.91", "shares concepts A (distinctive), B +2 more", "same author". */
function reasonText(reason: KnowledgeRelatedReason): string {
  if (reason.kind === "meaning") return `meaning ${reason.similarity.toFixed(2)}`;
  if (reason.kind === "author") return "same author";
  if (reason.kind === "contradicts") return reason.note ? `disagrees: ${noteText(reason.note)}` : "disagrees";
  // Few entries have a distinctive concept (absent from an older daemon): it says more than a common one.
  const distinctive = new Set((reason.distinctive ?? []).map((concept) => concept.id));
  const shown = reason.concepts.slice(0, 3);
  const names = conceptLabels(shown);
  const named = shown.map((concept, index) => `${names[index]}${distinctive.has(concept.id) ? " (distinctive)" : ""}`);
  if (named.length === 0) return `shares ${reason.shared} concept${reason.shared === 1 ? "" : "s"}`;
  const more = reason.shared - named.length;
  return `shares concept${reason.shared === 1 ? "" : "s"} ${named.join(", ")}${more > 0 ? ` +${more} more` : ""}`;
}

/** One similar entry: id, title and every reason on one line, its citation on the next. */
function similarLines(item: KnowledgeSimilarEntry): string[] {
  return [[`- ${item.entry.id} ${quotedTitle(item.entry.title)}`, ...item.reasons.map(reasonText)].join(" · "), `  cite: ${item.entry.citation}`];
}

/** "Alternatives pages (Tactic)". */
const conceptName = (concept: KnowledgeConceptRef): string => `${label(concept.name)} (${label(concept.type)})`;
/** "ke_… "Title"". */
const entryRef = (entry: Pick<KnowledgeEntrySummary, "id" | "title">): string => `${entry.id} ${quotedTitle(entry.title)}`;
const entriesCount = (size: number): string => `${size} entr${size === 1 ? "y" : "ies"}`;
/** `cluster "Paid ads" (12 entries)`, or `an unlabelled cluster (3 entries)`. */
const clusterText = (cluster: { label: string | null; size: number }): string =>
  `${cluster.label ? `cluster "${label(cluster.label)}"` : "an unlabelled cluster"} (${entriesCount(cluster.size)})`;
/** Where a disagreement comes from: the concept graph's `contradicts` edges, or an LLM pair check. */
const contradictionSource = (source: "graph" | "checked"): string => (source === "graph" ? "concept graph" : "LLM-checked");

/** "A (Tactic) vs B (Tactic); C (Rule) vs D (Rule) +1 more", or null when there is none. */
function contradictionPairs(pairs: readonly { from: KnowledgeConceptRef; to: KnowledgeConceptRef }[]): string | null {
  if (pairs.length === 0) return null;
  const shown = pairs.slice(0, CONTRADICTION_PAIRS_MAX).map((pair) => `${conceptName(pair.from)} vs ${conceptName(pair.to)}`);
  const more = pairs.length - shown.length;
  return `${shown.join("; ")}${more > 0 ? ` +${more} more` : ""}`;
}

/** A disagreement's note, its concept pairs, indented under its head line. */
function contradictionDetail(note: string | null, pairs: readonly { from: KnowledgeConceptRef; to: KnowledgeConceptRef }[], indent: string): string[] {
  const lines: string[] = [];
  if (note) lines.push(`${indent}note: ${noteText(note)}`);
  const concepts = contradictionPairs(pairs);
  if (concepts) lines.push(`${indent}concepts: ${concepts}`);
  return lines;
}

/** One entry this one disagrees with: id, title, source and its other reasons; the note, concept pairs and citation below. */
function disagreeLines(item: KnowledgeSimilarEntry): string[] {
  const contradicts = item.reasons.flatMap((reason) => (reason.kind === "contradicts" ? [reason] : []));
  const others = item.reasons.filter((reason) => reason.kind !== "contradicts").map(reasonText);
  const sources = [...new Set(contradicts.map((reason) => contradictionSource(reason.source)))];
  const lines = [[`- ${entryRef(item.entry)}`, ...sources, ...others].join(" · ")];
  for (const reason of contradicts) lines.push(...contradictionDetail(reason.note, reason.pairs, "  "));
  lines.push(`  cite: ${item.entry.citation}`);
  return lines;
}

const disagrees = (item: KnowledgeSimilarEntry): boolean => item.reasons.some((reason) => reason.kind === "contradicts");

/** One entry of `disagreements`: id, title, source and closeness; the note, concept pairs and citation below. */
function disagreementLines(item: KnowledgeDisagreement): string[] {
  const head = [`- ${entryRef(item.entry)}`, contradictionSource(item.source)];
  if (item.similarity !== null) head.push(`meaning ${item.similarity.toFixed(2)}`);
  return [head.join(" · "), ...contradictionDetail(item.note, item.pairs, "  "), `  cite: ${item.entry.citation}`];
}

/**
 * One entry of `disagreements` when several entries are read: its head and its note (cut shorter),
 * else its concept pairs; no citation (reading that entry gives it).
 */
function compactDisagreementLines(item: KnowledgeDisagreement): string[] {
  const head = `- ${entryRef(item.entry)} · ${contradictionSource(item.source)}`;
  if (item.note) return [head, `  note: ${noteText(item.note, COMPACT_NOTE_CHARS)}`];
  const concepts = contradictionPairs(item.pairs);
  return concepts ? [head, `  concepts: ${concepts}`] : [head];
}

/** "New here: A (Tactic), B (Rule) · in cluster "Paid ads" (12 entries)". */
function noveltyLine(novelty: KnowledgeNovelty): string {
  const shown = novelty.newConcepts.slice(0, NOVELTY_CONCEPTS_MAX).map(conceptName);
  const more = novelty.newConcepts.length - shown.length;
  const parts = [shown.length > 0 ? `${shown.join(", ")}${more > 0 ? ` +${more} more` : ""}` : "no concept of its own"];
  if (novelty.cluster) parts.push(`in ${clusterText(novelty.cluster)}`);
  return `New here: ${parts.join(" · ")}`;
}

/**
 * An entry's lines down to its body's separator. Reading on (`from` > 0) shows only the head: the
 * concepts and neighbours came with the first window.
 */
function entryLines(detail: KnowledgeEntryDetail, names: ReadonlyMap<string, string>, from: number, several: boolean): string[] {
  const entry = detail.entry;
  const lines = [`cite: ${detail.citation}`, `entry ${entryHead(entry, names)}`, `Title: ${oneLine(entry.title)}`];
  if (entry.url) lines.push(`URL: ${entry.url}`);
  if (from === 0) {
    const listMax = several ? GET_LIST_MAX_SEVERAL : GET_LIST_MAX;
    if (detail.concepts.length > 0) {
      const shown = detail.concepts.slice(0, listMax).map((concept) => `${label(concept.name)} (${label(concept.type)}) [${concept.id}]`);
      const more = detail.concepts.length - shown.length;
      lines.push(`Concepts: ${shown.join(", ")}${more > 0 ? `, +${more} more` : ""}`);
    }
    // Absent from an older daemon.
    if (detail.novelty) lines.push(noveltyLine(detail.novelty));
    const duplicates = detail.possibleDuplicates ?? [];
    if (detail.similar !== undefined) {
      const similarMax = several ? GET_SIMILAR_MAX_SEVERAL : GET_SIMILAR_MAX;
      // An entry it disagrees with is listed first, and only there: every one the daemon lists
      // (`disagreements`), else (an older daemon) the similar entries with a `contradicts` reason.
      const disagreeingIds = new Set<string>();
      if (detail.disagreements !== undefined) {
        const shown = detail.disagreements.slice(0, GET_DISAGREEMENTS_MAX);
        const more = Math.max(detail.disagreementsTotal ?? 0, detail.disagreements.length) - shown.length;
        for (const item of detail.disagreements) disagreeingIds.add(item.entry.id);
        if (shown.length > 0) {
          lines.push("Disagrees with:", ...shown.flatMap(several ? compactDisagreementLines : disagreementLines), ...(more > 0 ? [`+${more} more (knowledge_insights lists every contradiction)`] : []));
        }
      } else {
        const disagreeing = detail.similar.filter(disagrees).slice(0, similarMax);
        for (const item of disagreeing) disagreeingIds.add(item.entry.id);
        if (disagreeing.length > 0) lines.push("Disagrees with:", ...disagreeing.flatMap(disagreeLines));
      }
      // A possible duplicate is listed once, below.
      const duplicateIds = new Set(duplicates.map((duplicate) => duplicate.entry.id));
      const similar = detail.similar.filter((item) => !duplicateIds.has(item.entry.id) && !disagreeingIds.has(item.entry.id) && !disagrees(item)).slice(0, similarMax);
      if (similar.length > 0) lines.push("Similar:", ...similar.flatMap(similarLines));
    } else if (detail.related.length > 0) {
      // An older daemon: the concept-related entries only.
      lines.push("Related:");
      for (const related of detail.related.slice(0, listMax)) lines.push(`- ${entryHead(related, names)}`, `  cite: ${related.citation}`);
    }
    if (duplicates.length > 0) {
      lines.push("Possible duplicates (if one is the same content, knowledge_merge them):");
      for (const duplicate of duplicates.slice(0, 3)) {
        const similarity = duplicate.similarity === null ? "" : ` (${duplicate.similarity.toFixed(2)})`;
        lines.push(`- ${duplicate.entry.id} ${quotedTitle(duplicate.entry.title)}${similarity}`, `  cite: ${duplicate.entry.citation}`);
      }
    }
  }
  lines.push("---");
  return lines;
}

function renderConceptDetail(detail: KnowledgeConceptDetail, names: ReadonlyMap<string, string>, listMax = GET_LIST_MAX): string {
  const concept = detail.concept;
  const lines = [`concept ${concept.id} "${label(concept.name)}" (${label(concept.type)}) · confidence ${concept.confidence.toFixed(2)} · ${inCollections(detail.collections, names)}`];
  if (concept.aliases.length > 0) {
    const more = concept.aliases.length - listMax;
    lines.push(`Aliases: ${concept.aliases.slice(0, listMax).map(label).join(", ")}${more > 0 ? `, +${more} more` : ""}`);
  }
  // Both absent from an older daemon.
  const merged = detail.mergedFrom ?? [];
  if (merged.length > 0) {
    const more = merged.length - listMax;
    lines.push(`Merged from: ${merged.slice(0, listMax).map((other) => `${conceptName(other)} [${other.id}]`).join(", ")}${more > 0 ? `, +${more} more` : ""}`);
  }
  const similarConcepts = detail.similarConcepts ?? [];
  if (similarConcepts.length > 0) {
    lines.push(`Similar concepts: ${similarConcepts.slice(0, 5).map(({ concept: other, similarity }) => `${conceptName(other)} [${other.id}] ${similarity.toFixed(2)}`).join(", ")}`);
  }
  // The neutral summary and each entry's own position (absent from an older daemon, or before it is
  // written). With one, myKG's description is left out: it is often one entry's claim stated as the
  // concept's (that entry's position says it, attributed), and a reader here would take it as fact.
  const summary = detail.summary;
  const citations = new Map(detail.entries.map((entry) => [entry.id, entry.citation]));
  // Every position (up to GET_POSITIONS_MAX), one line each, in the daemon's order (a family's: the
  // entries behind this concept first). Reading several items: by entry id, the claim cut shorter.
  const compact = listMax < GET_LIST_MAX;
  const positionLines = (positions: KnowledgeConceptSummary["positions"]): string[] => {
    const out = positions.slice(0, GET_POSITIONS_MAX).map((position) => {
      const who = label(position.author ?? "unknown author");
      if (compact) return `- ${who} [${position.entryId}]: ${noteText(position.claim, COMPACT_NOTE_CHARS)}`;
      const cite = citations.get(position.entryId) ?? knowledgeCitation({ id: position.entryId, title: position.title, author: position.author, handle: null });
      return `- ${who}: ${clipText(oneLine(position.claim), NOTE_CHARS)} ${cite}`;
    });
    const more = positions.length - out.length;
    return more > 0 ? [...out, `+${more} more`] : out;
  };
  if (summary) {
    lines.push(`Summary: ${clipText(oneLine(summary.text), CONCEPT_DESCRIPTION_CHARS)}`);
    if (summary.positions.length > 0) lines.push("Positions:", ...positionLines(summary.positions));
  } else if (concept.description) lines.push(clipText(concept.description.trim(), CONCEPT_DESCRIPTION_CHARS));
  // Its family: other concepts answering the same question, with every member entry's position (absent from an older daemon).
  const family = detail.family;
  if (family) {
    lines.push(`Family: ${label(family.name)}${family.summary ? ` — ${clipText(oneLine(family.summary.text), CONCEPT_DESCRIPTION_CHARS)}` : ""}`);
    const others = family.concepts.filter((member) => member.id !== concept.id);
    if (others.length > 0) {
      const more = others.length - listMax;
      lines.push(`Family members: ${others.slice(0, listMax).map((member) => `${conceptName(member)} [${member.id}]`).join(", ")}${more > 0 ? `, +${more} more` : ""}`);
    }
    if (family.summary && family.summary.positions.length > 0) lines.push("Family positions:", ...positionLines(family.summary.positions));
  }
  const attributes = Object.entries(concept.attributes).slice(0, listMax);
  if (attributes.length > 0) lines.push(`Attributes: ${attributes.map(([key, attribute]) => `${label(key)}: ${clipText(oneLine(attribute.value), DESCRIPTION_CHARS)}`).join("; ")}`);
  if (detail.entries.length > 0) {
    // Every visible entry counts (`entryIds`; absent from an older daemon): the first (the newest; a
    // Person's own entries first) are shown in full, the others by id, so none goes missing from the list.
    const all = detail.entryIds ?? detail.entries.map((entry) => entry.id);
    const shown = detail.entries.slice(0, listMax);
    const first = concept.type.toLowerCase() === "person" ? "their own first, the first" : "the newest";
    lines.push(all.length > shown.length ? `Entries (${all.length}; ${first} ${shown.length} in full):` : "Entries:");
    for (const entry of shown) {
      const [head, ...rest] = entryBlock(entry, names, "  ");
      lines.push(`- ${head}`, ...rest);
    }
    const shownIds = new Set(shown.map((entry) => entry.id));
    const others = all.filter((id) => !shownIds.has(id));
    if (others.length > 0) {
      const listed = others.slice(0, CONCEPT_ENTRY_IDS_MAX);
      const more = others.length - listed.length;
      lines.push(`- also: ${listed.join(", ")}${more > 0 ? `, +${more} more` : ""}`);
    }
  }
  if (detail.neighbors.length > 0) {
    lines.push("Links:");
    for (const { edge, concept: other } of detail.neighbors.slice(0, listMax * 2)) {
      const arrow = edge.from === concept.id ? `${label(edge.type)} →` : `← ${label(edge.type)}`;
      lines.push(`- ${arrow} ${label(other.name)} (${label(other.type)}) [${other.id}]`);
    }
  }
  return lines.join("\n");
}

/** One id of a get call: what the daemon answered, or its refusal. */
type KnowledgeGetOutcome = { id: string; response: KnowledgeItemResponse } | { id: string; error: ToolError };

/** Room kept for a body window's footer line (its numbers are at most six digits each). */
const WINDOW_FOOTER_BYTES = 100;

/**
 * The get answer as the agent reads it: each item (with several, under a numbered separator), an
 * entry's body in a window from `from`. The windows share KNOWLEDGE_GET_BODY_MAX_BYTES — less when
 * the text around them needs the room to stay under KNOWLEDGE_GET_OUTPUT_MAX_BYTES.
 */
function renderItems(outcomes: readonly KnowledgeGetOutcome[], names: ReadonlyMap<string, string>, from = 0): string {
  const several = outcomes.length > 1;
  const pieces = outcomes.map((outcome, index) => {
    const separator = several ? [`=== ${index + 1}/${outcomes.length} ${outcome.id} ===`] : [];
    if ("error" in outcome) {
      return { head: [...separator, `Not read: ${clipText(oneLine(outcome.error.message), DESCRIPTION_CHARS)} (${outcome.error.code})`].join("\n"), body: null };
    }
    if (outcome.response.kind === "concept") {
      return { head: [...separator, renderConceptDetail(outcome.response.concept, names, several ? GET_LIST_MAX_SEVERAL : GET_LIST_MAX)].join("\n"), body: null };
    }
    const body = outcome.response.entry.entry.body;
    return { head: [...separator, ...entryLines(outcome.response.entry, names, from, several)].join("\n"), body: { text: body, start: windowStart(body, from) } };
  });
  const around = pieces.reduce((sum, piece) => sum + Buffer.byteLength(piece.head, "utf8") + 2 + (piece.body ? WINDOW_FOOTER_BYTES : 0), 0);
  const budget = Math.min(KNOWLEDGE_GET_BODY_MAX_BYTES, KNOWLEDGE_GET_OUTPUT_MAX_BYTES - around);
  const bodies = pieces.flatMap((piece) => (piece.body ? [piece.body] : []));
  const shares = splitBudget(
    bodies.map((body) => Buffer.byteLength(body.text.slice(body.start), "utf8")),
    budget
  );
  let next = 0;
  const out = pieces
    .map((piece) => {
      if (!piece.body) return piece.head;
      const { text: shown, end } = bodyWindow(piece.body.text, piece.body.start, shares[next++]!);
      const footer = windowFooter(piece.body.start, end, piece.body.text.length, from);
      return [piece.head, shown, ...(footer ? [footer] : [])].join("\n");
    })
    .join(several ? "\n\n" : "\n");
  // Only the text around the bodies can still be too long (several large concepts): cut it, and say so.
  if (Buffer.byteLength(out, "utf8") <= KNOWLEDGE_GET_OUTPUT_MAX_BYTES) return out;
  return `${bodyWindow(out, 0, KNOWLEDGE_GET_OUTPUT_MAX_BYTES - 100).text}\n[… the rest is cut at the result limit: read fewer ids at once]`;
}

/** The save answer: what was saved, what was already there (or may be: close in meaning), what was created. */
function renderSave(response: KnowledgeSaveResponse, names: ReadonlyMap<string, string>): string {
  const all = new Map(names);
  for (const created of response.createdCollections) all.set(created.id, created.name);
  const saved = response.results.filter((result) => result.status === "saved").length;
  const duplicates = response.results.length - saved;
  const linking = response.linking === "not-needed" ? "nothing to link" : `linking ${response.linking}`;
  const lines = [`Saved ${saved} entr${saved === 1 ? "y" : "ies"}${duplicates > 0 ? `, ${duplicates} already saved` : ""}; ${linking}.`];
  if (response.createdCollections.length > 0) {
    lines.push(`Created collection${response.createdCollections.length === 1 ? "" : "s"} ${response.createdCollections.map((collection) => `"${collection.name}"`).join(", ")}: tell the user.`);
  }
  for (const result of response.results) {
    const where = inCollections(result.collections, all);
    lines.push(result.status === "saved" ? `- saved ${result.entryId} · ${where} · cite: ${result.citation}` : `- already saved as ${result.entryId} (not saved again; the collections it is in now) · ${where} · cite: ${result.citation}`);
    if (result.status === "saved") {
      // The similarity cluster it joins (absent from an older daemon; null when none yet).
      if (result.cluster) lines.push(`  joins ${clusterText(result.cluster)}`);
      // Close in meaning to an entry already there (absent from an older daemon).
      for (const similar of result.similar ?? []) {
        lines.push(`  possible duplicate of ${similar.entryId} ${quotedTitle(similar.title)} (${similar.similarity.toFixed(2)}) — if it is the same content, knowledge_merge the two`);
      }
    }
  }
  return lines.join("\n");
}

/** The edit answer: what changed, the entry as it is now, its citation (relinking shows in the head). */
function renderUpdate(detail: KnowledgeEntryDetail, changed: readonly string[], names: ReadonlyMap<string, string>): string {
  const entry = detail.entry;
  return [`Updated ${changed.join(", ")}.`, `entry ${entryHead(entry, names)}`, `Title: ${oneLine(entry.title)}`, `cite: ${detail.citation}`].join("\n");
}

/** One id of a delete call: deleted (with what it was), or refused (with the daemon's words). */
type KnowledgeDeleteOutcome = { id: string; deleted: true; title: string } | { id: string; deleted: false; message: string };

/** The delete answer: what was deleted, what was not and why. */
function renderDelete(outcomes: readonly KnowledgeDeleteOutcome[]): string {
  const deleted = outcomes.filter((outcome) => outcome.deleted).length;
  const failed = outcomes.length - deleted;
  const lines = [`Deleted ${deleted} entr${deleted === 1 ? "y" : "ies"}${failed > 0 ? `; ${failed} not deleted` : ""}. Their cite links no longer resolve.`];
  for (const outcome of outcomes) {
    lines.push(outcome.deleted ? `- deleted ${outcome.id} "${clipText(oneLine(outcome.title), NAME_CHARS)}"` : `- not deleted ${outcome.id}: ${clipText(oneLine(outcome.message), DESCRIPTION_CHARS)}`);
  }
  return lines.join("\n");
}

/** The merge answer: the entry kept as it is now, its citation, and what was deleted. */
function renderMerge(response: KnowledgeMergeResponse, names: ReadonlyMap<string, string>): string {
  const entry = response.kept.entry;
  const count = response.deleted.length;
  return [
    `Merged ${count + 1} entries into ${entry.id}; deleted ${response.deleted.join(", ")}. Their cite links no longer resolve: cite the kept one.`,
    `entry ${entryHead(entry, names)}`,
    `Title: ${oneLine(entry.title)}`,
    `cite: ${response.kept.citation}`
  ].join("\n");
}

/**
 * The collections of every graph the chat knows, graph by graph: where `graph` on knowledge_search
 * and knowledge_save can point, and which of them the chat only saves into.
 */
function renderGraphCollections(sections: readonly { graph: KnowledgeGraphView; response: KnowledgeCollectionsResponse }[]): string {
  const lines = [`${sections.length} knowledge graphs: pass graph (a name) to knowledge_search, knowledge_save and knowledge_insights.`];
  for (const { graph, response } of sections) {
    const description = graph.description ? `: ${clipText(oneLine(graph.description), DESCRIPTION_CHARS)}` : "";
    lines.push("", `Graph "${oneLine(graph.name)}"${graph.searchable ? "" : " (save only: this chat does not search it)"}${description}`, renderCollections(response));
  }
  return lines.join("\n");
}

/** Every collection, one line each. */
function renderCollections(response: KnowledgeCollectionsResponse): string {
  const lines = [`${response.collections.length} collection${response.collections.length === 1 ? "" : "s"}, ${response.totalEntries} entries (${response.unfiledCount} unfiled).`];
  for (const collection of response.collections) {
    const description = collection.description ? `: ${clipText(oneLine(collection.description), DESCRIPTION_CHARS)}` : "";
    lines.push(`- ${oneLine(collection.name)} (${collection.entryCount})${description}`);
  }
  if (response.collections.length === 0) lines.push("None yet: knowledge_save can create one (newCollections).");
  return lines.join("\n");
}

/** One insights list: a head with what it is and how many (of how many before the limit), its items numbered; "none" when empty. */
function insightsSection<T>(name: string, gloss: string, items: readonly T[], total: number | undefined, render: (item: T) => string[]): string[] {
  const all = Math.max(total ?? 0, items.length);
  if (all === 0) return [`${name}: none.`];
  const count = items.length === all ? `${all}` : `${items.length} of ${all}`;
  return [`${name}, ${gloss} (${count}):`, ...items.flatMap((item, index) => {
    const [head, ...rest] = render(item);
    return [`${index + 1}. ${head}`, ...rest];
  })];
}

/** How a contradiction's side is named: its author, else its handle, else its title (as a note names it). */
function sideName(entry: Pick<KnowledgeEntrySummary, "author" | "handle" | "title">): string {
  const author = entry.author?.replace(/\s+/g, " ").trim();
  if (author) return label(author);
  const handle = entry.handle?.trim().replace(/^@+/, "");
  return handle ? `@${label(handle)}` : quotedTitle(entry.title, 60);
}

/**
 * A contradiction's `also`, each entry once per side it joins: "also with jason (against Alex
 * Nguyen): ke_… "…""; an older daemon's list without sides as "also: … (the same point)".
 */
function alsoLines(item: KnowledgeInsightsResponse["contradictions"][number]): string[] {
  const joins = item.alsoJoins;
  if (joins && joins.a.length + joins.b.length > 0) {
    const [a, b] = [sideName(item.a), sideName(item.b)];
    const line = (entries: readonly KnowledgeEntrySummary[], side: string, against: string): string[] =>
      entries.length > 0 ? [`   also with ${side} (against ${against}): ${entries.map(entryRef).join("; ")}`] : [];
    return [...line(joins.a, a, b), ...line(joins.b, b, a)];
  }
  const also = [...new Map((item.also ?? []).map((entry) => [entry.id, entry])).values()];
  return also.length > 0 ? [`   also: ${also.map(entryRef).join("; ")} (the same point)`] : [];
}

/** The insights answer: contradictions first, then bridges, single-source concepts and link gaps. */
function renderInsights(response: KnowledgeInsightsResponse, over: readonly string[]): string {
  const where = over.length > 0 ? ` (in ${over.join(", ")})` : "";
  const totals = response.totals;
  const lists = [response.contradictions, response.bridges, response.singleSource, response.gaps];
  if (lists.every((list) => list.length === 0) && Object.values(totals ?? {}).every((count) => !count)) {
    return `No knowledge insights${where}: no contradictions, bridges, single-source concepts or link gaps found.`;
  }
  return [
    `Knowledge insights${where}. Read an entry with knowledge_get; cite each entry you use with its cite link, verbatim.`,
    ...insightsSection("Contradictions", "entries that disagree", response.contradictions, totals?.contradictions, (item) => [
      `${entryRef(item.a)} ↔ ${entryRef(item.b)} · ${contradictionSource(item.source)}${item.similarity === null ? "" : ` · meaning ${item.similarity.toFixed(2)}`}`,
      ...contradictionDetail(item.note, item.pairs, "   "),
      ...alsoLines(item),
      `   cite: ${item.a.citation}`,
      `   cite: ${item.b.citation}`
    ]),
    ...insightsSection("Bridges", "entries tying clusters together", response.bridges, totals?.bridges, (item) => [
      `${entryRef(item.entry)} · links ${item.clusters.map((cluster) => `${cluster.label ? `"${label(cluster.label)}"` : "unlabelled"} (${cluster.size})`).join(", ")}`,
      ...(item.concepts.length > 0 ? [`   via: ${item.concepts.slice(0, INSIGHT_CONCEPTS_MAX).map(conceptName).join(", ")}${item.concepts.length > INSIGHT_CONCEPTS_MAX ? ` +${item.concepts.length - INSIGHT_CONCEPTS_MAX} more` : ""}`] : []),
      `   cite: ${item.entry.citation}`
    ]),
    ...insightsSection("Single source", "claims its cluster discusses that only one entry backs", response.singleSource, totals?.singleSource, (item) => [
      `${conceptName(item.concept)} [${item.concept.id}] → only ${entryRef(item.entry)}${item.cluster ? ` · in ${clusterText(item.cluster)}` : ""}`,
      `   cite: ${item.entry.citation}`
    ]),
    ...insightsSection("Link gaps", "close in meaning, no shared concept", response.gaps, totals?.gaps, (item) => [
      `${entryRef(item.a)} ↔ ${entryRef(item.b)} · meaning ${item.similarity.toFixed(2)} · ${item.queued ? "queued for re-linking" : "not queued"}`
    ])
  ].join("\n");
}

/** A worker's next task (or the word to stop): a task in parts shows its first part. */
function renderWorkerNext(next: KnowledgeWorkerNextResponse): string {
  if (next.kind === "done") return `No task (${next.reason}). End your turn now.`;
  return renderWorkerTask(next.task, workerTaskParts(next.task), 1);
}

/** One part of a worker task's instructions and input; `midLine`: it stops inside a line the next part continues. */
export interface WorkerTaskPart {
  text: string;
  midLine: boolean;
}

/** A task's instructions and input as the worker reads them: what is cut into parts. */
function workerTaskBody(task: KnowledgeWorkerTask): string {
  const lines = task.instructions === null ? [`Instructions: the same as task ${task.sameInstructionsAs ?? "before"}.`] : ["Instructions:", task.instructions];
  lines.push("", "Input:", task.input);
  return lines.join("\n");
}

/** The task's body as one part when it fits one result, else in parts of at most `KNOWLEDGE_WORKER_PART_MAX`. */
export function workerTaskParts(task: KnowledgeWorkerTask): WorkerTaskPart[] {
  const body = workerTaskBody(task);
  return knowledgeWorkerTextSize(body) <= KNOWLEDGE_WORKER_PART_MAX ? [{ text: body, midLine: false }] : splitWorkerText(body, KNOWLEDGE_WORKER_PART_MAX);
}

/**
 * `text` cut into parts of at most `max` serialized size (`knowledgeWorkerTextSize`): at line
 * boundaries (the line break between two parts falls away), and a line longer than a part at a
 * character boundary (never inside a surrogate pair).
 */
export function splitWorkerText(text: string, max: number): WorkerTaskPart[] {
  const parts: WorkerTaskPart[] = [];
  let lines: string[] = [];
  let size = 0;
  const flush = (midLine: boolean): void => {
    parts.push({ text: lines.join("\n"), midLine });
    lines = [];
    size = 0;
  };
  for (const line of text.split("\n")) {
    const lineSize = knowledgeWorkerTextSize(line);
    // A line break takes 2 serialized ("\n").
    const joined = lines.length > 0 ? size + 2 + lineSize : lineSize;
    if (joined <= max) {
      lines.push(line);
      size = joined;
      continue;
    }
    if (lines.length > 0) flush(false);
    if (lineSize <= max) {
      lines.push(line);
      size = lineSize;
      continue;
    }
    let start = 0;
    let chunk = 0;
    for (let i = 0; i < line.length; ) {
      const charSize = knowledgeWorkerCharSize(line, i);
      // A surrogate pair counts 4 on its first unit and is never cut.
      const units = charSize === 4 && line.charCodeAt(i) >= 0xd800 && line.charCodeAt(i) <= 0xdbff ? 2 : 1;
      if (chunk + charSize > max) {
        lines.push(line.slice(start, i));
        flush(true);
        start = i;
        chunk = 0;
      }
      chunk += charSize;
      i += units;
    }
    lines.push(line.slice(start));
    size = chunk;
  }
  if (lines.length > 0 || parts.length === 0) flush(false);
  return parts;
}

/** Part `part` (1-based, in range) of a task; a task in one part is the whole task, with no part line. */
function renderWorkerTask(task: KnowledgeWorkerTask, parts: readonly WorkerTaskPart[], part: number): string {
  // The step is myKG's label of the call, clipped so a part's frame stays within KNOWLEDGE_WORKER_FRAME_MAX.
  const head = `Task ${task.taskId} · step ${clipText(task.step, 100)} · answer ≤ ${task.maxTokens} tokens · ${task.remaining} more waiting`;
  const submit = `knowledge_worker_submit: taskId "${task.taskId}" and the answer — only the JSON text the instructions ask for.`;
  if (parts.length === 1) return [head, parts[0]!.text, "", `Reply with ${submit}`].join("\n");
  const n = parts.length;
  const current = parts[part - 1]!;
  const after =
    part < n
      ? `End of part ${part} of ${n}${current.midLine ? ` (it stops mid-line: part ${part + 1} continues that line)` : ""}. This task is in ${n} parts. Call knowledge_worker_next_task with {"taskId": "${task.taskId}", "part": ${part + 1}}, and so on until you have all ${n} parts; only then answer the whole task with ${submit}`
      : `End of part ${n} of ${n}: you now have the whole task. Answer it with ${submit}`;
  return [head, `This task is in ${n} parts. Part ${part} of ${n}:`, "", current.text, "", after].join("\n");
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

const collectionRef = z.string().trim().min(1).max(COLLECTION_REF_MAX);
/** `graph` on the tools not addressed by an entry id: needed only by a chat that could mean several graphs (the refusal lists them). */
const graphRef = () => z.string().trim().min(1).max(KNOWLEDGE_GRAPH_NAME_MAX).optional().describe("Graph name; only when this chat has several.");
const optionalText = (max: number) => z.string().trim().min(1).max(max).optional();
/** An edit's metadata field: a new value, or null to clear it. */
const clearableText = (max: number) => z.string().trim().min(1).max(max).nullable().optional();
/** An entry id, as citations carry it. */
// Schemas used by more than one field are factories: a zod instance reused inside one tool is
// listed as a JSON-schema "$ref" to the first field, which clients such as Claude Code do not follow
// (they then send the value as a string). `catalog/registry.test.ts` keeps every tool free of them.
const entryId = () => z.string().trim().regex(/^ke_[a-z0-9]{12}$/, "an entry id looks like ke_ and 12 letters or digits");

/** A search's example entries (`similarTo`, `unlike`). */
const exampleIds = () => z.array(entryId()).max(KNOWLEDGE_SIMILAR_MAX_EXAMPLES);
/**
 * A filter list (`kinds`, `authors`): values of at most `max` characters. Refinements here and below,
 * not lengths or patterns: they cost the advertised schema nothing (the family's byte budget), and
 * the daemon checks the same.
 */
const filterValues = (max: number) =>
  z
    .array(
      z
        .string()
        .trim()
        .min(1)
        .refine((value) => value.length <= max, `at most ${max} characters`)
    )
    .max(KNOWLEDGE_FILTER_MAX_VALUES);
const filterYear = z.string().trim().refine((value) => YEAR.test(value), "a year looks like 2025");
const dateBound = () =>
  z
  .string()
  .trim()
  .refine((value) => ISO_DATE.test(value) && !Number.isNaN(Date.parse(value.slice(0, 10))), "a date bound is an ISO date (YYYY-MM-DD) or date-time");

/** The typed filters of a search call (top level, so an agent fills them from the question). */
interface SearchFilterArgs {
  kinds?: string[];
  authors?: string[];
  years?: string[];
  postedAfter?: string;
  postedBefore?: string;
  savedAfter?: string;
  savedBefore?: string;
}

/** A search call's filters as the route takes them: each list once and only when not empty, absent bounds left out; undefined when there are none. */
function toSearchFilters(args: SearchFilterArgs): KnowledgeSearchFilters | undefined {
  const filters: KnowledgeSearchFilters = {};
  for (const key of ["kinds", "authors", "years"] as const) {
    const values = args[key];
    if (values !== undefined && values.length > 0) filters[key] = [...new Set(values)];
  }
  for (const key of ["postedAfter", "postedBefore", "savedAfter", "savedBefore"] as const) {
    const value = args[key];
    if (value !== undefined) filters[key] = value;
  }
  return Object.keys(filters).length > 0 ? filters : undefined;
}

const entryBody = z
  .string()
  .min(1)
  .refine((value) => value.trim() !== "", "body is empty")
  .refine((value) => Buffer.byteLength(value, "utf8") <= KNOWLEDGE_ENTRY_MAX_BYTES, `body is over ${KNOWLEDGE_ENTRY_MAX_BYTES} bytes: split it`);
const entryHandle = z
  .string()
  .trim()
  .min(1)
  // The "@" is dropped before the store counts it.
  .refine((value) => value.replace(/^@+/, "").length <= HANDLE_MAX_CHARS, `a handle is at most ${HANDLE_MAX_CHARS} characters`);

const saveItem = z
  .object({
    body: entryBody.describe("The text, verbatim, site chrome removed."),
    title: optionalText(KNOWLEDGE_TITLE_MAX).describe("Short and descriptive."),
    kind: optionalText(KIND_MAX_CHARS).describe('"post", "thread", "article", "note", "case study"…'),
    author: optionalText(AUTHOR_MAX_CHARS),
    handle: entryHandle.optional().describe("Without the @."),
    url: optionalText(URL_MAX_CHARS),
    postedAt: optionalText(40).describe("ISO date of the original, when shown."),
    collections: z.array(collectionRef).min(1).max(KNOWLEDGE_COLLECTIONS_MAX).describe("Names (or ids); at least one.")
  })
  .strict();

const newCollection = z
  .object({
    name: z.string().trim().min(1).max(KNOWLEDGE_COLLECTION_NAME_MAX),
    description: z.string().trim().min(1).max(KNOWLEDGE_COLLECTION_DESCRIPTION_MAX).describe("One line: what it covers.")
  })
  .strict();

/** A save item as the route takes it: a handle without its "@", absent fields left out. */
function toSaveItem(item: z.infer<typeof saveItem>): KnowledgeSaveItem {
  const handle = item.handle?.replace(/^@+/, "");
  return {
    body: item.body,
    collections: [...new Set(item.collections)],
    ...(item.title !== undefined ? { title: item.title } : {}),
    ...(item.kind !== undefined ? { kind: item.kind } : {}),
    ...(item.author !== undefined ? { author: item.author } : {}),
    ...(handle ? { handle } : {}),
    ...(item.url !== undefined ? { url: item.url } : {}),
    ...(item.postedAt !== undefined ? { postedAt: item.postedAt } : {})
  };
}

const updateFields = {
  title: optionalText(KNOWLEDGE_TITLE_MAX),
  body: entryBody.optional().describe("The whole new text (replaces it)."),
  kind: optionalText(KIND_MAX_CHARS),
  author: clearableText(AUTHOR_MAX_CHARS),
  handle: entryHandle.nullable().optional(),
  url: clearableText(URL_MAX_CHARS),
  postedAt: clearableText(40),
  collections: z.array(collectionRef).min(1).max(KNOWLEDGE_COLLECTIONS_MAX).optional().describe("The new set, replacing the old: names or ids.")
};
type UpdateFields = z.infer<z.ZodObject<typeof updateFields>>;

/** An edit as the route takes it: only the fields passed, a handle without its "@", collections once each. */
function toUpdateRequest(fields: UpdateFields): UpdateKnowledgeEntryRequest {
  const request: UpdateKnowledgeEntryRequest = {};
  if (fields.title !== undefined) request.title = fields.title;
  if (fields.body !== undefined) request.body = fields.body;
  if (fields.kind !== undefined) request.kind = fields.kind;
  if (fields.author !== undefined) request.author = fields.author;
  if (fields.handle !== undefined) request.handle = fields.handle === null ? null : fields.handle.replace(/^@+/, "");
  if (fields.url !== undefined) request.url = fields.url;
  if (fields.postedAt !== undefined) request.postedAt = fields.postedAt;
  if (fields.collections !== undefined) request.collections = [...new Set(fields.collections)];
  return request;
}

// ---------------------------------------------------------------------------
// The tools
// ---------------------------------------------------------------------------

const knowledgeSearch = defineTool({
  name: "knowledge_search",
  title: "Search the knowledge base",
  alwaysLoad: true,
  description:
    "Search the shared knowledge base in the collections this chat can see, by meaning and keywords (query), by example (similarTo) or both; filters narrow it. Use it before deciding on a topic those collections cover; on your own while working, don't announce it. When the user asks you directly, answer from the entries found, paste each used entry's `cite` link verbatim, and never pass off general knowledge as from it. Never cite a weak hit as evidence.",
  input: {
    query: z.string().trim().min(1).max(KNOWLEDGE_QUERY_MAX_CHARS).optional().describe("Needed without similarTo."),
    similarTo: exampleIds().optional().describe("Entry ids: find more like these."),
    unlike: exampleIds().optional().describe("With similarTo: less like these."),
    graph: graphRef(),
    collections: z.array(collectionRef).max(KNOWLEDGE_COLLECTIONS_MAX).optional().describe("Names or ids."),
    kinds: filterValues(KIND_MAX_CHARS).optional().describe('"thread", "article"…'),
    authors: filterValues(AUTHOR_MAX_CHARS).optional().describe("Names or @handles."),
    years: z.array(filterYear).max(KNOWLEDGE_FILTER_MAX_VALUES).optional().describe('"2025" (postedAt, else savedAt).'),
    postedAfter: dateBound().optional().describe("Inclusive ISO date (each bound); posted bounds skip undated entries."),
    postedBefore: dateBound().optional(),
    savedAfter: dateBound().optional(),
    savedBefore: dateBound().optional(),
    sort: z.enum(["relevance", "recent", "newest"]).optional().describe("Default relevance; recent boosts newer; newest: latest saved first."),
    limit: z.number().int().min(1).max(KNOWLEDGE_SEARCH_MAX_LIMIT).optional().describe("Default 8."),
    cursor: z
      .string()
      .trim()
      .min(1)
      .refine((value) => value.length <= KNOWLEDGE_CURSOR_MAX_CHARS, "not a cursor from a footer")
      .optional().describe("The footer's: next page (same other inputs).")
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "read",
  scope: async () => knowledgeScope("content", false),
  annotations: READ_ONLY,
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_search");
    const similarTo = [...new Set(args.similarTo ?? [])];
    const unlike = [...new Set(args.unlike ?? [])];
    if (args.query === undefined && similarTo.length === 0) {
      throw new ToolError("INVALID_ARGUMENT", "Nothing to search for: pass a query, or similarTo with entry ids (from an earlier search) to find entries like them.");
    }
    if (unlike.length > 0 && similarTo.length === 0) throw new ToolError("INVALID_ARGUMENT", "unlike steers a search by example: pass it with similarTo.");
    const filters = toSearchFilters(args);
    const body: KnowledgeSearchRequest = {
      ...(args.query !== undefined ? { query: args.query } : {}),
      sessionId,
      ...(args.collections !== undefined && args.collections.length > 0 ? { collections: [...new Set(args.collections)] } : {}),
      ...(args.limit !== undefined ? { limit: args.limit } : {}),
      ...(filters ? { filters } : {}),
      ...(similarTo.length > 0 ? { similarTo } : {}),
      ...(unlike.length > 0 ? { unlike } : {}),
      ...(args.sort !== undefined ? { sort: args.sort } : {}),
      ...(args.cursor !== undefined ? { cursor: args.cursor } : {})
    };
    const response = await call<KnowledgeSearchResponse>(api, "POST", knowledgeRoutes.search, { body, query: graphQuery(args.graph) });
    return text(renderSearch(response, await collectionNames(api), { filtered: filters !== undefined, ...(args.cursor !== undefined ? { cursor: args.cursor } : {}) }));
  }
});

/** An entry or concept id, as `knowledge_get` takes it. */
const itemId = () => z.string().trim().min(1).max(200);

const knowledgeGet = defineTool({
  name: "knowledge_get",
  title: "Read a knowledge entry",
  description:
    "Read knowledge entries whole — text, metadata, concepts, similar or disagreeing entries, possible duplicates — or a concept (description, entries, links). A cut body's footer gives the from to read on with. Paste the `cite` link of each entry you use, verbatim.",
  input: {
    id: itemId().optional().describe("An entry id (ke_…) or a concept id."),
    ids: z.array(itemId()).min(1).max(KNOWLEDGE_GET_MAX_IDS).optional().describe("Up to 5, instead of id."),
    from: z.number().int().min(0).optional().describe("Character offset into the body (from a footer or a passage)."),
    graph: graphRef().describe("Graph name; only for a concept id when this chat has several graphs.")
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "read",
  scope: async () => knowledgeScope("content", false),
  annotations: READ_ONLY,
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_get");
    if ((args.id === undefined) === (args.ids === undefined)) throw new ToolError("INVALID_ARGUMENT", `Pass id, or ids (up to ${KNOWLEDGE_GET_MAX_IDS}): exactly one of them.`);
    const ids = args.ids !== undefined ? [...new Set(args.ids)] : [args.id!];
    if (args.from !== undefined && args.from > 0 && ids.length > 1) throw new ToolError("INVALID_ARGUMENT", "from reads on in one entry: pass it with id.");
    const outcomes: KnowledgeGetOutcome[] = [];
    let firstError: ToolError | null = null;
    for (const id of ids) {
      try {
        outcomes.push({ id, response: await call<KnowledgeItemResponse>(api, "GET", knowledgeRoutes.item(id), { query: { sessionId, ...graphQuery(args.graph) } }) });
      } catch (error) {
        if (!(error instanceof ToolError)) throw error;
        firstError ??= error;
        outcomes.push({ id, error });
      }
    }
    // Nothing read: the daemon's own refusal (plugin off, no such item) as a clean error.
    if (firstError && outcomes.every((outcome) => "error" in outcome)) throw firstError;
    return text(renderItems(outcomes, await collectionNames(api), args.from ?? 0));
  }
});

const knowledgeSave = defineTool({
  name: "knowledge_save",
  title: "Save to the knowledge base",
  description:
    "Save posts, threads, articles or notes the user gives you to the shared knowledge base; it returns at once (linking runs later). Keep the author's words verbatim: strip only site chrome (\"Post\", \"Ver posts nuevos\", \"Conversación\", \"Copy\", view and like counts, repeated headers); never summarise or reword. One thread = one entry; unrelated posts = separate entries (a bulk import is one call with many). Give each a short descriptive title; fill author, handle, url, postedAt and kind when visible. Choose collections by content, not by this chat: one, several or all that fit (knowledge_collections lists them); you may save into collections this chat can't see. Only when none fits, create one in newCollections, with a description. A duplicate (same URL or text) is reported, not saved twice.",
  input: {
    entries: z.array(saveItem).min(1).max(KNOWLEDGE_SAVE_MAX_ENTRIES),
    newCollections: z.array(newCollection).max(KNOWLEDGE_NEW_COLLECTIONS_MAX).optional().describe("Collections to create first; entries may then name them."),
    graph: graphRef()
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "act",
  // Saving is what the user asked for, changes only the knowledge base, and must stay fast: no card, and allowed while planning.
  planSafe: true,
  scope: async () => knowledgeScope("none", true),
  annotations: closedWorld(MUTATING),
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_save");
    const body: KnowledgeSaveRequest = {
      entries: args.entries.map(toSaveItem),
      sessionId,
      ...(args.newCollections !== undefined && args.newCollections.length > 0 ? { newCollections: args.newCollections } : {})
    };
    const response = await call<KnowledgeSaveResponse>(api, "POST", knowledgeRoutes.save, { body, query: graphQuery(args.graph) });
    return text(renderSave(response, await collectionNames(api)));
  }
});

const knowledgeUpdate = defineTool({
  name: "knowledge_update",
  title: "Edit a knowledge entry",
  description:
    "Edit one entry in place (id from knowledge_search). Only the fields you pass change; collections replaces the set; null clears author, handle, url or postedAt. Correct an entry with this, not a second save. Keep saved posts verbatim unless the user asks. A changed text or title is linked again.",
  input: { id: entryId().describe("The entry's id (ke_…)."), ...updateFields },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "act",
  scope: async () => knowledgeScope("none", true),
  annotations: closedWorld(MUTATING),
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_update");
    const { id, ...fields } = args;
    const body = toUpdateRequest(fields);
    const changed = Object.keys(body);
    if (changed.length === 0) throw new ToolError("INVALID_ARGUMENT", "Nothing to change: pass at least one field besides id.");
    const detail = await call<KnowledgeEntryDetail>(api, "PATCH", knowledgeRoutes.entry(id), { body, query: { sessionId } });
    return text(renderUpdate(detail, changed, await collectionNames(api)));
  }
});

const knowledgeDelete = defineTool({
  name: "knowledge_delete",
  title: "Delete knowledge entries",
  description:
    "Delete entries for good (ids from knowledge_search). There is no undo: delete only what the user asked to remove, or entries you saved by mistake. Each id is reported deleted or not, with the reason.",
  input: { ids: z.array(entryId()).min(1).max(KNOWLEDGE_DELETE_MAX_IDS).describe("Entry ids (ke_…).") },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "act",
  scope: async () => knowledgeScope("none", true),
  annotations: closedWorld(DESTRUCTIVE),
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_delete");
    const outcomes: KnowledgeDeleteOutcome[] = [];
    let firstError: ToolError | null = null;
    for (const id of new Set(args.ids)) {
      try {
        // Read first: the answer names what was deleted, and a hidden entry is refused like an unknown one.
        const detail = await call<KnowledgeEntryDetail>(api, "GET", knowledgeRoutes.entry(id), { query: { sessionId } });
        await call<unknown>(api, "DELETE", knowledgeRoutes.entry(id), { query: { sessionId } });
        outcomes.push({ id, deleted: true, title: detail.entry.title });
      } catch (error) {
        if (!(error instanceof ToolError)) throw error;
        firstError ??= error;
        outcomes.push({ id, deleted: false, message: error.message });
      }
    }
    // Nothing deleted: the daemon's own refusal (plugin off, no such entry) as a clean error.
    if (firstError && outcomes.every((outcome) => !outcome.deleted)) throw firstError;
    return text(renderDelete(outcomes));
  }
});

const knowledgeMerge = defineTool({
  name: "knowledge_merge",
  title: "Merge knowledge entries",
  description:
    "Merge duplicate entries into one: the kept one gets all their collections (and title, body if given); the others are deleted. No undo.",
  input: {
    ids: z.array(entryId()).min(2).max(KNOWLEDGE_MERGE_MAX_ENTRIES),
    keep: entryId().optional().describe("One of ids; default the oldest."),
    title: optionalText(KNOWLEDGE_TITLE_MAX),
    body: entryBody.optional().describe("The combined text; default the kept one's.")
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "act",
  scope: async () => knowledgeScope("none", true),
  annotations: closedWorld(DESTRUCTIVE),
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_merge");
    const ids = [...new Set(args.ids)];
    if (ids.length < 2) throw new ToolError("INVALID_ARGUMENT", "Pass at least two different entry ids to merge.");
    if (args.keep !== undefined && !ids.includes(args.keep)) throw new ToolError("INVALID_ARGUMENT", "keep must be one of ids.");
    const body: KnowledgeMergeRequest = {
      ids,
      sessionId,
      ...(args.keep !== undefined ? { keep: args.keep } : {}),
      ...(args.title !== undefined ? { title: args.title } : {}),
      ...(args.body !== undefined ? { body: args.body } : {})
    };
    const response = await call<KnowledgeMergeResponse>(api, "POST", knowledgeRoutes.entriesMerge, { body });
    return text(renderMerge(response, await collectionNames(api)));
  }
});

const knowledgeCollections = defineTool({
  name: "knowledge_collections",
  title: "List knowledge collections",
  description:
    "Every knowledge collection — name, entry count, description — to choose where knowledge_save files an entry. It lists all of them, including ones this chat does not search.",
  input: { graph: graphRef() },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "read",
  scope: async () => knowledgeScope("metadata", false),
  annotations: READ_ONLY,
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    sessionIdOf(caller, "knowledge_collections");
    // No graph named: every graph the chat knows (this is how it learns it may save into one it does not search).
    const graphs = args.graph === undefined ? await knownGraphs(api) : [];
    if (graphs.length > 1) {
      const sections = await Promise.all(
        graphs.map(async (graph) => ({ graph, response: await call<KnowledgeCollectionsResponse>(api, "GET", knowledgeRoutes.collections, { query: graphQuery(graph.id) }) }))
      );
      return text(renderGraphCollections(sections));
    }
    return text(renderCollections(await call<KnowledgeCollectionsResponse>(api, "GET", knowledgeRoutes.collections, { query: graphQuery(args.graph) })));
  }
});

/**
 * The insights query's comma-joined collections. The route splits on commas, so a name holding one
 * goes by its collection's id (a name matches case-insensitively, as the daemon's do).
 */
async function insightsCollections(api: DaemonApi, refs: readonly string[]): Promise<string> {
  const names = refs.some((ref) => ref.includes(",")) ? await collectionNames(api) : new Map<string, string>();
  return refs
    .map((ref) => {
      if (!ref.includes(",")) return ref;
      const wanted = ref.toLowerCase();
      for (const [id, name] of names) if (name.toLowerCase() === wanted) return id;
      throw new ToolError("INVALID_ARGUMENT", `No collection named "${clipText(ref, COLLECTION_REF_MAX)}": knowledge_collections lists them.`);
    })
    .join(",");
}

/** A 404 that names no knowledge code: the daemon predates the route (a knowledge refusal has its own code). */
function missingRoute(status: number, body: unknown): boolean {
  const code = body !== null && typeof body === "object" ? (body as { code?: unknown }).code : undefined;
  return status === 404 && !(typeof code === "string" && code.startsWith("KNOWLEDGE_"));
}

const knowledgeInsights = defineTool({
  name: "knowledge_insights",
  title: "Knowledge insights",
  description:
    "What crossing the knowledge base's concepts and similarity shows: entries that contradict each other (with why), bridge entries tying topic clusters, claims only one entry backs, close entries sharing no concept.",
  input: {
    collections: z.array(collectionRef).max(KNOWLEDGE_COLLECTIONS_MAX).optional().describe("Names or ids."),
    limit: z.number().int().min(1).max(KNOWLEDGE_INSIGHTS_MAX_LIMIT).optional().describe(`Per list; default ${KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT}.`),
    graph: graphRef()
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "read",
  scope: async () => knowledgeScope("content", false),
  annotations: READ_ONLY,
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_insights");
    const refs = [...new Set(args.collections ?? [])];
    const query: Record<string, string> = { sessionId, limit: String(args.limit ?? KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT), ...graphQuery(args.graph) };
    if (refs.length > 0) query.collections = await insightsCollections(api, refs);
    const res = await api.request("GET", knowledgeRoutes.insights, { query });
    if (missingRoute(res.status, res.body)) {
      throw new ToolError("NOT_FOUND", "This Orquester server has no insights yet (it predates them): use knowledge_search and knowledge_get.");
    }
    if (res.status >= 400) throw daemonError(res);
    return text(renderInsights(res.body as KnowledgeInsightsResponse, refs));
  }
});

const workerNextTask = defineTool({
  name: "knowledge_worker_next_task",
  title: "Next indexing task",
  description:
    "Knowledge Graph indexing sessions only: the next extraction task — its instructions (sent once per step; later \"the same as task N\") and its input — or none left, and then you end your turn. A long task comes in parts: taskId and part read one.",
  input: {
    taskId: z.string().trim().min(1).max(200).optional(),
    part: z.number().int().min(1).optional()
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "act",
  planSafe: true,
  scope: async () => knowledgeScope("none", true),
  annotations: closedWorld(MUTATING),
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_worker_next_task");
    if (args.taskId === undefined) {
      if (args.part !== undefined) throw new ToolError("INVALID_ARGUMENT", "A part needs the taskId of the task it belongs to.");
      return text(renderWorkerNext(await call<KnowledgeWorkerNextResponse>(api, "POST", knowledgeRoutes.workerNext, { body: { sessionId } })));
    }
    // A part of the task this chat holds: the daemon reads it again without waiting, leasing or counting anything.
    const body: KnowledgeWorkerNextRequest = { sessionId, taskId: args.taskId };
    const next = await call<KnowledgeWorkerNextResponse>(api, "POST", knowledgeRoutes.workerNext, { body });
    if (next.kind === "done") return text(renderWorkerNext(next));
    const parts = workerTaskParts(next.task);
    const part = args.part ?? 1;
    if (part > parts.length) {
      const range = parts.length === 1 ? "it is not in parts, ask for part 1" : `ask for a part from 1 to ${parts.length}`;
      throw new ToolError("INVALID_ARGUMENT", `Task ${clipText(args.taskId, 100)} has ${parts.length} part${parts.length === 1 ? "" : "s"}: ${range}.`);
    }
    return text(renderWorkerTask(next.task, parts, part));
  }
});

const workerSubmit = defineTool({
  name: "knowledge_worker_submit",
  title: "Submit an indexing answer",
  description:
    "Knowledge Graph indexing sessions only: submit a task's answer — exactly the JSON text its instructions ask for, nothing around it. A valid answer returns the next task; an invalid one is refused with the parse error: fix it and submit the same task again.",
  input: {
    taskId: z.string().trim().min(1).max(200),
    answer: z.string().min(1).max(KNOWLEDGE_WORKER_ANSWER_MAX_CHARS)
  },
  audiences: ["chat"],
  toolset: "knowledge",
  tier: "act",
  planSafe: true,
  scope: async () => knowledgeScope("none", true),
  annotations: closedWorld(MUTATING),
  resultKind: "text",
  async run(args, { api, caller }: CallContext) {
    const sessionId = sessionIdOf(caller, "knowledge_worker_submit");
    const body: KnowledgeWorkerSubmitRequest = { sessionId, taskId: args.taskId, answer: args.answer };
    const response = await call<KnowledgeWorkerSubmitResponse>(api, "POST", knowledgeRoutes.workerSubmit, { body });
    if (!response.accepted) {
      // The daemon's own words say what to do next (redo it, call for the next task, or end the turn).
      throw new ToolError("KNOWLEDGE_INVALID", `The answer to task ${clipText(args.taskId, 100)} was refused: ${clipText(response.error, 2_000)}`);
    }
    return text(`Accepted.\n${renderWorkerNext(response.next)}`);
  }
});

/** This family in the catalog (`../catalog/index.ts`). */
export const knowledgeFamily: readonly AnyOrquesterTool[] = [knowledgeSearch, knowledgeGet, knowledgeSave, knowledgeUpdate, knowledgeDelete, knowledgeMerge, knowledgeCollections, knowledgeInsights, workerNextTask, workerSubmit];
