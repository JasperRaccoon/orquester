import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it, mock } from "node:test";

import type { StreamHandlers, Transporter, TransportRequest, TransportResponse } from "../transporter";

import {
  THREAD_ITEM_OUTPUT_MAX_BYTES,
  THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES,
  type AgentChatStreamFrame,
  type ThreadItemOutputWindowResponse
} from "@orquester/api/agent-chat";

import {
  AgentChatCommandError,
  attachmentRefFromUpload,
  createAgentChatTransport
} from "./transport";
import { ev, resetBuilders, snapshot } from "./test-helpers";
import { wakeReconnects } from "../connection/backoff";

interface OpenStream {
  path: string;
  handlers: StreamHandlers;
  closed: boolean;
}

class FakeTransporter implements Transporter {
  readonly kind = "fake";
  readonly requests: TransportRequest[] = [];
  readonly streams: OpenStream[] = [];
  responses: Array<TransportResponse<unknown>> = [];

  async request<T>(req: TransportRequest): Promise<TransportResponse<T>> {
    this.requests.push(req);
    const next = this.responses.shift();
    return (next ?? { status: 200, ok: true, data: { seq: 1 } }) as TransportResponse<T>;
  }

  openStream(path: string, handlers: StreamHandlers): { close(): void } {
    const entry: OpenStream = { path, handlers, closed: false };
    this.streams.push(entry);
    return {
      close: () => {
        entry.closed = true;
      }
    };
  }

  get latest(): OpenStream {
    return this.streams[this.streams.length - 1]!;
  }
}

/** A transporter that can carry binary — the web's HTTP one; the base fake stands for one that cannot. */
class FakeBinaryTransporter extends FakeTransporter {
  readonly byteRequests: TransportRequest[] = [];
  bytes: ArrayBuffer = new Uint8Array([1, 2, 3]).buffer;
  byteResponses: Array<TransportResponse<ArrayBuffer>> = [];

  async requestBytes(req: TransportRequest): Promise<TransportResponse<ArrayBuffer>> {
    this.byteRequests.push(req);
    return this.byteResponses.shift() ?? { status: 200, ok: true, data: this.bytes };
  }
}

const line = (frame: AgentChatStreamFrame): string => `${JSON.stringify(frame)}\n`;

beforeEach(() => {
  resetBuilders();
});

afterEach(() => mock.timers.reset());

