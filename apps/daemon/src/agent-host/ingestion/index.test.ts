/**
 * The stateful half: message identity and the streaming merge, the
 * 250 ms / 8 KB batcher and every mandatory flush point, the 50 ms
 * coalescing window, and the rules that need memory across events.
 *
 * Every timing assertion uses Node's native timer mocks; nothing here sleeps.
 */
import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it, mock } from "node:test";

import type { AppendableDomainEvent } from "../services.ts";
import { createLivenessRegistry } from "../orchestration/liveness.ts";
import { createIngestion, type IngestionOptions } from "./index.ts";
import {
  codexPhase,
  FakeClock,
  RecordingLiveness,
  RecordingSink,
  counterIdGen,
  foldAppended,
  resetRuntimeEventCounter,
  runtimeEvent,
  settle
} from "./test-harness.ts";

interface Harness {
  ingestion: ReturnType<typeof createIngestion>;
  sink: RecordingSink;
  advanceTime(ms: number): void;
}

function harness(overrides: Partial<IngestionOptions> = {}): Harness {
  const clock = new FakeClock();
  const sink = new RecordingSink();
  const ingestion = createIngestion({
    sink: sink.sink,
    liveness: new RecordingLiveness(),
    clock,
    idGen: counterIdGen(),
    ...overrides
  });
  return {
    ingestion,
    sink,
    advanceTime: (ms) => {
      clock.advance(ms);
      mock.timers.tick(ms);
    }
  };
}

function messageTexts(sink: RecordingSink): { id: string; text: string; streaming: boolean }[] {
  return sink
    .messages()
    .map((event) => ({
      id: event.payload.messageId,
      text: event.payload.text,
      streaming: event.payload.streaming
    }));
}

/** One message's text as the REAL fold renders it — the bubble the user reads. */
function foldedMessageText(sink: RecordingSink, messageId: string): string | undefined {
  const item = foldAppended(sink.events()).items.find((candidate) => candidate.id === messageId);
  return item?.kind === "message" ? item.text : undefined;
}

function activityOfKind(
  sink: RecordingSink,
  kind: string
): Extract<AppendableDomainEvent, { type: "thread.activity-appended" }>[] {
  return sink.activities().filter((event) => event.payload.activity.activityKind === kind);
}

afterEach(() => mock.timers.reset());

beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout"] });
  resetRuntimeEventCounter();
});

// ---------------------------------------------------------------------------
// message identity and the streaming merge
// ---------------------------------------------------------------------------

describe("message identity", () => {

  it("falls back to the turn id, then the event id", async () => {
    const a = harness();
    await a.ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "x\n\n" },
        { turnId: "turn-7" }
      )
    );
    await a.ingestion.drain();
    assert.equal(messageTexts(a.sink)[0]?.id, "assistant:turn-7");

    const b = harness();
    await b.ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "x\n\n" }, {
        eventId: "ev-42"
      })
    );
    await b.ingestion.drain();
    assert.equal(messageTexts(b.sink)[0]?.id, "assistant:ev-42");
  });

  it("a summary trace and a raw trace over one item become two reasoning messages", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_summary_text", delta: "sum" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: "raw" }, turn)
    );
    await ingestion.flushThread("t1");
    const ids = [...new Set(messageTexts(sink).map((m) => m.id))];
    // Reasoning never resets the segment index on a new base key: summary ->
    // raw -> summary must not reuse the id of the first, finished block.
    assert.deepEqual(ids, ["reasoning:summary:item-1", "reasoning:raw:item-1:segment:1"]);
  });

  it("a delta carries ONLY the new text and a completion carries empty text", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "one\n\n" }, turn)
    );
    advanceTime(250);
    await settle();
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "two\n\n" }, turn)
    );
    await ingestion.ingest(runtimeEvent("turn.completed", { state: "completed" }, turn));
    await ingestion.drain();
    assert.deepEqual(messageTexts(sink), [
      { id: "assistant:item-1", text: "one\n\n", streaming: true },
      { id: "assistant:item-1", text: "two\n\n", streaming: true },
      { id: "assistant:item-1", text: "", streaming: false }
    ]);
  });
});

// ---------------------------------------------------------------------------
// batching
// ---------------------------------------------------------------------------

