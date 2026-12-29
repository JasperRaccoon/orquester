import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";

import { DEVICE_TOOL_VERSIONS } from "../../../boxes/github/device-cache.ts";
import type { DeviceToolchain } from "../../toolchain/index.ts";
import { ensureLocalAgentDevice, localAgentDeviceEntry } from "./local-agent-device.ts";

describe("agent-device on this machine", () => {
  let appDir: string;

  beforeEach(async () => {
    appDir = await mkdtemp(join(tmpdir(), "orq-local-ad-"));
  });

  afterEach(async () => {
    await rm(appDir, { recursive: true, force: true });
  });

  it("uses the pinned layout under devicesToolsDir once its install completed", async () => {
    const dir = join(appDir, "daemon", "devices", "tools", `agent-device@${DEVICE_TOOL_VERSIONS["agent-device"]}`);
    const entry = join(dir, "node_modules", "agent-device", "bin", "agent-device.mjs");
    await mkdir(join(entry, ".."), { recursive: true });
    await writeFile(entry, "");
    assert.equal(localAgentDeviceEntry(appDir), null, "no sentinel: an interrupted install");
    await writeFile(join(dir, ".install-complete"), "0.0.1");
    assert.equal(localAgentDeviceEntry(appDir), null, "another version's sentinel");
    await writeFile(join(dir, ".install-complete"), DEVICE_TOOL_VERSIONS["agent-device"]);
    assert.equal(localAgentDeviceEntry(appDir), entry);
    assert.equal(await ensureLocalAgentDevice({ appDir, signal: new AbortController().signal }), entry);
  });

  it("one caller cancelling a shared install ends only its own wait; the install stops with its last caller", async () => {
    const entry = join(appDir, "agent-device.mjs");
    await writeFile(entry, "");
    const running: { signal: AbortSignal; finish: () => void }[] = [];
    let installed = false;
    const toolchain = {
      toolBin: () => (installed ? entry : null),
      ensureTool: (_name: string, signal: AbortSignal) =>
        new Promise<string>((resolve, reject) => {
          signal.addEventListener("abort", () => reject(signal.reason), { once: true });
          running.push({ signal, finish: () => resolve(entry) });
        })
    } as unknown as DeviceToolchain;
    const ensure = (caller: AbortController) => ensureLocalAgentDevice({ appDir, toolchain, signal: caller.signal });

    const alone = new AbortController();
    const cancelled = ensure(alone);
    alone.abort();
    await assert.rejects(cancelled, { name: "AbortError" });
    assert.equal(running[0]!.signal.aborted, true);

    const first = new AbortController();
    const firstWait = ensure(first);
    const second = ensure(new AbortController());
    assert.equal(running.length, 2, "the second caller joins");
    first.abort();
    await assert.rejects(firstWait, { name: "AbortError" });
    installed = true;
    running[1]!.finish();
    assert.equal(await second, entry);
  });
});
