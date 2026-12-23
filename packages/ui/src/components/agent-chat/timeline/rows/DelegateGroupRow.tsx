/**
 * The subagent strip: the chats this one delegated tasks to in one turn (`create_session` with
 * `delegate: true`), as one live card — overlapping agent avatars, "N subagents", a status line
 * ("4 working · 1 done") and an elapsed timer while any of them works; expanded, one line per
 * child with its status, agent, model and account, its latest progress or result, and "Open".
 *
 * The row holds ids only (`delegate-group`, rows.logic); everything live comes from the children's
 * tab summaries, through the chat host (`ChatHost.delegates`; in the app, its store, kept fresh by
 * the `sessions` bus). A child whose tab was closed keeps its line, shown closed, with Open
 * disabled. A host with no tabs (the embed) knows nothing of the children's tabs: each child
 * shows as its call recorded it — its title — with no status, clock or Open, and never as
 * closed.
 *
 * *T3: `MessagesTimeline.tsx` `V2SubagentGroup` and `V2LifecycleRow`.*
 */

import React from "react";
import { ArrowUpRight } from "lucide-react";

import { cn } from "../../../../lib/cn";
import { ActivityPulse } from "../../../ui/activity-pulse";
import { Unfold } from "../Unfold";
import type { AgentChatTimelineRow } from "../../../../lib/agent-chat/contracts";
import {
  delegateChildView,
  delegateGroupLabel,
  delegateGroupTiming,
  summarizeDelegateStatuses,
  type DelegateChildRef,
  type DelegateChildView
} from "../../../../lib/agent-chat/delegates.logic";
import { useChatHost } from "../../chat-host";
import { DisclosureChevron, ElapsedTicker, StatusDot } from "../../primitives";
import {
  DelegateAvatar,
  DelegateAvatars,
  delegateStatusVisual,
  delegateSummaryTone
} from "../../delegates/DelegateParts";
import { useTimelineRowContext } from "../context";

type Row<K extends AgentChatTimelineRow["kind"]> = Extract<AgentChatTimelineRow, { kind: K }>;

/** No host tabs: each child as its call recorded it. */
function useRecordedChildViews(refs: readonly DelegateChildRef[]): DelegateChildView[] {
  return React.useMemo(() => refs.map((ref) => delegateChildView(ref, undefined)), [refs]);
}

const useNoMetaLine = (): string => "";

