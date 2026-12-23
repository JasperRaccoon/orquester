/**
 * The Device panel's non-live views: the picker (empty state), a booting device's steps, a failed
 * boot, a lost or unreachable device, and the tabs over the chat's devices.
 */

import React from "react";
import { AlertTriangle, Check, Loader2, Plus, Settings2, Smartphone, Tablet, TabletSmartphone, Unplug, WifiOff, X } from "lucide-react";

import type { DeviceFormFactor, DeviceLeaseSummary, DevicePlatform, DeviceProfile } from "@orquester/api";

import { cn } from "../../lib/cn";
import { PANE_BAR, PANE_BAR_LINE } from "../files/pane-bar";
import { ScreenState } from "../desktop/ScreenState";
import { ActivityPulse, Badge, Button, Glide, IconButton } from "../ui";
import { lostDeviceText, pickerRowKey, type BootStep, type PickerGroup } from "./device-panel.logic";

// ---------------------------------------------------------------------------
// Glyphs and small pieces
// ---------------------------------------------------------------------------

/** Apple and Android marks, as simple strokes that sit with lucide's icons. */
export function PlatformGlyph({ platform, className }: { platform: DevicePlatform; className?: string }) {
  if (platform === "ios") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden className={cn("h-3.5 w-3.5", className)} fill="currentColor">
        <path d="M16.37 12.53c-.02-2.2 1.8-3.26 1.88-3.31-1.03-1.5-2.62-1.7-3.19-1.73-1.36-.14-2.65.8-3.34.8-.69 0-1.75-.78-2.88-.76-1.48.02-2.85.86-3.61 2.19-1.54 2.67-.39 6.63 1.11 8.8.73 1.06 1.6 2.25 2.74 2.21 1.1-.04 1.51-.71 2.84-.71 1.32 0 1.7.71 2.86.69 1.18-.02 1.93-1.08 2.65-2.15.84-1.23 1.18-2.42 1.2-2.48-.03-.01-2.3-.88-2.32-3.5zM14.2 6.07c.6-.73 1.01-1.75.9-2.76-.87.04-1.92.58-2.54 1.31-.56.65-1.05 1.68-.92 2.68.97.08 1.96-.49 2.56-1.23z" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 24 24" aria-hidden className={cn("h-3.5 w-3.5", className)} fill="currentColor">
      <path d="M17.6 9.48l1.84-3.18a.38.38 0 00-.66-.38l-1.86 3.22a11.4 11.4 0 00-9.84 0L5.22 5.92a.38.38 0 10-.66.38L6.4 9.48A10.78 10.78 0 001 18h22a10.78 10.78 0 00-5.4-8.52zM7 15.25a1.25 1.25 0 110-2.5 1.25 1.25 0 010 2.5zm10 0a1.25 1.25 0 110-2.5 1.25 1.25 0 010 2.5z" />
    </svg>
  );
}

export function FormFactorIcon({ formFactor, size = 16, className }: { formFactor: DeviceFormFactor; size?: number; className?: string }) {
  const Icon = formFactor === "tablet" ? Tablet : formFactor === "foldable" ? TabletSmartphone : Smartphone;
  return <Icon size={size} strokeWidth={1.6} aria-hidden className={className} />;
}

function Spinner({ className }: { className?: string }) {
  return <Loader2 size={14} strokeWidth={2} aria-hidden className={cn("animate-spin motion-reduce:animate-none", className)} />;
}

// ---------------------------------------------------------------------------
// Tabs
// ---------------------------------------------------------------------------

export interface DeviceTab {
  lease: DeviceLeaseSummary;
  name: string;
}

