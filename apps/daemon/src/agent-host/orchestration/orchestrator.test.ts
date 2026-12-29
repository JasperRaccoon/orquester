import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, it, mock, type TestContext } from "node:test";

import {
  ACTIVITY_RETENTION_LIMIT,
  ACTIVITY_RETENTION_SLACK,
  APPROVAL_ALREADY_ANSWERED_REASON,
  APPROVAL_ARRIVED_REASON,
  createEmptyThreadState,
  currentInteractionMode,
  decodeHistoryCursor,
  encodeHistoryCursor,
  HISTORICAL_RAW_SOURCE,
  QUESTION_ALREADY_ANSWERED_REASON,
  REDIRECT_COMPACT_REASON,
  SUBAGENT_FEEDBACK_ATTACHMENTS_REASON,
  type AttachmentRef,
  type DomainEvent,
  type RuntimeEvent,
  type ThreadActivityItem,
  type ThreadHistoryPage,
  type ThreadItem
} from "@orquester/api/agent-chat";

import type BetterSqlite3 from "better-sqlite3";
import type { SendTurnInput } from "../adapter.ts";
import { createLivenessRegistry } from "./liveness.ts";
import { createIngestion } from "../ingestion/index.ts";
import { runtimeEvent } from "../ingestion/test-harness.ts";
import type { AppendableDomainEvent } from "../services.ts";
import { isAgentChatCommandError } from "./errors.ts";
import { applyEventsChunked } from "./fold-ops.ts";
import { createThreadIndex, createUnavailableThreadIndex, type ThreadIndex } from "../index/index.ts";
import { createTestHost, createScriptedAdapter, createRecordingLogger, type TestHost } from "./testing/index.ts";

let commandSeq = 0;
const cmd = (): string => `cmd-${(commandSeq += 1)}`;

function activityEvents(host: TestHost, threadId = "thread-1"): ThreadActivityItem[] {
  return (host.store.logs.get(threadId) ?? [])
    .filter((event): event is Extract<DomainEvent, { type: "thread.activity-appended" }> =>
      event.type === "thread.activity-appended"
    )
    .map((event) => event.payload.activity);
}

function typesOf(host: TestHost, threadId = "thread-1"): string[] {
  return (host.store.logs.get(threadId) ?? []).map((event) => event.type);
}

/** Push an approval request into the thread the way ingestion would. */
async function openApproval(
  host: TestHost,
  requestId: string,
  threadId = "thread-1"
): Promise<void> {
  await host.orchestrator.ingestionSink(threadId, [
    {
      eventId: `ingest-${requestId}`,
      threadId,
      type: "thread.activity-appended",
      payload: {
        activity: {
          kind: "activity",
          id: `approval:${requestId}`,
          tone: "approval",
          activityKind: "approval.requested",
          summary: "Run a command?",
          payload: { requestId, requestKind: "command" },
          turnId: null,
          createdAt: host.clock.nowIso(),
          updatedAt: host.clock.nowIso()
        }
      },
      occurredAt: host.clock.nowIso(),
      commandId: null,
      causationEventId: null,
      metadata: {}
    }
  ]);
}

async function openQuestion(
  host: TestHost,
  requestId: string,
  options: { dismissible: boolean; turnId?: string | null },
  threadId = "thread-1"
): Promise<void> {
  await host.orchestrator.ingestionSink(threadId, [
    {
      eventId: `ingest-q-${requestId}`,
      threadId,
      type: "thread.activity-appended",
      payload: {
        activity: {
          kind: "activity",
          id: `question:${requestId}`,
          tone: "approval",
          activityKind: "user-input.requested",
          summary: "Which branch?",
          payload: {
            requestId,
            questions: [{ id: "Which branch?", header: "Branch", question: "Which branch?", options: [] }],
            ...(options.dismissible ? { responseMode: "message" } : {}),
            dismissible: options.dismissible
          },
          turnId: options.turnId ?? null,
          createdAt: host.clock.nowIso(),
          updatedAt: host.clock.nowIso()
        }
      },
      occurredAt: host.clock.nowIso(),
      commandId: null,
      causationEventId: null,
      metadata: {}
    }
  ]);
}

describe("orchestrator — commands", () => {
  it("a turn persists the user message, opens a pending turn and sends it", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const receipt = await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "hello"
    });
    await host.settle();

    assert.ok(receipt.seq > 0);
    const thread = await snapshotRead(host, threadId);
    assert.ok(thread.items.some((item) => item.kind === "message" && item.role === "user" && item.text === "hello"));
    assert.equal(thread.turns.at(-1)?.state, "running");
    assert.equal(host.adapter.lastTurn?.input, "hello");
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 1);
    await host.stop();
  });

  it("never rewrites the turn text of a slash invocation", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "/review src/index.ts"
    });
    await host.settle();
    assert.equal(host.adapter.lastTurn?.input, "/review src/index.ts");
    await host.stop();
  });

  it("rejects an unknown approval decision", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "approval", {
          commandId: cmd(),
          requestId: "r1",
          decision: "maybe"
        }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "INVALID_COMMAND"
    );
    await host.stop();
  });

  it("answers THREAD_NOT_FOUND for an unknown thread", async () => {
    const host = createTestHost();
    await assert.rejects(
      () => host.orchestrator.command("nope", "turn", { commandId: cmd(), input: "hi" }),
      (error: unknown) =>
        isAgentChatCommandError(error) && error.code === "THREAD_NOT_FOUND" && error.status === 404
    );
    await host.stop();
  });

  it("ifReady defers a steer when an approval opened before the post and accepts the same command after resolution", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    await openApproval(host, "pending", threadId);
    const message = { commandId: cmd(), input: "update from CI", ifReady: true };
    await assert.rejects(
      host.orchestrator.command(threadId, "turn", message),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "TURN_NOT_IDLE"
    );
    await adapterResolution(host, "pending", "approval", { decision: "accept", requestKind: "command" });
    await host.orchestrator.command(threadId, "turn", message);
    await host.settle();
    assert.equal(host.adapter.lastTurn?.input, message.input);
    const sent = host.store.logs.get(threadId)?.find((event) => event.commandId === message.commandId && event.type === "thread.message-sent");
    assert.ok(sent?.type === "thread.message-sent");
    assert.equal(sent.payload.turnId, host.adapter.turnIds[0]);
    await host.stop();
  });

  it("steering reuses the active turn and opens no second turn row", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "steer" });
    await host.settle();

    const starts = (host.store.logs.get(threadId) ?? []).filter(
      (event) => event.type === "thread.turn-start-requested"
    );
    assert.equal(starts.length, 1, "steering does not open a second turn");
    const sends = host.adapter.calls.filter((call) => call.kind === "sendTurn");
    assert.equal(sends.length, 2);
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 1);
    await host.stop();
  });

  it("a steer records its own interaction mode on its message: a default turn steered into plan plans", async () => {
    const host = createTestHost();
    // A real adapter answers a steer with the turn it steers; the scripted one mints a new id.
    const send = host.adapter.sendTurn.bind(host.adapter);
    let steered: string | undefined;
    host.adapter.sendTurn = async (input) => {
      const result = await send(input);
      steered ??= result.turnId;
      return { ...result, turnId: steered };
    };
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    const snapshot = async () => {
      const read = await host.orchestrator.readThread(threadId);
      assert.ok(read.kind === "snapshot");
      return read.thread;
    };
    assert.equal(currentInteractionMode(await snapshot()), "default");

    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "now plan it", interactionMode: "plan" });
    await host.settle();
    const userMessages = (host.store.logs.get(threadId) ?? [])
      .filter((event) => event.type === "thread.message-sent")
      .map((event) => event.payload as { text: string; role: string; interactionMode?: string })
      .filter((payload) => payload.role === "user");
    assert.deepEqual(
      userMessages.map((payload) => [payload.text, payload.interactionMode]),
      [
        ["first", undefined],
        ["now plan it", "plan"]
      ],
      "a new turn's mode stays on its turn-start-requested; the steer's is on its message"
    );
    const sends = host.adapter.calls.filter((call) => call.kind === "sendTurn");
    assert.equal((sends[1]?.detail as { interactionMode?: string }).interactionMode, "plan", "the adapter got the steer's mode");
    const planning = await snapshot();
    assert.equal(planning.turns.length, 1, "still the one turn");
    assert.equal(planning.turns[0]!.interactionMode, "default", "the turn itself started in default");
    assert.equal(currentInteractionMode(planning), "plan", "read as planning");

    // Steered back: the latest word wins.
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go ahead", interactionMode: "default" });
    await host.settle();
    assert.equal(currentInteractionMode(await snapshot()), "default");
    await host.stop();
  });

  it("dismiss closes a dismissible question and refuses a native one", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await openQuestion(host, "q-async", { dismissible: true });
    await openQuestion(host, "q-native", { dismissible: false });

    await host.orchestrator.command(threadId, "dismiss", {
      commandId: cmd(),
      requestId: "q-async"
    });
    await host.settle();
    const dismissal = activityEvents(host).find((row) => row.id === "async-dismiss:q-async");
    assert.ok(dismissal, "the deterministic dismissal row is appended");
    assert.equal(dismissal?.tone, "info");
    assert.equal(dismissal?.activityKind, "user-input.resolved");
    // The agent is not messaged.
    assert.equal(
      host.adapter.calls.filter((call) => call.kind === "respondToUserInput").length,
      0
    );

    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "dismiss", {
          commandId: cmd(),
          requestId: "q-native"
        }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_REJECTED"
    );
    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "dismiss", {
          commandId: cmd(),
          requestId: "q-async"
        }),
      (error: unknown) =>
        isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    await host.stop();
  });
});

describe("orchestrator — receipts", () => {
  it("replays the recorded sequence for a repeated commandId", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const commandId = cmd();
    const first = await host.orchestrator.command(threadId, "turn", {
      commandId,
      input: "hello"
    });
    await host.settle();
    const second = await host.orchestrator.command(threadId, "turn", {
      commandId,
      input: "hello"
    });
    await host.settle();
    assert.equal(second.seq, first.seq);
    assert.equal(host.adapter.calls.filter((call) => call.kind === "sendTurn").length, 1);
    await host.stop();
  });

  it("a commandId recorded against another thread is COMMAND_ID_CONFLICT", async () => {
    const host = createTestHost();
    await host.createThread({ threadId: "thread-1" });
    await host.createThread({ threadId: "thread-2" });
    const commandId = cmd();
    await host.orchestrator.command("thread-1", "turn", { commandId, input: "hello" });
    await host.settle();
    await assert.rejects(
      () => host.orchestrator.command("thread-2", "turn", { commandId, input: "hello" }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_ID_CONFLICT" &&
        error.status === 409
    );
    await host.stop();
  });

  it("a rejected commandId replays the rejection instead of retrying", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const commandId = cmd();
    await assert.rejects(
      () => host.orchestrator.command(threadId, "turn", { commandId, input: "" }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "INVALID_COMMAND"
    );
    // The retry must not turn a validation failure into a second attempt.
    await assert.rejects(
      () => host.orchestrator.command(threadId, "turn", { commandId, input: "now valid" }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "INVALID_COMMAND"
    );
    assert.equal(host.adapter.calls.filter((call) => call.kind === "sendTurn").length, 0);
    await host.stop();
  });

});

describe("orchestrator — approvals", () => {
  it("a provider rejection records an approval failure after accepting the command", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await host.settle();
    host.adapter.failNext("failApproval", new Error("request already resolved"));
    const receipt = await host.orchestrator.command(threadId, "approval", {
      commandId: cmd(), requestId: "req-1", decision: "accept"
    });
    await host.settle();
    assert.ok(receipt.seq > 0);
    const failures = activityEvents(host).filter((row) => row.activityKind === "provider.approval.respond.failed");
    assert.equal(failures.length, 1);
    assert.equal(failures[0]?.tone, "error");
    await host.stop();
  });
  it("an approval with no live session appends a failure row, not an HTTP error", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const result = await host.orchestrator.command(threadId, "approval", {
      commandId: cmd(),
      requestId: "req-x",
      decision: "accept"
    });
    await host.settle();
    assert.ok(result.seq > 0);
    const failures = activityEvents(host).filter(
      (row) => row.activityKind === "provider.approval.respond.failed"
    );
    assert.equal(failures.length, 1);
    await host.stop();
  });
});

/** The adapter's own resolution of a request, as ingestion appends it. */
async function adapterResolution(
  host: TestHost,
  requestId: string,
  kind: "approval" | "question",
  payload: Record<string, unknown>,
  threadId = "thread-1"
): Promise<void> {
  commandSeq += 1;
  const id = `adapter-resolved-${commandSeq}`;
  await host.orchestrator.ingestionSink(threadId, [
    {
      eventId: `ingest-resolved-${commandSeq}`,
      threadId,
      type: "thread.activity-appended",
      payload: {
        activity: {
          kind: "activity",
          id,
          tone: kind === "approval" ? "approval" : "info",
          activityKind: kind === "approval" ? "approval.resolved" : "user-input.resolved",
          summary: kind === "approval" ? "Approval resolved" : "User input submitted",
          payload: { requestId, ...payload },
          turnId: null,
          createdAt: host.clock.nowIso(),
          updatedAt: host.clock.nowIso()
        }
      },
      occurredAt: host.clock.nowIso(),
      commandId: null,
      causationEventId: null,
      metadata: { requestId }
    }
  ]);
}

/** The persisted resolutions of one request in log order. */
function closingRows(host: TestHost, requestId: string): ThreadActivityItem[] {
  return activityEvents(host)
    .filter(
      (row) =>
        (row.activityKind === "approval.resolved" || row.activityKind === "user-input.resolved") &&
        (row.payload as { requestId?: string }).requestId === requestId
    );
}

describe("orchestrator — a request the host closed itself keeps one closing row", () => {
  // A Stop writes its own "Request cancelled" / "Question cancelled" row and
  // hands the adapter the cancel; every adapter answers it and reports the
  // resolution — which ingestion wrote as a second row, "Approval resolved"
  // or "User input submitted", saying someone answered.
  it("a Stop's cancel is one row: the adapter's own report of it is not written", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openQuestion(host, "q-1", { dismissible: false });
    await host.settle();

    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.settle();
    // The adapter still answers the provider: the host handed it the cancel.
    assert.deepEqual(
      host.adapter.calls
        .filter((call) => call.kind === "respondToApproval" || call.kind === "respondToUserInput")
        .map((call) => call.detail),
      [
        { requestId: "req-1", decision: "cancel" },
        // The host's cancel, flagged: `{}` alone reads as a user's empty answer
        // to an adapter whose provider has a cancel of its own (Grok's).
        { requestId: "q-1", answers: {}, cancel: true }
      ]
    );
    await adapterResolution(host, "req-1", "approval", { decision: "cancel", requestKind: "command" });
    await adapterResolution(host, "q-1", "question", { answers: {} });
    await host.settle();

    assert.equal(closingRows(host, "req-1").length, 1);
    assert.equal(closingRows(host, "q-1").length, 1);
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingApprovals, false);
    await host.stop();
  });

  it("a turn end's dismissal is the question's one row: a cancellation the adapter reports later is not written", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const consumed = host.orchestrator.consume(host.adapter);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const turnId = host.orchestrator.summary(threadId)?.latestTurn?.turnId ?? null;
    assert.ok(turnId);
    await openQuestion(host, "q-stranded", { dismissible: false, turnId });
    await host.settle();
    host.adapter.emit({
      eventId: "turn-end-sweep",
      threadId,
      turnId,
      createdAt: host.clock.nowIso(),
      type: "turn.completed",
      payload: {}
    } as unknown as RuntimeEvent);
    await host.settle();

    // The provider's request died with the turn; the adapter settles it later
    // — when the server says so, or at the next Stop.
    await adapterResolution(host, "q-stranded", "question", { answers: {} });
    await host.settle();
    assert.equal(closingRows(host, "q-stranded").length, 1);
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingUserInput, false);
    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("a real answer racing the Stop keeps its row: only a cancellation repeats the host's", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-2");
    await host.settle();
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.settle();
    // The user's accept reached the provider first; its report lands after
    // the host's cancel.
    await adapterResolution(host, "req-2", "approval", {
      decision: "accept",
      requestKind: "command"
    });
    await host.settle();
    assert.deepEqual(closingRows(host, "req-2").map((row) => (row.payload as { decision?: string }).decision), ["cancel", "accept"]);
    await host.stop();
  });

  it("a new request reusing the id is not the host's closure: its own cancellation is written", async () => {
    // Request ids may be recycled (`pending.ts`): the host's closure of the
    // old one must not swallow the new one's end.
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-3");
    await host.settle();
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.settle();

    host.clock.advance(1_000);
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: "ingest-req-3-again",
        threadId,
        type: "thread.activity-appended",
        payload: {
          activity: {
            kind: "activity",
            id: "approval:req-3:again",
            tone: "approval",
            activityKind: "approval.requested",
            summary: "Run a command?",
            payload: { requestId: "req-3", requestKind: "command" },
            turnId: null,
            createdAt: host.clock.nowIso(),
            updatedAt: host.clock.nowIso()
          }
        },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
    await host.settle();
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingApprovals, true, "the new request is open");
    host.clock.advance(1_000);
    await adapterResolution(host, "req-3", "approval", { decision: "cancel", requestKind: "command" });
    await host.settle();
    assert.equal(closingRows(host, "req-3").length, 2, "the host's closure of the old one, and the new one's own");
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingApprovals, false);
    await host.stop();
  });
});

/** Advance the event clock and native timers by the same elapsed duration. */
function stepper(host: TestHost): (ms: number) => Promise<void> {
  return async (ms: number): Promise<void> => {
    host.clock.advance(ms);
    mock.timers.tick(ms);
    await host.settle();
  };
}

/**
 * The adapter's stream as the host consumes it, and a way to emit onto it
 * and wait until the host has HANDLED what was emitted: the consume loop
 * pulls an event only once the one before is fully handled, and `settle()`
 * does not wait for that loop.
 */
function consumed(host: TestHost, threadId: string) {
  const handled: RuntimeEvent[] = [];
  const source = host.adapter.events;
  const events: AsyncIterable<RuntimeEvent> = {
    async *[Symbol.asyncIterator]() {
      for await (const event of source) {
        yield event;
        handled.push(event);
      }
    }
  };
  const loop = host.orchestrator.consume({ ...host.adapter, events });
  let emitted = 0;
  const emit = async (type: RuntimeEvent["type"], extra: Record<string, unknown> = {}): Promise<void> => {
    emitted += 1;
    host.adapter.emit({
      eventId: `consumed-${emitted}`,
      threadId,
      createdAt: host.clock.nowIso(),
      type,
      payload: {},
      ...extra
    } as RuntimeEvent);
    // Handled once the loop asks for the next: emit one more, never waited on.
    for (let turn = 0; turn < 10_000 && handled.length < emitted - 1; turn += 1) {
      await new Promise((resolve) => setImmediate(resolve));
    }
  };
  /** Every emitted event handled — without `settle()`, so an effect may wait on it. */
  const caughtUp = async (): Promise<void> => {
    for (let turn = 0; turn < 10_000 && handled.length < emitted; turn += 1) {
      await new Promise((resolve) => setImmediate(resolve));
    }
    assert.equal(handled.length, emitted, "the host handled every event emitted");
  };
  const handledAll = async (): Promise<void> => {
    await caughtUp();
    await host.settle();
  };
  return { emit, caughtUp, handledAll, loop };
}