export const DelegateGroupRow = React.memo(function DelegateGroupRow({
  row
}: {
  row: Row<"delegate-group">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  const expanded = ctx.isExpanded(row.groupId);
  const delegates = useChatHost().delegates;
  // No host tabs: how a child fares is unknown here, so nothing claims it.
  const recorded = delegates === undefined;
  const useChildViews = delegates?.useChildViews ?? useRecordedChildViews;
  const views = useChildViews(row.children);
  const statuses = views.map((view) => view.status);
  const summary = recorded ? null : summarizeDelegateStatuses(statuses);
  const timing = delegateGroupTiming(views);
  const label = delegateGroupLabel(views.length);
  const panelId = `${row.groupId}:children`;
  // A settled group with no end any child reports claims no duration.
  const showTimer = !recorded && timing.startedAt !== null && (timing.live || timing.endedAt !== null);

  return (
    <section
      aria-label={label}
      data-delegate-group={row.groupId}
      className="overflow-hidden rounded-lg bg-neutral-900"
    >
      <button
        type="button"
        aria-expanded={expanded}
        aria-controls={panelId}
        aria-label={summary === null ? label : `${label}: ${summary}`}
        onClick={() => ctx.setExpanded(row.groupId, !expanded)}
        className={cn(
          "flex w-full min-w-0 items-center gap-3 px-4 py-2.5 text-left transition-colors",
          "can-hover:hover:bg-neutral-800/50 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent"
        )}
      >
        <DelegateAvatars refIds={views.map((view) => view.refId)} />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-ui font-medium text-neutral-100">{label}</span>
          {summary !== null ? (
            <span className={cn("block truncate text-xs", delegateSummaryTone(statuses))} title={summary}>
              {summary}
            </span>
          ) : null}
        </span>
        {showTimer ? (
          <span className="ac-tabular shrink-0 text-xs text-neutral-500">
            <ElapsedTicker startedAt={timing.startedAt} endedAt={timing.endedAt} live={timing.live} />
          </span>
        ) : null}
        <DisclosureChevron open={expanded} />
      </button>
      <Unfold open={expanded} className="px-2 pb-2">
        <ul id={panelId} className="flex flex-col gap-0.5">
          {views.map((view) => (
            <DelegateChildLine key={view.ref.callId} view={view} recorded={recorded} />
          ))}
        </ul>
      </Unfold>
    </section>
  );
});

/**
 * One child: status dot, agent, title and status word, agent · model · account, preview, Open.
 * `recorded` (no host tabs): the title alone, as the call recorded it.
 */
function DelegateChildLine({ view, recorded }: { view: DelegateChildView; recorded: boolean }): React.ReactElement {
  const visual = delegateStatusVisual(view.status);
  const delegates = useChatHost().delegates;
  const useMetaLine = delegates?.useMetaLine ?? useNoMetaLine;
  const meta = useMetaLine(view);
  const threadId = view.ref.threadId;
  const openable = threadId !== null && view.status !== "closed";
  return (
    <li
      data-delegate-child={threadId ?? view.ref.callId}
      data-status={recorded ? undefined : view.status}
      className={cn("flex min-w-0 items-start gap-2.5 rounded-md px-2 py-2", !recorded && view.status === "closed" && "opacity-70")}
    >
      {recorded ? null : (
        <span className="flex h-5 w-3 shrink-0 items-center justify-center">
          {/* Working is the pulse; a dot asks for the user or says how it ended. */}
          {visual.pulse ? (
            <ActivityPulse size={10} label={visual.label} />
          ) : (
            <StatusDot tone={visual.tone} size="xs" ping={visual.ping} label={visual.label} />
          )}
        </span>
      )}
      <DelegateAvatar refId={view.refId} className="h-5 w-5 ring-0" />
      <span className="min-w-0 flex-1">
        <span className="flex min-w-0 items-baseline gap-1.5">
          <span className="min-w-0 truncate text-ui font-medium text-neutral-200" title={view.title}>
            {view.title}
          </span>
          {recorded ? null : (
            <span
              className={cn(
                "shrink-0 text-xs",
                view.status === "needs-input"
                  ? "text-warn-300"
                  : view.status === "failed"
                    ? "text-danger-300"
                    : "text-neutral-500"
              )}
            >
              {visual.label}
            </span>
          )}
        </span>
        {meta ? (
          <span className="block truncate text-xs text-neutral-500" title={meta}>
            {meta}
          </span>
        ) : null}
        {view.preview ? (
          <span className="mt-1 line-clamp-2 block break-words text-ui text-neutral-400">{view.preview}</span>
        ) : !recorded && view.status === "closed" ? (
          <span className="mt-0.5 block text-xs text-neutral-500">Its tab was closed.</span>
        ) : null}
      </span>
      {delegates ? (
        <button
          type="button"
          disabled={!openable}
          onClick={() => {
            if (threadId !== null) delegates.open(threadId);
          }}
          title={openable ? `Open “${view.title}”` : view.status === "closed" ? "That chat's tab was closed" : "Opening the chat…"}
          aria-label={openable ? `Open ${view.title}` : `${view.title} cannot be opened`}
          className={cn(
            "inline-flex h-7 shrink-0 items-center gap-0.5 rounded-md px-2 text-xs font-medium transition-colors coarse:h-10 coarse:px-3",
            "focus:outline-none focus-visible:ring-1 focus-visible:ring-accent",
            openable
              ? "text-neutral-300 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50"
              : "cursor-not-allowed text-neutral-600"
          )}
        >
          Open
          <ArrowUpRight size={12} strokeWidth={1.8} aria-hidden />
        </button>
      ) : null}
    </li>
  );
}
