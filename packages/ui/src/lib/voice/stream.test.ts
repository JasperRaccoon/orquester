import assert from "node:assert/strict";
import test from "node:test";
import { openSpeechStream } from "./stream";

class MockSocket {
  static latest: MockSocket;
  constructor() { MockSocket.latest = this; }
  onmessage!: (event: { data: string }) => void;
  onopen!: () => void;
  onclose!: () => void;
  sent: (string | Int16Array)[] = [];
  send(message: string | Int16Array) { this.sent.push(message); }
  close() { this.onclose(); }
  receive(message: object) { this.onmessage({ data: JSON.stringify(message) }); }
}

const start = { type: "start", language: "auto", filterSilence: true, model: "nemotron", cpuOnly: false } as const;

test("stopping during a cold load replays all audio with bounded backpressure, then returns one final transcript", t => {
  const original = globalThis.WebSocket;
  t.after(() => { globalThis.WebSocket = original; });
  globalThis.WebSocket = MockSocket as unknown as typeof WebSocket;
  const frames = Array.from({ length: 42 }, (_, i) => new Int16Array([i]));
  const results: string[] = [];
  const stream = openSpeechStream("ws://localhost", start, frames, {
    progress() {}, prepared() {}, preview() {}, result: value => results.push(value), error: assert.fail
  });
  const socket = MockSocket.latest;
  stream.finish();
  socket.onopen();
  assert.deepEqual(socket.sent, [JSON.stringify(start)]);
  socket.receive({ type: "ready" });
  assert.ok(socket.sent.length > 1 && socket.sent.length < frames.length);
  for (const _ of frames) socket.receive({ type: "ack", preview: "Qué" });
  assert.deepEqual(socket.sent.slice(1, -1), frames);
  assert.equal(socket.sent.at(-1), JSON.stringify({ type: "finish" }));
  socket.receive({ type: "result", text: "Qué tal" });
  socket.receive({ type: "result", text: "duplicate" });
  assert.deepEqual(results, ["Qué tal"]);
});

test("canceling while the model starts prevents late frames, transcript insertion and retry errors", t => {
  const original = globalThis.WebSocket;
  t.after(() => { globalThis.WebSocket = original; });
  globalThis.WebSocket = MockSocket as unknown as typeof WebSocket;
  const stream = openSpeechStream("ws://localhost", start, [new Int16Array([2])], {
    progress() {}, prepared() {}, preview() {}, result: assert.fail, error: assert.fail
  });
  const socket = MockSocket.latest;
  socket.onopen();
  stream.close();
  socket.receive({ type: "ready" });
  socket.receive({ type: "result", text: "too late" });
  assert.equal(socket.sent.length, 1);
});

test("a disconnect during capture and another after finish replay the complete recording exactly once", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const original = globalThis.WebSocket;
  t.after(() => { globalThis.WebSocket = original; });
  globalThis.WebSocket = MockSocket as unknown as typeof WebSocket;
  const frames = [new Int16Array([1])];
  const results: string[] = [];
  const stream = openSpeechStream("ws://localhost", start, frames, {
    progress() {}, prepared() {}, preview() {}, result: value => results.push(value), error: assert.fail
  });
  const first = MockSocket.latest;
  first.onopen();
  first.receive({ type: "ready" });
  first.receive({ type: "ack" });
  first.onclose();
  frames.push(new Int16Array([2]));
  stream.pump();
  t.mock.timers.tick(1000);
  const second = MockSocket.latest;
  second.onopen();
  second.receive({ type: "ready" });
  frames.push(new Int16Array([3]));
  stream.finish();
  second.onclose();
  t.mock.timers.tick(1000);
  const busy = MockSocket.latest;
  busy.onopen();
  busy.receive({ type: "error", message: "Previous decoder closing", busy: true });
  t.mock.timers.tick(2000);
  const last = MockSocket.latest;
  last.onopen();
  last.receive({ type: "ready" });
  assert.deepEqual(last.sent, [JSON.stringify(start), ...frames, JSON.stringify({ type: "finish" })]);
  second.receive({ type: "result", text: "obsolete" });
  last.receive({ type: "result", text: "complete" });
  assert.deepEqual(results, ["complete"]);
});

test("a long outage keeps the microphone recording locally, and cancel stops pending retries", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const original = globalThis.WebSocket;
  t.after(() => { globalThis.WebSocket = original; });
  globalThis.WebSocket = MockSocket as unknown as typeof WebSocket;
  const frames = [new Int16Array([1])];
  const stream = openSpeechStream("ws://localhost", start, frames, {
    progress() {}, prepared() {}, preview() {}, result: assert.fail, error: assert.fail
  });
  for (let i = 0; i < 6; i++) {
    MockSocket.latest.onclose();
    t.mock.timers.tick(5000);
  }
  frames.push(new Int16Array([2]));
  stream.finish();
  t.mock.timers.tick(5000);
  const last = MockSocket.latest;
  last.onopen();
  last.receive({ type: "ready" });
  assert.deepEqual(last.sent.slice(1, -1), frames);
  last.onclose();
  stream.close();
  t.mock.timers.tick(30000);
  assert.equal(MockSocket.latest, last);
});
