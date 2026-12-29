/**
 * `updateAppConfig` shows a change at once and rejects when it is not saved: the setting then
 * goes back to its saved value, and a newer change to it is left alone.
 */

import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import type { AppConfigAdapter } from "../lib/app-config.ts";
import type { ApiClient } from "../lib/api-client.ts";
import { useAppStore } from "./app.ts";

/** The saves on their way, oldest first. */
let saves: Array<{ done: () => void; fail: () => void }>;

const adapter: AppConfigAdapter = {
  load: async () => ({}),
  save: () => new Promise((resolve, reject) => saves.push({ done: resolve, fail: () => reject(new Error("offline")) }))
};
const config = () => useAppStore.getState().appConfig;
const update = (patch: Parameters<ReturnType<typeof useAppStore.getState>["updateAppConfig"]>[0]) =>
  useAppStore.getState().updateAppConfig(patch);

beforeEach(async () => {
  saves = [];
  useAppStore.setState({ connect: async () => undefined });
  await useAppStore.getState().initConnections({
    localConnection: { id: "local", name: "Local", kind: "local", endpoint: "http://localhost", status: "disconnected" },
    localTransporter: { kind: "stub" } as never,
    appConfigAdapter: adapter,
    defaultUseTitlebar: false
  });
});

test("a failed save puts back only the settings it changed", async () => {
  const failing = update({ confirmCloseSession: false });
  const other = update({ desktopNotifications: false });
  saves[1]!.done();
  await other;
  saves[0]!.fail();
  await assert.rejects(failing);
  assert.equal(config().confirmCloseSession, true);
  assert.equal(config().desktopNotifications, false);
});

test("a failed save leaves a newer change to the same setting, which falls back to the saved value", async () => {
  const first = update({ confirmCloseSession: false });
  const second = update({ confirmCloseSession: true });
  const third = update({ confirmCloseSession: false });
  saves[0]!.fail();
  saves[1]!.fail();
  await assert.rejects(first);
  await assert.rejects(second);
  assert.equal(config().confirmCloseSession, false, "the newest change is still on its way");
  saves[2]!.fail();
  await assert.rejects(third);
  assert.equal(config().confirmCloseSession, true);
});

test("an older save that succeeds after the newest failed is what the setting shows", async () => {
  const older = update({ desktopNotifications: false, confirmCloseSession: false });
  const newest = update({ confirmCloseSession: true });
  saves[1]!.fail();
  await assert.rejects(newest);
  assert.equal(config().confirmCloseSession, true, "the value from before both");
  saves[0]!.done();
  await older;
  assert.equal(config().confirmCloseSession, false);
  const next = update({ confirmCloseSession: true });
  saves[2]!.fail();
  await assert.rejects(next);
  assert.equal(config().confirmCloseSession, false);
});

test("a failed agent-settings save leaves a newer one, which holds its change too", async () => {
  const api = { updateAppConfig: () => adapter.save({} as never) } as unknown as ApiClient;
  useAppStore.setState({ api });
  const agents = () => config().agents;
  const save = useAppStore.getState().updateAgentPrefs;
  const before = agents();
  const first = save({ ...agents(), claudeTimeoutMinutes: 45 });
  const second = save({ ...agents(), autoResumeLimitedChats: false });
  const both = agents();
  saves[0]!.fail();
  await first;
  assert.equal(agents(), both);
  saves[1]!.fail();
  await assert.rejects(second);
  assert.equal(agents(), before, "neither was taken");
});

test("an older agent-settings save that succeeds after the newest failed is what the settings show", async () => {
  const api = { updateAppConfig: () => adapter.save({} as never) } as unknown as ApiClient;
  useAppStore.setState({ api });
  const agents = () => config().agents;
  const save = useAppStore.getState().updateAgentPrefs;
  const saved = [45, 50, 55].map((claudeTimeoutMinutes) => ({ ...agents(), claudeTimeoutMinutes }));
  const first = save(saved[0]!);
  const second = save(saved[1]!);
  const newest = save(saved[2]!);
  saves[2]!.fail();
  await assert.rejects(newest);
  saves[1]!.done();
  await second;
  assert.equal(agents(), saved[1]);
  saves[0]!.done();
  await first;
  assert.equal(agents(), saved[1], "the newer of the two that were taken");
});
