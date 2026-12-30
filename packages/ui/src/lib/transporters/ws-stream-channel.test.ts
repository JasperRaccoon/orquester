import assert from "node:assert/strict";
import { afterEach, beforeEach, mock, test } from "node:test";

import type { StreamHandlers } from "../transporter";
import { WsStreamChannel } from "./ws-stream-channel";

class FakeWebSocket {
  static readonly OPEN = 1;
  static dialed: FakeWebSocket[] = [];
  readyState = 0;
  sent: Array<Record<string, unknown>> = [];
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: (() => void) | null = null;
  constructor(readonly url: string) {
    FakeWebSocket.dialed.push(this);
  }
  send(data: string): void {
    this.sent.push(JSON.parse(data));
  }
  close(): void {
    this.readyState = 3;
  }
  receive(frame: object | string): void {
    this.onmessage?.({ data: typeof frame === "string" ? frame : JSON.stringify(frame) });
  }
  ready(): void {
    this.readyState = FakeWebSocket.OPEN;
    this.receive({ t: "ready" });
  }
  drop(): void {
    this.readyState = 3;
    this.onclose?.();
  }
}

const realWebSocket = globalThis.WebSocket;
beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"] });
  FakeWebSocket.dialed = [];
  (globalThis as { WebSocket: unknown }).WebSocket = FakeWebSocket;
});
afterEach(() => {
  mock.timers.reset();
  (globalThis as { WebSocket: unknown }).WebSocket = realWebSocket;
});

/** A channel and what one stream read through it saw. */
function open(channel: WsStreamChannel, path = "/events") {
  const seen: string[] = [];
  const handlers: StreamHandlers = {
    onData: (chunk) => seen.push(chunk),
    onEnd: () => seen.push("<end>"),
    onError: (error) => seen.push(`<${(error as { status?: number }).status}>`)
  };
  const handle = channel.open(path, handlers, () => {
    seen.push("<http>");
    return { close: () => seen.push("<http closed>") };
  });
  return { seen, handle };
}

test("streams share one socket, and all end when it is lost; the next one dials again", () => {
  const channel = new WsStreamChannel("ws://daemon/ws-streams", "tok");
  const events = open(channel);
  const chat = open(channel, "/api/sessions/s/events");
  const socket = FakeWebSocket.dialed[0]!;
  assert.deepEqual(socket.sent, []);
  socket.ready();
  assert.deepEqual(socket.sent.map(({ t, path }) => [t, path]), [["open", "/events"], ["open", "/api/sessions/s/events"]]);
  const [eventsId, chatId] = socket.sent.map(({ id }) => id as string);
  socket.receive(`${eventsId}\n{"a":1}\n`);
  socket.receive(`${chatId}\n:hb\n`);
  socket.drop();
  assert.deepEqual(events.seen, ['{"a":1}\n', "<end>"]);
  assert.deepEqual(chat.seen, [":hb\n", "<end>"]);
  open(channel);
  assert.equal(FakeWebSocket.dialed.length, 2);
});

test("a daemon that accepts the socket and never serves it is read over HTTP", () => {
  const channel = new WsStreamChannel("ws://daemon/ws-streams");
  const first = open(channel);
  FakeWebSocket.dialed[0]!.drop();
  assert.deepEqual(first.seen, ["<http>"]);
  first.handle.close();
  assert.deepEqual(first.seen, ["<http>", "<http closed>"]);
  // Not dialed again for every stream.
  assert.deepEqual(open(channel).seen, ["<http>"]);
  assert.equal(FakeWebSocket.dialed.length, 1);
});

test("a refused stream reports its status and ends alone", () => {
  const channel = new WsStreamChannel("ws://daemon/ws-streams");
  const refused = open(channel);
  const other = open(channel);
  const socket = FakeWebSocket.dialed[0]!;
  socket.ready();
  socket.receive({ t: "end", id: socket.sent[0]!.id as string, status: 401 });
  assert.deepEqual(refused.seen, ["<401>", "<end>"]);
  assert.deepEqual(other.seen, []);
});

test("a socket that went silent is dropped only after an unanswered ping", () => {
  const channel = new WsStreamChannel("ws://daemon/ws-streams");
  const stream = open(channel);
  const socket = FakeWebSocket.dialed[0]!;
  socket.ready();
  const pings = () => socket.sent.filter(({ t }) => t === "ping").length;
  mock.timers.tick(20_000);
  assert.equal(pings(), 1);
  socket.receive({ t: "pong" });
  mock.timers.tick(15_000);
  assert.deepEqual([pings(), stream.seen], [1, []]);
  mock.timers.tick(5_000);
  assert.equal(pings(), 2);
  mock.timers.tick(10_000);
  assert.deepEqual(stream.seen, ["<end>"]);
});
