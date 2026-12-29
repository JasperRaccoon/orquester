/** Installing or updating an agent CLI: a request the daemon answers without starting anything says so. */

import assert from "node:assert/strict";
import { test } from "node:test";

import type { ApiClient } from "../lib/api-client.ts";
import { useAppStore } from "./app.ts";

const store = () => useAppStore.getState();

test("an install or update that starts nothing raises a notice; one that starts raises none", async () => {
  let started = true;
  const answer = async () => ({ started });
  useAppStore.setState({
    api: { installRegistryEntry: answer, updateRegistryEntry: answer } as unknown as ApiClient,
    notice: null
  });
  const actions = [store().installAgent, store().updateAgent];
  for (const act of actions) {
    await act("codex");
    assert.equal(store().notice, null);
  }
  started = false;
  for (const act of actions) {
    useAppStore.setState({ notice: null });
    await act("codex");
    assert.notEqual(store().notice, null);
  }
});

test("an answer that arrives after a server switch raises no notice on the next server", async () => {
  for (const answer of [async () => ({ started: false }), async () => Promise.reject(new Error("refused"))]) {
    for (const act of [store().installAgent, store().updateAgent]) {
      useAppStore.setState({
        api: { installRegistryEntry: answer, updateRegistryEntry: answer } as unknown as ApiClient,
        activeConnectionId: "previous",
        notice: null
      });
      const asked = act("codex");
      useAppStore.setState({ activeConnectionId: "next" });
      await asked;
      assert.equal(store().notice, null);
    }
  }
});
