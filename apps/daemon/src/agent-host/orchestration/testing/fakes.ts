/**
 * Agent host — in-memory fakes of the `services.ts` seams.
 *
 * Every package under the host codes against `ThreadStore`, `Ingestion` and
 * `CheckpointService`; these are the doubles that let one be built and tested
 * before its neighbour exists. They implement the interfaces honestly — the
 * store assigns a per-thread monotonic `seq` and writes the receipt in the same
 * step that appends the events, so a receipt never exists for events that did
 * not land — and they never sleep.
 */

import type {
  CheckpointFile,
  CheckpointStatus,
  CommandReceipt,
  DomainEvent,
  FoldSnapshotFile,
  RuntimeEvent,
  ProviderSessionBinding,
  ProviderSessionBindingPatch,
  ThreadFoldState,
  ThreadHead,
  ThreadItem,
  ThreadItemOutputResponse,
  ThreadItemOutputWindowQuery,
  ThreadItemOutputWindowResponse,
  AttachmentRef,
  AgentAdapterId
} from "@orquester/api/agent-chat";
import {
  FOLD_SNAPSHOT_VERSION,
  parseFoldSnapshotFile,
  serializeFoldState
} from "@orquester/api/agent-chat";

import type {
  AppendResult,
  AppendableDomainEvent,
  AttachmentPutInput,
  CaptureResult,
  CheckpointService,
  EventPosition,
  EventsFromResult,
  ForeignThreadRead,
  Ingestion,
  ThreadStore,
  ThreadTail,
  TurnDiffSummary
} from "../../services.ts";
import type { AdapterLogger } from "../../adapter.ts";
import { mergeSessionBinding } from "../../store/binding.ts";
import { joinToolOutput, toolOutputWindow } from "../../store/tool-output.ts";
import type { LaunchConfigStore, ThreadLaunchConfig } from "../launch-config.ts";

// ---------------------------------------------------------------------------
// ThreadStore
// ---------------------------------------------------------------------------

export interface FakeThreadStore extends ThreadStore {
  /** Every event ever appended, per thread. */
  readonly logs: Map<string, DomainEvent[]>;
  readonly heads: Map<string, ThreadHead>;
  /** `binding.json`, per thread. Survives a `createTestHost` restart. */
  readonly bindings: Map<string, ProviderSessionBinding>;
  readonly receipts: Map<string, CommandReceipt>;
  /** Cut the log at `index`, as a malformed line would. */
  truncateAt(threadId: string, index: number): void;
  /** Host updates: another host's thread, read with no write. */
  readThreadReadOnly(threadId: string): Promise<ForeignThreadRead | null>;
  /** An activity's newest write. A message is not looked for: the fold holds those here. */
  readItem(threadId: string, itemId: string): Promise<ThreadItem | null>;
  readToolOutput(threadId: string, itemId: string): Promise<ThreadItemOutputResponse | null>;
  readToolOutputWindow(
    threadId: string,
    itemId: string,
    window: ThreadItemOutputWindowQuery
  ): Promise<ThreadItemOutputWindowResponse | null>;
  /**
   * `state.json` per thread, as `saveFoldSnapshot` wrote it. Plant a
   * stale or broken snapshot here to drive the fallback: `loadFoldSnapshot`
   * validates it exactly as the real store validates the file.
   */
  readonly snapshots: Map<string, FoldSnapshotFile>;
}

