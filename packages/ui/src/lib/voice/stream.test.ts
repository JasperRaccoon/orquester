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
  const stream = openSpeechStream(() => "ws://localhost", start, frames, {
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
  const stream = openSpeechStream(() => "ws://localhost", start, [new Int16Array([2])], {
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
  const stream = openSpeechStream(() => "ws://localhost", start, frames, {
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
  const stream = openSpeechStream(() => "ws://localhost", start, frames, {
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

test("a recording over the daemon's five minutes goes in parts, and a retry goes on after the last one", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const original = globalThis.WebSocket;
  t.after(() => { globalThis.WebSocket = original; });
  globalThis.WebSocket = MockSocket as unknown as typeof WebSocket;
  // Speech for six minutes with a pause at 4:10.
  const second = (level: number) => new Int16Array(16_000).fill(level);
  const frames = Array.from({ length: 360 }, (_, i) => second(i >= 250 && i < 256 ? 10 : 5000));
  const progress = { from: 0, texts: [] };
  const results: string[] = [];
  const errors: unknown[] = [];
  const open = () => openSpeechStream(() => "ws://localhost", start, frames, {
    progress() {}, prepared() {}, preview() {}, result: value => results.push(value), error: (_, why) => errors.push(why)
  }, progress);
  const hear = (text: string) => {
    const socket = MockSocket.latest;
    socket.onopen();
    socket.receive({ type: "ready" });
    while (typeof socket.sent.at(-1) !== "string") socket.receive({ type: "ack" });
    const audio = socket.sent.slice(1, -1);
    socket.receive({ type: "result", text });
    return audio;
  };
  open().finish();
  const first = hear("one.");
  assert.ok(first.length > 250 && first.length <= 256, `cut in the pause, not at ${first.length}`);
  for (let i = 0; i < 4; i++) {
    MockSocket.latest.onclose();
    t.mock.timers.tick(5000);
  }
  assert.deepEqual(errors, [{ lost: true }]);
  open().finish();
  assert.equal(first.length + hear("two.").length, frames.length);
  assert.deepEqual(results, ["one. two."]);
});

test("while another recording has the recognizer, a finished one waits as long as it takes", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const original = globalThis.WebSocket;
  t.after(() => { globalThis.WebSocket = original; });
  globalThis.WebSocket = MockSocket as unknown as typeof WebSocket;
  const results: string[] = [];
  openSpeechStream(() => "ws://localhost", start, [new Int16Array([1])], {
    progress() {}, prepared() {}, preview() {}, result: value => results.push(value), error: assert.fail
  }).finish();
  for (let i = 0; i < 20; i++) {
    MockSocket.latest.onopen();
    MockSocket.latest.receive({ type: "error", message: "Another dictation is running", busy: true });
    t.mock.timers.tick(2000);
  }
  MockSocket.latest.onopen();
  MockSocket.latest.receive({ type: "ready" });
  MockSocket.latest.receive({ type: "result", text: "at last" });
  assert.deepEqual(results, ["at last"]);
});