export function DeviceTabs(props: {
  tabs: readonly DeviceTab[];
  selectedId: string | null;
  picking: boolean;
  canAdd: boolean;
  onSelect: (leaseId: string) => void;
  onRelease: (leaseId: string) => void;
  onAdd: () => void;
}): React.ReactElement {
  return (
    <div className={cn(PANE_BAR, PANE_BAR_LINE, "relative gap-0.5 overflow-x-auto px-1.5 [scrollbar-width:none]")} role="tablist" aria-label="This chat's devices">
      <Glide active={props.picking ? null : props.selectedId} className="bg-neutral-800" />
      {props.tabs.map(({ lease, name }) => {
        const selected = !props.picking && lease.id === props.selectedId;
        const failed = lease.state === "lost" || Boolean(lease.error);
        const agent = lease.state === "ready" && lease.controller === "agent";
        const state =
          lease.state === "ready" ? (lease.controller === "agent" ? "The agent is controlling" : "You have control") : lease.state === "lost" ? "Lost" : lease.error ? "Couldn't start" : "Starting";
        return (
          <div
            key={lease.id}
            data-glide={selected ? "" : undefined}
            className={cn(
              "group/tab relative flex h-7 shrink-0 items-center rounded-md text-xs font-medium transition-colors coarse:h-10",
              selected ? "text-neutral-50" : "text-neutral-400 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-200"
            )}
            onAuxClick={(event) => {
              // Middle-click releases, as browsers close tabs.
              if (event.button === 1) {
                event.preventDefault();
                props.onRelease(lease.id);
              }
            }}
          >
            <button
              type="button"
              role="tab"
              aria-selected={selected}
              onClick={() => props.onSelect(lease.id)}
              title={`${name} · ${lease.osVersion || lease.platform} · ${state}`}
              className="flex h-full items-center gap-1.5 rounded-md pl-2 pr-1 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
            >
              {/* Its platform, until something is happening on it: starting or an agent at work. */}
              {agent || (lease.state !== "ready" && !failed) ? (
                <span className="flex w-3.5 justify-center">
                  <ActivityPulse size={10} label={state} className={agent ? undefined : "text-neutral-400"} />
                </span>
              ) : (
                <PlatformGlyph platform={lease.platform} className="text-neutral-500" />
              )}
              <span className="max-w-[9rem] truncate">{name}</span>
              {failed ? <span role="img" aria-label={state} className="h-1.5 w-1.5 shrink-0 rounded-full bg-danger" /> : null}
            </button>
            <button
              type="button"
              aria-label={`Release ${name}`}
              title={`Release ${name} (middle-click)`}
              onClick={() => props.onRelease(lease.id)}
              className={cn(
                "mr-0.5 flex h-6 w-6 items-center justify-center rounded text-neutral-500 transition-[color,opacity] can-hover:hover:text-neutral-100 focus:opacity-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:w-9",
                // Revealed on hover where hovering exists; always there on touch.
                selected ? "opacity-100" : "opacity-0 can-hover:group-hover/tab:opacity-100 no-hover:opacity-100"
              )}
            >
              <X size={13} aria-hidden />
            </button>
          </div>
        );
      })}
      <button
        type="button"
        onClick={props.onAdd}
        disabled={!props.canAdd}
        aria-pressed={props.picking}
        title={props.canAdd ? "Open another device" : "This chat has as many devices as it may hold"}
        aria-label={props.tabs.length === 0 ? undefined : "Open another device"}
        className={cn(
          "ml-auto flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-xs font-medium text-neutral-400 transition-colors can-hover:enabled:hover:bg-neutral-800 can-hover:enabled:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent disabled:opacity-40 coarse:h-10 coarse:min-w-10 coarse:justify-center",
          props.picking && "bg-neutral-800 text-neutral-100"
        )}
      >
        <Plus size={15} aria-hidden />
        {props.tabs.length === 0 ? "Open a device" : null}
      </button>
    </div>
  );
}

// ---------------------------------------------------------------------------
// The picker (empty state)
// ---------------------------------------------------------------------------