export function createFakeThreadStore(): FakeThreadStore {
  /**
   * Positions are synthetic: every event "occupies" this many bytes, so the
   * line at log index `i` sits at `i * FAKE_LINE_BYTES`. Only the relations
   * between positions are the real store's contract — contiguous, starting
   * where the last append ended — and those hold here too. Derived from the
   * index at read time, so a test that pushes onto `logs` directly stays
   * consistent.
   */
  const FAKE_LINE_BYTES = 1000;
  const positionAt = (index: number, seq: number): EventPosition => ({
    seq,
    byteOffset: index * FAKE_LINE_BYTES,
    byteLength: FAKE_LINE_BYTES
  });
  const isCursorCount = (value: number): boolean => Number.isSafeInteger(value) && value >= 0;
  const lastSeqOf = (threadId: string): number => {
    const log = logs.get(threadId) ?? [];
    return log[log.length - 1]?.seq ?? 0;
  };
  const logBytesOf = (threadId: string): number =>
    (logs.get(threadId) ?? []).length * FAKE_LINE_BYTES;
  /** What the real store's trip through `state.json` does to a snapshot. */
  const throughDisk = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;
  const logs = new Map<string, DomainEvent[]>();
  const snapshots = new Map<string, FoldSnapshotFile>();
  const heads = new Map<string, ThreadHead>();
  const bindings = new Map<string, ProviderSessionBinding>();
  const receipts = new Map<string, CommandReceipt>();
  const attachments = new Map<string, string>();
  const truncated = new Map<string, number>();
  const store = {
    logs,
    heads,
    bindings,
    receipts,
    snapshots,

    truncateAt(threadId: string, index: number): void {
      truncated.set(threadId, index);
    },

    async append(input: {
      threadId: string;
      events: AppendableDomainEvent[];
      receipt?: Omit<CommandReceipt, "seq">;
    }): Promise<AppendResult> {
      const log = logs.get(input.threadId) ?? [];
      logs.set(input.threadId, log);
      const stamped: DomainEvent[] = [];
      const positions: EventPosition[] = [];
      for (const event of input.events) {
        const seq = log.length + 1;
        const persisted = { ...event, seq } as DomainEvent;
        positions.push(positionAt(log.length, seq));
        log.push(persisted);
        stamped.push(persisted);
      }
      const seq = log.length;
      if (input.receipt) {
        // Written in the same step as the events.
        receipts.set(input.receipt.commandId, { ...input.receipt, seq });
      }
      return { seq, events: stamped, positions, logBytes: log.length * FAKE_LINE_BYTES };
    },

    async readTail(threadId: string, afterSeq: number): Promise<ThreadTail> {
      const log = logs.get(threadId) ?? [];
      const cut = truncated.get(threadId);
      const visible = cut === undefined ? log : log.slice(0, cut);
      return {
        events: visible.filter((event) => event.seq > afterSeq),
        seq: log.length,
        truncated: cut !== undefined
      };
    },

    async readAll(threadId: string): Promise<ThreadTail> {
      return store.readTail(threadId, 0);
    },

    async readItem(threadId: string, itemId: string): Promise<ThreadItem | null> {
      const { events } = await store.readAll(threadId);
      for (const event of [...events].reverse()) {
        if (event.type === "thread.activity-appended" && event.payload.activity.id === itemId) {
          return event.payload.activity;
        }
      }
      return null;
    },

    async readToolOutput(threadId: string, itemId: string): Promise<ThreadItemOutputResponse | null> {
      return joinToolOutput((await store.readAll(threadId)).events, itemId);
    },

    async readToolOutputWindow(
      threadId: string,
      itemId: string,
      window: ThreadItemOutputWindowQuery
    ): Promise<ThreadItemOutputWindowResponse | null> {
      const joined = await store.readToolOutput(threadId, itemId);
      return joined === null ? null : toolOutputWindow(joined, window);
    },

    /**
     * The real store's cursor rules over the synthetic positions: an offset
     * that is not a line boundary, past the end, or whose line does not carry
     * `afterSeq + 1` is a mismatch. A `truncateAt` cut is the malformed line:
     * a read stops before it (`truncated`), and a cursor at or past it is
     * stale.
     */
    async readEventsFrom(
      threadId: string,
      input: { byteOffset: number; afterSeq: number }
    ): Promise<EventsFromResult> {
      const log = logs.get(threadId) ?? [];
      const cut = Math.min(truncated.get(threadId) ?? log.length, log.length);
      const { byteOffset, afterSeq } = input;
      const stale: EventsFromResult = {
        events: [],
        positions: [],
        truncated: false,
        seq: afterSeq,
        logBytes: byteOffset,
        mismatch: true
      };
      if (
        !isCursorCount(byteOffset) ||
        !isCursorCount(afterSeq) ||
        byteOffset % FAKE_LINE_BYTES !== 0 ||
        byteOffset / FAKE_LINE_BYTES > log.length
      ) {
        return stale;
      }
      const start = byteOffset / FAKE_LINE_BYTES;
      if (start === log.length) {
        return { ...stale, mismatch: false };
      }
      if (start >= cut || log[start]!.seq !== afterSeq + 1) {
        return stale;
      }
      const events = log.slice(start, cut);
      return {
        events,
        positions: events.map((event, index) => positionAt(start + index, event.seq)),
        truncated: cut < log.length,
        seq: events[events.length - 1]!.seq,
        logBytes: cut * FAKE_LINE_BYTES,
        mismatch: false
      };
    },

    async readEventRange(
      threadId: string,
      input: { fromByte: number; toByte: number }
    ): Promise<{ events: DomainEvent[]; truncated: boolean }> {
      const { fromByte, toByte } = input;
      if (!isCursorCount(fromByte) || !isCursorCount(toByte) || toByte < fromByte) {
        throw new RangeError(`agent-chat: unusable byte range [${fromByte}, ${toByte})`);
      }
      if (fromByte === toByte) {
        return { events: [], truncated: false };
      }
      if (fromByte % FAKE_LINE_BYTES !== 0) {
        // Starts inside a line: nothing decodes.
        return { events: [], truncated: true };
      }
      const log = logs.get(threadId) ?? [];
      const cut = Math.min(truncated.get(threadId) ?? log.length, log.length);
      const start = fromByte / FAKE_LINE_BYTES;
      // Only lines whose newline falls inside the window are complete.
      const end = Math.floor(toByte / FAKE_LINE_BYTES);
      return {
        events: log.slice(start, Math.min(end, cut)),
        truncated: toByte % FAKE_LINE_BYTES !== 0 || end > cut
      };
    },

    async lastSeq(threadId: string): Promise<number> {
      return lastSeqOf(threadId);
    },

    async logLength(threadId: string): Promise<number> {
      return logBytesOf(threadId);
    },

    /**
     * The real store's rules: validated through `parseFoldSnapshotFile` after
     * a JSON round trip, and refused when it claims more of the log than
     * there is. Never throws.
     */
    async loadFoldSnapshot(threadId: string): Promise<FoldSnapshotFile | null> {
      const stored = snapshots.get(threadId);
      if (stored === undefined) {
        return null;
      }
      let snapshot: FoldSnapshotFile | null;
      try {
        snapshot = parseFoldSnapshotFile(throughDisk(stored), threadId);
      } catch {
        return null;
      }
      if (snapshot === null) {
        return null;
      }
      return snapshot.seq > lastSeqOf(threadId) || snapshot.logBytes > logBytesOf(threadId)
        ? null
        : snapshot;
    },

    /**
     * Stored synchronously, as a copy taken at call time (the real store
     * serialises before it queues). Refuses a state not folded to `seq`, and
     * drops a save the log cannot honour, exactly like the real store.
     */
    async saveFoldSnapshot(input: {
      threadId: string;
      seq: number;
      logBytes: number;
      state: ThreadFoldState;
      extras?: Record<string, unknown>;
    }): Promise<void> {
      if (input.state.seq !== input.seq) {
        throw new Error(
          `agent-chat: fold snapshot seq ${input.seq} does not match its state's seq ${input.state.seq}`
        );
      }
      if (
        logBytesOf(input.threadId) === 0 ||
        input.seq > lastSeqOf(input.threadId) ||
        input.logBytes > logBytesOf(input.threadId)
      ) {
        return;
      }
      snapshots.set(
        input.threadId,
        throughDisk({
          version: FOLD_SNAPSHOT_VERSION,
          threadId: input.threadId,
          seq: input.seq,
          logBytes: input.logBytes,
          writtenAt: new Date(0).toISOString(),
          state: serializeFoldState(input.state),
          ...(input.extras !== undefined ? { extras: input.extras } : {})
        })
      );
    },

    async loadHead(threadId: string): Promise<ThreadHead | null> {
      return heads.get(threadId) ?? null;
    },

    async saveHead(head: ThreadHead): Promise<void> {
      heads.set(head.id, { ...head });
    },

    async loadBinding(threadId: string): Promise<ProviderSessionBinding | null> {
      const binding = bindings.get(threadId);
      return binding === undefined ? null : { ...binding };
    },

    async upsertSessionBinding(input: {
      threadId: string;
      adapter: AgentAdapterId;
      patch: ProviderSessionBindingPatch;
    }): Promise<ProviderSessionBinding> {
      const merged = mergeSessionBinding({
        threadId: input.threadId,
        existing: bindings.get(input.threadId) ?? null,
        patch: input.patch,
        fallbackAdapter: input.adapter,
        now: new Date(0).toISOString()
      });
      bindings.set(input.threadId, merged);
      return { ...merged };
    },

    async listThreads(): Promise<string[]> {
      return [...new Set([...logs.keys(), ...heads.keys()])];
    },

    /** Host updates: another host's thread, read with no write. */
    async readThreadReadOnly(threadId: string) {
      const head = heads.get(threadId);
      if (head === undefined && !logs.has(threadId)) return null;
      const binding = bindings.get(threadId);
      return {
        head: head === undefined ? null : { ...head },
        binding: binding === undefined ? null : { ...binding },
        events: [...(logs.get(threadId) ?? [])],
        truncated: false
      };
    },

    async deleteThread(threadId: string): Promise<void> {
      logs.delete(threadId);
      heads.delete(threadId);
      bindings.delete(threadId);
      truncated.delete(threadId);
      snapshots.delete(threadId);
      for (const [id, commandId] of [...receipts]) {
        if (commandId.threadId === threadId) receipts.delete(id);
      }
    },

    async getReceipt(commandId: string): Promise<CommandReceipt | null> {
      return receipts.get(commandId) ?? null;
    },

    async putReceipt(receipt: CommandReceipt): Promise<void> {
      receipts.set(receipt.commandId, receipt);
    },

    async putAttachment(input: AttachmentPutInput): Promise<AttachmentRef> {
      const id = `${input.threadId}-${attachments.size + 1}`;
      attachments.set(id, input.sourcePath);
      return {
        type: "file",
        id,
        name: input.name,
        ...(input.mimeType !== undefined ? { mimeType: input.mimeType } : {}),
        sizeBytes: 0,
        // Mirrors the real store: the upload reply names the absolute path.
        path: input.sourcePath
      };
    },

    async resolveAttachment(threadId: string, attachmentId: string): Promise<string> {
      const path = attachments.get(attachmentId);
      if (!path) {
        throw new Error(`Unknown attachment '${attachmentId}' on thread '${threadId}'.`);
      }
      return path;
    },

    async pruneAttachments(): Promise<void> {},

    logRawFrame(): void {},

    async drain(): Promise<void> {}
  } satisfies FakeThreadStore;
  return store;
}

