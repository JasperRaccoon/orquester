/**
 * What the profile panels say about themselves over their list: the one-line
 * feedback of a change (what it did, or why it did not) with its Dismiss, and
 * the note about records that could not be read. Shared by Agent Profiles and
 * Agent config, so both read the same.
 */

import React from "react";
import { AlertTriangle, Check, X } from "lucide-react";

import { cn } from "../../../lib/cn";
import type { SessionProfilesNotice } from "../../../lib/session-profiles/store";

export const NoticeLine: React.FC<{
  notice: SessionProfilesNotice;
  sheet: boolean;
  onDismiss: () => void;
  /** Read it out (the default). A panel with live regions of its own passes `false`. */
  announce?: boolean;
}> = ({ notice, sheet, onDismiss, announce = true }) => (
  <div
    data-session-profiles-notice={notice.tone}
    role={announce ? (notice.tone === "error" ? "alert" : "status") : undefined}
    className={cn(
      "flex animate-fade-in items-start gap-2 rounded-lg px-2.5 py-2 text-xs leading-5 motion-reduce:animate-none",
      notice.tone === "ok" ? "bg-neutral-800/50 text-neutral-200" : "bg-danger-soft/40 text-danger-300"
    )}
  >
    {notice.tone === "ok" ? (
      <Check size={13} aria-hidden className="mt-[3px] shrink-0 text-ok" />
    ) : (
      <AlertTriangle size={13} aria-hidden className="mt-[3px] shrink-0" />
    )}
    <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{notice.text}</span>
    <button
      type="button"
      title="Dismiss"
      onClick={onDismiss}
      className={cn(
        "-mr-1 inline-flex shrink-0 items-center justify-center rounded text-neutral-400 transition-colors can-hover:hover:bg-neutral-50/10 can-hover:hover:text-neutral-100",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        sheet ? "-my-2.5 h-10 w-10" : "-my-0.5 h-6 w-6 coarse:-my-2.5 coarse:h-10 coarse:w-10"
      )}
    >
      <X size={13} aria-hidden />
      <span className="sr-only">Dismiss</span>
    </button>
  </div>
);

/** Records on disk that could not be read: what that means, then each one and why. */
export const UnreadableNote: React.FC<{
  children: React.ReactNode;
  entries: readonly { name?: string | undefined; message: string }[];
}> = ({ children, entries }) => (
  <div role="note" className="flex items-start gap-2 rounded-lg bg-warn-soft/30 px-2.5 py-2 text-xs">
    <AlertTriangle size={13} aria-hidden className="mt-[3px] shrink-0 text-warn" />
    <div className="min-w-0 flex-1 space-y-1.5">
      <p className="leading-5 text-neutral-200">{children}</p>
      <ul className="space-y-1.5">
        {entries.map((entry, index) => (
          <li key={`${entry.name ?? "entry"}:${index}`} className="min-w-0 leading-4 [overflow-wrap:anywhere]">
            {entry.name ? <span className="block font-mono text-micro text-neutral-300">{entry.name}</span> : null}
            <span className="block text-neutral-400">{entry.message}</span>
          </li>
        ))}
      </ul>
    </div>
  </div>
);
