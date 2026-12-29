/**
 * The price editor in a DOM over a stubbed client: "Set price" for an unpriced model opens with a
 * row for it, a save sends only the changed models and announces the change, and a draft the
 * daemon would reject is not sent.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import type { UsagePricesPatch, UsagePricesResponse } from "@orquester/api";

import type { ApiClient } from "../../lib/api-client";
import { buttonNamed, click, installDom, type } from "../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let UsagePricesDialog: typeof import("./UsagePricesDialog").UsagePricesDialog;
let useAppStore: typeof import("../../store/app").useAppStore;
let onUsagePricesChanged: typeof import("../../lib/usage-prices-events").onUsagePricesChanged;

const dom = installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ UsagePricesDialog } = await import("./UsagePricesDialog"));
  ({ useAppStore } = await import("../../store/app"));
  ({ onUsagePricesChanged } = await import("../../lib/usage-prices-events"));
});

const settle = () => new Promise<void>((resolve) => setImmediate(resolve));

const prices: UsagePricesResponse = {
  currency: "USD",
  unit: "per_million_tokens",
  builtin: [{ model: "claude-sonnet-4-5", rates: { input: 3, output: 15, cacheRead: 0.3 } }],
  overrides: { "gpt-6-astra": { input: 2, output: 8 } },
  aliases: { "my-proxy": "claude-sonnet-4-5" },
  seenModels: [
    { agent: "codex", model: "glm-5", status: "unpriced", pricingKey: null, aliasOf: null, tokens: 11_300_000_000 },
    { agent: "codex", model: "gpt-6-astra", status: "override", pricingKey: null, aliasOf: null, tokens: 5_000 }
  ]
};

describe("UsagePricesDialog", () => {
  let root: Root;
  let initial: ReturnType<typeof useAppStore.getState>;
  let sent: UsagePricesPatch[];
  let closed: number;

  beforeEach(() => {
    initial = useAppStore.getState();
    sent = [];
    closed = 0;
    const api = {
      connection: { id: "c1" },
      getUsagePrices: async () => prices,
      updateUsagePrices: async (patch: UsagePricesPatch) => {
        sent.push(patch);
        return prices;
      }
    } as unknown as ApiClient;
    useAppStore.setState({ api });
    const host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    // A closed Modal gives focus back a tick later: let that run while the DOM exists.
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    document.body.innerHTML = "";
    useAppStore.setState(initial, true);
  });

  const open = async (initialModel?: string) => {
    await act(async () =>
      root.render(createElement(UsagePricesDialog, { open: true, onClose: () => void closed++, initialModel }))
    );
    await act(settle);
  };
  const field = (label: string) => {
    const input = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
    assert.ok(input, `no field "${label}"`);
    return input;
  };

  it("sets a price for the model it was opened for and resets a mapping, sending only those", async () => {
    let announced = 0;
    const stop = onUsagePricesChanged(() => void announced++);
    try {
      await open("glm-5");
      const input = field("Input price for glm-5");
      assert.equal(document.activeElement, input);
      await type(input, "0,6");
      await type(field("Output price for glm-5"), "2.2");
      const resets = [...document.querySelectorAll<HTMLButtonElement>('button[aria-label="Reset to automatic"]')];
      // Saved rows are listed by model id: gpt-6-astra, then my-proxy.
      await act(async () => resets[1]!.click());
      await click(buttonNamed("Save changes"));

      assert.deepEqual(sent, [{ overrides: { "glm-5": { input: 0.6, output: 2.2 } }, aliases: { "my-proxy": null } }]);
      assert.equal(announced, 1);
      assert.equal(closed, 1);
    } finally {
      stop();
    }
  });

  it("an edit survives a reconnect, which replaces the client", async () => {
    await open();
    await type(field("Input price for gpt-6-astra"), "3");
    await act(async () => useAppStore.setState((state) => ({ api: { ...state.api! } as ApiClient })));
    await act(settle);
    assert.equal(field("Input price for gpt-6-astra").value, "3");
  });

  it("asks before Escape or the X drop unsaved edits, and a backdrop click does not close them", async () => {
    const escape = async () =>
      act(async () => {
        document.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      });
    await open();
    await escape();
    assert.equal(closed, 1, "nothing edited: Escape closes at once");

    closed = 0;
    await type(field("Input price for gpt-6-astra"), "3");
    await escape();
    assert.equal(closed, 0);
    assert.match(document.body.textContent ?? "", /Discard unsaved price changes\?/);
    await click(buttonNamed("Cancel"));
    assert.doesNotMatch(document.body.textContent ?? "", /Discard unsaved price changes\?/);
    assert.equal(field("Input price for gpt-6-astra").value, "3", "the edit is still there");

    const backdrop = document.querySelector('[role="dialog"]')!.parentElement!;
    await act(async () => {
      backdrop.dispatchEvent(new dom.window.MouseEvent("mousedown", { bubbles: true }));
    });
    assert.equal(closed, 0);

    await click(buttonNamed("Close"));
    await click(buttonNamed("Discard"));
    assert.equal(closed, 1);
  });

  it("does not send a row the daemon would reject, and says what it needs", async () => {
    await open();
    await click(buttonNamed("Add a model"));
    await type(field("Model ID"), "kimi-k3");
    await type(field("Input price for kimi-k3"), "1");
    await click(buttonNamed("Save changes"));

    assert.deepEqual(sent, []);
    assert.equal(closed, 0);
    assert.ok(document.querySelector('[role="alert"]'));
  });
});