// ---------------------------------------------------------------------------
// Ingestion
// ---------------------------------------------------------------------------

export interface FakeIngestion extends Ingestion {
  readonly ingested: RuntimeEvent[];
  /** What to append for a given runtime event, if anything. */
  translate?: (event: RuntimeEvent) => AppendableDomainEvent[];
}

export function createFakeIngestion(input: {
  sink?: (threadId: string, events: AppendableDomainEvent[]) => Promise<void>;
}): FakeIngestion {
  const ingested: RuntimeEvent[] = [];
  const fake: FakeIngestion = {
    ingested,
    async ingest(event: RuntimeEvent): Promise<void> {
      ingested.push(event);
      const events = fake.translate?.(event) ?? [];
      if (events.length > 0 && input.sink) {
        await input.sink(event.threadId, events);
      }
    },
    async flushTurn(): Promise<void> {},
    async finalizeReasoning(): Promise<void> {},
    async flushThread(): Promise<void> {},
    async forget(): Promise<void> {},
    async drain(): Promise<void> {}
  };
  return fake;
}

// ---------------------------------------------------------------------------
// CheckpointService
// ---------------------------------------------------------------------------

export interface FakeCheckpointService extends CheckpointService {
  /** Every `pruneAbove`, in order; `droppedTurnCounts` is `[]` when none was named. */
  readonly pruned: Array<{
    threadId: string;
    targetTurnCount: number;
    droppedTurnCounts: number[];
  }>;
  /** Every `captureTurnEnd` request, in order, with the ordinal the host named. */
  readonly turnEndRequests: Array<{
    threadId: string;
    turnId: string | null;
    turnCount?: number;
  }>;
  /** Every `readTurnDiff` request, in order, as the host made it. */
  readonly diffRequests: Array<{
    threadId: string;
    fromTurnCount: number;
    toTurnCount: number;
    ignoreWhitespace?: boolean;
  }>;
  diff: string;
  /**
   * The derived counter: what a capture falls back to when the host names no
   * `turnCount`. A named count wins and advances this to at least itself, the
   * way the real service's "highest existing + 1" would.
   */
  turnCount: number;
}

