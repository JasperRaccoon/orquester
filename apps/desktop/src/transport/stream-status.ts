/**
 * A bridge stream ended. `status` (a bridge value, so checked) is the error status the daemon
 * answered instead of a stream: an integer of 400 or more is reported to `onError` first — a 401
 * tells a chat stream to stop retrying a revoked token. Anything else is a plain end: a clean one,
 * or a stream the daemon cut (a revocation, a restart).
 */
export function endBridgeStream(status: unknown, handlers: { onEnd(): void; onError?(error: unknown): void }): void {
  if (typeof status === "number" && Number.isInteger(status) && status >= 400) {
    handlers.onError?.(Object.assign(new Error(`The stream failed with status ${status}.`), { status }));
  }
  handlers.onEnd();
}

/** The bridge's channels for one kind of stream (`orquester:stream:*` or `orquester:http-stream:*`). */
interface BridgeStreamChannels {
  onData(cb: (payload: { streamId: string; chunk: string }) => void): () => void;
  onEnd(cb: (payload: { streamId: string; status?: unknown }) => void): () => void;
  open(streamId: string): void;
  close(streamId: string): void;
}

/** Open a stream under an id of its own and hand its chunks and its single end to `handlers`, until it is closed. */
export function openBridgeStream(
  channels: BridgeStreamChannels,
  handlers: { onData(chunk: string): void; onEnd(): void; onError?(error: unknown): void }
): { close(): void } {
  const streamId = crypto.randomUUID();
  let closed = false;
  const stop = (): boolean => {
    if (closed) return false;
    closed = true;
    offData();
    offEnd();
    return true;
  };
  const offData = channels.onData(({ streamId: id, chunk }) => {
    if (id === streamId) handlers.onData(chunk);
  });
  const offEnd = channels.onEnd(({ streamId: id, status }) => {
    if (id === streamId && stop()) endBridgeStream(status, handlers);
  });
  channels.open(streamId);
  return {
    close: () => {
      if (stop()) channels.close(streamId);
    }
  };
}