describe("orchestrator — a card waiting on the user is never a stall", () => {
  beforeEach(() => mock.timers.enable({ apis: ["setTimeout"] }));
  afterEach(() => mock.timers.reset());
  const cancelRows = (host: TestHost): ThreadActivityItem[] =>
    activityEvents(host).filter((row) => row.activityKind === "runtime.error");

  it("a question an earlier turn raised keeps a turn the provider started from being cancelled; closed, a quiet turn is", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const { emit, handledAll, loop } = consumed(host, threadId);
    const advance = stepper(host);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const first = host.adapter.turnIds[0]!;

    await emit("turn.started", { turnId: first });
    // A question whose asker outlives the turn — a subagent's own, or one the
    // CLI's waiting prompt asked — rides no turn, so its turn's end cannot
    // sweep it. Its row, as ingestion writes it; its runtime event, as the
    // watchdog sees it.
    await openQuestion(host, "q-late", { dismissible: false, turnId: null });
    await emit("user-input.requested", { requestId: "q-late", payload: { questions: [], dismissible: false } });
    await emit("turn.completed", { turnId: first, payload: { state: "completed" } });
    await handledAll();
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingUserInput, true, "the card outlives its turn");

    // The provider starts a turn of its own (a wake), which then goes quiet.
    await emit("turn.started", { turnId: "turn-wake" });
    await emit("content.delta", { turnId: "turn-wake", payload: { streamKind: "assistant_text", delta: "…" } });
    await handledAll();
    await advance(10 * 60_000);
    await advance(10 * 60_000);
    assert.equal(
      host.adapter.calls.filter((call) => call.kind === "interruptTurn").length,
      0,
      "a card waiting on the user is never a stall"
    );
    assert.deepEqual(cancelRows(host), []);
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingUserInput, true, "the card is still the user's");

    // Answered, and the turn stays quiet: now it is a stall.
    await host.orchestrator.command(threadId, "answer", {
      commandId: cmd(),
      requestId: "q-late",
      answers: { "Which branch?": "main" }
    });
    await adapterResolution(host, "q-late", "question", { answers: { "Which branch?": "main" } });
    await emit("user-input.resolved", { requestId: "q-late", payload: { answers: { "Which branch?": "main" } } });
    await handledAll();
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingUserInput, false);
    await advance(10 * 60_000);
    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "interruptTurn").map((call) => call.detail),
      ["turn-wake"]
    );
    assert.equal(cancelRows(host).length, 1);
    host.adapter.close();
    await loop;
    await host.stop();
  });
});

describe("orchestrator — a quiet shell is live until its work ends, never swept by a turn", () => {
  const liveness = (host: TestHost, threadId: string) =>
    host.orchestrator.summary(threadId)?.backgroundLiveness ?? null;
  const shell = { payload: { taskId: "sh-1", taskType: "shell", description: "npm run dev" } };

  it("a shell silent through a wake, through the user's own turn and for an hour still runs", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const { emit, handledAll, loop } = consumed(host, threadId);
    await emit("task.started", shell);
    await handledAll();
    assert.equal(liveness(host, threadId), "monitoring");

    // A wake: the provider starts a turn nobody sent; the server says nothing.
    host.clock.advance(60_000);
    await emit("turn.started", { turnId: "turn-wake" });
    host.clock.advance(5_000);
    await emit("turn.completed", { turnId: "turn-wake", payload: { state: "completed" } });
    await handledAll();
    assert.equal(liveness(host, threadId), "monitoring", "a wake's end sweeps nothing");

    // The user's own turn, with the shell silent through it (the 2026-10-23
    // incident's test suite, its output in a file).
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "status?" });
    await host.settle();
    const first = host.adapter.turnIds[0]!;
    await emit("turn.started", { turnId: first });
    host.clock.advance(1_000);
    await emit("turn.completed", { turnId: first, payload: { state: "completed" } });
    await handledAll();
    assert.equal(liveness(host, threadId), "monitoring", "silence through a turn is not an end");
    host.clock.advance(60 * 60_000);
    assert.equal(liveness(host, threadId), "monitoring", "nor an hour of it");
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), [threadId], "a deploy's drain keeps waiting");

    // Its own end does end it.
    await emit("task.completed", { payload: { taskId: "sh-1", taskType: "shell", status: "completed" } });
    await handledAll();
    assert.equal(liveness(host, threadId), null);
    host.adapter.close();
    await loop;
    await host.stop();
  });

  it("an adapter that reports the shell's process gone ends it at once", async () => {
    const host = createTestHost();
    let running = true;
    host.adapter.backgroundTaskLive = () => running;
    const threadId = await host.createThread();
    const { emit, handledAll, loop } = consumed(host, threadId);
    await emit("task.started", shell);
    await handledAll();
    assert.equal(liveness(host, threadId), "monitoring");
    running = false;
    assert.equal(liveness(host, threadId), null);
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), []);
    host.adapter.close();
    await loop;
    await host.stop();
  });
});

describe("orchestrator — interrupt", () => {
  it("ends the thread's session-tool calls before the adapter is interrupted", async () => {
    const order: string[] = [];
    const host = createTestHost({ onTurnInterrupt: (threadId) => order.push(`tools:${threadId}`) });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await host.orchestrator.command(threadId, "interrupt", {
      commandId: cmd(),
      turnId: host.adapter.turnIds[0]
    });
    await host.settle();
    const interrupt = host.adapter.calls.findIndex((call) => call.kind === "interruptTurn");
    assert.ok(interrupt >= 0);
    assert.deepEqual(order, [`tools:${threadId}`]);
    await host.stop();
  });

  it("marks the timeline when the delegate stop cascade interrupts (a cause), and only then; a malformed cause is dropped", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const cause = { kind: "parent-stopped", parentSessionId: "parent-1", parentTitle: "Plan the release", action: "interrupted" };
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd(), turnId: host.adapter.turnIds[0], cause });
    await host.settle();
    assert.ok(host.adapter.calls.some((call) => call.kind === "interruptTurn"), "it still interrupts");
    const marks = activityEvents(host, threadId).filter((row) => row.activityKind === "session.stop-cascaded");
    assert.equal(marks.length, 1);
    assert.equal(marks[0]!.summary, "Stopped because “Plan the release” was interrupted");
    assert.deepEqual(marks[0]!.payload, cause);
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd(), cause: { kind: "parent-stopped", action: "nuked" } });
    await host.settle();
    assert.equal(activityEvents(host, threadId).filter((row) => row.activityKind === "session.stop-cascaded").length, 1, "no cause, no mark");
    await host.stop();
  });

  it("settles every pending request as cancel BEFORE interrupting", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openQuestion(host, "q-1", { dismissible: false });
    await host.settle();

    await host.orchestrator.command(threadId, "interrupt", {
      commandId: cmd(),
      turnId: host.adapter.turnIds[0]
    });
    await host.settle();

    const order = host.adapter.calls.map((call) => call.kind);
    const cancelIndex = order.indexOf("respondToApproval");
    const answerIndex = order.indexOf("respondToUserInput");
    const interruptIndex = order.indexOf("interruptTurn");
    assert.ok(cancelIndex >= 0 && answerIndex >= 0 && interruptIndex >= 0);
    assert.ok(cancelIndex < interruptIndex, "approval cancelled before the interrupt");
    assert.ok(answerIndex < interruptIndex, "question cancelled before the interrupt");
    const cancelCall = host.adapter.calls[cancelIndex];
    assert.deepEqual(cancelCall?.detail, { requestId: "req-1", decision: "cancel" });
    // …and the resolutions are on the wire as resolved rows.
    const resolved = activityEvents(host).filter((row) =>
      row.activityKind === "approval.resolved" || row.activityKind === "user-input.resolved"
    );
    assert.equal(resolved.length, 2);
    await host.stop();
  });

  it("is valid with no running turn and stops background work", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, "settled-before-stop", "thread.session-set", {
        session: { status: "ready", activeTurnId: null }
      })
    ]);
    assert.equal(host.orchestrator.summary(threadId)?.latestTurn?.state, "completed");
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.settle();
    const interrupt = host.adapter.calls.find((call) => call.kind === "interruptTurn");
    assert.ok(interrupt);
    assert.equal(interrupt?.detail, null, "no turnId is sent when the session is not running");
    await host.stop();
  });

  it("drops a stale interrupt so it cannot kill the next turn", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "one" });
    await host.settle();
    // The client is still looking at the previous turn.
    await host.orchestrator.command(threadId, "interrupt", {
      commandId: cmd(),
      turnId: "turn-0"
    });
    await host.settle();
    assert.equal(
      host.adapter.calls.filter((call) => call.kind === "interruptTurn").length,
      0,
      "a Stop aimed at a settled turn is a no-op"
    );
    // The current turn is still live and interruptible.
    await host.orchestrator.command(threadId, "interrupt", {
      commandId: cmd(),
      turnId: "turn-1"
    });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "interruptTurn").length, 1);
    await host.stop();
  });

  it("appends provider.turn.interrupt.failed when no session is bound", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const result = await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.settle();
    assert.ok(result.seq > 0, "the command still answers with a sequence");
    const failures = activityEvents(host).filter(
      (row) => row.activityKind === "provider.turn.interrupt.failed"
    );
    assert.equal(failures.length, 1);
    await host.stop();
  });

  it("writes no failure for Orquester's own interrupt when no session is bound", async () => {
    // The busy account switch's second interrupt lands after the first one ended the session:
    // with nothing left to stop, it did its job and the timeline shows no error.
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd(), cascade: false });
    await host.settle();
    assert.ok(!activityEvents(host).some((row) => row.activityKind === "provider.turn.interrupt.failed"));
    await host.stop();
  });
});

describe("orchestrator — compaction", () => {
  it("refuses compaction while a turn is running", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();

    // A turn is running: /compact refuses.
    await assert.rejects(
      () => host.orchestrator.command(threadId, "compact", { commandId: cmd() }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMPACTION_UNAVAILABLE" &&
        error.status === 409
    );
    await host.stop();
  });

  it("a /turn during compaction is queued and replayed in order, reusing its message id", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    // Give the thread a conversation so compaction is allowed.
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    // Settle the turn so /compact is allowed.
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: "settle",
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "ready", activeTurnId: null } },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);

    // Hold the compaction open so the next /turn genuinely lands during it.
    let releaseCompact: () => void = () => undefined;
    const compactGate = new Promise<void>((resolve) => {
      releaseCompact = () => resolve();
    });
    const originalCompact = host.adapter.compact.bind(host.adapter);
    host.adapter.compact = async (id: string) => {
      await compactGate;
      return originalCompact(id);
    };

    await host.orchestrator.command(threadId, "compact", { commandId: cmd() });
    // The compact effect is now parked inside the adapter call.
    await new Promise((resolve) => setImmediate(resolve));
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "queued" });
    await new Promise((resolve) => setImmediate(resolve));

    const sendsBefore = host.adapter.calls.filter((call) => call.kind === "sendTurn").length;
    assert.equal(sendsBefore, 1, "the queued turn has not been sent yet");

    releaseCompact();
    await host.settle();

    const sendsAfter = host.adapter.calls.filter((call) => call.kind === "sendTurn");
    assert.equal(sendsAfter.length, 2);
    assert.equal((sendsAfter[1]?.detail as { input: string }).input, "queued");
    // One user bubble per message, not two.
    const messages = (host.store.logs.get(threadId) ?? []).filter(
      (event) => event.type === "thread.message-sent"
    );
    assert.equal(messages.length, 3); // first, /compact, queued
    await host.stop();
  });

  it("a failed compaction rejects queued messages without sending them", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: "settle",
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "ready", activeTurnId: null } },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);

    let releaseCompact: () => void = () => undefined;
    const compactGate = new Promise<void>((resolve) => {
      releaseCompact = () => resolve();
    });
    host.adapter.compact = async () => {
      await compactGate;
      throw new Error("compaction blew up");
    };

    await host.orchestrator.command(threadId, "compact", { commandId: cmd() });
    await new Promise((resolve) => setImmediate(resolve));
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "queued" });
    await new Promise((resolve) => setImmediate(resolve));
    releaseCompact();
    await host.settle();

    const rows = activityEvents(host);
    const failures = rows.filter((row) => row.activityKind === "provider.turn.start.failed");
    assert.equal(failures.length, 2, "both compaction and queued message have a visible failure");
    assert.equal(host.adapter.lastTurn?.input, "first", "the queued input was never sent");
    await host.stop();
  });

  for (const stop of ["interrupt", "session/stop"] as const) {
    it(`${stop} during a compaction reaches the provider at once and cancels the queued message`, async () => {
      const host = createTestHost();
      const threadId = await host.createThread();
      await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
      await host.settle();
      await host.orchestrator.ingestionSink(threadId, [
        {
          eventId: "settle",
          threadId,
          type: "thread.session-set",
          payload: { session: { status: "ready", activeTurnId: null } },
          occurredAt: host.clock.nowIso(),
          commandId: null,
          causationEventId: null,
          metadata: {}
        }
      ]);
      // The compaction ends only when the provider is stopped, as an error.
      let asked: () => void = () => undefined;
      const compacting = new Promise<void>((resolve) => (asked = resolve));
      let end: (error: Error) => void = () => undefined;
      host.adapter.compact = () => {
        asked();
        return new Promise<void>((_, reject) => (end = reject));
      };
      const reached = stop === "interrupt" ? "interruptTurn" : "stopSession";
      const original = host.adapter[reached].bind(host.adapter);
      host.adapter[reached] = async (id: string) => {
        await original(id);
        end(new Error("aborted"));
      };

      await host.orchestrator.command(threadId, "compact", { commandId: cmd() });
      await compacting;
      await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "before the stop" });
      await host.orchestrator.command(threadId, stop, { commandId: cmd() });
      await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "after the stop" });
      await host.settle();

      const failures = activityEvents(host).filter((row) => row.activityKind === "provider.turn.start.failed");
      assert.deepEqual(
        failures.map((row) => (row.payload as { detail?: unknown }).detail),
        ["Context compaction was interrupted. Send this message again to continue."]
      );
      const sends = host.adapter.calls.filter((call) => call.kind === "sendTurn");
      assert.deepEqual(
        sends.map((call) => (call.detail as { input: string }).input),
        ["first", "after the stop"]
      );
      await host.stop();
    });
  }

  it("a stop that comes before the compaction's turn has opened interrupts that turn", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: "settle",
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "ready", activeTurnId: null } },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
    let asked: () => void = () => undefined;
    const compacting = new Promise<void>((resolve) => (asked = resolve));
    let open: () => void = () => undefined;
    const opened = new Promise<void>((resolve) => (open = resolve));
    // Answers as its turn begins, the way a slash command does.
    host.adapter.compact = async (id: string) => {
      asked();
      await opened;
      await host.adapter.sendTurn({ threadId: id, input: "/compact", attachments: [], interactionMode: "default" });
    };
    const interruptTurn = host.adapter.interruptTurn.bind(host.adapter);
    host.adapter.interruptTurn = async (id: string, turnId?: string) => {
      await interruptTurn(id, turnId);
      open();
    };

    await host.orchestrator.command(threadId, "compact", { commandId: cmd() });
    await compacting;
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    await host.settle();

    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "interruptTurn").map((call) => call.detail),
      [null, "turn-2"]
    );
    await host.stop();
  });

  it("a stop that comes before the provider was asked to compact leaves it unasked", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
    await host.settle();
    await host.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    await host.settle();
    let starting: () => void = () => undefined;
    const started = new Promise<void>((resolve) => (starting = resolve));
    let release: () => void = () => undefined;
    const startGate = new Promise<void>((resolve) => (release = resolve));
    const startSession = host.adapter.startSession.bind(host.adapter);
    host.adapter.startSession = async (input) => {
      starting();
      await startGate;
      return startSession(input);
    };

    await host.orchestrator.command(threadId, "compact", { commandId: cmd() });
    await started;
    await host.orchestrator.command(threadId, "interrupt", { commandId: cmd() });
    release();
    await host.settle();

    assert.equal(host.adapter.calls.some((call) => call.kind === "compact"), false);
    assert.equal(host.adapter.calls.filter((call) => call.kind === "interruptTurn").length, 1);
    assert.equal((await snapshotRead(host, threadId)).head.session.status, "ready", "not left starting");
    await host.stop();
  });

  it("a /turn that is exactly /compact takes the host-native path", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hello" });
    await host.settle();
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: "settle",
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "ready", activeTurnId: null } },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: " /Compact " });
    await host.settle();

    assert.equal(host.adapter.calls.filter((call) => call.kind === "compact").length, 1);
    const messages = (host.store.logs.get(threadId) ?? []).filter(
      (event): event is Extract<DomainEvent, { type: "thread.message-sent" }> =>
        event.type === "thread.message-sent"
    );
    // Persisted verbatim, never as a turn.
    assert.equal(messages.at(-1)?.payload.text, "/Compact");
    assert.equal(host.adapter.calls.filter((call) => call.kind === "sendTurn").length, 1);
    await host.stop();
  });

  it("refuses compaction on an empty conversation", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await assert.rejects(
      () => host.orchestrator.command(threadId, "compact", { commandId: cmd() }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_REJECTED"
    );
    await host.stop();
  });
});

