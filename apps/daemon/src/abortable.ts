/** `promise`, or a rejection with `cancelled()` as soon as `signal` aborts; the work behind `promise` goes on, and how it ends is not reported. */
export function abortable<T>(promise: Promise<T>, signal: AbortSignal, cancelled: () => unknown): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(cancelled());
    if (signal.aborted) onAbort();
    else signal.addEventListener("abort", onAbort, { once: true });
    void promise.then(resolve, reject).finally(() => signal.removeEventListener("abort", onAbort));
  });
}
