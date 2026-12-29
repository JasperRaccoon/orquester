/**
 * "Open the run with the gate selected": a gate's push
 * notification, a "Needs you" row and a rail card's "Open run" ask for it;
 * the run view showing that run takes the request once it knows the gate's
 * block, selects it, and the request is gone. One per run: the newest wins.
 * Memory only, no React.
 */

import { listenerSet } from "../listeners";

export interface GateFocusRequest {
  runId: string;
  gateId: string;
}

const pending = new Map<string, string>();
const listeners = listenerSet();

/** Ask the run view of `runId` to select the block of gate `gateId`. */
export function requestGateFocus(request: GateFocusRequest): void {
  if (!request.runId || !request.gateId) return;
  pending.set(request.runId, request.gateId);
  listeners.emit();
}

/** The gate asked for in `runId`, if any (not taken). */
export function pendingGateFocus(runId: string | null | undefined): string | null {
  return runId ? (pending.get(runId) ?? null) : null;
}

/** Take the request for `runId` (it is acted on once). */
export function takeGateFocus(runId: string): string | null {
  const gateId = pending.get(runId) ?? null;
  if (gateId !== null) {
    pending.delete(runId);
    listeners.emit();
  }
  return gateId;
}

export const subscribeGateFocus = listeners.subscribe;

/** A connection switch or a sign-out. */
export function resetGateFocus(): void {
  if (pending.size === 0) return;
  pending.clear();
  listeners.emit();
}
