/**
 * Deterministic seams for the ingestion tests (wait on events, never on
 * sleeps). Nothing here is used at runtime — it exists so every batching
 * threshold, every coalescing window and every flush point is asserted against
 * controlled timestamps and Node's native timer mocks.
 */

import type { AppendableDomainEvent, LiveBackgroundTask, LivenessRegistry } from "../services.ts";
import {
  HISTORICAL_RAW_SOURCE,
  applyDomainEvent,
  createEmptyThreadState,
  type BackgroundLiveness,
  type DomainEvent,
  type RuntimeEvent,
  type ThreadFoldState
} from "@orquester/api/agent-chat";

import type { Clock, IdGen } from "../adapter.ts";
import { createIngestion } from "./index.ts";

export class FakeClock implements Clock {
  #ms: number;

  constructor(startIso = "2026-09-21T10:00:00.000Z") {
    this.#ms = Date.parse(startIso);
  }

  now(): Date {
    return new Date(this.#ms);
  }

  nowIso(): string {
    return new Date(this.#ms).toISOString();
  }

  advance(ms: number): void {
    this.#ms += ms;
  }
}

export function counterIdGen(prefix = "e"): IdGen {
  let n = 0;
  return {
    eventId: () => `${prefix}${++n}`,
    messageId: (p: string) => `${p}${++n}`,
    uuid: () => `${prefix}-uuid-${++n}`
  };
}

interface RecordedBatch {
  threadId: string;
  events: AppendableDomainEvent[];
}

/** A sink that records batches and preserves the order it was called in. */
export class RecordingSink {
  readonly batches: RecordedBatch[] = [];

  readonly sink = async (
    threadId: string,
    events: AppendableDomainEvent[]
  ): Promise<void> => {
    this.batches.push({ threadId, events: [...events] });
  };

  events(): AppendableDomainEvent[] {
    return this.batches.flatMap((batch) => batch.events);
  }

  types(): string[] {
    return this.events().map((event) => event.type);
  }

  ofType<TType extends AppendableDomainEvent["type"]>(
    type: TType
  ): Extract<AppendableDomainEvent, { type: TType }>[] {
    return this.events().filter((event) => event.type === type) as Extract<
      AppendableDomainEvent,
      { type: TType }
    >[];
  }

  activities(): Extract<AppendableDomainEvent, { type: "thread.activity-appended" }>[] {
    return this.ofType("thread.activity-appended");
  }

  activityKinds(): string[] {
    return this.activities().map((event) => event.payload.activity.activityKind);
  }

  messages(): Extract<AppendableDomainEvent, { type: "thread.message-sent" }>[] {
    return this.ofType("thread.message-sent");
  }

  reset(): void {
    this.batches.length = 0;
  }
}

/** Minimal registry for tests that do not observe background work. */
export class RecordingLiveness implements LivenessRegistry {
  observe(_event: RuntimeEvent): void {}

  liveness(): BackgroundLiveness | null {
    return null;
  }

  liveTasks(): LiveBackgroundTask[] {
    return [];
  }

  setProbe(): void {}

  clear(_threadId: string): void {}
}

let eventCounter = 0;

/** Build a runtime event with sane defaults; every test overrides what it cares about. */
export function runtimeEvent<TType extends RuntimeEvent["type"]>(
  type: TType,
  payload: Extract<RuntimeEvent, { type: TType }>["payload"],
  overrides: Partial<Omit<RuntimeEvent, "type" | "payload">> = {}
): Extract<RuntimeEvent, { type: TType }> {
  return {
    eventId: `re${++eventCounter}`,
    threadId: "t1",
    createdAt: "2026-09-21T10:00:00.000Z",
    ...overrides,
    type,
    payload
  } as Extract<RuntimeEvent, { type: TType }>;
}

/**
 * One replayed event, tagged the way every `projectHistory` tags a row. Built
 * here rather than delegating to `runtimeEvent`: re-forwarding the generic
 * collapses the payload's type to `never`.
 */
export function historical<TType extends RuntimeEvent["type"]>(
  type: TType,
  payload: Extract<RuntimeEvent, { type: TType }>["payload"],
  overrides: Partial<Omit<RuntimeEvent, "type" | "payload">> = {}
): RuntimeEvent {
  return {
    eventId: `he${++eventCounter}`,
    threadId: "t1",
    createdAt: "2026-09-21T10:00:00.000Z",
    ...overrides,
    raw: { source: HISTORICAL_RAW_SOURCE, payload: null },
    type,
    payload
  } as RuntimeEvent;
}

/**
 * An `agentMessage` phase exactly as Codex's live normaliser reports it: in
 * `detail` AND in `data.phase` (`adapters/codex/items.ts`).
 */
export function codexPhase(phase: string): { detail: string; data: unknown } {
  return { detail: phase, data: { phase, delivery: null, questions: null } };
}

/** What a fresh ingestion appends for `events`, once drained. */
export async function ingested(events: readonly RuntimeEvent[]): Promise<AppendableDomainEvent[]> {
  const sink = new RecordingSink();
  const ingestion = createIngestion({
    sink: sink.sink,
    liveness: new RecordingLiveness(),
    clock: new FakeClock(),
    idGen: counterIdGen()
  });
  for (const event of events) {
    await ingestion.ingest(event);
  }
  await ingestion.drain();
  return sink.events();
}

/**
 * The log these appended events make, sequenced the way the store does.
 * `thread.created` is the host's, not ingestion's, so it is prepended here —
 * ingestion only ever runs on a thread that already exists.
 */
export function appendedLog(events: readonly AppendableDomainEvent[]): DomainEvent[] {
  const created: DomainEvent = {
    seq: 1,
    eventId: "created",
    threadId: events[0]?.threadId ?? "t1",
    occurredAt: "2026-09-21T09:59:00.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {},
    type: "thread.created",
    payload: {
      projectPath: "/w/p",
      cwd: "/w/p",
      title: "New thread",
      adapter: "claude",
      refId: "claude",
      accountId: "acc1",
      home: "system",
      modelSelection: { model: "sonnet" },
      runtimeMode: "approval-required"
    }
  };
  return [created, ...events.map((event, index) => ({ ...event, seq: index + 2 }) as DomainEvent)];
}

/** The thread {@link appendedLog} folds to, by the real fold. */
export function foldAppended(events: readonly AppendableDomainEvent[]): ThreadFoldState {
  return appendedLog(events).reduce(applyDomainEvent, createEmptyThreadState());
}

/** The events of one type, narrowed to it. */
export function eventsOfType<T extends RuntimeEvent["type"]>(events: readonly RuntimeEvent[], type: T): Extract<RuntimeEvent, { type: T }>[] {
  return events.filter((event): event is Extract<RuntimeEvent, { type: T }> => event.type === type);
}

/** Every row that settled the card of `requestId`, answered or not. */
export function resolutionsOf(events: readonly RuntimeEvent[], requestId: string | undefined): RuntimeEvent[] {
  return events.filter(
    (event) => (event.type === "request.resolved" || event.type === "user-input.resolved") && event.requestId === requestId
  );
}

export function resetRuntimeEventCounter(): void {
  eventCounter = 0;
}

/**
 * Let the per-thread sink chain run. `advance()` fires a batch timer
 * synchronously, but the sink call it triggers is a microtask — this is the
 * "wait on the event, not on a sleep" seam for that hop.
 */
export function settle(): Promise<void> {
  return new Promise<void>((resolve) => setImmediate(resolve));
}
