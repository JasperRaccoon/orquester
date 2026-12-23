/**
 * A host's row above its devices: label and status, then one line of facts (kind, utilization, $/h
 * and cost so far, uptime and deadline), and its actions — Drain / Resume, Warm caches (pool hosts)
 * and Destroy (rented hosts, after a confirmation that names the cost).
 */

import React from "react";
import { Ban, Flame, HardDrive, Hourglass, Laptop, Loader2, Play, Server, Trash2 } from "lucide-react";

import { DEVICE_QUEUED_HOST_ID, type DeviceHostSummary } from "@orquester/api";

import { formatCountdown, formatHourlyRate, formatUsd } from "../../lib/boxes/format";
import { cn } from "../../lib/cn";
import { ActivityPulse, Badge, Button, ConfirmDialog, type BadgeTone } from "../ui";
import { destroyHost, setHostDraining, warmHostCaches, type FleetApi } from "./actions";
import { type FleetTone, canDestroy, canDrain, canWarmCaches, formatUptime, hostCost, hostKindLabel, hostStatusView, meterFill, msSince, resumeBlockedReason } from "./fleet.logic";
import { Meter, TONE_TEXT } from "./parts";

const STATUS_TONE: Readonly<Record<FleetTone, BadgeTone>> = { ok: "ok", info: "accent", warn: "warn", danger: "danger", muted: "neutral" };

type Busy = "drain" | "destroy" | "warm" | null;

export interface HostCardProps {
  host: DeviceHostSummary;
  /** Leases on it now (the confirmation says how many end). */
  leaseCount: number;
  now: number;
  /** Null while not connected: the actions are off. */
  api: FleetApi | null;
}

function HostIcon({ host }: { host: DeviceHostSummary }): React.ReactElement {
  const Icon = host.kind === "local" ? HardDrive : host.kind === "byo" ? Laptop : Server;
  return <Icon size={16} aria-hidden className="shrink-0 text-neutral-400" />;
}

