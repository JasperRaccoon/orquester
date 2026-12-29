// What the desktop manager's tests share: a host that can run desktops, the scripts' atomic write, a
// tracker without an X server, and the wait for a desktop's state.

import { rename, writeFile } from "node:fs/promises";
import type { DesktopHostStatus, DesktopSummary } from "@orquester/api";
import type { DesktopManager } from "./manager.ts";

export const HOST: DesktopHostStatus = {
  available: true,
  audioAvailable: false,
  tools: [],
  ffmpegPulse: false,
  ffmpegOpus: false,
  renderNode: false,
  tmuxUsable: true,
  warnings: [],
  installHint: null
};

export async function atomicWrite(path: string, value: string): Promise<void> {
  await writeFile(`${path}.tmp`, value);
  await rename(`${path}.tmp`, path);
}

export const noTracker = {
  on: () => noTracker,
  start: async () => {
    throw new Error("no X server in this test");
  },
  stop: () => {},
  snapshot: () => ({ windows: [], activeWindowId: null })
};

/** The desktop's summary once it satisfies `predicate` (now, or at an `updated`). */
export function until(manager: DesktopManager, id: string, predicate: (summary: DesktopSummary) => boolean): Promise<DesktopSummary> {
  const current = manager.get(id);
  if (current && predicate(current)) return Promise.resolve(current);
  return new Promise((resolve) => {
    const listener = (summary: DesktopSummary) => {
      if (summary.id !== id || !predicate(summary)) return;
      manager.off("updated", listener);
      resolve(summary);
    };
    manager.on("updated", listener);
  });
}