describe("orchestrator — session restart policy", () => {
  it("a runtime-mode change at an idle point restarts the session carrying the cursor", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, "turn-end", "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();

    await host.orchestrator.command(threadId, "mode", {
      commandId: cmd(),
      runtimeMode: "full-access"
    });
    await host.settle();

    const starts = host.adapter.calls.filter((call) => call.kind === "startSession");
    assert.equal(starts.length, 2);
    assert.equal(host.adapter.lastStart?.runtimeMode, "full-access");
    assert.deepEqual(host.adapter.lastStart?.resumeCursor, { cursor: "turn-1" });
    await host.stop();
  });

  it("under a running turn, a model change waits for the idle point and a permission change is refused", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();

    await host.orchestrator.command(threadId, "mode", { commandId: cmd(), modelSelection: { model: "next-model" } });
    await host.settle();
    await assert.rejects(
      () => host.orchestrator.command(threadId, "mode", { commandId: cmd(), runtimeMode: "full-access" }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 1, "the running turn lives on");

    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, "turn-end", "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "next" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 2, "the next idle send applies it");
    assert.equal(host.adapter.lastStart?.modelSelection.model, "next-model");
    await host.stop();
  });

  it("a session-tool list the session cannot take in-session never restarts it under a running turn (a steer)", async () => {
    let stale = false;
    const host = createTestHost({ sessionToolsStale: () => stale });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    assert.notEqual(host.orchestrator.threadContext(threadId)?.session?.activeTurnId ?? null, null, "the turn runs");
    // The daemon pushed a new tool list while the turn runs: a steer must not kill the turn.
    stale = true;
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "steer" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 1, "a steer never restarts the session");
    stale = false;
    await host.stop();
  });

  it("…and restarts it, carrying the cursor, at the next idle point (the next turn's send)", async () => {
    let stale = false;
    const host = createTestHost({ sessionToolsStale: () => stale });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    // The provider finished: ingestion settles the session (`thread.session-set`, as identity.test does).
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: `turn-end-${threadId}`,
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "ready", activeTurnId: null } },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
    await host.settle();
    assert.equal(host.orchestrator.threadContext(threadId)?.session?.activeTurnId ?? null, null, "idle");
    stale = true;
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "continue" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 2);
    assert.deepEqual(host.adapter.lastStart?.resumeCursor, { cursor: "turn-1" });
    stale = false;
    await host.stop();
  });

  it("an autocompact limit set on a live chat reaches it at its next idle send, cursor carried", async () => {
    let limits: Record<string, number> = {};
    const host = createTestHost({ autoCompactLimits: async () => limits });
    const threadId = await host.createThread();
    const starts = () => host.adapter.calls.filter((call) => call.kind === "startSession").length;
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    assert.equal(host.adapter.lastStart?.autoCompactLimits, undefined);
    const model = host.adapter.lastStart!.modelSelection.model;

    limits = { [model]: 800_000 };
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "steer" });
    await host.settle();
    assert.equal(starts(), 1, "a running turn is left alone");

    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, "turn-end", "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "next" });
    await host.settle();
    assert.equal(starts(), 2);
    assert.deepEqual(host.adapter.lastStart?.autoCompactLimits, { [model]: 800_000 });
    assert.ok(host.adapter.lastStart?.resumeCursor, "the conversation goes on");
    await host.stop();
  });

  it("…but not while the turn's background subagents still run: a restart would kill them", async () => {
    let stale = false;
    const host = createTestHost({ sessionToolsStale: () => stale });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const consumed = host.orchestrator.consume(host.adapter);
    const base = { threadId, createdAt: host.clock.nowIso() };
    host.adapter.emit({
      ...base,
      eventId: "bg-1",
      type: "task.started",
      payload: { taskId: "t1", taskType: "subagent" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, `turn-end-${threadId}`, "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();
    assert.equal(host.orchestrator.threadContext(threadId)?.session?.activeTurnId ?? null, null, "the turn is over");
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), [threadId], "its subagent still runs");

    stale = true;
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "while they work" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 1, "the live session takes the message");

    host.adapter.emit({
      ...base,
      eventId: "bg-2",
      type: "task.completed",
      payload: { taskId: "t1", taskType: "subagent", status: "completed" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, `turn-end-2-${threadId}`, "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "now" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 2, "restarted once nothing runs");
    stale = false;
    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("a session that asks for a fresh process gets it at the next idle send, cursor carried — never under a steer", async () => {
    let wanted = false;
    const host = createTestHost();
    host.adapter.wantsSessionRestart = () => wanted;
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    // E.g. a per-task Stop reached a Claude subagent while the turn runs: a steer must not kill the turn.
    wanted = true;
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "steer" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 1, "a steer never restarts the session");

    await host.orchestrator.ingestionSink(threadId, [
      sinkEvent(host, threadId, `turn-end-${threadId}`, "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "resume them" });
    await host.settle();
    const kinds = host.adapter.calls.map((call) => call.kind);
    assert.equal(kinds.filter((kind) => kind === "startSession").length, 2, "restarted once idle");
    assert.equal(kinds.lastIndexOf("startSession") < kinds.lastIndexOf("sendTurn"), true, "before the turn is delivered");
    assert.deepEqual(host.adapter.lastStart?.resumeCursor, { cursor: "turn-2" }, "the cursor the steer left");
    wanted = false;
    await host.stop();
  });

  it("a mode change on a thread with no session starts nothing", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "mode", {
      commandId: cmd(),
      runtimeMode: "auto"
    });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "startSession").length, 0);
    await host.stop();
  });

  it("lazy recovery: a turn after the session died starts a fresh one from the cursor", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "one" });
    await host.settle();
    // The child dies: the adapter forgets the session.
    await host.adapter.stopSession(threadId);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "two" });
    await host.settle();
    const starts = host.adapter.calls.filter((call) => call.kind === "startSession");
    assert.equal(starts.length, 2);
    assert.deepEqual(host.adapter.lastStart?.resumeCursor, { cursor: "turn-1" });
    await host.stop();
  });

  it("refuses to start a CLI below the minimum version", async () => {
    const opencode = createScriptedAdapter({ id: "opencode" });
    const host = createTestHost({ adapters: { opencode } });
    host.snapshots.set({
      id: "opencode",
      refIds: ["opencode"],
      installed: true,
      version: "1.14.0",
      status: "ready",
      auth: { status: "authenticated" },
      checkedAt: host.clock.nowIso(),
      models: [],
      slashCommands: [],
      skills: [],
      capabilities: opencode.capabilities
    });
    const threadId = await host.createThread({ refId: "opencode" });
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    assert.equal(opencode.calls.filter((call) => call.kind === "startSession").length, 0);
    const rows = activityEvents(host);
    const failure = rows.find((row) => row.activityKind === "provider.turn.start.failed");
    assert.ok(failure);
    await host.stop();
  });
});

/** An event as ingestion hands it to the sink. */
function sinkEvent<TType extends AppendableDomainEvent["type"]>(
  host: TestHost,
  threadId: string,
  eventId: string,
  type: TType,
  payload: Extract<AppendableDomainEvent, { type: TType }>["payload"]
): AppendableDomainEvent {
  return {
    eventId,
    threadId,
    type,
    payload,
    occurredAt: host.clock.nowIso(),
    commandId: null,
    causationEventId: null,
    metadata: {}
  } as AppendableDomainEvent;
}

/**
 * One turn, seeded the way a real thread gets it: the user's message
 * and the `/turn` command's pending row, the provider's id adopted by a
 * `running` session, the turn settled by `ready` — each through the sink, in
 * that order. `settle: false` leaves it running; `checkpointTurnCount` adds
 * its completion checkpoint at that count.
 */
async function seedTurn(
  host: TestHost,
  turnId: string,
  options: { checkpointTurnCount?: number; settle?: boolean; threadId?: string } = {}
): Promise<void> {
  const threadId = options.threadId ?? "thread-1";
  const messageId = `user:${turnId}`;
  const events: AppendableDomainEvent[] = [
    sinkEvent(host, threadId, `${turnId}:message`, "thread.message-sent", {
      messageId,
      role: "user",
      text: `prompt for ${turnId}`,
      streaming: false,
      turnId: null
    }),
    sinkEvent(host, threadId, `${turnId}:start`, "thread.turn-start-requested", {
      turnId: null,
      messageId,
      interactionMode: "default"
    }),
    sinkEvent(host, threadId, `${turnId}:running`, "thread.session-set", {
      session: { status: "running", activeTurnId: turnId }
    })
  ];
  if (options.settle !== false) {
    events.push(
      sinkEvent(host, threadId, `${turnId}:ready`, "thread.session-set", {
        session: { status: "ready", activeTurnId: null }
      })
    );
  }
  if (options.checkpointTurnCount !== undefined) {
    events.push(
      sinkEvent(host, threadId, `${turnId}:checkpoint`, "thread.turn-diff-completed", {
        turnCount: options.checkpointTurnCount,
        turnId,
        ref: `refs/orquester/checkpoints/x/turn/${options.checkpointTurnCount}`,
        status: "ready",
        files: [],
        assistantMessageId: null,
        completedAt: host.clock.nowIso()
      })
    );
  }
  for (const event of events) {
    await host.orchestrator.ingestionSink(threadId, [event]);
  }
}

function rollbackDetails(host: TestHost): unknown[] {
  return host.adapter.calls
    .filter((call) => call.kind === "rollbackThread")
    .map((call) => call.detail);
}

/** The `turnCount` of every `thread.reverted` in the log, in order. */
function revertedTargets(host: TestHost, threadId = "thread-1"): number[] {
  return (host.store.logs.get(threadId) ?? []).flatMap((event) =>
    event.type === "thread.reverted" ? [event.payload.turnCount] : []
  );
}

/** The counts of the completion checkpoints the log recorded for one turn. */
function capturedCounts(host: TestHost, turnId: string, threadId = "thread-1"): number[] {
  return (host.store.logs.get(threadId) ?? []).flatMap((event) =>
    event.type === "thread.turn-diff-completed" && event.payload.turnId === turnId
      ? [event.payload.turnCount]
      : []
  );
}

async function headTurnCount(host: TestHost, threadId = "thread-1"): Promise<number | null> {
  const read = await host.orchestrator.readThread(threadId);
  return read.kind === "snapshot" ? read.thread.head.turnCount : null;
}

/**
 * Yield to the event loop until `done()` holds: `consume` runs on the
 * adapter's stream, so there is no receipt to wait on. Bounded, and never a
 * timed sleep.
 */
async function until(done: () => boolean): Promise<void> {
  for (let attempt = 0; attempt < 100 && !done(); attempt += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.ok(done(), "the runtime event was never consumed");
}

function turnBoundary(
  host: TestHost,
  type: "turn.started" | "turn.completed",
  turnId: string,
  threadId = "thread-1"
): RuntimeEvent {
  return {
    eventId: `${type}:${turnId}`,
    threadId,
    createdAt: host.clock.nowIso(),
    type,
    turnId,
    payload: type === "turn.completed" ? { state: "completed" } : {}
  } as unknown as RuntimeEvent;
}

describe("orchestrator — revert", () => {
  it("resumes a stopped conversation from its binding before the first rewind after a restart", async () => {
    const first = createTestHost({ adapters: { codex: createScriptedAdapter({ id: "codex" }) } });
    const threadId = await first.createThread();
    await first.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "one" });
    await first.settle();
    await first.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    await first.settle();
    await first.stop();

    const codex = createScriptedAdapter({ id: "codex" });
    const host = createTestHost({ store: first.store, adapters: { codex } });
    const rollback = codex.rollbackThread.bind(codex);
    codex.rollbackThread = async (...args) => {
      if (!codex.hasSession(threadId)) throw new Error("no live session");
      return rollback(...args);
    };
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 0 });
    await host.settle();
    assert.deepEqual(revertedTargets(host), [0]);
    assert.deepEqual(codex.lastStart?.resumeCursor, { cursor: "turn-1" });
    assert.equal(codex.lastStart?.requireResume, true);
    assert.equal(codex.lastTurn, null, "a rewind never sends a prompt");
    await host.stop();
  });

  it("keeps the fork's cursor when the session exits and the host restarts after rewinding", async () => {
    const host = createTestHost();
    Object.assign(host.ingestion, createIngestion({
      sink: host.orchestrator.ingestionSink,
      threadContext: (id) => host.orchestrator.threadContext(id),
      liveness: createLivenessRegistry({ clock: host.clock }),
      clock: host.clock
    }));
    const threadId = await host.createThread({ resume: { home: "account", conversationId: "source" } });
    await host.settle();
    await host.ingestion.ingest(runtimeEvent("session.started", { resume: { threadId, resume: "source" } }, { threadId }));
    await host.settle();
    await seedTurn(host, "p-1");
    await seedTurn(host, "p-2");
    const resumeCursor = { threadId, resume: "fork" };
    host.adapter.rollbackThread = async () => ({ ...host.adapter.listSessions()[0]!, resumeCursor });
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 1 });
    await host.settle();
    assert.deepEqual(revertedTargets(host), [1]);
    await host.ingestion.ingest(runtimeEvent("session.exited", { exitKind: "graceful", recoverable: true }, { threadId }));
    await host.settle();
    assert.deepEqual((await snapshotRead(host)).head.session.resumeCursor, resumeCursor);
    await host.stop();

    const next = createTestHost({ store: host.store });
    await next.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "continue" });
    await next.settle();
    assert.deepEqual(next.adapter.lastStart?.resumeCursor, resumeCursor);
    await next.stop();
  });

  it("can resume a stopped chat directly at the cut without opening the old conversation", async () => {
    const host = createTestHost();
    const threadId = await host.createThread({ resume: { home: "account", conversationId: "source" } });
    await host.settle();
    await seedTurn(host, "p-1");
    await seedTurn(host, "p-2");
    await host.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    await host.settle();
    const starts = host.adapter.calls.length;
    const resumeCursor = { threadId, resume: "cut" };
    host.adapter.startRewoundSession = (input, target) => {
      assert.equal(target.firstRemovedTurnId, "p-2");
      assert.equal((input.resumeCursor as { resume: string }).resume, "source");
      return host.adapter.startSession({ ...input, resumeCursor });
    };
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 1 });
    await host.settle();
    assert.deepEqual(revertedTargets(host), [1]);
    assert.deepEqual(host.adapter.lastStart?.resumeCursor, resumeCursor);
    const operations = host.adapter.calls.slice(starts).map((call) => call.kind);
    assert.equal(operations.filter((kind) => kind === "startSession").length, 1);
    assert.ok(!operations.includes("rollbackThread"));
    await host.stop();
  });

  it("refuses a revert target above the started turns even when checkpoint counts are higher", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await seedTurn(host, "p-1");
    // A checkpoint numbered far above the turn count must not widen what a
    // rewind may target: the checkpoint list is no longer the counter.
    await seedTurn(host, "p-2", { checkpointTurnCount: 5 });

    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 3 }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_REJECTED"
    );
    await host.settle();
    assert.deepEqual(rollbackDetails(host), []);
    assert.deepEqual(host.checkpoints.pruned, []);
    assert.deepEqual(revertedTargets(host), []);
    await host.stop();
  });

  it("refuses while a turn is running", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await seedTurn(host, "p-1");
    await seedTurn(host, "p-2", { settle: false });

    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 1 }),
      (error: unknown) =>
        isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    await host.settle();
    assert.deepEqual(rollbackDetails(host), []);
    await host.stop();
  });

  it("checks rollback support before touching disk, and lands the failure as a row", async () => {
    const grok = createScriptedAdapter({ id: "grok" });
    const host = createTestHost({ adapters: { grok } });
    const threadId = await host.createThread({ refId: "grok" });
    await seedTurn(host, "p-1", { checkpointTurnCount: 1 });
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 0 });
    await host.settle();

    assert.equal(grok.calls.filter((call) => call.kind === "rollbackThread").length, 0);
    assert.equal(host.checkpoints.pruned.length, 0, "nothing on disk was touched");
    const failure = activityEvents(host).find(
      (row) => row.activityKind === "checkpoint.revert.failed"
    );
    assert.ok(failure);
    assert.equal(failure?.tone, "error");
    assert.deepEqual(revertedTargets(host), [], "a refused rewind records no revert");
    await host.stop();
  });

  it("rewinds a thread with ZERO checkpoints, naming the cut to the adapter by turn id", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    // A non-git project: three turns, not one checkpoint.
    for (const turnId of ["p-1", "p-2", "p-3"]) {
      await seedTurn(host, turnId);
    }

    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 1 });
    await host.settle();

    assert.deepEqual(rollbackDetails(host), [
      {
        numTurns: 2,
        target: {
          firstRemovedTurnId: "p-2",
          droppedTurnIds: ["p-2", "p-3"],
          retainedTurnIds: ["p-1"]
        }
      }
    ]);
    assert.deepEqual(host.checkpoints.pruned, [
      { threadId, targetTurnCount: 1, droppedTurnCounts: [] }
    ]);
    assert.deepEqual(revertedTargets(host), [1]);
    assert.equal(
      activityEvents(host).filter((row) => row.activityKind === "checkpoint.revert.failed")
        .length,
      0
    );
    await host.stop();
  });

  it("prunes the dropped turns' own checkpoints, even where their counts are dense", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    // A resumed thread checkpointed before the counts followed the turns: only
    // its 3rd and 4th turns were captured, as turn/1 and turn/2. The old
    // counter called this thread two turns long and refused this very rewind.
    await seedTurn(host, "p-1");
    await seedTurn(host, "p-2");
    await seedTurn(host, "p-3", { checkpointTurnCount: 1 });
    await seedTurn(host, "p-4", { checkpointTurnCount: 2 });

    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 3 });
    await host.settle();

    assert.deepEqual(rollbackDetails(host), [
      {
        numTurns: 1,
        target: {
          firstRemovedTurnId: "p-4",
          droppedTurnIds: ["p-4"],
          retainedTurnIds: ["p-1", "p-2", "p-3"]
        }
      }
    ]);
    // `> 3` alone would leave the dropped turn's own turn/2 behind.
    assert.deepEqual(host.checkpoints.pruned, [
      { threadId, targetTurnCount: 3, droppedTurnCounts: [2] }
    ]);
    assert.deepEqual(revertedTargets(host), [3]);
    await host.stop();
  });

  it("a target equal to the started turns rolls nothing back and still records the revert", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await seedTurn(host, "p-1", { checkpointTurnCount: 1 });
    await seedTurn(host, "p-2", { checkpointTurnCount: 2 });

    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 2 });
    await host.settle();

    assert.deepEqual(rollbackDetails(host), [], "nothing to cut, so the provider is not asked");
    assert.deepEqual(host.checkpoints.pruned, [
      { threadId, targetTurnCount: 2, droppedTurnCounts: [] }
    ]);
    assert.deepEqual(revertedTargets(host), [2]);
    await host.stop();
  });

  it("a new turn after a revert captures at target + 1 and moves head.turnCount there", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    // Every seeded turn owns its checkpoint, so the kept rows survive the
    // revert in the fold however it truncates.
    for (const [index, turnId] of ["p-1", "p-2", "p-3"].entries()) {
      await seedTurn(host, turnId, { checkpointTurnCount: index + 1 });
    }
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 2 });
    await host.settle();
    assert.equal(await headTurnCount(host), 2);

    // The next genuine turn: dispatched by the host, started and completed by
    // the provider.
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "again" });
    await host.settle();
    const turnId = host.adapter.turnIds[0];
    assert.ok(turnId);

    const consumed = host.orchestrator.consume(host.adapter);
    host.adapter.emit(turnBoundary(host, "turn.started", turnId));
    host.adapter.emit(turnBoundary(host, "turn.completed", turnId));
    await until(() => host.checkpoints.turnEndRequests.length > 0);
    await host.settle();

    assert.deepEqual(host.checkpoints.turnEndRequests, [{ threadId, turnId, turnCount: 3 }]);
    assert.deepEqual(
      capturedCounts(host, turnId),
      [3],
      "a genuinely new turn is not dropped as a reverted one"
    );
    assert.equal(await headTurnCount(host), 3);
    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("a restart re-derives the guard from the log: a turn started after the revert lifts it", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    for (const [index, turnId] of ["p-1", "p-2", "p-3"].entries()) {
      await seedTurn(host, turnId, { checkpointTurnCount: index + 1 });
    }
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 2 });
    await host.settle();
    // A new turn starts after the revert, and the host goes down under it.
    await seedTurn(host, "p-4", { settle: false });
    await host.stop();

    const next = createTestHost({ store: host.store });
    await next.orchestrator.readThread(threadId);
    const consumed = next.orchestrator.consume(next.adapter);
    next.adapter.emit(turnBoundary(next, "turn.completed", "p-4"));
    await until(() => next.checkpoints.turnEndRequests.length > 0);
    await next.settle();

    assert.deepEqual(next.checkpoints.turnEndRequests, [
      { threadId, turnId: "p-4", turnCount: 3 }
    ]);
    assert.deepEqual(capturedCounts(next, "p-4"), [3]);
    assert.equal(await headTurnCount(next), 3);
    next.adapter.close();
    await consumed;
    await next.stop();
  });
});

