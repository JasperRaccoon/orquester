import { strict as assert } from "node:assert";
import { once } from "node:events";
import type { AddressInfo } from "node:net";
import { test, type TestContext } from "node:test";

import { decodeStreamData, type EventMessage, type EventsHelloPayload } from "@orquester/api";
import { WebSocket } from "ws";

import { testAuthSessions } from "./auth/testing.ts";
import { Broadcaster } from "./broadcaster.ts";
import { testServer } from "./server-testing.ts";

/** A listening daemon and one `/ws-streams` client whose frames are awaited one by one. */
async function streamClient(t: TestContext) {
  const { authSessions, token } = await testAuthSessions();
  const broadcaster = new Broadcaster();
  const app = testServer("/tmp", { authSessions, broadcaster }, "remote");
  t.after(() => app.close());
  await app.listen({ host: "127.0.0.1", port: 0 });
  const { port } = app.server.address() as AddressInfo;
  const socket = new WebSocket(`ws://127.0.0.1:${port}/ws-streams?token=${token}`);
  t.after(() => socket.terminate());
  const frames: string[] = [];
  const waiting: Array<(frame: string) => void> = [];
  socket.on("message", (raw) => {
    const frame = raw.toString();
    const next = waiting.shift();
    if (next) next(frame);
    else frames.push(frame);
  });
  const frame = async (): Promise<string> => frames.shift() ?? new Promise((resolve) => waiting.push(resolve));
  /** The next event of stream `id`; one of a stream just closed may still be on its way. */
  const lines: string[] = [];
  const event = async (id: string): Promise<EventMessage> => {
    while (lines.length === 0) {
      const data = decodeStreamData(await frame());
      if (data?.id === id) lines.push(...data.chunk.split("\n").filter(Boolean));
    }
    return JSON.parse(lines.shift()!) as EventMessage;
  };
  const send = (message: object): void => socket.send(JSON.stringify(message));
  assert.deepEqual(JSON.parse(await frame()), { t: "ready" });
  return { app, port, token, authSessions, broadcaster, socket, frame, event, send };
}

test("a client that comes back gets the events it missed, over the compressed socket", async (t) => {
  const { broadcaster, socket, event, send } = await streamClient(t);
  assert.match(socket.extensions, /permessage-deflate/);
  send({ t: "open", id: "a", path: "/events?after=0" });
  const hello = (await event("a")).payload as EventsHelloPayload;
  assert.equal(hello.resumed, false);
  broadcaster.publish("test", "one", { text: "ñ" });
  const seen = await event("a");
  assert.deepEqual([seen.type, seen.seq, seen.payload], ["one", hello.seq + 1, { text: "ñ" }]);

  send({ t: "close", id: "a" });
  broadcaster.publish("test", "two", {});
  send({ t: "open", id: "b", path: `/events?after=${seen.seq}&epoch=${hello.epoch}` });
  assert.equal(((await event("b")).payload as EventsHelloPayload).resumed, true);
  assert.equal((await event("b")).type, "two");
  broadcaster.publish("test", "three", {});
  assert.equal((await event("b")).type, "three");
});

test("a cursor of another daemon process, or older than what is kept, is not resumed", () => {
  const broadcaster = new Broadcaster();
  const { epoch } = broadcaster.resume(0, undefined).hello;
  for (let i = 0; i < 3000; i += 1) broadcaster.publish("test", "event", i);
  assert.equal(broadcaster.resume(2990, "another").hello.resumed, false);
  assert.equal(broadcaster.resume(1, epoch).hello.resumed, false);
  assert.equal(broadcaster.resume(3001, epoch).hello.resumed, false);
  assert.equal(broadcaster.resume(Number.NaN, epoch).hello.resumed, false);
  const { hello, missed } = broadcaster.resume(2998, epoch);
  assert.deepEqual([hello.resumed, missed.map((data) => (JSON.parse(data) as EventMessage).payload)], [true, [2998, 2999]]);
});

test("only the event streams are served, and a refused one ends with its status", async (t) => {
  const { frame, send } = await streamClient(t);
  send({ t: "open", id: "a", path: "/api/info" });
  assert.deepEqual(JSON.parse(await frame()), { t: "end", id: "a", status: 400 });
  send({ t: "open", id: "a", path: "/events?project=/a b" });
  assert.deepEqual(JSON.parse(await frame()), { t: "end", id: "a", status: 400 });
  send({ t: "open", id: "b", path: "/events?project=/etc" });
  const refused = JSON.parse(await frame()) as { t: string; id: string; status: number };
  assert.deepEqual([refused.t, refused.id], ["end", "b"]);
  assert.ok(refused.status >= 400);
});

test("revoking the session closes its socket, and a bad token never opens one", async (t) => {
  const { authSessions, port, token, socket } = await streamClient(t);
  const session = authSessions.verify(token)!;
  const closed = once(socket, "close");
  await authSessions.revoke(session.id);
  assert.equal((await closed)[0], 1008);
  const refused = new WebSocket(`ws://127.0.0.1:${port}/ws-streams?token=${token}`);
  assert.equal((await once(refused, "close"))[0], 1008);
});

test("sockets that carry frames already compressed do not negotiate compression", async (t) => {
  const { port, token } = await streamClient(t);
  const socket = new WebSocket(`ws://127.0.0.1:${port}/ws-browser?token=${token}`);
  await once(socket, "open");
  assert.equal(socket.extensions, "");
  socket.terminate();
});
