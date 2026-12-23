import React from "react";
import { ClipboardList, Download, Minimize2, Target } from "lucide-react";

import { cn } from "../../../../lib/cn";
import { clipGoalText } from "../../../../lib/agent-chat/goal.logic";
import type { AgentChatTimelineRow } from "../../../../lib/agent-chat/contracts";
import { wholePlanMarkdown } from "../../../../lib/agent-chat/plan.logic";
import {
  COMPACTING_LABEL,
  compactionLabel,
  goalMarkerStats,
  planFileName,
  planBodyMarkdown,
  proposedPlanTitle
} from "../row-format";
import {
  ChatIconButton,
  CopyButton,
  DisclosureChevron,
  ElapsedTicker,
  IndeterminateBar,
  ShimmerText
} from "../../primitives";
import { ActivityPulse } from "../../../ui/activity-pulse";
import { Badge } from "../../../ui/badge";
import { Button } from "../../../ui/button";
import { Unfold } from "../Unfold";
import { TRAIL_LINE, TrailSlot } from "./Trail";
import { compactRequestLabel } from "../row-chrome";
import { useTimelineRowContext } from "../context";
import { ChatMarkdown } from "../markdown/ChatMarkdown";
import { QUOTE_SOURCE_ATTR } from "../quote-selection";
import { ChangedFilesCard } from "./ChangedFilesCard";

type Row<K extends AgentChatTimelineRow["kind"]> = Extract<AgentChatTimelineRow, { kind: K }>;

/**
 * A hairline that carries a centred label: "everything above this was
 * summarised".
 *
 * Three markers exist and only two reach this row: `compacted` is this
 * hairline, `compaction-failed` is the same hairline in the danger tone with
 * the provider's own reason under it — the conversation is *unchanged* after a
 * failure and the user has to be able to tell that from a successful one —
 * and `compacting` never projects a row at all (it is the live placeholder's
 * label; see `rows.logic.ts`).
 *
 * A successful marker also **carries the provider's summary**, and this row is
 * the only place it can be read: after a compaction it is the agent's entire
 * memory of the conversation above, and everything else is gone. Collapsed by
 * default, exactly as the CLI's own `ctrl+o` keeps it — the marker is a
 * divider, not a wall of text — and rendered as markdown, because that is what
 * the provider wrote. A summary long enough to have met §5.6's wire cap says
 * so and offers the full read (`GET …/items/:itemId`, the same path a
 * truncated tool output uses).
 */
