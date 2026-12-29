/** Runs tasks one at a time per key: each starts once the earlier ones of its key ended, however they ended. */
export class KeyedQueue {
  private readonly tails = new Map<string, Promise<void>>();

  /** Never starts `task` within this call. */
  run<T>(key: string, task: () => Promise<T>): Promise<T> {
    const result = (this.tails.get(key) ?? Promise.resolve()).then(task);
    const tail = result.then(
      () => undefined,
      () => undefined
    );
    this.tails.set(key, tail);
    void tail.then(() => {
      if (this.tails.get(key) === tail) this.tails.delete(key);
    });
    return result;
  }

  /** Whether a task of `key` runs or waits. */
  has(key: string): boolean {
    return this.tails.has(key);
  }

  /** Per key, the end of its last task; none of them rejects. */
  pending(): Promise<void>[] {
    return [...this.tails.values()];
  }

  /** Resolves once no key has a task left, the tasks added meanwhile included. */
  async idle(): Promise<void> {
    while (this.tails.size > 0) await Promise.all(this.pending());
  }
}