describe("batching (250 ms / 8 KB)", () => {
  it("holds a partial line until the 250 ms window expires", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "par" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "tial" }, turn)
    );
    assert.equal(sink.messages().length, 0, "nothing should have been written yet");
    advanceTime(250);
    await settle();
    assert.deepEqual(messageTexts(sink), [
      { id: "assistant:item-1", text: "partial", streaming: true }
    ]);
  });

  it("delivers early on a paragraph boundary once the pacing window has passed", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "one\n\n" }, turn)
    );
    // First delivery is unpaced: the buffer has never delivered.
    assert.equal(messageTexts(sink)[0]?.text, "one\n\n");
    sink.reset();
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "two\n\n" }, turn)
    );
    assert.equal(sink.messages().length, 0, "a second paragraph inside 250 ms stays buffered");
    advanceTime(250);
    await settle();
    assert.equal(messageTexts(sink)[0]?.text, "two\n\n");
  });

  it("never splits a code block: an open fence holds past the window", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "```ts\nconst a = 1;\n" },
        turn
      )
    );
    advanceTime(250 * 4);
    await settle();
    assert.equal(sink.messages().length, 0, "an unclosed fence must not be flushed");
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "```\n" }, turn)
    );
    advanceTime(250);
    await settle();
    assert.equal(messageTexts(sink)[0]?.text, "```ts\nconst a = 1;\n```\n");
  });

  it("the 8 KB valve wins over the fence rule", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "```ts\n" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "x".repeat(8192 + 1) },
        turn
      )
    );
    assert.equal(sink.messages().length, 1);
    assert.ok(messageTexts(sink)[0]!.text.length > 8192);
  });

  it("reasoning deltas are buffered on the same machinery", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: "thin" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: "king" }, turn)
    );
    assert.equal(sink.messages().length, 0);
    advanceTime(250);
    await settle();
    assert.deepEqual(messageTexts(sink), [
      { id: "reasoning:raw:item-1", text: "thinking", streaming: true }
    ]);
  });

  it("text delivered before any timer flush keeps the stamp of its first delta", async () => {
    const { ingestion, sink } = harness();
    const at = (second: string, itemId: string) => ({
      turnId: "turn-1",
      itemId,
      createdAt: `2026-09-21T10:00:${second}.000Z`
    });
    // An open fence is held until its item completes; the paragraph is delivered by its second delta.
    for (const [streamKind, delta, overrides] of [
      ["reasoning_text", "```\ncode\n", at("00", "fence")],
      ["command_output", "one line\n", at("01", "call")]
    ] as const) {
      await ingestion.ingest(runtimeEvent("content.delta", { streamKind, delta }, overrides));
    }
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: "command_execution", status: "completed" }, at("08", "call"))
    );
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: "reasoning", status: "completed" }, at("09", "fence"))
    );
    for (const [delta, second] of [["part", "10"], [" one\n\n", "12"]] as const) {
      await ingestion.ingest(
        runtimeEvent("content.delta", { streamKind: "reasoning_text", delta }, at(second, "paragraph"))
      );
    }
    await settle();
    assert.deepEqual(
      activityOfKind(sink, "tool.output").map((event) => event.payload.activity.createdAt),
      ["2026-09-21T10:00:01.000Z"]
    );
    assert.deepEqual(
      sink.messages().filter((event) => event.payload.text !== "").map((event) => event.occurredAt),
      ["2026-09-21T10:00:00.000Z", "2026-09-21T10:00:10.000Z"]
    );
  });

  it("a flush that finds only blank text buffered keeps it for the text that follows", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    const say = async (delta: string) => {
      await ingestion.ingest(runtimeEvent("content.delta", { streamKind: "assistant_text", delta }, turn));
      advanceTime(250);
      await settle();
    };
    await say("First paragraph.");
    await say("\n\n");
    await ingestion.drain();
    await say("Second");
    await say(" ");
    // A subagent's approval delivers what the turn has buffered; the parent's message stays open.
    await ingestion.ingest(
      runtimeEvent(
        "request.opened",
        { requestType: "command_execution_approval", dismissible: false },
        { turnId: "turn-1", requestId: "req-1", agentId: "agent-1" }
      )
    );
    await say("paragraph.");
    assert.equal(
      sink.messages().map((event) => event.payload.text).join(""),
      "First paragraph.\n\nSecond paragraph."
    );
  });

  it("a new reasoning part index inserts the blank line that separates traces", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "reasoning_text", delta: "part one", contentIndex: 0 },
        turn
      )
    );
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "reasoning_text", delta: "part two", contentIndex: 1 },
        turn
      )
    );
    await ingestion.flushThread("t1");
    assert.equal(
      messageTexts(sink)
        .map((m) => m.text)
        .join(""),
      "part one\n\npart two"
    );
  });

  it("command output deltas are buffered per item id", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1" };
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "command_output", delta: "line 1\n" },
        { ...turn, itemId: "call-a" }
      )
    );
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "command_output", delta: "line 2\n" },
        { ...turn, itemId: "call-b" }
      )
    );
    advanceTime(250);
    await settle();
    const rows = activityOfKind(sink, "tool.output");
    assert.equal(rows.length, 2);
    assert.deepEqual(
      rows.map((row) => (row.payload.activity.payload as { toolUseId: string }).toolUseId).sort(),
      ["call-a", "call-b"]
    );
  });
});

// ---------------------------------------------------------------------------
// mandatory flush points
// ---------------------------------------------------------------------------

