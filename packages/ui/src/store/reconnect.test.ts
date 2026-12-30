/**
 * What a dropped event stream costs: nothing visible and nothing loaded again when the daemon can
 * continue it, a full reload when it cannot.
 */

import assert from "node:assert/strict";
import { beforeEach, mock, test, type TestContext } from "node:test";

import type { StreamHandlers, TransportRequest } from "../lib/transporter";
import type { UiConnection } from "../types";
import { useAppStore } from "./app.ts";

const connection: UiConnection = { id: "local", name: "local", kind: "local", endpoint: "unix:/x", status: "disconnected" };
const store = () => useAppStore.getState();

/** The daemon's side: its event numbering, the streams opened and the requests made. */
let position: { epoch: string; seq: number };
let streams: Array<{ query: URLSearchParams; handlers: StreamHandlers }>;
let requests: string[];
let healthy: boolean;

const transporter = {
  kind: "stub",
  request: async (req: TransportRequest) => {
    requests.push(req.path);
    if (!healthy) throw new TypeError("Failed to fetch");
    const data = req.path === "/health" ? { ok: true } : req.path === "/api/auth/info" ? { authRequired: false } : req.path === "/api/info" ? { events: position } : undefined;
    return data ? { status: 200, ok: true, data } : { status: 404, ok: false, data: {} };
  },
  openStream: (path: string, handlers: StreamHandlers) => {
    streams.push({ query: new URL(path, "http://x").searchParams, handlers });
    return { close() {} };
  }
};

const settle = async () => {
  for (let i = 0; i < 20; i += 1) await new Promise<void>((resolve) => setImmediate(resolve));
};
const line = (stream: { handlers: StreamHandlers }, event: object) => stream.handlers.onData(`${JSON.stringify(event)}\n`);
const hello = (stream: { handlers: StreamHandlers }, resumed: boolean) => line(stream, { channel: "daemon", type: "events.hello", payload: { ...position, resumed } });

/** A connected app that has applied event 8, and every `connectionStatus` it shows from here on. */
async function connected(t: TestContext) {
  await store().initConnections({ localConnection: connection, localTransporter: transporter as never, defaultUseTitlebar: false });
  await settle();
  assert.equal(store().connectionStatus, "connected");
  assert.deepEqual([streams[0]!.query.get("after"), streams[0]!.query.get("epoch")], ["7", "e1"]);
  hello(streams[0]!, true);
  line(streams[0]!, { channel: "x", type: "x", payload: {}, seq: 8 });
  requests.length = 0;
  const shown: string[] = [];
  t.after(useAppStore.subscribe((state, before) => state.connectionStatus !== before.connectionStatus && shown.push(state.connectionStatus)));
  return shown;
}

// One clock for the whole file: the store keeps timers from one test to the next.
mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: 1_000_000 });

beforeEach(() => {
  position = { epoch: "e1", seq: 7 };
  streams = [];
  requests = [];
  healthy = true;
});

test("a stream that drops continues where it left off, unseen and with nothing loaded again", async (t) => {
  const shown = await connected(t);
  const api = store().api;
  streams[0]!.handlers.onEnd();
  await settle();
  assert.deepEqual([streams.length, streams[1]!.query.get("after"), streams[1]!.query.get("epoch")], [2, "8", "e1"]);
  hello(streams[1]!, true);
  line(streams[1]!, { channel: "usage", type: "usage", payload: { missed: true }, seq: 9 });
  await settle();
  assert.deepEqual([shown, requests], [[], []]);
  assert.deepEqual(store().usage, { missed: true });
  assert.equal(store().api, api);
  // The next drop continues from what the resumed stream brought.
  streams[1]!.handlers.onEnd();
  await settle();
  assert.equal(streams[2]!.query.get("after"), "9");
});

test("workspaces another client changed are read again", async (t) => {
  await connected(t);
  line(streams[0]!, { channel: "projects", type: "workspaces.changed", payload: { workspace: "acme" }, seq: 9 });
  await settle();
  assert.deepEqual(requests, ["/api/workspaces"]);
});

test("a daemon that cannot continue the stream has everything loaded again", async (t) => {
  const shown = await connected(t);
  position = { epoch: "e2", seq: 3 };
  streams[0]!.handlers.onEnd();
  await settle();
  hello(streams[1]!, false);
  await settle();
  assert.deepEqual(shown, ["connecting", "connected"]);
  assert.ok(requests.includes("/api/workspaces"));
  assert.deepEqual([streams[2]!.query.get("after"), streams[2]!.query.get("epoch")], ["3", "e2"]);
});

test("a drop that lasts is shown, and still continues without a reload once the daemon answers", async (t) => {
  const shown = await connected(t);
  healthy = false;
  streams[0]!.handlers.onEnd();
  for (let passed = 0; passed < 6_000; passed += 100) {
    for (const stream of streams.slice(1)) stream.handlers.onEnd();
    await settle();
    mock.timers.tick(100);
  }
  assert.deepEqual(shown, ["connecting"]);
  healthy = true;
  requests.length = 0;
  store().wakeConnections();
  await settle();
  hello(streams.at(-1)!, true);
  await settle();
  assert.deepEqual(shown, ["connecting", "connected"]);
  assert.deepEqual(requests, ["/health"]);
});

test("a stream that still delivers is never doubted with a health request; a silent one is", async (t) => {
  const shown = await connected(t);
  for (let beat = 0; beat < 4; beat += 1) {
    mock.timers.tick(15_000);
    line(streams[0]!, { channel: "daemon", type: "daemon.heartbeat", payload: {} });
  }
  assert.equal(requests.length, 0);
  mock.timers.tick(25_000);
  assert.ok(requests.includes("/health"));
  assert.deepEqual(shown, []);
});
