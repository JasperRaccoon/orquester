/**
 * A device tool's chat row extras: **Show device**, which brings the Device
 * panel up on the lease the call used, and the thumbnail of a screenshot the daemon kept (loaded
 * from the authenticated screenshot route with a query token, like a desktop socket). The app's
 * chat host hands them to the timeline's tool rows (`ChatHost.deviceRows`).
 */

import React from "react";
import { Smartphone } from "lucide-react";

import { ScreenshotThumb } from "../ui/screenshot-thumb";

import { deviceRoutes, type DeviceLeaseSummary, type DeviceToolReference } from "@orquester/api";

import { cn } from "../../lib/cn";
import { useDevicesEnabled, useDevicesState } from "../../lib/devices/hooks";
import { showDeviceInPanel } from "../../lib/devices/panel-focus";
import { useAppStore } from "../../store/app";

/** The live lease a reference names (by lease id, else by device key), or undefined once released. */
function leaseOf(leases: readonly DeviceLeaseSummary[] | null, link: DeviceToolReference): DeviceLeaseSummary | undefined {
  if (!leases) return undefined;
  return link.leaseId ? leases.find((lease) => lease.id === link.leaseId) : leases.find((lease) => lease.key === link.device);
}

/** The device's name as the devices store knows it (a primitive, so a row re-renders only when it changes). */
export function useDeviceLinkName(link: DeviceToolReference | undefined): string | undefined {
  return useDevicesState((state) => {
    if (!link || link.name) return undefined;
    const lease = leaseOf(state.leases, link);
    return lease ? lease.name || undefined : undefined;
  });
}

/** "Show device": the Device panel on that lease; disabled once the lease ended. */
export function DeviceShowButton({ link, sessionId }: { link: DeviceToolReference; sessionId: string | undefined }): React.ReactElement | null {
  const enabled = useDevicesEnabled();
  const lease = useDevicesState((state) => leaseOf(state.leases, link));
  if (!enabled) return null;
  const threadId = lease?.threadId ?? sessionId;
  const live = lease !== undefined && threadId !== undefined;
  return (
    <button
      type="button"
      data-device-link={link.device}
      disabled={!live}
      onClick={(event) => {
        event.stopPropagation();
        if (lease && threadId) showDeviceInPanel({ threadId, leaseId: lease.id });
      }}
      onKeyDown={(event) => event.stopPropagation()}
      title={live ? `Show ${lease.name || "the device"} in the Device panel` : "That device was released"}
      className={cn(
        "inline-flex shrink-0 items-center gap-1 rounded px-1 text-micro text-neutral-400 transition-colors coarse:min-h-8 coarse:px-2",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        live ? "can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-100" : "cursor-default text-neutral-600"
      )}
    >
      <Smartphone size={11} strokeWidth={1.8} aria-hidden className="shrink-0" />
      <span>Show device</span>
    </button>
  );
}

/** A kept screenshot's thumbnail under the row; nothing off HTTP (no media URL). */
export function DeviceScreenshotThumb({ link, name }: { link: DeviceToolReference; name: string | undefined }): React.ReactElement | null {
  const api = useAppStore((state) => state.api);
  const { leaseId, screenshotId } = link;
  const url = React.useMemo(
    () => (api && leaseId && screenshotId ? api.deviceImageUrl(deviceRoutes.screenshot(leaseId, screenshotId)) : null),
    [api, leaseId, screenshotId]
  );
  if (!url) return null;
  const label = `Screenshot of ${name ?? link.name ?? "the device"}`;
  return <ScreenshotThumb url={url} label={label} maxWidthClass="max-w-[min(92vw,56rem)]" />;
}
