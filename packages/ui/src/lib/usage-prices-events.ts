// The connected daemon's model prices changed (the price editor saved): every view of usage cost
// — the Usage view and the top-bar popover — refetches, since the daemon reprices all history.

import { listenerSet } from "./listeners";

const listeners = listenerSet();

export const onUsagePricesChanged = listeners.subscribe;

export function emitUsagePricesChanged(): void {
  listeners.emit();
}
