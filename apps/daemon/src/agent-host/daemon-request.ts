/**
 * Agent host — one POST to the daemon's unix socket with the host's own bearer. It never rejects for
 * a daemon that is down, restarting or slow: each way a call can end is a {@link DaemonAnswer}.
 */

import { request as httpRequest } from "node:http";

import { agentHostAuthValue } from "./host-protocol.ts";

export type DaemonAnswer =
  /** The whole answer; `body` is its JSON, null when it is empty or does not read. */
  | { kind: "answer"; status: number; body: unknown }
  | { kind: "too-large" }
  | { kind: "cut-off" }
  | { kind: "timeout" }
  | { kind: "aborted" }
  /** No daemon at the socket, or it went away before it answered. */
  | { kind: "unreachable"; message: string };

export interface DaemonRequest {
  socketPath: string;
  token: string;
  /** One of `daemonRoutesForHost`. */
  path: string;
  payload: unknown;
  /** The most of the answer read back. */
  maxBytes: number;
  /** Absent: no deadline. */
  timeoutMs?: number;
  /** Aborting drops the connection; a call already aborted sends nothing. */
  signal?: AbortSignal;
}

export function postToDaemon(options: DaemonRequest): Promise<DaemonAnswer> {
  const { signal, timeoutMs } = options;
  return new Promise((resolve) => {
    if (signal?.aborted) {
      resolve({ kind: "aborted" });
      return;
    }
    const payload = JSON.stringify(options.payload);
    // The first settle counts.
    const settle = (answer: DaemonAnswer): void => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", onAbort);
      resolve(answer);
    };
    const req = httpRequest(
      {
        socketPath: options.socketPath,
        // No keep-alive pool: a socket pooled from a daemon that has since
        // restarted would fail the next call for nothing.
        agent: false,
        path: options.path,
        method: "POST",
        headers: {
          host: "daemon.localhost",
          authorization: agentHostAuthValue(options.token),
          "content-type": "application/json",
          "content-length": String(Buffer.byteLength(payload))
        }
      },
      (res) => {
        const chunks: Buffer[] = [];
        let received = 0;
        res.on("data", (chunk: Buffer) => {
          received += chunk.length;
          if (received > options.maxBytes) {
            settle({ kind: "too-large" });
            res.destroy();
            return;
          }
          chunks.push(chunk);
        });
        res.on("error", () => settle({ kind: "cut-off" }));
        res.on("end", () => {
          let body: unknown = null;
          try {
            body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
          } catch {
            // Null: the caller judges the status alone.
          }
          settle({ kind: "answer", status: res.statusCode ?? 502, body });
        });
      }
    );
    const giveUp = (kind: "timeout" | "aborted"): void => {
      settle({ kind });
      req.destroy();
    };
    const onAbort = (): void => giveUp("aborted");
    signal?.addEventListener("abort", onAbort, { once: true });
    const timer = timeoutMs === undefined ? undefined : setTimeout(() => giveUp("timeout"), timeoutMs).unref();
    // ECONNREFUSED / ENOENT (no daemon), ECONNRESET / socket hang up (it died mid-call).
    req.on("error", (error) => settle({ kind: "unreachable", message: error.message }));
    req.end(payload);
  });
}