describe("orchestrator — error state and session stop", () => {
  const errorSession = (host: ReturnType<typeof createTestHost>, threadId: string) =>
    host.orchestrator.ingestionSink(threadId, [
      {
        eventId: "err",
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "error", activeTurnId: null, lastError: "boom" } },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);

  it("refuses interrupt in an error session while accepting session stop", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await errorSession(host, threadId);
    await assert.rejects(
      () => host.orchestrator.command(threadId, "interrupt", { commandId: cmd() }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    const stop = await host.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    assert.ok(stop.seq > 0);
    await host.settle();
    await host.stop();
  });

  it("a message sent into an errored session restarts it and is sent", async () => {
    // A host restart that could not continue a turn settles the session as
    // `error` and says "Send a new message to continue": the message must do
    // exactly that, with no stop first.
    const host = createTestHost();
    const threadId = await host.createThread();
    await errorSession(host, threadId);
    const receipt = await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "continue"
    });
    await host.settle();
    assert.ok(receipt.seq > 0);
    const kinds = host.adapter.calls.filter((call) => call.threadId === threadId).map((call) => call.kind);
    assert.ok(kinds.includes("startSession"), "the session is started again");
    assert.equal(kinds.filter((kind) => kind === "sendTurn").length, 1);
    assert.ok(!kinds.includes("prepareUserEnd"), "a restart is not the user's end");
    const read = await host.orchestrator.readThread(threadId);
    assert.equal(read.kind, "snapshot");
    if (read.kind === "snapshot") assert.notEqual(read.thread.head.session.status, "error");
    await host.stop();
  });

  it("a message sent into an errored but still live session stops it before starting again", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    assert.equal(host.adapter.hasSession(threadId), true);
    await errorSession(host, threadId);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "continue" });
    await host.settle();
    const kinds = host.adapter.calls.filter((call) => call.threadId === threadId).map((call) => call.kind);
    const restart = kinds.slice(kinds.indexOf("sendTurn") + 1);
    assert.deepEqual(
      restart.filter((kind) => ["stopSession", "startSession", "sendTurn", "sweepEndedSession"].includes(kind)),
      ["stopSession", "startSession", "sendTurn"]
    );
    await host.stop();
  });

  it("the user's end lets the adapter prepare it before any card is answered", async () => {
    // A card's cancel can end the provider (a Grok CLI that exits on it):
    // what the adapter must read off its live provider — and the mark that
    // the end is the user's — comes FIRST.
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openQuestion(host, "q-1", { dismissible: false });
    await host.settle();
    await host.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    await host.settle();

    const order = host.adapter.calls
      .filter((call) => call.threadId === threadId)
      .map((call) => call.kind)
      .filter((kind) =>
        ["prepareUserEnd", "respondToApproval", "respondToUserInput", "stopSession", "sweepEndedSession"].includes(kind)
      );
    assert.deepEqual(order, [
      "prepareUserEnd",
      "respondToApproval",
      "respondToUserInput",
      "stopSession",
      "sweepEndedSession"
    ]);
    await host.stop();
  });

  it("the session stop command and a closed tab end the session for the user; a restart does not", async () => {
    const host = createTestHost();
    const stopped = await host.createThread({ threadId: "thread-stopped" });
    await host.orchestrator.command(stopped, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await host.orchestrator.command(stopped, "session/stop", { commandId: cmd() });
    await host.settle();

    const restarted = await host.createThread({ threadId: "thread-restarted" });
    await host.orchestrator.command(restarted, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await host.orchestrator.ingestionSink(restarted, [
      sinkEvent(host, restarted, "turn-end", "thread.session-set", { session: { status: "ready", activeTurnId: null } })
    ]);
    await host.settle();
    // A permission-mode change at an idle point restarts the session: the
    // thread goes on, and so must what its agent left running.
    await host.orchestrator.command(restarted, "mode", { commandId: cmd(), runtimeMode: "full-access" });
    await host.settle();

    const closed = await host.createThread({ threadId: "thread-closed" });
    await host.orchestrator.command(closed, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await host.orchestrator.deleteThread(closed);

    const stops = (threadId: string) =>
      host.adapter.calls
        .filter((call) => call.kind === "stopSession" && call.threadId === threadId)
        .map((call) => call.detail ?? null);
    assert.deepEqual(stops(stopped), [{ endedByUser: true }]);
    assert.deepEqual(stops(closed), [{ endedByUser: true }]);
    assert.deepEqual(stops(restarted), [null], "a restart is not the user ending the session");
    const sweeps = (threadId: string) =>
      host.adapter.calls.filter((call) => call.kind === "sweepEndedSession" && call.threadId === threadId).length;
    assert.equal(sweeps(stopped), 1, "the user's end sweeps what earlier launches left running");
    assert.equal(sweeps(closed), 1);
    assert.equal(sweeps(restarted), 0, "a restart sweeps none of it");
    const prepared = (threadId: string) =>
      host.adapter.calls.filter((call) => call.kind === "prepareUserEnd" && call.threadId === threadId).length;
    assert.equal(prepared(stopped), 1, "the user's end is prepared for");
    assert.equal(prepared(closed), 1);
    assert.equal(prepared(restarted), 0, "a restart is no user's end");
    await host.stop();
  });

  it("closing a tab whose session is no longer live still sweeps what its earlier launches left running", async () => {
    // A deploy, a restart or a crash ended the last launch without the user:
    // its work runs on, and no session is live when the tab is closed.
    const host = createTestHost();
    const threadId = await host.createThread({ threadId: "thread-cold" });
    assert.equal(host.adapter.hasSession(threadId), false);
    await host.orchestrator.deleteThread(threadId);
    const calls = host.adapter.calls.filter((call) => call.threadId === threadId).map((call) => call.kind);
    assert.deepEqual(
      calls.filter((kind) => kind === "stopSession" || kind === "sweepEndedSession"),
      ["sweepEndedSession"],
      "no session to stop; the sweep all the same"
    );
    await host.stop();
  });

  it("a deleted thread's checkpoint refs go after its running capture, with its launch config still there", async () => {
    const host = createTestHost();
    const threadId = await host.createThread({ cwd: "/work/project" });
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const turnId = host.adapter.turnIds[0];
    assert.ok(turnId);

    const steps: string[] = [];
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    const captureTurnEnd = host.checkpoints.captureTurnEnd.bind(host.checkpoints);
    host.checkpoints.captureTurnEnd = async (input) => {
      const summary = await captureTurnEnd(input);
      await held;
      steps.push("captured");
      return summary;
    };
    host.checkpoints.deleteThreadRefs = async ({ cwd }) => {
      steps.push(host.orchestrator.launchConfigForCwd(cwd) === null ? "refs of an unknown project" : "refs");
    };
    const consumed = host.orchestrator.consume(host.adapter);
    host.adapter.emit(turnBoundary(host, "turn.completed", turnId));
    await until(() => host.checkpoints.turnEndRequests.length > 0);

    const stopped = new Promise<void>((resolve) => {
      const append = host.store.append.bind(host.store);
      host.store.append = async (input) => {
        const result = await append(input);
        if (result.events.some((event) => event.type === "thread.deleted")) resolve();
        return result;
      };
    });
    const deleted = host.orchestrator.deleteThread(threadId);
    await stopped;
    await new Promise((resolve) => setImmediate(resolve));
    release();
    await deleted;
    assert.deepEqual(steps, ["captured", "refs"]);
    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("session/stop cancels a pending question with the host's cancel, never an empty answer", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openQuestion(host, "q-9", { dismissible: false });
    await host.settle();
    await host.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    await host.settle();

    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToUserInput").map((call) => call.detail),
      [{ requestId: "q-9", answers: {}, cancel: true }]
    );
    const order = host.adapter.calls.map((call) => call.kind);
    assert.ok(order.indexOf("respondToUserInput") < order.lastIndexOf("stopSession"));
    await host.stop();
  });
});

describe("orchestrator — readiness gate", () => {
  it("queues commands until the gate opens and runs them in arrival order", async () => {
    const host = createTestHost({ openGate: false });
    const order: string[] = [];
    const first = host.orchestrator
      .createThread({
        threadId: "thread-1",
        projectPath: "/work/p",
        cwd: "/work/p",
        title: "t",
        refId: "claude",
        accountId: "acc1",
        home: "account",
        modelSelection: { model: "m" },
        runtimeMode: "approval-required"
      })
      .then(() => order.push("create"));
    const second = host.orchestrator
      .readThread("thread-1")
      .then(() => order.push("read"));

    assert.deepEqual(order, [], "nothing runs before the gate opens");
    host.orchestrator.openGate();
    await Promise.all([first, second]);
    assert.deepEqual(order, ["create", "read"]);
    await host.stop();
  });

  it("a failed gate fails every queued and subsequent command", async () => {
    const host = createTestHost({ openGate: false });
    const queued = host.orchestrator.command("thread-1", "turn", {
      commandId: cmd(),
      input: "hi"
    });
    host.orchestrator.failGate(new Error("startup failed"));
    await assert.rejects(queued, /startup failed/);
    await assert.rejects(
      host.orchestrator.command("thread-1", "turn", { commandId: cmd(), input: "hi" }),
      /startup failed/
    );
    await host.stop();
  });
});

describe("orchestrator — reads", () => {
  it("forces a snapshot when the range contains the thread's creation", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const read = await host.orchestrator.readThread(threadId, 0);
    assert.equal(read.kind, "snapshot");
    await host.stop();
  });

  it("forces a snapshot past the replay row budget", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    // Grow the log past the 1 000-row replay budget.
    await host.orchestrator.ingestionSink(
      threadId,
      Array.from({ length: 1_001 }, (_unused, index) => ({
        eventId: `bulk-${index}`,
        threadId,
        type: "thread.activity-appended" as const,
        payload: {
          activity: {
            kind: "activity" as const,
            id: `bulk-${index}`,
            tone: "info" as const,
            activityKind: "runtime.warning",
            summary: "noise",
            payload: {},
            turnId: null,
            createdAt: host.clock.nowIso(),
            updatedAt: host.clock.nowIso()
          }
        },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }))
    );
    const read = await host.orchestrator.readThread(threadId, 1);
    assert.equal(read.kind, "snapshot");
    await host.stop();
  });

  it("forces a snapshot when `after` is above the head", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    const read = await host.orchestrator.readThread(threadId, 9_999);
    assert.equal(read.kind, "snapshot");
    await host.stop();
  });

  it("forces a snapshot when the log was truncated at a malformed line", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hello" });
    await host.settle();
    host.store.truncateAt(threadId, 2);
    const read = await host.orchestrator.readThread(threadId, 1);
    assert.equal(read.kind, "snapshot");
    await host.stop();
  });
});

describe("orchestrator — queue while the session is down", () => {
  it("persists the user message before any provider work, even when the start fails", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    host.adapter.failNext("failStartSession", new Error("binary not found"));

    const receipt = await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "still mine"
    });
    await host.settle();

    assert.ok(receipt.seq > 0, "the command is accepted, not refused");
    const messages = (host.store.logs.get(threadId) ?? []).filter(
      (event): event is Extract<DomainEvent, { type: "thread.message-sent" }> =>
        event.type === "thread.message-sent"
    );
    assert.equal(messages.length, 1);
    assert.equal(messages[0]?.payload.text, "still mine");
    // The message survives; the failure is a timeline row, not a lost turn.
    const failure = activityEvents(host).find(
      (row) => row.activityKind === "provider.turn.start.failed"
    );
    assert.ok(failure);

    // A retry re-adopts the thread: session/stop clears the error state first.
    await host.orchestrator.command(threadId, "session/stop", { commandId: cmd() });
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "again" });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "sendTurn").length, 1);
    await host.stop();
  });
});

describe("orchestrator — moving a running command to the background (Ctrl+B)", () => {
  it("hands the tool-use id to a capable adapter and records the request as an activity", async () => {
    const claude = createScriptedAdapter({ id: "claude", capabilities: { supportsBackgroundTasks: true } });
    const host = createTestHost({ adapters: { claude } });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "run it" });
    await host.settle();

    const receipt = await host.orchestrator.command(threadId, "background", {
      commandId: cmd(),
      toolUseId: "toolu_01"
    });
    await host.settle();
    assert.ok(receipt.seq > 0);
    const call = host.adapter.calls.find((entry) => entry.kind === "backgroundTasks");
    assert.deepEqual(call?.detail, { toolUseId: "toolu_01" });
    const requested = activityEvents(host).find((row) => row.activityKind === "background.requested");
    assert.ok(requested, "the user's request is a timeline activity");
    assert.equal(
      activityEvents(host).some((row) => row.activityKind === "provider.background.failed"),
      false
    );
    await host.stop();
  });

  it("is refused where the provider cannot do it, and when nothing is running", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "run it" });
    await host.settle();
    await assert.rejects(
      host.orchestrator.command(threadId, "background", { commandId: cmd() }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );

    const claude = createScriptedAdapter({ id: "claude", capabilities: { supportsBackgroundTasks: true } });
    const idle = createTestHost({ adapters: { claude } });
    const idleThread = await idle.createThread();
    await assert.rejects(
      idle.orchestrator.command(idleThread, "background", { commandId: cmd() }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    await host.stop();
    await idle.stop();
  });
});

describe("orchestrator — stopping one background task (/task/stop)", () => {
  const WF = "wvg2ao9ra";
  let taskRows = 0;
  /** Push one task row into the thread the way ingestion would. */
  async function taskRow(
    host: TestHost,
    threadId: string,
    activityKind: "task.started" | "task.progress",
    payload: Record<string, unknown>
  ): Promise<void> {
    taskRows += 1;
    const at = host.clock.nowIso();
    await host.orchestrator.ingestionSink(threadId, [
      {
        eventId: `task-row-${taskRows}`,
        threadId,
        type: "thread.activity-appended",
        payload: {
          activity: {
            kind: "activity",
            id: `task-row-${taskRows}`,
            tone: "info",
            activityKind,
            summary: activityKind,
            payload,
            turnId: null,
            createdAt: at,
            updatedAt: at
          }
        },
        occurredAt: at,
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
  }
  /** A thread with a live session running a Claude workflow run. */
  async function withWorkflow(capabilities: { supportsTaskStop?: boolean } = { supportsTaskStop: true }) {
    const claude = createScriptedAdapter({ id: "claude", capabilities });
    const host = createTestHost({ adapters: { claude } });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "run the audit" });
    await host.settle();
    await taskRow(host, threadId, "task.started", {
      taskId: WF, taskType: "local_workflow", agentKind: "background", workflowName: "audit", description: "Audit"
    });
    await taskRow(host, threadId, "task.progress", {
      taskId: `${WF}:wf:1`, taskType: "workflow_agent", parentAgentId: WF, agentKind: "agent", status: "running"
    });
    return { host, threadId, finish: () => host.stop() };
  }

  it("hands a live workflow run's id to the adapter and records the request", async () => {
    const { host, threadId, finish } = await withWorkflow();
    await host.orchestrator.command(threadId, "task/stop", { commandId: cmd(), taskId: WF });
    await host.settle();
    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "stopTask").map((call) => call.detail),
      [{ taskId: WF }]
    );
    const requested = activityEvents(host, threadId).find((row) => row.activityKind === "task-stop.requested");
    assert.deepEqual(requested?.payload, { targetTaskId: WF });
    await finish();
  });

  it("refuses a workflow member or malformed stop before contacting the provider", async () => {
    const { host, threadId, finish } = await withWorkflow();
    await assert.rejects(
      host.orchestrator.command(threadId, "task/stop", { commandId: cmd(), taskId: `${WF}:wf:1` }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    await assert.rejects(
      host.orchestrator.command(threadId, "task/stop", { commandId: cmd() }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "INVALID_COMMAND"
    );
    assert.equal(host.adapter.calls.some((call) => call.kind === "stopTask"), false);
    assert.equal(
      activityEvents(host, threadId).some((row) => row.activityKind === "task-stop.requested"),
      false
    );
    await finish();
  });

  it("is refused where the provider cannot stop a single task", async () => {
    const { host, threadId, finish } = await withWorkflow({});
    await assert.rejects(
      host.orchestrator.command(threadId, "task/stop", { commandId: cmd(), taskId: WF }),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED"
    );
    assert.equal(host.adapter.calls.some((call) => call.kind === "stopTask"), false);
    await finish();
  });

  it("a provider that fails the stop lands a failure row", async () => {
    const { host, threadId, finish } = await withWorkflow();
    host.adapter.failNext("failStopTask", new Error("control request timed out"));
    await host.orchestrator.command(threadId, "task/stop", { commandId: cmd(), taskId: WF });
    await host.settle();
    const failed = activityEvents(host, threadId).find((row) => row.activityKind === "provider.task.stop.failed");
    assert.ok(failed, "the failure is a timeline row");
    assert.equal(failed.tone, "error");
    assert.equal((failed.payload as { targetTaskId?: unknown }).targetTaskId, WF);
    assert.match(String((failed.payload as { detail?: unknown }).detail), /timed out/);
    await finish();
  });
});

describe("orchestrator — answering a question", () => {
  it("answers a message-mode (Codex async) question as a steered message, never over RPC", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const turnsBefore = host.adapter.calls.filter((call) => call.kind === "sendTurn").length;
    await openQuestion(host, "codex-async:t:1", { dismissible: true });
    await host.settle();

    await host.orchestrator.command(threadId, "answer", {
      commandId: cmd(),
      requestId: "codex-async:t:1",
      answers: { "Which branch?": "main" }
    });
    await host.settle();

    assert.equal(
      host.adapter.calls.some((call) => call.kind === "respondToUserInput"),
      false,
      "the provider parked no request; an RPC reply would fail with 'no pending request'"
    );
    const turns = host.adapter.calls.filter((call) => call.kind === "sendTurn");
    assert.equal(turns.length, turnsBefore + 1, "the answer is delivered as a turn/steer");
    // Every question is ECHOED before its answer (T3 `decider.ts:1642-1660`):
    // the provider parked no request, so the agent receives this as an
    // ordinary user turn and has nothing but the text to tell it what was
    // answered. A bare "main" reads as arriving from nowhere.
    assert.equal((turns.at(-1)?.detail as { input: string }).input, "Which branch?\nmain");
    const log = host.store.logs.get(threadId) ?? [];
    const message = log.find(
      (event): event is Extract<DomainEvent, { type: "thread.message-sent" }> =>
        event.type === "thread.message-sent" && event.payload.text === "Which branch?\nmain"
    );
    assert.ok(message, "the answer is a user message row");
    const resolved = activityEvents(host).find(
      (row) => row.activityKind === "user-input.resolved" && row.id === "async-answer:codex-async:t:1"
    );
    assert.ok(resolved, "the card closes through the same activity a dismissal writes");
    await host.stop();
  });

  it("a message-mode answer after a host restart keeps the thread in plan mode", async () => {
    const first = createTestHost();
    const threadId = await first.createThread();
    await first.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "plan it",
      interactionMode: "plan"
    });
    await first.settle();
    await openQuestion(first, "codex-async:t:3", { dismissible: true });
    await first.orchestrator.ingestionSink(threadId, [
      {
        eventId: "settle",
        threadId,
        type: "thread.session-set",
        payload: { session: { status: "ready", activeTurnId: null } },
        occurredAt: first.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
    await first.stop();

    const next = createTestHost({ store: first.store });
    await next.orchestrator.command(threadId, "answer", {
      commandId: cmd(),
      requestId: "codex-async:t:3",
      answers: { "Which branch?": "main" }
    });
    await next.settle();

    assert.equal(next.adapter.lastTurn?.interactionMode, "plan");
    assert.equal((await snapshotRead(next, threadId)).turns.at(-1)?.interactionMode, "plan");
    await next.stop();
  });

  it("force-resolves a STRANDED native question when its turn ends — never a message-mode one", async () => {
    // T3 `ProviderRuntimeIngestion.ts:2330-2360`. A terminal turn cannot accept
    // native-callback answers: the provider's request died with the turn, so a
    // card left open would keep the thread `waiting` and the composer blocked
    // forever. A message-mode question may outlive its turn by design and must
    // survive.
    const host = createTestHost();
    const threadId = await host.createThread();
    const consumed = host.orchestrator.consume(host.adapter);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const turnId = host.orchestrator.summary(threadId)?.latestTurn?.turnId ?? null;
    assert.ok(turnId, "the turn row exists to scope the cleanup by");

    await openQuestion(host, "native-strand", { dismissible: false, turnId });
    await openQuestion(host, "async-survivor", { dismissible: true, turnId });
    await host.settle();
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingUserInput, true);

    host.adapter.emit({
      eventId: "turn-end-1",
      threadId,
      turnId,
      createdAt: host.clock.nowIso(),
      type: "turn.completed",
      payload: {}
    } as unknown as RuntimeEvent);
    await host.settle();

    const open = new Set(
      (host.orchestrator.summary(threadId)?.pendingRequests ?? []).map((entry) => entry.requestId)
    );
    const dismissed = activityEvents(host).filter(
      (row) => row.activityKind === "user-input.resolved"
    );
    assert.deepEqual(
      dismissed.map((row) => (row.payload as { requestId: string }).requestId),
      ["native-strand"],
      "only the blocked native callback is swept"
    );
    assert.equal(open.has("async-survivor"), true, "the async question outlives its turn");

    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("folds attachments into the answer text before the adapter sees it", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openQuestion(host, "q-1", { dismissible: false });
    await host.settle();
    const ref = await host.store.putAttachment({
      threadId,
      name: "notes.md",
      sourcePath: "/tmp/notes.md"
    });

    await host.orchestrator.command(threadId, "answer", {
      commandId: cmd(),
      requestId: "q-1",
      answers: { "Which branch?": "main" },
      attachmentsByQuestionId: { "Which branch?": [ref] }
    });
    await host.settle();

    const call = host.adapter.calls.find((entry) => entry.kind === "respondToUserInput");
    const answers = (call?.detail as { answers: Record<string, string> }).answers;
    // The same `Attached file: <name> (<absolute path>)` line a message-mode echo prints.
    assert.match(answers["Which branch?"] ?? "", /^main\n\nAttached file: notes\.md \(\/tmp\/notes\.md\)$/);

    // The question text is persisted so an answered card renders without the
    // original request.
    const persisted = (host.store.logs.get(threadId) ?? []).find(
      (event) => event.type === "thread.user-input-response-requested"
    );
    assert.ok(persisted);
    assert.deepEqual(
      (persisted as Extract<DomainEvent, { type: "thread.user-input-response-requested" }>).payload
        .questionTextById,
      { "Which branch?": "Which branch?" }
    );
    await host.stop();
  });

  it("keeps a multi-select answer's selections when files ride along, and the array when none do", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openQuestion(host, "q-multi", { dismissible: false });
    await host.settle();
    const ref = await host.store.putAttachment({
      threadId,
      name: "notes.md",
      sourcePath: "/tmp/notes.md"
    });

    await host.orchestrator.command(threadId, "answer", {
      commandId: cmd(),
      requestId: "q-multi",
      answers: { "Which branch?": ["main", "dev"], "Which remote?": ["origin", "upstream"] },
      attachmentsByQuestionId: { "Which branch?": [ref] }
    });
    await host.settle();

    const call = host.adapter.calls.find((entry) => entry.kind === "respondToUserInput");
    const answers = (call?.detail as { answers: Record<string, unknown> }).answers;
    // The selections survive as the array, so an adapter still matches each to
    // its option, and the file's line rides as one more entry after them.
    assert.deepEqual(answers["Which branch?"], ["main", "dev", "Attached file: notes.md (/tmp/notes.md)"]);
    // No file on this one: the array reaches the adapter untouched.
    assert.deepEqual(answers["Which remote?"], ["origin", "upstream"]);
    await host.stop();
  });
});

describe("orchestrator — the summary fields", () => {
  it("reports pending approvals, questions and the latest turn", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const initial = host.orchestrator.summary(threadId);
    assert.equal(initial?.hasPendingApprovals, false);
    assert.equal(initial?.hasPendingUserInput, false);
    assert.equal(initial?.hasActionableProposedPlan, false);
    assert.equal(initial?.backgroundLiveness, null);
    assert.equal(initial?.chatSessionStatus, "running");
    assert.equal(initial?.latestTurn?.turnId, "turn-1");
    assert.equal(initial?.latestTurn?.state, "running");
    assert.equal(initial?.latestTurn?.completedAt, null);

    assert.deepEqual(initial?.pendingRequests, []);

    await openApproval(host, "req-1");
    await openQuestion(host, "q-1", { dismissible: true });
    await host.settle();
    const summary = host.orchestrator.summary(threadId);
    assert.equal(summary?.hasPendingApprovals, true);
    assert.equal(summary?.hasPendingUserInput, true);
    // The ids and labels `agentChat.pending` needs: a boolean says that
    // something is pending, not which.
    assert.deepEqual(summary?.pendingRequests.map(({ requestId, kind }) => ({ requestId, kind })), [
      { requestId: "req-1", kind: "approval" },
      { requestId: "q-1", kind: "question" }
    ]);
    await host.stop();
  });
});

