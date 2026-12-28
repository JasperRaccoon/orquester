import assert from "node:assert/strict";

/**
 * CPU milliseconds of the thread the daemon's work and a test's reference both run on. Unlike the process's CPU, it
 * leaves out V8's collector and compiler threads, which charge a long sample for work a short reference never causes.
 */
export const threadCpu = (): number => { const { user, system } = process.threadCpuUsage(); return (user + system) / 1_000; };

export const median = (timings: readonly number[]): number => [...timings].sort((a, b) => a - b)[Math.floor(timings.length / 2)]!;

/** Median thread CPU of 3 runs of independent reference work; the checksum keeps that work observable. */
export function threadCpuFloor(work: () => number): number {
  return median(Array.from({ length: 3 }, () => {
    const at = threadCpu();
    const sum = work();
    const elapsed = threadCpu() - at;
    assert.ok(Number.isFinite(sum) && sum !== 0);
    return elapsed;
  }));
}
