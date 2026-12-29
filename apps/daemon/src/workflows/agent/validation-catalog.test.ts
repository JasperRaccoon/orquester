import assert from "node:assert/strict";
import test from "node:test";
import { FakeChatHost } from "./testing/fake-chat-host.ts";
import { flush } from "../testing/fakes.ts";
import { FakeClock } from "./testing/fake-clock.ts";
import { createValidationCatalog } from "./validation-catalog.ts";

test("nothing is known before the client is attached; ready() then reads the host's catalogue", async () => {
  const host = new FakeChatHost({ clock: new FakeClock("2026-09-28T12:00:00.000Z") });
  let api: FakeChatHost | null = null;
  const catalog = createValidationCatalog({ api: () => api });
  await catalog.ready();
  assert.equal(catalog.current(), undefined);
  api = host;
  await catalog.ready();
  const read = catalog.current();
  assert.deepEqual(read?.agents.find((agent) => agent.id === "codex"), { id: "codex", enabled: true, models: ["gpt-5"] });
});

/** An API whose every request is counted, answering from `answer` (or failing). */
function countingApi(answer: (method: string, path: string) => Promise<{ status: number; body: unknown }>) {
  const api = {
    requests: 0,
    request(method: string, path: string) {
      api.requests += 1;
      return answer(method, path);
    }
  };
  return api;
}

test("a failed read is not retried on every request, only once the refresh window has passed", async (context) => {
  let t = 1_000_000;
  context.mock.method(Date, "now", () => t);
  const api = countingApi(async () => ({ status: 500, body: {} }));
  const catalog = createValidationCatalog({ api: () => api as never });
  await catalog.ready();
  const afterFirst = api.requests;
  assert.ok(afterFirst > 0);
  for (let i = 0; i < 5; i += 1) {
    assert.equal(catalog.current(), undefined);
    await catalog.ready();
  }
  assert.equal(api.requests, afterFirst, "no read inside the backoff");
  t += 29_999;
  await catalog.ready();
  assert.equal(api.requests, afterFirst);
  t += 1;
  await catalog.ready();
  assert.equal(api.requests, afterFirst * 2, "one more read once the window has passed");
});

test("expire() reads again at once — even inside a failure's backoff — and keeps the last reading until then", async (context) => {
  const host = new FakeChatHost({ clock: new FakeClock("2026-09-28T12:00:00.000Z") });
  let failing = false;
  const api = countingApi((method, path) => (failing ? Promise.resolve({ status: 500, body: {} }) : host.request(method as never, path)));
  context.mock.method(Date, "now", () => 1_000_000);
  const catalog = createValidationCatalog({ api: () => api as never });
  await catalog.ready();
  const first = catalog.current();
  assert.ok(first);
  const reads = api.requests;
  // Fresh: no read.
  await catalog.ready();
  assert.equal(api.requests, reads);
  // A failing read after expire keeps the last reading, then backs off.
  failing = true;
  catalog.expire();
  assert.deepEqual(catalog.current(), first, "the last reading answers while the new one is read");
  await catalog.ready();
  assert.deepEqual(catalog.current(), first);
  const failed = api.requests;
  await catalog.ready();
  assert.equal(api.requests, failed, "backing off");
  // A change: read again at once.
  failing = false;
  catalog.expire();
  await catalog.ready();
  assert.ok(api.requests > failed);
  assert.deepEqual(catalog.current(), first);
});

test("ready() waits for the newer read when expire() overtakes the one it started, and only one read follows", async () => {
  const host = new FakeChatHost({ clock: new FakeClock("2026-09-28T12:00:00.000Z") });
  // Every read begins with the registry: each one is held there until the test answers it.
  const held: (() => void)[] = [];
  const api = countingApi(async (method, path) => {
    if (path === "/api/registry") await new Promise<void>((resolve) => held.push(resolve));
    return host.request(method as never, path);
  });
  const catalog = createValidationCatalog({ api: () => api as never });
  let saved = false;
  const save = catalog.ready().then(() => { saved = true; });
  catalog.expire();
  const newer = catalog.ready();
  held[0]!();
  await flush();
  assert.equal(saved, false, "the overtaken read's answer was dropped");
  assert.equal(catalog.current(), undefined);
  assert.equal(held.length, 2, "current() joins the newer read");
  held[1]!();
  await Promise.all([save, newer]);
  assert.ok(catalog.current());
});
