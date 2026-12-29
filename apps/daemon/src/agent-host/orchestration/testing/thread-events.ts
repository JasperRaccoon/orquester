/**
 * What a provider does to a test thread — a session state, a turn's end, a goal, an approval — pushed through
 * the sink as ingestion delivers it, the waits and gates the tests around it use, and what the store and the adapter hold after.
 */

import assert from "node:assert/strict";
import { mock } from "node:test";

import { HISTORICAL_RAW_SOURCE } from "@orquester/api/agent-chat";
import type {
  AdapterGoalSupport,
  DomainEvent,
  GoalUpdatedPayload,
  RuntimeEvent,
  ThreadActivityItem,
  ThreadHead,
  ThreadSessionState,
  ThreadSnapshot
} from "@orquester/api/agent-chat";

import { runtimeEventToActivities } from "../../ingestion/activities.ts";
import type { AppendableDomainEvent } from "../../services.ts";
import { isContinuationPrompt } from "../continuation-prompt.ts";
import type { FakeThreadStore } from "./fakes.ts";
import type { TestHost } from "./harness.ts";
import type { ScriptedCall } from "./scripted-adapter.ts";

/** Codex's capability. */
export const HOST_GOALS: AdapterGoalSupport = {
  command: "host",
  actions: ["pause", "resume", "clear"],
  continuesAcrossTurns: true
};

/** Claude's capability: `/goal` is the CLI's to parse, and its goal runs inside one turn. */
export const PROVIDER_GOALS: AdapterGoalSupport = {
  command: "provider",
  actions: ["continue", "clear"],
  continuesAcrossTurns: false
};

let eventSeq = 0;

function sink(
  host: TestHost,
  threadId: string,
  events: Array<Pick<AppendableDomainEvent, "type" | "payload">>
): Promise<void> {
  return host.orchestrator.ingestionSink(
    threadId,
    events.map(
      (event) =>
        ({
          eventId: `thread-event-${(eventSeq += 1)}`,
          threadId,
          ...event,
          occurredAt: host.clock.nowIso(),
          commandId: null,
          causationEventId: null,
          metadata: {}
        }) as AppendableDomainEvent
    )
  );
}

const pushActivities = (host: TestHost, threadId: string, activities: ThreadActivityItem[]): Promise<void> =>
  sink(host, threadId, activities.map((activity) => ({ type: "thread.activity-appended", payload: { activity } })));

/** A session state the provider reported. Nothing is settled after it. */
export const sessionSet = (host: TestHost, session: ThreadSessionState, threadId = "thread-1"): Promise<void> =>
  sink(host, threadId, [{ type: "thread.session-set", payload: { session } }]);

/**
 * Appends what the real ingestion does for the events an adapter emits: a turn's start and end and the session's own
 * state as `thread.session-set`, the rest as activity rows.
 */
export function translateTurns(host: TestHost): void {
  host.ingestion.translate = (event) => {
    const append = (body: Pick<AppendableDomainEvent, "type" | "payload">) =>
      ({
        eventId: `ingest-${event.eventId}`,
        threadId: event.threadId,
        occurredAt: event.createdAt,
        commandId: null,
        causationEventId: null,
        metadata: {},
        ...body
      }) as AppendableDomainEvent;
    const session = (status: ThreadSessionState["status"], activeTurnId: string | null = null, rest = {}) => [
      append({ type: "thread.session-set", payload: { session: { status, activeTurnId }, ...rest } })
    ];
    switch (event.type) {
      case "turn.started":
        return session("running", event.turnId ?? null);
      case "turn.completed":
        return session(event.payload.state === "interrupted" ? "stopped" : "ready", null, { turn: { turnId: event.turnId } });
      case "session.state.changed":
        return session("running");
      case "session.exited":
        return session("stopped");
      default:
        return runtimeEventToActivities(event).map((activity) => append({ type: "thread.activity-appended", payload: { activity } }));
    }
  };
}

/** The provider finished its turn: a session leaving `running` settles every unsettled turn; the child stays live. */
export async function completeTurn(host: TestHost, threadId = "thread-1"): Promise<void> {
  await sessionSet(host, { status: "ready", activeTurnId: null }, threadId);
  await host.settle();
}

/** An adapter's `thread.goal.updated`, through the real ingestion mapping. */
export function pushGoal(host: TestHost, payload: GoalUpdatedPayload, threadId = "thread-1"): Promise<void> {
  const event = {
    eventId: `goal-${(eventSeq += 1)}`,
    threadId,
    createdAt: host.clock.nowIso(),
    type: "thread.goal.updated",
    payload
  } as RuntimeEvent;
  return pushActivities(host, threadId, runtimeEventToActivities(event));
}

