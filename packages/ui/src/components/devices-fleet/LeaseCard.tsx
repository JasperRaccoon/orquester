/**
 * One leased device in the fleet grid: its ~1 fps thumbnail (polled only while the card is on
 * screen), name and model glyph, platform, the chat that holds it (a link: the chat opens with
 * its Device panel on this lease), agent, who drives it, the last action, uptime and its share
 * of the host's cost. The screen on the left, everything about it on the right.
 */

import React from "react";
import { AlertTriangle, Bot, Hand, ImageOff } from "lucide-react";

import type { DeviceActionEntry, DeviceHostSummary, DeviceLeaseSummary } from "@orquester/api";

import { formatHourlyRate, formatUsd } from "../../lib/boxes/format";
import { cn } from "../../lib/cn";
import { ActivityPulse, Badge } from "../ui";
import { openLeaseInChat } from "./actions";
import {
  formatAgo,
  formatUptime,
  leaseCostShare,
  leaseFormFactor,
  leaseStateNote,
  msSince,
  thumbnailAspect,
  type ChatRef
} from "./fleet.logic";
import { DeviceGlyph, TONE_TEXT, platformText } from "./parts";
import { useDeviceThumbnail, type DeviceThumbnailRequest } from "./use-device-thumbnail";
import type { ThumbnailDeps } from "./thumbnail-poller";

export interface LeaseCardProps {
  lease: DeviceLeaseSummary;
  host: DeviceHostSummary | null;
  /** How many leases share the host's cost now. */
  sharers: number;
  chat: ChatRef;
  /** The newest action; null: none yet, undefined: the log is not loaded. */
  lastAction: DeviceActionEntry | null | undefined;
  /** The action log's load failed. */
  actionsFailed?: boolean;
  /** The thumbnail's URL and auth headers, or null (nothing to show, or a transport without them). */
  thumbnail: DeviceThumbnailRequest | null;
  /** Why there is no thumbnail URL although the lease is live (a unix-socket connection). */
  thumbnailUnavailable?: string | null;
  now: number;
  /** Load the action log (the card came on screen, or the user asks again after a failure). */
  loadActions?: (leaseId: string) => void;
  /** Tests and the dev harness: the poller's clock and fetch. */
  thumbnailDeps?: ThumbnailDeps;
}

const Thumbnail: React.FC<{
  lease: DeviceLeaseSummary;
  request: DeviceThumbnailRequest | null;
  unavailable: string | null;
  container: Element | null;
  onVisible?: (leaseId: string) => void;
  deps?: ThumbnailDeps;
}> = ({ lease, request, unavailable, container, onVisible, deps }) => {
  const thumb = useDeviceThumbnail(request, container, deps);
  const url = request?.url ?? null;
  const note = leaseStateNote(lease);
  const formFactor = leaseFormFactor(lease);
  React.useEffect(() => {
    if (thumb.onScreen) onVisible?.(lease.id);
  }, [thumb.onScreen, onVisible, lease.id]);

  const live = note === null;
  const failed = live && thumb.status === "error" && thumb.error ? thumb.error : null;
  return (
    <div
      className="relative flex items-center justify-center overflow-hidden rounded-md bg-neutral-900 ring-1 ring-neutral-800"
      // As large as the slot allows in the screen's own shape, so no bars show beside it.
      style={{ aspectRatio: String(thumbnailAspect(lease)), width: `min(100%, calc(var(--slot) * ${thumbnailAspect(lease)}))` }}
      data-thumbnail-status={thumb.status}
      title={failed ?? unavailable ?? undefined}
    >
      {thumb.src ? (
        <img
          src={thumb.src}
          alt={`${lease.name || "Device"} screen`}
          draggable={false}
          className={cn("h-full w-full object-contain transition-opacity", (!live || thumb.status === "paused" || thumb.status === "error") && "opacity-50")}
        />
      ) : lease.state === "starting" || (live && url && (thumb.status === "loading" || thumb.status === "off")) ? (
        <ActivityPulse size={14} />
      ) : live && (unavailable || failed) ? (
        <ImageOff size={16} aria-hidden className="text-neutral-500" />
      ) : (
        <DeviceGlyph platform={lease.platform} formFactor={formFactor} size={22} className="text-neutral-600" />
      )}
    </div>
  );
};

