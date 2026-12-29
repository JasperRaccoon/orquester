import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { describe, it, type TestContext } from "node:test";

import { type BoxAgentCapability, DEFAULT_DEVICES_SETTINGS, deviceProfile } from "@orquester/api";
import type { StoredBox, StoredDeviceLease } from "@orquester/config";

import type { BoxConnection, BoxExecOptions, BoxProcess } from "../../../boxes/contracts.ts";
import { DEVICE_TOOL_VERSIONS } from "../../../boxes/github/device-cache.ts";
import { androidLayoutAt } from "../../android/env.ts";
import { emptyHostState, serializeHostState } from "../../android/state.ts";
import { isDeviceError } from "../../errors.ts";
import { profileHash } from "../../toolchain/android-sdk.ts";
import type { DeviceToolchain } from "../../toolchain/index.ts";
import { scrcpyJarPath } from "../../toolchain/npm-tools.ts";
import { BOX_GOLDEN_MARKER, BOX_GOLDEN_SNAPSHOT } from "./android-remote.ts";
import { FakeProcess } from "./testing.ts";
import { BoxWindowsAndroidHost } from "./win32-android-host.ts";
import { WIN_DETACH_SCRIPT, WINDOWS_ANDROID_ARTIFACTS } from "./win32-remote.ts";

const probeJson = JSON.parse(readFileSync(new URL("../../fixtures/win32/probe-minipc.txt", import.meta.url), "utf8")) as Record<string, unknown>;
const quiet = { info: () => undefined, warn: () => undefined, error: () => undefined };

const ROOT = "C:/Users/user/.orquester/devices";
const EMULATOR_EXE = "C:\\Users\\user\\.orquester\\devices\\android-sdk\\emulator\\qemu.exe";

/** The mini PC's link: the probe answers `probe` (the fixture with overrides); no emulator starts in its desktop session. */
function miniPc(probe: Record<string, unknown>, options: { capabilities?: BoxAgentCapability[]; appDir?: string } = {}) {
  const scripts: string[] = [];
  const leases: StoredDeviceLease[] = [];
  /** Its files by path, its processes (`WIN_PROCESSES_SCRIPT` rows), its emulator starts, this machine's port for every forward, and who signed in after the probe. */
  const machine: { files: Map<string, string>; processes: unknown[][]; launches: { args: string; session: string }[]; hostPort: number; consoleUser: string } = { files: new Map(), processes: [], launches: [], hostPort: 0, consoleUser: "" };
  const link = {
    boxId: "minipc",
    connected: true,
    capabilities: options.capabilities ?? [],
    exec(options: BoxExecOptions): BoxProcess {
      const script = options.command === "powershell.exe" ? Buffer.from(options.args!.at(-1)!, "base64").toString("utf16le") : options.command;
      scripts.push(script);
      if (options.args?.includes("emu")) machine.processes = [];
      const process = new FakeProcess(1, null);
      if (script.endsWith(WIN_DETACH_SCRIPT)) {
        machine.launches.push({ args: options.env!.ORQ_ARGS!, session: options.session ?? "service" });
        if (options.session === "desktop") {
          setImmediate(() => process.emit("error", Object.assign(new Error("nobody is signed in"), { code: "NO_DESKTOP_SESSION" })));
          return process;
        }
        machine.processes.push([5001, 1, "qemu-system-x86_64.exe", 1795329177591, 0, EMULATOR_EXE, ""]);
      }
      const answer = script.includes("Win32_OptionalFeature") ? probe : { processes: machine.processes, sockets: [], pid: 5001, consoleUser: machine.consoleUser };
      process.finish(0, options.args?.includes("sys.boot_completed") ? "1\n" : JSON.stringify(answer));
      return process;
    },
    async request(method: string, params: { path: string }) {
      if (method === "fs.stat") return machine.files.has(params.path) ? {} : null;
      return method === "fs.readdir" ? null : undefined;
    },
    async readFile(path: string) {
      const text = machine.files.get(path);
      if (text === undefined) throw new Error("ENOENT");
      return Readable.from([text]);
    },
    async writeFile() {},
    async forwardToHost(boxPort: number) {
      return { hostPort: machine.hostPort, boxPort, close: async () => undefined };
    }
  } as unknown as BoxConnection;
  const record = { id: "minipc", provider: "byo", purpose: "machine", kind: "windows", os: "win32", state: "ready", machineName: "minipc", createdAt: "2026-11-22T00:00:00.000Z" } as unknown as StoredBox;
  const host = new BoxWindowsAndroidHost({
    boxId: "minipc",
    label: "minipc (your Windows machine)",
    appDir: options.appDir ?? "/nonexistent-appdir",
    toolchain: { toolBin: () => process.execPath } as unknown as DeviceToolchain,
    record: () => record,
    connection: () => link,
    settings: () => ({ ...DEFAULT_DEVICES_SETTINGS, android: { ...DEFAULT_DEVICES_SETTINGS.android, enabled: true, profiles: ["pixel-9"] } }),
    activeLeases: () => leases,
    logger: quiet
  });
  return { host, link, scripts, leases, machine };
}

