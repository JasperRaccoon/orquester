/**
 * The thread store — `<appdir>/daemon/agent/`.
 *
 * ```
 * <rootDir>/
 *   threads/<threadId>/
 *     meta.json          the head, rewritten atomically every 50 events and on turn end
 *     events.ndjson      append-only domain events, per-thread monotonic `seq`
 *     state.json         the fold snapshot: a cache of the fold as of one seq
 *     raw.ndjson         provider frames, rotated + redacted
 *     attachments/<thread>-<uuid>.<ext>   the id `<thread>-<uuid>-<ext>`
 *   pending-attachments/ uploads made before their thread existed, swept after 24 h
 *   receipts.json        commandId -> {seq, status}, a ring of 500
 * ```
 *
 * Invariants:
 * - **`seq` is per thread and monotonic.** There is no global ordering to wait
 *   on, because subscriptions are per thread anyway. Every append for one
 *   thread runs on that thread's own promise chain, so two concurrent callers
 *   can never mint the same sequence.
 * - **The receipt is written in the same step that appends the events**, and
 *   strictly AFTER them: a receipt must never exist for events that did not
 *   land. The opposite ordering would make a crash between the two look like a
 *   completed command with no record of it.
 * - **A thread directory that fails to parse marks THAT thread `error`** with
 *   the parse message. It never affects other threads or host startup, which
 *   is why every read path is per-thread and try/caught, and why
 *   `parseAgentThreadHead` returns null rather than throwing.
 * - **A malformed line truncates the fold at that point** rather than
 *   discarding the file: `readAll`/`readTail` stop at the first line that does
 *   not decode and answer `truncated: true`, and the stream turns that into a
 *   snapshot rather than a replay.
 */

import { constants as fsConstants, createReadStream } from "node:fs";
import * as fsp from "node:fs/promises";
import * as path from "node:path";

import {
  AGENT_RECEIPTS_RING_SIZE,
  createDefaultAgentReceiptsFile,
  parseAgentDomainEvent,
  parseAgentProviderSessionBinding,
  parseAgentReceiptsFile,
  parseAgentThreadHead
} from "@orquester/config";
import type {
  AgentAdapterId,
  AttachmentRef,
  CommandReceipt,
  DomainEvent,
  FoldSnapshotFile,
  ProviderSessionBinding,
  ProviderSessionBindingPatch,
  ThreadActivityItem,
  ThreadFoldState,
  ThreadHead,
  ThreadItem,
  ThreadItemOutputResponse,
  ThreadItemOutputWindowQuery,
  ThreadItemOutputWindowResponse
} from "@orquester/api/agent-chat";
import {
  AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES,
  FOLD_SNAPSHOT_VERSION,
  MAX_TURN_FILE_BYTES,
  MAX_TURN_IMAGE_BYTES,
  SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES,
  applyDomainEvent,
  applyFullHistoryEvent,
  createEmptyThreadState,
  deserializeFoldState,
  htmlRenderReferenceOfActivityPayload,
  imageToolReferenceOfActivityPayload,
  mcpAppReferenceOfActivityPayload,
  isHtmlRenderAttachmentId,
  parseFoldSnapshotFile,
  projectHead,
  serializeFoldState
} from "@orquester/api/agent-chat";

import type {
  AppendResult,
  AppendableDomainEvent,
  AttachmentPutInput,
  Clock,
  EventPosition,
  EventsFromResult,
  ForeignThreadRead,
  IdGen,
  ThreadStore,
  ThreadTail
} from "../services.ts";
import { threadNotFound } from "../orchestration/errors.ts";
import { THREAD_ID_PATTERN } from "../orchestration/ownership.ts";
import { systemClock, systemIdGen } from "../orchestration/runtime-seams.ts";
import {
  PARTIAL_UPLOAD_MAX_AGE_MS,
  PENDING_ATTACHMENT_MAX_AGE_MS,
  PENDING_ATTACHMENT_THREAD_SEGMENT,
  attachmentFileExtension,
  attachmentFileName,
  attachmentFileNameCandidates,
  createAttachmentId,
  parseAttachmentFileExtension,
  parseAttachmentIdFromRelativePath,
  parseThreadSegmentFromAttachmentId,
  toSafeThreadAttachmentSegment
} from "./attachments.ts";
import { BINDING_FILE_NAME, mergeSessionBinding } from "./binding.ts";
import {
  atomicWriteFile,
  fileSizeOrZero,
  readFileOrNull,
  readFileWindow,
  readLastCompleteLine,
  splitCompleteLineSpans,
  splitCompleteLines,
  truncateTornTail
} from "./files.ts";
import { RawFrameLog, pruneRawLogDirectory } from "./raw-log.ts";
import { joinToolOutput, type ItemWrite } from "./tool-output.ts";
import { createToolOutputCache } from "./tool-output-cache.ts";
import { REPLAY_CURSOR_IDLE_MS, ReplayCursorRing } from "./replay-cursors.ts";

/** `meta.json` is rewritten after this many appended events. */
const HEAD_CHECKPOINT_EVENTS = 50;

/**
 * A fold the store runs itself (the attachment sweep's) yields to the event
 * loop every this many events, like the host's cold load: a big log must not
 * starve the health probe.
 */
const FOLD_YIELD_EVENTS = 500;

/**
 * Decoding a log yields to the event loop after this many milliseconds of
 * synchronous work. A historical thread can be hundreds of MB, and parsing it
 * in one go froze health, /providers and /stop long enough for the supervisor
 * to kill an otherwise healthy host; one large thread may load slowly, but it
 * cannot take down every agent tab while it does.
 */
const DECODE_SLICE_MS = 8;

const yieldToLoop = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

// The layout, relative to `rootDir`. `@orquester/config`'s `agentChat*Path`
// helpers take the APPDIR and compute `<appdir>/daemon/agent/…`; `rootDir` is
// already that directory, so the store spells the tail of the same layout here
// rather than re-deriving an appdir it was never given.
const threadsDir = (rootDir: string): string => path.join(rootDir, "threads");
const threadDir = (rootDir: string, threadId: string): string =>
  path.join(threadsDir(rootDir), threadId);
const threadMetaPath = (rootDir: string, threadId: string): string =>
  path.join(threadDir(rootDir, threadId), "meta.json");
const threadEventsPath = (rootDir: string, threadId: string): string =>
  path.join(threadDir(rootDir, threadId), "events.ndjson");
// `agentChatThreadStatePath(appdir, id)` in @orquester/config names the same file.
const threadStatePath = (rootDir: string, threadId: string): string =>
  path.join(threadDir(rootDir, threadId), "state.json");
const threadBindingPath = (rootDir: string, threadId: string): string =>
  path.join(threadDir(rootDir, threadId), BINDING_FILE_NAME);
const threadRawPath = (rootDir: string, threadId: string): string =>
  path.join(threadDir(rootDir, threadId), "raw.ndjson");
const threadAttachmentsDir = (rootDir: string, threadId: string): string =>
  path.join(threadDir(rootDir, threadId), "attachments");
const receiptsPath = (rootDir: string): string => path.join(rootDir, "receipts.json");

/**
 * What precedes an id the log names as an image reference's `attachmentId`
 * (`"attachmentId":"<id>`, or escaped once or more inside a JSON string), and
 * how far back it is looked for.
 */
const IMAGE_REFERENCE_KEY_BEFORE = /attachmentId\\*"\s*:\s*\\*"$/;
const REFERENCE_KEY_LOOKBEHIND = 32;

/** The stored extensions that make a file an image for the size bound. */
const IMAGE_FILE_EXTENSIONS: ReadonlySet<string> = new Set([
  ".gif",
  ".jpg",
  ".jpeg",
  ".png",
  ".webp"
]);

/** Whether an attachment id is an image's: its stored extension is an image extension. */
const isImageAttachmentId = (attachmentId: string): boolean =>
  IMAGE_FILE_EXTENSIONS.has(`.${parseAttachmentFileExtension(attachmentId) ?? ""}`);

/**
 * What a fork copies from an ancestor under the same id (`copyPages`): a
 * published page or MCP App snapshot (`-html`), or an image an inline image
 * row shows.
 */
const isForkCopyableAttachmentId = (attachmentId: string): boolean =>
  isHtmlRenderAttachmentId(attachmentId) || isImageAttachmentId(attachmentId);

/**
 * A thread id may name a directory the store creates, reads and recursively
 * deletes, so it is shape-checked here rather than trusted from the caller.
 * The daemon mints UUIDs and gates every per-session route, but the host is a
 * separate process with its own trust boundary: one wrong caller would turn a
 * `DELETE` into an arbitrary recursive delete. `store/attachments.ts` does the
 * same for attachment ids.
 */
function isSafeThreadId(threadId: string): boolean {
  return THREAD_ID_PATTERN.test(threadId) && !threadId.includes("..");
}

function assertSafeThreadId(threadId: string): void {
  if (!isSafeThreadId(threadId)) {
    throw new Error(`agent-chat: unusable thread id ${JSON.stringify(threadId)}`);
  }
}

/** A byte offset or a sequence as a cursor may carry one: a whole number, never negative. */
function isCursorCount(value: number): boolean {
  return Number.isSafeInteger(value) && value >= 0;
}

/**
 * An unreferenced attachment younger than this is never swept: it is a file
 * uploaded for a turn that has not dispatched yet.
 */
const UNREFERENCED_ATTACHMENT_GRACE_MS = PENDING_ATTACHMENT_MAX_AGE_MS;

