/** The desktop's hidden keyboard input in a DOM: what goes out as text, and what as a key with its modifiers. */

import assert from "node:assert/strict";
import { after, before, beforeEach, it } from "node:test";
import { act, createElement, useRef } from "react";
import type { Root } from "react-dom/client";
import { installDom } from "../../testing/dom";

let root: Root;
let useDesktopHiddenInput: typeof import("./DesktopKeyboard").useDesktopHiddenInput;
let sent: unknown[];

const Field = ({ apple }: { apple: boolean }) => {
  const ref = useRef<HTMLInputElement>(null);
  useDesktopHiddenInput(ref, (text) => sent.push(text), (keysym, modifiers) => sent.push([keysym, ...modifiers]), apple);
  return createElement("input", { ref });
};

after(() => {
  act(() => root.unmount());
});

const dom = installDom();
document.body.innerHTML = "<main></main>";

before(async () => {
  const { createRoot } = await import("react-dom/client");
  ({ useDesktopHiddenInput } = await import("./DesktopKeyboard"));
  root = createRoot(document.querySelector("main")!);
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
  type(false, "ф", { altKey: true });
  assert.deepEqual(sent, [[0x66, "alt"], [0x63, "ctrl"], [0x0100_0444, "alt"]]);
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
