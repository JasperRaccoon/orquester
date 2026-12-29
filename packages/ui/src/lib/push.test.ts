import assert from "node:assert/strict";
import { afterEach, beforeEach, it, mock } from "node:test";

import type { ApiClient } from "./api-client";
import { disablePush, enablePush } from "./push.ts";

const originals = (["window", "navigator", "Notification"] as const).map(
  (name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const
);

const unsubscribe = mock.fn(async () => true);
const failure = new Error("offline");
const api = {
  pushInfo: async () => ({ supported: true, vapidPublicKey: "AAAA" }),
  pushSubscribe: async () => {
    throw failure;
  },
  pushUnsubscribe: async () => {
    throw failure;
  }
} as unknown as ApiClient;

beforeEach(() => {
  unsubscribe.mock.resetCalls();
  const subscription = {
    endpoint: "https://push.example/1",
    toJSON: () => ({ keys: { p256dh: "p", auth: "a" } }),
    unsubscribe
  };
  const pushManager = { subscribe: async () => subscription, getSubscription: async () => subscription };
  const define = (name: string, value: unknown) =>
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  define("window", { PushManager: {}, Notification: {} });
  define("Notification", { requestPermission: async () => "granted" });
  define("navigator", { userAgent: "test", serviceWorker: { ready: Promise.resolve({ pushManager }) } });
});

afterEach(() => {
  for (const [name, descriptor] of originals) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
});

it("a subscription the daemon could not register is dropped from the browser", async () => {
  await assert.rejects(enablePush(api), (error) => error === failure);
  assert.equal(unsubscribe.mock.callCount(), 1);
});

it("a browser the daemon could not forget stays subscribed", async () => {
  await assert.rejects(disablePush(api), (error) => error === failure);
  assert.equal(unsubscribe.mock.callCount(), 0);
});