export const CompactionRow = React.memo(function CompactionRow({
  row
}: {
  row: Row<"context-compaction">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  const label = compactionLabel(row);
  const failed = row.failed === true;
  const summary = failed ? undefined : row.summary;
  const expanded = ctx.isExpanded(row.id);
  return (
    <div className={cn("text-xs", failed ? "text-danger" : "text-neutral-400")}>
      <div role="separator" aria-label={label} className="ac-hairline py-1">
        {/* On a narrow column the label wraps under its rules rather than run
            off the edge; the toggle keeps its words together. */}
        <span className="flex min-w-0 flex-wrap items-center justify-center gap-x-1.5 gap-y-0.5 text-center">
          <span className="flex min-w-0 items-center gap-1.5">
            <Minimize2 size={12} strokeWidth={1.8} aria-hidden className="shrink-0" />
            <span className="min-w-0">{label}</span>
          </span>
          {summary !== undefined ? (
            <button
              type="button"
              aria-expanded={expanded}
              onClick={() => ctx.setExpanded(row.id, !expanded)}
              className="shrink-0 whitespace-nowrap rounded px-1 font-medium text-neutral-200 underline-offset-2 transition-colors can-hover:hover:text-neutral-50 can-hover:hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:px-2 coarse:py-3"
            >
              {expanded ? "Hide summary" : "Show summary"}
            </button>
          ) : null}
        </span>
      </div>
      {failed && row.detail ? (
        <p className="select-text whitespace-pre-wrap px-1 pb-0.5 text-center leading-relaxed [overflow-wrap:anywhere]">
          {row.detail}
        </p>
      ) : null}
      <Unfold open={summary !== undefined && expanded} className="pb-1 pt-2">
        <div className="ac-well min-w-0 rounded-lg bg-neutral-900 px-4 py-3.5">
          <ChatMarkdown text={summary ?? ""} onOpenFile={ctx.onOpenFile} className="text-sm leading-[1.6] text-neutral-300" />
          {row.summaryTruncated === true && ctx.onLoadFullOutput ? (
            <button
              type="button"
              onClick={() => ctx.onLoadFullOutput?.(row.id)}
              className="-mx-1.5 mt-1.5 rounded-md px-1.5 py-1 text-xs font-medium text-neutral-400 transition-colors can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:py-2.5"
            >
              Load the full summary
            </button>
          ) : null}
        </div>
      </Unfold>
    </div>
  );
});

/**
 * A goal's landmark in the conversation (goals §8.4): set, checked, paused,
 * resumed, stopped, achieved, failed, cleared. The compaction marker's
 * hairline, carrying a target — it is the same kind of fact, something about
 * the thread as a whole that happened HERE — and never `progress`, which only
 * keeps the chip current.
 *
 * The label is the row's own summary, which already quotes the objective and
 * the last check (cut to 200 characters); a long one wraps and the rules give
 * way, rather than being clipped off the edge. The objective is one hover
 * away, capped at 200 characters like every name that quotes it. An ended goal adds one muted line of what it cost, and a goal
 * that can't be met reads in the danger tone, like every other failed row.
 */
export const GoalMarkerRow = React.memo(function GoalMarkerRow({
  row
}: {
  row: Row<"goal-marker">;
}): React.ReactElement {
  const failed = row.change === "failed";
  const stats = goalMarkerStats(row);
  return (
    <div className={cn("text-xs", failed ? "text-danger" : "text-neutral-400")}>
      <div
        role="separator"
        aria-label={row.label}
        title={row.objective !== undefined ? clipGoalText(row.objective) : undefined}
        className="ac-hairline py-1"
      >
        <span className="flex min-w-0 items-center gap-1.5">
          <Target size={12} strokeWidth={1.8} aria-hidden className="shrink-0" />
          <span className="min-w-0 break-words">{row.label}</span>
        </span>
      </div>
      {stats !== null ? (
        <p className="ac-tabular pb-0.5 text-center text-xs text-neutral-500">{stats}</p>
      ) : null}
    </div>
  );
});

/**
 * The user's own `/compact` submission (§4.6.5(b)).
 *
 * The host persists the command verbatim as a user message so the thread's
 * record is exactly what was sent; the timeline re-recognises it by string
 * comparison and renders **a compaction marker rather than a bubble** — a
 * literal `/compact` speech bubble reads as the user talking to the agent,
 * which is the one thing it is not.
 *
 * The marker that follows it carries the before/after token counts, so this one
 * deliberately says only that the compaction was asked for: request, then
 * result. It is styled as the same hairline so the pair reads as one event.
 * *T3: `ChatView.tsx:735-738` (`isCompactCommandMessage`) excludes the message
 * and places the marker in its stead.*
 */
export const CompactRequestRow = React.memo(function CompactRequestRow({
  row
}: {
  row: Row<"message">;
}): React.ReactElement {
  // Idle compaction's own `/compact` reads as automatic.
  const label = compactRequestLabel(row.message);
  return (
    <div
      role="separator"
      aria-label={label}
      className="ac-hairline py-1 text-xs text-neutral-400"
    >
      <span className="flex min-w-0 items-center gap-1.5 text-center">
        <Minimize2 size={12} strokeWidth={1.8} aria-hidden className="shrink-0" />
        <span className="min-w-0">{label}</span>
      </span>
    </div>
  );
});

/** A turn's own line: what it is doing or how long it took, then a hairline to the column's edge. */
const TURN_LINE = "group/timeline-row ac-tabular relative flex h-7 min-w-0 items-center gap-3 text-ui coarse:h-9";
const TURN_RULE = <span aria-hidden className="h-px min-w-4 flex-1 bg-neutral-800" />;

/** The settled-turn fold: "Worked for 3m 12s". */
export const TurnFoldRow = React.memo(function TurnFoldRow({
  row
}: {
  row: Row<"turn-fold">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  return (
    <div className={TURN_LINE}>
      <button
        type="button"
        aria-expanded={row.expanded}
        onClick={() => ctx.setTurnExpanded(row.turnId, !row.expanded)}
        className="-mx-1.5 flex h-full min-w-0 cursor-pointer select-none items-center gap-1 rounded-md px-1.5 text-neutral-400 transition-colors can-hover:hover:bg-neutral-900 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent"
      >
        <span className="min-w-0 truncate">{row.label}</span>
        <DisclosureChevron open={row.expanded} />
      </button>
      {TURN_RULE}
    </div>
  );
});

/**
 * The working row: the turn is alive.
 *
 * It is the settled fold's own line while the turn runs — the same place, the
 * same hairline — so a turn that ends changes its words and nothing else. It
 * stands still on purpose: what is happening now is the trail's last row, and
 * the pulse is there.
 *
 * A compaction also **drops the elapsed ticker** and grows an indeterminate
 * bar. The timer is the honest readout for a turn whose rows keep arriving; a
 * compaction produces no rows for minutes, so a climbing number beside a
 * frozen timeline is exactly what made the owner think the thread had hung.
 * The bar says "still moving" without pretending to know how far along it is.
 */
export const WorkingRow = React.memo(function WorkingRow({
  row
}: {
  row: Row<"working">;
}): React.ReactElement {
  const compacting = row.compacting === true;
  return (
    <div>
      <div className={TURN_LINE}>
        {compacting ? (
          <span className="flex min-w-0 items-center gap-2.5">
            <ActivityPulse size={11} />
            <ShimmerText live className="min-w-0 truncate">
              {COMPACTING_LABEL}
            </ShimmerText>
          </span>
        ) : (
          <span className="shrink-0 text-neutral-400">
            {row.createdAt === null ? (
              "Working…"
            ) : (
              <>
                Working for <ElapsedTicker startedAt={row.createdAt} live />
              </>
            )}
          </span>
        )}
        {TURN_RULE}
      </div>
      {compacting ? <IndeterminateBar live className="mt-1" /> : null}
    </div>
  );
});

/**
 * Reserves the activity row's height while nothing has arrived yet.
 *
 * **Silent during a compaction.** The working row above it is already saying
 * `Compacting context…` with the bar under it; a second live label repeating
 * the same fact reads as two things happening at once. The box stays so the
 * timeline does not jump when the phase ends and `Thinking` comes back.
 * *T3: `MessagesTimeline.tsx:2684-2690` (`ThinkingTimelineRow`) does exactly
 * this — it renders `null` inside the reserved height while `isCompacting`.*
 */
export const ThinkingRow = React.memo(function ThinkingRow({
  row
}: {
  row: Row<"thinking">;
}): React.ReactElement {
  return (
    <div className={TRAIL_LINE}>
      {row.compacting === true ? null : (
        <>
          <TrailSlot iconName="brain" live />
          <ShimmerText live className="min-w-0 truncate">
            Thinking
          </ShimmerText>
        </>
      )}
    </div>
  );
});

/** The end-of-turn changed-files card. */
export const TurnDiffRow = React.memo(function TurnDiffRow({
  row
}: {
  row: Row<"turn-diff">;
}): React.ReactElement | null {
  if (row.files.length === 0) return null;
  return <ChangedFilesCard turnCount={row.turnCount} files={row.files} />;
});

// ---------------------------------------------------------------------------
// The plan proposal card
// ---------------------------------------------------------------------------

const PLAN_COLLAPSE_CHARS = 900;
const PLAN_COLLAPSE_LINES = 20;

/** Hand `markdown` to the browser as a `.md` download named after its title. */
function downloadPlanMarkdown(markdown: string): void {
  try {
    const blob = new Blob([markdown], { type: "text/markdown" });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = planFileName(markdown);
    anchor.click();
    URL.revokeObjectURL(url);
  } catch {
    // A blocked download is not worth a toast the timeline cannot raise.
  }
}

/**
 * The plan card (§7.3).
 *
 * **The approve affordance is deliberately not on the card.** A plan is
 * retired by the turn that implements it, and that turn is started from the
 * composer's split button behind the "Plan ready" banner (§7.4) — putting an
 * Approve button here would give the user two different ways to start the same
 * turn, one of which cannot carry the draft.
 * *T3: `ProposedPlanCard.tsx:36-259` — copy / download / save only.*
 *
 * DELIBERATE DIFFERENCE FROM T3: T3's third action writes the plan into the
 * workspace through its own file-write command. The timeline has no write seam
 * (`ChatTimelineProps` exposes reads and commands only), so the card offers a
 * browser download instead; the file lands wherever the user's downloads go
 * rather than in the repo.
 *
 * **Copy and Download hand over the whole plan.** A proposal the wire cut at
 * 16 KiB (§5.6, the row's `truncated`) is read back first, through the same
 * store read Implement makes; a read that fails hands over nothing rather than
 * a plan that ends in "…". The preview still renders the cut text.
 */
export const ProposedPlanRow = React.memo(function ProposedPlanRow({
  row
}: {
  row: Row<"proposed-plan">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  const [expanded, setExpanded] = React.useState(false);
  const markdown = row.planMarkdown;
  const canCollapse = markdown.length > PLAN_COLLAPSE_CHARS || markdown.split("\n").length > PLAN_COLLAPSE_LINES;
  const title = proposedPlanTitle(markdown);
  const body = React.useMemo(() => planBodyMarkdown(markdown), [markdown]);

  const { readFullPlanMarkdown } = ctx;
  const wholeMarkdown = React.useCallback(
    () => wholePlanMarkdown(row, readFullPlanMarkdown),
    [row, readFullPlanMarkdown]
  );

  const download = React.useCallback(() => {
    const whole = wholeMarkdown();
    if (typeof whole === "string") {
      downloadPlanMarkdown(whole);
      return;
    }
    // A plan that could not be read back downloads nothing; the timeline has
    // no toast to say so, exactly as for a blocked download.
    void whole.then(downloadPlanMarkdown, () => undefined);
  }, [wholeMarkdown]);

  return (
    <div className="ac-well rounded-lg bg-neutral-900 px-4 pb-4 pt-2.5">
      <div className="flex h-7 items-center gap-2 text-xs text-neutral-400">
        <ClipboardList size={14} strokeWidth={1.8} aria-hidden className="shrink-0" />
        <span>Plan</span>
        {row.implementedAt !== null ? <Badge tone="ok">Implemented</Badge> : null}
        <span className="-me-1.5 ms-auto flex shrink-0 items-center gap-0.5">
          <CopyButton size="xs" value={wholeMarkdown} label="Copy the plan" />
          <ChatIconButton size="xs" label="Download the plan as markdown" onClick={download}>
            <Download size={13} strokeWidth={1.8} aria-hidden />
          </ChatIconButton>
        </span>
      </div>
      <h3 className="mt-1 text-title font-semibold text-neutral-50 [overflow-wrap:anywhere]">{title}</h3>
      <div className="mt-3">
        <div className={cn("relative", canCollapse && !expanded && "max-h-[26rem] overflow-hidden")}>
          {/* A plan is the agent's text too: a passage of it may be quoted (to Refine it). */}
          <div {...{ [QUOTE_SOURCE_ATTR]: `plan:${row.id}` }}>
            <ChatMarkdown text={body} onOpenFile={ctx.onOpenFile} />
          </div>
          {canCollapse && !expanded ? (
            <div className="pointer-events-none absolute inset-x-0 bottom-0 h-24 bg-gradient-to-t from-neutral-900 via-neutral-900/80 to-transparent" />
          ) : null}
        </div>
        {canCollapse ? (
          <Button
            size="sm"
            variant="secondary"
            className="mt-3"
            onClick={() => setExpanded((value) => !value)}
            aria-expanded={expanded}
          >
            {expanded ? "Collapse plan" : "Expand plan"}
          </Button>
        ) : null}
      </div>
    </div>
  );
});
