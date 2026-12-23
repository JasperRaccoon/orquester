import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { SystemProcessInfo, SystemProcessesResponse, SystemResourcesResponse } from "@orquester/api";
import { hostProblems, trackBusy } from "./host-problems";

const GB = 1024 ** 3;
const proc = (pid: number, extra: Partial<SystemProcessInfo> = {}): SystemProcessInfo => ({
  pid,
  ppid: 1,
  name: `p${pid}`,
  cmdline: `p${pid}`,
  rssBytes: pid,
  managed: true,
  state: "sleeping",
  cpuPercent: 0,
  ...extra
});
const healthy = [proc(10, { role: "daemon" }), proc(11, { role: "agent-host" })];
const processes = (list: SystemProcessInfo[]) => ({ supported: true, daemonPid: 10, processes: list }) as unknown as SystemProcessesResponse;
const resources = (over: { disk?: number | null; memory?: number } = {}): SystemResourcesResponse => ({
  supported: true,
  cpu: { percent: 10, cores: 4 },
  memory: { totalBytes: 16 * GB, availableBytes: GB, usedPercent: over.memory ?? 40 },
  workspacesDisk: { totalBytes: 100 * GB, freeBytes: 5 * GB, usedPercent: over.disk === undefined ? 50 : over.disk, path: "/data" }
});
const quiet = { cpuHistory: [10, 10, 10, 10, 10], busySince: new Map<number, number>(), now: 1_000_000 };
const ids = (input: Partial<Parameters<typeof hostProblems>[0]>) =>
  hostProblems({ resources: resources(), processes: processes(healthy), ...quiet, ...input }).map((problem) => problem.id);

describe("host problems", () => {
  it("says nothing about a healthy host, or about figures it could not read", () => {
    assert.deepEqual(ids({}), []);
    assert.deepEqual(ids({ resources: null, processes: null }), []);
    assert.deepEqual(ids({ resources: resources({ disk: null }) }), []);
  });

  it("puts what stops work before what may, and points at where to look", () => {
    const found = hostProblems({
      resources: resources({ disk: 97, memory: 92 }),
      processes: processes([proc(10, { role: "daemon" }), proc(12, { rssBytes: 9 * GB })]),
      ...quiet
    });
    assert.deepEqual(found.map((problem) => problem.id), ["agent-host", "disk", "memory"]);
    assert.deepEqual(found[1].target, { tab: "storage" });
    assert.deepEqual(found[2].target, { pid: 12 });
  });

  it("does not claim a missing agent host on a daemon that tags no roles", () => {
    assert.deepEqual(ids({ processes: processes([proc(10, { managed: undefined })]) }), []);
  });

  it("reports the whole CPU only once it stays full", () => {
    assert.deepEqual(ids({ cpuHistory: [10, 95, 95, 95, 95] }), []);
    assert.deepEqual(ids({ cpuHistory: [95, 95, 95, 95, 95] }), ["cpu"]);
  });

  it("reports a process that held a core for two minutes without a dip", () => {
    const spinning = [...healthy, proc(20, { cpuPercent: 24 })];
    let busy = trackBusy(new Map(), spinning, 4, 0);
    busy = trackBusy(busy, spinning, 4, 90_000);
    assert.deepEqual(ids({ processes: processes(spinning), busySince: busy, now: 90_000 }), []);
    assert.deepEqual(ids({ processes: processes(spinning), busySince: busy, now: 120_000 }), ["busy-20"]);
    const dipped = trackBusy(trackBusy(busy, [proc(20, { cpuPercent: 3 })], 4, 100_000), spinning, 4, 110_000);
    assert.deepEqual(ids({ processes: processes(spinning), busySince: dipped, now: 125_000 }), []);
  });
});
