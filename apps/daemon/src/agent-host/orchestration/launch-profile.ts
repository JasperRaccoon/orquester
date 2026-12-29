/**
 * Agent host — the refresh of a profile thread's launch before every provider-session start
 * (`daemonRoutesForHost.threadLaunchProfile`).
 *
 * The daemon answers the profile's CURRENT prepared version and the launch fields its agent's
 * contribution derives from it, so an edited profile applies at the next start (resume, crash
 * restart, a host restart's rehydrate) and a version the daemon's GC removed never fails one. The
 * orchestrator rewrites `launch.json` from the answer before it starts the session.
 *
 * {@link createDaemonLaunchProfileClient} never throws and never hangs: an unreachable daemon, a
 * 5xx, a timeout, an unreadable answer or a daemon that predates the route (its generic 404) is
 * `unavailable`, and the orchestrator then launches from the persisted profile only if its
 * manifest still validates — and appends a `runtime.warning` row saying so (an edit made since that
 * version does not apply to this start) — never Global.
 */

import {
  daemonRoutesForHost,
  type ThreadLaunchProfileRequest,
  type ThreadLaunchProfileResponse
} from "../host-protocol.ts";
import { postToDaemon } from "../daemon-request.ts";
import { launchConfigFromRequest, parseHostThreadProfile } from "./launch-config.ts";

export type LaunchProfileAnswer =
  /** The launch to start with (already validated field-wise). */
  | { kind: "launch"; launch: ThreadLaunchProfileResponse }
  /** The daemon refused: the start fails with `message` (never Global). */
  | { kind: "refused"; code: string; message: string }
  /** The daemon could not be asked; `reason` is for the log. */
  | { kind: "unavailable"; reason: string };

/** `context.accountId`: the account the thread's head names (`ThreadLaunchProfileRequest.accountId`). */
export type FetchLaunchProfile = (
  threadId: string,
  profileId: string,
  context?: { accountId: string }
) => Promise<LaunchProfileAnswer>;

/** The longest a session start waits for the daemon's answer (a preparation may run first). */
export const LAUNCH_PROFILE_TIMEOUT_MS = 120_000;

const MAX_RESPONSE_BYTES = 4 * 1024 * 1024;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The daemon's 200 answer, field-wise; null when it is not one. */
export function parseLaunchProfileResponse(value: unknown): ThreadLaunchProfileResponse | null {
  if (!isRecord(value)) return null;
  let profile: ThreadLaunchProfileResponse["profile"];
  if (value.profile === null) {
    profile = null;
  } else {
    const parsed = parseHostThreadProfile(value.profile);
    if (parsed === undefined) return null;
    profile = parsed;
  }
  const fields = launchConfigFromRequest({
    ...(isRecord(value.launchEnv) ? { launchEnv: value.launchEnv as Record<string, string> } : {}),
    ...(Array.isArray(value.unsetEnv) ? { unsetEnv: value.unsetEnv as string[] } : {}),
    ...(typeof value.homePath === "string" ? { homePath: value.homePath } : {}),
    ...(isRecord(value.serverPool) ? { serverPool: value.serverPool as never } : {})
  });
  const fallback = isRecord(value.fallback) &&
    typeof value.fallback.previousProfileId === "string" &&
    typeof value.fallback.notice === "string" &&
    value.fallback.notice.length > 0
    ? { previousProfileId: value.fallback.previousProfileId, notice: value.fallback.notice.slice(0, 500) }
    : undefined;
  return { ...fields, profile, ...(fallback ? { fallback } : {}) };
}

const UNANSWERED = {
  "too-large": "the daemon's answer was too large",
  "cut-off": "the daemon's answer was cut off",
  timeout: "the daemon did not answer in time",
  aborted: "the call was given up"
};

/** `POST daemonRoutesForHost.threadLaunchProfile` with the host's bearer. Never throws. */
export function createDaemonLaunchProfileClient(options: {
  socketPath: () => string;
  token: string;
  timeoutMs?: number;
}): FetchLaunchProfile {
  return async (threadId, profileId, context) => {
    const answer = await postToDaemon({
      socketPath: options.socketPath(),
      token: options.token,
      path: daemonRoutesForHost.threadLaunchProfile,
      payload: {
        threadId,
        profileId,
        ...(context !== undefined ? { accountId: context.accountId } : {})
      } satisfies ThreadLaunchProfileRequest,
      maxBytes: MAX_RESPONSE_BYTES,
      timeoutMs: options.timeoutMs ?? LAUNCH_PROFILE_TIMEOUT_MS
    });
    if (answer.kind === "unreachable") return { kind: "unavailable", reason: answer.message };
    if (answer.kind !== "answer") return { kind: "unavailable", reason: UNANSWERED[answer.kind] };
    const { status, body } = answer;
    if (status === 200) {
      const launch = parseLaunchProfileResponse(body);
      return launch ? { kind: "launch", launch } : { kind: "unavailable", reason: "the daemon's answer did not read" };
    }
    // A refusal names its code; a 404 without one is a daemon that predates the route.
    if (status >= 400 && status < 500 && status !== 401 && isRecord(body) && typeof body.code === "string" && typeof body.message === "string") {
      return { kind: "refused", code: body.code, message: body.message };
    }
    return { kind: "unavailable", reason: `the daemon answered ${status}` };
  };
}
