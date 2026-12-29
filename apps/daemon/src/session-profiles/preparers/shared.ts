/** What more than one agent's preparer needs. */

import { chmod, mkdir, open } from "node:fs/promises";
import { dirname } from "node:path";
import type { ClaudePreparedHooks } from "../manifest/claude.ts";
import type { ResolvedHook } from "../resolve.ts";

/** Writes `text` to a new file with `mode` (dirs made 0700). */
export async function writeNew(path: string, text: string, mode: number): Promise<void> {
  await mkdir(dirname(path), { recursive: true, mode: 0o700 });
  const handle = await open(path, "wx", mode);
  try {
    await handle.writeFile(text);
  } finally {
    await handle.close();
  }
  await chmod(path, mode);
}

/** The profile's hooks in Claude's `settings.hooks` format, which is Grok's hook file's too, grouped by event then matcher. */
export function groupedHooks(hooks: readonly ResolvedHook[]): ClaudePreparedHooks {
  const out: ClaudePreparedHooks = {};
  for (const hook of hooks) {
    const groups = (out[hook.event] ??= []);
    let group = groups.find((entry) => entry.matcher === hook.matcher);
    if (group === undefined) {
      group = { ...(hook.matcher !== undefined ? { matcher: hook.matcher } : {}), hooks: [] };
      groups.push(group);
    }
    group.hooks.push({
      type: "command",
      command: hook.command,
      ...(hook.timeoutSec !== undefined ? { timeout: hook.timeoutSec } : {})
    });
  }
  return out;
}
