/**
 * What a whiteboard does with edits it could not save, over a stand-in for Excalidraw (the real
 * editor needs a canvas): the scene's text is its background colour.
 */

import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { after, afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement, type ReactNode } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { WhiteboardConflictError } from "../../lib/whiteboard";
import type { WhiteboardSync } from "./ExcalidrawBoard";

interface EditorProps {
  onChange: (elements: unknown[], appState: { viewBackgroundColor: string }, files: object) => void;
  renderTopRightUI: () => ReactNode;
}
const stand = globalThis as { excalidrawProps?: EditorProps };

const STUB = `data:text/javascript,${encodeURIComponent(`
  export const Excalidraw = (props) => { globalThis.excalidrawProps = props; return props.renderTopRightUI(); };
  export const hashElementsVersion = () => 0;
  export const loadFromBlob = async () => ({ elements: [], appState: {}, files: {} });
  export const serializeAsJSON = (elements, appState) => appState.viewBackgroundColor;
`)}`;

// Loaded once the DOM globals exist and Excalidraw is replaced.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ExcalidrawBoard: typeof import("./ExcalidrawBoard").default;

let dom: JSDOM;
let hooks: ReturnType<typeof registerHooks>;
const globals = ["window", "document", "HTMLElement", "Node", "navigator"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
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
  hooks = registerHooks({
    resolve(specifier, context, next) {
      if (specifier === "@excalidraw/excalidraw") return { url: STUB, shortCircuit: true };
      if (specifier === "@excalidraw/excalidraw/index.css") return { url: "data:text/javascript,", shortCircuit: true };
      return next(specifier, context);
    }
  });
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ default: ExcalidrawBoard } = await import("./ExcalidrawBoard"));
});

after(() => {
  hooks.deregister();
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
  delete stand.excalidrawProps;
});

describe("a whiteboard's unsaved edits", () => {
  let root: Root;
  let open: boolean;
  let sync: { current: WhiteboardSync };
  /** `text:force` per save. */
  let saves: string[];
  let failure: Error | null;
  let lost: string[];

  beforeEach(async () => {
    mock.timers.enable({ apis: ["setTimeout"] });
    sync = { current: { text: "white", dirty: false } };
    saves = [];
    failure = null;
    lost = [];
    const host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
    open = true;
    await act(async () =>
      root.render(
        createElement(ExcalidrawBoard, {
          initialText: "white",
          name: "board",
          theme: "light",
          active: true,
          sync,
          onSave: async (text, force) => {
            saves.push(`${text}:${force}`);
            if (failure) throw failure;
          },
          onReload: () => undefined,
          onLostEdits: (message) => lost.push(message)
        })
      )
    );
    await paint("white");
  });

  afterEach(async () => {
    await close();
    document.body.innerHTML = "";
    mock.timers.reset();
  });

  const close = async () => {
    if (open) await act(async () => root.unmount());
    open = false;
  };
  /** Change the background and let the save's debounce pass. */
  const paint = (colour: string) =>
    act(async () => {
      stand.excalidrawProps!.onChange([], { viewBackgroundColor: colour }, {});
      mock.timers.runAll();
    });
  const click = (name: string) =>
    act(async () => [...document.querySelectorAll("button")].find((b) => b.textContent === name)!.click());
  const shown = () => document.body.textContent;

  it("closing in the conflict state says the edits were lost", async () => {
    failure = new WhiteboardConflictError();
    await paint("red");
    await paint("blue");
    assert.match(shown()!, /File changed elsewhere/);
    await close();
    assert.deepEqual(saves, ["red:false"]);
    assert.deepEqual(lost, [failure.message]);
  });

  it("undoing a change whose save failed clears the failure", async () => {
    failure = new Error("offline");
    await paint("red");
    assert.match(shown()!, /Not saved/);
    await paint("white");
    assert.equal(shown(), "");
    await close();
    assert.deepEqual(lost, []);
  });

  it("Overwrite writes the board even when it is back at the text last saved, and can be tried again", async () => {
    failure = new WhiteboardConflictError();
    await paint("red");
    await paint("white");
    failure = new Error("offline");
    await click("Overwrite");
    failure = null;
    await click("Not saved. Try again");
    assert.deepEqual(saves, ["red:false", "white:true", "white:true"]);
    assert.equal(shown(), "");
  });
});
