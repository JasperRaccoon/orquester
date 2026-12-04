/**
 * Knowledge Graph linking — automatic re-linking (phase 2 spec, "Automatic re-linking", "Link gaps").
 *
 * Entries linked before neighbour context existed (frontmatter `linkContext` absent or below
 * {@link LINK_CONTEXT_VERSION}) and the entries of link gaps (pairs very close in meaning that share
 * no concept, `search/gaps.ts`) are linked again, with context, through the normal run cadence:
 *
 * - Only while no save waits: a run with pending entries links those (plus the batch in flux, below);
 *   a run with none takes up to {@link relinkBatchMax} backlog entries (`update` mode). Re-linked
 *   entries are not new content: they never count toward schema growth.
 * - Only while neighbour context can be built (an embedder is loaded), and only entries with a
 *   vector (no vector, no neighbours: re-linking it would buy nothing — a model install or a backfill
 *   in progress never spends tokens on context-less re-links).
 * - Once per entry, linking-context version and content hash (`relink.attempts`): an entry re-linked
 *   at the current version and hash is not taken again even if its version could not be recorded
 *   (no context block for it, a write that failed, a file that does not read), so nothing loops.
 * - An entry a run failed to extract (myKG's `failed_chunks.json`, or a Pass 2 batch myKG failed:
 *   it is out of the graph) is re-linked too, the same as a re-link that failed: tried again up to
 *   {@link RELINK_RETRIES_MAX} more times at that version and hash, then given up on (the run's
 *   `lastError` names it; an edit tries again). Re-linking clears its cached answer, so the answer
 *   that failed is not given to myKG again.
 * - The order: the batch in flux (`prepared`), then failed re-links due a retry, then gap-queued
 *   entries, then outdated ones, oldest save first.
 *
 * myKG would not re-extract an unchanged entry, and would answer it from its cache if it did, so
 * before the child of a run with a batch is spawned ({@link prepareRelinkBatch}):
 * 1. the entries' keys are dropped from `file_manifest.json` and the committed copy
 *    (`mykg-files.ts` `dropManifestEntries`): myKG's `--update` sees them as new, evicts their shards
 *    (per-file and `pass2_raw_batches`) and extracts them again;
 * 2. their cached Pass 2 answers are removed (`inbox.ts` `clearAnsweredTasks`, each task's document
 *    matched to exactly one entry, `context.ts`): myKG asks again under the same task id, and the
 *    worker's view of that task
 *    carries the context. myKG's prompt is unchanged, so this is the only way the new prompt is used.
 * Step 2 runs once per entry (`prepared`, persisted before the spawn): a resumed or retried run
 * keeps the answers it already got WITH context. Step 1 runs every time (idempotent). An entry
 * leaves `prepared` once a run that succeeded gave it a verdict.
 *
 * Resumable and idempotent: the backlog is read from the entries themselves; the run record keeps
 * its batch (`relinkEntryIds`); pauses are the run queue's own (plugin off, not installed, usage
 * limit, no account, error retry).
 */

import type { KnowledgeEntryMeta } from "@orquester/api";
import type { KnowledgeRelinkAttemptRecord, KnowledgeRelinkStateRecord } from "@orquester/config";
import type { KnowledgeVectorIndex } from "../ports.ts";
import { findLinkGaps } from "../search/gaps.ts";
import { documentOf, LINK_CONTEXT_VERSION } from "./context.ts";
import { clearAnsweredTasks } from "./inbox.ts";
import { dropManifestEntries, type MykgSessionPaths } from "./mykg-files.ts";

export { LINK_CONTEXT_VERSION };

/** Entries re-linked by one run at most, with few worker chats ({@link relinkBatchMax}). */
export const RELINK_BATCH_MAX = 25;
/** Re-linked entries per worker chat in one run: each run pays myKG's whole pipeline once, so more chats take a larger batch. */
export const RELINK_ENTRIES_PER_CHAT = 5;

/** Entries one run re-links at most with `concurrency` worker chats: {@link RELINK_ENTRIES_PER_CHAT} each, at least {@link RELINK_BATCH_MAX}. */
export function relinkBatchMax(concurrency: number): number {
  return Math.max(RELINK_BATCH_MAX, Math.floor(concurrency) * RELINK_ENTRIES_PER_CHAT);
}
/** Link-gap pairs considered after a graph load, closest first. */
export const LINK_GAPS_MAX = 200;
/** Re-links of an entry whose re-link failed to extract it, at one version and content hash, after the first. */
export const RELINK_RETRIES_MAX = 2;

export interface RelinkStore {
  listMeta(): readonly KnowledgeEntryMeta[];
  getMeta(id: string): KnowledgeEntryMeta | null;
  linkContext(id: string): number | null;
}

