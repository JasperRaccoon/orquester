/**
 * A desktop tool's chat row extras: **Show desktop**, which opens the
 * desktop's tab, and the thumbnail of a screenshot the daemon kept (from the authenticated
 * screenshot route with a query token, as a device screenshot's). Mirrors `DeviceRowLink.tsx`.
 * The app's chat host hands them to the timeline's tool rows (`ChatHost.desktopRows`).
 */

import React from "react";
import { Monitor } from "lucide-react";

import { ScreenshotThumb } from "../ui/screenshot-thumb";

import { cn } from "../../lib/cn";
import type { DesktopRowLink } from "../../lib/desktops/chat-rows.logic";
import { jumpToProject, resolveProjectRef } from "../../lib/session-nav";
import { useAppStore } from "../../store/app";

/** The desktop's title as the store knows it (a primitive, so a row re-renders only when it changes). */
export function useDesktopLinkTitle(link: DesktopRowLink | undefined): string | undefined {
  return useAppStore((state) => (link ? state.desktops.find((desktop) => desktop.id === link.desktopId)?.title || undefined : undefined));
}

/** "Show desktop": that desktop's tab; disabled once the desktop closed. */
export function DesktopShowButton({ link }: { link: DesktopRowLink }): React.ReactElement {
  const projectPath = useAppStore((state) => state.desktops.find((desktop) => desktop.id === link.desktopId)?.projectPath);
  const title = useDesktopLinkTitle(link);
  const live = projectPath !== undefined;
  return (
    <button
      type="button"
      data-desktop-link={link.desktopId}
      disabled={!live}
      onClick={(event) => {
        event.stopPropagation();
        if (!projectPath) return;
        const state = useAppStore.getState();
        jumpToProject({ project: resolveProjectRef(projectPath, state.workspaces, state.projects), sessionId: link.desktopId });
      }}
      onKeyDown={(event) => event.stopPropagation()}
      title={live ? `Show ${title ?? "the desktop"}` : "That desktop was closed"}
      className={cn(
        "inline-flex shrink-0 items-center gap-1 rounded px-1 text-micro text-neutral-400 transition-colors coarse:min-h-8 coarse:px-2",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        live ? "can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-100" : "cursor-default text-neutral-600"
      )}
    >
      <Monitor size={11} strokeWidth={1.8} aria-hidden className="shrink-0" />
      <span>Show desktop</span>
    </button>
  );
}

/** A kept screenshot's thumbnail under the row; nothing off HTTP. */
export function DesktopScreenshotThumb({ link, title }: { link: DesktopRowLink; title: string | undefined }): React.ReactElement | null {
  const api = useAppStore((state) => state.api);
  const { desktopId, screenshotId } = link;
  const url = React.useMemo(() => (api && screenshotId ? api.desktopScreenshotUrl(desktopId, screenshotId) : null), [api, desktopId, screenshotId]);
  if (!url) return null;
  const label = `Screenshot of ${title ?? "the desktop"}`;
  return <ScreenshotThumb url={url} label={label} maxWidthClass="max-w-[min(92vw,64rem)]" />;
}
