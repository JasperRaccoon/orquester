/**
 * A live device in a DOM, from its stream's socket to its controls: an iPhone Duo shows its folding 3D
 * phone and folds the simulator, or only the model when the stream reports no hinge; composed text is
 * typed once; the activity list and the port forwards say what is really there.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it } from "node:test";
import { act, createElement, type ReactElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import type { DeviceLeaseSummary } from "@orquester/api";

import { IDLE_DUO_CONTROL, type DuoCommand, type DuoControlState } from "./stream/duoControl";
import type { DeviceScreenConfig } from "./stream/types";
import { browserApis, fakeStreamingFetch, fakeWebSocketClass, restoreBrowserApis, settle } from "./stream/testing/fakes";
import type { DuoFold } from "./useDuoFold";

let createRoot: typeof import("react-dom/client").createRoot;
let DeviceLiveView: typeof import("./DeviceLiveView").DeviceLiveView;
let DeviceActionLog: typeof import("./DeviceActionLog").DeviceActionLog;
let DevicePortForwards: typeof import("./DevicePortForwards").DevicePortForwards;
let useDuoFold: typeof import("./useDuoFold").useDuoFold;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "HTMLInputElement", "HTMLCanvasElement", "Element", "Node", "navigator", "MouseEvent", "Event", "InputEvent", "CompositionEvent", "localStorage"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { value: (dom.window as unknown as Record<string, unknown>)[name], configurable: true, writable: true });
  }
  // The browser says it has WebGL 2, so 3D is tried.
  dom.window.HTMLCanvasElement.prototype.getContext = (() => ({ drawImage() {}, getExtension: () => null })) as never;
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ createRoot } = await import("react-dom/client"));
  ({ DeviceLiveView } = await import("./DeviceLiveView"));
  ({ DeviceActionLog } = await import("./DeviceActionLog"));
  ({ DevicePortForwards } = await import("./DevicePortForwards"));
  ({ useDuoFold } = await import("./useDuoFold"));
});

after(() => {
  for (const [name, descriptor] of saved) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

let root: Root;
beforeEach(() => {
  const host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  document.body.innerHTML = "";
  localStorage.clear();
  restoreBrowserApis();
});

const render = (element: ReactElement) => act(() => root.render(element));
const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.getAttribute("aria-label") === name || b.textContent?.trim() === name);

const duoLease: DeviceLeaseSummary = {
  id: "l1",
  key: "mac/UDID",
  threadId: "chat-1",
  hostId: "mac",
  deviceId: "UDID",
  platform: "ios",
  profile: "iphone-duo",
  name: "iPhone Duo",
  osVersion: "iOS 26",
  state: "ready",
  controller: "agent",
  openedBy: "agent",
  createdAt: "2026-01-01T00:00:00.000Z",
  lastUsedAt: "2026-01-01T00:00:00.000Z",
  stream: { kind: "serve-sim", deviceParam: "UDID" }
};
const inner: DeviceScreenConfig = { width: 2007, height: 2853, orientation: "landscape_left", screenId: 3 };

/** The live view of a lease on fake sockets; `sent()` is what its input socket sent, decoded. */
async function liveView(lease: DeviceLeaseSummary) {
  const ws = fakeWebSocketClass();
  const http = fakeStreamingFetch();
  http.respondWith(200, "multipart/x-mixed-replace; boundary=frame");
  browserApis({ WebSocket: ws.WebSocket, fetch: http.fetch });
  const calls: string[] = [];
  const api = {
    connection: { id: "test" },
    deviceStreamTicket: async () => Promise.reject(new Error("no direct routes")),
    deviceSocketUrl: (path: string) => `ws://daemon.test${path}`,
    deviceHttpRequest: (path: string) => ({ url: `http://daemon.test${path}`, headers: {} }),
    deviceForwards: async () => ({ forwards: [] }),
    setDeviceController: async (_id: string, controller: "agent" | "user") => {
      calls.push(`controller ${controller}`);
      return { lease: { ...lease, controller } };
    }
  };
  const nothing = () => undefined;
  render(
    createElement(DeviceLiveView, {
      api: api as never,
      lease,
      name: lease.name,
      agentName: "Claude",
      sessionId: "chat-1",
      layout: "bar",
      actions: [],
      logRows: [],
      logOpen: false,
      onToggleLog: nothing,
      logLoading: false,
      logError: null,
      onRelease: nothing,
      releasing: false,
      onNotice: nothing
    })
  );
  const shows3dDuo = document.querySelector('[aria-label^="Interactive 3D iPhone Duo"]') !== null;
  await act(() => settle());
  const socket = ws.instances.at(-1)!;
  const receive = (tag: number, payload: unknown) => act(() => socket.receive(new Uint8Array([tag, ...new TextEncoder().encode(JSON.stringify(payload))]).buffer));
  act(() => socket.serverOpen());
  receive(0x83, {});
  const sent = () => socket.sent.map((data) => [(data as Uint8Array)[0], JSON.parse(new TextDecoder().decode((data as Uint8Array).subarray(1)))]);
  return { shows3dDuo, receive, sent, calls };
}