export interface ThreadStoreOptions {
  /** `<appdir>/daemon/agent` — the directory that holds `threads/` and `receipts.json`. */
  rootDir: string;
  clock?: Clock;
  idGen?: IdGen;
  /** Home dirs collapsed to `~` in `raw.ndjson`'s redaction pass. */
  homeDirs?: readonly string[];
  /**
   * `CheckpointService.deleteThreadRefs`, wired by the orchestrator. `deleteThread` calls it
   * before it removes the directory, so a thread can never be deleted and
   * leave its checkpoint refs behind. The store deliberately owns no
   * git; the `cwd` the service needs is read off the thread's head.
   */
  deleteThreadRefs?: (input: { threadId: string; cwd: string }) => Promise<void>;
  /**
   * Where the store says what it could not make right: an append whose rollback
   * failed too, a receipt that could not be written. Silent by default (tests);
   * the host wires its own logger.
   */
  logger?: { warn(message: string, detail?: unknown): void };
  /**
   * Host updates: the threads this host's sweeps may touch, and
   * whether they run at all. Another host's thread is never swept — not its attachments, not its
   * raw log — and a retiring host sweeps nothing (the primary does). Absent: every thread, always.
   */
  sweepScope?: { owns(threadId: string): boolean; suspended(): boolean };
  /**
   * Host updates: true while another host may write `receipts.json` beside this
   * one. Each write then merges the ring on disk first, so neither host's receipts are lost to the
   * other's rewrite. Absent: this host is the file's only writer.
   */
  sharedReceipts?: () => boolean;
}

/** `receipts.json.lock` (host updates): how long a writer waits for it, how often it asks, when it is stale. */
const RECEIPTS_LOCK_WAIT_MS = 2_000;
const RECEIPTS_LOCK_RETRY_MS = 10;
const RECEIPTS_LOCK_STALE_MS = 10_000;

/** Default cadence for the background sweep. */
const DEFAULT_SWEEP_INTERVAL_MS = 6 * 60 * 60 * 1000;

interface ThreadRuntime {
  /** Highest sequence known to be on disk. */
  seq: number;
  /**
   * Byte length of `events.ndjson`: one `stat` when the thread is first
   * loaded, then advanced by every append's own arithmetic — never re-`stat`ed
   * per event. The next appended line starts here, which is what makes
   * {@link AppendResult.positions} exact.
   */
  logBytes: number;
  head: ThreadHead | null;
  /** `meta.json` could not be read, so `head` lacks what only that file holds. */
  headUnread: boolean;
  /**
   * `binding.json`, cached after the first read. `undefined` means "not read
   * yet"; `null` means "read, and this thread has none".
   */
  binding: ProviderSessionBinding | null | undefined;
  eventsSinceHeadSave: number;
  /** The per-thread write queue: every mutation chains onto it. */
  queue: Promise<unknown>;
  raw: RawFrameLog | null;
  /** Set when this thread's own directory failed to parse. */
  error: string | null;
  /**
   * `error` says that a file could not be READ — not that its content is bad —
   * so reading it again may clear it ({@link AgentThreadStore.rereadThread}).
   */
  readFailed: boolean;
  /** The second read under way, which every caller shares: `error` is not settled before it ends. */
  rereading: Promise<string | null> | null;
  /**
   * The end of the log could not be read or repaired, so it may be a torn
   * fragment and `seq` may not be the last one on disk. The next append settles
   * both first, or fails without writing: a batch glued onto a fragment, or one
   * that re-uses a sequence, is where `readAll` stops forever.
   */
  unsettledTail: boolean;
  /**
   * Where the thread's newest lines start (`replay-cursors.ts`), from this process's own appends:
   * what lets a reconnect's {@link ThreadStore.readTail} read from line `after + 1` instead of the
   * whole log. Null until the first append, and again once the thread has been idle
   * {@link REPLAY_CURSOR_IDLE_MS} (`dropIdleReplayCursors`). Cleared whenever the log's length is
   * re-read from disk.
   */
  replayCursors: ReplayCursorRing | null;
}

/**
 * The store, plus two members beyond {@link ThreadStore} that the host reads:
 * {@link AgentThreadStore.threadError} (which thread is `error`, and why) and
 * {@link AgentThreadStore.pendingAttachmentsDir} (where a pre-thread upload
 * lands).
 */
export interface AgentThreadStore extends ThreadStore {
  /** The parse message for a thread marked `error`, or null. */
  threadError(threadId: string): string | null;
  /**
   * Read a thread's head and log again when its error is a file that could not
   * be read, and answer the error it is left with, or null. A thread in error
   * for what its files hold is not read again. Never throws.
   */
  rereadThread(threadId: string): Promise<string | null>;
  /** Where an upload made before its thread exists is written. */
  pendingAttachmentsDir(): string;
  /**
   * `GET /api/sessions/:id/items/:itemId`: one item with its FULL,
   * unslimmed payload, or null.
   *
   * The item's NEWEST write in the log, never the fold, for two reasons: the
   * newest write for an id is the authoritative one, and an item that aged
   * out of the fold's 500-row activity window is exactly the kind of
   * row a "load full output" click asks for — it must still be servable. The
   * tool-output cache's item cursor says where that write is, so an activity
   * costs the log's tail and one read of its own line; a message (a body only
   * its deltas folded rebuild) and a line that no longer checks out are read
   * from the whole log.
   */
  readItem(threadId: string, itemId: string): Promise<ThreadItem | null>;
  /**
   * `GET …/items/:itemId/output`: the streamed output of the tool call the
   * item belongs to — every `tool.output` chunk of its `payload.toolUseId`,
   * joined in log order (`tool-output.ts`) — or null when the item names no
   * call. From the log, for the reason `readItem` reads it: the chunks a
   * "load full output" asks for are exactly the rows retention drops. One
   * whole read of the log per call: the route's answer when no window is
   * asked for.
   */
  readToolOutput(threadId: string, itemId: string): Promise<ThreadItemOutputResponse | null>;
  /**
   * `GET …/items/:itemId/output?offset=&maxBytes=`: one window of the same
   * join, served from the tool-output cache (`tool-output-cache.ts`) — built
   * once per call, then extended by the log's tail alone.
   */
  readToolOutputWindow(
    threadId: string,
    itemId: string,
    window: ThreadItemOutputWindowQuery
  ): Promise<ThreadItemOutputWindowResponse | null>;
  /**
   * Host updates: a thread another host serves, read off disk without
   * a write and without a cache entry — its head, its binding and every complete line of its log
   * (a trailing line still being written is left out; no torn tail is cut). Null when it does not
   * exist.
   */
  readThreadReadOnly(threadId: string): Promise<ForeignThreadRead | null>;
  /**
   * Host updates: take in the receipts another host wrote to `receipts.json` — an
   * adopted thread's command retried here is then answered from its receipt, never run twice.
   */
  refreshReceipts(): Promise<void>;
  /**
   * Cheap boot cleanup: prune pending/partial uploads and rotated raw logs
   * without reading or folding any conversation history.
   */
  sweepStartup(): Promise<void>;
  /**
   * Drop the reconnect cursors (`replay-cursors.ts`) of every thread with no append for
   * `REPLAY_CURSOR_IDLE_MS`, and answer how many. The next append starts new cursors.
   */
  dropIdleReplayCursors(nowMs?: number): number;
  /**
   * Stop the background sweep. The timer is `unref`'d, so forgetting this
   * never holds the process open; it exists so a host stop is deterministic.
   */
  close(): void;
}

