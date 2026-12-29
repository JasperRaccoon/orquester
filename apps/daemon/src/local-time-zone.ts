import { readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { isAbsolute } from "node:path";

/**
 * A `TZ` that is a zone file's path (`:/etc/localtime`) becomes the name of its zone: Node reads only
 * the standard time from such a path, all year. A copy of a zone file is known by its bytes. A path
 * that leads to no named zone stays.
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
  const name = /\/zoneinfo\/(?:posix\/|right\/)?(.+)$/.exec(file)?.[1] ?? zoneOfCopy(file);
  if (name) env.TZ = name;
}

/** The first zone, by name, whose file in the system's zoneinfo directory has the bytes of `file`. */
function zoneOfCopy(file: string): string | undefined {
  try {
    return statSync(file).isFile() ? sameFile("/usr/share/zoneinfo", "", readFileSync(file)) : undefined;
  } catch {
    return undefined;
  }
}

function sameFile(dir: string, prefix: string, bytes: Buffer): string | undefined {
  for (const entry of readdirSync(dir).sort()) {
    if (["posixrules", "localtime", "posix", "right"].includes(entry)) continue;
    const [path, name] = [`${dir}/${entry}`, `${prefix}${entry}`];
    const info = statSync(path, { throwIfNoEntry: false });
    if (info?.isDirectory()) {
      const found = sameFile(path, `${name}/`, bytes);
      if (found !== undefined) return found;
    } else if (info?.size === bytes.length && readFileSync(path).equals(bytes) && isZone(name)) {
      return name;
    }
  }
  return undefined;
}

function isZone(name: string): boolean {
  try {
    return Intl.DateTimeFormat(undefined, { timeZone: name }) !== undefined;
  } catch {
    return false;
  }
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
