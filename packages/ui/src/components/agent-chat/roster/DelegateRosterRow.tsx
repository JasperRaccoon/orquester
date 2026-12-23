/**
 * A delegated chat's roster row (§7.6): a task this chat gave another chat (`create_session` with
 * `delegate: true`), listed beside the provider's own subagents in the same row (`RosterRow.tsx`):
 * its title, its latest word, agent · model · account, with the same state mark.
 * It is a chat tab, not a task of this thread: the row opens that tab instead of a drill-in.
 */

import React from "react";

import { cn } from "../../../lib/cn";
import { isDelegateLive, type DelegateChildView } from "../../../lib/agent-chat/delegates.logic";
import { DelegateAvatar, delegateStatusVisual } from "../delegates/DelegateParts";
import { openDelegateTab, useDelegateMetaLine } from "../delegates/delegate-tabs";
import { ROSTER_ROW, ROSTER_ROW_BUTTON, RosterRowCells, RosterStateMark, rosterRowPresence } from "./RosterRow";

export function DelegateRosterRow({
  view,
  fading = false
}: {
  view: DelegateChildView;
  /** Rendered, but on its way out after the parent's turn settled. */
  fading?: boolean;
}): React.ReactElement {
  const visual = delegateStatusVisual(view.status);
  const meta = useDelegateMetaLine(view);
  const live = isDelegateLive(view.status);
  const threadId = view.ref.threadId;
  return (
    <button
      type="button"
      onClick={() => {
        if (threadId !== null) openDelegateTab(threadId);
      }}
      disabled={threadId === null}
      aria-label={`${view.title} — delegated chat, ${visual.label}. Open its tab`}
      data-delegate-child={threadId ?? view.ref.callId}
      data-status={view.status}
      className={cn("ac-enter", ROSTER_ROW, ROSTER_ROW_BUTTON, rosterRowPresence(fading, !live))}
    >
      <RosterRowCells
        mark={<RosterStateMark tone={visual.tone} pulse={visual.pulse} ping={visual.ping} />}
        name={
          <>
            <DelegateAvatar refId={view.refId} className="mr-1 h-4 w-4 bg-transparent align-[-3px] ring-0" />
            {view.title}
          </>
        }
        activity={
          view.status === "needs-input"
            ? `Needs input${view.preview ? ` · ${view.preview}` : ""}`
            : (view.preview ?? visual.label)
        }
        activityClassName={
          view.status === "needs-input" ? "text-warn-300" : view.status === "failed" ? "text-danger-300" : undefined
        }
        metrics={meta || "delegated chat"}
        startedAt={view.startedAt}
        endedAt={view.endedAt}
        live={live}
      />
      <span className="sr-only">{visual.label}</span>
    </button>
  );
}
