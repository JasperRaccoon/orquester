/**
 * The Devices fleet view: a server-level view, beside Knowledge, of every
 * leased device — grouped under its host's row, each with a ~1 fps thumbnail polled only while
 * on screen — and the pool's header. It reads the devices store (hosts, leases, the pool summary
 * from `devices.pool`, settings, action logs) and loads it once more when it opens before the
 * store did, so a failed load shows here with a retry.
 *
 * The main view mounts it lazily, only while it is open (`MainView.tsx`).
 */

import React from "react";
import { AlertTriangle, Loader2, RotateCw, TabletSmartphone } from "lucide-react";

import type { DeviceLeaseSummary } from "@orquester/api";

import type { ApiClient } from "../../lib/api-client";
import { boxesErrorText } from "../../lib/boxes/errors";
import { useNow } from "../../lib/boxes/hooks";
import { useDevicesLoaded, useDevicesState } from "../../lib/devices/hooks";
import { devicesStore, loadDeviceActions, loadDevices } from "../../lib/devices/store";
import { useAppStore } from "../../store/app";
import { ScreenState } from "../desktop/ScreenState";
import { Button, Skeleton } from "../ui";
import { HostCard, UnknownHostCard } from "./HostCard";
import { LeaseCard } from "./LeaseCard";
import { PoolHeader } from "./PoolHeader";
import { chatRef, costSharers, groupFleet, lastAction, poolView, thumbnailPath } from "./fleet.logic";
import type { ThumbnailDeps } from "./thumbnail-poller";
import type { DeviceThumbnailRequest } from "./use-device-thumbnail";

/** How often uptimes, costs and "ago" times move. */
const CLOCK_MS = 15_000;

const LEASE_GRID = "grid grid-cols-1 gap-1 sm:grid-cols-[repeat(auto-fill,minmax(340px,1fr))]";

export interface DevicesFleetViewProps {
  /** Tests and the dev harness: the thumbnails' clock and fetch. */
  thumbnailDeps?: ThumbnailDeps;
}

type ThumbnailApi = Pick<ApiClient, "deviceHttpRequest">;

/** What a lease's thumbnail polls (its URL and auth headers), or why there is none although it streams. */
function thumbnailOf(api: ThumbnailApi | null, lease: DeviceLeaseSummary): { request: DeviceThumbnailRequest | null; unavailable: string | null } {
  const path = thumbnailPath(lease);
  if (path === null) return { request: null, unavailable: null };
  const request = api ? api.deviceHttpRequest(path) : null;
  return request ? { request, unavailable: null } : { request: null, unavailable: "Thumbnails need a server connection" };
}

const EmptyFleet: React.FC<{ onOpenSettings: () => void }> = ({ onOpenSettings }) => (
  <div className="py-6 short:py-0" data-fleet-empty="">
    <ScreenState
      icon={<TabletSmartphone size={26} strokeWidth={1.5} />}
      title="No devices open"
      description={
        <>
          Open one from a chat's Device panel, or ask an agent to: it calls <code className="font-mono text-xs text-neutral-300">open_device</code>. Each shows here live, under the host it runs on.
        </>
      }
      action={
        <Button variant="secondary" size="sm" onClick={onOpenSettings}>
          Device settings
        </Button>
      }
    />
  </div>
);

/** Two hosts with their devices, in the shape they arrive in. */
const LoadingFleet: React.FC = () => (
  <div role="status" aria-label="Loading devices" className="mx-auto w-full max-w-[1400px] space-y-8 px-3 py-5 md:px-6" data-fleet-loading="">
    {[2, 1].map((devices, index) => (
      <div key={index} className="space-y-3">
        <div className="flex items-center gap-3">
          <Skeleton className="h-9 w-9 rounded-md" />
          <div className="space-y-1.5">
            <Skeleton className="h-3 w-36" />
            <Skeleton className="h-2.5 w-52" />
          </div>
        </div>
        <div className={LEASE_GRID}>
          {Array.from({ length: devices }, (_, item) => (
            <div key={item} className="flex gap-3 p-2">
              <Skeleton className="h-40 w-20 rounded-md" />
              <div className="flex-1 space-y-2 py-1">
                <Skeleton className="h-3 w-2/5" />
                <Skeleton className="h-2.5 w-1/4" />
                <Skeleton className="h-2.5 w-3/5" />
              </div>
            </div>
          ))}
        </div>
      </div>
    ))}
  </div>
);

