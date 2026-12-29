// `ManualClock` for the agent block's tests (and the engine's / e2e builders'): time moves only
// when a test says so, so no test sleeps. `drive(promise)` runs a scenario to its end by flushing
// pending promise work and, whenever everything is waiting on a timer, jumping to the next one.

import { flush, ManualClock } from "../../testing/fakes.ts";

/** `FakeClock.drive`'s limits. */
const MAX_STEPS = 100_000;
const MAX_MS = 30 * 24 * 60 * 60_000;

export class FakeClock extends ManualClock {
  constructor(start: number | string = "2026-09-28T12:00:00.000Z") {
    super(start);
  }

  /** A promise that resolves after `ms` of fake time. */
  sleep(ms: number): Promise<void> {
    return new Promise((resolve) => this.setTimeout(resolve, ms));
  }

  /** The machine sleeps for `ms`: the wall clock goes on, no timer does. */
  suspend(ms: number): void {
    this.current += ms;
    for (const timer of this.timers) timer.at += ms;
  }

  /**
   * Run until `promise` settles: flush, and when nothing is left but timers, jump to the next one.
   * Throws when the promise can never settle (no timer left) or after `MAX_STEPS` jumps or `MAX_MS` of fake time.
   */
  async drive<T>(promise: Promise<T>): Promise<T> {
    let settled = false;
    let value: T | undefined;
    let error: unknown;
    let failed = false;
    promise.then((v) => { settled = true; value = v; }, (e) => { settled = true; failed = true; error = e; });
    const start = this.current;
    for (let step = 0; ; step += 1) {
      await flush(8);
      if (settled) break;
      const next = this.nextTimer();
      if (!next) throw new Error("FakeClock.drive: the scenario is stuck — nothing pending and no timer left");
      if (step >= MAX_STEPS || next.at - start > MAX_MS) throw new Error("FakeClock.drive: gave up (too many steps or too much fake time)");
      this.fireDue(next.at);
    }
    if (failed) throw error;
    return value as T;
  }
}