/** Linked with an older (or no) context version. */
export function isOutdated(store: RelinkStore, meta: KnowledgeEntryMeta): boolean {
  return meta.linkState === "linked" && (store.linkContext(meta.id) ?? 0) < LINK_CONTEXT_VERSION;
}

/** The entry's last re-link, when it was at the current linking-context version and its current content. */
function attemptNow(relink: KnowledgeRelinkStateRecord, meta: Pick<KnowledgeEntryMeta, "id" | "contentHash">): KnowledgeRelinkAttemptRecord | null {
  const attempt = Object.prototype.hasOwnProperty.call(relink.attempts, meta.id) ? relink.attempts[meta.id]! : null;
  return attempt && attempt.version === LINK_CONTEXT_VERSION && attempt.contentHash === meta.contentHash ? attempt : null;
}

/**
 * A failed entry due another try: one no re-link took at this version and content yet (a run failed
 * to extract it), or one whose re-link failed and has retries left.
 */
export function relinkRetryDue(relink: KnowledgeRelinkStateRecord, meta: KnowledgeEntryMeta): boolean {
  if (meta.linkState !== "failed") return false;
  const attempt = attemptNow(relink, meta);
  return attempt === null || attempt.failures <= RELINK_RETRIES_MAX;
}

/**
 * Entries still to re-link, in the order they are taken (see the module header). `exclude`: the
 * pending entries (a save's run links them anyway). `candidates`: whether new entries may join
 * (false while context cannot be built: only the batch in flux is kept). `hasVector`: whether the
 * entry has a vector from the current model (one without is never taken). `linked`: whether linked
 * entries are re-linked (gap-queued and outdated ones; the `relink` setting): off, only the batch
 * in flux and failed entries due a retry are taken.
 */
export function relinkBacklog(
  relink: KnowledgeRelinkStateRecord,
  store: RelinkStore,
  exclude: ReadonlySet<string>,
  candidates: boolean,
  hasVector: (id: string) => boolean = () => true,
  linked = true
): string[] {
  const out = new Set<string>();
  for (const id of relink.prepared) if (store.getMeta(id) && !exclude.has(id)) out.add(id);
  if (!candidates) return [...out];
  const bySave = (a: KnowledgeEntryMeta, b: KnowledgeEntryMeta): number => (a.savedAt < b.savedAt ? -1 : a.savedAt > b.savedAt ? 1 : a.id < b.id ? -1 : 1);
  const metas = store.listMeta().filter((meta) => !exclude.has(meta.id) && hasVector(meta.id));
  for (const meta of metas.filter((m) => relinkRetryDue(relink, m)).sort(bySave)) out.add(meta.id);
  if (!linked) return [...out];
  for (const id of relink.gapQueue) {
    const meta = store.getMeta(id);
    if (meta && meta.linkState === "linked" && !exclude.has(id) && hasVector(id)) out.add(id);
  }
  // Re-linked at this version and content already: its version could not be recorded (no context
  // block for it, or the write failed); taking it again would only loop.
  for (const meta of metas.filter((m) => isOutdated(store, m) && attemptNow(relink, m) === null).sort(bySave)) out.add(meta.id);
  return [...out];
}

/**
 * Records the re-link of each of a successful run's batch entries that got a verdict (`failed`: its
 * extraction failed) at the current version and its content hash then. Answers the entries given up
 * on now (failed past {@link RELINK_RETRIES_MAX} retries).
 */
export function recordRelinkAttempts(relink: KnowledgeRelinkStateRecord, settled: readonly { id: string; contentHash: string; failed: boolean }[]): string[] {
  const givenUp: string[] = [];
  for (const { id, contentHash, failed } of settled) {
    const before = attemptNow(relink, { id, contentHash });
    const failures = failed ? (before?.failures ?? 0) + 1 : 0;
    const record: KnowledgeRelinkAttemptRecord = { version: LINK_CONTEXT_VERSION, contentHash, failures };
    // `defineProperty`, not assignment: an id such as `__proto__` stays an own key.
    Object.defineProperty(relink.attempts, id, { value: record, enumerable: true, writable: true, configurable: true });
    if (failures === RELINK_RETRIES_MAX + 1) givenUp.push(id);
  }
  return givenUp;
}

/** The next run's batch: everything in flux, then the backlog up to `max` ({@link relinkBatchMax}). */
export function pickRelinkBatch(relink: KnowledgeRelinkStateRecord, backlog: readonly string[], withPending: boolean, max: number = RELINK_BATCH_MAX): string[] {
  const prepared = new Set(relink.prepared);
  const inFlux = backlog.filter((id) => prepared.has(id));
  // A save's run carries only the batch in flux (myKG re-extracts it anyway): saves are served first.
  if (withPending) return inFlux;
  const rest = backlog.filter((id) => !prepared.has(id));
  return [...inFlux, ...rest.slice(0, Math.max(0, max - inFlux.length))];
}