async function ingestDiff(host: TestHost, turnId: string): Promise<void> {
  const ingestion = createIngestion({
    sink: host.orchestrator.ingestionSink,
    liveness: createLivenessRegistry({ clock: host.clock }),
    clock: host.clock,
    placeholderCheckpoint: host.orchestrator.placeholderCheckpoint
  });
  await ingestion.ingest({
    eventId: `diff:${turnId}`,
    threadId: "thread-1",
    turnId,
    createdAt: host.clock.nowIso(),
    type: "turn.diff.updated",
    payload: { unifiedDiff: "diff --git a/a b/a" }
  });
  await ingestion.drain();
}

describe("orchestrator — the ingestion hooks", () => {
  it("the client's first-message seed writes the title without marking it manual", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();

    // the client seeds every thread's title from its first message
    // through this same route. Treating that as a rename marked EVERY real
    // thread manually-renamed, so a provider's generated name could never land.
    await host.orchestrator.updateThread(threadId, { title: "fix the login bug", seed: true });
    await host.settle();
    assert.equal(host.orchestrator.threadContext(threadId)?.titleManual, false);

    // …and a rename the user actually typed still locks it, seed or no seed.
    await host.orchestrator.updateThread(threadId, { title: "Mine" });
    await host.settle();
    assert.equal(host.orchestrator.threadContext(threadId)?.titleManual, true);
    await host.stop();
  });

  it("a provider diff opens a placeholder only for the currently running turn", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await ingestDiff(host, "turn-1");
    assert.deepEqual((await snapshotRead(host)).checkpoints, []);
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    await ingestDiff(host, "stale-turn");
    assert.deepEqual((await snapshotRead(host)).checkpoints, []);
    await ingestDiff(host, "turn-1");
    assert.deepEqual((await snapshotRead(host)).checkpoints.map(({ turnId, checkpointTurnCount, status }) => ({ turnId, checkpointTurnCount, status })), [
      { turnId: "turn-1", checkpointTurnCount: 1, status: "missing" }
    ]);
    await host.stop();
  });
  it("a provider diff uses the third turn ordinal when earlier turns have no checkpoints", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await seedTurn(host, "p-1");
    await seedTurn(host, "p-2");
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "third" });
    await host.settle();
    await ingestDiff(host, "turn-1");
    assert.deepEqual((await snapshotRead(host)).checkpoints.map(({ turnId, checkpointTurnCount }) => ({ turnId, checkpointTurnCount })), [
      { turnId: "turn-1", checkpointTurnCount: 3 }
    ]);
    await host.stop();
  });
  it("keeps each thread's live usage for its summary, and moves the snapshot only for the system login", async () => {
    const host = createTestHost();
    const applied: string[] = [];
    host.snapshots.applyUsageLimits = (_adapterId, event) => {
      applied.push(event.threadId);
    };
    const onAccount = await host.createThread({ threadId: "t-account", home: "account", accountId: "acc-7" });
    const onSystem = await host.createThread({ threadId: "t-system", home: "system", accountId: "" });
    await host.orchestrator.readThread(onAccount);
    await host.orchestrator.readThread(onSystem);
    const event = (threadId: string, windows: unknown[]) =>
      ({
        eventId: `acct-${threadId}`,
        threadId,
        createdAt: host.clock.nowIso(),
        type: "account.rate-limits.updated",
        payload: { limits: { windows } }
      }) as unknown as RuntimeEvent;
    host.orchestrator.onAccountEvent(
      event(onAccount, [{ id: "session", kind: "session", label: "Session", usedPercent: 4 }])
    );
    host.orchestrator.onAccountEvent(
      event(onAccount, [{ id: "weekly_all", kind: "weekly", label: "Weekly", usedPercent: 16 }])
    );
    host.orchestrator.onAccountEvent(
      event(onSystem, [{ id: "session", kind: "session", label: "Session", usedPercent: 50 }])
    );
    const usage = host.orchestrator.summary(onAccount)?.usageLimits;
    assert.equal(usage?.home, "account");
    assert.equal(usage?.accountId, "acc-7");
    assert.equal(usage?.observedAt, host.clock.nowIso());
    assert.deepEqual(
      usage?.windows.map((window) => [window.id, window.usedPercent]),
      [
        ["session", 4],
        ["weekly_all", 16]
      ]
    );
    // A managed account's numbers are not the system login's: only that thread moved the snapshot.
    assert.deepEqual(applied, [onSystem]);
    assert.equal(host.orchestrator.summary(onSystem)?.usageLimits?.home, "system");
    await host.stop();
  });
});

describe("orchestrator — the launch config", () => {
  it("persists the launcher env at create and hands it back for the child's env", async () => {
    const host = createTestHost();
    const threadId = await host.createThread({
      refId: "claude",
      home: "account",
      launchEnv: {
        ANTHROPIC_BASE_URL: "http://127.0.0.1:9",
        CLAUDE_CODE_MAX_RETRIES: "3"
      },
      unsetEnv: ["ANTHROPIC_API_KEY"],
      homePath: "/var/lib/orquester/daemon/agent-accounts/claude/acc1/home"
    });

    assert.deepEqual(host.orchestrator.launchConfig(threadId), {
      launchEnv: {
        ANTHROPIC_BASE_URL: "http://127.0.0.1:9",
        CLAUDE_CODE_MAX_RETRIES: "3"
      },
      unsetEnv: ["ANTHROPIC_API_KEY"],
      homePath: "/var/lib/orquester/daemon/agent-accounts/claude/acc1/home"
    });
    // Written before the thread exists on the wire, so the very first turn
    // already sees it.
    assert.equal(host.orchestrator.launchConfig("unknown"), null);
    await host.stop();
  });

  it("resolves a project's launcher env for OpenCode's shared server", async () => {
    const opencode = createScriptedAdapter({ id: "opencode" });
    const host = createTestHost({ adapters: { opencode } });
    await host.createThread({
      threadId: "thread-1",
      refId: "opencode",
      cwd: "/work/project",
      launchEnv: { OPENCODE_CONFIG_CONTENT: '{"provider":{}}' }
    });

    // The server is per PROJECT and belongs to no single thread.
    assert.deepEqual(host.orchestrator.launchConfigForCwd("/work/project")?.launchEnv, {
      OPENCODE_CONFIG_CONTENT: '{"provider":{}}'
    });
    assert.equal(host.orchestrator.launchConfigForCwd("/work/elsewhere"), null);
    await host.stop();
  });

  it("survives a host restart — the daemon sends it once, at create", async () => {
    const first = createTestHost();
    const threadId = await first.createThread({
      refId: "claude",
      home: "account",
      launchEnv: { CLAUDE_CODE_MAX_RETRIES: "3" },
      homePath: "/home/account"
    });
    await first.stop();

    // A new host over the same store and the same on-disk launch config: the
    // thread is only loaded lazily, by the first command.
    const next = createTestHost({ store: first.store, launchConfigs: first.launchConfigs });
    await next.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await next.settle();
    assert.deepEqual(next.orchestrator.launchConfig(threadId)?.launchEnv, {
      CLAUDE_CODE_MAX_RETRIES: "3"
    });
    // …and the daemon's resolved home is what reaches `startSession`.
    assert.equal(next.adapter.lastStart?.home.path, "/home/account");
    assert.equal(next.adapter.lastStart?.home.kind, "account");
    await next.stop();
  });

  it("hands a thread's keyed server to every session start, across a host restart", async () => {
    const serverPool = { key: "profile-a", env: { XDG_CONFIG_HOME: "/profiles/a/xdg" }, unsetEnv: ["X"] };
    const opencode = createScriptedAdapter({ id: "opencode" });
    const first = createTestHost({ adapters: { opencode } });
    const keyed = await first.createThread({ threadId: "keyed", refId: "opencode", home: "system", serverPool });
    const plain = await first.createThread({ threadId: "plain", refId: "opencode", home: "system" });
    await first.orchestrator.command(keyed, "turn", { commandId: cmd(), input: "go" });
    await first.settle();
    assert.deepEqual(opencode.lastStart?.serverPool, serverPool);
    assert.deepEqual(first.orchestrator.launchConfig(keyed)?.serverPool, serverPool);
    await first.orchestrator.command(plain, "turn", { commandId: cmd(), input: "go" });
    await first.settle();
    assert.equal(opencode.lastStart?.threadId, plain);
    assert.equal("serverPool" in (opencode.lastStart ?? {}), false, "no spec: the global server");
    await first.stop();

    // A host started after a restart only has `launch.json` to go on.
    const reopened = createScriptedAdapter({ id: "opencode" });
    const next = createTestHost({ adapters: { opencode: reopened }, store: first.store, launchConfigs: first.launchConfigs });
    await next.orchestrator.command(keyed, "turn", { commandId: cmd(), input: "again" });
    await next.settle();
    assert.equal(reopened.lastStart?.threadId, keyed);
    assert.deepEqual(reopened.lastStart?.serverPool, serverPool);
    await next.stop();
  });
});

