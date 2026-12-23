/**
 * The Devices fleet view's header in the top bar (in the project's place while it shows), with the way
 * back out. It shows only while the Device simulators plugin is on.
 */

import React from "react";
import { TabletSmartphone, X } from "lucide-react";

import { isActiveDeviceLease } from "@orquester/api";

import { cn } from "../../lib/cn";
import { useDevicesEnabled, useDevicesState } from "../../lib/devices/hooks";
import { useAppStore } from "../../store/app";
import { Badge, IconButton } from "../ui";

/** How many devices are leased now (the header's count). */
function useActiveLeaseCount(): number {
  return useDevicesState((state) => state.leases?.filter(isActiveDeviceLease).length ?? 0);
}

/** The top bar's header while the fleet view shows: its title and count, and the way back. */
export const DevicesFleetHeader: React.FC = () => {
  const close = useAppStore((s) => s.closeDevicesFleet);
  const count = useActiveLeaseCount();
  return (
    <div className="flex min-w-0 items-center gap-1">
      <span className="flex min-w-0 items-center gap-2 px-1 text-ui font-medium text-neutral-100">
        <TabletSmartphone size={15} aria-hidden className="shrink-0 text-neutral-400" />
        Devices
        {count > 0 ? (
          <Badge aria-label={`${count} leased`}>{count}</Badge>
        ) : null}
      </span>
      <div className="app-no-drag">
        <IconButton label="Close Devices" onClick={close}>
          <X size={15} />
        </IconButton>
      </div>
    </div>
  );
};
