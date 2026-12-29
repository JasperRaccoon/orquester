import type { Clock } from "./contracts.ts";

/** The wall clock and real timers, which do not keep the daemon alive. */
export const realClock: Clock = {
  now: () => new Date(),
  setTimeout(fn, ms) {
    const timer = setTimeout(fn, Math.max(0, Math.min(ms, 2 ** 31 - 1)));
    timer.unref?.();
    return { cancel: () => clearTimeout(timer) };
  }
};
