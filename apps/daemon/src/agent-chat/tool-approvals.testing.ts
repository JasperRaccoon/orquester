import type { ToolApprovalClock } from "./tool-approvals.ts";

/** A clock the test advances by hand: no sleeps. */
export class FakeApprovalClock implements ToolApprovalClock {
  private t = Date.parse("2026-10-15T10:00:00.000Z");
  private timers = new Map<number, { at: number; fn: () => void }>();
  private next = 1;
  now(): number {
    return this.t;
  }
  setTimer(fn: () => void, ms: number): unknown {
    const id = this.next++;
    this.timers.set(id, { at: this.t + ms, fn });
    return id;
  }
  clearTimer(handle: unknown): void {
    this.timers.delete(handle as number);
  }
  advance(ms: number): void {
    this.t += ms;
    for (const [id, timer] of [...this.timers]) {
      if (timer.at <= this.t) {
        this.timers.delete(id);
        timer.fn();
      }
    }
  }
  get armed(): number {
    return this.timers.size;
  }
}
