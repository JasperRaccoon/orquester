/** Small pieces the fleet view shares: tones, a meter, the device glyph. */

import React from "react";

import type { DeviceFormFactor, DevicePlatform } from "@orquester/api";

import { cn } from "../../lib/cn";
import type { FleetTone } from "./fleet.logic";

/** `info` is what is under way now, so it wears the accent; "ok" needs no colour of its own. */
export const TONE_TEXT: Readonly<Record<FleetTone, string>> = {
  ok: "text-neutral-300",
  info: "text-accent",
  warn: "text-warn",
  danger: "text-danger",
  muted: "text-neutral-500"
};

const TONE_FILL: Readonly<Record<FleetTone, string>> = {
  ok: "bg-neutral-400",
  info: "bg-neutral-400",
  warn: "bg-warn",
  danger: "bg-danger",
  muted: "bg-neutral-500"
};

/** A filled bar: `fill` 0–1, neutral until it is worth noticing. */
export const Meter: React.FC<{ fill: number; tone: FleetTone; label: string; className?: string }> = ({ fill, tone, label, className }) => (
  <div
    role="meter"
    aria-label={label}
    aria-valuemin={0}
    aria-valuemax={100}
    aria-valuenow={Math.round(fill * 100)}
    className={cn("h-1 w-full overflow-hidden rounded-full bg-neutral-800", className)}
  >
    <div
      className={cn("h-full rounded-full transition-[width] duration-500 ease-out-expo motion-reduce:transition-none", TONE_FILL[tone])}
      style={{ width: `${Math.max(0, Math.min(1, fill)) * 100}%` }}
    />
  </div>
);

/**
 * The device's outline at icon size: a phone (an island on iOS, a punch hole on Android), a
 * tablet, or an open foldable. Drawn with the current colour.
 */
export const DeviceGlyph: React.FC<{ platform: DevicePlatform; formFactor: DeviceFormFactor; size?: number; className?: string }> = ({
  platform,
  formFactor,
  size = 16,
  className
}) => (
  <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth={1.3} aria-hidden className={cn("shrink-0", className)}>
    {formFactor === "tablet" ? (
      <>
        <rect x={2.5} y={1.5} width={11} height={13} rx={1.6} />
        <circle cx={8} cy={3.4} r={0.45} fill="currentColor" stroke="none" />
      </>
    ) : formFactor === "foldable" ? (
      <>
        <rect x={1.5} y={2.5} width={13} height={11} rx={1.5} />
        <path d="M8 2.5v11" strokeDasharray="1.2 1.1" />
      </>
    ) : (
      <>
        <rect x={4.25} y={1} width={7.5} height={14} rx={1.8} />
        {platform === "ios" ? (
          <rect x={6.6} y={2.3} width={2.8} height={0.9} rx={0.45} fill="currentColor" stroke="none" />
        ) : (
          <circle cx={8} cy={2.8} r={0.5} fill="currentColor" stroke="none" />
        )}
      </>
    )}
  </svg>
);

/** "iOS 26" / "Android 15" — or the platform's name when the OS is unknown. */
export function platformText(platform: DevicePlatform, osVersion: string): string {
  return osVersion.trim() || (platform === "ios" ? "iOS" : "Android");
}
