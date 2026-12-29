/** How many calls may wait for a slot, and what one more is refused with. */
export interface WaitingCap {
  readonly max: number;
  refusal(): Error;
}

/**
 * A counting semaphore: a freed slot passes straight to the next waiter, first come first served,
 * and waits honour an abort signal. Without a `cap` any number wait.
 */
export class SlotGate {
  private active = 0;
  private readonly waiters: Array<() => void> = [];

  constructor(
    private readonly limit: number,
    private readonly cap?: WaitingCap
  ) {}

  /** Resolves with what frees the slot (harmless to call again); rejects with the signal's reason. */
  async enter(signal: AbortSignal): Promise<() => void> {
    signal.throwIfAborted();
    if (this.active < this.limit) {
      this.active += 1;
    } else {
      if (this.cap && this.waiters.length >= this.cap.max) throw this.cap.refusal();
      await new Promise<void>((resolve, reject) => {
        const onAbort = (): void => {
          const index = this.waiters.indexOf(handOver);
          if (index !== -1) this.waiters.splice(index, 1);
          reject(signal.reason);
        };
        const handOver = (): void => {
          signal.removeEventListener("abort", onAbort);
          resolve();
        };
        this.waiters.push(handOver);
        signal.addEventListener("abort", onAbort, { once: true });
      });
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const next = this.waiters.shift();
      if (next) next();
      else this.active -= 1;
    };
  }
}