describe("DeviceLiveView", () => {
  it("shows an iPhone Duo's folding 3D phone and folds the simulator from the toolbar", async () => {
    const view = await liveView(duoLease);
    assert.equal(view.shows3dDuo, true, "3D is the Duo's own viewer, before the stream says anything of a hinge");
    view.receive(0x82, { ...inner, supportsHingeAngle: true, hingeAngle: 180, hingePose: null });
    assert.equal(button("Unfold")!.getAttribute("aria-pressed"), "true");

    act(() => button("Fold")!.click());
    assert.deepEqual(view.sent(), [[0x10, { requestId: 1, command: { control: "angle", value: 0 } }]]);
    assert.equal(button("Fold")!.getAttribute("aria-pressed"), "true", "the pose asked for shows before the device confirms it");
    await act(() => settle());
    assert.deepEqual(view.calls, ["controller user"], "folding is the user's input");

    view.receive(0x90, { requestId: 1, ok: false, error: "Simulator could not change the hinge angle." });
    assert.equal(button("Unfold")!.getAttribute("aria-pressed"), "true");
    assert.match(document.querySelector('[role="alert"]')?.textContent ?? "", /could not change the hinge/);

    act(() => button("Tent stand")!.click());
    assert.deepEqual(view.sent().at(-1), [0x10, { requestId: 2, command: { control: "pose", value: "tent" } }]);
  });

  it("types a composed word once, when it is done", async () => {
    const view = await liveView({ ...duoLease, profile: "iphone-17-pro", name: "iPhone 17 Pro" });
    assert.equal(view.shows3dDuo, false);
    const input = document.querySelector<HTMLInputElement>('input[aria-label^="Type on"]')!;
    act(() => {
      for (const data of ["h", "hi"]) input.dispatchEvent(new InputEvent("beforeinput", { inputType: "insertCompositionText", data, isComposing: true, bubbles: true }));
      input.dispatchEvent(new CompositionEvent("compositionend", { data: "hi", bubbles: true }));
    });
    assert.deepEqual(view.sent().map(([, key]) => [key.type, key.usage]), [["down", 0x0b], ["up", 0x0b], ["down", 0x0c], ["up", 0x0c]]);
  });
});

