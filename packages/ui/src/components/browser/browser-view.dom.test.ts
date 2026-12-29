/** The browser tab in a DOM: which of the user's touches and keys reach the remote page. */

import assert from "node:assert/strict";
import { after, before, it } from "node:test";
import { act, createElement } from "react";
import type { Root } from "react-dom/client";
import type { BrowserClientMessage, BrowserSummary } from "@orquester/api";

import type { ApiClient } from "../../lib/api-client";
import { installDom } from "../../testing/dom";

let root: Root;
let setApi: (api: ApiClient | null) => void;
let BrowserView: typeof import("./BrowserView").BrowserView;

after(async () => {
  await act(async () => root.unmount());
  setApi(null);
});

const dom = installDom({ pretendToBeVisual: true });
document.body.innerHTML = "<main></main>";

before(async () => {
  // The canvas shows the mobile viewport at its own size: a client point is the page's point.
  dom.window.HTMLCanvasElement.prototype.getBoundingClientRect = () => new dom.window.DOMRect(0, 0, 390, 844);
  const { createRoot } = await import("react-dom/client");
  const { useAppStore } = await import("../../store/app");
  setApi = (api) => useAppStore.setState({ api });
  ({ BrowserView } = await import("./BrowserView"));
  root = createRoot(document.querySelector("main")!);
});

const browser: BrowserSummary = {
  id: "b1",
  projectPath: "/ws/acme/app",
  url: "http://localhost:3000/",
  title: "App",
  status: "running",
  viewportMode: "mobile",
  createdAt: "2026-10-20T12:00:00.000Z",
  order: 0
} as BrowserSummary;

/** Shows the tab; what it sends the page is in the array. */
async function openView(): Promise<BrowserClientMessage[]> {
  const sent: BrowserClientMessage[] = [];
  setApi({
    browserChannel: () => ({ open: () => ({ close: () => undefined }), send: (message: BrowserClientMessage) => void sent.push(message) }),
    buildDevtoolsUrl: () => null
  } as unknown as ApiClient);
  await act(async () => root.render(createElement(BrowserView, { browser, active: true })));
  return sent;
}

it("a tap reaches the page, a pinch cancels the first finger's touch and sends nothing more", async () => {
  const sent = await openView();

  const canvas = document.querySelector("canvas")!;
  const finger = (x: number, y: number) => ({ clientX: x, clientY: y });
  const touch = (type: string, ...touches: { clientX: number; clientY: number }[]) =>
    act(async () => void canvas.dispatchEvent(Object.assign(new Event(type, { bubbles: true, cancelable: true }), { touches })));
  const kinds = () => sent.splice(0).map((message) => (message.t === "touch" ? message.kind : message.t));

  await touch("touchstart", finger(10, 20));
  await touch("touchend");
  assert.deepEqual(kinds(), ["start", "end"]);
  assert.equal((document.activeElement as HTMLElement).getAttribute("aria-label"), "Remote browser keyboard input");
  (document.activeElement as HTMLElement).blur();

  // The fingers lift one after the other, and the last one still moves.
  await touch("touchstart", finger(10, 20));
  await touch("touchstart", finger(10, 20), finger(50, 60));
  await touch("touchmove", finger(5, 10), finger(90, 100));
  await touch("touchend", finger(5, 10));
  await touch("touchmove", finger(6, 11));
  await touch("touchend");
  assert.deepEqual(kinds(), ["start", "cancel"]);
  assert.equal(document.activeElement === document.body, true, "the keyboard stays down");

  // The system takes the touch over (a notification shade, a gesture).
  await touch("touchstart", finger(10, 20));
  await touch("touchcancel");
  assert.deepEqual(kinds(), ["start", "cancel"]);
});

it("a character typed with AltGr reaches the page as text where AltGr is reported as Ctrl and Alt", async () => {
  const sent = await openView();
  const press = (target: Element, modifierAltGraph: boolean): boolean => {
    const init = { key: "@", code: "KeyQ", ctrlKey: true, altKey: true, modifierAltGraph, bubbles: true, cancelable: true };
    return target.dispatchEvent(new dom.window.KeyboardEvent("keydown", init));
  };
  const keys = () => sent.splice(0).flatMap((message) => (message.t === "key" ? [[message.kind, message.key, message.modifiers]] : []));

  const canvas = document.querySelector("canvas")!;
  press(canvas, true);
  assert.deepEqual(keys(), [["down", "@", 0], ["char", "@", 0]]);
  press(canvas, false);
  assert.deepEqual(keys(), [["down", "@", 3]], "Ctrl+Alt held as such stay a chord");

  const input = document.querySelector('[aria-label="Remote browser keyboard input"]')!;
  assert.equal(press(input, true), true, "the browser types it into the field");
  assert.deepEqual(keys(), []);
  assert.equal(press(input, false), false);
  assert.deepEqual(keys(), [["down", "@", 3]]);
});
