/**
 * The Device panel in a DOM: the picker explains why a row can't open and opens one that can, a
 * booting device lists its steps, a lost device offers a fresh one, a live device off HTTP says it
 * needs a server connection, and the controller pill hands control over.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { DEFAULT_DEVICES_SETTINGS, DEVICE_PROFILES, type DeviceActionEntry, type DeviceHostSummary, type DeviceLeaseSummary, type DevicesSettings } from "@orquester/api";
import { offers } from "../../lib/boxes/fixtures.test-helpers";
import { fixtureHost, fixtureLease } from "../devices-fleet/fixtures.test-helpers";
import { buttonNamed, installDom, settle } from "../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let DevicePanel: typeof import("./DevicePanel").DevicePanel;
let ControllerPill: typeof import("./DeviceLiveView").ControllerPill;
let DeviceToolbar: typeof import("./DeviceToolbar").DeviceToolbar;
let DeviceAgentOverlay: typeof import("./DeviceAgentOverlay").DeviceAgentOverlay;
let devicesStore: typeof import("../../lib/devices/store").devicesStore;
let resetDevices: typeof import("../../lib/devices/store").resetDevices;
let resetBoxes: typeof import("../../lib/boxes/store").resetBoxes;
let useAppStore: typeof import("../../store/app").useAppStore;

const dom = installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ DevicePanel } = await import("./DevicePanel"));
  ({ ControllerPill } = await import("./DeviceLiveView"));
  ({ DeviceToolbar } = await import("./DeviceToolbar"));
  ({ DeviceAgentOverlay } = await import("./DeviceAgentOverlay"));
  ({ devicesStore, resetDevices } = await import("../../lib/devices/store"));
  ({ resetBoxes } = await import("../../lib/boxes/store"));
  ({ useAppStore } = await import("../../store/app"));
});

const lease = (overrides: Partial<DeviceLeaseSummary> = {}): DeviceLeaseSummary => ({ ...fixtureLease("emulator-5554", {}, Date.now()), id: "l1", ...overrides });

const localHost = fixtureHost();

describe("DevicePanel", () => {
  let root: Root;
  let host: HTMLElement;
  let calls: string[];
  let initial: ReturnType<typeof useAppStore.getState>;

  function settings(): DevicesSettings {
    const s = structuredClone(DEFAULT_DEVICES_SETTINGS) as DevicesSettings;
    s.android.enabled = true;
    return s;
  }

  function api() {
    return {
      connection: { id: "test" },
      // The desktop app's unix socket: no streams.
      deviceSocketUrl: () => null,
      deviceHttpRequest: () => null,
      deviceLeaseActions: async (leaseId: string) => ({ leaseId, actions: [] }),
      openDeviceLease: async (req: { platform: string; profile?: string; hostId?: string }) => {
        calls.push(`open ${req.platform} ${req.profile}${req.hostId ? ` on ${req.hostId}` : ""}`);
        return { lease: lease({ id: "l2", state: "starting", profile: req.profile ?? "pixel-9", stream: undefined }) };
      },
      releaseDeviceLease: async (leaseId: string, shutdown?: boolean) => {
        calls.push(`release ${leaseId} ${shutdown ? "off" : ""}`.trim());
        return { lease: lease({ id: leaseId, state: "released" }) };
      },
      setDeviceController: async (leaseId: string, controller: string) => {
        calls.push(`controller ${leaseId} ${controller}`);
        return { lease: lease({ id: leaseId, controller: controller as "user" }) };
      }
    };
  }

  async function render(leases: DeviceLeaseSummary[], hosts: DeviceHostSummary[] = [localHost], patch: (s: DevicesSettings) => void = () => {}, apiOverrides: Record<string, unknown> = {}) {
    useAppStore.setState({ api: { ...api(), ...apiOverrides } as never, openSettings: ((id: string) => calls.push(`settings ${id}`)) as never });
    const current = settings();
    patch(current);
    devicesStore.setState({ enabled: true, hosts, leases, profiles: DEVICE_PROFILES, settings: current, setupJobs: {}, pool: null, actions: {}, localStreams: false });
    await act(async () => {
      root.render(createElement(DevicePanel, { sessionId: "chat-1", projectPath: "/w/p", variant: "docked" }));
    });
  }

  async function setSettings(patch: (s: DevicesSettings) => void) {
    const next = settings();
    patch(next);
    await act(async () => devicesStore.setState({ settings: next }));
    await settle();
  }

  beforeEach(() => {
    initial = { ...useAppStore.getState() };
    calls = [];
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    resetDevices();
    resetBoxes();
    useAppStore.setState(initial, true);
  });

  const text = () => host.textContent ?? "";

  it("the picker opens a ready profile and explains a disabled one with a link to Settings", async () => {
    await render([]);
    const iphones = host.querySelector('section[aria-label="iPhone & iPad"]')!;
    assert.match(iphones.textContent ?? "", /is off/);
    const settingsLink = buttonNamed("Open settings", iphones)!;
    await act(async () => settingsLink.click());
    assert.deepEqual(calls, ["settings devices"]);
    await act(async () => buttonNamed("Open Pixel 9")!.click());
    assert.ok(calls.includes("open android pixel-9"));
  });

  it("a full host's profile reads Queue with what that means, and opens (the pool queues it)", async () => {
    await render([], [{ ...localHost, capacity: { used: 4, total: 4 } }]);
    const queue = buttonNamed("Queue Pixel 9")!;
    assert.match(queue.textContent ?? "", /Queue/);
    assert.equal(queue.disabled, false);
    assert.match(queue.title, /slot.*rent/i);
    assert.equal(buttonNamed("Open Pixel 9"), undefined);
    await act(async () => queue.click());
    assert.ok(calls.includes("open android pixel-9"));
  });

  it("lists each device once however many machines run it, and opens it on the machine chosen", async () => {
    const mac: DeviceHostSummary = { ...localHost, id: "box:mac", kind: "byo", label: "studio (your Mac)" };
    await render([], [localHost, mac]);
    const tiles = () => [...host.querySelectorAll('[aria-label="Open Pixel 9"]')] as HTMLButtonElement[];
    assert.equal(tiles().length, 1);
    await act(async () => buttonNamed("Runs on This machine. Change machine")!.click());
    const item = [...document.querySelectorAll("button")].find((b) => b.textContent?.startsWith("studio (your Mac)"))!;
    await act(async () => item.click());
    await act(async () => tiles()[0]!.click());
    assert.ok(calls.includes("open android pixel-9 on box:mac"), calls.join(", "));
  });

  const research: DeviceHostSummary = { ...localHost, id: "vphone:b1", kind: "byo", label: "Studio Mac", platforms: ["ios"], research: true, notice: "Research — real iOS in a VM", capacity: { used: 0, total: 2 } };

  it("a research host's row shows its notice and opens on that host", async () => {
    await render([], [localHost, research], (s) => (s.ios.enabled = true));
    assert.match(host.querySelector('section[aria-label="Studio Mac"]')?.textContent ?? "", /Research — real iOS in a VM/);
    await act(async () => buttonNamed("Open Virtual iPhone")!.click());
    assert.ok(calls.includes("open ios iphone-17-pro on vphone:b1"), calls.join(", "));
  });

  it("a failed research device retries on the same host, without talk of renting", async () => {
    await render([lease({ id: "l3", hostId: "vphone:b1", platform: "ios", profile: "iphone-17-pro", state: "starting", stream: undefined, error: "The VM did not start" })], [localHost, research], (s) => (s.ios.enabled = true));
    assert.doesNotMatch(text(), /Renting/);
    await act(async () => buttonNamed("Retry")!.click());
    assert.ok(calls.includes("open ios iphone-17-pro on vphone:b1"), calls.join(", "));
  });

  it("a lost research device whose host has gone never falls back to renting a Mac", async () => {
    await render([lease({ id: "l4", hostId: "vphone:gone", platform: "ios", profile: "iphone-17-pro", state: "lost", stream: undefined })], [localHost], (s) => (s.ios.enabled = true));
    await act(async () => [...host.querySelectorAll("button")].find((item) => item.textContent?.startsWith("Open a new"))!.click());
    assert.ok(calls.includes("open ios iphone-17-pro on vphone:gone"), calls.join(", "));
  });

  it("keeps the Mac host's price when an offers read left behind ends after it", async () => {
    const on = (provider: string) => (s: DevicesSettings) => {
      s.ios.enabled = true;
      s.ios.provider = provider;
    };
    const boxes = {
      getBoxOffers: async (provider: string) => {
        if (provider !== "blacksmith") await new Promise(() => undefined);
        return offers({ provider: "blacksmith", kind: "macos", sizes: [{ ...offers().sizes[0]!, id: settings().ios.size, hourlyUsd: 4.8 }] });
      }
    };
    await render([], [localHost], on("blacksmith"), boxes);
    assert.match(text(), /\$4\.80\/h/);
    await setSettings(on("vultr"));
    // Answered from the cache, before the abandoned read rejects.
    await setSettings(on("blacksmith"));
    assert.match(text(), /\$4\.80\/h/);
  });

  it("Cancel releases a starting device before control is available", async () => {
    await render([lease({ state: "starting", stream: undefined, progress: { step: "start-device", label: "Starting device", startedAt: new Date().toISOString() } })]);
    assert.equal(buttonNamed("Take over"), undefined);
    assert.equal(buttonNamed("Give back"), undefined);
    await act(async () => buttonNamed("Cancel")!.click());
    assert.deepEqual(calls, ["release l1"]);
  });

  it("a lost device offers a fresh one, released once it opens", async () => {
    await render([lease({ state: "lost", error: "Its host was destroyed" })]);
    assert.match(text(), /This device is gone/);
    await act(async () => buttonNamed("Open a new Pixel 9")!.click());
    assert.deepEqual(calls, ["open android pixel-9", "release l1"]);
  });

  it("a live device off HTTP says it needs a server connection and keeps its log", async () => {
    await render([lease()]);
    assert.match(text(), /Live devices need a server connection/);
    assert.ok(host.querySelector('section[aria-label="Device actions"]'));
    // Tabs: middle-click releases.
    const tab = host.querySelector('[role="tab"]')!;
    await act(async () => tab.dispatchEvent(new dom.window.MouseEvent("auxclick", { bubbles: true, button: 1 })));
    assert.deepEqual(calls, ["release l1"]);
  });

  it("on the desktop's relay, an older daemon gets a restart message instead of streams that fail", async () => {
    await render([lease()], [localHost], () => {}, {
      transportKind: "unix",
      deviceSocketUrl: (path: string) => `ws://127.0.0.1:4100${path}?token=t`,
      deviceHttpRequest: (path: string) => ({ url: `http://127.0.0.1:4100${path}`, headers: { Authorization: "Bearer t" } })
    });
    assert.match(text(), /Restart Orquester/);
    assert.doesNotMatch(text(), /server connection/);
    assert.equal(host.querySelector("[data-device-view]"), null);
  });

  it("toolbar dispatches Rotate and Restart app and refuses disabled Rotate", async () => {
    const pressed: string[] = [];
    const toolbar = (rotate: { enabled: boolean; reason: string | null }) =>
      createElement(DeviceToolbar, {
        layout: "bar",
        platform: "android",
        input: { enabled: true },
        onButton: (name) => pressed.push(name),
        rotate: { ...rotate, onRotate: () => pressed.push("rotate") },
        screenshot: { enabled: true, pending: false, onShot: () => undefined },
        keyboard: { enabled: true, active: false, onToggle: () => undefined },
        view: { mode: "flat", unavailable: null, onMode: () => undefined },
        more: { releasing: false, restarting: false, onRestartApp: () => pressed.push("restart"), onRelease: () => undefined, onPowerOff: () => undefined, onCopyKey: () => undefined }
      });
    await act(async () => root.render(toolbar({ enabled: true, reason: null })));
    await act(async () => buttonNamed("Rotate")!.click());
    const more = buttonNamed("More");
    assert.ok(more, "the toolbar offers More actions");
    await act(async () => more.click());
    const restart = buttonNamed("Restart app");
    assert.ok(restart, "More lists Restart app");
    await act(async () => restart.click());
    assert.deepEqual(pressed, ["rotate", "restart"]);
    // Disabled while the video is not up: the press is refused and the tooltip says why.
    await act(async () => root.render(toolbar({ enabled: false, reason: "Waiting for video" })));
    await act(async () => buttonNamed("Rotate")!.click());
    assert.deepEqual(pressed, ["rotate", "restart"]);
    assert.equal(buttonNamed("Rotate")!.getAttribute("aria-disabled"), "true");
  });

  it("the controller pill: Take over while the agent drives, Give back after", async () => {
    const changes: string[] = [];
    await act(async () => root.render(createElement(ControllerPill, { lease: lease(), agentName: "Claude", busy: false, onChange: (c) => changes.push(c) })));
    assert.match(text(), /Claude is controlling/);
    await act(async () => buttonNamed("Take over")!.click());
    await act(async () => root.render(createElement(ControllerPill, { lease: lease({ controller: "user" }), agentName: "Claude", busy: false, onChange: (c) => changes.push(c) })));
    assert.match(text(), /You have control/);
    await act(async () => buttonNamed("Give back")!.click());
    assert.deepEqual(changes, ["user", "agent"]);
  });

  it("animates only new visible actions for 1200ms", async () => {
    const action = (id: string, target: string): DeviceActionEntry => ({
      id, leaseId: "l1", at: "2026-10-27T10:00:00.000Z", actor: "agent", kind: "tap", summary: `Tapped ${target}`, ok: true, target
    });
    const old = action("old", "Old action");
    const fresh = action("fresh", "New action");
    const hidden = action("hidden", "Hidden action");
    const cut = action("cut", "Cut action");
    const renderOverlay = async (entries: DeviceActionEntry[], active: boolean) => {
      await act(async () => root.render(createElement(DeviceAgentOverlay, {
        entries, active, screen: { width: 400, height: 800 }, orientation: "portrait", project: (x: number, y: number) => ({ x, y })
      })));
    };
    mock.timers.enable({ apis: ["setTimeout"] });
    try {
      await renderOverlay([old], true);
      assert.equal(text(), "", "loaded history is not replayed");
      await renderOverlay([old, fresh], true);
      assert.match(text(), /New action/);
      assert.doesNotMatch(text(), /Old action/);
      await act(async () => mock.timers.tick(1199));
      assert.match(text(), /New action/);
      await act(async () => mock.timers.tick(1));
      assert.equal(text(), "", "the spec's 1200ms lifetime elapsed");
      await renderOverlay([old, fresh, cut], true);
      assert.match(text(), /Cut action/);
      await renderOverlay([old, fresh, cut, hidden], false);
      assert.equal(text(), "", "a mark does not outlive the screen it was drawn on");
      await renderOverlay([old, fresh, cut, hidden], true);
      assert.equal(text(), "", "hidden history is not replayed on return");
    } finally {
      mock.timers.reset();
    }
  });
});