/** Everything a prepare installs or makes, in place: the first profile's golden snapshot made with `-gpu host`, the hub and agent-device running. */
function preparedFiles(): Map<string, string> {
  const files = new Map<string, string>();
  const put = (path: string, text = "") => files.set(`${ROOT}/${path}`, text);
  for (const artifact of WINDOWS_ANDROID_ARTIFACTS) {
    put(`${artifact.dest}/.orq-pin`, artifact.sha256);
    put(`${artifact.dest}/${artifact.check}`);
  }
  put("android-sdk/emulator/package.xml");
  put("android-sdk/emulator/source.properties", "Pkg.Revision=37.3.10\n");
  for (const name of ["expo-device-hub", "agent-device"] as const) put(`tools/node_modules/${name}/package.json`, JSON.stringify({ name, version: DEVICE_TOOL_VERSIONS[name] }));
  files.set(scrcpyJarPath(`${ROOT}/tools`), "");
  const configHash = profileHash(deviceProfile("pixel-9")!);
  put("avd/orq-pixel-9.ini");
  put("avd/orq-pixel-9.avd/config.ini", "hw.ramSize=1536\n");
  put("avd/orq-pixel-9.avd/orq-avd.json", JSON.stringify({ configHash }));
  put(`avd/orq-pixel-9.avd/snapshots/${BOX_GOLDEN_SNAPSHOT}/snapshot.pb`);
  put(`avd/orq-pixel-9.avd/${BOX_GOLDEN_MARKER}`, JSON.stringify({ snapshot: BOX_GOLDEN_SNAPSHOT, gpu: "host", configHash, emulatorRevision: "37.3.10" }));
  const layout = androidLayoutAt(ROOT);
  files.set(layout.stateFile, serializeHostState({ ...emptyHostState(), hub: { pid: 4001, port: 4100, startedAt: "" } }));
  files.set(`${layout.hubState}/server-4100.json`, JSON.stringify({ pid: 4001, token: "hub-token" }));
  files.set(`${layout.agentDeviceState}/daemon.json`, JSON.stringify({ httpPort: 4200, token: "agent-token" }));
  return files;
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
    machine.files.set(androidLayoutAt(ROOT).stateFile, serializeHostState({ ...emptyHostState(), emulators: [record] }));
    machine.processes = [[5001, 5000, "qemu-system-x86_64-headless.exe", 1795329177591, 0, EMULATOR_EXE, ""]];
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

  /** A mini PC with everything a prepare needs in place and orq-agent's desktop helper installed. */
  async function preparedPc(t: TestContext, probe: Record<string, unknown>) {
    const appDir = await mkdtemp(join(tmpdir(), "orq-windows-host-"));
    t.after(() => rm(appDir, { recursive: true, force: true }));
    // The hub and the agent-device daemon, both healthy.
    const helpers = createServer((_request, response) => response.end("ok"));
    await new Promise<void>((resolve) => helpers.listen(0, "127.0.0.1", resolve));
    t.after(() => helpers.close());
    const pc = miniPc(probe, { capabilities: ["desktop-session"], appDir });
    pc.machine.files = preparedFiles();
    pc.machine.hostPort = (helpers.address() as AddressInfo).port;
    pc.machine.processes = [[4001, 1, "node.exe", 1795329177591, 0, `${ROOT}/node/node.exe`, `${ROOT}/node/node.exe ${ROOT}/hub-launcher.mjs`]];
    return pc;
  }

  it("somebody who signs in after the probe ends the missing desktop session", async (t) => {
    const { host, link, machine } = await preparedPc(t, { ...probeJson, consoleUser: null });
    await host.prepare(link, new AbortController().signal);
    assert.deepEqual(host.problems().map(({ code }) => code), ["no-desktop-session"]);
    machine.consoleUser = "MINIPC\\user";
    await host.prepare(link, new AbortController().signal);
    assert.deepEqual(host.problems(), []);
    await host.dispose();
  });

  it("a lease whose -gpu host start finds nobody signed in at the desktop boots cold in a service session's mode", async (t) => {
    const { host, link, machine } = await preparedPc(t, probeJson);
    await host.prepare(link, new AbortController().signal);

    const booted = await host.boot({ leaseId: "L1", profile: deviceProfile("pixel-9")!, fresh: false }, new AbortController().signal);
    assert.equal(booted.deviceId, "emulator-5586");
    assert.deepEqual(machine.launches.map(({ session }) => session), ["desktop", "service"]);
    assert.match(machine.launches[0]!.args, / -gpu host .* -snapshot orq-golden /);
    assert.match(machine.launches[1]!.args, / -gpu angle_indirect .* -no-snapshot-load /);
    await host.dispose();
  });
});