describe("useDuoFold", () => {
  it("folds only the 3D model when the stream reports no hinge, and says so", () => {
    const commands: DuoCommand[] = [];
    let inputs = 0;
    let fold!: DuoFold;
    const Probe = (props: { screenConfig: DeviceScreenConfig; in3d: boolean }) => {
      fold = useDuoFold({
        stream: { screenConfig: props.screenConfig, inputReady: true, duoControl: IDLE_DUO_CONTROL, controlDuo: (command) => commands.push(command) },
        in3d: props.in3d,
        onInput: () => inputs++,
        onTouch: () => undefined,
        onFolded: () => assert.fail("the device was not folded"),
        notReady: "Waiting"
      });
      return null;
    };
    render(createElement(Probe, { screenConfig: inner, in3d: true }));
    assert.deepEqual([fold.toolbar.pose, fold.toolbar.modelOnly, fold.toolbar.enabled], ["open", true, true]);
    assert.ok(!fold.toolbar.poses.includes("tent"), "the stands are the simulator's");
    act(() => fold.toolbar.onChange("closed"));
    assert.deepEqual([fold.toolbar.pose, fold.binding.modelAngle], ["closed", 0]);
    act(() => fold.binding.onCommand({ control: "angle", value: 120 }));
    assert.deepEqual([fold.toolbar.pose, fold.binding.modelAngle], ["book", 120]);
    assert.deepEqual([commands, inputs], [[], 0], "nothing reaches the device");

    render(createElement(Probe, { screenConfig: inner, in3d: false }));
    assert.equal(fold.toolbar.enabled, false, "there is no model to fold in the flat view");
    render(createElement(Probe, { screenConfig: { ...inner, supportsHingeAngle: true, hingeAngle: 180 }, in3d: false }));
    act(() => fold.binding.onCommand({ control: "angle", value: 90 }));
    assert.deepEqual([commands, inputs], [[{ control: "angle", value: 90 }], 1]);
  });

  it("logs a fold of the simulator once it happened, never a refused one", () => {
    const folded: string[] = [];
    let fold!: DuoFold;
    const Probe = ({ duoControl }: { duoControl: DuoControlState }) => {
      fold = useDuoFold({
        stream: { screenConfig: { ...inner, supportsHingeAngle: true, hingeAngle: 180 }, inputReady: true, duoControl, controlDuo: () => undefined },
        in3d: true,
        onInput: () => undefined,
        onTouch: () => undefined,
        onFolded: (pose) => folded.push(pose),
        notReady: "Waiting"
      });
      return null;
    };
    const requested: DuoControlState = { requested: { control: "angle", value: 0 }, error: null };
    render(createElement(Probe, { duoControl: IDLE_DUO_CONTROL }));
    for (const answer of [{ requested: null, error: "Simulator could not change the hinge angle." }, { requested: null, error: null }]) {
      act(() => fold.toolbar.onChange("closed"));
      render(createElement(Probe, { duoControl: requested }));
      assert.deepEqual(folded, []);
      render(createElement(Probe, { duoControl: answer }));
    }
    assert.deepEqual(folded, ["closed"]);
  });
});

it("draws the activity list from its top again when it is reopened after a scroll", () => {
  const rows = Array.from({ length: 100 }, (_, index) => ({ id: `r${index}`, time: "10:00", text: `Row ${index}`, who: "Claude", actor: "agent", failed: false, error: null }));
  const log = (open: boolean) => createElement(DeviceActionLog, { rows: rows as never, open, onToggle: () => undefined });
  render(log(true));
  const list = document.querySelector<HTMLElement>(".overflow-y-auto")!;
  Object.defineProperty(list, "scrollHeight", { value: 2600 });
  act(() => {
    list.scrollTop = 1300;
    list.dispatchEvent(new Event("scroll"));
  });
  assert.match(document.body.textContent ?? "", /Row 50/);
  render(log(false));
  render(log(true));
  assert.match(document.body.textContent ?? "", /Row 0/);
});

it("gives the daemon's own sentence when a port forward is refused or the list does not load", async () => {
  const refused = Object.assign(new Error("Orquester API POST /api/devices/leases/l1/forwards failed with status 409: Port 8081 is taken."), { serverMessage: "Port 8081 is taken." });
  const notices: string[] = [];
  const api = {
    deviceForwards: async () => Promise.reject(Object.assign(new Error("Orquester API GET"), { serverMessage: "The device did not answer." })),
    addDeviceForward: async () => Promise.reject(refused),
    removeDeviceForward: async () => Promise.reject(refused)
  };
  await act(async () => {
    root.render(createElement(DevicePortForwards, { api: api as never, lease: duoLease, onNotice: (text) => notices.push(text) }));
    await settle();
  });
  assert.deepEqual(notices, ["The device did not answer."]);
  act(() => button("Add port")!.click());
  const port = document.querySelector<HTMLInputElement>('input[aria-label="Port on the device"]')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(port, "8081");
    port.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => {
    document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settle();
  });
  assert.equal(document.querySelector('[role="alert"]')?.textContent, "Port 8081 is taken.");
});