describe("the stream reader", () => {
  it("opens without a cursor from a cold start and decodes frames in order", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const frames: AgentChatStreamFrame[] = [];
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", {}, { onFrame: (frame) => frames.push(frame) });

    assert.equal(transporter.latest.path, "/api/sessions/s1/events?window=recent");
    transporter.latest.handlers.onData(
      line({ kind: "snapshot", thread: snapshot({ seq: 3 }) }) +
        ":hb\n" +
        line({ kind: "event", seq: 4, event: ev("thread.reverted", { turnCount: 1 }, { seq: 4 }) }) +
        line({ kind: "synchronized", hostInstanceId: "h1" })
    );

    assert.deepEqual(frames.map((frame) => frame.kind), ["snapshot", "event", "synchronized"]);
    assert.equal(handle.lastSeq, 4);
    assert.equal(handle.hostInstanceId, "h1");
    handle.close();
  });

  it("hands one chunk's frames over together when the caller takes batches", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const batches: string[][] = [];
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", {}, {
      onFrame: () => assert.fail("onFrames replaces onFrame"),
      onFrames: (frames) => batches.push(frames.map((frame) => frame.kind))
    });
    transporter.latest.handlers.onData(
      line({ kind: "snapshot", thread: snapshot({ seq: 3 }) }) +
        line({ kind: "event", seq: 4, event: ev("thread.reverted", { turnCount: 1 }, { seq: 4 }) }) +
        line({ kind: "synchronized", hostInstanceId: "h1" })
    );
    transporter.latest.handlers.onData(":hb\n");
    transporter.latest.handlers.onData(
      line({ kind: "history-import", progress: { phase: "reading", done: 0, total: null } })
    );
    assert.deepEqual(batches, [["snapshot", "event", "synchronized"], ["history-import"]]);
    assert.equal(handle.lastSeq, 4);
    handle.close();
  });

  it("resumes from the highest applied sequence after a drop", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", {}, { onFrame: () => {} });

    transporter.latest.handlers.onData(
      line({ kind: "event", seq: 7, event: ev("thread.reverted", { turnCount: 1 }, { seq: 7 }) })
    );
    transporter.latest.handlers.onEnd();
    mock.timers.tick(1_000);

    assert.equal(transporter.streams.length, 2);
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?after=7&window=recent");
    handle.close();
  });

  it("a wake (back online, page visible) redials a waiting stream at once", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", {}, { onFrame: () => {} });
    // Several drops in a row grow the backoff well past a second.
    for (let drop = 0; drop < 5; drop += 1) {
      transporter.latest.handlers.onEnd();
      mock.timers.tick(15_000);
    }
    const before = transporter.streams.length;
    transporter.latest.handlers.onEnd();
    wakeReconnects();
    assert.equal(transporter.streams.length, before + 1, "redialed without waiting");
    // The wake started the backoff over: the next drop waits at most the base.
    transporter.latest.handlers.onEnd();
    mock.timers.tick(500);
    assert.equal(transporter.streams.length, before + 2);
    handle.close();
  });

  it("drops a replayed event so a reconnect duplicates nothing", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const frames: AgentChatStreamFrame[] = [];
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", {}, {
      onFrame: (frame) => frames.push(frame)
    });

    const event = (seq: number): AgentChatStreamFrame => ({
      kind: "event",
      seq,
      event: ev("thread.reverted", { turnCount: seq }, { seq })
    });
    transporter.latest.handlers.onData(line(event(1)) + line(event(2)));
    transporter.latest.handlers.onEnd();
    mock.timers.tick(1_000);
    // The host replays from the cursor; 2 overlaps and must be dropped.
    transporter.latest.handlers.onData(line(event(2)) + line(event(3)));

    assert.deepEqual(
      frames.map((frame) => (frame.kind === "event" ? frame.seq : frame.kind)),
      [1, 2, 3]
    );
    handle.close();
  });

  it("asks for a snapshot when the host instance changed", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream(
      "s1",
      { after: 5, hostInstanceId: "h1" },
      { onFrame: () => {} }
    );
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?after=5&window=recent");

    transporter.latest.handlers.onData(line({ kind: "synchronized", hostInstanceId: "h2" }));
    transporter.latest.handlers.onEnd();
    mock.timers.tick(1_000);
    assert.equal(
      transporter.latest.path,
      "/api/sessions/s1/events?window=recent",
      "a changed instance id is a resync, not a resume"
    );
    handle.close();
  });

  it("stops reconnecting once the host says the thread does not exist, until retry()", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const gone: string[] = [];
    const reconnects: string[] = [];
    const handle = transport.stream("s1", {}, {
      onFrame: () => {},
      onGone: (info) => gone.push(info.message),
      onReconnect: (info) => reconnects.push(info.reason)
    });
    const first = transporter.latest;
    first.handlers.onData(`${JSON.stringify({ kind: "error", code: "THREAD_NOT_FOUND", message: "Thread 's1' was not found." })}\n`);
    first.handlers.onEnd();
    mock.timers.tick(60_000);
    assert.deepEqual(gone, ["Thread 's1' was not found."]);
    assert.equal(first.closed, true, "the dead stream is dropped");
    assert.equal(transporter.streams.length, 1, "no reconnect loop");
    assert.deepEqual(reconnects, []);

    // A host from before the code says it in words only: the same.
    handle.retry();
    assert.equal(transporter.streams.length, 2, "retry() connects again");
    transporter.latest.handlers.onData(`${JSON.stringify({ kind: "error", message: "Thread 's1' was not found." })}\n`);
    mock.timers.tick(60_000);
    assert.equal(transporter.streams.length, 2);
    assert.equal(gone.length, 2);

    // The thread exists now (a fork the daemon confirmed): the stream is live again.
    handle.retry();
    transporter.latest.handlers.onData(line({ kind: "synchronized", hostInstanceId: "h1" }));
    assert.equal(handle.hostInstanceId, "h1");
    handle.close();
  });

  it("stops reconnecting on a 401: the token is revoked, and every retry would feed the login throttle", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const errors: unknown[] = [];
    const reconnects: string[] = [];
    const handle = transport.stream("s1", {}, {
      onFrame: () => {},
      onError: (error) => errors.push(error),
      onReconnect: (info) => reconnects.push(info.reason)
    });
    transporter.latest.handlers.onError?.(Object.assign(new Error("The stream failed with status 401."), { status: 401 }));
    transporter.latest.handlers.onEnd();
    mock.timers.tick(10 * 60_000);
    assert.equal(errors.length, 1, "the error is still reported");
    assert.equal(transporter.streams.length, 1, "no reconnect loop, stalled or ended");
    assert.deepEqual(reconnects, []);
    handle.close();

    // Any other refusal (the host restarting) still reconnects.
    const other = transport.stream("s2", {}, { onFrame: () => {} });
    transporter.latest.handlers.onError?.(Object.assign(new Error("The stream failed with status 503."), { status: 503 }));
    transporter.latest.handlers.onEnd();
    mock.timers.tick(1_000);
    assert.equal(transporter.streams.length, 3);
    other.close();
  });

  it("recovers a failed replay from a fresh snapshot, then resumes from that snapshot", () => {
    mock.timers.enable({ apis: ["setTimeout"] });
    const transporter = new FakeTransporter();
    const frames: AgentChatStreamFrame[] = [];
    const handle = createAgentChatTransport(transporter).stream(
      "s1",
      { after: 12, hostInstanceId: "h1", agentRows: "on-demand" },
      { onFrame: (frame) => frames.push(frame) }
    );
    transporter.latest.handlers.onData(':hb\n{"kind":"error","message":"Invalid string length"}\n');
    transporter.latest.handlers.onEnd();
    wakeReconnects();
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?window=recent&agentRows=on-demand");

    transporter.latest.handlers.onData(
      line({ kind: "snapshot", thread: snapshot({ seq: 23 }) }) +
        line({ kind: "synchronized", hostInstanceId: "h1" })
    );
    assert.deepEqual(frames.map((frame) => frame.kind), ["snapshot", "synchronized"]);
    transporter.latest.handlers.onEnd();
    wakeReconnects();
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?after=23&window=recent&agentRows=on-demand");
    handle.close();
  });

  it("any other error line still ends in an ordinary reconnect", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const gone: string[] = [];
    const handle = transport.stream("s1", {}, { onFrame: () => {}, onGone: (info) => gone.push(info.message) });
    transporter.latest.handlers.onData(`${JSON.stringify({ kind: "error", code: "COMMAND_REJECTED", message: "EIO: read failed" })}\n`);
    transporter.latest.handlers.onEnd();
    mock.timers.tick(1_000);
    assert.deepEqual(gone, []);
    assert.equal(transporter.streams.length, 2, "an existing thread's stream comes back");
    handle.retry();
    assert.equal(transporter.streams.length, 2, "retry() is a no-op on a stream that is not gone");
    handle.close();
  });

  it("reports the reconnect and stops for good on close", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const seen: Array<{ attempt: number; reason: string }> = [];
    const handle = transport.stream("s1", {}, {
      onFrame: () => {},
      onReconnect: (info) => seen.push({ attempt: info.attempt, reason: info.reason })
    });
    transporter.latest.handlers.onEnd();
    assert.deepEqual(seen, [{ attempt: 1, reason: "ended" }]);

    handle.close();
    mock.timers.tick(1_000);
    assert.equal(transporter.streams.length, 1, "a closed stream never reconnects");
  });

  it("closes a wedged stream once the heartbeat window lapses", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", {}, { onFrame: () => {} });
    mock.timers.tick(49_999);
    assert.equal(transporter.streams[0]?.closed, false);
    mock.timers.tick(1);
    assert.equal(transporter.streams[0]?.closed, true);
    mock.timers.tick(1_000);
    assert.equal(transporter.streams.length, 2);
    handle.close();
  });
});