describe("mandatory flush points", () => {
  it("request.opened flushes AND finalises before the approval row is appended", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "about to run" }, turn)
    );
    assert.equal(sink.messages().length, 0, "buffered, not yet written");
    await ingestion.ingest(
      runtimeEvent(
        "request.opened",
        { requestType: "command_execution_approval", dismissible: false },
        { ...turn, requestId: "req-1" }
      )
    );
    const types = sink.events().map((event) =>
      event.type === "thread.activity-appended"
        ? event.payload.activity.activityKind
        : `${event.type}:${
            event.type === "thread.message-sent" ? String(event.payload.streaming) : ""
          }`
    );
    assert.deepEqual(types, [
      "thread.message-sent:true",
      "thread.message-sent:false",
      "approval.requested"
    ]);
  });

  it("a BLOCKING user-input.requested flushes; a message-mode one does not", async () => {
    const blocking = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await blocking.ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "text" }, turn)
    );
    await blocking.ingestion.ingest(
      runtimeEvent("user-input.requested", { questions: [], dismissible: false }, turn)
    );
    assert.equal(blocking.sink.messages().length, 2);

    const message = harness();
    await message.ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "text" }, turn)
    );
    await message.ingestion.ingest(
      runtimeEvent(
        "user-input.requested",
        { questions: [], dismissible: true, responseMode: "message" },
        turn
      )
    );
    assert.equal(
      message.sink.messages().length,
      0,
      "a message-mode question does not block the provider, so it must not force a flush"
    );
  });

  it("a completion NEVER re-sends text that a prompt already closed", async () => {
    // A prompt can land between a text block's last delta and its completion:
    // OpenCode on OpenRouter flushes a text part's closing snapshot AFTER the
    // tool call that follows it, so the tool's ask arrives first (fixture 05's
    // pre-tool block). The prompt finalises the message; the completion's
    // whole-message `detail` must not then be appended as if nothing had
    // streamed — the bubble printed its text twice.
    const text = "Let me check the build first.";
    const pauses = [
      runtimeEvent(
        "request.opened",
        { requestType: "command_execution_approval", dismissible: false },
        { turnId: "turn-1", requestId: "req-1" }
      ),
      runtimeEvent(
        "user-input.requested",
        { questions: [], dismissible: false },
        { turnId: "turn-1", requestId: "req-2" }
      )
    ];
    for (const pause of pauses) {
      const { ingestion, sink } = harness();
      const turn = { turnId: "turn-1", itemId: "item-1" };
      await ingestion.ingest(
        runtimeEvent("content.delta", { streamKind: "assistant_text", delta: text }, turn)
      );
      await ingestion.ingest(pause);
      await ingestion.ingest(
        runtimeEvent("item.completed", { itemType: "assistant_message", detail: text }, turn)
      );
      await ingestion.ingest(
        runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
      );
      await ingestion.drain();
      assert.equal(
        foldedMessageText(sink, "assistant:item-1"),
        text,
        `${pause.type}: the folded bubble holds the text exactly once`
      );
      assert.deepEqual(
        messageTexts(sink),
        [
          { id: "assistant:item-1", text, streaming: true },
          { id: "assistant:item-1", text: "", streaming: false }
        ],
        `${pause.type}: the prompt already sent the close, so the completion writes nothing`
      );
    }
  });

  it("the prompt-closed record is per turn: another turn's snapshot still stands in", async () => {
    const { ingestion, sink } = harness();
    const item = { itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "turn one" }, {
        ...item,
        turnId: "turn-1"
      })
    );
    await ingestion.ingest(
      runtimeEvent(
        "request.opened",
        { requestType: "command_execution_approval", dismissible: false },
        { turnId: "turn-1", requestId: "req-1" }
      )
    );
    await ingestion.ingest(
      runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
    );
    await ingestion.drain();
    sink.reset();
    // Same item id, a LATER turn, and no deltas: the snapshot is that turn's
    // only text, so it must still stand in.
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: "assistant_message", detail: "turn two" }, {
        ...item,
        turnId: "turn-2"
      })
    );
    await ingestion.drain();
    assert.deepEqual(messageTexts(sink), [
      { id: "assistant:item-1", text: "turn two", streaming: true },
      { id: "assistant:item-1", text: "", streaming: false }
    ]);
  });

  for (const [itemType, streamKind, role] of [
    ["assistant_message", "assistant_text", "assistant"],
    ["reasoning", "reasoning_text", "reasoning"]
  ] as const) {
    it(`a ${itemType} that streamed only blank text takes its completion's text`, async () => {
      for (const ids of [{ turnId: "turn-1", itemId: "item-1" }, { itemId: "item-1" }]) {
        const { ingestion, sink } = harness();
        await ingestion.ingest(runtimeEvent("content.delta", { streamKind, delta: "\n" }, ids));
        await ingestion.drain();
        await ingestion.ingest(runtimeEvent("item.completed", { itemType, detail: "The whole text." }, ids));
        await ingestion.drain();
        assert.deepEqual(
          sink.messages().map(({ payload }) => [payload.role, payload.text, payload.streaming]),
          [
            [role, "The whole text.", true],
            [role, "", false]
          ]
        );
      }
    });

    it(`a ${itemType} split by a prompt does not repeat its text for a blank remainder`, async () => {
      const { ingestion, sink } = harness();
      const turn = { turnId: "turn-1", itemId: "item-1" };
      await ingestion.ingest(runtimeEvent("content.delta", { streamKind, delta: "The whole text." }, turn));
      await ingestion.ingest(
        runtimeEvent(
          "request.opened",
          { requestType: "command_execution_approval", dismissible: false },
          { turnId: "turn-1", requestId: "req-1" }
        )
      );
      await ingestion.ingest(runtimeEvent("content.delta", { streamKind, delta: "\n" }, turn));
      await ingestion.ingest(runtimeEvent("item.completed", { itemType, detail: "The whole text.\n" }, turn));
      await ingestion.drain();
      assert.equal(sink.messages().map((event) => event.payload.text).join(""), "The whole text.");
    });
  }

  it("a turnless reasoning summary that stayed blank does not repeat the raw trace", async () => {
    const { ingestion, sink } = harness();
    const item = { itemId: "item-1" };
    const say = (streamKind: "reasoning_text" | "reasoning_summary_text", delta: string) =>
      ingestion.ingest(runtimeEvent("content.delta", { streamKind, delta }, item));
    await say("reasoning_summary_text", "\n");
    await say("reasoning_text", "The whole text.");
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: "reasoning", detail: "The whole text." }, item)
    );
    await ingestion.drain();
    assert.equal(sink.messages().map((event) => event.payload.text).join(""), "The whole text.");
  });

  it("a tool item.started closes the active reasoning segment", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: "pondering" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent(
        "item.started",
        { itemType: "command_execution", title: "ls" },
        { turnId: "turn-1", itemId: "call-1" }
      )
    );
    assert.deepEqual(messageTexts(sink), [
      { id: "reasoning:raw:item-1", text: "pondering", streaming: true },
      { id: "reasoning:raw:item-1", text: "", streaming: false }
    ]);
    // Post-tool thinking opens a NEW block rather than reopening the closed one.
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "reasoning_text", delta: "after" },
        { turnId: "turn-1", itemId: "item-2" }
      )
    );
    await ingestion.flushThread("t1");
    assert.equal(messageTexts(sink).at(-1)?.id, "reasoning:raw:item-2:segment:1");
  });

  it("a NON-tool item.started leaves the thinking block open", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: "pondering" }, turn)
    );
    await ingestion.ingest(
      // `review_entered` is classified and then dropped; it produces
      // no row, so it must not break a thinking block either.
      runtimeEvent("item.started", { itemType: "review_entered" }, {
        turnId: "turn-1",
        itemId: "review-1"
      })
    );
    assert.equal(sink.messages().length, 0);
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: " more" }, turn)
    );
    await ingestion.flushThread("t1");
    assert.equal(
      messageTexts(sink)
        .map((m) => m.text)
        .join(""),
      "pondering more"
    );
  });

  it("assistant text closes the thinking block that preceded it", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "reasoning_text", delta: "hmm" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "answer" }, turn)
    );
    assert.deepEqual(
      messageTexts(sink).map((m) => `${m.id}/${m.streaming}`),
      ["reasoning:raw:item-1/true", "reasoning:raw:item-1/false"]
    );
  });

  it("a settled turn flushes and closes everything it opened", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "trailing" }, turn)
    );
    await ingestion.ingest(
      runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
    );
    const order = sink.events().map((event) =>
      event.type === "thread.message-sent" ? `${event.type}:${event.payload.streaming}` : event.type
    );
    assert.deepEqual(order, [
      "thread.message-sent:true",
      "thread.message-sent:false",
      "thread.session-set"
    ]);
    assert.equal(
      sink.ofType("thread.session-set")[0]?.payload.session.activeTurnId,
      null,
      "the text must land before the status change that settles the turn"
    );
  });
});

// ---------------------------------------------------------------------------
// coalescing
// ---------------------------------------------------------------------------

describe("item.updated coalescing (50 ms window)", () => {
  function update(itemId: string, turnId: string, detail: string) {
    return runtimeEvent(
      "item.updated",
      { itemType: "command_execution", status: "inProgress", detail },
      { turnId, itemId }
    );
  }

  it("collapses a burst for one call to the latest row", async () => {
    const { ingestion, sink, advanceTime } = harness();
    for (const detail of ["a", "b", "c"]) {
      await ingestion.ingest(update("call-1", "turn-1", detail));
    }
    assert.equal(sink.activities().length, 0, "the window is still open");
    advanceTime(50);
    await settle();
    const rows = activityOfKind(sink, "tool.updated");
    assert.equal(rows.length, 1);
    assert.equal((rows[0]!.payload.activity.payload as { detail: string }).detail, "c");
  });

  it("coalesces per turn, not per thread", async () => {
    const { ingestion, sink, advanceTime } = harness();
    await ingestion.ingest(update("call-1", "turn-1", "a"));
    await ingestion.ingest(update("call-1", "turn-2", "b"));
    advanceTime(50);
    await settle();
    assert.equal(activityOfKind(sink, "tool.updated").length, 2);
  });

  it("a call with no stable id passes through unchanged", async () => {
    const { ingestion, sink, advanceTime } = harness();
    for (const detail of ["a", "b"]) {
      await ingestion.ingest(
        runtimeEvent(
          "item.updated",
          { itemType: "command_execution", detail },
          { turnId: "turn-1" }
        )
      );
    }
    advanceTime(50);
    await settle();
    assert.equal(activityOfKind(sink, "tool.updated").length, 2);
  });

  it("any non-update event closes the window immediately, so ordering is preserved", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(update("call-1", "turn-1", "a"));
    await ingestion.ingest(update("call-1", "turn-1", "b"));
    await ingestion.ingest(
      runtimeEvent(
        "item.completed",
        { itemType: "command_execution", status: "completed" },
        { turnId: "turn-1", itemId: "call-1" }
      )
    );
    assert.deepEqual(sink.activityKinds(), ["tool.updated", "tool.completed"]);
  });

  it("512 pending rows close the window early", async () => {
    const { ingestion, sink } = harness();
    for (let i = 0; i < 512; i += 1) {
      await ingestion.ingest(update(`call-${i}`, "turn-1", "x"));
    }
    assert.equal(
      activityOfKind(sink, "tool.updated").length,
      512,
      "the cap must flush without waiting for the timer"
    );
  });

  it("drain flushes a window that has not expired", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(update("call-1", "turn-1", "a"));
    assert.equal(sink.activities().length, 0);
    await ingestion.drain();
    assert.equal(activityOfKind(sink, "tool.updated").length, 1);
  });
});

