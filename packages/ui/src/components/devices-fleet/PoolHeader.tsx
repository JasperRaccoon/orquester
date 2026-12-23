/**
 * The fleet view's sticky header. The two figures that can stop a device from opening come first,
 * each with its meter: capacity used of total, and the pool's $/h against the `maxHourlyUsd` cap.
 * Then who is waiting, then the quiet facts (placement, pool hosts, spent so far, whether hosts are
 * rented without asking), and the way to Settings → Devices, where all of it is set. It wraps on a
 * phone; nothing is left out there.
 */

import React from "react";
import { Settings2 } from "lucide-react";

import { formatHourlyRate, formatUsd } from "../../lib/boxes/format";
import { cn } from "../../lib/cn";
import { Badge, Button, IconButton } from "../ui";
import { meterFill, type PoolView } from "./fleet.logic";
import { Meter, TONE_TEXT } from "./parts";

/** A figure with what it is measured against, over its meter. */
const Gauge: React.FC<{ figure: string; of: string; figureClass?: string; meter: React.ReactNode; className?: string }> = ({
  figure,
  of,
  figureClass,
  meter,
  className
}) => (
  <div className={cn("min-w-0 flex-1 basis-32 md:flex-none", className)}>
    <p className="truncate text-xs tabular-nums text-neutral-500">
      <span className={cn("text-ui font-medium text-neutral-100", figureClass)}>{figure}</span> {of}
    </p>
    <div className="mt-1.5">{meter}</div>
  </div>
);

export const PoolHeader: React.FC<{ view: PoolView; onOpenSettings: () => void }> = ({ view, onOpenSettings }) => {
  const fill = meterFill(view.used, view.total);
  const facts = [
    `Placement: ${view.placementLabel}`,
    `${view.poolHosts} pool ${view.poolHosts === 1 ? "host" : "hosts"}`,
    `${formatUsd(view.spentUsd)} spent so far`,
    view.rentWithoutAsking === null ? null : view.rentWithoutAsking ? "Rents within the cap without asking" : "Asks before renting"
  ].filter((fact): fact is string => fact !== null);
  return (
    <div className="sticky top-0 z-10 border-b border-neutral-800 bg-neutral-950" data-pool-header="">
      <div className="mx-auto flex max-w-[1400px] items-start gap-x-6 px-3 py-3 md:items-center md:px-6 short:py-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-8 gap-y-2.5">
          <Gauge
            className="md:w-40"
            figure={String(view.used)}
            of={`of ${view.total} devices`}
            meter={<Meter fill={fill} tone={fill >= 1 ? "warn" : "info"} label="Fleet capacity used" />}
          />
          <Gauge
            className="md:w-44"
            figure={formatHourlyRate(view.hourlyUsd)}
            of={view.capUsd !== null ? `of ${formatHourlyRate(view.capUsd)}` : ""}
            figureClass={view.spendTone === "ok" ? undefined : TONE_TEXT[view.spendTone]}
            meter={
              view.capUsd !== null ? (
                <Meter fill={Math.min(1, view.spendRatio)} tone={view.spendTone} label="Hourly spend against the cap" />
              ) : null
            }
          />
          <p className="flex min-w-0 basis-full flex-wrap items-center gap-x-1.5 gap-y-1 text-xs tabular-nums text-neutral-500 lg:flex-1 lg:basis-0">
            {view.queue > 0 ? (
              <Badge tone="warn" className="mr-1">
                {view.queue} waiting
              </Badge>
            ) : null}
            {facts.map((fact, index) => (
              <span key={fact} className="whitespace-nowrap">
                {fact}
                {index < facts.length - 1 ? <span aria-hidden> ·</span> : null}
              </span>
            ))}
          </p>
        </div>
        <Button variant="ghost" size="sm" className="hidden shrink-0 md:inline-flex" onClick={onOpenSettings}>
          <Settings2 size={13} aria-hidden />
          Fleet settings
        </Button>
        <IconButton label="Fleet settings" onClick={onOpenSettings} className="-mr-1.5 -mt-1 shrink-0 md:hidden">
          <Settings2 size={15} />
        </IconButton>
      </div>
    </div>
  );
};
