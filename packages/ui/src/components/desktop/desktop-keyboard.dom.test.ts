/** The desktop's hidden keyboard input in a DOM: what goes out as text, and what as a key with its modifiers. */

import assert from "node:assert/strict";
import { after, before, beforeEach, it } from "node:test";
import { act, createElement, useRef } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();
let dom: JSDOM;
let root: Root;
let useDesktopHiddenInput: typeof import("./DesktopKeyboard").useDesktopHiddenInput;
let sent: unknown[];

const Field = ({ apple }: { apple: boolean }) => {
  const ref = useRef<HTMLInputElement>(null);
  useDesktopHiddenInput(ref, (text) => sent.push(text), (keysym, modifiers) => sent.push([keysym, ...modifiers]), apple);
  return createElement("input", { ref });
};

before(async () => {
  dom = new JSDOM("<!doctype html><body><main></main></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { value: (dom.window as unknown as Record<string, unknown>)[name], configurable: true, writable: true });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  const { createRoot } = await import("react-dom/client");
  ({ useDesktopHiddenInput } = await import("./DesktopKeyboard"));
  root = createRoot(document.querySelector("main")!);
});

after(() => {
  act(() => root.unmount());
  for (const [name, descriptor] of saved) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

beforeEach(() => {
  sent = [];
});

/** Type one character as a browser does: a keydown, and its input event unless the page took the key. */
function type(apple: boolean, key: string, init: KeyboardEventInit = {}): void {
  act(() => root.render(createElement(Field, { apple })));
  const input = document.querySelector("input")!;
  if (!input.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }))) return;
  input.value += key;
  input.dispatchEvent(new dom.window.InputEvent("input", { data: key, bubbles: true }));
}

it("a character composed with Option or AltGr is typed as text", () => {
  type(true, "@", { altKey: true });
  type(true, "€", { altKey: true });
  type(false, "€", { altKey: true, ctrlKey: true, modifierAltGraph: true });
  assert.deepEqual(sent, ["@", "€", "€"]);
});

it("a chord goes out as its key with the modifiers", () => {
  type(false, "f", { altKey: true });
  type(true, "c", { ctrlKey: true });
  assert.deepEqual(sent, [[0x66, "alt"], [0x63, "ctrl"]]);
});

it("composed text is forwarded once, when the composition ends", () => {
  type(false, "a");
  const input = document.querySelector("input")!;
  input.dispatchEvent(new dom.window.CompositionEvent("compositionstart"));
  input.value = "にほ";
  input.dispatchEvent(new dom.window.InputEvent("input", { isComposing: true }));
  input.dispatchEvent(new dom.window.CompositionEvent("compositionend", { data: "日本" }));
  assert.equal(input.value, "");
  assert.deepEqual(sent, ["a", "日本"]);
});
