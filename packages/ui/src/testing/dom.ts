/** The jsdom page of a DOM test, and what a user does to it. Imports no react-dom: it reads the page while it loads. */

import assert from "node:assert/strict";
import { after } from "node:test";
import { JSDOM, type ConstructorOptions } from "jsdom";
import { act } from "react";

/** What a page puts on the global object, as far as its window has it. */
const PAGE_GLOBALS = [
  "window", "document", "navigator", "localStorage", "sessionStorage", "Window", "Node", "Element", "Text", "Range",
  "DocumentFragment", "ShadowRoot", "HTMLElement", "HTMLInputElement", "HTMLTextAreaElement", "HTMLSelectElement",
  "HTMLCanvasElement", "SVGElement", "customElements", "DOMParser", "XMLSerializer", "MutationObserver",
  "Event", "CustomEvent", "FocusEvent", "InputEvent", "CompositionEvent", "KeyboardEvent", "MouseEvent",
  "getComputedStyle", "requestAnimationFrame", "cancelAnimationFrame"
];

/**
 * Makes a page the global one until the test file, or the test that calls it, ends; `extras` are what
 * the test adds to its window and globals. Outside a test call it at module level, and `await import`
 * in a `before` whatever must load with the page there. An `after` that still needs the page is
 * registered above the call.
 */
export function installDom(options: ConstructorOptions = {}, extras: Record<string, unknown> = {}): JSDOM {
  const dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", ...options });
  const window = Object.assign(dom.window as unknown as Record<string, unknown>, extras);
  const saved = new Map<string, PropertyDescriptor | undefined>();
  const define = (name: string, value: unknown): void => {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  };
  for (const name of new Set([...PAGE_GLOBALS, ...Object.keys(extras)])) {
    if (!(name in window)) continue;
    // Called bare, these need their window.
    const bound = name === "getComputedStyle" || name.endsWith("AnimationFrame");
    define(name, bound ? (window[name] as () => unknown).bind(dom.window) : window[name]);
  }
  define("IS_REACT_ACT_ENVIRONMENT", true);
  after(() => {
    for (const [name, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
    dom.window.close();
  });
  return dom;
}

/** jsdom has no media queries: `matches` answers each one, by default none holds. */
export function matchMediaStub(matches = (_query: string): boolean => false) {
  const noop = (): void => {};
  return (media: string) => ({
    matches: matches(media),
    media,
    addEventListener: noop,
    removeEventListener: noop,
    addListener: noop,
    removeListener: noop
  });
}

/** What a browser's layout has and jsdom lacks, inert. */
export function layoutStubs() {
  class InertObserver {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  }
  return {
    matchMedia: matchMediaStub(),
    ResizeObserver: InertObserver,
    IntersectionObserver: InertObserver,
    CSS: { escape: (value: string) => value.replace(/["\\]/g, "\\$&") }
  };
}

export function q<T extends Element>(selector: string): T {
  const element = document.querySelector<T>(selector);
  assert.ok(element, selector);
  return element;
}

export function key(target: Element, init: KeyboardEventInit): KeyboardEvent {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  act(() => void target.dispatchEvent(event));
  return event;
}

export function typeInto(input: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  act(() => {
    // React watches the element's own `value`: set through it, the event would tell of no change.
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

/** The button whose text or label is `name`. */
export function buttonNamed(name: string, within: ParentNode = document): HTMLButtonElement | undefined {
  return [...within.querySelectorAll("button")].find((b) => b.textContent?.trim() === name || b.getAttribute("aria-label") === name);
}

/** Lets the promises under way answer, and what they cause render. */
export async function settle(): Promise<void> {
  for (let round = 0; round < 5; round += 1) {
    await act(async () => {
      for (let i = 0; i < 10; i += 1) await Promise.resolve();
    });
  }
}

export async function click(element: Element | null | undefined): Promise<void> {
  assert.ok(element, "the element to click is there");
  act(() => void element.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true })));
  await settle();
}

/** `typeInto`, and what it leads to. */
export async function type(input: HTMLInputElement | HTMLTextAreaElement | null | undefined, value: string): Promise<void> {
  assert.ok(input, "the field to type into is there");
  typeInto(input, value);
  await settle();
}

export function select(start: Node, startOffset: number, end: Node, endOffset: number): Selection {
  const range = document.createRange();
  range.setStart(start, startOffset);
  range.setEnd(end, endOffset);
  const selection = window.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  return selection;
}
