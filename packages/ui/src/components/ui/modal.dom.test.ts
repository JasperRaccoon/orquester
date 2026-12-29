/**
 * A `Modal`'s Escape in a DOM: it closes the modal only while the modal is the
 * newest open layer. A menu opened inside it, or a non-modal editor drawn over
 * it (the agent-config editor over Settings), owns that Escape — even when it
 * lets go of its layer while handling the same key. And where it mounts: the
 * provided portal container (the embeddable chat's shadow root), else the body.
 */

import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it, mock } from "node:test";
import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";

import { isAnyLayerOpen, openTrackedLayer } from "../../lib/open-layers";
import { PortalContainerProvider } from "../../lib/portal-container";
import { Modal } from "./modal";
import { installDom } from "../../testing/dom";

installDom();

describe("Modal's Escape", () => {
  let root: Root;
  let host: HTMLElement;
  let closes: number;

  beforeEach(() => {
    // The modal hands focus back on a timer after it closes: run it here, not after the DOM is gone.
    mock.timers.enable({ apis: ["setTimeout"] });
    closes = 0;
    host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
    act(() => {
      const onClose = () => {
        closes += 1;
      };
      root.render(createElement(Modal, { open: true, onClose, children: createElement("button", null, "in") }));
    });
  });

  afterEach(() => {
    act(() => root.unmount());
    mock.timers.runAll();
    mock.timers.reset();
    host.remove();
    assert.equal(isAnyLayerOpen(), false, "the modal left its layer open");
  });

  const pressEscape = (target: EventTarget = document.body) =>
    act(() => {
      target.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });

  it("closes the modal while it is the newest layer", () => {
    pressEscape();
    assert.equal(closes, 1);
  });

  it("leaves the Escape that dismisses an input-method candidate to the input method", () => {
    for (const composing of [{ isComposing: true }, { keyCode: 229 }]) {
      act(() => void document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, ...composing })));
    }
    assert.equal(closes, 0);
  });

  it("leaves the Escape to a newer layer drawn over it", () => {
    const editor = openTrackedLayer();
    pressEscape();
    assert.equal(closes, 0, "the editor over Settings owns this Escape");
    editor.release();
    pressEscape();
    assert.equal(closes, 1, "with the editor gone the modal is the newest again");
  });

  it("stays open when the newer layer lets go of its layer on the same key", () => {
    // A menu inside the modal: its own handler runs before the modal's
    // bubbling listener and releases the menu's layer there and then.
    const menu = openTrackedLayer();
    const item = document.createElement("button");
    document.body.appendChild(item);
    item.addEventListener("keydown", () => menu.release());
    pressEscape(item);
    item.remove();
    assert.equal(closes, 0);
  });

  it("stays open when the same key opens a layer over it", () => {
    let confirm: { release: () => void } | null = null;
    const item = document.createElement("button");
    document.body.appendChild(item);
    item.addEventListener("keydown", () => {
      confirm = openTrackedLayer();
    });
    pressEscape(item);
    item.remove();
    confirm!.release();
    assert.equal(closes, 0);
  });
});

describe("Modal's portal", () => {
  it("mounts into the provided portal container rather than the body", () => {
    // The modal hands focus back on a timer after it closes: run it here, not after the DOM is gone.
    mock.timers.enable({ apis: ["setTimeout"] });
    const host = document.createElement("div");
    const container = document.createElement("div");
    document.body.append(host, container);
    const root = createRoot(host);
    act(() => {
      root.render(
        createElement(PortalContainerProvider, {
          container,
          children: createElement(Modal, { open: true, onClose: () => undefined, children: "in" })
        })
      );
    });
    const dialog = document.querySelector('[role="dialog"]');
    assert.ok(dialog !== null && container.contains(dialog), "the dialog is in the container");
    act(() => root.unmount());
    mock.timers.runAll();
    mock.timers.reset();
    host.remove();
    container.remove();
  });
});