export function createFakeCheckpointService(): FakeCheckpointService {
  const pruned: FakeCheckpointService["pruned"] = [];
  const turnEndRequests: FakeCheckpointService["turnEndRequests"] = [];
  const diffRequests: FakeCheckpointService["diffRequests"] = [];
  const fake: FakeCheckpointService = {
    pruned,
    turnEndRequests,
    diffRequests,
    diff: "",
    turnCount: 0,
    async captureBaseline(input: {
      threadId: string;
      turnId?: string | null;
      turnCount?: number;
    }): Promise<CaptureResult | null> {
      const turnCount = input.turnCount ?? fake.turnCount;
      return {
        turnCount,
        ref: `refs/orquester/checkpoints/${input.threadId}/turn/${turnCount}`,
        status: "ready"
      };
    },
    async captureTurnEnd(input: {
      threadId: string;
      cwd: string;
      turnId: string | null;
      assistantMessageId: string | null;
      turnCount?: number;
    }): Promise<TurnDiffSummary | null> {
      turnEndRequests.push({
        threadId: input.threadId,
        turnId: input.turnId,
        ...(input.turnCount !== undefined ? { turnCount: input.turnCount } : {})
      });
      // The turn's ordinal when the host names it; the counter otherwise.
      const turnCount = input.turnCount ?? fake.turnCount + 1;
      fake.turnCount = Math.max(fake.turnCount, turnCount);
      const files: CheckpointFile[] = [];
      const status: CheckpointStatus = "ready";
      return {
        turnCount,
        ref: `refs/orquester/checkpoints/${input.threadId}/turn/${turnCount}`,
        status,
        turnId: input.turnId,
        files,
        assistantMessageId: input.assistantMessageId,
        completedAt: new Date(0).toISOString()
      };
    },
    async readTurnDiff(input): Promise<string> {
      diffRequests.push({
        threadId: input.threadId,
        fromTurnCount: input.fromTurnCount,
        toTurnCount: input.toTurnCount,
        ...(input.ignoreWhitespace !== undefined ? { ignoreWhitespace: input.ignoreWhitespace } : {})
      });
      return fake.diff;
    },
    async pruneAbove(input): Promise<void> {
      pruned.push({
        threadId: input.threadId,
        targetTurnCount: input.targetTurnCount,
        droppedTurnCounts: [...(input.droppedTurnCounts ?? [])]
      });
    },
    async deleteThreadRefs(): Promise<void> {},
    assertRollbackSupported(adapter: AgentAdapterId): void {
      if (adapter === "grok") {
        throw new Error(`${adapter} cannot rewind a conversation.`);
      }
    }
  };
  return fake;
}

