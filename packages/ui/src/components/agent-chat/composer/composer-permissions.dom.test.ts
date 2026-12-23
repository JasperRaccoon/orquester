/**
 * The access level in a composer too narrow for both its chip and plan mode's:
 * it stays reachable, by the "+" menu and by the permission shortcut.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { findComposerShortcutTarget } from "./composer-shortcuts";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ComposerFooterControls: typeof import("./ComposerFooterControls").ComposerFooterControls;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "KeyboardEvent", "MouseEvent", "Event", "localStorage", "getComputedStyle", "requestAnimationFrame", "cancelAnimationFrame", "ResizeObserver"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

class InertObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  const window = dom.window as unknown as Record<string, unknown>;
  window.matchMedia = () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} });
  window.ResizeObserver = InertObserver;
  // jsdom has no layout: everything is as wide as a small phone's composer.
  Object.defineProperty(dom.window.HTMLElement.prototype, "clientWidth", { value: 280 });
  Object.defineProperty(dom.window.HTMLElement.prototype, "getClientRects", { value: () => [{}] });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { value: window[name], configurable: true, writable: true });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ ComposerFooterControls } = await import("./ComposerFooterControls"));
});

let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

it("a narrow composer in plan mode offers the access level through the permission shortcut's menu", async () => {
  const noop = (): void => {};
  const modes: unknown[] = [];
  const requested = { current: null as import("./composer-shortcuts").ComposerShortcutCommand | null };
  const row = document.createElement("div");
  document.body.replaceChildren(row);
  root = createRoot(row);
  await act(async () =>
    root!.render(
      createElement(ComposerFooterControls, {
        reverting: false,
        attachmentsFull: false,
        onPickFiles: noop,
        rewindTargets: [],
        isTurnActive: false,
        hasPendingRequest: false,
        isSending: false,
        onRewind: noop,
        returnFocusTo: () => null,
        provider: null,
        modelSelection: null,
        onModelSelectionChange: noop,
        runtimeMode: "approval-required",
        showPlanModeToggle: true,
        interactionMode: "plan",
        onPlanModeChange: noop,
        accountLabel: null,
        resumeCompactionTokens: null,
        keepFullHistory: false,
        onToggleFullHistory: noop,
        actions: {
          setMode: async (mode: unknown) => void modes.push(mode),
          setProfile: async () => undefined,
          setAccount: async () => undefined
        } as never,
        onNotice: noop,
        scheduleBlocked: null,
        requested
      })
    )
  );

  const press = async (find: (label: string) => boolean, what: string): Promise<void> => {
    const control = Array.from(document.querySelectorAll<HTMLElement>("button")).find((button) =>
      find(button.getAttribute("aria-label") ?? button.textContent ?? "")
    );
    assert.ok(control, what);
    await act(async () => control.click());
  };
  await press((label) => label === "Add files and options", "the + button");
  await press((label) => label.startsWith("Permissions"), "its row for the access level");
  await press((label) => label.startsWith("Full access"), "the level to pick");
  assert.deepEqual(modes, [{ runtimeMode: "full-access" }]);

  // The composer's shortcut names the control, then presses the one that advertises it.
  requested.current = "mode";
  const target = findComposerShortcutTarget(row, "mode");
  assert.ok(target, "the shortcut finds a control");
  await act(async () => target.click());
  await press((label) => label.startsWith("Accept edits"), "the shortcut opens on the levels");
  assert.deepEqual(modes.at(-1), { runtimeMode: "auto-accept-edits" });
});