// ---------------------------------------------------------------------------
// slimming, title, liveness, robustness
// ---------------------------------------------------------------------------

describe("the badge fields (reasoningKind / messageKind)", () => {
  const reasoningCases: [
    "reasoning_text" | "reasoning_summary_text",
    "text" | "summary"
  ][] = [
    ["reasoning_text", "text"],
    ["reasoning_summary_text", "summary"]
  ];
  for (const [streamKind, expected] of reasoningCases) {
    it(`${streamKind} -> reasoningKind ${expected}`, async () => {
      const { ingestion, sink } = harness();
      const turn = { turnId: "turn-1", itemId: "item-1" };
      await ingestion.ingest(
        runtimeEvent("content.delta", { streamKind, delta: "thinking" }, turn)
      );
      await ingestion.flushThread("t1");
      const rows = sink.messages();
      assert.ok(rows.length >= 2, "a delta and a completion");
      for (const row of rows) {
        assert.equal(row.payload.role, "reasoning");
        assert.equal(row.payload.reasoningKind, expected, "every row must carry the badge");
        assert.equal(row.payload.messageKind, undefined, "messageKind is assistant-only");
      }
    });
  }

  it("a whole-block reasoning snapshot carries NO reasoningKind", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent(
        "item.completed",
        { itemType: "reasoning", detail: "I thought about it" },
        { turnId: "turn-1", itemId: "item-1" }
      )
    );
    await ingestion.drain();
    // The stream kind was never observed, so the row renders without a badge
    // rather than guessing.
    const rows = sink.messages();
    assert.equal(rows.map((row) => row.payload.text).join(""), "I thought about it");
    assert.ok(rows.every((row) => row.payload.reasoningKind === undefined));
  });

  it("the phase stamps a message that ALREADY started streaming", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1", itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "I'll read the file next.\n\n" },
        turn
      )
    );
    assert.equal(sink.messages()[0]?.payload.messageKind, "answer", "not known yet");
    sink.reset();
    await ingestion.ingest(
      runtimeEvent(
        "item.completed",
        { itemType: "assistant_message", ...codexPhase("commentary") },
        turn
      )
    );
    await ingestion.drain();
    const rows = sink.messages();
    assert.ok(rows.length > 0);
    for (const row of rows) {
      assert.equal(row.payload.messageKind, "commentary");
    }
  });

  it("a settled turn, or a completed item of no turn, forgets the remembered phases", async () => {
    const { ingestion, sink } = harness();
    const item = { itemType: "assistant_message", ...codexPhase("commentary") } as const;
    const inTurn = { turnId: "turn-1", itemId: "item-1" };
    const turnless = { itemId: "item-2" };
    await ingestion.ingest(runtimeEvent("item.started", item, inTurn));
    await ingestion.ingest(runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" }));
    await ingestion.ingest(runtimeEvent("item.started", item, turnless));
    await ingestion.ingest(runtimeEvent("item.completed", item, turnless));
    for (const origin of [{ ...inTurn, turnId: "turn-2" }, turnless]) {
      await ingestion.ingest(
        runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "fresh" }, origin)
      );
    }
    await ingestion.drain();
    assert.deepEqual(
      sink.messages().map((row) => [row.payload.messageId, row.payload.messageKind]),
      [["assistant:item-1", "answer"], ["assistant:item-2", "answer"]]
    );
  });

  it("a dead session forgets the remembered phases", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent(
        "item.started",
        { itemType: "assistant_message", ...codexPhase("commentary") },
        { turnId: "turn-1", itemId: "item-1" }
      )
    );
    await ingestion.ingest(
      runtimeEvent("session.exited", { recoverable: true, exitKind: "graceful" })
    );
    sink.reset();
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "fresh" }, {
        turnId: "turn-2",
        itemId: "item-1"
      })
    );
    await ingestion.flushThread("t1");
    assert.equal(
      sink.messages().find((row) => row.payload.text === "fresh")?.payload.messageKind,
      "answer"
    );
  });
});

describe("account events are provider-snapshot facts", () => {
  it("writes nothing to the thread and hands them to the host instead", async () => {
    const routed: string[] = [];
    const { ingestion, sink } = harness({
      onAccountEvent: (event) => routed.push(event.type)
    });
    await ingestion.ingest(runtimeEvent("auth.status", { isAuthenticating: true }));
    await ingestion.ingest(
      runtimeEvent("account.rate-limits.updated", {
        limits: {
          windows: [
            { id: "5h", kind: "session", label: "5 hours", usedPercent: 42 }
          ]
        }
      })
    );
    await ingestion.drain();
    assert.equal(sink.events().length, 0, "neither event is a thread fact");
    assert.deepEqual(routed, ["auth.status", "account.rate-limits.updated"]);
  });

  it("a throwing host hook never escapes ingest", async () => {
    const warnings: string[] = [];
    const { ingestion } = harness({
      onAccountEvent: () => {
        throw new Error("registry exploded");
      },
      logger: { warn: (m) => warnings.push(m) }
    });
    await ingestion.ingest(runtimeEvent("auth.status", {}));
    await ingestion.drain();
    assert.ok(warnings.length > 0);
  });
});

describe("integration with the store's real slimmer", () => {
  it("a tool.updated row reaches the log slimmed, the completion in full", async () => {
    const { ingestion, sink } = harness();
    const item = { turnId: "turn-1", itemId: "call-1" };
    const data = {
      item: {
        command: "pnpm test",
        aggregatedOutput: `${"noise line\n".repeat(4000)}`
      }
    };
    await ingestion.ingest(
      runtimeEvent("item.updated", { itemType: "command_execution", data }, item)
    );
    await ingestion.ingest(
      runtimeEvent(
        "item.completed",
        { itemType: "command_execution", status: "completed", data },
        item
      )
    );
    await ingestion.drain();
    const [updated, completed] = sink.activities();
    const updatedJson = JSON.stringify(updated!.payload.activity.payload);
    const completedJson = JSON.stringify(completed!.payload.activity.payload);
    assert.ok(
      updatedJson.length < 2_000,
      `the streaming update must not persist the whole output (was ${updatedJson.length} bytes)`
    );
    assert.ok(
      completedJson.length > 40_000,
      "the completion is what a 'load full output' fetch reads, so it keeps everything"
    );
    // The fields the roster fold and the presentation resolver read survive.
    assert.equal(
      (updated!.payload.activity.payload as { toolUseId?: string }).toolUseId,
      "call-1"
    );
    assert.equal(
      (updated!.payload.activity.payload as { itemType?: string }).itemType,
      "command_execution"
    );
  });
});