// ---------------------------------------------------------------------------
// Logger
// ---------------------------------------------------------------------------

export interface RecordingLogger extends AdapterLogger {
  readonly entries: Array<{ level: string; message: string; detail?: unknown }>;
}

export function createRecordingLogger(): RecordingLogger {
  const entries: Array<{ level: string; message: string; detail?: unknown }> = [];
  const push = (level: string) => (message: string, detail?: unknown) => {
    entries.push({ level, message, detail });
  };
  return {
    entries,
    debug: push("debug"),
    info: push("info"),
    warn: push("warn"),
    error: push("error")
  };
}

// ---------------------------------------------------------------------------
// Deterministic clock and ids
// ---------------------------------------------------------------------------

export interface TestClock {
  now(): Date;
  nowIso(): string;
  advance(ms: number): void;
  set(ms: number): void;
}

export function createTestClock(startMs = 0): TestClock {
  let current = startMs;
  return {
    now: () => new Date(current),
    nowIso: () => new Date(current).toISOString(),
    advance: (ms: number) => {
      current += ms;
    },
    set: (ms: number) => {
      current = ms;
    }
  };
}

export function createTestIdGen(): {
  eventId(): string;
  messageId(prefix: string): string;
  uuid(): string;
} {
  let counter = 0;
  const next = (): number => {
    counter += 1;
    return counter;
  };
  return {
    eventId: () => `evt-${next()}`,
    messageId: (prefix: string) => `${prefix}${next()}`,
    uuid: () => `uuid-${next()}`
  };
}

/** The in-memory double every host test uses. */
export function createMemoryLaunchConfigStore(): LaunchConfigStore & {
  readonly entries: Map<string, ThreadLaunchConfig>;
} {
  const entries = new Map<string, ThreadLaunchConfig>();
  return {
    entries,
    async load(threadId: string): Promise<ThreadLaunchConfig | null> {
      return entries.get(threadId) ?? null;
    },
    async save(threadId: string, config: ThreadLaunchConfig): Promise<void> {
      entries.set(threadId, config);
    },
    async remove(threadId: string): Promise<void> {
      entries.delete(threadId);
    }
  };
}