describe("orchestrator — runtime events", () => {
  it("feeds the liveness registry and clears it on session.exited", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();

    const consumed = host.orchestrator.consume(host.adapter);
    const base = {
      eventId: "e1",
      threadId,
      createdAt: host.clock.nowIso()
    };
    host.adapter.emit({
      ...base,
      type: "task.started",
      payload: { taskId: "t1", taskType: "subagent" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(host.orchestrator.summary(threadId)?.backgroundLiveness, "working");

    host.adapter.emit({
      ...base,
      eventId: "e2",
      type: "session.exited",
      payload: { recoverable: false, exitKind: "error" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(host.orchestrator.summary(threadId)?.backgroundLiveness, null);

    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("reports threads with live background work for the drain-restart, and drops them on session.exited", async () => {
    // `GET /health` carries these next to `activeTurnThreadIds`: a subagent
    // fleet that outlives its turn is work a host restart would kill.
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();

    const consumed = host.orchestrator.consume(host.adapter);
    const base = { eventId: "b1", threadId, createdAt: host.clock.nowIso() };
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), []);

    host.adapter.emit({
      ...base,
      type: "task.started",
      payload: { taskId: "t1", taskType: "subagent" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), [threadId]);

    host.adapter.emit({
      ...base,
      eventId: "b2",
      type: "task.completed",
      payload: { taskId: "t1", taskType: "subagent", status: "completed" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), [], "a finished fleet frees the drain");

    host.adapter.emit({
      ...base,
      eventId: "b3",
      type: "task.started",
      payload: { taskId: "t2", taskType: "subagent" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), [threadId]);

    host.adapter.emit({
      ...base,
      eventId: "b4",
      type: "session.exited",
      payload: { recoverable: false, exitKind: "error" }
    } as unknown as RuntimeEvent);
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(host.orchestrator.backgroundWorkThreadIds(), [], "a dead session has no live work");

    host.adapter.close();
    await consumed;
    await host.stop();
  });
});

// ---------------------------------------------------------------------------
// Thread index and lazy boot
// ---------------------------------------------------------------------------

describe("fold-ops — the chunked fold", () => {

  it("a long cold fold yields to the event loop and retains the final activity", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await bulkActivities(host, null, 600, threadId);
    let ticked = false;
    setImmediate(() => { ticked = true; });
    const state = await applyEventsChunked(createEmptyThreadState(), host.store.logs.get(threadId)!);
    assert.equal(ticked, true, "a health probe can run during a long cold fold");
    assert.equal(state.head?.title, "Test thread");
    assert.ok(state.items.some((item) => item.id === "turnless-bulk-599"));
    await host.stop();
  });});

/** `count` parent-visible activity rows for `turnId`, through the sink like ingestion. */
async function bulkActivities(
  host: TestHost,
  turnId: string | null,
  count: number,
  threadId = "thread-1",
  from = 0
): Promise<void> {
  const prefix = turnId ?? "turnless";
  await host.orchestrator.ingestionSink(
    threadId,
    Array.from({ length: count }, (_unused, offset) => from + offset).map((index) =>
      sinkEvent(host, threadId, `${prefix}-bulk-${index}`, "thread.activity-appended", {
        activity: {
          kind: "activity",
          id: `${prefix}-bulk-${index}`,
          tone: "info",
          activityKind: "runtime.warning",
          summary: `row ${index} of ${prefix}`,
          payload: {},
          turnId,
          createdAt: host.clock.nowIso(),
          updatedAt: host.clock.nowIso()
        }
      })
    )
  );
}

/** A settled compaction marker, as ingestion writes the `compact_boundary`. */
async function compactionMarker(host: TestHost, id: string, threadId = "thread-1"): Promise<void> {
  await host.orchestrator.ingestionSink(threadId, [
    sinkEvent(host, threadId, id, "thread.activity-appended", {
      activity: {
        kind: "activity",
        id,
        tone: "info",
        activityKind: "context-compaction",
        summary: "Context compacted",
        payload: { state: "compacted" },
        turnId: null,
        createdAt: host.clock.nowIso(),
        updatedAt: host.clock.nowIso()
      }
    })
  ]);
}

async function snapshotRead(host: TestHost, threadId = "thread-1") {
  const read = await host.orchestrator.readThread(threadId);
  assert.equal(read.kind, "snapshot");
  if (read.kind !== "snapshot") throw new Error("unreachable");
  return read.thread;
}

/** Three settled turns with some rows each; returns the store they live in. */
async function threadWithHistory(): Promise<TestHost> {
  const host = createTestHost();
  const threadId = await host.createThread();
  for (const [index, turnId] of ["h-1", "h-2", "h-3"].entries()) {
    host.clock.advance(1_000);
    await seedTurn(host, turnId, { checkpointTurnCount: index + 1 });
    await bulkActivities(host, turnId, 3, threadId);
  }
  await host.settle();
  return host;
}

describe("orchestrator — the fold snapshot", () => {
  it("restores events appended after a valid snapshot", async () => {
    const first = await threadWithHistory();
    await first.stop();
    const file = first.store.snapshots.get("thread-1");
    assert.ok(file && file.seq < first.store.logs.get("thread-1")!.length, "fixture has a log tail beyond its valid cache");
    const restored = createTestHost({ store: first.store });
    const thread = await snapshotRead(restored);
    assert.deepEqual(thread.turns.map((turn) => turn.turnId), ["h-1", "h-2", "h-3"]);
    assert.ok(thread.items.some((item) => item.id === "h-3-bulk-2"));
    await restored.stop();
  });

  it("discards a snapshot that no longer matches the log and folds the log from the top", async () => {
    for (const plant of [
      // Points at a line that does not carry `seq + 1`.
      (file: NonNullable<ReturnType<FakeSnapshots["get"]>>) => ({ ...file, logBytes: 0 }),
      // Claims more of the log than there is.
      (file: NonNullable<ReturnType<FakeSnapshots["get"]>>) => ({
        ...file,
        logBytes: file.logBytes + 1_000_000
      })
    ]) {
      const first = await threadWithHistory();
      await first.stop();
      const file = first.store.snapshots.get("thread-1");
      assert.ok(file?.state.head);
      first.store.snapshots.set(
        "thread-1",
        plant({ ...file, state: { ...file.state, head: { ...file.state.head, title: "stale" } } })
      );
      const next = createTestHost({ store: first.store });
      const thread = await snapshotRead(next);
      assert.equal(thread.head.title, "Test thread", "the log wins");
      assert.equal(thread.seq, first.store.logs.get("thread-1")!.length);
      await next.stop();
    }
  });

  it("discards a snapshot whose orchestrator extras are missing or malformed", async () => {
    const first = await threadWithHistory();
    await first.stop();
    const file = first.store.snapshots.get("thread-1");
    assert.ok(file?.state.head);
    first.store.snapshots.set("thread-1", {
      ...file,
      extras: { revertedTo: "two", titleManual: true },
      state: { ...file.state, head: { ...file.state.head, title: "stale" } }
    });
    const next = createTestHost({ store: first.store });
    assert.equal((await snapshotRead(next)).head.title, "Test thread");
    await next.stop();
  });

  it("a snapshot that cannot be written never fails the command", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    host.store.saveFoldSnapshot = async () => {
      throw new Error("disk is full");
    };
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hello" });
    await host.settle();
    assert.ok(typesOf(host).includes("thread.message-sent"));
    assert.equal(host.adapter.lastTurn?.input, "hello");
    await host.stop();
  });

  it("carries the manual title and the revert guard as the log derives them", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.updateThread(threadId, { title: "Mine" });
    for (const [index, turnId] of ["g-1", "g-2", "g-3"].entries()) {
      await seedTurn(host, turnId, { checkpointTurnCount: index + 1 });
    }
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 2 });
    await host.settle();
    await host.stop();

    // A restart from that snapshot keeps both: a provider retitle does not win,
    // and a late capture for a truncated turn is still dropped.
    const next = createTestHost({ store: host.store });
    await next.orchestrator.readThread(threadId);
    assert.equal(next.orchestrator.threadContext(threadId)?.titleManual, true);
    // The truncated turn has no ordinal any more; its late capture falls back
    // to the service's own counter, which is past the target.
    next.checkpoints.turnCount = 3;
    const consumed = next.orchestrator.consume(next.adapter);
    next.adapter.emit(turnBoundary(next, "turn.completed", "g-3"));
    await until(() => next.checkpoints.turnEndRequests.length > 0);
    await next.settle();
    assert.deepEqual(capturedCounts(next, "g-3"), [3], "only the capture from before the revert");
    next.adapter.close();
    await consumed;
    await next.stop();
  });
});

type FakeSnapshots = TestHost["store"]["snapshots"];

function activityIds(items: readonly ThreadItem[]): string[] {
  return items.filter((item) => item.kind === "activity").map((item) => item.id);
}

/** Every page below `before`, following each page's own cursor down. */
async function walkHistory(
  host: TestHost,
  threadId: string,
  before: string | null,
  turns?: number
): Promise<ThreadHistoryPage[]> {
  const pages: ThreadHistoryPage[] = [];
  let cursor = before;
  while (cursor !== null) {
    assert.ok(pages.length < 50, "paging terminates");
    const page = await host.orchestrator.readHistory(threadId, {
      before: cursor,
      ...(turns !== undefined ? { turns } : {})
    });
    pages.push(page);
    cursor = page.page.beforeCursor;
  }
  return pages;
}

/**
 * The pages and the window between them hold every activity the log ever
 * appended, no activity on two pages, and no message on two pages. A page may
 * repeat only the window's OLDEST activities, only at the newest page's newest
 * end, and at most a slack's worth: under batch retention the window holds up
 * to `ACTIVITY_RETENTION_SLACK` rows past its positional boundary between trims,
 * and the client renders such a row once.
 */
function assertLossless(
  host: TestHost,
  threadId: string,
  window: readonly ThreadItem[],
  pages: readonly ThreadHistoryPage[]
): void {
  const everyActivity = new Set(
    host.store.logs
      .get(threadId)!
      .flatMap((event) =>
        event.type === "thread.activity-appended" ? [event.payload.activity.id] : []
      )
  );
  const windowActivities = activityIds(window);
  const paged = pages.flatMap((page) => activityIds(page.items));
  assert.equal(new Set(paged).size, paged.length, "no activity on two pages");
  const inWindow = new Set(windowActivities);
  const repeated = paged.filter((id) => inWindow.has(id));
  assert.ok(repeated.length <= ACTIVITY_RETENTION_SLACK, "a page repeats at most a slack's worth of the window");
  assert.deepEqual(repeated, windowActivities.slice(0, repeated.length), "only the window's oldest rows");
  const newest = pages.length > 0 ? activityIds(pages[0]!.items) : [];
  assert.deepEqual(
    newest.slice(newest.length - repeated.length),
    repeated,
    "…and only at the newest page's newest end"
  );
  assert.deepEqual(new Set([...paged, ...windowActivities]), everyActivity, "nothing is lost");
  const pagedMessages = pages.flatMap((page) =>
    page.items.filter((item) => item.kind === "message").map((item) => item.id)
  );
  assert.equal(new Set(pagedMessages).size, pagedMessages.length, "no message on two pages");
}

/**
 * Every page names the row it ends at: the first page the window's first row
 * (the newest `ACTIVITY_RETENTION_LIMIT` parent rows' oldest), every older
 * page the first row of the page above it — what the client needs to keep the
 * timeline in log order.
 */
function assertPageEnds(window: readonly ThreadItem[], pages: readonly ThreadHistoryPage[]): void {
  const parentRows = window.filter((item) => item.kind === "activity" && item.agentId === undefined);
  const windowFirst = parentRows[parentRows.length - ACTIVITY_RETENTION_LIMIT];
  assert.ok(windowFirst, "the window is full");
  assert.equal(pages[0]?.page.endItemId, windowFirst.id, "the first page ends at the window");
  for (let at = 1; at < pages.length; at += 1) {
    assert.equal(
      pages[at]!.page.endItemId,
      pages[at - 1]!.items[0]?.id,
      `page ${at} ends where page ${at - 1} begins`
    );
  }
}

async function indexedHost(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "orchestrator-index-"));
  const index = createThreadIndex({ filePath: join(dir, "index.sqlite"), logger: createRecordingLogger() });
  assert.equal(index.available, true);
  const host = createTestHost({ index });
  t.after(async () => {
    await host.stop();
    await index.stop();
    await rm(dir, { recursive: true, force: true });
  });
  return { host, index, filePath: join(dir, "index.sqlite") };
}

describe("orchestrator — the thread index", () => {

  it("an index that throws never fails the command whose events landed", async (t) => {
    const { index, host } = await indexedHost(t);
    index.observe = () => {
      throw new Error("index is on fire");
    };
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hello" });
    await host.settle();
    assert.ok(typesOf(host, threadId).includes("thread.turn-start-requested"));
    await host.stop();
  });

  it("drops a deleted thread's rows", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "uniquedeleteterm" });
    await host.settle();
    await index.drain();
    assert.equal(host.orchestrator.searchThreads({ q: "uniquedeleteterm", limit: 5 }).hits.length, 1);
    await host.orchestrator.deleteThread(threadId);
    await index.drain();
    assert.deepEqual(host.orchestrator.searchThreads({ q: "uniquedeleteterm", limit: 5 }).hits, []);
    await host.stop();
  });
  it("offers older history exactly when the window has evicted an indexed activity", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "f-1");
    // Batch retention lets the window grow past its limit before the first
    // trim. As long as every row is still there, there is nothing older to
    // offer, however many rows it holds.
    const nothingOlder = {
      indexed: true,
      hasOlder: false,
      beforeCursor: null,
      oldestRetainedOrdinal: 1,
      totalTurns: 1
    };
    await bulkActivities(host, "f-1", ACTIVITY_RETENTION_LIMIT, threadId);
    let appended = ACTIVITY_RETENTION_LIMIT;
    let evicted = await snapshotRead(host, threadId);
    while (evicted.items.some((item) => item.id === "f-1-bulk-0")) {
      assert.deepEqual(evicted.history, nothingOlder, `${appended} rows, none evicted`);
      assert.ok(
        appended <= ACTIVITY_RETENTION_LIMIT + ACTIVITY_RETENTION_SLACK,
        "the first trim comes within the slack"
      );
      await bulkActivities(host, "f-1", 1, threadId, appended);
      appended += 1;
      evicted = await snapshotRead(host, threadId);
    }

    // The first trim: history begins at the window's positional start, the
    // oldest of its newest ACTIVITY_RETENTION_LIMIT parent rows.
    const parentRows = evicted.items.filter(
      (item) => item.kind === "activity" && item.agentId === undefined
    );
    const windowFirst = parentRows[parentRows.length - ACTIVITY_RETENTION_LIMIT];
    const f1 = evicted.turns.find((turn) => turn.turnId === "f-1");
    const windowStart = windowFirst ? index.itemPosition(threadId, windowFirst.id) : null;
    assert.ok(f1 && windowStart);
    assert.deepEqual(evicted.history, {
      indexed: true,
      hasOlder: true,
      beforeCursor: encodeHistoryCursor({
        threadId,
        beforeAnchorAt: f1.requestedAt,
        beforeTurnId: "f-1",
        beforeSeq: windowStart.seq
      }),
      oldestRetainedOrdinal: 1,
      totalTurns: 1
    });
    await host.stop();
  });

  it("stamps an unindexed snapshot `indexed: false`, and refuses history with INDEX_UNAVAILABLE", async () => {
    for (const index of [undefined, createUnavailableThreadIndex()]) {
      const host = createTestHost(index ? { index } : {});
      const threadId = await host.createThread();
      await seedTurn(host, "u-1");
      const thread = await snapshotRead(host, threadId);
      assert.deepEqual(thread.history, {
        indexed: false,
        hasOlder: false,
        beforeCursor: null,
        oldestRetainedOrdinal: null,
        totalTurns: 0
      });
      await assert.rejects(host.orchestrator.readHistory(threadId, {}), (error: unknown) => {
        assert.ok(isAgentChatCommandError(error));
        assert.equal(error.code, "INDEX_UNAVAILABLE");
        assert.equal(error.status, 503);
        return true;
      });
      await host.stop();
    }
  });

  it("a failed index read is INDEX_UNAVAILABLE, never the end of the history or an empty search", async (t) => {
    const { index, host, filePath } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "d-1");
    await bulkActivities(host, "d-1", 600, threadId);
    const { history } = await snapshotRead(host, threadId);
    assert.equal(history?.hasOlder, true);
    const page = await host.orchestrator.readHistory(threadId, {});

    // Another connection takes the index's tables away under it: its reads fail, the file stays open.
    const Database = createRequire(import.meta.url)("better-sqlite3") as typeof BetterSqlite3;
    const damaging = new Database(filePath);
    damaging.exec("ALTER TABLE items RENAME TO lost_items; ALTER TABLE threads RENAME TO lost_threads;");
    assert.equal(index.available, true);
    assert.equal((await snapshotRead(host, threadId)).history?.indexed, false);
    await assert.rejects(
      host.orchestrator.readHistory(threadId, {}),
      (error: unknown) => isAgentChatCommandError(error) && error.code === "INDEX_UNAVAILABLE" && error.status === 503
    );
    assert.equal(host.orchestrator.searchThreads({ q: "hello", limit: 5 }).indexed, false);

    damaging.exec("ALTER TABLE lost_items RENAME TO items; ALTER TABLE lost_threads RENAME TO threads;");
    damaging.close();
    assert.deepEqual((await snapshotRead(host, threadId)).history, history);
    assert.deepEqual(await host.orchestrator.readHistory(threadId, {}), page, "the same request answers again");
  });

  it("walks one monster turn back in blocks of 400 — contiguous, lossless, no row twice", async (t) => {
    const { host } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "m-1", { settle: false });
    await bulkActivities(host, "m-1", 1_500, threadId);
    const thread = await snapshotRead(host, threadId);
    assert.equal(thread.history?.hasOlder, true);

    const pages = await walkHistory(host, threadId, thread.history?.beforeCursor ?? null);
    assert.deepEqual(
      pages.map((page) => activityIds(page.items).length),
      [400, 400, 200]
    );
    for (const page of pages) {
      assert.deepEqual(page.turns.map((turn) => turn.turnId), ["m-1"], "turns describe the block");
    }
    assertLossless(host, threadId, thread.items, pages);
    assertPageEnds(thread.items, pages);
    // The oldest block reaches the log's start: the turn's own prompt.
    assert.ok(pages.at(-1)!.items.some((item) => item.id === "user:m-1"));
    assert.equal(pages.at(-1)!.page.beforeCursor, null);

    // A malformed or foreign cursor is a first-page request.
    for (const before of [
      "not a cursor",
      encodeHistoryCursor({ threadId: "other", beforeAnchorAt: "x", beforeTurnId: "y", beforeSeq: 3 })
    ]) {
      assert.deepEqual(await host.orchestrator.readHistory(threadId, { before }), pages[0]);
    }
    assert.deepEqual(await host.orchestrator.readHistory(threadId, {}), pages[0]);
    await host.stop();
  });

  it("delivers a message streamed across a block boundary whole, on exactly one page", async (t) => {
    const { host } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "c-1", { settle: false });
    // 1 000 rows: the window keeps #500..#999, the first block is #100..#499,
    // so its start (#100) falls inside the message streamed around it.
    const chunk = (text: string, streaming = true) =>
      host.orchestrator.ingestionSink(threadId, [
        sinkEvent(host, threadId, `streamed:${text || "close"}`, "thread.message-sent", {
          messageId: "streamed",
          role: "assistant",
          text,
          streaming,
          turnId: "c-1"
        })
      ]);
    await bulkActivities(host, "c-1", 95, threadId);
    await chunk("one ");
    await bulkActivities(host, "c-1", 3, threadId, 95);
    await chunk("two ");
    await bulkActivities(host, "c-1", 5, threadId, 98);
    await chunk("three ");
    await bulkActivities(host, "c-1", 3, threadId, 103);
    await chunk("", false);
    await bulkActivities(host, "c-1", 894, threadId, 106);

    const thread = await snapshotRead(host, threadId);
    const pages = await walkHistory(host, threadId, thread.history?.beforeCursor ?? null);
    const holding = pages.filter((page) => page.items.some((item) => item.id === "streamed"));
    assert.equal(holding.length, 1, "on exactly one page");
    const message = holding[0]!.items.find((item) => item.id === "streamed");
    assert.equal(message?.kind === "message" ? message.text : null, "one two three ");
    assertLossless(host, threadId, thread.items, pages);
    assertPageEnds(thread.items, pages);
    await host.stop();
  });

  it("walks back across turn boundaries, and honours the `turns` soft cap", async (t) => {
    const { host } = await indexedHost(t);
    const threadId = await host.createThread();
    for (const turnId of ["t-1", "t-2", "t-3"]) {
      host.clock.advance(1_000);
      await seedTurn(host, turnId, { checkpointTurnCount: Number(turnId.slice(2)) });
      await bulkActivities(host, turnId, 350, threadId);
    }
    const thread = await snapshotRead(host, threadId);
    // The window holds t-2's last 150 rows and all of t-3's.
    assert.equal(thread.history?.oldestRetainedOrdinal, 2);

    const pages = await walkHistory(host, threadId, thread.history?.beforeCursor ?? null);
    assert.deepEqual(
      pages.map((page) => page.turns.map((turn) => [turn.turnId, turn.ordinal])),
      [
        [
          ["t-1", 1],
          ["t-2", 2]
        ],
        [["t-1", 1]]
      ],
      "a block spans the t-1/t-2 boundary"
    );
    assert.deepEqual(pages.map((page) => activityIds(page.items).length), [400, 150]);
    assertLossless(host, threadId, thread.items, pages);
    // Each seeded turn's checkpoint lands ahead of its rows: t-2's inside the
    // first block, t-1's inside the second.
    assert.deepEqual(
      pages.map((page) => page.checkpoints.map((checkpoint) => checkpoint.turnId)),
      [["t-2"], ["t-1"]]
    );

    // One turn per block: the first stops at t-2's opening prompt.
    const capped = await walkHistory(host, threadId, thread.history?.beforeCursor ?? null, 1);
    assert.deepEqual(
      capped.map((page) => page.turns.map((turn) => turn.turnId)),
      [["t-2"], ["t-1"]]
    );
    assert.ok(capped[0]!.items.some((item) => item.id === "user:t-2"));
    assert.deepEqual(capped.map((page) => activityIds(page.items).length), [200, 350]);
    assertLossless(host, threadId, thread.items, capped);
    await host.stop();
  });

  it("leaves a revert's cut out of the block that spans it", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    for (const [position, turnId] of ["v-1", "v-2", "v-3", "v-4"].entries()) {
      host.clock.advance(1_000);
      await seedTurn(host, turnId, { checkpointTurnCount: position + 1 });
      await bulkActivities(host, turnId, 2, threadId);
    }
    await host.orchestrator.command(threadId, "revert", { commandId: cmd(), targetTurnCount: 2 });
    await host.settle();
    for (const turnId of ["n-3", "n-4"]) {
      host.clock.advance(1_000);
      await seedTurn(host, turnId);
      await bulkActivities(host, turnId, 2, threadId);
    }
    const n4 = index.turnById(threadId, "n-4");
    const n4Row = index.itemPosition(threadId, "n-4-bulk-0");
    assert.ok(n4 && n4Row);
    const page = await host.orchestrator.readHistory(threadId, {
      before: encodeHistoryCursor({
        threadId,
        beforeAnchorAt: n4.requestedAt,
        beforeTurnId: "n-4",
        beforeSeq: n4Row.seq
      })
    });
    assert.deepEqual(
      page.turns.map((turn) => [turn.turnId, turn.ordinal]),
      [
        ["v-1", 1],
        ["v-2", 2],
        ["n-3", 3],
        ["n-4", 4]
      ]
    );
    const messages = page.items.filter((item) => item.kind === "message").map((item) => item.id);
    assert.deepEqual(messages, ["user:v-1", "user:v-2", "user:n-3", "user:n-4"]);
    assert.ok(!page.items.some((item) => item.id.startsWith("v-3") || item.id.startsWith("v-4")));
    assert.equal(page.page.beforeCursor, null);
    await host.stop();
  });

  it("an old row retention keeps out of order does not pull the boundary back", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "k-1", { settle: false });
    // A compaction marker is exempt from the window: it outlives the rows
    // around it, and must not become where history begins.
    await compactionMarker(host, "kept-marker", threadId);
    await bulkActivities(host, "k-1", 600, threadId);
    const thread = await snapshotRead(host, threadId);
    assert.ok(thread.items.some((item) => item.id === "kept-marker"));
    assert.ok(!thread.items.some((item) => item.id === "k-1-bulk-0"), "the window has evicted");
    // The window's positional start — its newest 500 parent rows — whatever
    // slack past them it still holds.
    const windowStart = index.itemPosition(threadId, "k-1-bulk-100");
    assert.ok(windowStart);
    assert.equal(decodeHistoryCursor(thread.history!.beforeCursor!, threadId)?.beforeSeq, windowStart.seq);
    const pages = await walkHistory(host, threadId, thread.history?.beforeCursor ?? null);
    assert.deepEqual(pages.map((page) => activityIds(page.items).length), [101]);
    assert.deepEqual(
      pages[0]!.turns.map((turn) => turn.rewindable),
      [false],
      "the compaction lies after the turn's prompt"
    );
    await host.stop();
  });

  it("a cursor whose activity was rewritten since ends the block just past the one below it", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "r-1", { settle: false });
    await bulkActivities(host, "r-1", 10, threadId);
    const r1 = index.turnById(threadId, "r-1");
    const boundary = index.itemPosition(threadId, "r-1-bulk-5");
    assert.ok(r1 && boundary);
    const before = encodeHistoryCursor({
      threadId,
      beforeAnchorAt: r1.requestedAt,
      beforeTurnId: "r-1",
      beforeSeq: boundary.seq
    });
    // The same row, written again: its latest line moves on.
    await bulkActivities(host, "r-1", 1, threadId, 5);
    assert.equal(index.itemPositionBySeq(threadId, boundary.seq), null);
    const page = await host.orchestrator.readHistory(threadId, { before });
    assert.deepEqual(activityIds(page.items), [0, 1, 2, 3, 4].map((n) => `r-1-bulk-${n}`));
    await host.stop();
  });

  it("an empty page when nothing is older", async (t) => {
    const { host } = await indexedHost(t);
    const threadId = await host.createThread();
    await seedTurn(host, "o-1");
    await bulkActivities(host, "o-1", 3, threadId);
    for (const query of [{}, { turns: 5 }]) {
      assert.deepEqual(await host.orchestrator.readHistory(threadId, query), {
        threadId,
        turns: [],
        items: [],
        checkpoints: [],
        page: { beforeCursor: null },
        seq: host.store.logs.get(threadId)!.length
      });
    }
    await host.stop();
  });

  /** Fifteen settled turns, each its prompt and three rows; the index caught up. */
  async function fifteenTurns(host: TestHost, index: ThreadIndex | null): Promise<string> {
    const threadId = await host.createThread();
    for (let n = 1; n <= 15; n += 1) {
      host.clock.advance(1_000);
      await seedTurn(host, `w-${n}`, { threadId });
      await bulkActivities(host, `w-${n}`, 3, threadId);
    }
    await host.settle();
    await index?.drain();
    return threadId;
  }

  async function recentRead(host: TestHost, threadId: string) {
    const read = await host.orchestrator.readThread(threadId, undefined, { window: "recent" });
    assert.equal(read.kind, "snapshot");
    if (read.kind !== "snapshot") throw new Error("unreachable");
    return read.thread;
  }

  const rowKey = (item: ThreadItem) => `${item.kind}:${item.id}`;

  it("a bounded snapshot leaves the settled turns before its latest to load older, and its cursor pages back exactly those rows", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await fifteenTurns(host, index);
    const full = await snapshotRead(host, threadId);
    const recent = await recentRead(host, threadId);

    // The newest ten turns whole; everything but the window's rows is the snapshot's own.
    const { items: _fullItems, history: _fullHistory, ...fullRest } = full;
    const { items: _recentItems, history: _recentHistory, ...recentRest } = recent;
    assert.deepEqual(recentRest, fullRest, "turns, checkpoints, pending, roster, head and seq are untouched");
    const kept = new Set(recent.items.map(rowKey));
    const dropped = full.items.filter((item) => !kept.has(rowKey(item)));
    const keptTurns = Array.from({ length: 10 }, (_unused, at) => `w-${at + 6}`);
    assert.deepEqual(
      recent.items.map(rowKey),
      full.items.filter((item) => keptTurns.some((turnId) => item.id.startsWith(`${turnId}-`) || item.id === `user:${turnId}`)).map(rowKey)
    );
    assert.deepEqual(
      dropped.map(rowKey),
      [1, 2, 3, 4, 5].flatMap((n) => [`message:user:w-${n}`, ...[0, 1, 2].map((row) => `activity:w-${n}-bulk-${row}`)])
    );

    // The cursor names the line the kept window begins at: w-6's prompt.
    const w6 = index.turnById(threadId, "w-6");
    assert.ok(w6);
    const cut = encodeHistoryCursor({ threadId, beforeAnchorAt: w6.requestedAt, beforeTurnId: "w-6", beforeSeq: w6.firstSeq });
    assert.deepEqual(recent.history, {
      indexed: true,
      hasOlder: true,
      beforeCursor: cut,
      oldestRetainedOrdinal: 6,
      totalTurns: 15,
      windowCut: cut
    });

    // Load older: exactly the dropped rows, as the full snapshot held them, each once, in order.
    const pages = await walkHistory(host, threadId, recent.history?.beforeCursor ?? null);
    assert.equal(pages[0]?.page.endItemId, "user:w-6", "the first page ends where the window begins");
    const paged = [...pages].reverse().flatMap((page) => page.items);
    assert.deepEqual(paged, dropped, "no gap, no duplicate, the same content");
    assert.equal(pages.at(-1)!.page.beforeCursor, null);

    // The persisted fold is untouched: the next whole read is the same window.
    assert.deepEqual(await snapshotRead(host, threadId), full);
    await host.stop();
  });

  it("where the window's own boundary lies above the cut, its cursor stands, and its pages hold what the frame left out", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await fifteenTurns(host, null);
    // The latest turn outgrows the parent window: the fold evicts every older turn's rows but
    // their prompts, so history begins inside w-15.
    await bulkActivities(host, "w-15", ACTIVITY_RETENTION_LIMIT + ACTIVITY_RETENTION_SLACK, threadId, 3);
    await index.drain();
    const full = await snapshotRead(host, threadId);
    const recent = await recentRead(host, threadId);
    assert.equal(full.history?.oldestRetainedOrdinal, 15);
    assert.deepEqual(recent.history, full.history, "the window's own bounds");
    const kept = new Set(recent.items.map(rowKey));
    const dropped = full.items.filter((item) => !kept.has(rowKey(item)));
    assert.deepEqual(dropped.map(rowKey), [1, 2, 3, 4, 5].map((n) => `message:user:w-${n}`));
    const pages = await walkHistory(host, threadId, recent.history?.beforeCursor ?? null);
    const paged = new Map(pages.flatMap((page) => page.items).map((item) => [rowKey(item), item]));
    for (const item of dropped) {
      assert.deepEqual(paged.get(rowKey(item)), item, `${item.id} is a page away`);
    }
    await host.stop();
  });

  it("a page asked without a cursor but with the window's cut never ends below that cut, and without it is as ever", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await fifteenTurns(host, index);
    const full = await snapshotRead(host, threadId);
    const unbounded = await host.orchestrator.readHistory(threadId, {});
    const recent = await recentRead(host, threadId);
    const windowCut = recent.history?.windowCut;
    assert.ok(windowCut);
    // Any other cursorless request: the block below the whole window, as the host holds it —
    // which, nothing evicted, is nothing at all.
    assert.deepEqual(await host.orchestrator.readHistory(threadId, {}), unbounded);
    assert.deepEqual(unbounded.items, []);
    // A client whose bounded window evicted a row asks without the snapshot's cursor, naming
    // the cut: the page ends there, so every row that snapshot left out is a page away.
    const first = await host.orchestrator.readHistory(threadId, { windowCut });
    assert.equal(first.page.endItemId, "user:w-6");
    assert.deepEqual(first, await host.orchestrator.readHistory(threadId, { before: windowCut }));
    // A cursor wins over the cut, and a cut that is not one of ours is none.
    assert.deepEqual(await host.orchestrator.readHistory(threadId, { windowCut: "not a cursor" }), unbounded);
    const pages = [first, ...(await walkHistory(host, threadId, first.page.beforeCursor))];
    const paged = new Set(pages.flatMap((page) => page.items).map(rowKey));
    const windowRows = new Set(recent.items.map(rowKey));
    assert.deepEqual(
      full.items.filter((item) => !paged.has(rowKey(item)) && !windowRows.has(rowKey(item))),
      [],
      "nothing is lost"
    );
    await host.stop();
  });

  it("a bounded snapshot with on-demand agent rows: the trim first, then the settled agents' rows; their anchors stay in trimmed turns, and the frame brings every row back", async (t) => {
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    const agentRow = (id: string, turnId: string, activityKind: string, payload: Record<string, unknown>, agentId?: string) =>
      sinkEvent(host, threadId, `ingest-${id}`, "thread.activity-appended", {
        activity: {
          kind: "activity",
          id,
          tone: "tool",
          activityKind,
          summary: activityKind,
          payload,
          turnId,
          createdAt: host.clock.nowIso(),
          updatedAt: host.clock.nowIso(),
          ...(agentId !== undefined ? { agentId } : {})
        }
      });
    for (let n = 1; n <= 15; n += 1) {
      host.clock.advance(1_000);
      await seedTurn(host, `w-${n}`, { threadId });
      await bulkActivities(host, `w-${n}`, 3, threadId);
      if (n === 2 || n === 14) {
        const agent = n === 2 ? "old-a" : "new-b";
        const turnId = `w-${n}`;
        await host.orchestrator.ingestionSink(threadId, [
          agentRow(`${agent}-launch`, turnId, "task.started", { taskId: agent, agentKind: "agent", title: agent }),
          agentRow(`${agent}-1-start`, turnId, "tool.started", { toolUseId: `${agent}-1`, title: "Bash" }, agent),
          agentRow(`${agent}-1-done`, turnId, "tool.completed", { toolUseId: `${agent}-1`, title: "Bash" }, agent),
          agentRow(`${agent}-end`, turnId, "task.completed", { taskId: agent, agentKind: "agent", status: "completed" })
        ]);
      }
    }
    await host.settle();
    await index.drain();
    const full = await snapshotRead(host, threadId);
    const recent = await recentRead(host, threadId);
    const both = await host.orchestrator.readThread(threadId, undefined, { window: "recent", agentRows: "on-demand" });
    assert.equal(both.kind, "snapshot");
    if (both.kind !== "snapshot") return;
    const ids = (items: readonly ThreadItem[]) => items.map((item) => item.id);
    assert.ok(recent.items.length < full.items.length, "the trim cut older turns");
    assert.ok(!ids(recent.items).includes("w-2-bulk-0"));
    // The trim keeps every agent's rows; the omission then takes the settled agents' own.
    for (const id of ["old-a-1-start", "old-a-1-done", "new-b-1-start"]) {
      assert.ok(ids(recent.items).includes(id), `${id}: the trim keeps it`);
      assert.ok(!ids(both.thread.items).includes(id), `${id}: on demand`);
    }
    for (const id of ["old-a-launch", "old-a-end", "new-b-launch", "new-b-end"]) {
      assert.ok(ids(both.thread.items).includes(id), `${id}: an anchor stays, in a trimmed turn too`);
    }
    assert.deepEqual(both.thread.omittedAgentIds, ["new-b", "old-a"]);
    assert.deepEqual(both.thread.history, recent.history, "the trim's bounds, its window cut included");
    assert.deepEqual(ids(both.thread.items), ids(recent.items).filter((id) => !/-1-(start|done)$/.test(id)));
    // The frame: the agent's rows as the full window holds them.
    const frame = host.orchestrator.agentRowsFrame(threadId, ["old-a"]);
    assert.ok(frame);
    assert.deepEqual(frame.items, full.items.filter((item) => item.agentId === "old-a"));
  });

  it("a bounded read is the whole window without a usable index, or one that has not caught up", async (t) => {
    const unindexed = createTestHost();
    const threadId = await fifteenTurns(unindexed, null);
    assert.deepEqual(await recentRead(unindexed, threadId), await snapshotRead(unindexed, threadId));
    await unindexed.stop();

    const { index } = await indexedHost(t);
    const behind = createTestHost({ index: { ...index, coverage: async () => "catching-up" } });
    const caughtUpLater = await fifteenTurns(behind, index);
    assert.deepEqual(await recentRead(behind, caughtUpLater), await snapshotRead(behind, caughtUpLater));
    await behind.stop();
  });

  it("searches through the index, and answers `indexed: false` without one", async (t) => {
    const none = createTestHost();
    assert.deepEqual(none.orchestrator.searchThreads({ q: "hello", limit: 5 }), {
      query: "hello", hits: [], truncated: false, indexed: false
    });
    await none.stop();
    const { index, host } = await indexedHost(t);
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hello first" });
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hello second" });
    await host.settle();
    await index.drain();
    const found = host.orchestrator.searchThreads({ q: "hello", limit: 1, projectPath: "/work/project" });
    assert.equal(found.indexed, true);
    assert.equal(found.truncated, true);
    assert.equal(found.hits.length, 1);
    assert.equal(found.hits[0]?.threadId, threadId);
    assert.equal(found.hits[0]?.role, "user");
    assert.deepEqual(host.orchestrator.searchThreads({ q: "hello", limit: 5, projectPath: "/work/other" }).hits, []);
    assert.deepEqual(host.orchestrator.searchThreads({ q: "   ", limit: 2 }).hits, []);
    await host.stop();
  });});