describe("the provider title rule", () => {
  it("retitles an auto-generated thread", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(runtimeEvent("thread.metadata.updated", { name: "Fix the parser" }));
    await ingestion.drain();
    assert.deepEqual(sink.ofType("thread.meta-updated")[0]?.payload, {
      title: "Fix the parser"
    });
  });

  it("NEVER overwrites a manual rename", async () => {
    const { ingestion, sink } = harness({ threadContext: () => ({ titleManual: true }) });
    await ingestion.ingest(runtimeEvent("thread.metadata.updated", { name: "Provider guess" }));
    await ingestion.drain();
    assert.equal(sink.ofType("thread.meta-updated").length, 0);
  });

  it("an empty name is not a rename", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(runtimeEvent("thread.metadata.updated", { name: "   " }));
    await ingestion.drain();
    assert.equal(sink.ofType("thread.meta-updated").length, 0);
  });
});

describe("background liveness is fed on every task transition", () => {
  it("tracks live work until completion or session exit", async () => {
    const liveness = createLivenessRegistry();
    const { ingestion } = harness({ liveness });
    await ingestion.ingest(
      runtimeEvent("task.started", { taskId: "task-1", taskType: "subagent" })
    );
    assert.equal(liveness.liveness("t1"), "working");
    await ingestion.ingest(runtimeEvent("task.updated", { taskId: "task-1", status: "idle" }));
    assert.equal(liveness.liveness("t1"), null);
    await ingestion.ingest(
      runtimeEvent("task.progress", { taskId: "task-1", taskType: "subagent", description: "working", status: "running" })
    );
    assert.equal(liveness.liveness("t1"), "working");
    await ingestion.ingest(
      runtimeEvent("task.completed", { taskId: "task-1", status: "completed" })
    );
    assert.equal(liveness.liveness("t1"), null);
    await ingestion.ingest(
      runtimeEvent("task.started", { taskId: "task-2", taskType: "subagent" })
    );
    assert.equal(liveness.liveness("t1"), "working");
    await ingestion.ingest(
      runtimeEvent("session.exited", { recoverable: false, exitKind: "graceful" })
    );
    assert.equal(liveness.liveness("t1"), null);
  });

  it("remembers a task description so the completion row is titled", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent("task.started", { taskId: "task-1", description: "Audit the fold" })
    );
    await ingestion.ingest(
      runtimeEvent("task.completed", { taskId: "task-1", status: "completed" })
    );
    await ingestion.drain();
    const completion = activityOfKind(sink, "task.completed")[0]!;
    assert.equal(
      (completion.payload.activity.payload as { title: string }).title,
      "Audit the fold"
    );
  });
});

describe("session status", () => {
  it("dedupes an unchanged status, so Claude's 3-per-turn status frames write one row", async () => {
    const { ingestion, sink } = harness();
    for (let i = 0; i < 3; i += 1) {
      await ingestion.ingest(
        runtimeEvent("session.state.changed", { state: "running" }, { turnId: "turn-1" })
      );
    }
    await ingestion.drain();
    assert.equal(sink.ofType("thread.session-set").length, 1);
  });

  it("runtime.error writes BOTH a session-set and an activity row", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent("runtime.error", { message: "provider died", class: "provider_error" })
    );
    await ingestion.drain();
    assert.equal(sink.ofType("thread.session-set")[0]?.payload.session.status, "error");
    assert.equal(activityOfKind(sink, "runtime.error").length, 1);
  });

  it("session.exited flushes buffered text before the stop and forgets the turn state", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "half a thought" },
        { turnId: "turn-1", itemId: "item-1" }
      )
    );
    await ingestion.ingest(
      runtimeEvent("session.exited", { recoverable: false, exitKind: "error", reason: "exit 1" })
    );
    assert.deepEqual(sink.types(), [
      "thread.message-sent",
      "thread.message-sent",
      "thread.session-set"
    ]);
    sink.reset();
    // Nothing is left buffered for the dead session.
    await ingestion.drain();
    assert.equal(sink.events().length, 0);
  });

  it("the head SEEDS the session state, so a restart keeps the active turn", async () => {
    const { ingestion, sink } = harness({
      threadContext: () => ({
        session: { status: "running", activeTurnId: "turn-restored" }
      })
    });
    await ingestion.ingest(runtimeEvent("thread.started", { providerThreadId: "p1" }));
    await ingestion.drain();
    const session = sink.ofType("thread.session-set")[0]!.payload.session;
    assert.equal(session.status, "running");
    assert.equal(session.activeTurnId, "turn-restored");
  });

  it("after seeding, ingestion's own memory wins over a head the orchestrator has not applied yet", async () => {
    // The head is written FROM these events. Re-reading a stale one per event
    // would map the next session frame to `ready` and drop the active turn.
    const { ingestion, sink } = harness({
      threadContext: () => ({ session: { status: "idle", activeTurnId: null } })
    });
    await ingestion.ingest(runtimeEvent("turn.started", {}, { turnId: "turn-9" }));
    await ingestion.ingest(runtimeEvent("session.started", {}));
    await ingestion.drain();
    const sessions = sink.ofType("thread.session-set").map((e) => e.payload.session);
    assert.deepEqual(sessions, [{ status: "running", activeTurnId: "turn-9" }]);
  });
});

