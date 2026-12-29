/** The desktop fixture shared by the desktop tests (not a test file itself). */

import type { DesktopSummary } from "@orquester/api";

export function desktop(overrides: Partial<DesktopSummary> & { id: string }): DesktopSummary {
  return {
    projectPath: "/w/acme/app",
    title: `Desktop ${overrides.id}`,
    order: 0,
    createdAt: "2026-09-30T10:00:00.000Z",
    display: 10,
    size: { width: 1280, height: 800 },
    renderThreads: 4,
    status: "running",
    audio: "available",
    apps: [],
    windows: [],
    activeWindowId: null,
    ...overrides
  };
}
