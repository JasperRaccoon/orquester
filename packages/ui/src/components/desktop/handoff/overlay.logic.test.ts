import assert from "node:assert/strict";
import { describe, it } from "node:test";

import type { DesktopActionEntry } from "@orquester/api";

import { displayToViewport, viewTransform } from "../desktop-viewport.logic.ts";
import { clientToBox, desktopOverlayMark, type MapDisplayPoint } from "./overlay.logic.ts";

const display = { width: 1920, height: 1080 };

describe("display → view mapping", () => {
  it("places the stream's on-screen point where the zoomed view shows it, and nothing zoomed out of view", () => {
    // The overlay covers the untransformed viewport; the stage under it is zoomed 2×, panned 400 px left.
    const viewport = { left: 100, top: 50, width: 960, height: 540 };
    const geo = { ...viewport, visibleHeight: 540, display, devicePixelRatio: 1, sharp: false };
    const zoomed = viewTransform(geo, { zoom: 2, x: -400, y: 0 });
    // The stream measures its surface's client rect, which the stage's transform already moved.
    const onScreen = (p: { x: number; y: number }) => {
      const at = displayToViewport(geo, zoomed, p);
      return { x: viewport.left + at.x, y: viewport.top + at.y };
    };
    assert.deepEqual(clientToBox(onScreen({ x: 960, y: 270 }), viewport), displayToViewport(geo, zoomed, { x: 960, y: 270 }));
    assert.equal(clientToBox(onScreen({ x: 100, y: 270 }), viewport), null);
  });
});

describe("overlay marks", () => {
  const identity: MapDisplayPoint = (x, y) => ({ x, y });
  const nowhere: MapDisplayPoint = () => null;
  const entry = (overrides: Partial<DesktopActionEntry>): DesktopActionEntry => ({
    id: "a1",
    at: "2026-11-10T10:00:00.000Z",
    actor: { kind: "chat", threadId: "t1", label: "Claude" },
    kind: "click",
    summary: "Clicked at 412, 300",
    point: { x: 412, y: 300 },
    ok: true,
    ...overrides
  });

  it("tells a right click and a double click apart, at the mapped point", () => {
    const right = desktopOverlayMark(entry({ button: "right" }), identity);
    assert.equal(right?.kind, "click");
    assert.equal(right?.kind === "click" && right.button, "right");
    const double = desktopOverlayMark(entry({ count: 2 }), identity);
    assert.equal(double?.kind === "click" && double.count, 2);
  });

  it("draws a drag between both points, and falls back to the summary when a point cannot be placed", () => {
    const drag = desktopOverlayMark(entry({ kind: "drag", to: { x: 800, y: 600 } }), identity);
    assert.deepEqual(drag?.kind === "drag" && [drag.from, drag.to], [{ x: 412, y: 300 }, { x: 800, y: 600 }]);
    assert.deepEqual(desktopOverlayMark(entry({}), nowhere), { kind: "label", id: "a1", label: "Clicked at 412, 300", failed: false });
  });

  it("bounds typed text, formats key combos, and draws nothing for reads", () => {
    const typed = desktopOverlayMark(entry({ kind: "type", point: undefined, text: "y".repeat(60) + "z" }), identity);
    assert.ok(typed?.kind === "text" && typed.text.length <= 60 && typed.at === null);
    const key = desktopOverlayMark(entry({ kind: "key", point: undefined, keys: "ctrl+shift+t" }), identity);
    assert.equal(key?.kind === "key" && key.label, "Ctrl+Shift+T");
    for (const kind of ["screenshot", "wait", "clipboard_get", "clipboard_set"] as const) {
      assert.equal(desktopOverlayMark(entry({ kind }), identity), null);
    }
  });
});