export function createThreadStore(options: ThreadStoreOptions): AgentThreadStore {
  const { rootDir } = options;
  const clock = options.clock ?? systemClock;
  const ids = options.idGen ?? systemIdGen;
  const homeDirs = options.homeDirs;
  const deleteThreadRefs = options.deleteThreadRefs;
  const sweepScope = options.sweepScope;

  const threads = new Map<string, ThreadRuntime>();
  const pendingDir = path.join(rootDir, "pending-attachments");

  let sweepTimer: NodeJS.Timeout | null = null;
  let replayCursorTimer: NodeJS.Timeout | null = null;

  // --- receipts ------------------------------------------------------------

  let receipts: CommandReceipt[] | null = null;
  const receiptIndex = new Map<string, CommandReceipt>();
  let receiptQueue: Promise<unknown> = Promise.resolve();

  async function loadReceipts(): Promise<CommandReceipt[]> {
    if (receipts !== null) {
      return receipts;
    }
    const raw = await readFileOrNull(receiptsPath(rootDir));
    let parsed = createDefaultAgentReceiptsFile();
    if (raw !== null) {
      try {
        parsed = parseAgentReceiptsFile(JSON.parse(raw));
      } catch {
        // A receipt ring is a de-duplication cache: losing it costs at most
        // one replayed command, never a thread.
        parsed = createDefaultAgentReceiptsFile();
      }
    }
    receipts = parsed.receipts as CommandReceipt[];
    receiptIndex.clear();
    for (const receipt of receipts) {
      receiptIndex.set(receipt.commandId, receipt);
    }
    return receipts;
  }

  /** Runs on the shared receipt queue so two commands cannot race the file. */
  function enqueueReceipt<T>(task: () => Promise<T>): Promise<T> {
    const next = receiptQueue.then(task, task);
    receiptQueue = next.then(
      () => undefined,
      () => undefined
    );
    return next;
  }

  /**
   * Host updates: the receipts another host wrote since this one read the file, taken into the
   * ring (oldest first, ahead of this host's own), never over one it holds.
   */
  async function mergeReceiptsFromDisk(): Promise<void> {
    const ring = await loadReceipts();
    const raw = await readFileOrNull(receiptsPath(rootDir));
    if (raw === null) return;
    let disk: CommandReceipt[];
    try {
      disk = parseAgentReceiptsFile(JSON.parse(raw)).receipts as CommandReceipt[];
    } catch {
      return;
    }
    const theirs = disk.filter((entry) => !receiptIndex.has(entry.commandId));
    if (theirs.length === 0) return;
    ring.unshift(...theirs);
    for (const entry of theirs) receiptIndex.set(entry.commandId, entry);
    if (ring.length > AGENT_RECEIPTS_RING_SIZE) {
      for (const evicted of ring.splice(0, ring.length - AGENT_RECEIPTS_RING_SIZE)) {
        receiptIndex.delete(evicted.commandId);
      }
    }
  }

  /**
   * Host updates: while another host writes `receipts.json` too, the read-merge-write is one
   * step across both processes — under `receipts.json.lock`, taken with `O_EXCL`. A lock older
   * than {@link RECEIPTS_LOCK_STALE_MS} belongs to a host that died holding it and is broken; one
   * not had within {@link RECEIPTS_LOCK_WAIT_MS} is written without (a receipt is a de-duplication
   * cache: at worst one replayed command, never a thread).
   */
  async function withReceiptsLock<T>(task: () => Promise<T>): Promise<T> {
    const lockPath = `${receiptsPath(rootDir)}.lock`;
    const deadline = Date.now() + RECEIPTS_LOCK_WAIT_MS;
    let held = false;
    while (!held) {
      try {
        await (await fsp.open(lockPath, "wx", 0o600)).close();
        held = true;
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "EEXIST") break;
        const since = await fsp.stat(lockPath).then((stat) => stat.mtimeMs, () => null);
        if (since !== null && Date.now() - since > RECEIPTS_LOCK_STALE_MS) {
          await fsp.rm(lockPath, { force: true });
          continue;
        }
        if (Date.now() >= deadline) break;
        await new Promise<void>((resolve) => setTimeout(resolve, RECEIPTS_LOCK_RETRY_MS));
      }
    }
    try {
      return await task();
    } finally {
      if (held) await fsp.rm(lockPath, { force: true }).catch(() => undefined);
    }
  }

  async function writeReceipt(receipt: CommandReceipt): Promise<void> {
    // In memory first: a retry is answered from here even when the file cannot
    // be read or written, and the next write carries the receipt to disk.
    await holdReceipt(receipt);
    if (options.sharedReceipts?.() === true) {
      await withReceiptsLock(async () => {
        await mergeReceiptsFromDisk();
        await writeReceiptsFile();
      });
      return;
    }
    await writeReceiptsFile();
  }

  async function holdReceipt(receipt: CommandReceipt): Promise<void> {
    const ring = await loadReceipts();
    const existing = ring.findIndex((entry) => entry.commandId === receipt.commandId);
    if (existing !== -1) {
      ring.splice(existing, 1);
    }
    ring.push(receipt);
    if (ring.length > AGENT_RECEIPTS_RING_SIZE) {
      for (const evicted of ring.splice(0, ring.length - AGENT_RECEIPTS_RING_SIZE)) {
        receiptIndex.delete(evicted.commandId);
      }
    }
    receiptIndex.set(receipt.commandId, receipt);
  }

  async function writeReceiptsFile(): Promise<void> {
    // Compact, not pretty-printed: this file is rewritten once per command and
    // the indentation roughly doubled the bytes fsynced each time. It is a
    // de-duplication cache, never something a human reads in place.
    await atomicWriteFile(
      receiptsPath(rootDir),
      `${JSON.stringify({ version: 1, receipts: await loadReceipts() })}\n`
    );
  }

  // --- per-thread runtime --------------------------------------------------

  function runtime(threadId: string): ThreadRuntime {
    assertSafeThreadId(threadId);
    let entry = threads.get(threadId);
    if (entry === undefined) {
      entry = {
        seq: 0,
        logBytes: 0,
        head: null,
        headUnread: false,
        binding: undefined,
        eventsSinceHeadSave: 0,
        queue: Promise.resolve(),
        raw: null,
        error: null,
        readFailed: false,
        rereading: null,
        unsettledTail: false,
        replayCursors: null
      };
      threads.set(threadId, entry);
    }
    return entry;
  }

  const loaded = new Set<string>();
  /** Threads deleted here: a provider's late raw frame or a late attachment must not make the directory again. */
  const deleted = new Set<string>();
  /**
   * In-flight first loads, keyed by thread, inserted synchronously before the
   * first await: every caller awaits the same promise, so nobody sees a
   * half-seeded runtime (a `seq` of 0 would mint sequences already on disk).
   */
  const loading = new Map<string, Promise<ThreadRuntime>>();

  /**
   * Seed a thread's sequence and head from disk, once. A failure here marks
   * THIS thread `error` and returns — it never propagates.
   */
  function ensureLoaded(threadId: string): Promise<ThreadRuntime> {
    const entry = runtime(threadId);
    if (loaded.has(threadId)) {
      return Promise.resolve(entry);
    }
    const inFlight = loading.get(threadId);
    if (inFlight !== undefined) {
      return inFlight;
    }
    const promise = loadRuntime(threadId, entry).finally(() => {
      loading.delete(threadId);
    });
    loading.set(threadId, promise);
    return promise;
  }

  /**
   * Read `meta.json` into the entry and answer the head it holds. A missing or
   * unreadable file answers null and leaves `entry.head`; one that holds no head
   * clears it. A failure marks THIS thread `error`; it never propagates.
   */
  async function readHeadInto(threadId: string, entry: ThreadRuntime): Promise<ThreadHead | null> {
    let raw: string | null;
    try {
      raw = await readFileOrNull(threadMetaPath(rootDir, threadId));
    } catch (error) {
      entry.error = `meta.json is unreadable: ${(error as Error).message}`;
      entry.readFailed = true;
      entry.headUnread = true;
      return null;
    }
    entry.headUnread = false;
    if (raw === null) {
      return null;
    }
    entry.head = null;
    let decoded: unknown;
    try {
      decoded = JSON.parse(raw);
    } catch (error) {
      entry.error = `meta.json is not JSON: ${(error as Error).message}`;
      return null;
    }
    const head = parseAgentThreadHead(decoded) as ThreadHead | null;
    if (head === null) {
      entry.error = "meta.json does not match the thread head schema";
    }
    entry.head = head;
    return head;
  }

  /**
   * Also the second read of an entry whose first one failed, which its caller
   * runs on the thread's write queue. A head the entry holds by then is at
   * least as new as the file.
   */
  async function loadRuntime(threadId: string, entry: ThreadRuntime): Promise<ThreadRuntime> {
    entry.error = null;
    entry.readFailed = false;
    entry.unsettledTail = false;
    entry.replayCursors?.clear();
    if (!loaded.has(threadId) || entry.head === null) {
      await readHeadInto(threadId, entry);
    }

    // A torn trailing fragment is a batch that never completed: `append`
    // writes a whole batch and fsyncs before it answers, so nobody was told
    // about it. Cut it BEFORE anything appends — the next batch would
    // otherwise be written onto it, one glued, malformed line that `readAll`
    // stops at forever while position-based reads (a snapshot's tail, the
    // index) step over it. A complete line that does not decode ends with its
    // newline and is left alone: that stays the truncated read. The size
    // this answers is the one `stat` behind every position this store
    // reports; appends advance it themselves from here on.
    const eventsPath = threadEventsPath(rootDir, threadId);
    try {
      entry.logBytes = await truncateTornTail(eventsPath);
    } catch (error) {
      entry.error ??= `events.ndjson could not be read or repaired: ${(error as Error).message}`;
      entry.logBytes = await fileSizeOrZero(eventsPath).catch(() => 0);
      entry.readFailed = true;
      entry.unsettledTail = true;
    }

    // The log is authoritative for the sequence, even when `meta.json` is
    // stale or gone: reading the last complete line is what makes boot cheap.
    try {
      const end = await readLogEnd(threadId);
      entry.seq = end.seq;
      if (end.corrupt) {
        entry.error ??= "events.ndjson has a line that does not decode";
      }
    } catch (error) {
      entry.readFailed = true;
      entry.unsettledTail = true;
      entry.error ??= `events.ndjson is unreadable: ${(error as Error).message}`;
    }

    if (entry.head !== null && entry.head.seq > entry.seq) {
      // A head ahead of the log means the log lost its tail. The log wins for
      // ordering; the head keeps its fields.
      entry.head = { ...entry.head, seq: entry.seq };
    }
    // Marked loaded only now, with `seq` seeded: anything earlier is the race.
    loaded.add(threadId);
    return entry;
  }

  /**
   * The sequence the log ends at, from its last complete line; throws when the
   * log cannot be read. A `corrupt` last line (an unknown TYPE decodes fine)
   * costs a full scan, and then the highest sequence the file mentions rather
   * than the scan's: the scan stops AT the bad line, so trusting it would let
   * the next append re-use a sequence that is already on disk.
   */
  async function readLogEnd(threadId: string): Promise<{ seq: number; corrupt: boolean }> {
    const lastLine = await readLastCompleteLine(threadEventsPath(rootDir, threadId));
    if (lastLine === null) {
      return { seq: 0, corrupt: false };
    }
    const parsed = decodeLine(lastLine);
    if (parsed !== null) {
      return { seq: parsed.seq, corrupt: false };
    }
    const tail = await readLog(threadId);
    return { seq: Math.max(tail.seq, await highestSeqOnDisk(threadId)), corrupt: true };
  }

  /**
   * Re-seed a loaded entry's `seq` and `logBytes` from the file, exactly as
   * {@link loadRuntime} seeds them, after a write the store could not undo.
   * The torn-tail cut is attempted again (a fragment the next batch would be
   * glued onto), the length is what the file says, and the sequence is what
   * {@link readLogEnd} answers. Never throws: this runs inside a failure path
   * that is about to rethrow.
   */
  async function resyncFromDisk(threadId: string, entry: ThreadRuntime): Promise<void> {
    const eventsPath = threadEventsPath(rootDir, threadId);
    // Positions recorded before a write nobody can account for are not trusted.
    entry.replayCursors?.clear();
    try {
      entry.logBytes = await truncateTornTail(eventsPath);
      entry.unsettledTail = false;
    } catch {
      entry.logBytes = await fileSizeOrZero(eventsPath).catch(() => entry.logBytes);
      entry.unsettledTail = true;
    }
    try {
      entry.seq = (await readLogEnd(threadId)).seq;
    } catch {
      // Unreadable: keep the advanced counter — above anything on disk is the
      // one place a sequence can never collide — until the next append can read it.
      entry.unsettledTail = true;
    }
  }

  /**
   * The log from a recorded cursor to its end. A cursor is only trusted
   * while the line at its offset carries `afterSeq + 1`: a log that is
   * shorter, rewritten, or cut mid-line there answers `mismatch` with
   * nothing read, and the caller starts again from byte 0 — the log is the
   * authority, never the cursor.
   */
  async function readEventsFrom(
    threadId: string,
    input: { byteOffset: number; afterSeq: number }
  ): Promise<EventsFromResult> {
    await ensureLoaded(threadId);
    const { byteOffset, afterSeq } = input;
    const stale: EventsFromResult = {
      events: [],
      positions: [],
      truncated: false,
      seq: afterSeq,
      logBytes: byteOffset,
      mismatch: true
    };
    // Checked BEFORE any read: position -1 means "the current position" to
    // `read(2)`, which would silently read from the top.
    if (!isCursorCount(byteOffset) || !isCursorCount(afterSeq)) {
      return stale;
    }
    const window = await readFileWindow(threadEventsPath(rootDir, threadId), byteOffset);
    if ((window?.size ?? 0) < byteOffset) {
      return stale;
    }
    // The line at a cursor past the log's start is the next one the store
    // wrote — never empty, as the store writes none. A rewritten log can put
    // a newline exactly there, and skipping it as an empty line would take
    // the line after it for the cursor's next one.
    if (byteOffset > 0 && window?.bytes[0] === 0x0a) {
      return stale;
    }
    const decoded = await decodeWindow(window?.bytes ?? Buffer.alloc(0), byteOffset);
    // The first complete line decides: it must decode AND carry afterSeq + 1.
    if (decoded.lines > 0 && decoded.events[0]?.seq !== afterSeq + 1) {
      return stale;
    }
    const last = decoded.positions[decoded.positions.length - 1];
    return {
      events: decoded.events,
      positions: decoded.positions,
      truncated: decoded.truncated,
      seq: last?.seq ?? afterSeq,
      logBytes: last === undefined ? byteOffset : last.byteOffset + last.byteLength,
      mismatch: false
    };
  }

  /** Chain one mutation onto a thread's write queue. */
  function enqueue<T>(threadId: string, task: () => Promise<T>): Promise<T> {
    const entry = runtime(threadId);
    const next = entry.queue.then(task, task);
    entry.queue = next.then(
      () => undefined,
      () => undefined
    );
    return next;
  }

  /**
   * Fill the thread's attachments folder in its write queue: a deletion comes wholly before it, and
   * the folder is then not made again, or wholly after it and takes what it wrote.
   */
  function writeAttachment(threadId: string, write: () => Promise<void>): Promise<void> {
    return enqueue(threadId, async () => {
      if (deleted.has(threadId)) throw threadNotFound(threadId);
      await fsp.mkdir(threadAttachmentsDir(rootDir, threadId), { recursive: true });
      await write();
    });
  }

  /**
   * The highest `seq` any line of the log mentions, ignoring whether the line
   * folds. A corrupt line still occupied a sequence; re-using it would corrupt
   * the ordering the fold and `/events?after=` depend on, which is worse than
   * skipping one.
   */
  async function highestSeqOnDisk(threadId: string): Promise<number> {
    const contents = await readFileOrNull(threadEventsPath(rootDir, threadId));
    if (contents === null) {
      return 0;
    }
    let highest = 0;
    for (const line of splitCompleteLines(contents)) {
      try {
        const seq = (JSON.parse(line) as { seq?: unknown }).seq;
        if (typeof seq === "number" && Number.isInteger(seq) && seq > highest) {
          highest = seq;
        }
      } catch {
        continue;
      }
    }
    return highest;
  }

  function decodeLine(line: string): DomainEvent | null {
    let value: unknown;
    try {
      value = JSON.parse(line);
    } catch {
      return null;
    }
    const parsed = parseAgentDomainEvent(value);
    return parsed === null ? null : (parsed as unknown as DomainEvent);
  }

  /**
   * Read the whole log, truncating at the first line that does not decode.
   *
   * An event type this build does not know is **not** such a line: it
   * decodes, it advances `seq`, and the fold ignores it. Only corrupt JSON, a
   * broken envelope or a sequence that goes backwards truncates.
   */
  async function readLog(threadId: string): Promise<ThreadTail> {
    const contents = await readFileOrNull(threadEventsPath(rootDir, threadId));
    if (contents === null) {
      return { events: [], seq: 0, truncated: false };
    }
    const events: DomainEvent[] = [];
    const torn = contents.length > 0 && !contents.endsWith("\n");
    let truncated = torn;
    let seq = 0;
    const completeEnd = torn ? contents.lastIndexOf("\n") + 1 : contents.length;
    let offset = 0;
    let sliceStartedAt = Date.now();
    while (offset < completeEnd) {
      const newline = contents.indexOf("\n", offset);
      if (newline < 0 || newline >= completeEnd) break;
      const line = contents.slice(offset, newline);
      offset = newline + 1;
      if (line.length === 0) continue;
      const event = decodeLine(line);
      if (event === null) {
        truncated = true;
        break;
      }
      // A log whose sequences go backwards is corrupt from that point on.
      if (event.seq <= seq) {
        truncated = true;
        break;
      }
      seq = event.seq;
      events.push(event);
      if (Date.now() - sliceStartedAt >= DECODE_SLICE_MS) {
        await yieldToLoop();
        sliceStartedAt = Date.now();
      }
    }
    return { events, seq, truncated };
  }

  /**
   * Decode the complete lines of a byte window that starts at `baseOffset` in
   * the log, with each event's absolute position. Stops at the first line
   * that does not decode or whose sequence does not climb — {@link readLog}'s
   * rule — and reports it, like a torn trailing fragment, as `truncated`.
   * Yields like {@link readLog}: a cold load reads the whole log through here.
   */
  async function decodeWindow(
    bytes: Buffer,
    baseOffset: number
  ): Promise<{ events: DomainEvent[]; positions: EventPosition[]; lines: number; truncated: boolean }> {
    const { spans, torn } = splitCompleteLineSpans(bytes);
    const events: DomainEvent[] = [];
    const positions: EventPosition[] = [];
    let truncated = torn;
    let previous = 0;
    let sliceStartedAt = Date.now();
    for (const span of spans) {
      const event = decodeLine(bytes.toString("utf8", span.start, span.newline));
      if (event === null || event.seq <= previous) {
        truncated = true;
        break;
      }
      previous = event.seq;
      events.push(event);
      positions.push({
        seq: event.seq,
        byteOffset: baseOffset + span.start,
        byteLength: span.newline - span.start + 1
      });
      if (Date.now() - sliceStartedAt >= DECODE_SLICE_MS) {
        await yieldToLoop();
        sliceStartedAt = Date.now();
      }
    }
    return { events, positions, lines: spans.length, truncated };
  }

  // --- the tool-output cache (`tool-output-cache.ts`) ------------------------

  const toolOutputCache = createToolOutputCache({
    eventsPath: (threadId) => threadEventsPath(rootDir, threadId),
    // Loading the thread first is what cuts a torn tail before any window reads it.
    committedLength: async (threadId) => (await ensureLoaded(threadId)).logBytes,
    decodeLine,
    now: () => clock.now().getTime(),
    decodeSliceMs: DECODE_SLICE_MS,
    yieldToLoop
  });

  /**
   * The activity an item cursor recorded, read back alone: exactly its line,
   * and only while that line still is the write the cursor saw — the same
   * `seq`, an activity, the same id. Null otherwise.
   */
  async function readActivityLine(
    threadId: string,
    itemId: string,
    write: Extract<ItemWrite, { kind: "activity" }>
  ): Promise<ThreadActivityItem | null> {
    const end = write.byteOffset + write.byteLength;
    const line = await readFileWindow(threadEventsPath(rootDir, threadId), write.byteOffset, end);
    if (line === null || line.bytes.length !== write.byteLength || line.bytes[write.byteLength - 1] !== 0x0a) {
      return null;
    }
    const event = decodeLine(line.bytes.toString("utf8", 0, write.byteLength - 1));
    return event?.type === "thread.activity-appended" &&
      event.seq === write.seq &&
      event.payload.activity.id === itemId
      ? event.payload.activity
      : null;
  }

  /** `readItem` over the whole log: its newest write read backwards, a message folded. */
  async function readItemFromLog(threadId: string, itemId: string): Promise<ThreadItem | null> {
    const tail = await readLog(threadId);
    for (let index = tail.events.length - 1; index >= 0; index -= 1) {
      const event = tail.events[index]!;
      if (event.type === "thread.activity-appended") {
        if (event.payload.activity.id === itemId) {
          return event.payload.activity;
        }
        continue;
      }
      if (event.type !== "thread.message-sent" || event.payload.messageId !== itemId) {
        continue;
      }
      // A message id is written once per delta, so the newest row alone is
      // a fragment: rebuild its body without the resident window discarding
      // earlier deltas. Rewinds still apply through the shared reducer
      // — yielding, like every other whole-log fold in this store, so a
      // long thread's "load full output" cannot starve the health probe.
      const state = await foldForward(createEmptyThreadState(), tail.events, applyFullHistoryEvent);
      return state.items.find((item) => item.id === itemId) ?? null;
    }
    return null;
  }

  async function writeHead(head: ThreadHead): Promise<void> {
    await atomicWriteFile(
      threadMetaPath(rootDir, head.id),
      `${JSON.stringify(head, null, 2)}\n`
    );
  }

  // --- provider session binding -------------------------------

  /**
   * Read `binding.json` once per thread and cache it. An undecodable file is
   * `null` — "this thread has no binding", which the orchestrator reads as
   * "fall back to the head's cursor". One that cannot be read throws and is not
   * cached: the next call reads it again. Neither marks the thread `error`: a
   * lost binding costs one resume, a lost thread costs the conversation.
   */
  async function readBinding(threadId: string): Promise<ProviderSessionBinding | null> {
    const entry = runtime(threadId);
    if (entry.binding !== undefined) {
      return entry.binding;
    }
    const binding = await readBindingFile(threadId);
    entry.binding = binding;
    return binding;
  }

  /** `binding.json` off disk, uncached; null when absent or undecodable. Throws when it cannot be read. */
  async function readBindingFile(threadId: string): Promise<ProviderSessionBinding | null> {
    const raw = await readFileOrNull(threadBindingPath(rootDir, threadId));
    let binding: ProviderSessionBinding | null = null;
    try {
      if (raw !== null) {
        const parsed = parseAgentProviderSessionBinding(JSON.parse(raw));
        binding =
          parsed === null
            ? null
            : ({
                threadId: parsed.threadId,
                adapter: parsed.adapter,
                adapterKey: parsed.adapterKey,
                runtimeMode: parsed.runtimeMode,
                providerInstanceId: parsed.providerInstanceId,
                status: parsed.status,
                resumeCursor: parsed.resumeCursor ?? null,
                providerThreadId: parsed.providerThreadId,
                lastSeenAt: parsed.lastSeenAt
              } satisfies ProviderSessionBinding);
      }
    } catch {
      binding = null;
    }
    return binding;
  }

  async function writeBinding(binding: ProviderSessionBinding): Promise<void> {
    await atomicWriteFile(
      threadBindingPath(rootDir, binding.threadId),
      `${JSON.stringify({ version: 1, ...binding }, null, 2)}\n`
    );
  }

  // --- attachments ---------------------------------------------------------

  /**
   * The directory an id's bytes live in: the owning thread's, or the shared
   * pending dir for the reserved `pending` segment. Null when the id does not
   * belong to `threadId` at all — an id NAMES its thread, so a mismatch is a
   * refusal, never a lookup somewhere else.
   */
  function dirForAttachment(threadId: string, attachmentId: string): string | null {
    const segment = parseThreadSegmentFromAttachmentId(attachmentId);
    if (segment === null) {
      return null;
    }
    if (segment === PENDING_ATTACHMENT_THREAD_SEGMENT) {
      return pendingDir;
    }
    if (segment === toSafeThreadAttachmentSegment(threadId)) {
      return threadAttachmentsDir(rootDir, threadId);
    }
    // A page, MCP App snapshot or image row's image an ANCESTOR kept keeps
    // its ancestor's segment when a fork copies it here (`copyPages`): it is
    // looked up in this thread's own directory only, so it resolves only once
    // copied — never another thread's file.
    return isForkCopyableAttachmentId(attachmentId) ? threadAttachmentsDir(rootDir, threadId) : null;
  }

  async function findAttachmentFile(dir: string, attachmentId: string): Promise<string | null> {
    for (const candidate of attachmentFileNameCandidates(attachmentId)) {
      const filePath = path.join(dir, candidate);
      try {
        await fsp.access(filePath);
        return filePath;
      } catch {
        continue;
      }
    }
    return null;
  }

  /** `applyDomainEvent` over `events`, yielding to the loop every {@link FOLD_YIELD_EVENTS}. */
  async function foldForward(
    state: ThreadFoldState,
    events: readonly DomainEvent[],
    applyEvent = applyDomainEvent
  ): Promise<ThreadFoldState> {
    let folded = state;
    for (let index = 0; index < events.length; index += 1) {
      folded = applyEvent(folded, events[index]!);
      if ((index + 1) % FOLD_YIELD_EVENTS === 0) {
        await yieldToLoop();
      }
    }
    return folded;
  }

  /**
   * The thread's fold as the host itself would load it: the snapshot folded
   * forward through the log's tail when one is usable, the whole log only
   * when not — no snapshot, or a cursor the log does not honour. Folding
   * snapshot + tail is folding the whole log (the snapshot's own invariant),
   * so both answer the same items. The sweep runs this for every thread right
   * after the gate; a whole-log fold per thread there is the boot cost the
   * lazy reconcile removed.
   */
  async function foldForSweep(threadId: string): Promise<ThreadFoldState> {
    const snapshot = await store.loadFoldSnapshot(threadId);
    const base = snapshot === null ? null : deserializeFoldState(snapshot.state);
    if (snapshot !== null && base !== null) {
      const tail = await store.readEventsFrom(threadId, {
        byteOffset: snapshot.logBytes,
        afterSeq: snapshot.seq
      });
      if (!tail.mismatch) {
        return foldForward(base, tail.events);
      }
    }
    return foldForward(createEmptyThreadState(), (await readLog(threadId)).events);
  }

  /** Every attachment id a thread's SURVIVING items still reference. */
  function referencedAttachmentIds(state: ThreadFoldState): Set<string> {
    const referenced = new Set<string>();
    const visit = (value: unknown, depth: number): void => {
      if (depth > 8 || value === null || typeof value !== "object") {
        return;
      }
      if (Array.isArray(value)) {
        for (const entry of value) visit(entry, depth + 1);
        return;
      }
      const record = value as Record<string, unknown>;
      // Anything AttachmentRef-shaped counts, wherever it sits: a message's
      // own list, or an answered question that carried files.
      if (typeof record.id === "string" && typeof record.name === "string") {
        referenced.add(record.id);
      }
      for (const entry of Object.values(record)) visit(entry, depth + 1);
    };
    for (const item of state.items) {
      if (item.kind === "message") {
        for (const attachment of item.attachments ?? []) {
          referenced.add(attachment.id);
        }
        for (const chip of item.context ?? []) {
          if (chip.kind === "attachment" && typeof chip.ref === "string") {
            referenced.add(chip.ref);
          }
        }
      } else {
        visit(item.payload, 0);
        // An agent's published page: its reference
        // sits in the tool's result, as JSON text more often than not.
        const page = htmlRenderReferenceOfActivityPayload(item.payload);
        if (page !== undefined) {
          referenced.add(page.attachmentId);
        }
        // An MCP App's snapshot: its reference sits on the call's row.
        const app = mcpAppReferenceOfActivityPayload(item.payload);
        if (app !== undefined) {
          referenced.add(app.attachmentId);
        }
        // An inline image row: a Codex `image_generation` item's, or a
        // `show_image` / `generate_image` call's.
        for (const image of imageToolReferenceOfActivityPayload(item.payload)?.images ?? []) {
          referenced.add(image.attachmentId);
        }
      }
    }
    return referenced;
  }

  /**
   * Which of `ids` the thread's log mentions anywhere — one streamed pass over
   * `events.ndjson`, no decode. A published page's reference lives only in its
   * tool's result, and the fold's activity window (500 rows) forgets a row
   * long before the page stops being part of the conversation, so a page the
   * fold no longer holds is live while ANY line of the log still names it.
   * Attachment ids are `[a-z0-9_-]` and never escaped
   * in JSON, so a byte search is exact; a chunk keeps the previous one's tail
   * so an id split across two reads is still found.
   *
   * An id in `asReference` counts only where the log names it as an image
   * reference's `attachmentId`, in any JSON escaping:
   * an inline image row's picture stays while its row is in the log, but a
   * pasted image a revert dropped (named only as a message's `id`) still goes.
   */
  async function logMentions(
    threadId: string,
    ids: ReadonlySet<string>,
    asReference: ReadonlySet<string> = new Set()
  ): Promise<Set<string>> {
    const found = new Set<string>();
    if (ids.size === 0) {
      return found;
    }
    const longest = Math.max(...[...ids].map((id) => id.length)) + REFERENCE_KEY_LOOKBEHIND;
    const named = (text: string, id: string): boolean => {
      if (!asReference.has(id)) {
        return text.includes(id);
      }
      for (let at = text.indexOf(id); at !== -1; at = text.indexOf(id, at + 1)) {
        if (IMAGE_REFERENCE_KEY_BEFORE.test(text.slice(Math.max(0, at - REFERENCE_KEY_LOOKBEHIND), at))) {
          return true;
        }
      }
      return false;
    };
    let carry = "";
    try {
      for await (const chunk of createReadStream(threadEventsPath(rootDir, threadId), {
        highWaterMark: 1024 * 1024
      })) {
        const text = carry + (chunk as Buffer).toString("latin1");
        for (const id of ids) {
          if (!found.has(id) && named(text, id)) {
            found.add(id);
          }
        }
        if (found.size === ids.size) {
          break;
        }
        carry = text.slice(Math.max(0, text.length - (longest - 1)));
      }
    } catch (error) {
      // No log at all: nothing names them. Any other failure (EIO, EMFILE, a
      // read cut short) leaves `found` partial, and a page it missed would be
      // deleted for good — so it is thrown, and the sweep skips this thread.
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
        throw error;
      }
    }
    return found;
  }

  /**
   * The published pages and inline images in `entries` the fold does not
   * reference that are past the unreferenced grace — the only ones the sweep
   * would delete — that the log still names (an image: as an image
   * reference's). Anything younger is kept by the grace anyway, so the log is
   * read only when one could actually go.
   */
  async function pagesStillNamed(
    threadId: string,
    dir: string,
    entries: readonly string[],
    referenced: ReadonlySet<string>,
    nowMs: number
  ): Promise<Set<string>> {
    const candidates = new Set<string>();
    const images = new Set<string>();
    for (const entry of entries) {
      const attachmentId = parseAttachmentIdFromRelativePath(entry);
      if (attachmentId === null || referenced.has(attachmentId)) {
        continue;
      }
      const image = isImageAttachmentId(attachmentId);
      if (!image && !isHtmlRenderAttachmentId(attachmentId)) {
        continue;
      }
      const stat = await fsp.stat(path.join(dir, entry)).catch(() => null);
      if (stat !== null && nowMs - stat.mtimeMs > UNREFERENCED_ATTACHMENT_GRACE_MS) {
        candidates.add(attachmentId);
        if (image) images.add(attachmentId);
      }
    }
    return logMentions(threadId, candidates, images);
  }

  async function sweepDirectory(
    dir: string,
    nowMs: number,
    keep: (attachmentId: string) => boolean
  ): Promise<void> {
    let entries: string[];
    try {
      entries = await fsp.readdir(dir);
    } catch {
      return;
    }
    for (const entry of entries) {
      const filePath = path.join(dir, entry);
      const isPartial = entry.endsWith(".part");
      let maxAgeMs = PARTIAL_UPLOAD_MAX_AGE_MS;
      if (!isPartial) {
        const attachmentId = parseAttachmentIdFromRelativePath(entry);
        if (attachmentId === null) {
          continue;
        }
        if (keep(attachmentId)) {
          continue;
        }
        maxAgeMs = UNREFERENCED_ATTACHMENT_GRACE_MS;
      }
      try {
        const stat = await fsp.stat(filePath);
        if (nowMs - stat.mtimeMs > maxAgeMs) {
          await fsp.rm(filePath, { force: true });
        }
      } catch {
        continue;
      }
    }
  }

  function pruneRawLogs(nowMs: number): void {
    const liveThreadIds = new Set<string>();
    for (const [id, entry] of threads) {
      if (entry.raw !== null) {
        liveThreadIds.add(id);
      }
    }
    try {
      pruneRawLogDirectory({
        threadsRoot: threadsDir(rootDir),
        liveThreadIds,
        ...(sweepScope !== undefined ? { skip: (threadId: string) => !sweepScope.owns(threadId) } : {}),
        now: () => nowMs
      });
    } catch {
      // Diagnostics never block a turn, and never fail a sweep.
    }
  }

  // --- the store -----------------------------------------------------------

  const store: AgentThreadStore = {
    async append(input: {
      threadId: string;
      events: AppendableDomainEvent[];
      receipt?: Omit<CommandReceipt, "seq">;
    }): Promise<AppendResult> {
      return enqueue(input.threadId, async () => {
        const entry = await ensureLoaded(input.threadId);
        if (entry.unsettledTail && input.events.length > 0) {
          // Cut a fragment and read where the sequence stands before a byte is
          // written — or throw here, having minted nothing and written nothing,
          // so the caller sees an ordinary failed append.
          entry.logBytes = await truncateTornTail(threadEventsPath(rootDir, input.threadId));
          entry.seq = (await readLogEnd(input.threadId)).seq;
          entry.unsettledTail = false;
        }
        const seqBefore = entry.seq;
        const stamped: DomainEvent[] = input.events.map(
          (event) => ({ ...event, seq: ++entry.seq }) as DomainEvent
        );

        // Each line's position is the log's length before it plus the UTF-8
        // bytes of every line ahead of it in this batch — bytes, never
        // characters, because a history page is read back by byte range.
        const lines = stamped.map((event) => `${JSON.stringify(event)}\n`);
        const positions: EventPosition[] = [];
        let endOffset = entry.logBytes;
        lines.forEach((line, index) => {
          const byteLength = Buffer.byteLength(line, "utf8");
          positions.push({ seq: stamped[index]!.seq, byteOffset: endOffset, byteLength });
          endOffset += byteLength;
        });

        if (lines.length > 0) {
          const eventsPath = threadEventsPath(rootDir, input.threadId);
          try {
            deleted.delete(input.threadId);
            await fsp.mkdir(threadDir(rootDir, input.threadId), { recursive: true });
            const handle = await fsp.open(eventsPath, "a", 0o600);
            try {
              await handle.writeFile(lines.join(""), "utf8");
              await handle.sync();
            } finally {
              await handle.close();
            }
          } catch (error) {
            // A batch that failed never happened — the caller is told so, and
            // nothing was published or receipted — but a failed write may
            // still have landed some or all of it (a failed fsync lands all
            // of it). Roll the log back to where it stood, sequences too: a
            // partial write left in place is a torn fragment the next batch
            // is glued onto. If even that fails, the disk holds none, some or
            // all of the batch and nobody knows which: re-derive BOTH
            // counters from the file, as the load does — never `seqBefore`
            // (a line that landed would be minted again, a collision
            // `readLog` reads as corruption) and never the advanced one (a
            // hole in the log's own sequences, which no index catch-up can
            // ever bridge) — flag a fragment it could not cut for the next
            // append, and say so, because a log that cannot be rolled back
            // is a failing disk, not a quiet retry.
            try {
              await fsp.truncate(eventsPath, entry.logBytes);
              entry.seq = seqBefore;
            } catch (rollbackError) {
              await resyncFromDisk(input.threadId, entry);
              options.logger?.warn(
                "agent-host: an append failed and its rollback failed too; the thread's counters were re-read from disk",
                {
                  threadId: input.threadId,
                  error: (error as Error)?.message ?? String(error),
                  rollbackError: (rollbackError as Error)?.message ?? String(rollbackError),
                  seq: entry.seq,
                  logBytes: entry.logBytes
                }
              );
            }
            throw error;
          }
          entry.logBytes = endOffset;
          const nowMs = clock.now().getTime();
          (entry.replayCursors ??= new ReplayCursorRing(nowMs)).note(positions, nowMs);
        }

        // STRICTLY after the events: a receipt must never exist for events
        // that did not land.
        if (input.receipt !== undefined) {
          const receipt: CommandReceipt = { ...input.receipt, seq: entry.seq };
          try {
            await enqueueReceipt(() => writeReceipt(receipt));
          } catch (error) {
            // The events are in the log, so the append happened: failing it here
            // would leave them unfolded and unpublished. The receipt stands in
            // memory, and only a restart before the next write forgets it.
            options.logger?.warn("agent-host: an append's receipt could not be written", {
              threadId: input.threadId,
              commandId: receipt.commandId,
              error: (error as Error)?.message ?? String(error)
            });
          }
        }

        for (const event of stamped) {
          const head = projectHead(entry.head, event);
          entry.head = head && { ...head, seq: event.seq, updatedAt: event.occurredAt };
        }
        entry.eventsSinceHeadSave += stamped.length;
        if (entry.head !== null && entry.eventsSinceHeadSave >= HEAD_CHECKPOINT_EVENTS) {
          entry.eventsSinceHeadSave = 0;
          try {
            await writeHead(entry.head);
          } catch {
            // A failed checkpoint costs replay time on the next boot, nothing
            // more: the log is the record.
          }
        }

        return { seq: entry.seq, events: stamped, positions, logBytes: entry.logBytes };
      });
    },

    async readTail(threadId: string, afterSeq: number): Promise<ThreadTail | null> {
      const entry = await ensureLoaded(threadId);
      // A reconnect: read from the line after `afterSeq` when this process appended it, rather
      // than decoding the whole log. Only a clean read is taken — a moved line (`mismatch`), a
      // malformed or torn one (`truncated`) or a log that does not end where the store's own
      // sequence says falls back to a scan or a snapshot.
      const offset = entry.error === null ? entry.replayCursors?.offsetOf(afterSeq + 1) : undefined;
      if (offset !== undefined) {
        const headSeq = entry.seq;
        const from = await readEventsFrom(threadId, { byteOffset: offset, afterSeq });
        if (!from.mismatch && !from.truncated && from.seq >= headSeq) {
          return { events: from.events, seq: from.seq, truncated: false };
        }
      }
      // Without a trustworthy offset even a one-event gap can require decoding a
      // gigabyte as one string, beyond V8's limit. Cap only this fallback scan:
      // a known offset still lets the caller budget the slimmed replay as usual.
      if (entry.logBytes > AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES) return null;
      const tail = await readLog(threadId);
      return {
        events: tail.events.filter((event) => event.seq > afterSeq),
        seq: tail.seq,
        truncated: tail.truncated
      };
    },

    async readAll(threadId: string): Promise<ThreadTail> {
      await ensureLoaded(threadId);
      return readLog(threadId);
    },

    /** The log from a recorded cursor to its end ({@link readEventsFrom}). */
    readEventsFrom,

    /**
     * A history page's bytes: exactly `[fromByte, toByte)`, both line
     * boundaries some earlier append reported. `truncated` whenever the window
     * cannot be decoded whole — a malformed line, a line cut by either edge,
     * or a log that ends before `toByte` — so a caller holding stale positions
     * learns it rather than rendering a short page as complete.
     */
    async readEventRange(
      threadId: string,
      input: { fromByte: number; toByte: number }
    ): Promise<{ events: DomainEvent[]; truncated: boolean }> {
      assertSafeThreadId(threadId);
      const { fromByte, toByte } = input;
      if (!isCursorCount(fromByte) || !isCursorCount(toByte) || toByte < fromByte) {
        throw new RangeError(`agent-chat: unusable byte range [${fromByte}, ${toByte})`);
      }
      if (toByte === fromByte) {
        return { events: [], truncated: false };
      }
      const window = await readFileWindow(threadEventsPath(rootDir, threadId), fromByte, toByte);
      if (window === null) {
        return { events: [], truncated: true };
      }
      const decoded = await decodeWindow(window.bytes, fromByte);
      return { events: decoded.events, truncated: decoded.truncated || window.size < toByte };
    },

    async lastSeq(threadId: string): Promise<number> {
      const entry = await ensureLoaded(threadId);
      return entry.seq;
    },

    /**
     * `state.json` — a cache of the log, so every doubt answers `null`
     * and the caller folds from byte 0: missing, unreadable, not JSON, another
     * version or thread (`parseFoldSnapshotFile`), or AHEAD of the log.
     * Written after the append it covers, a snapshot can only trail the log;
     * one that claims more (a log restored from an older backup, a hand edit)
     * would make the fold drop every event appended up to its seq. Never
     * throws — not even for an unusable thread id.
     */
    async loadFoldSnapshot(threadId: string): Promise<FoldSnapshotFile | null> {
      if (!isSafeThreadId(threadId)) {
        return null;
      }
      try {
        const raw = await readFileOrNull(threadStatePath(rootDir, threadId));
        if (raw === null) {
          return null;
        }
        const snapshot = parseFoldSnapshotFile(JSON.parse(raw), threadId);
        if (snapshot === null) {
          return null;
        }
        const entry = await ensureLoaded(threadId);
        return snapshot.seq > entry.seq || snapshot.logBytes > entry.logBytes ? null : snapshot;
      } catch {
        return null;
      }
    },

    /**
     * Serialised NOW, written when the thread's queue gets to it: the caller
     * keeps folding meanwhile (the save is fire-and-forget), so what lands
     * must be the state as of `seq`, not whatever the caller's objects hold
     * by then. The queue makes saves land in call order, after every append
     * queued before them. A save the log cannot honour — the thread was
     * deleted meanwhile, or the claim runs past the log — is dropped rather
     * than written: it must not recreate a deleted thread's directory, and a
     * load would refuse it anyway.
     */
    async saveFoldSnapshot(input: {
      threadId: string;
      seq: number;
      logBytes: number;
      state: ThreadFoldState;
      extras?: Record<string, unknown>;
    }): Promise<void> {
      assertSafeThreadId(input.threadId);
      if (input.state.seq !== input.seq) {
        // `parseFoldSnapshotFile` refuses such a file, so writing it would be
        // a silent, permanent cache miss: fail where the caller can log it.
        throw new Error(
          `agent-chat: fold snapshot seq ${input.seq} does not match its state's seq ${input.state.seq}`
        );
      }
      const snapshot: FoldSnapshotFile = {
        version: FOLD_SNAPSHOT_VERSION,
        threadId: input.threadId,
        seq: input.seq,
        logBytes: input.logBytes,
        writtenAt: clock.nowIso(),
        state: serializeFoldState(input.state),
        ...(input.extras !== undefined ? { extras: input.extras } : {})
      };
      // Compact: a few MB rewritten every 200 events, never read by a human.
      const contents = `${JSON.stringify(snapshot)}\n`;
      await enqueue(input.threadId, async () => {
        const entry = await ensureLoaded(input.threadId);
        if (entry.logBytes === 0 || input.seq > entry.seq || input.logBytes > entry.logBytes) {
          return;
        }
        await atomicWriteFile(threadStatePath(rootDir, input.threadId), contents);
      });
    },

    async loadHead(
      threadId: string,
      options?: { seedRuntime?: boolean }
    ): Promise<ThreadHead | null> {
      if (options?.seedRuntime === false) {
        assertSafeThreadId(threadId);
        const entry = runtime(threadId);
        // A seeded entry's head is at least as new as the file (appends advance
        // it between checkpoints), so re-reading `meta.json` over it would
        // roll it back.
        if (loaded.has(threadId)) {
          return entry.head;
        }
        return readHeadInto(threadId, entry);
      }
      const entry = await ensureLoaded(threadId);
      return entry.head;
    },

    async saveHead(head: ThreadHead): Promise<void> {
      await enqueue(head.id, async () => {
        const entry = await ensureLoaded(head.id);
        if (entry.headUnread) {
          await readHeadInto(head.id, entry);
          if (entry.headUnread) throw new Error(entry.error ?? "meta.json is unreadable");
        }
        // Only this file holds a fork's strategy, which never changes: a caller whose own read of
        // it failed saves a head without it.
        const forkStrategy = head.forkStrategy ?? entry.head?.forkStrategy;
        const saved = forkStrategy === undefined ? head : { ...head, forkStrategy };
        await writeHead(saved);
        // The fold is authoritative: adopt it, and restart the checkpoint
        // counter so the next automatic write is 50 events from here.
        entry.head = saved;
        entry.eventsSinceHeadSave = 0;
        if (head.seq > entry.seq) {
          entry.seq = head.seq;
        }
      });
    },

    async loadBinding(threadId: string): Promise<ProviderSessionBinding | null> {
      assertSafeThreadId(threadId);
      return readBinding(threadId);
    },

    /**
     * Field-wise, on the thread's own write queue, so two concurrent writers
     * cannot lose each other's fields. `undefined` keeps what is
     * stored; `null` clears it. There is no "replace the binding" call, by
     * construction — that is what erased the cursor from the head.
     */
    async upsertSessionBinding(input: {
      threadId: string;
      adapter: AgentAdapterId;
      patch: ProviderSessionBindingPatch;
    }): Promise<ProviderSessionBinding> {
      assertSafeThreadId(input.threadId);
      return enqueue(input.threadId, async () => {
        const entry = runtime(input.threadId);
        const existing = await readBinding(input.threadId);
        const merged = mergeSessionBinding({
          threadId: input.threadId,
          existing,
          patch: input.patch,
          fallbackAdapter: input.adapter,
          now: clock.nowIso()
        });
        await writeBinding(merged);
        entry.binding = merged;
        return merged;
      });
    },

    async listThreads(): Promise<string[]> {
      try {
        const entries = await fsp.readdir(threadsDir(rootDir), { withFileTypes: true });
        return entries
          .filter((entry) => entry.isDirectory() && isSafeThreadId(entry.name))
          .map((entry) => entry.name)
          .sort();
      } catch {
        return [];
      }
    },

    /**
     * Deletes the directory, its attachments, its raw log and its checkpoint
     * refs. The refs go FIRST, so a failure leaves the thread whole and
     * retryable; a throw from the hook aborts the delete.
     */
    async deleteThread(threadId: string): Promise<void> {
      await enqueue(threadId, async () => {
        const entry = await ensureLoaded(threadId);
        const cwd = entry.head?.cwd;
        if (deleteThreadRefs !== undefined && cwd !== undefined) {
          await deleteThreadRefs({ threadId, cwd });
        }
        deleted.add(threadId);
        entry.raw?.close();
        entry.raw = null;
        entry.binding = undefined;
        await fsp.rm(threadDir(rootDir, threadId), { recursive: true, force: true });
        threads.delete(threadId);
        loaded.delete(threadId);
        loading.delete(threadId);
        // Only once the log is gone: a scan that started before this point
        // publishes nothing, and one that starts after it reads what is left.
        toolOutputCache.dropThread(threadId);
      });
    },

    async refreshReceipts(): Promise<void> {
      await enqueueReceipt(mergeReceiptsFromDisk);
    },

    async getReceipt(commandId: string): Promise<CommandReceipt | null> {
      await enqueueReceipt(loadReceipts);
      return receiptIndex.get(commandId) ?? null;
    },

    async putReceipt(receipt: CommandReceipt): Promise<void> {
      await enqueueReceipt(() => writeReceipt(receipt));
    },

    async putAttachment(input: AttachmentPutInput): Promise<AttachmentRef> {
      assertSafeThreadId(input.threadId);
      const stat = await fsp.stat(input.sourcePath);
      if (!stat.isFile()) {
        throw new Error("agent-chat: an attachment source must be a regular file");
      }
      // Bounds are validated against the STAT'd file, never the declared size.
      const sizeBytes = stat.size;
      const mimeType = input.mimeType?.trim().toLowerCase();
      const extension = attachmentFileExtension(input.name);
      // The image cap keys on BOTH the declared mime and the extension the
      // host actually stores: keying on the mime alone let
      // `?name=x.png&type=application/octet-stream` carry 40 MiB in under the
      // 50 MiB file limit and then be re-declared `image/png` on the turn.
      // The wider of the two claims decides, so neither string alone
      // buys the larger bound.
      const isImage =
        (mimeType !== undefined &&
          (SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES as readonly string[]).includes(mimeType)) ||
        IMAGE_FILE_EXTENSIONS.has(extension);
      const limit = isImage ? MAX_TURN_IMAGE_BYTES : MAX_TURN_FILE_BYTES;
      if (sizeBytes > limit) {
        throw new Error(
          `agent-chat: attachment is ${sizeBytes} bytes, over the ${limit}-byte limit`
        );
      }

      const attachmentId = createAttachmentId(input.threadId, ids.uuid(), extension);
      if (attachmentId === null) {
        throw new Error("agent-chat: thread id cannot be expressed as an attachment segment");
      }
      const destination = path.join(threadAttachmentsDir(rootDir, input.threadId), attachmentFileName(attachmentId));
      // COPIED, never hard-linked: an agent editing the delivered file in
      // place must not mutate the retry source.
      await writeAttachment(input.threadId, async () => {
        await fsp.copyFile(input.sourcePath, destination);
        await fsp.chmod(destination, 0o600);
      });

      if (
        mimeType !== undefined &&
        (SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES as readonly string[]).includes(mimeType)
      ) {
        return {
          type: "image",
          id: attachmentId,
          name: input.name,
          mimeType,
          sizeBytes,
          path: destination
        };
      }
      return {
        type: "file",
        id: attachmentId,
        name: input.name,
        ...(mimeType !== undefined ? { mimeType } : {}),
        sizeBytes,
        // The absolute path the composer names in the prompt. Only the
        // upload reply carries it; `validate.ts` strips it from commands.
        path: destination
      };
    },

    async copyPages(
      fromThreadId: string,
      toThreadId: string,
      keep: (attachmentId: string) => boolean,
      options: { orLoggedImage?: (attachmentId: string) => boolean } = {}
    ): Promise<string[]> {
      assertSafeThreadId(fromThreadId);
      assertSafeThreadId(toThreadId);
      const fromDir = threadAttachmentsDir(rootDir, fromThreadId);
      const toDir = threadAttachmentsDir(rootDir, toThreadId);
      const entries = await fsp.readdir(fromDir).catch((): string[] => []);
      // The images `keep` passes over that the caller would still take where
      // the log names them as an image reference: one read of the log for all.
      const maybe = new Set<string>();
      for (const entry of entries) {
        const attachmentId = parseAttachmentIdFromRelativePath(entry);
        if (attachmentId !== null && isImageAttachmentId(attachmentId) && !keep(attachmentId) && options.orLoggedImage?.(attachmentId) === true) {
          maybe.add(attachmentId);
        }
      }
      const logged = await logMentions(fromThreadId, maybe, maybe);
      const copied: string[] = [];
      for (const entry of entries) {
        const attachmentId = parseAttachmentIdFromRelativePath(entry);
        if (attachmentId === null || !isForkCopyableAttachmentId(attachmentId) || !(keep(attachmentId) || logged.has(attachmentId))) {
          continue;
        }
        const source = path.join(fromDir, entry);
        const stat = await fsp.lstat(source).catch(() => null);
        if (stat === null || !stat.isFile()) {
          continue;
        }
        const destination = path.join(toDir, entry);
        await writeAttachment(toThreadId, async () => {
          try {
            await fsp.copyFile(source, destination, fsConstants.COPYFILE_EXCL);
            await fsp.chmod(destination, 0o600);
          } catch (error) {
            if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
          }
        });
        copied.push(attachmentId);
      }
      return copied;
    },

    async resolveAttachment(threadId: string, attachmentId: string): Promise<string> {
      assertSafeThreadId(threadId);
      const dir = dirForAttachment(threadId, attachmentId);
      if (dir === null) {
        throw new Error("agent-chat: attachment does not belong to this thread");
      }
      const filePath = await findAttachmentFile(dir, attachmentId);
      if (filePath === null) {
        throw new Error("agent-chat: attachment not found (removed or expired)");
      }
      return filePath;
    },

    async pruneAttachments(input?: { threadId?: string; now?: Date }): Promise<void> {
      // A retiring host's scheduled sweep does not run (its owned threads' own prunes still do).
      if (input?.threadId === undefined && sweepScope?.suspended() === true) return;
      const nowMs = (input?.now ?? clock.now()).getTime();
      // `pending`-segment uploads and `.part` files: nothing references them
      // by construction, so the age bounds are the whole rule.
      await sweepDirectory(pendingDir, nowMs, () => false);

      // The host-wide raw-log ceiling rides the same schedule: it is the
      // only bound above the per-thread rotation, and it cannot live inside a
      // single thread's writer.
      if (input?.threadId === undefined) {
        pruneRawLogs(nowMs);
      }

      const targets = (input?.threadId !== undefined ? [input.threadId] : await store.listThreads()).filter(
        (threadId) => sweepScope?.owns(threadId) !== false
      );
      for (const threadId of targets) {
        try {
          const dir = threadAttachmentsDir(rootDir, threadId);
          // Only a stored attachment needs a verdict (`.part` files go by age
          // alone), so a thread with none is never read at all.
          const entries = await fsp.readdir(dir).catch((): string[] => []);
          const needsVerdict = entries.some(
            (entry) => !entry.endsWith(".part") && parseAttachmentIdFromRelativePath(entry) !== null
          );
          // The retained set is recomputed from the SURVIVING items, which is
          // what makes this correct after a revert truncated the thread.
          const referenced = needsVerdict
            ? referencedAttachmentIds(await foldForSweep(threadId))
            : new Set<string>();
          if (needsVerdict) {
            for (const id of await pagesStillNamed(threadId, dir, entries, referenced, nowMs)) {
              referenced.add(id);
            }
          }
          await sweepDirectory(dir, nowMs, (id) => referenced.has(id));
        } catch {
          // One unreadable thread never stops the sweep of the others.
        }
        // One thread at a time, with the loop breathing in between.
        await yieldToLoop();
      }
    },

    logRawFrame(threadId: string, frame: unknown): void {
      if (deleted.has(threadId)) return;
      const entry = runtime(threadId);
      if (entry.raw === null) {
        // One writer per thread: two writers rotating the same file race.
        entry.raw = new RawFrameLog({
          filePath: threadRawPath(rootDir, threadId),
          ...(homeDirs !== undefined ? { homeDirs } : {})
        });
      }
      entry.raw.write(frame);
    },

    async drain(): Promise<void> {
      const queues = [...threads.values()].map((entry) => entry.queue);
      await Promise.allSettled([...queues, receiptQueue]);
      for (const entry of threads.values()) {
        entry.raw?.flush();
      }
      // A queued write may have enqueued another; settle once more so `drain`
      // is the seam a test can wait on instead of sleeping.
      await Promise.allSettled([...[...threads.values()].map((entry) => entry.queue), receiptQueue]);
    },

    threadError(threadId: string): string | null {
      return threads.get(threadId)?.error ?? null;
    },

    async rereadThread(threadId: string): Promise<string | null> {
      const entry = threads.get(threadId);
      if (entry === undefined || (!entry.readFailed && entry.rereading === null)) {
        return entry?.error ?? null;
      }
      return (entry.rereading ??= enqueue(threadId, async () => {
        // Deleted while this waited, or not loaded yet: the load reads the files itself.
        if (threads.get(threadId) === entry && loaded.has(threadId)) {
          await loadRuntime(threadId, entry);
        }
        return entry.error;
      }).finally(() => {
        entry.rereading = null;
      }));
    },

    pendingAttachmentsDir(): string {
      return pendingDir;
    },

    async sweepStartup(): Promise<void> {
      if (sweepScope?.suspended() === true) return;
      const nowMs = clock.now().getTime();
      await sweepDirectory(pendingDir, nowMs, () => false);
      pruneRawLogs(nowMs);
      // Partials need no event-log reference scan. Keep every completed file;
      // the scheduled deep sweep will fold histories and collect true orphans.
      for (const threadId of await store.listThreads()) {
        if (sweepScope?.owns(threadId) === false) continue;
        await sweepDirectory(threadAttachmentsDir(rootDir, threadId), nowMs, () => true);
      }
    },

    async readThreadReadOnly(threadId: string): Promise<ForeignThreadRead | null> {
      assertSafeThreadId(threadId);
      const raw = await readFileOrNull(threadMetaPath(rootDir, threadId));
      if (raw === null) return null;
      let head: ThreadHead | null = null;
      try {
        head = parseAgentThreadHead(JSON.parse(raw)) as ThreadHead | null;
      } catch {
        head = null;
      }
      const tail = await readLog(threadId);
      return { head, binding: await readBindingFile(threadId).catch(() => null), events: tail.events, truncated: tail.truncated };
    },

    dropIdleReplayCursors(nowMs = clock.now().getTime()): number {
      let dropped = 0;
      for (const entry of threads.values()) {
        if (entry.replayCursors !== null && nowMs - entry.replayCursors.lastNotedAtMs >= REPLAY_CURSOR_IDLE_MS) {
          entry.replayCursors = null;
          dropped += 1;
        }
      }
      return dropped;
    },

    close(): void {
      if (sweepTimer !== null) {
        clearInterval(sweepTimer);
        sweepTimer = null;
      }
      if (replayCursorTimer !== null) {
        clearInterval(replayCursorTimer);
        replayCursorTimer = null;
      }
      for (const entry of threads.values()) {
        entry.raw?.close();
        entry.raw = null;
        entry.replayCursors = null;
      }
      toolOutputCache.clear();
    },

    async readItem(threadId: string, itemId: string): Promise<ThreadItem | null> {
      assertSafeThreadId(threadId);
      const write = await toolOutputCache.itemWrite(threadId, itemId);
      if (write.kind === "none") {
        return null;
      }
      if (write.kind === "activity") {
        const activity = await readActivityLine(threadId, itemId, write);
        if (activity !== null) {
          return activity;
        }
        // Not the line the cursor recorded: the log decides, and the cursor
        // starts over on the next read.
        await toolOutputCache.forgetItem(threadId, itemId);
      }
      return readItemFromLog(threadId, itemId);
    },

    async readToolOutput(threadId: string, itemId: string): Promise<ThreadItemOutputResponse | null> {
      assertSafeThreadId(threadId);
      return joinToolOutput((await readLog(threadId)).events, itemId);
    },

    async readToolOutputWindow(
      threadId: string,
      itemId: string,
      window: ThreadItemOutputWindowQuery
    ): Promise<ThreadItemOutputWindowResponse | null> {
      assertSafeThreadId(threadId);
      return toolOutputCache.window(threadId, itemId, window);
    }
  };

  sweepTimer = setInterval(() => {
    // Best effort and never awaited by anything: a sweep that fails costs
    // disk, never a turn.
    void store.pruneAttachments().catch(() => undefined);
  }, DEFAULT_SWEEP_INTERVAL_MS);
  sweepTimer.unref?.();
  // Reconnect cursors live only while their thread is being written to (`replay-cursors.ts`).
  replayCursorTimer = setInterval(() => void store.dropIdleReplayCursors(), REPLAY_CURSOR_IDLE_MS);
  replayCursorTimer.unref?.();

  return store;
}
