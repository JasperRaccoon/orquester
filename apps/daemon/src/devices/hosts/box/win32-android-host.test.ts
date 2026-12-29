import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Readable } from "node:stream";
import { describe, it } from "node:test";

import { DEFAULT_DEVICES_SETTINGS } from "@orquester/api";
import type { StoredBox, StoredDeviceLease } from "@orquester/config";

import type { BoxConnection, BoxExecOptions, BoxProcess } from "../../../boxes/contracts.ts";
import { emptyHostState, serializeHostState } from "../../android/state.ts";
import { isDeviceError } from "../../errors.ts";
import { FakeProcess } from "./testing.ts";
import { BoxWindowsAndroidHost } from "./win32-android-host.ts";

const probeJson = JSON.parse(readFileSync(new URL("../../fixtures/win32/probe-minipc.txt", import.meta.url), "utf8")) as Record<string, unknown>;
const quiet = { info: () => undefined, warn: () => undefined, error: () => undefined };

/** The mini PC's link: the probe answers `probe` (the fixture with overrides); the device root holds at most a state file. */
function miniPc(probe: Record<string, unknown>) {
  const scripts: string[] = [];
  const leases: StoredDeviceLease[] = [];
  /** The state file's text, and the machine's processes (`WIN_PROCESSES_SCRIPT` rows). */
  const machine: { stateFile: string | null; processes: unknown[][] } = { stateFile: null, processes: [] };
  const link = {
    boxId: "minipc",
    connected: true,
    capabilities: [],
    exec(options: BoxExecOptions): BoxProcess {
      const script = options.command === "powershell.exe" ? Buffer.from(options.args!.at(-1)!, "base64").toString("utf16le") : options.command;
      scripts.push(script);
      if (options.args?.includes("emu")) machine.processes = [];
      const process = new FakeProcess(1, null);
      process.finish(0, JSON.stringify(script.includes("Win32_OptionalFeature") ? probe : { processes: machine.processes }));
      return process;
    },
    async request(method: string) {
      return method === "fs.stat" || method === "fs.readdir" ? null : undefined;
    },
    async readFile(path: string) {
      if (path.endsWith("/android-host.json") && machine.stateFile !== null) return Readable.from([machine.stateFile]);
      throw new Error("ENOENT");
    },
    async writeFile() {}
  } as unknown as BoxConnection;
  const record = { id: "minipc", provider: "byo", purpose: "machine", kind: "windows", os: "win32", state: "ready", machineName: "minipc", createdAt: "2026-11-22T00:00:00.000Z" } as unknown as StoredBox;
  const host = new BoxWindowsAndroidHost({
    boxId: "minipc",
    label: "minipc (your Windows machine)",
    appDir: "/nonexistent-appdir",
    record: () => record,
    connection: () => link,
    settings: () => ({ ...DEFAULT_DEVICES_SETTINGS, android: { ...DEFAULT_DEVICES_SETTINGS.android, enabled: true } }),
    activeLeases: () => leases,
    logger: quiet
  });
  return { host, link, scripts, leases, machine };
}

describe("Windows Android host", () => {
  it("stops at WHPX turned off, names the exact fix and installs nothing", async () => {
    const { host, link, scripts } = miniPc({ ...probeJson, hypervisorPlatform: 2, hypervisorPresent: false });
    await assert.rejects(host.prepare(link, new AbortController().signal), (error) => isDeviceError(error) && /Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All, then restart minipc/.test(error.message));
    assert.equal(scripts.length, 1);
    assert.equal(host.state().status, "needs-setup");
    // No desktop-session helper on this box either: named too.
    assert.deepEqual(host.problems().map((problem) => problem.code), ["whpx-off", "no-desktop-session"]);
    assert.equal(host.capacity().total, 0);
    assert.equal(host.capacity().basis?.accel, null);
    assert.equal(host.readiness().checks.find((check) => check.id === "whpx")?.state, "error");
    await host.dispose();
  });

  it("asks for disk room before downloading the toolchain; capacity reads the probe", async () => {
    const { host, link, scripts } = miniPc({ ...probeJson, diskFreeBytes: 3 * 1024 ** 3 });
    await assert.rejects(host.prepare(link, new AbortController().signal), (error) => isDeviceError(error) && /needs about 12\.0 GB free/.test(error.message));
    assert.ok(!scripts.some((script) => script.includes("ORQ_SHA256")), "no archive was fetched");
    assert.equal(host.state().status, "needs-setup");
    const capacity = host.capacity();
    // 4.4 GB free would fit one emulator; 3 GB of disk fits none.
    assert.equal(capacity.total, 0);
    assert.deepEqual({ cpus: capacity.basis?.cpus, accel: capacity.basis?.accel, disk: capacity.basis?.freeDiskBytes }, { cpus: 16, accel: "whpx", disk: 3 * 1024 ** 3 });
    await host.dispose();
  });

  it("an emulator stopped on reattach because no lease holds it is no longer listed and frees its slot", async () => {
    // Too little disk: each prepare reattaches, then stops before it downloads anything.
    const { host, link, leases, machine } = miniPc({ ...probeJson, diskFreeBytes: 3 * 1024 ** 3 });
    const record = { serial: "emulator-5554", pid: 5001, pgid: null, consolePort: 5554, grpcPort: 8554, profile: "pixel-9", avd: "orq-pixel-9", leaseId: "ended", golden: false, startedAt: "", logPath: "" };
    machine.stateFile = serializeHostState({ ...emptyHostState(), emulators: [record] });
    machine.processes = [[5001, 5000, "qemu-system-x86_64-headless.exe", 1795329177591, 0, "C:\\Users\\user\\.orquester\\devices\\android-sdk\\emulator\\qemu.exe", ""]];
    leases.push({ id: "ended" } as StoredDeviceLease);
    await assert.rejects(host.prepare(link, new AbortController().signal), /GB free/);
    assert.equal(host.capacity().used, 1);
    leases.length = 0;
    await assert.rejects(host.prepare(link, new AbortController().signal), /GB free/);
    assert.deepEqual(machine.processes, []);
    assert.equal(host.capacity().used, 0);
    assert.ok(!(await host.listDevices()).some((device) => device.booted));
    await host.dispose();
  });
});
