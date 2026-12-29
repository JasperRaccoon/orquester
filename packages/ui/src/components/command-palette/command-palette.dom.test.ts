/** The palette in a DOM: whose keys are the list's while an input method composes a word. */

import assert from "node:assert/strict";
import { after, before, it } from "node:test";
import { act, createElement } from "react";
import type { Root } from "react-dom/client";

import type { ApiClient } from "../../lib/api-client";
import type { ProjectSummary, WorkspaceSummary } from "@orquester/api";
import { installDom } from "../../testing/dom";

let root: Root;
let palette: typeof import("./CommandPalette");

const project = (name: string) => ({ name, path: `/ws/acme/${name}`, workspace: "acme", isArchived: false }) as unknown as ProjectSummary;

after(async () => {
  await act(async () => root.unmount());
});

const dom = installDom({ pretendToBeVisual: true });
document.body.innerHTML = "<main></main>";

before(async () => {
  dom.window.Element.prototype.scrollIntoView = () => undefined;
  const { createRoot } = await import("react-dom/client");
  const { OrquesterProvider } = await import("../../context/orquester-context");
  const { useAppStore } = await import("../../store/app");
  palette = await import("./CommandPalette");
  useAppStore.setState({ connectionStatus: "connected", workspaces: [{ name: "acme", isArchived: false } as unknown as WorkspaceSummary] });
  const api = { listProjects: async () => [project("alpha"), project("beta")] } as unknown as ApiClient;
  root = createRoot(document.querySelector("main")!);
  await act(async () =>
    root.render(createElement(OrquesterProvider, { runtime: "web", api, useTitlebar: false, children: createElement(palette.CommandPalette) }))
  );
});

it("the keys that pick and confirm an IME candidate neither move the highlight nor open a row", async () => {
  await act(async () => void palette.openCommandPalette());
  const input = document.querySelector<HTMLInputElement>('[role="combobox"]')!;
  const press = (key: string, isComposing: boolean, keyCode = 0) =>
    act(async () => void input.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key, isComposing, keyCode, bubbles: true, cancelable: true })));
  const first = input.getAttribute("aria-activedescendant");
  assert.ok(first);

  await press("ArrowDown", true);
  assert.equal(input.getAttribute("aria-activedescendant"), first);
  await press("Enter", true);
  await press("Escape", true);
  // Safari ends the composition before the key that ended it, and marks that key by its code alone.
  await press("Enter", false, 229);
  await press("Escape", false, 229);
  assert.equal(palette.isCommandPaletteOpen(), true);

  await press("ArrowDown", false);
  assert.notEqual(input.getAttribute("aria-activedescendant"), first);
  await press("Escape", false);
  assert.equal(palette.isCommandPaletteOpen(), false);
});
