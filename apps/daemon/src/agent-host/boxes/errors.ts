/**
 * Agent host — the one error a box launch fails with.
 *
 * Its message is what the chat shows: written for the user, naming the box
 * step that failed and what to do. Never a token, never a secret.
 */

import { BOX_DISCONNECTED } from "../../boxes/client/mux.ts";
import { excerpt } from "../../error-text.ts";

export type BoxLaunchErrorCode =
  | "BOX_UNAVAILABLE"
  | "BOX_NOT_CONNECTED"
  | "BOX_SYSTEM_ACCOUNT"
  | "BOX_CLI_INSTALL_FAILED"
  | "BOX_CLI_VERSION"
  | "BOX_TOKEN_UNAVAILABLE"
  /** A real login is at the path a box login would be written to: it is left alone. */
  | "BOX_LOGIN_IN_USE"
  | "BOX_SYNC_FAILED"
  | "BOX_UNSUPPORTED";

export class BoxLaunchError extends Error {
  readonly code: BoxLaunchErrorCode;

  constructor(code: BoxLaunchErrorCode, message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = "BoxLaunchError";
    this.code = code;
  }
}

/** A failure that only says the box's link went away: the daemon's (`BOX_NOT_READY`, `BOX_DISCONNECTED`) or this host's own. */
export function isLinkDrop(error: unknown): boolean {
  const code = (error as { code?: unknown } | null)?.code;
  return code === BOX_DISCONNECTED || code === "BOX_NOT_READY";
}

/** One line of a failure detail, for a user-facing message (no stack, bounded). */
export function describeBoxFailure(error: unknown): string {
  const text = error instanceof Error ? error.message : String(error);
  const line = text.trim().split("\n", 1)[0] ?? "";
  return excerpt(line, 300);
}