export const HostCard: React.FC<HostCardProps> = ({ host, leaseCount, now, api }) => {
  const [busy, setBusy] = React.useState<Busy>(null);
  const [confirming, setConfirming] = React.useState(false);
  const status = hostStatusView(host);
  const cost = hostCost(host, now);
  const draining = host.pool?.draining === true;
  // Drained near its deadline: Resume shows, off, with the reason.
  const resumeBlocked = draining ? resumeBlockedReason(host) : null;
  const uptime = host.box ? formatUptime(msSince(host.box.startedAt, now)) : null;
  const deadline = host.box ? formatCountdown(host.box.deadlineAt, now) : null;
  const fill = meterFill(host.capacity.used, host.capacity.total);
  const pulse = status.key === "provisioning" || status.key === "stopping";

  const run = async (kind: Exclude<Busy, null>, action: () => Promise<unknown>) => {
    setBusy(kind);
    try {
      await action();
    } finally {
      setBusy(null);
    }
  };

  const facts: React.ReactNode[] = [
    <span key="kind">{hostKindLabel(host)}</span>,
    host.pool?.warm ? <span key="warm">kept warm</span> : null,
    cost ? (
      <span key="cost">
        <span className="text-neutral-200">{formatHourlyRate(cost.hourlyUsd)}</span>, {formatUsd(cost.spentUsd)} so far
      </span>
    ) : host.kind === "box" ? null : (
      <span key="cost">no charge</span>
    ),
    uptime ? <span key="uptime">up {uptime}</span> : null,
    deadline ? (
      <span key="deadline" className={deadline === "Time limit reached" ? "text-warn" : undefined}>
        {deadline}
      </span>
    ) : null
  ].filter(Boolean);

  return (
    <div data-host-id={host.id}>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5">
        <div className="flex min-w-0 flex-1 basis-64 items-start gap-3">
          <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-neutral-900">
            <HostIcon host={host} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-2">
              <h3 className="min-w-0 truncate text-sm font-medium text-neutral-100" title={host.label}>
                {host.label}
              </h3>
              <Badge tone={STATUS_TONE[status.tone]} icon={pulse ? <ActivityPulse active size={8} /> : undefined}>
                {status.label}
              </Badge>
            </div>
            <div className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs tabular-nums text-neutral-500">
              {facts.map((fact, index) => (
                <span key={index} className="whitespace-nowrap">
                  {fact}
                  {index < facts.length - 1 ? <span aria-hidden> ·</span> : null}
                </span>
              ))}
            </div>
          </div>
        </div>

        <div className="ml-12 flex w-32 shrink-0 items-center gap-2.5 sm:ml-0 text-xs tabular-nums text-neutral-500">
          <span className="whitespace-nowrap">
            <span className="text-neutral-200">{host.capacity.used}</span> of {host.capacity.total}
          </span>
          <Meter fill={fill} tone={fill >= 1 ? "warn" : "info"} label={`${host.label} utilization`} className="flex-1" />
        </div>

        {api && (canDrain(host) || canWarmCaches(host) || canDestroy(host)) ? (
          <div className="-mr-2 ml-auto flex shrink-0 flex-wrap items-center">
            {canDrain(host) ? (
              // A disabled button shows no tooltip: its wrapper carries the reason.
              <span className="inline-flex" title={resumeBlocked ?? undefined} data-resume-blocked={resumeBlocked !== null ? "" : undefined}>
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy !== null || resumeBlocked !== null}
                  onClick={() => void run("drain", () => setHostDraining(api, host, !draining))}
                  title={draining ? "Take new devices on this host again" : "Stop placing new devices here; it is destroyed once empty"}
                  {...(resumeBlocked !== null ? { "aria-label": `Resume (${resumeBlocked})` } : {})}
                >
                  {busy === "drain" ? <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" /> : draining ? <Play size={13} aria-hidden /> : <Ban size={13} aria-hidden />}
                  {draining ? "Resume" : "Drain"}
                </Button>
              </span>
            ) : null}
            {canWarmCaches(host) ? (
              <Button
                variant="ghost"
                size="sm"
                disabled={busy !== null}
                onClick={() => void run("warm", () => warmHostCaches(api, host))}
                title="Build and save the caches new hosts of this kind start from"
              >
                {busy === "warm" ? <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" /> : <Flame size={13} aria-hidden />}
                Warm caches
              </Button>
            ) : null}
            {canDestroy(host) ? (
              <Button
                variant="ghost"
                size="sm"
                disabled={busy !== null}
                onClick={() => setConfirming(true)}
                className="text-danger hover:bg-danger-soft/40 hover:text-danger"
              >
                {busy === "destroy" ? <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" /> : <Trash2 size={13} aria-hidden />}
                Destroy
              </Button>
            ) : null}
          </div>
        ) : null}
      </div>

      {status.detail ? (
        <p className={cn("mt-1 pl-12 text-xs text-pretty [overflow-wrap:anywhere]", status.tone === "danger" ? TONE_TEXT.danger : "text-neutral-400")}>{status.detail}</p>
      ) : null}

      <ConfirmDialog
        open={confirming}
        title={`Destroy ${host.label}?`}
        confirmLabel="Destroy host"
        message={
          <div className="space-y-2">
            <p>
              {leaseCount > 0
                ? `Its ${leaseCount === 1 ? "device ends" : `${leaseCount} devices end`}; their agents are told the device was lost and can open another.`
                : "It has no devices now."}
            </p>
            {cost ? (
              <p className="text-neutral-400">
                It has cost about <span className="text-neutral-200">{formatUsd(cost.spentUsd)}</span> so far at {formatHourlyRate(cost.hourlyUsd)}; destroying it stops the charge.
              </p>
            ) : null}
          </div>
        }
        onCancel={() => setConfirming(false)}
        onConfirm={() => {
          setConfirming(false);
          if (api) void run("destroy", () => destroyHost(api, host));
        }}
      />
    </div>
  );
};

/**
 * The header of a group whose host the list does not know: devices still waiting for a host (a
 * panel Open in the pool's queue), or a lease that outlived its host.
 */
export const UnknownHostCard: React.FC<{ hostId: string }> = ({ hostId }) => {
  const queued = hostId === DEVICE_QUEUED_HOST_ID;
  return (
    <div className="flex items-center gap-3 text-sm" data-unknown-host={hostId}>
      <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-neutral-900 text-neutral-400">
        {queued ? <Hourglass size={16} aria-hidden /> : <Server size={16} aria-hidden />}
      </span>
      <span className="min-w-0">
        <span className="block truncate font-medium text-neutral-100">{queued ? "Waiting for a device host" : "Host no longer listed"}</span>
        <span className="block truncate text-xs text-neutral-500">
          {queued ? "Each opens as soon as a host has room" : <span className="font-mono">{hostId}</span>}
        </span>
      </span>
    </div>
  );
};
