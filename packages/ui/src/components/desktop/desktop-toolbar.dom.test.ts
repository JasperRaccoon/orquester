/** The desktop's toolbar in a DOM: the window pills under a finger, and the clipboard panel. */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, it, mock } from "node:test";
import { act, createElement } from "react";
import type { Root } from "react-dom/client";
import type { DesktopSummary, DesktopWindow, DesktopWindowAction } from "@orquester/api";

import type { DesktopToolbarProps } from "./DesktopToolbar";
import { installDom } from "../../testing/dom";

let createRoot: typeof import("react-dom/client").createRoot;
let DesktopToolbar: typeof import("./DesktopToolbar").DesktopToolbar;
let root: Root;

const dom = installDom({ url: "http://192.168.1.20/", pretendToBeVisual: true });

before(async () => {
  ({ createRoot } = await import("react-dom/client"));
  ({ DesktopToolbar } = await import("./DesktopToolbar"));
});

beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout"] });
  const host = document.createElement("div");
  document.body.replaceChildren(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  mock.timers.reset();
});

const nothing = () => undefined;

async function render(patch: Partial<DesktopToolbarProps>): Promise<void> {
  const props = {
    desktop: { id: "d1", title: "Desktop", status: "running", apps: [], activeWindowId: null, windows: [{ id: "w1", title: "Editor" }] } as unknown as DesktopSummary,
    narrow: false,
    touch: false,
    panAvailable: false,
    prefs: { view: "fit", fixedMode: "scale", muted: false, volume: 1 },
    onPrefs: nothing,
    video: null,
    audio: {},
    connected: true,
    remoteClipboard: null,
    keyboardOpen: false,
    onToggleKeyboard: nothing,
    fullscreen: false,
    onToggleFullscreen: null,
    fullscreenLocksKeys: false,
    onSendClipboard: nothing,
    onWindowAction: nothing,
    onLaunchApp: nothing,
    onOpenApps: nothing,
    onOpenInfo: nothing,
    onRestart: nothing,
    onStop: nothing,
    onCloseTab: nothing,
    ...patch
  } as unknown as DesktopToolbarProps;
  await act(async () => root.render(createElement(DesktopToolbar, props)));
}

const buttonWith = (text: string): HTMLButtonElement => {
  const found = [...document.querySelectorAll("button")].find((button) => (button.textContent ?? "").includes(text));
  assert.ok(found, `a button saying ${text}`);
  return found;
};

it("a tap activates a window after a long press on it ended without a click", async () => {
  const actions: DesktopWindowAction[] = [];
  await render({ onWindowAction: (_win: DesktopWindow, action) => void actions.push(action) });
  const pill = buttonWith("Editor");
  const fire = (type: string) =>
    act(async () => {
      const event = new dom.window.MouseEvent(type, { bubbles: true, cancelable: true });
      Object.defineProperty(event, "pointerType", { value: "touch" });
      pill.dispatchEvent(event);
    });

  await fire("pointerdown");
  await act(async () => mock.timers.tick(500));
  assert.ok(buttonWith("Maximize"), "the long press opened the menu");
  // The strip scrolls under the finger: the browser takes the pointer and sends no click.
  await fire("pointercancel");

  await fire("pointerdown");
  await fire("pointerup");
  await fire("click");
  assert.deepEqual(actions, ["activate"]);
});

it("the clipboard panel copies over plain http and says Copied only of the text it copied", async () => {
  assert.equal(navigator.clipboard, undefined);
  const copied: string[] = [];
  (document as unknown as { execCommand: () => boolean }).execCommand = () => {
    copied.push((document.activeElement as HTMLTextAreaElement).value);
    return true;
  };
  await render({ remoteClipboard: "first" });
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Clipboard"]')!.click());
  await act(async () => buttonWith("Copy").click());
  assert.deepEqual(copied, ["first"]);
  assert.ok(buttonWith("Copied"));

  await render({ remoteClipboard: "second" });
  assert.equal(buttonWith("Cop").textContent, "Copy");
});
