/**
 * Settings → Agent chat → Autocompact in a DOM: a typed limit is saved for its own model, also when
 * Settings closes under the field, and an empty field gives the model back to its CLI.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import type { AgentPrefs } from "@orquester/config";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let AutoCompactSettings: typeof import("./AutoCompactSettings").AutoCompactSettings;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let useAppStore: typeof import("../../store/app").useAppStore;
let providersStore: typeof import("../../lib/agent-chat/providers").providersStore;

let dom: JSDOM;
let root: Root | null = null;
const globals = ["window", "document", "HTMLElement", "HTMLInputElement", "Element", "Node", "navigator", "KeyboardEvent", "Event", "FocusEvent"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ AutoCompactSettings } = await import("./AutoCompactSettings"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ useAppStore } = await import("../../store/app"));
  ({ providersStore } = await import("../../lib/agent-chat/providers"));
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

const PROVIDERS = [
  { id: "claude", models: [{ slug: "opus", name: "Opus", autoCompact: { key: "opus-id", maxTokens: 1_000_000 } }] },
  { id: "codex", models: [{ slug: "gpt", name: "GPT", autoCompact: { key: "gpt", maxTokens: 828_400, defaultTokens: 258_400 } }] }
];

/** The section on a server with `limits`; answers what each save sent. */
async function open(limits: AgentPrefs["autoCompactLimits"]): Promise<AgentPrefs["autoCompactLimits"][]> {
  const sent: AgentPrefs["autoCompactLimits"][] = [];
  const state = useAppStore.getState();
  useAppStore.setState({
    api: { updateAppConfig: async (patch: { agents: AgentPrefs }) => void sent.push(patch.agents.autoCompactLimits) },
    appConfig: { ...state.appConfig, agents: { ...state.appConfig.agents, autoCompactLimits: limits } }
  } as never);
  providersStore.setState({ loadedAt: null });
  const api = { agentChat: { providers: async () => ({ hostInstanceId: "h", providers: PROVIDERS }) } };
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
  await act(async () =>
    root!.render(
      createElement(OrquesterProvider, { runtime: "web", api: api as never, useTitlebar: false, children: createElement(AutoCompactSettings) })
    )
  );
  await act(async () => undefined);
  return sent;
}

const field = (model: string) => document.querySelector<HTMLInputElement>(`input[aria-label^="Autocompact limit for ${model},"]`)!;

async function type(input: HTMLInputElement, text: string): Promise<void> {
  const setter = Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

const enter = (input: HTMLInputElement) =>
  act(async () => void input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })));

it("saves a typed limit for its own model, held to what the model takes, beside the others", async () => {
  const sent = await open({ claude: { "opus-id": 800_000 } });
  assert.equal(field("Opus").value, "800");
  await type(field("GPT"), "1000");
  assert.deepEqual(sent, [], "nothing is saved while typing");
  await enter(field("GPT"));
  assert.deepEqual(sent, [{ claude: { "opus-id": 800_000 }, codex: { gpt: 828_400 } }]);
  assert.equal(field("GPT").value, "828.4");
});

it("an emptied field gives the model back to its CLI; text that is no number changes nothing", async () => {
  const sent = await open({ claude: { "opus-id": 800_000 } });
  await type(field("Opus"), "a lot");
  await enter(field("Opus"));
  assert.equal(field("Opus").value, "800");
  assert.deepEqual(sent, []);
  await type(field("Opus"), "");
  await enter(field("Opus"));
  assert.deepEqual(sent, [{}]);
});

it("keeps an edit when Settings closes under the field", async () => {
  const sent = await open({});
  await type(field("Opus"), "700");
  await act(async () => root!.unmount());
  root = null;
  assert.deepEqual(sent, [{ claude: { "opus-id": 700_000 } }]);
});