describe("orchestrator — attachment delivery", () => {
  /**
   * Real files, because the turn effect stats every attachment before it
   * sends. The fake store maps an id straight to its `sourcePath`, so
   * `<dir>/<name>` is also the path `resolveAttachment` answers (and a
   * message-mode echo names).
   */
  async function withFiles(
    files: Record<string, number>,
    run: (paths: Record<string, string>) => Promise<void>
  ): Promise<void> {
    const dir = await mkdtemp(join(tmpdir(), "agent-host-lines-"));
    try {
      const paths: Record<string, string> = {};
      for (const [name, sizeBytes] of Object.entries(files)) {
        const path = join(dir, name);
        await writeFile(path, Buffer.alloc(sizeBytes, 0x61));
        paths[name] = path;
      }
      await run(paths);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }

  const sentTurns = (host: TestHost): SendTurnInput[] =>
    host.adapter.calls
      .filter((call) => call.kind === "sendTurn")
      .map((call) => call.detail as SendTurnInput);

  const userMessages = (host: TestHost, threadId = "thread-1") =>
    (host.store.logs.get(threadId) ?? []).filter(
      (event): event is Extract<DomainEvent, { type: "thread.message-sent" }> =>
        event.type === "thread.message-sent"
    );

  it("hands the adapter every attachment with the size the host STAT'd, and the text as typed", async () => {
    await withFiles({ "shot.png": 5, "report.pdf": 12 }, async (paths) => {
      const host = createTestHost();
      const threadId = await host.createThread();
      const shot = await host.store.putAttachment({
        threadId,
        name: "shot.png",
        mimeType: "image/png",
        sourcePath: paths["shot.png"]!
      });
      const report = await host.store.putAttachment({
        threadId,
        name: "report.pdf",
        mimeType: "application/pdf",
        sourcePath: paths["report.pdf"]!
      });
      // The client DECLARES a size; the host stats the file, and that size wins.
      const image: AttachmentRef = {
        type: "image",
        id: shot.id,
        name: "shot.png",
        mimeType: "image/png",
        sizeBytes: 999
      };

      await host.orchestrator.command(threadId, "turn", {
        commandId: cmd(),
        input: "summarise",
        attachments: [image, report]
      });
      await host.settle();

      // The host adds nothing to the text: an adapter names whatever it does
      // not ingest natively in its own `Attached files:` block.
      assert.equal(host.adapter.lastTurn?.input, "summarise");
      assert.deepEqual(host.adapter.lastTurn?.attachments, [
        { ...image, sizeBytes: 5 },
        { type: "file", id: report.id, name: "report.pdf", mimeType: "application/pdf", sizeBytes: 12 }
      ]);
      assert.equal(userMessages(host).at(-1)?.payload.text, "summarise");
      await host.stop();
    });
  });

  it("a steer resolves and stats its files too", async () => {
    await withFiles({ "notes.md": 4 }, async (paths) => {
      const host = createTestHost();
      const threadId = await host.createThread();
      await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "first" });
      await host.settle();
      const notes = await host.store.putAttachment({
        threadId,
        name: "notes.md",
        sourcePath: paths["notes.md"]!
      });
      await host.orchestrator.command(threadId, "turn", {
        commandId: cmd(),
        input: "steer",
        attachments: [notes]
      });
      await host.settle();

      const sends = sentTurns(host);
      assert.equal(sends.length, 2);
      assert.equal(sends[1]?.input, "steer");
      assert.equal(sends[1]?.attachments[0]?.sizeBytes, 4);
      const starts = (host.store.logs.get(threadId) ?? []).filter(
        (event) => event.type === "thread.turn-start-requested"
      );
      assert.equal(starts.length, 1, "still a steer, not a second turn");
      await host.stop();
    });
  });

  it("a message-mode answer's steer carries its files, and its text already names them", async () => {
    await withFiles({ "notes.md": 4 }, async (paths) => {
      const host = createTestHost();
      const threadId = await host.createThread();
      await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
      await host.settle();
      await openQuestion(host, "codex-async:t:2", { dismissible: true });
      await host.settle();
      const notes = await host.store.putAttachment({
        threadId,
        name: "notes.md",
        sourcePath: paths["notes.md"]!
      });

      await host.orchestrator.command(threadId, "answer", {
        commandId: cmd(),
        requestId: "codex-async:t:2",
        answers: { "Which branch?": "main" },
        attachmentsByQuestionId: { "Which branch?": [notes] }
      });
      await host.settle();

      const echo = `Which branch?\nmain\nAttached file: notes.md (${paths["notes.md"]})`;
      assert.equal(host.adapter.lastTurn?.input, echo);
      assert.equal(host.adapter.lastTurn?.attachments[0]?.sizeBytes, 4);
      const message = userMessages(host).find(
        (event) => event.payload.messageId === "async-answer:codex-async:t:2"
      );
      assert.equal(message?.payload.text, echo);
      await host.stop();
    });
  });

  it("an answer naming a file the host no longer has is refused, and the card stays open", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openQuestion(host, "q-ghost", { dismissible: false });
    await openQuestion(host, "codex-async:t:9", { dismissible: true });
    await host.settle();
    const ghost = { type: "file" as const, id: "thread-1-404", name: "ghost.md", sizeBytes: 1 };
    const logged = (host.store.logs.get(threadId) ?? []).length;

    for (const requestId of ["q-ghost", "codex-async:t:9"]) {
      await assert.rejects(
        host.orchestrator.command(threadId, "answer", {
          commandId: cmd(),
          requestId,
          answers: { "Which branch?": "main" },
          attachmentsByQuestionId: { "Which branch?": [ghost] }
        }),
        (error: unknown) =>
          isAgentChatCommandError(error) &&
          error.code === "INVALID_COMMAND"
      );
    }
    await host.settle();

    assert.equal((host.store.logs.get(threadId) ?? []).length, logged, "nothing was committed");
    assert.equal(host.adapter.calls.some((call) => call.kind === "respondToUserInput"), false);
    assert.deepEqual(
      host.orchestrator.summary(threadId)?.pendingRequests.map((request) => request.requestId),
      ["q-ghost", "codex-async:t:9"],
      "both cards are still open"
    );
    await host.stop();
  });

  it("a turn naming an attachment the host does not have is refused as a row, and nothing is sent", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "read this",
      attachments: [{ type: "file", id: "thread-1-404", name: "ghost.md", sizeBytes: 1 }]
    });
    await host.settle();

    assert.equal(sentTurns(host).length, 0);
    const refused = (host.store.logs.get(threadId) ?? []).filter(
      (event) =>
        event.type === "thread.activity-appended" &&
        event.payload.activity.activityKind === "provider.turn.start.failed"
    );
    assert.equal(refused.length, 1);
    await host.stop();
  });
});

