/**
 * Devices — what the Device panel itself did on each lease (buttons, gestures, screenshots, control
 * changes), for the action log beside the daemon's rows. In memory only, capped per lease, and
 * cleared on a connection switch with the rest of the devices state.
 */

import { useSyncExternalStore } from "react";

import type { LocalDeviceAction } from "../../components/device/action-log.logic";
import { listenerSet } from "../listeners";

const LIMIT = 100;
let byLease: Readonly<Record<string, readonly LocalDeviceAction[]>> = {};
const listeners = listenerSet();
let counter = 0;
const EMPTY: readonly LocalDeviceAction[] = [];

/** Log one panel action, at the current time. */
export function logLocalDeviceAction(leaseId: string, summary: string, options: { ok?: boolean; error?: string } = {}): void {
  counter += 1;
  const entry: LocalDeviceAction = {
    id: `${Date.now().toString(36)}-${counter}`,
    leaseId,
    at: new Date().toISOString(),
    summary,
    ok: options.ok ?? true,
    ...(options.error ? { error: options.error } : {})
  };
  byLease = { ...byLease, [leaseId]: [...(byLease[leaseId] ?? EMPTY), entry].slice(-LIMIT) };
  listeners.emit();
}

export function localDeviceActions(leaseId: string): readonly LocalDeviceAction[] {
  return byLease[leaseId] ?? EMPTY;
}

export function resetLocalDeviceActions(): void {
  byLease = {};
  listeners.emit();
}

export function useLocalDeviceActions(leaseId: string | null | undefined): readonly LocalDeviceAction[] {
  const snapshot = () => (leaseId ? localDeviceActions(leaseId) : EMPTY);
  return useSyncExternalStore(listeners.subscribe, snapshot, snapshot);
}
