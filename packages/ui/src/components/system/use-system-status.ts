import { useCallback, useEffect, useRef, useState } from "react";
import type { ApiClient } from "../../lib/api-client";
import type { SystemPortsResponse, SystemProcessesResponse, SystemResourcesResponse } from "@orquester/api";
import type { AgentHostStatusResponse } from "@orquester/api/agent-chat";
import { usePollWhileActive } from "../../hooks";
import { useApi } from "../../context/orquester-context";
import { errorText } from "../../lib/error-text";
import { useAppStore } from "../../store/app";

/**
 * Poll interval for every System surface. The daemon serves `/api/system/*` from
 * a ~2–2.5 s cache, so anything faster only burns wakeups; anything slower makes
 * the top-bar chip feel frozen. `usePollWhileActive` already skips ticks while
 * the document is hidden, and `active` is false whenever the surface is closed —
 * there is no background poller.
 */
export const SYSTEM_POLL_MS = 3000;

export interface SystemPoll<T> {
  /** Last good payload; kept across a failed tick so the panel doesn't flicker. */
  data: T | null;
  /** Message for the most recent failed read, cleared by the next good one. */
  error: string | null;
  /** True until the first read settles. */
  loading: boolean;
  /** The daemon has no such route (older build) — polling has stopped. */
  unavailable: boolean;
  refresh: () => void;
}

/** HTTP status of a thrown API error, or null. */
export function statusOf(error: unknown): number | null {
  const status = (error as { status?: unknown } | null | undefined)?.status;
  return typeof status === "number" ? status : null;
}

/**
 * The daemon refused the request's credential (401) or locked it out (the bearer lockout's 429,
 * `TOO_MANY_ATTEMPTS`; any other 429 says nothing about the credential).
 */
function refusedCredential(error: unknown): boolean {
  const status = statusOf(error);
  if (status === 401) return true;
  return status === 429 && (error as { body?: { code?: unknown } | null }).body?.code === "TOO_MANY_ATTEMPTS";
}

/** What one daemon answered so far; `stopped` once asking it again is useless. */
interface Reading<T> extends Pick<SystemPoll<T>, "data" | "error" | "unavailable"> {
  api: ApiClient;
  stopped: boolean;
}

function nothingRead<T>(api: ApiClient): Reading<T> {
  return { api, data: null, error: null, unavailable: false, stopped: false };
}

/**
 * One visibility-gated poller. `load` is read through a ref so callers may pass
 * an inline lambda; an in-flight read suppresses the next tick, so a slow host
 * can never queue requests behind itself. `stopWhen` retires the timer for good
 * on a terminal answer — an off-Linux daemon answers `supported: false` forever,
 * and re-asking it every 3 s buys nothing. A refused credential (401/429) stops
 * it too: re-sending a dead token every 3 s only feeds the daemon's lockout. The
 * store is told, so the owner is asked to sign in. What was read, and why polling
 * stopped, belongs to one `api`: a new sign-in or server starts over.
 */
function usePolledResource<T>(
  api: ApiClient,
  active: boolean,
  load: (signal: AbortSignal) => Promise<T>,
  stopWhen: (value: T) => boolean
): SystemPoll<T> {
  const loadRef = useRef(load);
  loadRef.current = load;

  const [reading, setReading] = useState<Reading<T>>(() => nothingRead(api));
  const [loading, setLoading] = useState(false);
  const apiRef = useRef(api);
  apiRef.current = api;
  const inFlight = useRef(false);
  const controller = useRef<AbortController | null>(null);
  const stopWhenRef = useRef(stopWhen);
  stopWhenRef.current = stopWhen;

  const run = useCallback(() => {
    if (inFlight.current) {
      return;
    }
    inFlight.current = true;
    const requestApi = apiRef.current;
    const ctl = new AbortController();
    controller.current = ctl;
    setLoading(true);
    loadRef.current(ctl.signal)
      .then((next) => {
        if (ctl.signal.aborted) {
          return;
        }
        setReading({ ...nothingRead(requestApi), data: next, stopped: stopWhenRef.current(next) });
      })
      .catch((err: unknown) => {
        if (ctl.signal.aborted) {
          return;
        }
        // A 404 means this daemon predates the route: stop polling rather than
        // hammer it every 3 s for something it will never serve.
        const missing = statusOf(err) === 404;
        const refused = refusedCredential(err);
        if (refused) {
          useAppStore.getState().credentialRefused(requestApi, err);
        }
        setReading((previous) => {
          const base = previous.api === requestApi ? previous : nothingRead<T>(requestApi);
          return {
            ...base,
            error: errorText(err),
            unavailable: base.unavailable || missing,
            stopped: base.stopped || missing || refused
          };
        });
      })
      .finally(() => {
        // Another server's read has taken over: the flags are its own.
        if (controller.current && controller.current !== ctl) {
          return;
        }
        inFlight.current = false;
        // Also after an abort: one that lands between the read settling and this
        // callback must not leave the spinner running forever.
        setLoading(false);
      });
  }, []);

  const { data, error, unavailable, stopped } = reading.api === api ? reading : nothingRead<T>(api);
  const polling = active && !stopped;

  useEffect(() => {
    if (!polling) {
      return;
    }
    run();
    return () => {
      // Leaving the surface drops the in-flight read too — its result would only
      // land in state nobody is looking at.
      controller.current?.abort();
      controller.current = null;
      inFlight.current = false;
    };
  }, [api, polling, run]);

  usePollWhileActive(polling, run, SYSTEM_POLL_MS);

  return { data, error, loading, unavailable, refresh: run };
}

/** True while the active daemon is reachable — nothing polls a dead transport. */
export function useSystemPollEnabled(surfaceVisible: boolean): boolean {
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  return surfaceVisible && connected;
}

/** Host gating is permanent for the life of a daemon: stop asking once refused. */
const unsupported = (value: { supported: boolean }): boolean => !value.supported;

export function useSystemResources(active: boolean): SystemPoll<SystemResourcesResponse> {
  const api = useApi();
  return usePolledResource(api, active, (signal) => api.systemResources(signal), unsupported);
}

export function useSystemProcesses(active: boolean): SystemPoll<SystemProcessesResponse> {
  const api = useApi();
  return usePolledResource(api, active, (signal) => api.systemProcesses(signal, "host"), unsupported);
}

/** The agent host and a deploy's pending restart (`GET /api/agent-host/status`); never terminal. */
export function useAgentHostStatus(active: boolean): SystemPoll<AgentHostStatusResponse> {
  const api = useApi();
  return usePolledResource(api, active, (signal) => api.agentHostStatus(signal), () => false);
}

export function useSystemPorts(active: boolean): SystemPoll<SystemPortsResponse> {
  const api = useApi();
  return usePolledResource(api, active, (signal) => api.systemPorts(signal), unsupported);
}
