/**
 * What the profile panels say about themselves over their list: the one-line
 * feedback of a change (what it did, or why it did not) with its Dismiss, and
 * the note about records that could not be read. Shared by Agent Profiles and
 * Agent config, so both read the same.
 */

import React from "react";
import { AlertTriangle } from "lucide-react";

import type { SessionProfilesNotice } from "../../../lib/session-profiles/store";
import { RailNotice } from "../primitives";

export const NoticeLine: React.FC<{
  notice: SessionProfilesNotice;
  onDismiss: () => void;
  /** Read it out (the default). A panel with live regions of its own passes `false`. */
  announce?: boolean;
}> = ({ notice, onDismiss, announce = true }) => (
  <div data-session-profiles-notice={notice.tone}>
    <RailNotice tone={notice.tone === "ok" ? "ok" : "danger"} onDismiss={onDismiss} announce={announce}>
      {notice.text}
    </RailNotice>
  </div>
);

/** Records on disk that could not be read: what that means, then each one and why. */
export const UnreadableNote: React.FC<{
  children: React.ReactNode;
  entries: readonly { name?: string | undefined; message: string }[];
}> = ({ children, entries }) => (
  <div role="note" className="!mt-3 flex items-start gap-2 rounded-lg bg-neutral-800/50 px-2.5 py-2 text-xs">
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
