/**
 * Settings → Devices in a DOM: the Android checklist offers Install all and per-item fixes, a
 * number field validates before it saves, a profile chip saves the whole list, the Mac host rows
 * need the box provider, and Fleet controls save their own settings.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import {
  DEFAULT_DEVICES_SETTINGS,
  DEVICES_PLUGIN_ID,
  EPHEMERAL_VMS_PLUGIN_ID,
  MACHINES_CHANGED_EVENT,
  VPHONE_RESEARCH_LABEL,
  VPHONE_RESEARCH_NOTICE,
  type DeviceHostSummary,
  type DeviceSetupJob,
  type DevicesSettings as DevicesSettingsValue,
  type DevicesStateResponse,
  type MachineSummary,
  type PluginInfo
} from "@orquester/api";
import { offers, provider } from "../../lib/boxes/fixtures.test-helpers";
import { fixtureHost } from "../devices-fleet/fixtures.test-helpers";
import { applyMachinesEvent, resetMachines, type MachinesApi } from "../../lib/machines/store";
import { buttonNamed, click, installDom, settle, typeInto } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let DevicesSettings: typeof import("./DevicesSettings").DevicesSettings;
let loadDevices: typeof import("../../lib/devices/store").loadDevices;
let resetDevices: typeof import("../../lib/devices/store").resetDevices;
let devicesStore: typeof import("../../lib/devices/store").devicesStore;
let useAppStore: typeof import("../../store/app").useAppStore;
let takeBoxesSettingsFocus: typeof import("../../lib/boxes/hooks").takeBoxesSettingsFocus;
let boxesStore: typeof import("../../lib/boxes/store").boxesStore;
let resetBoxes: typeof import("../../lib/boxes/store").resetBoxes;

const dom = installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ DevicesSettings } = await import("./DevicesSettings"));
  ({ loadDevices, resetDevices, devicesStore } = await import("../../lib/devices/store"));
  ({ useAppStore } = await import("../../store/app"));
  ({ takeBoxesSettingsFocus } = await import("../../lib/boxes/hooks"));
  ({ boxesStore, resetBoxes } = await import("../../lib/boxes/store"));
});

const devicesPlugin = {
  id: DEVICES_PLUGIN_ID,
  name: "Device simulators",
  scope: "global",
  enabled: true
} as unknown as PluginInfo;

const localHost = fixtureHost({
  status: "needs-setup",
  readiness: {
    ready: false,
    checkedAt: "2026-10-27T10:00:00.000Z",
    checks: [
      { id: "kvm", label: "KVM", state: "ok", detail: "/dev/kvm" },
      { id: "android-sdk", label: "Android SDK", state: "missing", detail: null, fixActionId: "install-sdk" },
      { id: "tool:agent-device", label: "agent-device", state: "ok", detail: "0.21.31" }
    ]
  }
});

function settings(): DevicesSettingsValue {
  const value = structuredClone(DEFAULT_DEVICES_SETTINGS) as DevicesSettingsValue;
  value.android.enabled = true;
  value.ios.enabled = true;
  return value;
}

describe("DevicesSettings", () => {
  let root: Root;
  let calls: Array<[string, unknown]>;
  let initial: ReturnType<typeof useAppStore.getState>;

  beforeEach(() => {
    const mount = dom.window.document.createElement("div");
    dom.window.document.body.replaceChildren(mount);
    root = createRoot(mount);
    calls = [];
    initial = { ...useAppStore.getState() };
    resetDevices();
    resetMachines();
  });

  afterEach(() => {
    act(() => root.unmount());
    useAppStore.setState(initial, true);
    takeBoxesSettingsFocus();
    resetBoxes();
    resetDevices();
    resetMachines();
  });

  const show = async (hosts: DeviceHostSummary[] = [localHost], current: DevicesSettingsValue = settings(), extra: Partial<MachinesApi> & Record<string, unknown> = {}) => {
    const state: DevicesStateResponse = { enabled: true, hosts, leases: [], profiles: [], settings: current, setupJobs: [] };
    const api = {
      connection: { id: "test" },
      listMachines: async () => ({ machines: [], problems: [] }),
      ...extra,
      devicesState: async () => state,
      updateDevicesSettings: async (patch: unknown) => {
        calls.push(["settings", patch]);
        return { settings: state.settings };
      },
      startDeviceSetup: async (platform: string, req: unknown) => {
        calls.push(["setup", [platform, req]]);
        return { job: null };
      }
    };
    useAppStore.setState({ api: api as never, connectionStatus: "connected", plugins: [devicesPlugin] } as never);
    await loadDevices(api as never);
    await act(async () => root.render(createElement(DevicesSettings)));
  };

  const doc = () => dom.window.document;
  const type = async (input: HTMLInputElement, value: string) => {
    act(() => input.focus());
    typeInto(input, value);
    await act(async () => input.blur());
  };

  const mini: MachineSummary = {
    id: "ts:mini", name: "Mini PC", os: "windows", boxId: "b2", state: "asleep", online: false,
    visibility: "free", capabilities: { devices: false, commands: true, chats: true },
    hostname: "mini", dnsName: null, tailnetIps: [], lastSeenAt: null, wake: { canWake: true }, sudo: {}, problems: []
  };
  const simulatorSwitch = (name: string) => doc().querySelector<HTMLButtonElement>(`[role="switch"][aria-label*="${name}"]`);

  it("can opt a paired machine in and out even when it has no device host, changing only its simulator permission", async () => {
    const list: MachineSummary[] = [
      { ...mini, id: "ts:studio", name: "Studio", boxId: "b1", os: "macos", state: "ready", online: true },
      mini,
      { ...mini, id: "ts:peer", name: "Unpaired", boxId: null, state: "not-paired" },
      { ...mini, id: "ts:self", name: "Server", self: true, boxId: null }
    ];
    await show([], settings(), {
      listMachines: async () => ({ machines: list, problems: [] }),
      updateMachine: async (id, patch) => {
        calls.push([id, patch]);
        return { machine: { ...mini, capabilities: { ...mini.capabilities, ...patch.capabilities } } };
      }
    });
    assert.equal(simulatorSwitch("Unpaired"), null);
    assert.equal(simulatorSwitch("Server"), null);
    await click(simulatorSwitch(mini.name)!);
    assert.equal(simulatorSwitch(mini.name)?.getAttribute("aria-checked"), "true");
    assert.equal(simulatorSwitch("Studio")?.getAttribute("aria-checked"), "false");
    await click(simulatorSwitch(mini.name)!);
    assert.deepEqual(calls, [
      [mini.id, { capabilities: { devices: true } }],
      [mini.id, { capabilities: { devices: false } }]
    ]);
    assert.equal(simulatorSwitch(mini.name)?.getAttribute("aria-checked"), "false");
  });

  it("keeps the saved choice on failure and follows changes from Machines", async () => {
    await show([localHost], settings(), {
      listMachines: async () => ({ machines: [mini], problems: [] }),
      updateMachine: async () => { throw new Error("Machine unavailable"); }
    });
    await click(simulatorSwitch(mini.name)!);
    assert.equal(simulatorSwitch(mini.name)?.getAttribute("aria-checked"), "false");
    assert.equal(simulatorSwitch(mini.name)?.disabled, false);
    assert.match(doc().body.textContent ?? "", /Machine unavailable/);
    await act(async () => applyMachinesEvent({
      type: MACHINES_CHANGED_EVENT,
      payload: { machines: [{ ...mini, capabilities: { ...mini.capabilities, devices: true } }], problems: [] }
    }));
    assert.equal(simulatorSwitch(mini.name)?.getAttribute("aria-checked"), "true");
  });

  it("starts scoped Android setup and renders progress, failure and completion", async () => {
    await show();
    const all = buttonNamed("Install all");
    assert.ok(all, "Install all shows while something is missing");
    await click(all);
    await click(buttonNamed("Install"));
    assert.deepEqual(calls, [
      ["setup", ["android", {}]],
      ["setup", ["android", { actions: ["install-sdk"] }]]
    ]);
    assert.ok(doc().querySelector('a[href="https://developer.android.com/studio/terms"]'), "setup exposes the SDK licence terms");
    const job: DeviceSetupJob = {
      id: "j1", platform: "android", hostId: "local", state: "running", steps: [], percent: 40,
      logLine: "Downloading the system image", error: null, startedAt: "2026-10-27T10:00:00.000Z", finishedAt: null
    };
    await act(async () => devicesStore.setState({ setupJobs: { android: job } }));
    assert.equal(doc().querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow"), "40");
    assert.match(doc().body.textContent ?? "", /Downloading the system image/);
    await act(async () => devicesStore.setState({ setupJobs: { android: { ...job, state: "failed", error: "SDK download refused" } } }));
    assert.match(doc().body.textContent ?? "", /SDK download refused/);
    await act(async () => devicesStore.setState({ setupJobs: { android: { ...job, state: "done" } } }));
    assert.equal(doc().querySelector('[role="progressbar"]'), null);
    assert.doesNotMatch(doc().body.textContent ?? "", /Downloading the system image/);
  });

  it("a number field refuses an out-of-range value and saves a valid one", async () => {
    await show();
    const input = doc().querySelector<HTMLInputElement>('input[aria-label="Most devices at once"]')!;
    await type(input, "99");
    assert.equal(input.getAttribute("aria-invalid"), "true");
    assert.ok(doc().querySelector('[role="alert"]'));
    assert.deepEqual(calls, []);
    await type(input, "4");
    assert.deepEqual(calls, [["settings", { android: { maxLocalDevices: 4 } }]]);
  });

  it("a profile chip saves the list in catalogue order", async () => {
    await show();
    const chip = [...doc().querySelectorAll('[role="checkbox"]')].find((el) => el.textContent?.includes("Pixel Tablet"))!;
    await click(chip);
    assert.deepEqual(calls, [["settings", { android: { profiles: ["pixel-9", "pixel-fold"] } }]]);
  });

  it("without the box provider the Mac host controls point to Plugins", async () => {
    await show();
    await click(buttonNamed("Set up in Plugins"));
    assert.equal(useAppStore.getState().settingsSection, "plugins");
    const lifetime = doc().querySelector<HTMLInputElement>('input[aria-label="Lifetime in minutes"]')!;
    assert.equal(lifetime.disabled, true);
  });

  it("a cleared Mac host size shows the size that stays in force", async () => {
    await show();
    // A connected provider whose size list does not load.
    await act(async () => {
      boxesStore.setState({ providers: [{ id: "blacksmith", label: "Blacksmith", status: "connected" }] } as never);
      useAppStore.setState({ plugins: [devicesPlugin, { ...devicesPlugin, id: EPHEMERAL_VMS_PLUGIN_ID }] });
    });
    const size = doc().querySelector<HTMLInputElement>('input[aria-label="Mac host size"]')!;
    const stored = size.value;
    assert.notEqual(stored, "");
    await type(size, "");
    assert.equal(size.value, stored);
    assert.deepEqual(calls, []);
  });

  it("keeps the Mac host sizes when an offers read left behind ends after them", async () => {
    const on = (id: string) => {
      const value = settings();
      value.ios.provider = id;
      return value;
    };
    await show([localHost], on("blacksmith"), {
      getBoxOffers: async (id: string) => {
        if (id !== "blacksmith") await new Promise(() => undefined);
        return offers({ provider: "blacksmith", kind: "macos", sizes: [{ ...offers().sizes[0]!, id: settings().ios.size, hourlyUsd: 4.8 }] });
      }
    });
    await act(async () => {
      boxesStore.setState({ providers: [provider({ id: "blacksmith", status: "connected" }), provider({ id: "vultr", status: "connected" })] });
      useAppStore.setState({ plugins: [devicesPlugin, { ...devicesPlugin, id: EPHEMERAL_VMS_PLUGIN_ID }] });
    });
    await settle();
    assert.match(doc().body.textContent ?? "", /\$4\.80/);
    await act(async () => devicesStore.setState({ settings: on("vultr") }));
    // Answered from the cache, before the abandoned read rejects.
    await act(async () => devicesStore.setState({ settings: on("blacksmith") }));
    await settle();
    assert.match(doc().body.textContent ?? "", /\$4\.80/);
  });

  const ownMac: DeviceHostSummary = {
    ...localHost,
    id: "box:b1",
    kind: "byo",
    label: "Studio Mac",
    platforms: ["ios"],
    status: "ready",
    readiness: { ready: true, checks: [], checkedAt: null },
    box: { boxId: "b1", provider: "byo", hourlyUsd: 0, startedAt: "2026-10-27T10:00:00.000Z", deadlineAt: null }
  };

  it("an own Mac offers virtual iPhones behind the research notice", async () => {
    await show([localHost, ownMac]);
    assert.match(doc().body.textContent ?? "", new RegExp(VPHONE_RESEARCH_NOTICE));
    await click(doc().querySelector(`[role="switch"][aria-label="${VPHONE_RESEARCH_LABEL} on Studio Mac"]`)!);
    assert.deepEqual(calls, [["settings", { research: { vphoneHosts: { b1: { enabled: true } } } }]]);
  });

  it("a research host takes its firmware, shows its checklist and sets itself up", async () => {
    const current = settings();
    current.research.vphoneHosts.b1 = { enabled: true, iphoneSource: null, cloudosSource: null };
    const research: DeviceHostSummary = {
      ...ownMac,
      id: "vphone:b1",
      research: true,
      notice: VPHONE_RESEARCH_NOTICE,
      status: "needs-setup",
      readiness: { ready: false, checkedAt: null, checks: [{ id: "template", label: "VM template", state: "missing", detail: "Not built yet", fixActionId: "vphone-template" }] }
    };
    await show([localHost, ownMac, research], current);
    await type(doc().querySelector<HTMLInputElement>('input[aria-label="iPhone firmware (IPSW) on Studio Mac"]')!, "/Users/me/iPhone.ipsw");
    assert.deepEqual(calls, [["settings", { research: { vphoneHosts: { b1: { iphoneSource: "/Users/me/iPhone.ipsw" } } } }]]);
    // The last Install: Android's checklist has its own, above.
    await click([...doc().querySelectorAll("button")].filter((b) => b.textContent?.trim() === "Install").at(-1)!);
    assert.deepEqual(calls.at(-1), ["setup", ["ios", { actions: ["vphone-template"], hostId: "vphone:b1" }]]);
  });

  it("saves fleet placement and validates Android host lifetime", async () => {
    await show();
    const toggle = [...doc().querySelectorAll("button")].find((b) => b.textContent?.includes("Fleet (preview)"))!;
    await click(toggle);
    await click(buttonNamed("Pool only"));
    assert.deepEqual(calls, [["settings", { pool: { placement: "pool-only" } }]]);
    // The Android (Linux) hosts' own time limit, apart from the Mac hosts' Lifetime.
    const lifetime = doc().querySelector<HTMLInputElement>('input[aria-label="Android host lifetime in minutes"]')!;
    await type(lifetime, "10");
    assert.equal(lifetime.getAttribute("aria-invalid"), "true");
    assert.deepEqual(calls, [["settings", { pool: { placement: "pool-only" } }]], "invalid lifetime is not saved");
    await type(lifetime, "90");
    assert.deepEqual(calls.at(-1), ["settings", { pool: { androidLifetimeMinutes: 90 } }]);
  });
});