describe("proposals (plan buffer)", () => {
  it("buffers turn.proposed deltas onto one stable row and completes it", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1" };
    await ingestion.ingest(runtimeEvent("turn.proposed.delta", { delta: "# Plan\n" }, turn));
    await ingestion.ingest(runtimeEvent("turn.proposed.delta", { delta: "- step one\n" }, turn));
    await ingestion.ingest(
      runtimeEvent("turn.proposed.completed", { planMarkdown: "ignored" }, turn)
    );
    await ingestion.drain();
    const rows = sink
      .activities()
      .filter((event) => event.payload.activity.activityKind.startsWith("turn.proposed"));
    const ids = new Set(rows.map((row) => row.payload.activity.id));
    assert.equal(ids.size, 1, "one stable id, so the card is replaced rather than appended to");
    const last = rows.at(-1)!;
    assert.equal(last.payload.activity.activityKind, "turn.proposed.completed");
    assert.equal(
      (last.payload.activity.payload as { planMarkdown: string }).planMarkdown,
      "# Plan\n- step one\n"
    );
  });

  it("plan deltas are BATCHED: a token-by-token plan is not one row per token", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const turn = { turnId: "turn-1" };
    for (let i = 0; i < 40; i += 1) {
      await ingestion.ingest(runtimeEvent("turn.proposed.delta", { delta: `w${i} ` }, turn));
      advanceTime(5);
      await settle();
    }
    await ingestion.drain();
    const rows = sink
      .activities()
      .filter((event) => event.payload.activity.activityKind.startsWith("turn.proposed"));
    assert.ok(rows.length <= 4, `40 plan tokens became ${rows.length} rows`);
    // Every row is the whole accumulation so far, under one stable id.
    assert.equal(new Set(rows.map((row) => row.payload.activity.id)).size, 1);
    assert.ok(
      (rows.at(-1)!.payload.activity.payload as { planMarkdown: string }).planMarkdown.endsWith(
        "w39 "
      )
    );
  });

  it("plan_text content deltas feed the same buffer", async () => {
    const { ingestion, sink } = harness();
    const turn = { turnId: "turn-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "plan_text", delta: "from content" }, turn)
    );
    await ingestion.ingest(runtimeEvent("turn.proposed.completed", { planMarkdown: "" }, turn));
    await ingestion.drain();
    const last = sink.activities().at(-1)!;
    assert.equal(
      (last.payload.activity.payload as { planMarkdown: string }).planMarkdown,
      "from content"
    );
  });

  it("the completion's markdown stands in when nothing was streamed", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent("turn.proposed.completed", { planMarkdown: "# Whole plan" }, { turnId: "t" })
    );
    await ingestion.drain();
    assert.equal(
      (sink.activities()[0]!.payload.activity.payload as { planMarkdown: string }).planMarkdown,
      "# Whole plan"
    );
  });
});

describe("the placeholder checkpoint", () => {
  it("emits thread.turn-diff-completed when the host resolves a turn count", async () => {
    const { ingestion, sink } = harness({
      placeholderCheckpoint: () => ({ turnCount: 4 })
    });
    await ingestion.ingest(
      runtimeEvent("turn.diff.updated", { unifiedDiff: "diff" }, {
        turnId: "turn-1",
        itemId: "item-1",
        eventId: "ev-9"
      })
    );
    await ingestion.drain();
    const [event] = sink.ofType("thread.turn-diff-completed");
    assert.ok(event);
    assert.equal(event.payload.turnCount, 4);
    assert.equal(event.payload.status, "missing");
    assert.equal(event.payload.ref, "provider-diff:ev-9");
    assert.deepEqual(event.payload.files, []);
  });

  it("emits nothing when the host declines, and nothing when no hook is wired", async () => {
    const declined = harness({ placeholderCheckpoint: () => null });
    await declined.ingestion.ingest(
      runtimeEvent("turn.diff.updated", { unifiedDiff: "d" }, { turnId: "turn-1" })
    );
    await declined.ingestion.drain();
    assert.equal(declined.sink.events().length, 0);

    const unwired = harness();
    await unwired.ingestion.ingest(
      runtimeEvent("turn.diff.updated", { unifiedDiff: "d" }, { turnId: "turn-1" })
    );
    await unwired.ingestion.drain();
    assert.equal(unwired.sink.events().length, 0);
  });
});

describe("regressions", () => {
  it("the placeholder checkpoint never synthesises an assistantMessageId", async () => {
    const { ingestion, sink } = harness({ placeholderCheckpoint: () => ({ turnCount: 4 }) });
    // The `itemId` on a turn.diff.updated frame names the DIFF item, so
    // `assistant:<itemId>` would name a message that never exists.
    await ingestion.ingest(
      runtimeEvent("turn.diff.updated", { unifiedDiff: "d" }, {
        turnId: "turn-1",
        itemId: "diff-item-1"
      })
    );
    await ingestion.drain();
    assert.equal(
      sink.ofType("thread.turn-diff-completed")[0]?.payload.assistantMessageId,
      null
    );
  });

  it("it DOES carry the turn's real anchor when one is open", async () => {
    const { ingestion, sink } = harness({ placeholderCheckpoint: () => ({ turnCount: 4 }) });
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "hi" }, {
        turnId: "turn-1",
        itemId: "msg-1"
      })
    );
    await ingestion.ingest(
      runtimeEvent("turn.diff.updated", { unifiedDiff: "d" }, {
        turnId: "turn-1",
        itemId: "diff-item-1"
      })
    );
    await ingestion.drain();
    assert.equal(
      sink.ofType("thread.turn-diff-completed")[0]?.payload.assistantMessageId,
      "assistant:msg-1"
    );
  });

  it("reasoning with NO turn id is buffered, not silently discarded", async () => {
    const { ingestion, sink } = harness();
    // grok streams reasoning before `turn.started`; T3 drops it, this host does not.
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "reasoning_summary_text", delta: "early thought" },
        { itemId: "item-1" }
      )
    );
    await ingestion.flushThread("t1");
    assert.deepEqual(messageTexts(sink), [
      { id: "reasoning:summary:item-1", text: "early thought", streaming: true },
      { id: "reasoning:summary:item-1", text: "", streaming: false }
    ]);
    assert.equal(sink.messages()[0]?.payload.turnId, null);
    assert.equal(sink.messages()[0]?.payload.reasoningKind, "summary");
  });

  it("a proposal streamed by a subagent keeps its agentId", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent("turn.proposed.delta", { delta: "# Plan\n" }, {
        turnId: "turn-1",
        agentId: "agent-7"
      })
    );
    // The completion arrives WITHOUT an agentId; the buffer remembers it.
    await ingestion.ingest(
      runtimeEvent("turn.proposed.completed", { planMarkdown: "" }, { turnId: "turn-1" })
    );
    await ingestion.drain();
    const rows = sink
      .activities()
      .filter((event) => event.payload.activity.activityKind.startsWith("turn.proposed"));
    assert.ok(rows.length > 0);
    for (const row of rows) {
      assert.equal(row.payload.activity.agentId, "agent-7");
    }
  });

  it("both output streams of ONE item share one buffer and one row", async () => {
    const { ingestion, sink, advanceTime } = harness();
    const item = { turnId: "turn-1", itemId: "call-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "command_output", delta: "a" }, item)
    );
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "file_change_output", delta: "b" }, item)
    );
    advanceTime(250);
    await settle();
    const rows = activityOfKind(sink, "tool.output");
    assert.equal(rows.length, 1, "keyed by item id, not by streamKind + item id");
    assert.equal((rows[0]!.payload.activity.payload as { delta: string }).delta, "ab");
  });

  it("every event is stamped with the thread's adapterKey", async () => {
    const { ingestion, sink } = harness({ threadContext: () => ({ adapter: "codex" }) });
    await ingestion.ingest(runtimeEvent("runtime.warning", { message: "hi" }));
    await ingestion.drain();
    assert.equal(sink.events()[0]?.metadata.adapterKey, "codex");
  });

  it("no adapter in context leaves adapterKey absent", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(runtimeEvent("runtime.warning", { message: "hi" }));
    await ingestion.drain();
    assert.equal(sink.events()[0]?.metadata.adapterKey, undefined);
  });

  it("forgetting a deleted thread clears live work and drops buffered text before a later drain", async () => {
    const liveness = createLivenessRegistry();
    const { ingestion, sink } = harness({ liveness });
    await ingestion.ingest(
      runtimeEvent("task.started", { taskId: "task-1", taskType: "subagent" })
    );
    assert.equal(liveness.liveness("t1"), "working");
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "x" }, {
        turnId: "turn-1",
        itemId: "item-1"
      })
    );
    await ingestion.forget("t1");
    assert.equal(liveness.liveness("t1"), null);
    sink.reset();
    // The buffered text is DROPPED, not flushed: the thread's log is gone.
    await ingestion.drain();
    assert.equal(sink.events().length, 0);
    // Forgetting a thread ingestion never saw is a no-op.
    await ingestion.forget("never-seen");
  });

  it("a settled turn releases `projected`, so a later bare completion is inert", async () => {
    const { ingestion, sink } = harness();
    const item = { itemId: "item-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "turn one" }, {
        ...item,
        turnId: "turn-1"
      })
    );
    await ingestion.ingest(
      runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
    );
    await ingestion.drain();
    sink.reset();
    // A provider may re-use the item id in a LATER turn and complete it with
    // no text: were `projected` still holding it, a ghost empty bubble would
    // be written.
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: "assistant_message" }, {
        ...item,
        turnId: "turn-2"
      })
    );
    await ingestion.drain();
    assert.deepEqual(messageTexts(sink), []);
  });
});