const FleetError: React.FC<{ message: string; onRetry: () => void; retrying: boolean }> = ({ message, onRetry, retrying }) => (
  <div className="flex min-h-0 flex-1 flex-col" role="alert" data-fleet-error="">
    <ScreenState
      icon={<AlertTriangle size={26} strokeWidth={1.5} className="text-danger" />}
      title="Couldn't load the devices"
      description={message}
      action={
        <Button size="sm" onClick={onRetry} disabled={retrying}>
          {retrying ? <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" /> : <RotateCw size={13} aria-hidden />}
          Try again
        </Button>
      }
    />
  </div>
);

export const DevicesFleetView: React.FC<DevicesFleetViewProps> = ({ thumbnailDeps }) => {
  const api = useAppStore((s) => s.api);
  const sessions = useAppStore((s) => s.sessions);
  const agents = useAppStore((s) => s.registry.agents);
  const openSettings = useAppStore((s) => s.openSettings);
  const loaded = useDevicesLoaded();
  const hosts = useDevicesState((s) => s.hosts);
  const leases = useDevicesState((s) => s.leases);
  const pool = useDevicesState((s) => s.pool);
  const settings = useDevicesState((s) => s.settings);
  const actions = useDevicesState((s) => s.actions);
  const now = useNow(CLOCK_MS);

  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [retrying, setRetrying] = React.useState(false);
  const load = React.useCallback(() => {
    if (!api) return;
    setRetrying(true);
    loadDevices(api)
      .then(() => setLoadError(null))
      .catch((error: unknown) => setLoadError(boxesErrorText(error, "The daemon did not answer.")))
      .finally(() => setRetrying(false));
  }, [api]);
  // The store loads with the plugin; one more try when the view opens before it has.
  React.useEffect(() => {
    if (!devicesStore.getState().leases) load();
  }, [load]);

  // Each card's action log loads once, when it first comes on screen; events extend it after. A
  // failed load is asked again from the card, or when the card comes back on screen.
  const askedActions = React.useRef(new Set<string>());
  const [failedActions, setFailedActions] = React.useState<ReadonlySet<string>>(new Set());
  const loadActions = React.useCallback(
    (leaseId: string) => {
      if (!api || askedActions.current.has(leaseId) || devicesStore.getState().actions[leaseId]) return;
      const setFailed = (failed: boolean) =>
        setFailedActions((current) => {
          if (current.has(leaseId) === failed) return current;
          const next = new Set(current);
          if (failed) next.add(leaseId);
          else next.delete(leaseId);
          return next;
        });
      askedActions.current.add(leaseId);
      setFailed(false);
      loadDeviceActions(api, leaseId).catch(() => {
        askedActions.current.delete(leaseId);
        setFailed(true);
      });
    },
    [api]
  );

  const groups = React.useMemo(() => groupFleet(hosts, leases), [hosts, leases]);
  const header = React.useMemo(() => poolView(pool, settings, hosts, now), [pool, settings, hosts, now]);
  const openDeviceSettings = React.useCallback(() => openSettings("devices"), [openSettings]);

  if (!loaded) {
    return (
      <div className="flex min-h-0 flex-1 flex-col overflow-y-auto" data-devices-fleet="">
        {loadError ? <FleetError message={loadError} onRetry={load} retrying={retrying} /> : <LoadingFleet />}
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto" data-devices-fleet="">
      <PoolHeader view={header} onOpenSettings={openDeviceSettings} />
      <div className="mx-auto w-full max-w-[1400px] divide-y divide-neutral-800/70 px-3 pb-6 md:px-6">
        {groups.every((group) => group.leases.length === 0) ? <EmptyFleet onOpenSettings={openDeviceSettings} /> : null}
        {groups.map((group) => {
          const sharers = costSharers(group.leases);
          return (
            <section key={group.hostId} aria-label={group.host?.label ?? group.hostId} data-fleet-group={group.hostId} className="py-4">
              {group.host ? <HostCard host={group.host} leaseCount={sharers} now={now} api={api} /> : <UnknownHostCard hostId={group.hostId} />}
              {group.leases.length > 0 ? (
                <ul className={`-mx-2 mt-2 md:mx-0 md:pl-10 ${LEASE_GRID}`} aria-label="Devices">
                  {group.leases.map((lease) => {
                    const thumb = thumbnailOf(api, lease);
                    return (
                      <LeaseCard
                        key={lease.id}
                        lease={lease}
                        host={group.host}
                        sharers={sharers}
                        chat={chatRef(lease.threadId, sessions, agents)}
                        lastAction={actions[lease.id] ? lastAction(actions[lease.id]) : undefined}
                        actionsFailed={failedActions.has(lease.id)}
                        thumbnail={thumb.request}
                        thumbnailUnavailable={thumb.unavailable}
                        now={now}
                        loadActions={loadActions}
                        thumbnailDeps={thumbnailDeps}
                      />
                    );
                  })}
                </ul>
              ) : null}
            </section>
          );
        })}
      </div>
    </div>
  );
};

export default DevicesFleetView;