describe("stream liveness on a bad link", () => {
  const synchronizedLine = line({ kind: "synchronized", hostInstanceId: "h1" });

  it("drops a live stream on the daemon's fast heartbeat after 20 s of silence", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout", "Date"] });
    const handle = transport.stream("s1", {}, { onFrame: () => {} });
    transporter.latest.handlers.onData(":hb\n");
    mock.timers.tick(5_000);
    transporter.latest.handlers.onData(`:hb\n${synchronizedLine}`);
    mock.timers.tick(19_999);
    assert.equal(transporter.streams[0]?.closed, false);
    mock.timers.tick(1);
    assert.equal(transporter.streams[0]?.closed, true, "three missed fast beats and a margin");
    mock.timers.tick(500);
    assert.equal(transporter.streams.length, 2);
    handle.close();
  });

  it("keeps the patient window before synchronized: a snapshot in flight is not thrown away", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout", "Date"] });
    const handle = transport.stream("s1", {}, { onFrame: () => {} });
    transporter.latest.handlers.onData(":hb\n");
    mock.timers.tick(5_000);
    transporter.latest.handlers.onData(':hb\n{"kind":"snapshot","thread":');
    mock.timers.tick(49_999);
    assert.equal(transporter.streams[0]?.closed, false);
    mock.timers.tick(1);
    assert.equal(transporter.streams[0]?.closed, true);
    handle.close();
  });

  it("keeps the patient window for the host's own 15 s beats and for beats a proxy held together", () => {
    for (const [gapMs, chunk] of [
      [15_000, ":hb\n"],
      [0, ":hb\n:hb\n"]
    ] as const) {
      mock.timers.reset();
      const transporter = new FakeTransporter();
      const transport = createAgentChatTransport(transporter);
      mock.timers.enable({ apis: ["setTimeout", "Date"] });
      const handle = transport.stream("s1", {}, { onFrame: () => {} });
      transporter.latest.handlers.onData(chunk);
      mock.timers.tick(gapMs);
      transporter.latest.handlers.onData(`:hb\n${synchronizedLine}`);
      mock.timers.tick(49_999);
      assert.equal(transporter.streams[0]?.closed, false, `a ${gapMs} ms gap proves no fast cadence`);
      mock.timers.tick(1);
      assert.equal(transporter.streams[0]?.closed, true);
      handle.close();
    }
  });

  it("a wake resumes a live stream that went silent, and leaves a delivering one alone", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout", "Date"] });
    const handle = transport.stream("s1", { after: 3 }, { onFrame: () => {} });
    transporter.latest.handlers.onData(":hb\n");
    mock.timers.tick(5_000);
    transporter.latest.handlers.onData(`:hb\n${synchronizedLine}`);
    mock.timers.tick(4_000);
    wakeReconnects();
    assert.equal(transporter.streams[0]?.closed, false, "bytes 4 s ago: alive");
    mock.timers.tick(8_001);
    wakeReconnects();
    assert.equal(transporter.streams[0]?.closed, true, "12 s without a byte on a 5 s heartbeat: dead");
    mock.timers.tick(500);
    assert.equal(transporter.streams.length, 2);
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?after=3&window=recent", "resumed by cursor");
    handle.close();
  });

  it("a wake leaves a host-cadence stream alone until its stall window has passed", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    mock.timers.enable({ apis: ["setTimeout", "Date"] });
    const handle = transport.stream("s1", {}, { onFrame: () => {} });
    transporter.latest.handlers.onData(synchronizedLine);
    mock.timers.tick(30_000);
    wakeReconnects();
    assert.equal(transporter.streams[0]?.closed, false);
    handle.close();
    wakeReconnects();
    assert.equal(transporter.streams.length, 1, "a closed stream ignores wakes");
  });
});

