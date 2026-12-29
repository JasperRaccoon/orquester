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
