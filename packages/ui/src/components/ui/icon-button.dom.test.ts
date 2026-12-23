/**
 * `IconButton`'s tooltip and an overlay's exit in a DOM: what a mouse, a finger
 * and the browser's own `title` each get, and that the exit never delays or
 * hides a close from the code (and the focus) that depends on it.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { IconButton } from "./icon-button";
import { Modal } from "./modal";

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Node", "navigator", "KeyboardEvent"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();
let root: Root;
let host: HTMLElement;

before(() => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  mock.timers.runAll();
  mock.timers.reset();
  host.remove();
});

describe("IconButton's tooltip", () => {
  const enter = (button: HTMLElement, pointerType: string) =>
    act(() => {
      // React derives `onPointerEnter` from `pointerover`; jsdom has no PointerEvent.
      const event = new dom.window.MouseEvent("pointerover", { bubbles: true });
      Object.defineProperty(event, "pointerType", { value: pointerType });
      button.dispatchEvent(event);
      mock.timers.tick(1000);
    });
  const show = () => {
    act(() => root.render(createElement(IconButton, { label: "Search files", shortcut: "Ctrl K" })));
    return host.querySelector("button")!;
  };

  it("replaces the browser's own under a mouse, with the shortcut", () => {
    const button = show();
    assert.equal(button.title, "Search files");
    enter(button, "mouse");
    assert.equal(button.hasAttribute("title"), false);
    assert.equal(button.getAttribute("aria-label"), "Search files");
    assert.match(document.body.textContent ?? "", /Search files.*Ctrl K/);
  });

  it("never opens under a finger", () => {
    const button = show();
    enter(button, "touch");
    assert.equal(document.body.textContent, "");
    assert.equal(button.title, "Search files");
  });
});

describe("a modal's exit", () => {
  it("closes at once, gives focus back, and leaves nothing behind", async () => {
    const proto = dom.window.HTMLElement.prototype as unknown as Record<string, unknown>;
    proto.animate = () => ({});
    proto.scrollTo = () => undefined;
    (dom.window as unknown as Record<string, unknown>).matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
    const opener = document.createElement("button");
    document.body.appendChild(opener);
    opener.focus();
    try {
      const render = (open: boolean) =>
        act(() => root.render(createElement(Modal, { open, onClose: () => undefined, children: "Delete it?" })));
      render(true);
      assert.ok(document.querySelector('[role="dialog"]'));
      render(false);
      assert.equal(document.querySelector('[role="dialog"]'), null);
      await Promise.resolve();
      const picture = document.querySelector("[data-leaving]");
      assert.ok(picture?.hasAttribute("inert"), "the closed dialog is still on screen, inert");
      assert.equal(document.querySelector('[role="dialog"]'), null, "but no longer a dialog");
      mock.timers.tick(0);
      assert.equal(document.activeElement, opener);
      mock.timers.runAll();
      assert.equal(document.querySelector("[data-leaving]"), null);
    } finally {
      opener.remove();
      delete proto.animate;
      delete proto.scrollTo;
      delete (dom.window as unknown as Record<string, unknown>).matchMedia;
    }
  });
});