describe("commands", () => {
  it("posts to the right route and returns the receipt", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({ status: 200, ok: true, data: { seq: 12 } });
    const receipt = await transport.command("s1", "session/stop", { commandId: "c1" });
    assert.deepEqual(receipt, { seq: 12 });
    assert.equal(transporter.requests[0]?.path, "/api/sessions/s1/session/stop");
    assert.deepEqual(transporter.requests[0]?.body, { commandId: "c1" });
  });

  it("turns an error envelope into a typed error", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({
      status: 409,
      ok: false,
      data: { error: { code: "COMMAND_REJECTED", message: "revert past turnCount" } }
    });
    await assert.rejects(
      () => transport.command("s1", "revert", { commandId: "c1", targetTurnCount: 9 }),
      (error: unknown) => {
        assert.ok(error instanceof AgentChatCommandError);
        assert.equal(error.code, "COMMAND_REJECTED");
        assert.equal(error.retryable, false);
        return true;
      }
    );
  });

  it("marks HOST_UNAVAILABLE retryable — the same commandId may be re-posted", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({
      status: 503,
      ok: false,
      data: { error: { code: "HOST_UNAVAILABLE", message: "restarting" } }
    });
    await assert.rejects(
      () => transport.command("s1", "compact", { commandId: "c1" }),
      (error: unknown) => error instanceof AgentChatCommandError && error.retryable
    );
  });

  it("defaults the turn diff to showing whitespace, and hides it only when asked", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({ status: 200, ok: true, data: {} });
    transporter.responses.push({ status: 200, ok: true, data: {} });
    transporter.responses.push({ status: 200, ok: true, data: {} });
    await transport.turnDiff("s1", 3);
    await transport.turnDiff("s1", 3, { ignoreWhitespace: true });
    await transport.turnDiff("s1", 3, { ignoreWhitespace: false });
    assert.deepEqual(
      transporter.requests.map((request) => request.query),
      [{ ignoreWhitespace: 0 }, { ignoreWhitespace: 1 }, { ignoreWhitespace: 0 }]
    );
  });

  it("asks a thread read for the window and cursor it was given, and nothing else", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    for (let at = 0; at < 3; at += 1) {
      transporter.responses.push({ status: 200, ok: true, data: { kind: "events", seq: 1, events: [] } });
    }
    await transport.read("s1");
    await transport.read("s1", { window: "recent" });
    await transport.read("s1", { after: 4, window: "recent" });
    assert.deepEqual(
      transporter.requests.map((request) => [request.path, request.query]),
      [
        ["/api/sessions/s1/thread", undefined],
        ["/api/sessions/s1/thread", { window: "recent" }],
        ["/api/sessions/s1/thread", { after: 4, window: "recent" }]
      ]
    );
  });
});

