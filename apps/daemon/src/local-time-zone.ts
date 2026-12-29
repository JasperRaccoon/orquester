import { realpathSync } from "node:fs";
import { isAbsolute } from "node:path";

/**
 * A `TZ` that is a zone file's path (`:/etc/localtime`) becomes the name of its zone: Node reads only
 * the standard time from such a path, all year. A path that leads to no named zone stays.
 */
export function nameTimeZoneFile(env: NodeJS.ProcessEnv): void {
  const path = env.TZ?.replace(/^:/, "");
  if (!path || !isAbsolute(path)) return;
  let file: string;
  try {
    file = realpathSync(path);
  } catch {
    return;
  }
  const name = /\/zoneinfo\/(?:posix\/|right\/)?(.+)$/.exec(file)?.[1];
  if (name) env.TZ = name;
}

/**
 * The daemon host's own zone: its IANA name, else its offset as `±HH:MM`, UTC when that is none. For a `TZ` that is
 * no zone id (`JST-9`) Node reports no name, `Etc/Unknown`, or an offset with the wrong sign (`GMT-1`).
 */
export function hostTimeZone(): string {
  const { timeZone } = Intl.DateTimeFormat().resolvedOptions();
  if (timeZone && !/^(?:[+-]|Etc\/Unknown$)/.test(timeZone)) return timeZone;
  const minutes = -new Date().getTimezoneOffset();
  if (minutes === 0) return "UTC";
  const digits = (n: number) => String(Math.floor(n)).padStart(2, "0");
  return `${minutes < 0 ? "-" : "+"}${digits(Math.abs(minutes) / 60)}:${digits(Math.abs(minutes) % 60)}`;
}