/** An activity row through the sink: `activity` over an info row of no turn, made now. */
export function pushActivity(
  host: TestHost,
  threadId: string,
  activity: Partial<ThreadActivityItem> & Pick<ThreadActivityItem, "id" | "activityKind">
): Promise<void> {
  const at = host.clock.nowIso();
  return pushActivities(host, threadId, [
    { kind: "activity", tone: "info", summary: activity.activityKind, payload: {}, turnId: null, createdAt: at, updatedAt: at, ...activity }
  ]);
}

/** An approval request, parked the way ingestion parks one. */
export const openApproval = (
  host: TestHost,
  requestId: string,
  threadId = "thread-1",
  extra: Record<string, unknown> = {}
): Promise<void> =>
  pushActivity(host, threadId, {
    id: `approval:${requestId}`,
    tone: "approval",
    activityKind: "approval.requested",
    summary: "Run a command?",
    payload: { requestId, requestKind: "command", ...extra }
  });

/** What an adapter's `projectHistory` makes of `snapshot`, every event stamped `createdAt`. */
export const historyEvents = (snapshot: ThreadSnapshot, createdAt: string): RuntimeEvent[] =>
  snapshot.turns.flatMap(({ id: turnId, items }) => {
    const event = (suffix: string | number, body: object) =>
      ({
        eventId: `h-${turnId}-${suffix}`,
        threadId: snapshot.threadId,
        createdAt,
        turnId,
        ...body,
        raw: { source: HISTORICAL_RAW_SOURCE, payload: null }
      }) as unknown as RuntimeEvent;
    return [
      event("start", { type: "turn.started", payload: {} }),
      ...items.map((item, index) => {
        const { role, text } = item as { role: string; text: string };
        const itemType = role === "user" ? "user_message" : "assistant_message";
        return event(index, {
          itemId: `h-${turnId}-${index}`,
          type: "item.completed",
          payload: { itemType, status: "completed", title: text, detail: text }
        });
      }),
      event("end", { type: "turn.completed", payload: { state: "completed", tokenUsage: { usageStatus: "unavailable" } } })
    ];
  });

/** The details of the default adapter's calls of one kind, in order. */
export const callsOf = (host: TestHost, kind: string): unknown[] =>
  host.adapter.calls.filter((call) => call.kind === kind).map((call) => call.detail);

/** The turns the default adapter was sent to continue what an earlier host cut. */
export const continuationSends = (host: TestHost): ScriptedCall[] =>
  host.adapter.calls.filter(
    (call) => call.kind === "sendTurn" && isContinuationPrompt((call.detail as { input?: string }).input ?? "")
  );

/** A thread's events in a host's store. */
export const logOf = ({ store }: Pick<TestHost, "store">, threadId = "thread-1"): DomainEvent[] => store.logs.get(threadId) ?? [];

/** Every activity a thread's log holds, in order. */
export const activities = (host: Pick<TestHost, "store">, threadId = "thread-1"): ThreadActivityItem[] =>
  logOf(host, threadId).flatMap((event) => (event.type === "thread.activity-appended" ? [event.payload.activity] : []));

/** A thread's persisted head. */
export function headOf(store: FakeThreadStore, threadId: string): ThreadHead {
  const head = store.heads.get(threadId);
  assert.ok(head, "the head was persisted");
  return head;
}

/** Advance native timers and the event clock to `ms` after this call. The test enables `mock.timers`. */
export function clockFrom(host: TestHost): (ms: number) => Promise<void> {
  const start = host.clock.now().getTime();
  let elapsed = 0;
  return async (ms) => {
    host.clock.set(start + ms);
    mock.timers.tick(ms - elapsed);
    elapsed = ms;
    await host.settle();
  };
}

/** Yield until `done()` holds: `consume` runs on the adapter's stream, so there is no receipt to wait on. */
export async function until(done: () => boolean): Promise<void> {
  for (let attempt = 0; attempt < 100 && !done(); attempt += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.ok(done(), "the condition never held");
}

/** Hold `startSession` open until released; `reached()` once a start waits. */
export function gateStart(host: TestHost): { release: () => void; reached: () => boolean } {
  let release: () => void = () => undefined;
  let waiting = false;
  const gate = new Promise<void>((resolve) => {
    release = () => resolve();
  });
  const start = host.adapter.startSession.bind(host.adapter);
  host.adapter.startSession = async (input) => {
    waiting = true;
    await gate;
    return start(input);
  };
  return { release, reached: () => waiting };
}