describe("indexed history and search", () => {
  it("asks for an older page by cursor and turn count", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const page = {
      threadId: "s 1",
      turns: [],
      items: [],
      checkpoints: [],
      page: { beforeCursor: null },
      seq: 9
    };
    transporter.responses.push({ status: 200, ok: true, data: page });

    const answer = await transport.readHistory("s 1", { before: "cur-1", turns: 20 });

    assert.deepEqual(answer, page);
    assert.equal(transporter.requests[0]?.method, "GET");
    assert.equal(transporter.requests[0]?.path, "/api/sessions/s%201/history");
    assert.deepEqual(transporter.requests[0]?.query, { before: "cur-1", turns: 20 });
  });

  it("omits the cursor for the first page below the window", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({ status: 200, ok: true, data: {} });

    await transport.readHistory("s1", { turns: 5 });

    assert.deepEqual(transporter.requests[0]?.query, { turns: 5 });
  });

  it("searches every thread with the query, the limit and an optional project", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const response = { query: "formatBytes", hits: [], truncated: false, indexed: true };
    transporter.responses.push({ status: 200, ok: true, data: response });
    transporter.responses.push({ status: 200, ok: true, data: response });

    assert.deepEqual(await transport.search({ q: "formatBytes", limit: 20 }), response);
    await transport.search({ q: "x", projectPath: "/w/p" });

    assert.equal(transporter.requests[0]?.method, "GET");
    assert.equal(transporter.requests[0]?.path, "/api/agent/search");
    assert.deepEqual(transporter.requests[0]?.query, { q: "formatBytes", limit: 20 });
    assert.deepEqual(transporter.requests[1]?.query, { q: "x", projectPath: "/w/p" });
  });

  it("forwards the abort signal on both reads", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const controller = new AbortController();

    await transport.readHistory("s1", {}, controller.signal);
    await transport.search({ q: "x" }, controller.signal);

    assert.deepEqual(transporter.requests.map((request) => request.signal?.aborted), [false, false]);
    controller.abort();
    assert.deepEqual(transporter.requests.map((request) => request.signal?.aborted), [true, true]);
  });

  it("maps INDEX_UNAVAILABLE to a typed, non-retryable error", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const envelope = { error: { code: "INDEX_UNAVAILABLE", message: "index is rebuilding" } };
    transporter.responses.push({ status: 503, ok: false, data: envelope });
    transporter.responses.push({ status: 503, ok: false, data: envelope });

    for (const run of [
      () => transport.readHistory("s1", {}),
      () => transport.search({ q: "x" })
    ]) {
      await assert.rejects(run, (error: unknown) => {
        assert.ok(error instanceof AgentChatCommandError);
        assert.equal(error.status, 503);
        assert.equal(error.code, "INDEX_UNAVAILABLE");
        assert.equal(error.message, "index is rebuilding");
        assert.equal(error.retryable, false);
        return true;
      });
    }
  });
});

