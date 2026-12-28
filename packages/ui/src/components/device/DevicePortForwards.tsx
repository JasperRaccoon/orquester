/**
 * The Device panel's port forwards: which of the chat's project ports
 * the device reaches on its own `localhost` (Metro is added by the daemon when the device runs on
 * another machine), with Remove and an Add form. Read when the device is ready and after each change;
 * the daemon checks every port.
 */

import React from "react";
import { Loader2, Plus, X } from "lucide-react";

import { DEVICE_METRO_PORT, type DeviceLeaseSummary, type DevicePortForward } from "@orquester/api";

import { boxesErrorText } from "../../lib/boxes/errors";
import { addDeviceForward, loadDeviceForwards, removeDeviceForward, type DeviceForwardsApi } from "../../lib/devices/store";
import { Button } from "../ui/button";
import { Input } from "../ui/input";

/** A port typed in the form: a whole number in range, else null. */
function parsePort(text: string, min: number): number | null {
  const trimmed = text.trim();
  if (!/^\d{1,5}$/.test(trimmed)) return null;
  const port = Number(trimmed);
  return port >= min && port <= 65_535 ? port : null;
}

function forwardLabel(forward: DevicePortForward): string {
  const target = forward.targetPort === forward.devicePort ? "" : ` → ${forward.targetPort}`;
  return `${forward.devicePort}${target}${forward.auto && forward.devicePort === DEVICE_METRO_PORT ? " · Metro" : ""}`;
}

export function DevicePortForwards(props: {
  api: DeviceForwardsApi | null;
  lease: Pick<DeviceLeaseSummary, "id" | "state">;
  onNotice: (text: string, tone?: "info" | "danger") => void;
}): React.ReactElement | null {
  const { api, lease, onNotice } = props;
  const [forwards, setForwards] = React.useState<DevicePortForward[] | null>(null);
  const [adding, setAdding] = React.useState(false);
  const [devicePort, setDevicePort] = React.useState("");
  const [targetPort, setTargetPort] = React.useState("");
  const [saving, setSaving] = React.useState<number | "add" | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const ready = lease.state === "ready";
  const notice = React.useRef(onNotice);
  notice.current = onNotice;

  React.useEffect(() => {
    if (!api || !ready) return undefined;
    const abort = new AbortController();
    loadDeviceForwards(api, lease.id, abort.signal).then(
      (list) => setForwards(list),
      (err) => {
        if (abort.signal.aborted) return;
        // The section stays, so a port can still be added.
        setForwards([]);
        notice.current(boxesErrorText(err), "danger");
      }
    );
    return () => abort.abort();
  }, [api, lease.id, ready]);

  if (!api || !ready || forwards === null) return null;

  const remove = (port: number) => {
    setSaving(port);
    removeDeviceForward(api, lease.id, port)
      .then((list) => setForwards(list))
      .catch((err) => onNotice(boxesErrorText(err), "danger"))
      .finally(() => setSaving(null));
  };

  const add = (event: React.FormEvent) => {
    event.preventDefault();
    const device = parsePort(devicePort, 1024);
    const target = targetPort.trim() === "" ? device : parsePort(targetPort, 1);
    if (device === null) return setError("The device port must be a number from 1024 to 65535.");
    if (target === null) return setError("The project port must be a number from 1 to 65535.");
    setError(null);
    setSaving("add");
    addDeviceForward(api, lease.id, { devicePort: device, targetPort: target })
      .then((list) => {
        setForwards(list);
        setAdding(false);
        setDevicePort("");
        setTargetPort("");
        onNotice(`The device reaches the project's port ${target} at localhost:${device}`);
      })
      .catch((err) => setError(boxesErrorText(err)))
      .finally(() => setSaving(null));
  };

  return (
    <section className="shrink-0 border-t border-neutral-800/70 px-3 py-1" aria-label="Port forwards">
      <div className="flex min-h-7 min-w-0 flex-wrap items-center gap-1.5 text-xs">
        <span className="shrink-0 font-medium text-neutral-300" title="Ports of this chat's project the device reaches on its own localhost">
          Ports
        </span>
        {forwards.map((forward) => (
          <span
            key={forward.devicePort}
            className="inline-flex h-6 items-center rounded bg-neutral-800/70 pl-2 tabular-nums text-neutral-300 coarse:h-9"
            title={`localhost:${forward.devicePort} on the device → the project's port ${forward.targetPort}${forward.auto ? " (added by Orquester)" : ""}`}
          >
            {forwardLabel(forward)}
            <button
              type="button"
              onClick={() => remove(forward.devicePort)}
              disabled={saving !== null}
              aria-label={`Stop forwarding port ${forward.devicePort}`}
              className="ml-0.5 flex h-6 w-6 items-center justify-center rounded text-neutral-500 transition-colors can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:opacity-50 coarse:h-9 coarse:w-9"
            >
              {saving === forward.devicePort ? <Loader2 size={12} className="animate-spin motion-reduce:animate-none" aria-hidden /> : <X size={12} aria-hidden />}
            </button>
          </span>
        ))}
        {!adding ? (
          <Button size="sm" variant="ghost" onClick={() => setAdding(true)} className="fine:h-6 px-1.5 font-normal text-neutral-400">
            <Plus size={13} aria-hidden />
            Add port
          </Button>
        ) : null}
      </div>
      {adding ? (
        <form onSubmit={add} className="pb-2 pt-1 animate-fade-in motion-reduce:animate-none">
          <p className="mb-2 text-xs text-neutral-500">The device opens the project's port at its own localhost.</p>
          <div className="flex flex-wrap items-center gap-2 text-xs text-neutral-400">
            <Input aria-label="Port on the device" inputMode="numeric" placeholder="Device" value={devicePort} onChange={(event) => setDevicePort(event.target.value)} className="w-20 fine:h-7" autoFocus />
            <span>to project port</span>
            <Input aria-label="Port of the project (default: the same)" inputMode="numeric" placeholder="Same" value={targetPort} onChange={(event) => setTargetPort(event.target.value)} className="w-20 fine:h-7" />
            <span className="flex-1" />
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => {
                setAdding(false);
                setError(null);
              }}
            >
              Cancel
            </Button>
            <Button type="submit" size="sm" variant="secondary" disabled={saving !== null}>
              {saving === "add" ? <Loader2 size={13} className="animate-spin motion-reduce:animate-none" aria-hidden /> : null}
              Forward
            </Button>
          </div>
          {error ? (
            <p role="alert" className="mt-1.5 text-xs text-danger [overflow-wrap:anywhere]">
              {error}
            </p>
          ) : null}
        </form>
      ) : null}
    </section>
  );
}