describe("robustness (never throws on a provider event)", () => {
  it("a malformed payload becomes a runtime.warning activity, not a throw", async () => {
    const { ingestion, sink } = harness();
    const broken = {
      eventId: "ev-bad",
      threadId: "t1",
      createdAt: "2026-09-21T10:00:00.000Z",
      type: "item.updated",
      payload: null
    } as never;
    await ingestion.ingest(broken);
    await ingestion.drain();
    const rows = activityOfKind(sink, "runtime.warning");
    assert.equal(rows.length, 1);
  });

  it("an event with no thread id is logged and dropped, never thrown", async () => {
    const warnings: string[] = [];
    const { ingestion, sink } = harness({ logger: { warn: (m) => warnings.push(m) } });
    await ingestion.ingest({ type: "session.started" } as never);
    assert.equal(sink.events().length, 0);
    assert.equal(warnings.length, 1);
  });

  it("a failing sink never escapes ingest", async () => {
    const warnings: string[] = [];
    const { ingestion } = harness({
      sink: async () => {
        throw new Error("disk full");
      },
      logger: { warn: (m) => warnings.push(m) }
    });
    await ingestion.ingest(
      runtimeEvent("runtime.warning", { message: "hi" }, { turnId: "turn-1" })
    );
    await ingestion.drain();
    assert.ok(warnings.length > 0);
  });

  it("a throwing liveness registry never escapes ingest", async () => {
    const warnings: string[] = [];
    const { ingestion, sink } = harness({
      liveness: {
        observe: () => {
          throw new Error("registry exploded");
        },
        liveness: () => null,
        liveTasks: () => [],
        setProbe: () => undefined,
        clear: () => undefined
      },
      logger: { warn: (m) => warnings.push(m) }
    });
    await ingestion.ingest(runtimeEvent("task.started", { taskId: "task-1" }));
    await ingestion.drain();
    assert.ok(warnings.length > 0);
    assert.equal(activityOfKind(sink, "task.started").length, 1, "the row is still written");
  });
});

// ---------------------------------------------------------------------------
// Trailing tool output is committed before item completion.
// ---------------------------------------------------------------------------

describe("tool output at item completion", () => {

  it("flushes a trailing tool-output chunk at item completion", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent(
        "item.started",
        { itemType: "command_execution", status: "inProgress", title: "ls" },
        { turnId: "turn-1", itemId: "item-1" }
      )
    );
    // Below both batching thresholds, so nothing has been emitted yet.
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "command_output", delta: "one line\n" },
        { turnId: "turn-1", itemId: "item-1" }
      )
    );
    assert.equal(
      sink.activities().filter((e) => e.payload.activity.activityKind === "tool.output").length,
      0,
      "still buffered"
    );

    await ingestion.ingest(
      runtimeEvent(
        "item.completed",
        { itemType: "command_execution", status: "completed", title: "ls" },
        { turnId: "turn-1", itemId: "item-1" }
      )
    );
    await settle();

    const outputs = sink
      .activities()
      .filter((event) => event.payload.activity.activityKind === "tool.output");
    assert.equal(outputs.length, 1, "item completion preserves the trailing output chunk");
    assert.equal((outputs[0]?.payload.activity.payload as { delta: string }).delta, "one line\n");
  });
});

// ---------------------------------------------------------------------------
// a subagent's message segments are its own
// ---------------------------------------------------------------------------