describe("a call's streamed output (GET …/items/:itemId/output, window by window)", () => {
  /** One window of the join, as a host that windows answers it. */
  const window = (over: Partial<ThreadItemOutputWindowResponse>): ThreadItemOutputWindowResponse => ({
    toolUseId: "call-1",
    offset: 0,
    text: "",
    totalBytes: 0,
    complete: true,
    truncated: false,
    ...over
  });
  const ok = (data: unknown): TransportResponse<unknown> => ({ status: 200, ok: true, data });

  it("pages a window chain to the end and answers the whole join", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    // "héllo " is 7 UTF-8 bytes (é takes two): the next window starts there.
    transporter.responses.push(ok(window({ text: "héllo ", totalBytes: 12, nextOffset: 7, complete: false })));
    // The call printed on between the two reads: its join grew at its end, and the last window says it completed.
    transporter.responses.push(ok(window({ offset: 7, text: "wörld", totalBytes: 13 })));

    const join = await transport.readItemOutput!("s 1", "item/1");

    assert.deepEqual(join, { toolUseId: "call-1", output: "héllo wörld", complete: true, truncated: false });
    const path = "/api/sessions/s%201/items/item%2F1/output";
    assert.deepEqual(
      transporter.requests.map((request) => [request.method, request.path, request.query]),
      [
        ["GET", path, { offset: 0, maxBytes: THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES }],
        ["GET", path, { offset: 7, maxBytes: THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES }]
      ],
      "every window as wide as one read takes, each from where the last one ended"
    );
  });

  it("says what the last window says: a running call's output so far, a join cut at the host's cap", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push(ok(window({ text: "so far\n", totalBytes: 7, complete: false, truncated: true })));

    assert.deepEqual(await transport.readItemOutput!("s1", "i1"), {
      toolUseId: "call-1",
      output: "so far\n",
      complete: false,
      truncated: true
    });
  });

  it("answers an empty join empty — the call streamed nothing", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push(ok(window({})));

    assert.deepEqual(await transport.readItemOutput!("s1", "i1"), {
      toolUseId: "call-1",
      output: "",
      complete: true,
      truncated: false
    });
  });

  it("takes the whole join a host from before windows answers, whatever the query asked", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const whole = { toolUseId: "call-1", output: "every line\n", complete: false, truncated: false };
    transporter.responses.push(ok(whole));

    assert.deepEqual(await transport.readItemOutput!("s1", "i1"), whole);
    assert.equal(transporter.requests.length, 1, "the whole join is the whole answer");
  });

  it("answers null on a 404: the host's ITEM_NOT_FOUND, or a host from before the route", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({
      status: 404,
      ok: false,
      data: { error: { code: "ITEM_NOT_FOUND", message: "Item i1 names no tool call." } }
    });
    transporter.responses.push({
      status: 404,
      ok: false,
      data: { error: { code: "THREAD_NOT_FOUND", message: "No route for GET /threads/s1/items/i1/output" } }
    });

    assert.equal(await transport.readItemOutput!("s1", "i1"), null);
    assert.equal(await transport.readItemOutput!("s1", "i1"), null);
  });

  it("keeps any other failure's code", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({
      status: 503,
      ok: false,
      data: { error: { code: "HOST_UNAVAILABLE", message: "The agent host is restarting." } }
    });

    await assert.rejects(
      () => transport.readItemOutput!("s1", "i1"),
      (error: unknown) => error instanceof AgentChatCommandError && error.code === "HOST_UNAVAILABLE"
    );
  });

  it("refuses a body of neither shape, and windows that do not meet end to end", async () => {
    // Refused at the last page given — never read past it into the fake's default answer.
    const refused = async (...pages: unknown[]): Promise<void> => {
      const transporter = new FakeTransporter();
      const transport = createAgentChatTransport(transporter);
      transporter.responses.push(...pages.map(ok));
      await assert.rejects(() => transport.readItemOutput!("s1", "i1"), /streamed output/);
      assert.equal(transporter.requests.length, pages.length);
    };
    await refused({ seq: 3 });
    // Not the window asked for: a stitched text would hold bytes twice, or skip some.
    await refused(
      window({ text: "abc", totalBytes: 6, nextOffset: 3 }),
      window({ offset: 2, text: "cdef", totalBytes: 6 })
    );
    // A next window where the text does not end, or an empty one before the end: never a gap, never a loop.
    await refused(window({ text: "abc", totalBytes: 6, nextOffset: 4 }));
    await refused(window({ text: "", totalBytes: 6, nextOffset: 0 }));
    // No next window, yet short of the end.
    await refused(window({ text: "abc", totalBytes: 6 }));
    // Another call's window mid-chain.
    await refused(
      window({ text: "abc", totalBytes: 6, nextOffset: 3 }),
      window({ toolUseId: "call-2", offset: 3, text: "def", totalBytes: 6 })
    );
  });

  it("refuses a window wider than one read takes, and a join past the host's cap", async () => {
    // Refused as it arrives — never read past it into the fake's default answer.
    const refused = async (page: ThreadItemOutputWindowResponse): Promise<void> => {
      const transporter = new FakeTransporter();
      const transport = createAgentChatTransport(transporter);
      transporter.responses.push(ok(page));
      await assert.rejects(() => transport.readItemOutput!("s1", "i1"), /next window.*streamed output/);
      assert.equal(transporter.requests.length, 1);
    };
    const wide = THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES + 1;
    await refused(window({ text: "a".repeat(wide), totalBytes: wide }));
    await refused(window({ text: "a", totalBytes: THREAD_ITEM_OUTPUT_MAX_BYTES + 1, nextOffset: 1 }));
  });

  it("takes a whole join arriving mid-chain (an older host back after a rollback) as the answer", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const whole = { toolUseId: "call-1", output: "abcd", complete: true, truncated: false };
    transporter.responses.push(ok(window({ text: "ab", totalBytes: 4, nextOffset: 2, complete: false })));
    transporter.responses.push(ok(whole));

    assert.deepEqual(await transport.readItemOutput!("s1", "i1"), whole, "never the first window glued to it");
    assert.equal(transporter.requests.length, 2);
  });

  it("answers null on a 404 mid-chain — the thread deleted between two reads — dropping what it had", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push(ok(window({ text: "ab", totalBytes: 4, nextOffset: 2, complete: false })));
    transporter.responses.push({
      status: 404,
      ok: false,
      data: { error: { code: "THREAD_NOT_FOUND", message: "No thread s1." } }
    });

    assert.equal(await transport.readItemOutput!("s1", "i1"), null);
    assert.equal(transporter.requests.length, 2);
  });

  it("forwards the abort signal on every page", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push(ok(window({ text: "ab", totalBytes: 4, nextOffset: 2 })));
    transporter.responses.push(ok(window({ offset: 2, text: "cd", totalBytes: 4 })));
    const controller = new AbortController();

    await transport.readItemOutput!("s1", "i1", controller.signal);

    assert.deepEqual(transporter.requests.map((request) => request.signal?.aborted), [false, false]);
    controller.abort();
    assert.deepEqual(transporter.requests.map((request) => request.signal?.aborted), [true, true]);
  });
});

