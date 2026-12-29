/** The full-screen editor, mounted: which Escape closes it. */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { installDom, key } from "../../../testing/dom";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let FullScreenEditor: typeof import("./FullScreenEditor").FullScreenEditor;

let root: Root;

installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ FullScreenEditor } = await import("./FullScreenEditor"));
});

beforeEach(() => {
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
});

afterEach(() => {
  act(() => root.unmount());
});

describe("Escape in the full-screen editor", () => {
  let closed: number;
  const field = (): HTMLTextAreaElement => document.querySelector("textarea")!;
  const escape = (): KeyboardEvent => key(field(), { key: "Escape" });

  beforeEach(() => {
    closed = 0;
    // Like the template editor, the field keeps its keys to itself.
    const editor = createElement("textarea", { onKeyDown: (event: React.KeyboardEvent) => event.stopPropagation() });
    act(() => root.render(createElement(FullScreenEditor, { open: true, onClose: () => (closed += 1), title: "Prompt", children: () => editor })));
  });

  it("closes it while the editor has the focus", () => {
    escape();
    assert.equal(closed, 1);
  });

  it("is the editor's own when the editor takes it", () => {
    field().addEventListener("keydown", (event) => event.preventDefault());
    escape();
    assert.equal(closed, 0);
  });
});
