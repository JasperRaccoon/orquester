/**
 * Settings → Harnesses in a DOM: Retry on a failed row runs the command that failed.
 */

import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import type { RegistryEntry } from "@orquester/api";
import { installDom } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let AgentsSettings: typeof import("./AgentsSettings").AgentsSettings;
let useAppStore: typeof import("../../store/app").useAppStore;

let root: Root | null = null;

installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ AgentsSettings } = await import("./AgentsSettings"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

const button = (label: string) => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);

const click = async (label: string) => {
  const target = button(label);
  assert.ok(target, `"${label}" is shown`);
  await act(async () => target.click());
};

const failed = (id: string, entry: Partial<RegistryEntry>): RegistryEntry => ({
  id,
  kind: "agent",
  name: id,
  bin: [id],
  enabled: true,
  installState: "error",
  installError: "it failed",
  ...entry
});

it("Retry runs the update again for an installed agent, and the installer for one that is not", async () => {
  const calls: string[] = [];
  const state = useAppStore.getState();
  const open = async (agent: RegistryEntry) => {
    useAppStore.setState({
      registry: { ...state.registry, agents: [agent] },
      installAgent: async (id: string) => void calls.push(`install ${id}`),
      updateAgent: async (id: string) => void calls.push(`update ${id}`)
    });
    root ??= createRoot(document.body.appendChild(document.createElement("div")));
    await act(async () => root!.render(createElement(AgentsSettings)));
  };
  await open(failed("custom", { updateCmd: "custom update" }));
  await click("Retry");
  await open(failed("claude", { installCmd: "curl | sh", updateCmd: "claude update" }));
  await click("Retry");
  await open(failed("codex", { enabled: false, installCmd: "npm i", updateCmd: "codex update" }));
  await click("Retry");
  assert.deepEqual(calls, ["update custom", "update claude", "install codex"]);
});