describe("attachments", () => {
  it("carries a chat upload's server-minted AttachmentRef verbatim (the host answers the ref itself)", () => {
    const fromHost = {
      type: "image" as const,
      id: "att_01HXYZ",
      name: "Screenshot.png",
      mimeType: "image/png",
      sizeBytes: 1234
    };
    assert.deepEqual(
      attachmentRefFromUpload(fromHost, { name: "Screenshot.png", type: "image/png" }),
      fromHost
    );
    // The terminal shape still derives the reference from the daemon-side path.
    const fromTerminal = attachmentRefFromUpload(
      { path: "/uploads/x/notes.txt", name: "notes.txt", size: 10 },
      { name: "notes.txt", type: "text/plain" }
    );
    assert.equal(fromTerminal.id, "/uploads/x/notes.txt");
  });

  it("turns an upload response into metadata only — never bytes, never a data URL", () => {
    assert.deepEqual(
      attachmentRefFromUpload({ path: "/a/b.png", name: "b.png", size: 12 }, {
        name: "b.png",
        type: "image/PNG"
      }),
      { type: "image", id: "/a/b.png", name: "b.png", mimeType: "image/png", sizeBytes: 12 }
    );
    assert.deepEqual(
      attachmentRefFromUpload({ path: "/a/b.bin", name: "b.bin", size: 3 }, { name: "b.bin" }),
      { type: "file", id: "/a/b.bin", name: "b.bin", sizeBytes: 3 }
    );
  });

  it("keeps the host's absolute path so the composer can name the file in the prompt", () => {
    const fromHost = {
      type: "file" as const,
      id: "t1-uuid-xlsx",
      name: "q3.xlsx",
      sizeBytes: 5,
      path: "/appdir/daemon/agent/threads/t1/attachments/t1-uuid-xlsx.xlsx"
    };
    assert.deepEqual(attachmentRefFromUpload(fromHost, { name: "q3.xlsx" }), fromHost);
  });

  it("shows the daemon's own reason when it refuses an upload with a flat error", async () => {
    const transporter = new FakeTransporter();
    transporter.responses.push({
      status: 503,
      ok: false,
      data: { code: "HOST_UNAVAILABLE", message: "The agent host is restarting." }
    });
    await assert.rejects(
      () => createAgentChatTransport(transporter).upload("s1", new Blob(["x"]), { name: "a.txt" }),
      { name: "AgentChatCommandError", status: 503, code: "HOST_UNAVAILABLE", message: "The agent host is restarting." }
    );
  });

  it("reads an attachment's bytes back over requestBytes, and refuses where the transporter has none", async () => {
    const plain = new FakeTransporter();
    await assert.rejects(
      () => createAgentChatTransport(plain).fetchAttachment("s1", "att-1"),
      /not supported on this connection/
    );
    assert.equal(plain.requests.length, 0, "never falls back to the JSON request path");

    const binary = new FakeBinaryTransporter();
    const bytes = await createAgentChatTransport(binary).fetchAttachment("s1", "att-1");
    assert.deepEqual(new Uint8Array(bytes), new Uint8Array([1, 2, 3]));
    assert.equal(binary.byteRequests[0]?.method, "GET");
    assert.equal(binary.byteRequests[0]?.path, "/api/sessions/s1/attachments/att-1");

    // A non-ok answer carries no JSON envelope, so the mapping is the bare
    // status under the fallback message — never the empty bytes.
    binary.byteResponses.push({ ok: false, status: 404, data: new ArrayBuffer(0) });
    await assert.rejects(
      () => createAgentChatTransport(binary).fetchAttachment("s1", "att-gone"),
      (error: unknown) => {
        assert.ok(error instanceof AgentChatCommandError);
        assert.equal(error.status, 404);
        assert.equal(error.code, "UNKNOWN");
        return true;
      }
    );
  });
});

