/**
 * Agent host — the forwarder: one session-tool call, sent to the daemon's
 * socket-only route (`daemonRoutesForHost.sessionToolCall`) and answered with
 * the `CallToolResult` the daemon's handler built.
 *
 * It never throws and never hangs on a dead daemon: a socket that refuses or
 * vanishes (a deploy restarting the daemon) is the agent-facing error result
 * "Orquester is restarting; retry in a few seconds.". Cancelling the call
 * (`signal`) drops the connection, which the daemon's route turns into the
 * handler's own abort. There is deliberately no response deadline: a wait
 * tool answers late, and its own bound is the tool's business.
 */

import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";

import {
  cancelledResult,
  daemonUnavailableResult,
  errorResult
} from "../../session-tools/results.ts";
import {
  daemonRoutesForHost,
  type SessionToolCallRequest,
  type SessionToolsManifest,
  type SessionToolsManifestRequest
} from "../host-protocol.ts";
import { postToDaemon } from "../daemon-request.ts";

/** The most of a daemon answer read back: room for an image result. */
const MAX_RESPONSE_BYTES = 32 * 1024 * 1024;

export interface DaemonForwarderOptions {
  /** The daemon's unix socket, read per call. */
  socketPath: () => string;
  /** The agent host's own token — the daemon checks it. */
  token: string;
}

export type ForwardSessionToolCall = (
  call: SessionToolCallRequest,
  signal: AbortSignal
) => Promise<CallToolResult>;

function isCallToolResult(value: unknown): value is CallToolResult {
  return (
    value !== null &&
    typeof value === "object" &&
    Array.isArray((value as { content?: unknown }).content)
  );
}

/** The `{code, message}` a daemon refusal carries, as text the agent can read. */
function refusal(status: number, body: unknown): CallToolResult {
  if (status === 503) return daemonUnavailableResult();
  // A route-miss from a daemon that predates the route, or a crash, carries neither: the defaults say enough.
  const { code, message } = (body ?? {}) as { code?: unknown; message?: unknown };
  return errorResult(
    typeof code === "string" ? code : status === 404 ? "THREAD_NOT_FOUND" : status === 401 ? "UNAUTHORIZED" : "UNAVAILABLE",
    typeof message === "string" ? message : `The daemon refused the call (HTTP ${status}).`
  );
}

export function createDaemonForwarder(options: DaemonForwarderOptions): ForwardSessionToolCall {
  return async (call, signal) => {
    if (signal.aborted) return cancelledResult();
    const answer = await postToDaemon({
      socketPath: options.socketPath(),
      token: options.token,
      path: daemonRoutesForHost.sessionToolCall,
      payload: call,
      maxBytes: MAX_RESPONSE_BYTES,
      signal
    });
    if (answer.kind === "aborted") return cancelledResult();
    if (answer.kind === "too-large") return errorResult("RESULT_TOO_LARGE", "The tool's result was too large to return.");
    if (answer.kind !== "answer") return daemonUnavailableResult();
    if (answer.status !== 200) return refusal(answer.status, answer.body);
    return isCallToolResult(answer.body) ? answer.body : errorResult("INTERNAL", "The daemon answered with no result.");
  };
}

// ---------------------------------------------------------------------------
// The manifest
// ---------------------------------------------------------------------------

/** What the daemon said about a thread's manifest. */
export type ManifestAnswer =
  /**
   * `current: false` — the socket it came from is no longer the one the host names now (the daemon
   * moved during the read): usable, but its epoch is not taken as the live one.
   */
  | { kind: "manifest"; manifest: SessionToolsManifest; current?: boolean }
  /** A daemon from before the manifest route (its route-miss 404): advertise the legacy definitions. */
  | { kind: "legacy" }
  /** The daemon has no chat tab for the thread. */
  | { kind: "no-thread" }
  /** Down, restarting, refusing, or an unreadable answer. */
  | { kind: "unavailable" };

export type FetchSessionToolsManifest = (threadId: string) => Promise<ManifestAnswer>;

/** The longest a session start waits for its manifest before it uses the fallback set. */
export const MANIFEST_TIMEOUT_MS = 10_000;

/** A manifest from the daemon. */
function parseManifest(value: unknown): SessionToolsManifest | null {
  if (value === null || typeof value !== "object") return null;
  const { tools, instructions, deny, seq, epoch } = value as Record<string, unknown>;
  const strings = (list: unknown): list is string[] => Array.isArray(list) && list.every((item) => typeof item === "string");
  if (!strings(tools) || typeof instructions !== "string" || !strings(deny)) return null;
  return { tools, instructions, deny, ...(typeof seq === "number" && Number.isFinite(seq) ? { seq } : {}), ...(typeof epoch === "string" && epoch.length <= 128 ? { epoch } : {}) };
}

/** `POST daemonRoutesForHost.sessionToolsManifest` with the host's bearer. Never throws. */
export function createDaemonManifestClient(options: DaemonForwarderOptions & { timeoutMs?: number }): FetchSessionToolsManifest {
  return async (threadId) => {
    const socketPath = options.socketPath();
    const answer = await postToDaemon({
      socketPath,
      token: options.token,
      path: daemonRoutesForHost.sessionToolsManifest,
      payload: { threadId, purpose: "launch" } satisfies SessionToolsManifestRequest,
      maxBytes: MAX_RESPONSE_BYTES,
      timeoutMs: options.timeoutMs ?? MANIFEST_TIMEOUT_MS
    });
    if (answer.kind !== "answer") return { kind: "unavailable" };
    if (answer.status === 404) {
      // Our own refusal names the code; anything else is a daemon without the route.
      const code = (answer.body as { code?: unknown } | null)?.code;
      return code === "THREAD_NOT_FOUND" ? { kind: "no-thread" } : { kind: "legacy" };
    }
    const manifest = answer.status === 200 ? parseManifest(answer.body) : null;
    if (manifest === null) return { kind: "unavailable" };
    return { kind: "manifest", manifest, ...(options.socketPath() !== socketPath ? { current: false } : {}) };
  };
}
