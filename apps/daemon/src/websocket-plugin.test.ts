import { strict as assert } from "node:assert";
import { test } from "node:test";

import type { FastifyInstance } from "fastify";

import { testAuthSessions } from "./auth/testing.ts";
import { testServer } from "./server-testing.ts";

// @fastify/websocket's preClose hook closes its WebSocketServer. Fastify copies a hook added after
// child contexts exist onto each of them, so a plugin registered late closed the server once per
// child (`wss.close(cb)` → one `close` listener each): past ten, Node's MaxListenersExceededWarning
// at every daemon shutdown. Registered before any child context, it closes it once.
test("shutting the app down leaves no WebSocketServer listener warning", async (t) => {
  const { authSessions } = await testAuthSessions();
  const services = {
    authSessions,
    devices: {
      // Reproduce a populated daemon: late plugin hooks exceed Node's listener limit.
      registerRoutes: (app: FastifyInstance) => {
        for (let route = 0; route < 12; route += 1) {
          void app.register(async (scope) => {
            scope.get(`/device-fixture/${route}`, () => ({}));
          });
        }
      },
      registerWsRoutes: async () => {}
    }
  };
  const app = testServer("/tmp", services, "remote");
  t.after(() => app.close());
  await app.ready();
  const warnings: string[] = [];
  const onWarning = (warning: Error) => void warnings.push(warning.name);
  process.on("warning", onWarning);
  try {
    await app.close();
    await new Promise((resolve) => setImmediate(resolve));
  } finally {
    process.off("warning", onWarning);
  }
  assert.deepEqual(warnings.filter((name) => name === "MaxListenersExceededWarning"), []);
});

test("a malformed frame on the browser socket is ignored", async (t) => {
  const { authSessions, token } = await testAuthSessions();
  const touches: unknown[] = [];
  const unknown: unknown[] = [];
  const record = async (...args: unknown[]) => void unknown.push(args);
  const browsers = {
    dispatchTouch: (_id: string, kind: string, points: unknown) => void touches.push([kind, points]),
    dispatchPointer: record,
    dispatchKey: record,
    navigate: record,
    setViewport: record
  };
  const app = testServer("/tmp", { authSessions, browsers }, "remote");
  t.after(() => app.close());
  await app.ready();
  const socket = await app.injectWS(`/ws-browser?token=${token}`);
  const answer = new Promise<string>((resolve) => socket.once("message", (data: Buffer) => resolve(data.toString())));
  const touch = (fields: object) => JSON.stringify({ t: "touch", id: "tab", ...fields });
  const malformed = ["not json", "null", "1", touch({ kind: "start" }), touch({ kind: "move", points: [null] }), touch({ kind: "tap", points: [] })];
  malformed.push(JSON.stringify({ t: "pointer", id: "tab", kind: "tap", x: 1, y: 2, button: "left" }), JSON.stringify({ t: "key", id: "tab", kind: "press", key: "a", code: "KeyA", text: "a" }));
  malformed.push(JSON.stringify({ t: "nav", id: "tab", action: "stop" }), JSON.stringify({ t: "viewport", id: "tab", mode: "tablet" }));
  for (const frame of [...malformed, touch({ kind: "start", points: [{ x: 1, y: 2 }] }), touch({ kind: "end" }), '{"t":"ping"}']) socket.send(frame);
  assert.deepEqual(JSON.parse(await answer), { t: "pong" });
  assert.deepEqual(touches, [["start", [{ x: 1, y: 2 }]], ["end", []]]);
  assert.deepEqual(unknown, []);
  socket.terminate();
});