describe("on-demand agent rows", () => {
  it("opts the stream in on every connection, a resume included, and passes the agent-rows frame through without moving the cursor", () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    const frames: AgentChatStreamFrame[] = [];
    mock.timers.enable({ apis: ["setTimeout"] });
    const handle = transport.stream("s1", { agentRows: "on-demand" }, { onFrame: (frame) => frames.push(frame) });
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?window=recent&agentRows=on-demand");
    transporter.latest.handlers.onData(
      line({ kind: "event", seq: 7, event: ev("thread.reverted", { turnCount: 1 }, { seq: 7 }) }) +
        line({ kind: "synchronized", hostInstanceId: "h1", streamId: "s-1" }) +
        line({ kind: "agent-rows", seq: 7, agentIds: ["a"], items: [], after: [] })
    );
    assert.deepEqual(frames.map((frame) => frame.kind), ["event", "synchronized", "agent-rows"]);
    assert.equal(handle.lastSeq, 7);
    transporter.latest.handlers.onEnd();
    mock.timers.tick(1_000);
    assert.equal(transporter.latest.path, "/api/sessions/s1/events?after=7&window=recent&agentRows=on-demand");
    handle.close();
  });

  it("reads the thread with the opt-in, and posts a request for an agent's rows", async () => {
    const transporter = new FakeTransporter();
    const transport = createAgentChatTransport(transporter);
    transporter.responses.push({ status: 200, ok: true, data: { kind: "snapshot", thread: snapshot({ seq: 3 }) } });
    await transport.read("s1", { agentRows: "on-demand" });
    assert.deepEqual(transporter.requests.at(-1)?.query, { agentRows: "on-demand" });
    transporter.responses.push({ status: 200, ok: true, data: { kind: "snapshot", thread: snapshot({ seq: 3 }) } });
    await transport.read("s1");
    assert.equal(transporter.requests.at(-1)?.query, undefined, "a read without it asks for the whole snapshot");
    transporter.responses.push({ status: 200, ok: true, data: { ok: true } });
    assert.deepEqual(await transport.requestAgentRows!("s1", { streamId: "s-1", agentIds: ["a"] }), { ok: true });
    const posted = transporter.requests.at(-1)!;
    assert.equal(posted.method, "POST");
    assert.equal(posted.path, "/api/sessions/s1/agent-rows");
    assert.deepEqual(posted.body, { streamId: "s-1", agentIds: ["a"] });
    transporter.responses.push({
      status: 404,
      ok: false,
      data: { error: { code: "STREAM_NOT_FOUND", message: "That stream is no longer open." } }
    });
    await assert.rejects(transport.requestAgentRows!("s1", { streamId: "s-1", agentIds: ["a"] }), (error: unknown) => {
      assert.ok(error instanceof AgentChatCommandError);
      assert.equal(error.status, 404);
      assert.equal(error.code, "STREAM_NOT_FOUND");
      return true;
    });
  });
});
