// Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): packages/client-runtime/src/device/duoControl.ts
/**
 * The iPhone Duo's hinge commands: one at a time, each waiting for the simulator's answer, with only
 * the newest waiting behind it (a pinch sends an angle per wheel event).
 */

import type { DeviceOrientation, DuoPose } from "./types.ts";

export type DuoCommand =
  | { readonly control: "angle"; readonly value: number }
  | { readonly control: "pose"; readonly value: DuoPose }
  /** Which way the phone lies: `faceup` hands over to the inner display, `facedown` to the cover. */
  | { readonly control: "physical"; readonly value: "faceup" | "facedown" }
  | { readonly control: "orientation"; readonly value: DeviceOrientation };

export interface DuoControlState {
  /** The newest command the device has not confirmed. */
  readonly requested: DuoCommand | null;
  /** Why the last command did not happen. */
  readonly error: string | null;
}

export const IDLE_DUO_CONTROL: DuoControlState = { requested: null, error: null };

const REPLY_TIMEOUT_MS = 5_000;

export function createDuoControl(options: {
  /** False when the command cannot be sent now. */
  readonly send: (requestId: number, command: DuoCommand) => boolean;
  readonly onChange: (state: DuoControlState) => void;
}) {
  let nextId = 1;
  let active: { requestId: number; command: DuoCommand } | null = null;
  let queued: DuoCommand | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const clear = (error: string | null = null) => {
    if (timer) clearTimeout(timer);
    timer = null;
    active = null;
    queued = null;
    options.onChange({ requested: null, error });
  };
  const publish = () => options.onChange({ requested: queued ?? active?.command ?? null, error: null });
  const drain = () => {
    if (active || !queued) return;
    active = { requestId: nextId++, command: queued };
    queued = null;
    timer = setTimeout(() => clear("The device didn't answer."), REPLY_TIMEOUT_MS);
    publish();
    if (!options.send(active.requestId, active.command)) clear("The device can't take that now.");
  };

  return {
    enqueue(command: DuoCommand): void {
      queued = command;
      if (active) publish();
      else drain();
    },
    receive(reply: { readonly requestId: number; readonly ok: boolean; readonly error?: string }): void {
      if (!active || reply.requestId !== active.requestId) return;
      if (!reply.ok) {
        clear(reply.error ?? "The device refused that.");
        return;
      }
      if (timer) clearTimeout(timer);
      timer = null;
      active = null;
      if (queued) drain();
      else publish();
    },
    /** Forget every command (the connection ended). */
    clear: () => clear()
  };
}