export function DevicePicker(props: {
  groups: readonly PickerGroup[];
  opening: string | null;
  error: string | null;
  /** The chat already has devices: the picker is "add another". */
  adding: boolean;
  onOpen: (profile: DeviceProfile, hostId: string | undefined) => void;
  onSettings: () => void;
  onCancel?: () => void;
}): React.ReactElement {
  const empty = props.groups.length === 0;
  return (
    <div className="ac-scroll-thin flex min-h-0 flex-1 flex-col overflow-y-auto px-4 pb-6 pt-5" data-device-picker="">
      <div className="mb-5 flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <h3 className="text-read font-medium text-neutral-100">{props.adding ? "Open another device" : "No device in this chat yet"}</h3>
          <p className="mt-1 text-ui text-pretty text-neutral-400">
            {props.adding
              ? "It joins this chat's devices; the agent can drive it too."
              : "When the agent opens a simulator or emulator it appears here. You can also open one yourself."}
          </p>
        </div>
        {props.onCancel ? (
          <IconButton label="Back to the device" onClick={props.onCancel} className="-mr-1.5 -mt-0.5">
            <X size={16} aria-hidden />
          </IconButton>
        ) : null}
      </div>
      {props.error ? (
        <div role="alert" className="mb-4 flex items-start gap-2 rounded-lg bg-danger-soft/40 px-3 py-2.5 text-xs text-neutral-200">
          <AlertTriangle size={14} aria-hidden className="mt-px shrink-0 text-danger" />
          <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{props.error}</span>
        </div>
      ) : null}
      {empty ? (
        <div className="flex flex-col items-start gap-3">
          <p className="text-ui text-neutral-400">No device profiles are offered. Choose which ones in the device settings.</p>
          <Button size="sm" variant="secondary" onClick={props.onSettings}>
            <Settings2 size={14} aria-hidden /> Device settings
          </Button>
        </div>
      ) : null}
      <div className="flex flex-col gap-6">
        {props.groups.map((group) => (
          <section key={group.key} aria-label={group.title}>
            <div className="mb-1 flex min-w-0 items-center gap-1.5">
              <PlatformGlyph platform={group.platform} className="shrink-0 text-neutral-400" />
              <h4 className="truncate text-xs font-medium text-neutral-300">{group.title}</h4>
            </div>
            {/* Where they run and what opening one costs, before the buttons. */}
            {group.note ? <p className="mb-1 text-xs text-pretty text-neutral-400">{group.note}</p> : null}
            {group.problems?.map((problem) => (
              <p key={problem.code} className="mb-1 mt-1 flex items-start gap-1.5 text-xs text-neutral-300">
                <AlertTriangle size={13} aria-hidden className="mt-0.5 shrink-0 text-warn" />
                <span className="min-w-0 [overflow-wrap:anywhere]">
                  {problem.message}
                  {problem.fix ? (
                    <>
                      {" "}
                      <span className="text-neutral-500">Fix:</span> <span className="select-text text-neutral-300">{problem.fix}</span>
                    </>
                  ) : null}
                </span>
              </p>
            ))}
            <ul className="divide-y divide-neutral-800/60">
              {group.rows.map((row) => {
                const opening = props.opening === pickerRowKey(row);
                return (
                  <li key={row.profile.id} className="flex min-h-12 items-center gap-3 py-2" aria-disabled={!row.enabled || undefined} title={row.hint ?? undefined}>
                    <FormFactorIcon formFactor={row.profile.formFactor} className={row.enabled ? "text-neutral-400" : "text-neutral-600"} />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-baseline gap-2">
                        <span className={cn("truncate text-ui font-medium", row.enabled ? "text-neutral-100" : "text-neutral-400")}>{row.profile.label}</span>
                        <span className="shrink-0 text-xs text-neutral-500">{row.profile.os}</span>
                      </div>
                      {row.reason ? (
                        <p className="mt-0.5 text-xs text-neutral-500">
                          {row.reason}{" "}
                          {/Settings/.test(row.reason) ? (
                            <button type="button" onClick={props.onSettings} className="inline-flex items-center gap-1 rounded font-medium text-neutral-200 underline-offset-2 hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:min-h-8">
                              <Settings2 size={12} aria-hidden />
                              Open
                            </button>
                          ) : null}
                        </p>
                      ) : null}
                    </div>
                    {row.enabled ? (
                      <>
                        {row.badge !== "Ready" ? <span className="hidden shrink-0 text-xs text-neutral-500 min-[360px]:inline">{row.badge}</span> : null}
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={props.opening !== null}
                          onClick={() => props.onOpen(row.profile, row.hostId)}
                          aria-label={`${row.action === "queue" ? "Queue" : "Open"} ${row.profile.label}`}
                          title={row.hint ?? undefined}
                        >
                          {opening ? <Spinner /> : null}
                          {opening ? "Opening" : row.action === "queue" ? "Queue" : "Open"}
                        </Button>
                      </>
                    ) : (
                      <Badge>{row.badge}</Badge>
                    )}
                  </li>
                );
              })}
            </ul>
          </section>
        ))}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Booting, failed, lost, unreachable
// ---------------------------------------------------------------------------

/** A device with no picture yet: its outline (the bars moving inside while it starts), its name, and what is going on. */
function DeviceCard(props: {
  name: string;
  lease: DeviceLeaseSummary;
  children: React.ReactNode;
  formFactor: DeviceFormFactor;
  screen: React.ReactNode;
}) {
  const wide = props.formFactor !== "phone";
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto px-6 py-8 short:py-4">
      <div className="mx-auto my-auto w-full max-w-[19rem]">
        <div className="mb-6 flex flex-col items-center text-center short:mb-4">
          <div
            aria-hidden
            className={cn(
              "relative mb-4 flex items-center justify-center rounded-xl border-2 border-neutral-700 bg-neutral-900 short:hidden",
              wide ? "h-[5.5rem] w-[4.5rem]" : "h-24 w-[3.25rem]"
            )}
          >
            {props.formFactor === "phone" ? <span className="absolute top-1.5 h-1 w-3.5 rounded-full bg-neutral-700" /> : null}
            {props.formFactor === "foldable" ? <span className="absolute inset-y-0 left-1/2 w-px bg-neutral-800" /> : null}
            {props.screen}
          </div>
          <div className="flex items-center gap-1.5 text-read font-medium text-neutral-100">
            <PlatformGlyph platform={props.lease.platform} className="text-neutral-400" />
            {props.name}
          </div>
          <div className="mt-0.5 text-xs text-neutral-500">{props.lease.osVersion || (props.lease.platform === "ios" ? "iOS simulator" : "Android emulator")}</div>
        </div>
        {props.children}
      </div>
    </div>
  );
}

export function DeviceBooting(props: {
  lease: DeviceLeaseSummary;
  name: string;
  formFactor: DeviceFormFactor;
  steps: readonly BootStep[];
  elapsed: string;
  failed: boolean;
  onRetry: () => void;
  onRelease: () => void;
  busy: boolean;
}): React.ReactElement {
  return (
    <DeviceCard
      name={props.name}
      lease={props.lease}
      formFactor={props.formFactor}
      screen={props.failed ? <AlertTriangle size={18} strokeWidth={1.6} className="text-danger" /> : <ActivityPulse size={18} />}
    >
      <div aria-live="polite">
        <div className="mb-2 flex items-baseline justify-between text-xs font-medium text-neutral-400">
          <span>{props.failed ? "Couldn't start" : "Starting"}</span>
          <span className="font-normal tabular-nums text-neutral-500">{props.elapsed}</span>
        </div>
        <ol className="space-y-2.5">
          {props.steps.map((step) => (
            <li key={step.id} className="flex items-start gap-2.5">
              <span className="flex h-5 w-4 shrink-0 items-center justify-center">
                {step.state === "done" ? (
                  <Check size={14} strokeWidth={2.2} aria-hidden className="text-ok" />
                ) : step.state === "active" ? (
                  <ActivityPulse size={11} />
                ) : step.state === "failed" ? (
                  <X size={14} strokeWidth={2.2} aria-hidden className="text-danger" />
                ) : (
                  <span aria-hidden className="h-1.5 w-1.5 rounded-full border border-neutral-600" />
                )}
              </span>
              <div className="min-w-0 flex-1">
                <div
                  className={cn(
                    "text-ui",
                    step.state === "pending" ? "text-neutral-500" : step.state === "failed" ? "text-danger" : step.state === "active" ? "font-medium text-neutral-100" : "text-neutral-300"
                  )}
                >
                  {step.label}
                </div>
                {step.detail ? <div className="text-xs text-neutral-500">{step.detail}</div> : null}
              </div>
              {step.elapsed ? <span className="shrink-0 text-xs leading-5 tabular-nums text-neutral-500">{step.elapsed}</span> : null}
            </li>
          ))}
        </ol>
      </div>
      {props.failed ? (
        <>
          <p role="alert" className="mt-4 text-ui text-neutral-300 [overflow-wrap:anywhere]">
            {props.lease.error}
          </p>
          <div className="mt-4 flex gap-2">
            <Button size="sm" onClick={props.onRetry} disabled={props.busy}>
              Retry
            </Button>
            <Button size="sm" variant="ghost" onClick={props.onRelease} disabled={props.busy}>
              Dismiss
            </Button>
          </div>
        </>
      ) : (
        <div className="mt-5 flex justify-center">
          <Button size="sm" variant="ghost" onClick={props.onRelease} disabled={props.busy}>
            Cancel
          </Button>
        </div>
      )}
    </DeviceCard>
  );
}

export function DeviceGone(props: {
  lease: DeviceLeaseSummary;
  name: string;
  formFactor: DeviceFormFactor;
  kind: "lost" | "suspended";
  onRetry: () => void;
  onRelease: () => void;
  busy: boolean;
}): React.ReactElement {
  const lost = props.kind === "lost";
  return (
    <DeviceCard
      name={props.name}
      lease={props.lease}
      formFactor={props.formFactor}
      screen={lost ? <Unplug size={18} strokeWidth={1.6} className="text-danger" /> : <WifiOff size={18} strokeWidth={1.6} className="text-warn" />}
    >
      <div className="text-center text-ui">
        <p className="font-medium text-neutral-100">{lost ? "This device is gone" : "Can't reach this device's host"}</p>
        <p className="mt-1 text-pretty text-neutral-400 [overflow-wrap:anywhere]">
          {lost ? lostDeviceText(props.lease.error) : "The device keeps running; it comes back when the host does."}
        </p>
      </div>
      <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
        {lost ? (
          <Button size="sm" onClick={props.onRetry} disabled={props.busy}>
            {props.busy ? <Spinner /> : null}
            Open a new {props.name}
          </Button>
        ) : (
          <span className="inline-flex items-center gap-2 pr-1 text-xs text-neutral-400">
            <ActivityPulse size={11} /> Reconnecting
          </span>
        )}
        <Button size="sm" variant="ghost" onClick={props.onRelease} disabled={props.busy}>
          {lost ? "Dismiss" : "Release"}
        </Button>
      </div>
    </DeviceCard>
  );
}

/** The panel with no device to show, and what to do about it. */
export function PanelMessage({ icon, title, hint }: { icon: React.ReactNode; title: string; hint?: string }) {
  return (
    <div className="min-h-0 flex-1">
      <ScreenState icon={icon} title={title} description={hint} />
    </div>
  );
}