describe("agent-owned message segments", () => {
  /** The runtime sequence one nested Claude `assistant` frame produces. */
  async function nestedBlock(
    ingestion: ReturnType<typeof createIngestion>,
    input: {
      itemType: "assistant_message" | "reasoning";
      streamKind: "assistant_text" | "reasoning_summary_text";
      text: string;
    },
    envelope: { turnId?: string; itemId: string; agentId: string }
  ): Promise<void> {
    await ingestion.ingest(
      runtimeEvent("item.started", { itemType: input.itemType, status: "inProgress" }, envelope)
    );
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: input.streamKind, delta: input.text }, envelope)
    );
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: input.itemType, status: "completed" }, envelope)
    );
  }

  it("a subagent's text and thinking never open, close or join the parent's segments", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(runtimeEvent("turn.started", {}, { turnId: "turn-1" }));
    // The parent starts thinking.
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "reasoning_summary_text", delta: "Parent thinking" },
        { turnId: "turn-1", itemId: "p-reason" }
      )
    );
    // Its subagent reports — thinking first, then prose. Both are complete
    // blocks forwarded on the parent's stream.
    await nestedBlock(
      ingestion,
      { itemType: "reasoning", streamKind: "reasoning_summary_text", text: "Agent thinking" },
      { turnId: "turn-1", itemId: "a-reason", agentId: "task-1" }
    );
    await nestedBlock(
      ingestion,
      { itemType: "assistant_message", streamKind: "assistant_text", text: "Agent says" },
      { turnId: "turn-1", itemId: "a-msg", agentId: "task-1" }
    );
    // The parent picks its own thinking back up: the agent must not have
    // ended the block ("visible text ends the thinking block" is the
    // PARENT's rule about the parent's own text).
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "reasoning_summary_text", delta: " continues" },
        { turnId: "turn-1", itemId: "p-reason" }
      )
    );
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "Parent answer" },
        { turnId: "turn-1", itemId: "p-msg" }
      )
    );
    await ingestion.ingest(
      runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
    );
    await settle();

    const texts = new Map<string, string>();
    const owners = new Map<string, string | undefined>();
    for (const event of sink.messages()) {
      const { messageId, text, streaming } = event.payload;
      owners.set(messageId, event.payload.agentId);
      if (streaming) {
        texts.set(messageId, `${texts.get(messageId) ?? ""}${text}`);
      }
    }

    const parentReasoning = [...texts.entries()].filter(
      ([id, text]) => owners.get(id) === undefined && text.includes("Parent thinking")
    );
    assert.equal(parentReasoning.length, 1, "the parent's thinking is ONE block, not two");
    assert.equal(parentReasoning[0]![1], "Parent thinking continues");

    const agentMessages = [...texts.entries()].filter(([id]) => owners.get(id) === "task-1");
    assert.deepEqual(
      agentMessages.map(([, text]) => text).sort(),
      ["Agent says", "Agent thinking"],
      "the agent's two blocks are two rows, each carrying its own text"
    );
    for (const [id] of agentMessages) {
      const rows = sink.messages().filter((event) => event.payload.messageId === id);
      assert.ok(rows.length >= 1);
      assert.ok(
        rows.every((row) => row.payload.agentId === "task-1"),
        "every row of an agent-owned message — delta, completion and close — carries the agentId"
      );
      assert.ok(
        rows.some((row) => !row.payload.streaming),
        "and each of them is closed"
      );
    }
    assert.equal(
      [...texts.entries()].filter(([id, text]) => owners.get(id) === undefined && text === "Parent answer")
        .length,
      1,
      "the parent's own answer is its own row"
    );
  });

  it("an agent-owned message never takes the id of a parent message of the same turn", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(runtimeEvent("turn.started", {}, { turnId: "turn-1" }));
    // Neither delta names an item, so both fall back to the turn id for their
    // base key — the one shape where the two could collide.
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "parent" },
        { turnId: "turn-1" }
      )
    );
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "agent" },
        { turnId: "turn-1", agentId: "task-1" }
      )
    );
    await ingestion.ingest(
      runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
    );
    await settle();

    const byOwner = new Map<string | undefined, Set<string>>();
    for (const event of sink.messages()) {
      const owner = event.payload.agentId;
      const ids = byOwner.get(owner) ?? new Set<string>();
      ids.add(event.payload.messageId);
      byOwner.set(owner, ids);
    }
    const parentIds = [...(byOwner.get(undefined) ?? [])];
    const agentIds = [...(byOwner.get("task-1") ?? [])];
    assert.equal(parentIds.length, 1);
    assert.equal(agentIds.length, 1);
    assert.notEqual(parentIds[0], agentIds[0], "two owners, two messages");
  });

  it("a turn end closes an agent's open segment too", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(runtimeEvent("turn.started", {}, { turnId: "turn-1" }));
    await ingestion.ingest(
      runtimeEvent(
        "content.delta",
        { streamKind: "assistant_text", delta: "half a thought" },
        { turnId: "turn-1", itemId: "a-msg", agentId: "task-1" }
      )
    );
    await ingestion.ingest(
      runtimeEvent("turn.completed", { state: "completed" }, { turnId: "turn-1" })
    );
    await settle();
    const closes = sink
      .messages()
      .filter((event) => !event.payload.streaming && event.payload.agentId === "task-1");
    assert.equal(closes.length, 1, "no agent row is left streaming after its turn ended");
  });

  // A background subagent reports between parent turns (Claude CLI 2.1.280
  // runs agents in the background by default): its nested blocks arrive with
  // NO turn. No turn end will ever close them, so each must settle on its own
  // completion, or it stays "Thinking" for good.
  for (const [itemType, streamKind, messageId] of [
    ["assistant_message", "assistant_text", "assistant:agent:task-1:a-msg"],
    ["reasoning", "reasoning_summary_text", "reasoning:summary:agent:task-1:a-msg"]
  ] as const) {
    it(`a turnless agent ${itemType} settles on its own item.completed`, async () => {
      const { ingestion, sink } = harness();
      await nestedBlock(
        ingestion,
        { itemType, streamKind, text: "Surveyed the packages" },
        { itemId: "a-msg", agentId: "task-1" }
      );
      await settle();
      assert.deepEqual(
        sink.messages().map((event) => [
          event.payload.messageId,
          event.payload.text,
          event.payload.streaming,
          event.payload.turnId,
          event.payload.agentId
        ]),
        [
          [messageId, "Surveyed the packages", true, null, "task-1"],
          [messageId, "", false, null, "task-1"]
        ],
        "the block is written and closed, owned and turnless"
      );
      // Settled means forgotten: a session exit has nothing left to close.
      await ingestion.ingest(runtimeEvent("session.exited", { exitKind: "graceful", recoverable: true }));
      await settle();
      assert.equal(sink.messages().length, 2);
    });
  }

  it("a turnless completion settles only the message its own deltas opened", async () => {
    const { ingestion, sink } = harness();
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "assistant_text", delta: "still going" }, {
        itemId: "other",
        agentId: "task-1"
      })
    );
    // An unrelated completion must not close the block that is already open.
    await ingestion.ingest(
      runtimeEvent("item.completed", { itemType: "assistant_message", status: "completed" }, {
        itemId: "never-streamed",
        agentId: "task-1"
      })
    );
    await ingestion.drain();
    assert.deepEqual(
      sink.messages().map((event) => [event.payload.messageId, event.payload.streaming]),
      [["assistant:agent:task-1:other", true]]
    );
  });

  it("a turnless owned command output is a turnless owned tool.output row (lock)", async () => {
    const { ingestion, sink } = harness();
    const call = { itemId: "toolu_Y", agentId: "task-1" };
    await ingestion.ingest(
      runtimeEvent("content.delta", { streamKind: "command_output", delta: "a.txt\n" }, call)
    );
    await ingestion.ingest(
      runtimeEvent(
        "item.completed",
        { itemType: "command_execution", status: "completed", title: "Bash", agentId: "task-1" },
        call
      )
    );
    await settle();
    const [row, ...rest] = activityOfKind(sink, "tool.output");
    assert.deepEqual(rest, []);
    assert.ok(row);
    assert.equal(row.payload.activity.turnId, null);
    assert.equal(row.payload.activity.agentId, "task-1");
    assert.deepEqual(row.payload.activity.payload, {
      toolUseId: "toolu_Y",
      streamKind: "command_output",
      delta: "a.txt\n"
    });
  });
});