describe("orchestrator — the box turn-start hook", () => {
  it("is told of every live turn start with the thread's launch, never of a replayed one", async () => {
    const started: Array<{ threadId: string; launch: unknown }> = [];
    const host = createTestHost({ onTurnStarted: (input) => void started.push(input) });
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const turnId = host.adapter.turnIds[0]!;

    const consumed = host.orchestrator.consume(host.adapter);
    host.adapter.emit({
      ...turnBoundary(host, "turn.started", "replayed-turn", threadId),
      raw: { source: HISTORICAL_RAW_SOURCE, method: "history", payload: {} }
    } as unknown as RuntimeEvent);
    host.adapter.emit(turnBoundary(host, "turn.started", turnId, threadId));
    host.adapter.emit(turnBoundary(host, "turn.completed", turnId, threadId));
    await until(() => host.checkpoints.turnEndRequests.some((request) => request.turnId === turnId));
    await host.settle();

    assert.deepEqual(
      started.map((input) => input.threadId),
      [threadId]
    );
    assert.deepEqual(started[0]!.launch, host.orchestrator.launchConfig(threadId));
    host.adapter.close();
    await consumed;
    await host.stop();
  });

  it("a failing turn-start hook does not stop turn completion", async () => {
    const host = createTestHost({
      onTurnStarted: () => {
        throw new Error("hook broke");
      }
    });
    Object.assign(host.ingestion, createIngestion({
      sink: host.orchestrator.ingestionSink,
      liveness: createLivenessRegistry({ clock: host.clock }),
      clock: host.clock
    }));
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await host.settle();
    const turnId = host.adapter.turnIds[0]!;

    const consumed = host.orchestrator.consume(host.adapter);
    host.adapter.emit(turnBoundary(host, "turn.started", turnId, threadId));
    host.adapter.emit(turnBoundary(host, "turn.completed", turnId, threadId));
    host.adapter.close();
    await consumed;
    await host.settle();

    assert.equal((await snapshotRead(host, threadId)).turns.at(-1)?.state, "completed");
    await host.stop();
  });
});

describe("orchestrator — a message over pending approvals redirects the agent", () => {
  it("declines every approval the user saw, with the redirect flag, THEN steers the message — once per command", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openApproval(host, "req-2");
    await host.settle();

    const redirectId = cmd();
    const body = { commandId: redirectId, input: "use the staging bucket instead", declineApprovals: ["req-2", "req-1"] };
    await host.orchestrator.command(threadId, "turn", body);
    await host.settle();
    // A retry under the same id is the receipt's: nothing is declined or sent again.
    await host.orchestrator.command(threadId, "turn", body);
    await host.settle();

    const calls = host.adapter.calls.filter(
      (call) => call.kind === "respondToApproval" || call.kind === "sendTurn"
    );
    assert.deepEqual(
      calls.map((call) => call.kind),
      ["sendTurn", "respondToApproval", "respondToApproval", "sendTurn"],
      "both declines reach the provider before the steer"
    );
    assert.deepEqual(
      calls.filter((call) => call.kind === "respondToApproval").map((call) => call.detail),
      [
        { requestId: "req-1", decision: "decline", redirect: true },
        { requestId: "req-2", decision: "decline", redirect: true }
      ]
    );
    assert.equal(host.adapter.lastTurn?.input, "use the staging bucket instead");
    const responses = (host.store.logs.get(threadId) ?? []).filter(
      (event) => event.type === "thread.approval-response-requested"
    );
    assert.deepEqual(
      responses.map((event) => [event.commandId, (event.payload as { requestId: string; decision: string }).requestId, (event.payload as { decision: string }).decision]),
      [[redirectId, "req-1", "decline"], [redirectId, "req-2", "decline"]]
    );
    const starts = (host.store.logs.get(threadId) ?? []).filter(
      (event) => event.type === "thread.turn-start-requested"
    );
    assert.equal(starts.length, 1, "the redirect steers the running turn");
    await host.stop();
  });

  it("an approval the user never saw refuses the whole send: nothing is declined, nothing is sent", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openApproval(host, "req-new");
    await host.settle();
    const sendsBefore = host.adapter.calls.filter((call) => call.kind === "sendTurn").length;
    const logBefore = (host.store.logs.get(threadId) ?? []).length;

    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "turn", {
          commandId: cmd(),
          input: "stop that",
          declineApprovals: ["req-1"]
        }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_REJECTED" &&
        error.message === APPROVAL_ARRIVED_REASON
    );
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "respondToApproval").length, 0);
    assert.equal(host.adapter.calls.filter((call) => call.kind === "sendTurn").length, sendsBefore);
    assert.equal((host.store.logs.get(threadId) ?? []).length, logBefore, "nothing written");
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingApprovals, true);
    await host.stop();
  });

  it("an approval answered meanwhile is skipped, and the message still goes out", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await host.settle();
    await adapterResolution(host, "req-1", "approval", { decision: "accept", requestKind: "command" });
    await host.settle();

    await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "and then tidy up",
      declineApprovals: ["req-1"]
    });
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "respondToApproval").length, 0);
    assert.equal(host.adapter.lastTurn?.input, "and then tidy up");
    await host.stop();
  });

  it("refuses a /compact redirect and a malformed list before anything is written", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await host.settle();

    await assert.rejects(
      () => host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "/compact", declineApprovals: ["req-1"] }),
      (error: unknown) =>
        isAgentChatCommandError(error) && error.code === "COMMAND_REJECTED" && error.message === REDIRECT_COMPACT_REASON
    );
    for (const declineApprovals of ["req-1", [""], [1], {}]) {
      await assert.rejects(
        () => host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "hi", declineApprovals }),
        (error: unknown) => isAgentChatCommandError(error) && error.code === "INVALID_COMMAND"
      );
    }
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "respondToApproval").length, 0);
    await host.stop();
  });
});

describe("orchestrator — an approval is answered once, whoever answers first", () => {
  it("a redirect racing another answer skips the answered approval and declines only the rest", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openApproval(host, "req-2");
    await host.settle();
    // Another tab approves req-1; the provider's resolution has not been ingested yet.
    await host.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-1", decision: "accept" });
    await host.settle();
    assert.equal(host.orchestrator.summary(threadId)?.hasPendingApprovals, true, "req-1 is still pending");

    await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "do it differently",
      declineApprovals: ["req-1", "req-2"]
    });
    await host.settle();

    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToApproval").map((call) => call.detail),
      [
        { requestId: "req-1", decision: "accept" },
        { requestId: "req-2", decision: "decline", redirect: true }
      ],
      "req-1 is answered once, with the user's Approve"
    );
    const responses = (host.store.logs.get(threadId) ?? [])
      .filter((event) => event.type === "thread.approval-response-requested")
      .map((event) => event.payload as { requestId: string; decision: string });
    assert.deepEqual(responses, [
      { requestId: "req-1", decision: "accept" },
      { requestId: "req-2", decision: "decline" }
    ]);
    assert.equal(activityEvents(host).filter((row) => row.activityKind === "provider.approval.respond.failed").length, 0);
    await host.stop();
  });

  it("an answered approval the redirect does not list is no reason to refuse it", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await openApproval(host, "req-2");
    await host.settle();
    // req-2 arrived and was approved over MCP after the user looked.
    await host.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-2", decision: "accept" });
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "stop that", declineApprovals: ["req-1"] });
    await host.settle();
    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToApproval").map((call) => call.detail),
      [
        { requestId: "req-2", decision: "accept" },
        { requestId: "req-1", decision: "decline", redirect: true }
      ]
    );
    await host.stop();
  });

  it("a second answer to an answered approval is refused; a failed answer can be given again", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(host, "req-1");
    await host.settle();
    const first = { commandId: cmd(), requestId: "req-1", decision: "accept" };
    await host.orchestrator.command(threadId, "approval", first);
    await host.settle();
    // The same command again is its receipt's, not a refusal.
    await host.orchestrator.command(threadId, "approval", first);
    await assert.rejects(
      () => host.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-1", decision: "decline" }),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_REJECTED" &&
        error.message === APPROVAL_ALREADY_ANSWERED_REASON
    );
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "respondToApproval").length, 1);

    // The provider's resolution lands: the id is free for a new request.
    await adapterResolution(host, "req-1", "approval", { decision: "accept", requestKind: "command" });
    await openApproval(host, "req-2");
    await host.settle();
    host.adapter.failNext("failApproval", new Error("transport closed"));
    await host.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-2", decision: "accept" });
    await host.settle();
    // The answer failed (not a stale request): the card is open to answer again.
    await host.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-2", decision: "accept" });
    await host.settle();
    assert.equal(
      host.adapter.calls.filter((call) => call.kind === "respondToApproval" && (call.detail as { requestId: string }).requestId === "req-2").length,
      2
    );
    await host.stop();
  });

  it("the answer survives a restart: a new host rebuilds it from the log", async () => {
    const first = createTestHost();
    const threadId = await first.createThread();
    await first.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openApproval(first, "req-1");
    await first.settle();
    await first.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-1", decision: "accept" });
    await first.settle();
    await first.stop();

    const next = createTestHost({ store: first.store });
    await next.orchestrator.readThread(threadId);
    await assert.rejects(
      () => next.orchestrator.command(threadId, "approval", { commandId: cmd(), requestId: "req-1", decision: "decline" }),
      (error: unknown) => isAgentChatCommandError(error) && error.message === APPROVAL_ALREADY_ANSWERED_REASON
    );
    await next.stop();
  });
});

describe("orchestrator — a question is answered once, whoever answers first", () => {
  const answer = (requestId: string, choice: string) => ({
    commandId: cmd(),
    requestId,
    answers: { "Which branch?": choice }
  });

  it("a second answer while the first is on its way is refused; its retry is the receipt's", async () => {
    const host = createTestHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openQuestion(host, "q-1", { dismissible: false });
    await host.settle();
    const first = answer("q-1", "main");
    await host.orchestrator.command(threadId, "answer", first);
    await host.settle();
    await host.orchestrator.command(threadId, "answer", first);
    await assert.rejects(
      () => host.orchestrator.command(threadId, "answer", answer("q-1", "develop")),
      (error: unknown) =>
        isAgentChatCommandError(error) &&
        error.code === "COMMAND_REJECTED" &&
        error.message === QUESTION_ALREADY_ANSWERED_REASON
    );
    await host.settle();
    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToUserInput").map((call) => call.detail),
      [{ requestId: "q-1", answers: { "Which branch?": "main" } }]
    );

    // The provider's resolution lands; a new question under the same id takes an answer again.
    await adapterResolution(host, "q-1", "question", { answers: { "Which branch?": "main" } });
    await openQuestion(host, "q-1", { dismissible: false });
    await host.settle();
    await host.orchestrator.command(threadId, "answer", answer("q-1", "develop"));
    await host.settle();
    assert.equal(host.adapter.calls.filter((call) => call.kind === "respondToUserInput").length, 2);
    await host.stop();
  });

  it("the answer survives a restart: a new host rebuilds it from the log", async () => {
    const first = createTestHost();
    const threadId = await first.createThread();
    await first.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openQuestion(first, "q-1", { dismissible: false });
    await first.settle();
    await first.orchestrator.command(threadId, "answer", answer("q-1", "main"));
    await first.settle();
    await first.stop();

    const next = createTestHost({ store: first.store });
    const read = await next.orchestrator.readThread(threadId);
    assert.equal(read.kind, "snapshot");
    if (read.kind !== "snapshot") return;
    assert.deepEqual(read.thread.answeredQuestions?.map(([requestId]) => requestId), ["q-1"], "the snapshot tells clients");
    await assert.rejects(
      () => next.orchestrator.command(threadId, "answer", answer("q-1", "develop")),
      (error: unknown) => isAgentChatCommandError(error) && error.message === QUESTION_ALREADY_ANSWERED_REASON
    );
    await next.stop();
  });
});

describe("orchestrator — a message over a subagent's approval goes to that subagent", () => {
  async function openSubagentApproval(host: TestHost, requestId: string, agentId: string | null): Promise<void> {
    await host.orchestrator.ingestionSink("thread-1", [
      {
        eventId: `ingest-${requestId}`,
        threadId: "thread-1",
        type: "thread.activity-appended",
        payload: {
          activity: {
            kind: "activity",
            id: `approval:${requestId}`,
            tone: "approval",
            activityKind: "approval.requested",
            summary: "Run a command?",
            payload: { requestId, requestKind: "command", ...(agentId !== null ? { requestingAgentId: agentId } : {}) },
            turnId: null,
            createdAt: host.clock.nowIso(),
            updatedAt: host.clock.nowIso()
          }
        },
        occurredAt: host.clock.nowIso(),
        commandId: null,
        causationEventId: null,
        metadata: {}
      }
    ]);
  }
  const feedbackHost = (supports = true) =>
    createTestHost({
      adapters: {
        claude: createScriptedAdapter({
          id: "claude",
          capabilities: supports ? { approvalFeedbackToSubagents: true } : {}
        })
      }
    });

  it("only a subagent's approval: it is declined WITH the user's words, and nothing is steered", async () => {
    const host = feedbackHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openSubagentApproval(host, "req-sub", "task-1");
    await host.settle();
    const sendsBefore = host.adapter.calls.filter((call) => call.kind === "sendTurn").length;
    const startsBefore = (host.store.logs.get(threadId) ?? []).filter((event) => event.type === "thread.turn-start-requested").length;

    await assert.rejects(
      () =>
        host.orchestrator.command(threadId, "turn", {
          commandId: cmd(),
          input: "use the fixtures dir",
          attachments: [{ type: "file", id: "f1", name: "a.txt", sizeBytes: 1 }],
          declineApprovals: ["req-sub"]
        }),
      (error: unknown) => isAgentChatCommandError(error) && error.message === SUBAGENT_FEEDBACK_ATTACHMENTS_REASON
    );
    await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "use the fixtures dir",
      declineApprovals: ["req-sub"]
    });
    await host.settle();

    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToApproval").map((call) => call.detail),
      [{ requestId: "req-sub", decision: "decline", redirect: true, feedback: "use the fixtures dir" }]
    );
    assert.equal(host.adapter.calls.filter((call) => call.kind === "sendTurn").length, sendsBefore, "no steer");
    const log = host.store.logs.get(threadId) ?? [];
    assert.equal(log.filter((event) => event.type === "thread.turn-start-requested").length, startsBefore);
    const recorded = log.filter((event) => event.type === "thread.message-sent").at(-1)?.payload as {
      text: string;
      role: string;
      interactionMode?: string;
    };
    assert.equal(recorded.text, "use the fixtures dir", "the user's words stay in the thread");
    assert.equal(recorded.role, "user");
    assert.equal(recorded.interactionMode, undefined);
    await host.stop();
  });

  it("with a main-agent approval among them: the subagent gets the words, the main agent the redirect and the steer", async () => {
    const host = feedbackHost();
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openSubagentApproval(host, "req-main", null);
    await openSubagentApproval(host, "req-sub", "task-1");
    await host.settle();
    await host.orchestrator.command(threadId, "turn", {
      commandId: cmd(),
      input: "stop and summarise",
      declineApprovals: ["req-main", "req-sub"]
    });
    await host.settle();
    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToApproval").map((call) => call.detail),
      [
        { requestId: "req-main", decision: "decline", redirect: true },
        { requestId: "req-sub", decision: "decline", redirect: true, feedback: "stop and summarise" }
      ]
    );
    assert.equal(host.adapter.lastTurn?.input, "stop and summarise", "the main agent is steered");
    await host.stop();
  });

  it("an adapter that cannot hand a denial's text over keeps the redirect and the steer", async () => {
    const host = feedbackHost(false);
    const threadId = await host.createThread();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "go" });
    await openSubagentApproval(host, "req-sub", "child-1");
    await host.settle();
    await host.orchestrator.command(threadId, "turn", { commandId: cmd(), input: "do it later", declineApprovals: ["req-sub"] });
    await host.settle();
    assert.deepEqual(
      host.adapter.calls.filter((call) => call.kind === "respondToApproval").map((call) => call.detail),
      [{ requestId: "req-sub", decision: "decline", redirect: true }]
    );
    assert.equal(host.adapter.lastTurn?.input, "do it later");
    await host.stop();
  });
});

describe("orchestrator — on-demand agent rows", () => {
  /** A settled agent `a` (a big call), a running agent `b`, as an adapter's ingested rows. */
  async function fleet(host: TestHost): Promise<string> {
    const threadId = await host.createThread();
    const at = "1970-01-01T00:00:01.000Z";
    const row = (id: string, activityKind: string, payload: Record<string, unknown>, agentId?: string): AppendableDomainEvent => ({
      eventId: `ingest-${id}`,
      threadId,
      type: "thread.activity-appended",
      payload: {
        activity: {
          kind: "activity",
          id,
          tone: "tool",
          activityKind,
          summary: activityKind,
          payload,
          turnId: null,
          createdAt: at,
          updatedAt: at,
          ...(agentId !== undefined ? { agentId } : {})
        }
      },
      occurredAt: at,
      commandId: null,
      causationEventId: null,
      metadata: {}
    });
    await host.orchestrator.ingestionSink(threadId, [
      row("a-launch", "task.started", { taskId: "a", agentKind: "agent" }),
      row("b-launch", "task.started", { taskId: "b", agentKind: "agent" }),
      // Persisted whole, slimmed on the way to the wire.
      row("a1-done", "tool.completed", { toolUseId: "a1", output: "x".repeat(200_000) }, "a"),
      row("b1-start", "tool.started", { toolUseId: "b1" }, "b"),
      row("a-end", "task.completed", { taskId: "a", agentKind: "agent", status: "completed" })
    ]);
    await host.settle();
    return threadId;
  }

  it("leaves the settled agent's rows out of an opted-in snapshot only, after slimming", async () => {
    const host = createTestHost();
    const threadId = await fleet(host);
    const full = await host.orchestrator.readThread(threadId);
    const again = await host.orchestrator.readThread(threadId, undefined, {});
    assert.equal(JSON.stringify(again), JSON.stringify(full), "no opt-in: the snapshot as it always was");
    const lazy = await host.orchestrator.readThread(threadId, undefined, { agentRows: "on-demand" });
    assert.equal(full.kind, "snapshot");
    assert.equal(lazy.kind, "snapshot");
    if (full.kind !== "snapshot" || lazy.kind !== "snapshot") return;
    assert.equal(lazy.thread.omittedAgentIds?.includes("a"), true);
    assert.equal(lazy.thread.items.some((item) => item.id === "a1-done"), false);
    assert.ok(lazy.thread.items.some((item) => item.id === "a-launch") && lazy.thread.items.some((item) => item.id === "a-end"));
    // The frame carries the row exactly as the full snapshot does: slimmed.
    const frame = host.orchestrator.agentRowsFrame(threadId, ["a"]);
    assert.ok(frame !== null);
    assert.equal(frame.seq, full.thread.seq);
    assert.deepEqual(frame.items, full.thread.items.filter((item) => item.id === "a1-done"));
    assert.ok(JSON.stringify(frame.items).length < 100_000, "slimmed like the snapshot");
    // The fold itself is untouched.
    const after = await host.orchestrator.readThread(threadId);
    assert.equal(JSON.stringify(after), JSON.stringify(full));
    await host.stop();
  });

  it("a replay is never touched by the opt-in, and a thread it has not loaded has no frame", async () => {
    const host = createTestHost();
    const threadId = await fleet(host);
    const replay = await host.orchestrator.readThread(threadId, 1, { agentRows: "on-demand" });
    const plain = await host.orchestrator.readThread(threadId, 1);
    assert.equal(replay.kind, "events");
    assert.deepEqual(replay, plain);
    assert.equal(host.orchestrator.agentRowsFrame("never-loaded", ["a"]), null);
    await host.stop();
  });
});