export const LeaseCard: React.FC<LeaseCardProps> = ({ lease, host, sharers, chat, lastAction, actionsFailed = false, thumbnail, thumbnailUnavailable = null, now, loadActions, thumbnailDeps }) => {
  const [element, setElement] = React.useState<HTMLLIElement | null>(null);
  const cost = leaseCostShare(lease, host, sharers, now);
  const name = lease.name || lease.profile || "Device";
  const open = chat.known ? () => openLeaseInChat(lease) : undefined;
  const userDrives = lease.controller === "user";

  const note = leaseStateNote(lease);

  return (
    <li
      ref={setElement}
      data-lease-id={lease.id}
      className={cn("group relative flex min-w-0 gap-3 rounded-lg p-2 transition-colors duration-150", open && "can-hover:hover:bg-neutral-900")}
    >
      <button
        type="button"
        onClick={open}
        disabled={!open}
        aria-label={open ? `Show ${name} in “${chat.title}”` : `${name} (its chat is not open)`}
        className={cn(
          "flex h-[--slot] w-24 shrink-0 items-start rounded-md [--slot:10rem] short:w-20 short:[--slot:8rem]",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
          open ? "cursor-pointer" : "cursor-default"
        )}
      >
        <Thumbnail lease={lease} request={thumbnail} unavailable={thumbnailUnavailable} container={element} onVisible={loadActions} deps={thumbnailDeps} />
      </button>

      <div className="flex min-w-0 flex-1 flex-col py-1">
        <div className="flex min-w-0 items-center gap-1.5">
          <span className="min-w-0 truncate text-ui font-medium text-neutral-100" title={name}>
            {name}
          </span>
          {userDrives ? (
            <Badge icon={<Hand size={10} aria-hidden />} className="ml-auto">
              You drive
            </Badge>
          ) : null}
        </div>
        <p className="flex min-w-0 items-center gap-1 text-xs text-neutral-500">
          <DeviceGlyph platform={lease.platform} formFactor={leaseFormFactor(lease)} size={13} />
          <span className="min-w-0 truncate">{platformText(lease.platform, lease.osVersion)}</span>
        </p>

        <button
          type="button"
          onClick={open}
          disabled={!open}
          className={cn(
            "-mx-1 mt-1.5 flex min-w-0 max-w-full flex-col items-start rounded px-1 text-left text-xs coarse:min-h-10 coarse:justify-center",
            "focus:outline-none focus-visible:ring-1 focus-visible:ring-accent",
            open ? "text-neutral-200 hover:text-neutral-50" : "text-neutral-500"
          )}
          title={open ? `Open “${chat.title}” with this device in its Device panel` : "This chat is not open on this server"}
        >
          <span className={cn("block max-w-full truncate", open && "underline-offset-2 can-hover:group-hover:underline")}>{chat.title}</span>
          {chat.agentName ? <span className="block max-w-full truncate text-neutral-500">{userDrives ? chat.agentName : `${chat.agentName} drives`}</span> : null}
        </button>

        <div className="mt-auto space-y-1 pt-2">
          {note ? (
            <p className={cn("line-clamp-2 text-xs [overflow-wrap:anywhere]", TONE_TEXT[note.tone])} title={note.label}>
              {note.label}
            </p>
          ) : lastAction ? (
            <p
              className="flex min-w-0 items-center gap-1.5 text-xs"
              title={`${lastAction.summary} — ${new Date(lastAction.at).toLocaleString()}`}
            >
              {!lastAction.ok ? (
                <AlertTriangle size={11} aria-label="Failed" className="shrink-0 text-danger" />
              ) : lastAction.actor === "user" ? (
                <Hand size={11} aria-label="You" className="shrink-0 text-neutral-500" />
              ) : (
                <Bot size={11} aria-label="Agent" className="shrink-0 text-neutral-500" />
              )}
              <span className={cn("min-w-0 truncate", lastAction.ok ? "text-neutral-300" : "text-danger")}>{lastAction.summary}</span>
              <span className="shrink-0 text-micro tabular-nums text-neutral-500">{formatAgo(lastAction.at, now)}</span>
            </p>
          ) : actionsFailed ? (
            <button
              type="button"
              onClick={() => loadActions?.(lease.id)}
              className="rounded text-xs text-neutral-400 underline underline-offset-2 can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
            >
              Couldn't load its actions. Try again
            </button>
          ) : (
            <p className="text-xs text-neutral-500">{lastAction === null ? "No actions yet" : "Loading its actions…"}</p>
          )}
          <p className="truncate text-micro tabular-nums text-neutral-500" title={cost ? `Its share of the host: ${formatHourlyRate(cost.hourlyUsd)}` : undefined}>
            Open {formatUptime(msSince(lease.createdAt, now))}
            {cost ? ` · ${formatUsd(cost.spentUsd)} at ${formatHourlyRate(cost.hourlyUsd)}` : null}
          </p>
        </div>
      </div>
    </li>
  );
};
