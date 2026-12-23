import React from "react";
import { createPortal } from "react-dom";
import { cn } from "../../lib/cn";
import { AgentAuthErrorToast } from "./AgentAuthErrorToast";
import { ConnectionStatusToast } from "./ConnectionStatusToast";
import { NoticeToast } from "./NoticeToast";
import { ResumeErrorToast } from "./ResumeErrorToast";
import { UpdateAvailableToast } from "./UpdateAvailableToast";
import { WorkflowRunToast } from "../workflows/runs/WorkflowRunToast";

/**
 * The one floating toast region. Each toast used to portal its own
 * `fixed inset-x-0 top-3` wrapper, so two of them showing at once stacked in
 * the same place and the lower one was unreadable (a refused resume plus a
 * reconnect is exactly the pairing that happens). They now render bare cards
 * into this single column, which lays them out with a gap.
 *
 * Order is by urgency: transport trouble first (it explains why the others may
 * be failing), then a refused resume, then the agent-auth failure (every turn
 * on that thread will fail until it is fixed), then a finished workflow run,
 * then plain notices, then an out-of-date server.
 *
 * The column also bounds the cards on a phone: each is capped to the column's
 * width and long unbroken text (a prompt-derived tab title with a URL in it)
 * wraps anywhere, so a card can never grow past the screen edges. The top
 * offset clears the status bar of an installed PWA and the app's header, so a
 * toast never hides the menu, the project switcher or the tabs; a column taller
 * than the screen scrolls.
 */
export const ToastStack: React.FC = () =>
  createPortal(
    <div
      role="region"
      aria-label="Notifications"
      className={cn(
        "pointer-events-none fixed inset-x-0 z-[95] mx-auto flex max-w-[calc(32rem+1.5rem)] flex-col items-center gap-2 px-3 [overflow-wrap:anywhere] [&>*]:max-w-full",
        // Under the header, never over it: the phone's two rows (menu, project,
        // settings; then the tabs) and the desktop title bar stay usable while a
        // toast is up. A short landscape screen keeps the column to what is left.
        "top-[calc(env(safe-area-inset-top)+6.25rem)] md:top-[calc(env(safe-area-inset-top)+3.25rem)]",
        "max-h-[calc(100dvh-env(safe-area-inset-top)-7rem)] overflow-y-auto overscroll-contain pb-6 [scrollbar-width:none] md:max-h-[calc(100dvh-env(safe-area-inset-top)-4rem)] [&::-webkit-scrollbar]:hidden",
        "[&>*]:shrink-0",
        // Each card drops in as it appears; still where motion is reduced.
        "[&>*]:animate-toast-in motion-reduce:[&>*]:animate-none"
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
