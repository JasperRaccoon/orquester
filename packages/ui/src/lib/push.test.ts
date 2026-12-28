import assert from "node:assert/strict";
import { afterEach, it, mock } from "node:test";

import type { ApiClient } from "./api-client";
import { enablePush } from "./push.ts";

const originals = (["navigator", "Notification"] as const).map(
  (name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const
);

afterEach(() => {
  for (const [name, descriptor] of originals) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
});

it("a subscription the daemon could not register is dropped from the browser", async () => {
  const unsubscribe = mock.fn(async () => true);
  const subscription = {
    endpoint: "https://push.example/1",
    toJSON: () => ({ keys: { p256dh: "p", auth: "a" } }),
    unsubscribe
  };
  const define = (name: string, value: unknown) =>
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  define("Notification", { requestPermission: async () => "granted" });
  define("navigator", {
    userAgent: "test",
    serviceWorker: { ready: Promise.resolve({ pushManager: { subscribe: async () => subscription } }) }
  });
  const failure = new Error("offline");
  const api = {
    pushInfo: async () => ({ supported: true, vapidPublicKey: "AAAA" }),
    pushSubscribe: async () => {
      throw failure;
    }
  } as unknown as ApiClient;

  await assert.rejects(enablePush(api), (error) => error === failure);
  assert.equal(unsubscribe.mock.callCount(), 1);
});
