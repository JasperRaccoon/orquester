/**
 * Run one unary request that `signal` can cancel. An already-aborted signal rejects the way the web
 * `fetch` path does (it throws signal.reason, a DOMException "AbortError" by default) before anything
 * reaches IPC; a later abort calls `abort` with the id the request went out under, and the request it
 * cuts rejects with signal.reason too, not with the connection error the main process reports.
 */
export async function withRequestAbort<T>(
  signal: AbortSignal | undefined,
  abort: (requestId: string) => void,
  run: (requestId: string | undefined) => Promise<T>
): Promise<T> {
  if (!signal) return run(undefined);
  signal.throwIfAborted();
  const requestId = crypto.randomUUID();
  const onAbort = () => abort(requestId);
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    return await run(requestId);
  } catch (error) {
    signal.throwIfAborted();
    throw error;
  } finally {
    signal.removeEventListener("abort", onAbort);
  }
}
