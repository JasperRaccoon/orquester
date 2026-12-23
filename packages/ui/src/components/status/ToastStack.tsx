import React, { useLayoutEffect, useState } from "react";
import { createPortal } from "react-dom";
import { cn } from "../../lib/cn";
import { useAppStore } from "../../store/app";
import { AgentAuthErrorToast } from "./AgentAuthErrorToast";
import { ConnectionStatusToast } from "./ConnectionStatusToast";
import { NoticeToast } from "./NoticeToast";
import { ResumeErrorToast } from "./ResumeErrorToast";
import { UpdateAvailableToast } from "./UpdateAvailableToast";
import { WorkflowRunToast } from "../workflows/runs/WorkflowRunToast";

/** The main pane's box, followed through every resize (a docked panel, the sidebar, the keyboard). */
interface PaneBox {
  top: number;
  left: number;
  width: number;
  height: number;
}

function usePaneBox(): PaneBox | null {
  const [box, setBox] = useState<PaneBox | null>(null);
  useLayoutEffect(() => {
    const pane = document.querySelector("main");
    if (!pane) return undefined;
    const measure = () => {
      const { top, left, width, height } = pane.getBoundingClientRect();
      setBox((at) =>
        width === 0 || (at && at.top === top && at.left === left && at.width === width && at.height === height)
          ? at
          : { top, left, width, height }
      );
    };
    measure();
    window.addEventListener("resize", measure);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(pane);
    return () => {
      window.removeEventListener("resize", measure);
      observer?.disconnect();
    };
  }, []);
  return box;
}

/**
 * The one floating toast region. Each toast used to portal its own
 * `fixed inset-x-0 top-3` wrapper, so two of them showing at once stacked in
 * the same place and the lower one was unreadable (a refused resume plus a
 * reconnect is exactly the pairing that happens). They now render bare cards
 * into this single column.
 *
 * Order is by urgency: transport trouble first (it explains why the others may
 * be failing), then a refused resume, then the agent-auth failure (every turn
 * on that thread will fail until it is fixed), then a finished workflow run,
 * then plain notices, then an out-of-date server.
 *
 * The column lives in the main pane's top corner, measured rather than guessed:
 * under the header and the tabs, beside a docked panel, and far from the
 * composer at the bottom. On a phone a card takes the pane's width; long
 * unbroken text (a prompt-derived tab title with a URL in it) wraps anywhere.
 * A column taller than the pane scrolls.
 */
export const ToastStack: React.FC = () => {
  const box = usePaneBox();
  const drawerOpen = useAppStore((s) => s.sidebarDrawerOpen);
  return createPortal(
    <div
      role="region"
      aria-label="Notifications"
      style={
        box
          ? { top: box.top, left: box.left, width: box.width, maxHeight: box.height }
          : undefined
      }
      className={cn(
        "pointer-events-none fixed flex flex-col items-center px-2 pb-8 pt-2 [overflow-wrap:anywhere] sm:items-end sm:px-3 sm:pt-3",
        // Under a phone's open menu, not over it.
        drawerOpen ? "z-30" : "z-[95]",
        // Before the pane is measured: under the phone's two header rows, the desktop's one.
        !box && "inset-x-0 top-[calc(env(safe-area-inset-top)+6.25rem)] md:top-[calc(env(safe-area-inset-top)+3.25rem)]",
        "overflow-y-auto overscroll-contain [scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
        // On a landscape phone the opened connection details have the column to themselves: a second card would reach the composer.
        "short:[&:has([aria-expanded=true])>*:not(:first-child)]:hidden",
        "[&>*]:max-w-full [&>*]:shrink-0 sm:[&>*]:max-w-[23rem]"
      )}
    >
      <ConnectionStatusToast />
      <ResumeErrorToast />
      <AgentAuthErrorToast />
      <WorkflowRunToast />
      <NoticeToast />
      <UpdateAvailableToast />
    </div>,
    document.body
  );
};