/** Status `relink`: null when nothing is left. */
export function relinkStatus(relink: KnowledgeRelinkStateRecord, pending: number): { pending: number; done: number; total: number } | null {
  return pending === 0 ? null : { pending, done: relink.done, total: pending + relink.done };
}

/**
 * A successful run's verdicts: `settled` entries (linked or failed) leave the gap queue and the batch
 * in flux; the batch's settled entries count as done. Ids no longer stored are dropped everywhere.
 */
export function settleRelink(relink: KnowledgeRelinkStateRecord, settled: readonly string[], batch: readonly string[], exists: (id: string) => boolean): void {
  const gone = new Set(settled);
  const inBatch = new Set(batch);
  relink.done += settled.filter((id) => inBatch.has(id)).length;
  relink.gapQueue = relink.gapQueue.filter((id) => !gone.has(id) && exists(id));
  relink.prepared = relink.prepared.filter((id) => !gone.has(id) && exists(id));
  for (const key of Object.keys(relink.gapPairs)) {
    const [a, b] = key.split(" ");
    if (!a || !b || !exists(a) || !exists(b)) delete relink.gapPairs[key];
  }
  for (const id of Object.keys(relink.attempts)) if (!exists(id)) delete relink.attempts[id];
}

/** Nothing is left: the next wave counts from zero. */
export function resetRelinkWave(relink: KnowledgeRelinkStateRecord, backlog: number): void {
  if (backlog === 0) relink.done = 0;
}

export interface QueueLinkGapsOptions {
  /** Linked entries (all of them: re-linking is not scoped). */
  ids: readonly string[];
  index: KnowledgeVectorIndex;
  conceptsOf: (entryId: string) => readonly string[];
  hashOf: (entryId: string) => string | null;
  /** The model's `strong` threshold. */
  minimum: number;
}

/**
 * Link gaps after a graph load: both entries of each NEW pair join the gap queue once. A pair is
 * recorded with both content hashes, so it is queued again only after one of them is edited.
 * Answers the entries newly queued.
 */
export async function queueLinkGaps(relink: KnowledgeRelinkStateRecord, options: QueueLinkGapsOptions): Promise<string[]> {
  // A pair already recorded at both entries' current hashes is left out inside the scan, so the
  // limit counts new pairs only (else the queue would stop growing after the first LINK_GAPS_MAX).
  const recorded = (a: string, b: string): boolean => {
    const hashA = options.hashOf(a);
    const hashB = options.hashOf(b);
    return hashA !== null && hashB !== null && relink.gapPairs[`${a} ${b}`] === `${hashA} ${hashB}`;
  };
  const pairs = await findLinkGaps({ ids: options.ids, index: options.index, conceptsOf: options.conceptsOf, minimum: options.minimum, limit: LINK_GAPS_MAX, exclude: recorded });
  const queued = new Set(relink.gapQueue);
  const added: string[] = [];
  for (const pair of pairs) {
    const hashA = options.hashOf(pair.a);
    const hashB = options.hashOf(pair.b);
    if (!hashA || !hashB) continue;
    const key = `${pair.a} ${pair.b}`;
    const hashes = `${hashA} ${hashB}`;
    if (relink.gapPairs[key] === hashes) continue;
    relink.gapPairs[key] = hashes;
    for (const id of [pair.a, pair.b]) {
      if (queued.has(id)) continue;
      queued.add(id);
      added.push(id);
    }
  }
  relink.gapQueue = [...queued];
  return added;
}

/**
 * Before the child of a run with a re-link batch starts (see the module header): drops the batch's
 * manifest keys (always) and clears the cached Pass 2 answers whose document `fresh` claims (one of
 * the entries not yet `prepared`: the document located to exactly that entry, `context.ts`
 * `EntryDocumentLocator.locate`; null: none). The caller records them as `prepared` and persists
 * that before spawning. Answers the task ids cleared.
 */
export async function prepareRelinkBatch(paths: MykgSessionPaths, batch: readonly string[], fresh: ((document: string) => boolean) | null): Promise<string[]> {
  await dropManifestEntries(paths, batch);
  if (!fresh) return [];
  return clearAnsweredTasks(paths.intermediate, (envelope) => {
    if (envelope.step !== "pass2") return false;
    const document = documentOf(envelope.user);
    return document !== null && fresh(document);
  });
}
