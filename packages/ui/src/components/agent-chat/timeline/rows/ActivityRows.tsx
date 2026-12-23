import React from "react";
import { ArrowDownToLine, ArrowRightLeft, ArrowUpRight, CircleStop, Layers, UserRound, X } from "lucide-react";
import { stopCascadedSummary } from "@orquester/api/agent-chat";

import type { RuntimeSubagent } from "@orquester/api";

import { cn } from "../../../../lib/cn";
import { shortAccountLabel } from "../../../../lib/account-label";
import { identityChangeSummary } from "../../../../lib/agent-chat/account-switch";
import { profileChangeSummary } from "../../../../lib/session-profiles/logic";
import type { AgentChatTimelineRow, WorkLogEntry } from "../../../../lib/agent-chat/contracts";
import { fullOutputSourceOf } from "../../../../lib/agent-chat/full-output";
import {
  DisclosureChevron,
  ShimmerText,
  TONE_BAND,
  TONE_BAND_TEXT,
  useVisibleAnimation
} from "../../primitives";
import { useTimelineRoster, useTimelineRowContext, type TimelineRowContextValue } from "../context";
import {
  liveWorkEntryLabel,
  omitSupersededLifecycleMarkers,
  showDestructiveRowStyle,
  summarizeToolGroup,
  toolGroupSummaryIconName,
  workEntryDisplayIndicatesToolFailure,
  workEntryDisplayLabel,
  workEntryIconName,
  workEntryIsActiveTurnActivity,
  workEntryIsVisibleInGroup,
  workEntryIsWarning
} from "../../../../lib/agent-chat/presentation.logic";
import {
  joinLifecycleDetails,
  workEntryIsContinuation,
  workEntryIsIdentityChange,
  workEntryIsProfileChange,
  workEntryIsStopCascade,
  workEntryIsRerouteNotice,
  type RowGlyphName
} from "../row-chrome";
import { COMPACTING_LABEL } from "../row-format";
import {
  deriveAgentSpawnSummary,
  isTerminalSubagentStatus,
  resolveSpawnRowAgents
} from "../../../../lib/agent-chat/roster.logic";
import { TimelineRowTimestamp } from "../timestamp";
import { ChatMarkdown } from "../markdown/ChatMarkdown";
import { InlineDiff, looksLikeUnifiedDiff } from "./InlineDiff";
import { WorkEntryIcon } from "./icons";
import { ChatIconButton } from "../../primitives/ChatIconButton";
import { useChatHost } from "../../chat-host";

// What a host without the app's stores reads: nothing live, so a row names
// things as their events recorded them.
const useNoAccounts = (): undefined => undefined;
const useNoProfiles = (): null => null;
const useNoName = (): undefined => undefined;

type Row<K extends AgentChatTimelineRow["kind"]> = Extract<AgentChatTimelineRow, { kind: K }>;

// ---------------------------------------------------------------------------
// The live activity line — the one row shape every activity surface reuses
// ---------------------------------------------------------------------------

/**
 * `w-fit` is deliberate: the hover/focus background hugs the text instead of
 * spanning the whole column, which is what keeps a long run of tool rows
 * reading as a list of *things* rather than a list of stripes.
 * *T3: `MessagesTimeline.tsx:3158-3226`.*
 */
function LiveActivityLine({
  label,
  iconName,
  live = false,
  failed = false,
  trailing
}: {
  label: React.ReactNode;
  iconName: RowGlyphName;
  live?: boolean;
  failed?: boolean;
  trailing?: React.ReactNode;
}): React.ReactElement {
  const animate = useVisibleAnimation();
  // D §4.2's travelling focus band — T3's `live-tool-shine` rail. It rides
  // *behind* the row while the row is genuinely running, never on a failure
  // (a failed row is settled, and a band under it reads as still-working).
  const sweeping = live && !failed;
  return (
    <span className="relative flex min-h-6 w-fit max-w-full min-w-0 items-center gap-1.5 overflow-hidden rounded-md px-0.5 py-0.5 text-sm leading-relaxed coarse:min-h-8">
      {sweeping ? (
        <span
          ref={animate}
          aria-hidden
          className="ac-sweep pointer-events-none absolute inset-y-0 bg-neutral-100/[0.06]"
        />
      ) : null}
      {/* Muted in both states: a failed tool keeps its identity glyph and gets
          the trailing mark below — the destructive treatment is reserved for a
          severe failure, which the standalone tool row renders (§7.3). */}
      <span
        className="flex h-6 w-6 shrink-0 items-center justify-center text-neutral-500"
        role={failed ? "img" : undefined}
        aria-label={failed ? "Tool call failed" : undefined}
      >
        <WorkEntryIcon name={iconName} />
      </span>
      <ShimmerText live={live} className="min-w-0 flex-1 truncate">
        {label}
      </ShimmerText>
      {/* A non-zero exit is a MUTED mark, never the destructive treatment (§7.3). */}
      {failed ? <X size={12} strokeWidth={1.8} aria-hidden className="shrink-0 text-neutral-500/40" /> : null}
      {trailing}
    </span>
  );
}

// ---------------------------------------------------------------------------
// The expanded body of a single tool call
// ---------------------------------------------------------------------------

/** How close to the end still counts as "reading the tail" (px). */
const FOLLOW_OUTPUT_BAND = 24;

function ToolOutput({
  id,
  text,
  ctx,
  shell = false
}: {
  id: string;
  text: string;
  ctx: TimelineRowContextValue;
  /**
   * The background-shell drill-in, where this pane is the whole view: it gets
   * room (60vh instead of a capped 16rem) and follows the output as it
   * streams, which a tool row inside a conversation must never do.
   */
  shell?: boolean;
}): React.ReactElement {
  const ref = React.useRef<HTMLPreElement>(null);
  const remembered = ctx.toolOutputOffset(id);
  /** Whether the user is still at the end. Follow is theirs to disarm. */
  const atEndRef = React.useRef(true);

  // The scroll offset inside an expanded tool output is part of the remembered
  // page shape (§7.2), so returning to a tab restores where you were reading
  // inside the output, not just which rows were open.
  React.useLayoutEffect(() => {
    const node = ref.current;
    if (node && remembered > 0) {
      node.scrollTop = remembered;
      atEndRef.current = false;
    }
    // Restore once per mount; later scrolls are the user's.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id]);

  // Follow-to-bottom, and only while the user is already there: scrolling up
  // to read something that went past must not be undone by the next chunk.
  React.useLayoutEffect(() => {
    const node = ref.current;
    if (!shell || !node || !atEndRef.current) return;
    node.scrollTop = node.scrollHeight;
  }, [shell, text]);

  return (
    <pre
      ref={ref}
      onScroll={(event) => {
        const node = event.currentTarget;
        atEndRef.current =
          node.scrollHeight - node.scrollTop - node.clientHeight <= FOLLOW_OUTPUT_BAND;
        ctx.setToolOutputOffset(id, node.scrollTop);
      }}
      {...(shell ? { "data-shell-output": "true" } : {})}
      className={cn(
        "ac-scroll-thin cursor-text select-text overflow-auto overscroll-contain whitespace-pre-wrap break-words font-mono text-[length:var(--font-size-code,0.6875rem)] leading-relaxed text-neutral-400",
        // The shell drill-in's pane is the view: most of a short landscape phone, not a fixed 60%.
        shell ? "max-h-[60dvh] short:max-h-[70dvh]" : "max-h-64 short:max-h-48"
      )}
    >
      {text}
    </pre>
  );
}

const stopRowToggle = (event: { stopPropagation: () => void }): void => event.stopPropagation();

/**
 * A click that *ends a selection* is withheld from the row toggle; an ordinary
 * click on an expanded label still collapses the row it opened.
 * *T3: `MessagesTimeline.tsx:4586-4596`.*
 */
function stopRowToggleWhileSelectingText(event: React.MouseEvent<HTMLElement>): void {
  const selection = event.currentTarget.ownerDocument.getSelection();
  if (selection && !selection.isCollapsed) event.stopPropagation();
}

function QuestionAnswerHistory({
  answer
}: {
  answer: NonNullable<WorkLogEntry["questionAnswer"]>;
}): React.ReactElement {
  const questionIds = [
    ...new Set([...Object.keys(answer.questionTextById ?? {}), ...Object.keys(answer.answers)])
  ];
  return (
    <div className="ac-unfold ms-7 mt-2 space-y-2" onClick={stopRowToggle}>
      {questionIds.map((questionId) => {
        const value = answer.answers[questionId];
        return (
          <div key={questionId} className="space-y-1">
            {answer.questionTextById?.[questionId] ? (
              <p className="whitespace-pre-wrap break-words text-sm text-neutral-500">
                {answer.questionTextById[questionId]}
              </p>
            ) : null}
            <p className="ms-3 whitespace-pre-wrap break-words text-sm text-neutral-300">
              {typeof value === "string" ? value : JSON.stringify(value)}
            </p>
          </div>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------------------
// The rerouted-model notice
// ---------------------------------------------------------------------------

/**
 * "You asked for X, Y answered" (§7.3).
 *
 * DELIBERATE DIFFERENCE FROM T3: T3 has **no** rerouted-model UI at all —
 * `model.rerouted` exists in its contracts (`providerRuntime.ts:757-762,
 * 1127-1132`) and is never rendered. Here it is a banded inline notice, because
 * a provider silently answering with a different model than the chip says is the
 * kind of thing a user must be able to see without reading a log.
 *
 * It is an inline row rather than a banner on purpose: it is a fact about *this
 * point in the conversation*, and a banner would outlive the turn it describes.
 */
function RerouteNoticeRow({ entry }: { entry: WorkLogEntry }): React.ReactElement {
  const detail = entry.detail?.trim() ?? "";
  return (
    <div
      data-activity-id={entry.id}
      className={cn(
        "my-0.5 flex min-w-0 items-start gap-1.5 rounded-md border px-2 py-1 text-xs leading-4",
        TONE_BAND.info,
        TONE_BAND_TEXT.info
      )}
    >
      <span className="flex h-4 w-4 shrink-0 items-center justify-center">
        <WorkEntryIcon name="shuffle" size={12} />
      </span>
      <span className="min-w-0 flex-1 break-words">
        {entry.label}
        {detail.length > 0 ? <span className="text-neutral-400"> · {detail}</span> : null}
      </span>
    </div>
  );
}

/**
 * "From here on, another identity" (§3.4).
 *
 * The label is resolved against the LIVE account list (the chat host's) rather
 * than read off the event: the host has no labels to write, and an account
 * renamed later should read under its current name. Reading it in this leaf is
 * deliberate — rows are memoised on their row object, so a prop would defeat
 * that memo for every row on every account refresh.
 */
function IdentityNoticeRow({ entry }: { entry: WorkLogEntry }): React.ReactElement {
  const useAccounts = useChatHost().useAgentAccounts ?? useNoAccounts;
  const accounts = useAccounts();
  const label = identityChangeSummary({
    payload: entry.accountSwitch,
    accounts,
    shortLabel: shortAccountLabel
  });
  return (
    <div
      data-activity-id={entry.id}
      className={cn(
        "my-0.5 flex min-w-0 items-start gap-1.5 rounded-md border px-2 py-1 text-xs leading-4",
        TONE_BAND.info,
        TONE_BAND_TEXT.info
      )}
    >
      <span className="flex h-4 w-4 shrink-0 items-center justify-center">
        <UserRound size={12} aria-hidden />
      </span>
      <span className="min-w-0 flex-1 break-words">{label}</span>
    </div>
  );
}

/**
 * "From here on, another Agent Profile" (agent profiles §5.3), named from the LIVE profile list
 * (the chat host's; in the app, the one the composer's chip loads) like the identity row: the log
 * keeps ids only, and a profile renamed later reads under its current name.
 */
function ProfileNoticeRow({ entry }: { entry: WorkLogEntry }): React.ReactElement {
  const useProfiles = useChatHost().useSessionProfiles ?? useNoProfiles;
  const profiles = useProfiles();
  const label = entry.profileSwitch ? profileChangeSummary(entry.profileSwitch, profiles) : entry.label;
  return (
    <div
      data-activity-id={entry.id}
      data-profile-change=""
      className={cn(
        "my-0.5 flex min-w-0 items-start gap-1.5 rounded-md border px-2 py-1 text-xs leading-4",
        TONE_BAND.info,
        TONE_BAND_TEXT.info
      )}
    >
      <span className="flex h-4 w-4 shrink-0 items-center justify-center">
        <Layers size={12} aria-hidden />
      </span>
      <span className="min-w-0 flex-1 break-words">{label}</span>
    </div>
  );
}

/**
 * "Stopped because “<parent>” was interrupted": the delegate stop cascade's marker. The parent is
 * named by its LIVE tab title (and opens it), else by the title the marker recorded.
 */
function StopCascadeNoticeRow({ entry }: { entry: WorkLogEntry }): React.ReactElement {
  const cause = entry.stopCascade!;
  const chatTabs = useChatHost().chatTabs;
  const useTitle = chatTabs?.useTitle ?? useNoName;
  const liveTitle = useTitle(cause.parentSessionId);
  const label = stopCascadedSummary(cause.action, liveTitle ?? cause.parentTitle);
  return (
    <div
      data-activity-id={entry.id}
      data-stop-cascade={cause.parentSessionId}
      className={cn(
        "my-0.5 flex min-w-0 items-start gap-1.5 rounded-md border px-2 py-1 text-xs leading-4",
        TONE_BAND.info,
        TONE_BAND_TEXT.info
      )}
    >
      <span className="flex h-4 w-4 shrink-0 items-center justify-center">
        <CircleStop size={12} aria-hidden />
      </span>
      <span className="min-w-0 flex-1 break-words">{label}</span>
      {chatTabs && liveTitle !== undefined ? (
        <button
          type="button"
          onClick={() => chatTabs.open(cause.parentSessionId)}
          title={`Open “${liveTitle}”`}
          className="-my-1 inline-flex shrink-0 items-center gap-0.5 rounded px-1 py-1 text-[11px] underline-offset-2 hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:-my-2 coarse:px-2 coarse:py-2"
        >
          Open
          <ArrowUpRight size={11} strokeWidth={1.8} aria-hidden />
        </button>
      ) : null}
    </div>
  );
}

/**
 * "Continued from “<source>” (Claude Opus 4.1)" (thread lineage §6): the first row of a chat
 * continued in another agent or account. The source's title links back to its tab — its live
 * title, else the one recorded at the fork, marked closed (a host with no tabs: that title, inert)
 * — and the second line says what the handoff carried and when the agent reads it.
 */
function ContinuationNoticeRow({ entry }: { entry: WorkLogEntry }): React.ReactElement {
  const continuation = entry.continuation!;
  const chatTabs = useChatHost().chatTabs;
  const useTitle = chatTabs?.useTitle ?? useNoName;
  const liveTitle = useTitle(continuation.parentThreadId);
  const detail = entry.detail?.trim() ?? "";
  return (
    <div
      data-activity-id={entry.id}
      data-continued-from={continuation.parentThreadId}
      className={cn(
        "my-0.5 flex min-w-0 items-start gap-1.5 rounded-md border px-2 py-1 text-xs leading-4",
        TONE_BAND.info,
        TONE_BAND_TEXT.info
      )}
    >
      <span className="flex h-4 w-4 shrink-0 items-center justify-center">
        <ArrowRightLeft size={12} aria-hidden />
      </span>
      <span className="min-w-0 flex-1 break-words">
        Continued from{" "}
        {!chatTabs ? (
          <span>“{continuation.sourceTitle}”</span>
        ) : liveTitle !== undefined ? (
          <button
            type="button"
            data-thread-link={continuation.parentThreadId}
            onClick={() => chatTabs.open(continuation.parentThreadId)}
            title={`Open “${liveTitle}”`}
            className="inline rounded font-medium underline-offset-2 hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
          >
            “{liveTitle}”
            <ArrowUpRight size={11} strokeWidth={1.8} aria-hidden className="ml-0.5 inline align-[-1px]" />
          </button>
        ) : (
          <span title="That chat's tab was closed">“{continuation.sourceTitle}” (closed)</span>
        )}{" "}
        <span className="text-neutral-400">({continuation.sourceLabel})</span>
        {detail.length > 0 ? <span className="block text-neutral-400">{detail}</span> : null}
      </span>
    </div>
  );
}

// ---------------------------------------------------------------------------
// The tool row
// ---------------------------------------------------------------------------

/**
 * The thread a thread or delegation session tool created or acted on (design
 * 2026-10-14 §5): a link that opens its tab, named by the tab's live title
 * (`title`, undefined once the tab is gone: "closed"). Never the reference's
 * own title — a provider's result is not trusted to name a tab.
 */
export function ThreadLink({
  link,
  title,
  onOpen
}: {
  link: NonNullable<WorkLogEntry["threadLink"]>;
  title: string | undefined;
  onOpen: (threadId: string) => void;
}): React.ReactElement {
  if (title === undefined) {
    return (
      <span className="shrink-0 text-[11px] text-neutral-600" data-thread-link="closed" title="That chat's tab was closed">
        closed
      </span>
    );
  }
  return (
    <button
      type="button"
      data-thread-link={link.threadId}
      onClick={(event) => {
        event.stopPropagation();
        onOpen(link.threadId);
      }}
      onKeyDown={(event) => event.stopPropagation()}
      title={`Open “${title}”`}
      className="inline-flex min-w-0 max-w-[45%] shrink items-center gap-0.5 rounded px-1 text-[11px] text-neutral-400 transition-colors hover:bg-neutral-800/60 hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:min-h-8 coarse:px-2"
    >
      <span className="min-w-0 truncate">{title}</span>
      <ArrowUpRight size={11} strokeWidth={1.8} aria-hidden className="shrink-0" />
    </button>
  );
}

/** {@link ThreadLink} on the chat host's tabs: the chat tab of that id, opened as a tab. */
function ThreadLinkButton({
  link,
  chatTabs
}: {
  link: NonNullable<WorkLogEntry["threadLink"]>;
  chatTabs: NonNullable<ReturnType<typeof useChatHost>["chatTabs"]>;
}): React.ReactElement {
  const title = chatTabs.useTitle(link.threadId);
  return <ThreadLink link={link} title={title} onOpen={chatTabs.open} />;
}

const ToolEntryRow = React.memo(function ToolEntryRow({
  entry,
  insideExpandedGroup = false,
  displayLabel
}: {
  entry: WorkLogEntry;
  insideExpandedGroup?: boolean;
  displayLabel?: string | undefined;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  const { chatTabs, deviceRows, desktopRows } = useChatHost();
  const expanded = ctx.isExpanded(entry.id);
  // Devices §10.3: a device tool's row names its device as the host's store knows it.
  const deviceLink = entry.sessionTool !== undefined ? entry.deviceLink : undefined;
  const useDeviceName = deviceRows?.useName ?? useNoName;
  const storeDeviceName = useDeviceName(deviceLink);
  // Desktops R2.6: a desktop tool's row names its desktop as the host's store knows it.
  const desktopLink = entry.sessionTool !== undefined ? entry.desktopLink : undefined;
  const useDesktopTitle = desktopRows?.useTitle ?? useNoName;
  const desktopTitle = useDesktopTitle(desktopLink);

  const warning = workEntryIsWarning(entry);
  const failed = workEntryDisplayIndicatesToolFailure(entry);
  const destructive = showDestructiveRowStyle(entry);
  const reroute = workEntryIsRerouteNotice(entry);

  // A reroute is not a tool call and must not be dressed as one: the model the
  // user picked is not the model that answered, and that is a statement about
  // the thread, not an action the agent took.
  if (reroute) return <RerouteNoticeRow entry={entry} />;
  // The §3.4 account switch is the same kind of statement.
  if (workEntryIsIdentityChange(entry)) return <IdentityNoticeRow entry={entry} />;
  if (workEntryIsProfileChange(entry)) return <ProfileNoticeRow entry={entry} />;
  if (workEntryIsStopCascade(entry)) return <StopCascadeNoticeRow entry={entry} />;
  if (workEntryIsContinuation(entry)) return <ContinuationNoticeRow entry={entry} />;

  const iconName: RowGlyphName = warning || destructive ? "circle-alert" : workEntryIconName(entry);
  const label =
    deviceLink !== undefined
      ? workEntryDisplayLabel(entry, ctx.workspaceRoot, () => storeDeviceName)
      : desktopLink !== undefined
        ? workEntryDisplayLabel(entry, ctx.workspaceRoot, undefined, () => desktopTitle)
        : (displayLabel ?? workEntryDisplayLabel(entry, ctx.workspaceRoot));
  const detail = entry.detail?.trim() ?? "";
  const command = entry.command?.trim() ?? "";
  const changedFiles = entry.changedFiles ?? [];
  const diff = looksLikeUnifiedDiff(detail) ? detail : null;
  const fullOutput = fullOutputSourceOf(entry);

  const canExpand =
    entry.questionAnswer !== undefined ||
    command.length > 0 ||
    detail.length > 0 ||
    changedFiles.length > 0;

  // The shell's own command row, inside its drill-in: its output pane is the
  // content of that view, not a detail folded under a label (§7.6).
  const shellRow = ctx.backgroundShell && entry.itemType === "command_execution";

  // §7.3's row-tone table, and nothing beyond it: a warning gets the warn
  // colour, a SEVERE failure the destructive one, and every other row —
  // including a tool that exited non-zero — stays muted.
  const iconClass = warning ? "text-warn" : destructive ? "text-danger" : "text-neutral-500";
  const headingClass = warning
    ? "font-medium text-warn"
    : destructive
      ? "font-medium text-danger"
      : "text-neutral-400";

  const toggle = (): void => ctx.setExpanded(entry.id, !expanded);

  return (
    <div
      data-activity-id={entry.id}
      {...(shellRow ? { "data-background-shell": "true" } : {})}
      {...(canExpand
        ? {
            role: "button" as const,
            tabIndex: 0,
            "aria-expanded": expanded,
            "aria-label": failed ? `${label}, tool call failed` : label,
            onClick: toggle,
            onKeyDown: (event: React.KeyboardEvent<HTMLDivElement>) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                toggle();
              }
            }
          }
        : {})}
      className={cn(
        "group/timeline-row relative flex flex-col rounded-md px-0.5 transition-colors",
        insideExpandedGroup ? "py-0" : "py-0.5",
        expanded && "mb-1",
        canExpand &&
          "cursor-pointer hover:bg-neutral-800/40 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
      )}
    >
      {/* Expanded, a long label wraps: the glyph and the chevron stay on its first line. */}
      <div className={cn("flex select-none gap-1.5 coarse:min-h-8", expanded ? "items-start" : "items-center")}>
        <span
          className={cn("flex h-6 w-6 shrink-0 items-center justify-center", iconClass)}
          role={failed ? "img" : undefined}
          aria-label={failed ? "Tool call failed" : undefined}
        >
          <WorkEntryIcon name={iconName} />
        </span>
        <div className={cn("flex min-w-0 flex-1 gap-1.5", expanded ? "items-start" : "items-center")}>
          <p className="flex w-full min-w-0 items-baseline gap-1.5 text-sm leading-relaxed">
            <span
              className={cn(
                "min-w-0 flex-1",
                // Collapsed truncates; expanded wraps AND becomes selectable —
                // without `select-text` a drag to select output toggles the row.
                expanded ? "select-text whitespace-pre-wrap break-words" : "truncate",
                headingClass
              )}
              onClick={expanded ? stopRowToggleWhileSelectingText : undefined}
              onPointerDown={expanded ? stopRowToggle : undefined}
              title={expanded ? undefined : label}
            >
              {label}
            </span>
          </p>
          {entry.threadLink && chatTabs ? <ThreadLinkButton link={entry.threadLink} chatTabs={chatTabs} /> : null}
          {deviceLink && deviceRows ? <deviceRows.ShowButton link={deviceLink} sessionId={ctx.sessionId} /> : null}
          {desktopLink && desktopRows ? <desktopRows.ShowButton link={desktopLink} /> : null}
          {failed && !destructive ? (
            <X size={12} strokeWidth={1.8} aria-hidden className={cn("shrink-0 text-neutral-500/40", expanded && "mt-1.5")} />
          ) : null}
          <TimelineRowTimestamp createdAt={entry.createdAt} />
          {/* `invisible`, not absent, so labels stay aligned down the column.
              As tall as a line of the label, so the chevron centres on its first. */}
          <span className={cn("flex h-6 w-4 shrink-0 items-center justify-center", !canExpand && "invisible")}>
            <DisclosureChevron open={expanded} />
          </span>
        </div>
      </div>
      {deviceLink?.screenshotId && deviceRows ? (
        <deviceRows.ScreenshotThumb link={deviceLink} name={deviceLink.name ?? storeDeviceName} />
      ) : null}
      {desktopLink?.screenshotId && desktopRows ? <desktopRows.ScreenshotThumb link={desktopLink} title={desktopTitle} /> : null}
      {expanded && entry.questionAnswer ? <QuestionAnswerHistory answer={entry.questionAnswer} /> : null}
      {expanded && canExpand && entry.questionAnswer === undefined ? (
        <div
          className="ac-unfold ms-7 mt-1 min-w-0 cursor-default rounded-md bg-neutral-900/60 px-3 py-2 max-sm:ms-3 max-sm:px-2.5"
          onClick={stopRowToggle}
          onPointerDown={stopRowToggle}
        >
          {command.length > 0 ? (
            <pre className="ac-scroll-thin mb-2 max-h-24 select-text overflow-auto overscroll-contain whitespace-pre-wrap break-words font-mono text-[11px] leading-relaxed text-neutral-300 last:mb-0">
              {command}
            </pre>
          ) : null}
          {diff !== null ? (
            <InlineDiff diff={diff} workspaceRoot={ctx.workspaceRoot} onOpenFile={ctx.onOpenFile} />
          ) : detail.length > 0 ? (
            <ToolOutput id={entry.id} text={detail} ctx={ctx} shell={shellRow} />
          ) : null}
          {diff === null && changedFiles.length > 0 ? (
            <div className={cn("flex flex-col gap-0.5", (command.length > 0 || detail.length > 0) && "mt-2")}>
              {changedFiles.map((path) => {
                const { onOpenFile } = ctx;
                return onOpenFile ? (
                  <button
                    key={path}
                    type="button"
                    title={path}
                    onClick={() => onOpenFile(path)}
                    className="flex w-full min-w-0 items-center rounded px-1 py-0.5 text-left font-mono text-[11px] text-neutral-400 transition-colors hover:bg-neutral-800/60 hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500 coarse:min-h-8"
                  >
                    <span className="min-w-0 truncate">{path}</span>
                  </button>
                ) : (
                  <span key={path} title={path} className="flex w-full min-w-0 items-center px-1 py-0.5 font-mono text-[11px] text-neutral-400">
                    <span className="min-w-0 truncate">{path}</span>
                  </span>
                );
              })}
            </div>
          ) : null}
          {/* A promise that the read really has more: where the slimmer
              stamped `truncated` (§5.6), the item; where a command's output
              streamed, the host's join of it, of which this row may hold only
              the latest (`fullOutputSourceOf`). */}
          {fullOutput !== null && ctx.onLoadFullOutput ? (
            <button
              type="button"
              onClick={() => ctx.onLoadFullOutput?.(entry.id, fullOutput)}
              className="-mx-1 mt-1 rounded px-1 py-1 text-[11px] text-neutral-500 transition-colors hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:py-2"
            >
              Load full output
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
});

// ---------------------------------------------------------------------------
// work / work-live / work-toggle
// ---------------------------------------------------------------------------

export const WorkRow = React.memo(function WorkRow({ row }: { row: Row<"work"> }): React.ReactElement {
  const entries = React.useMemo(
    () => joinLifecycleDetails(omitSupersededLifecycleMarkers(row.groupedEntries, (entry) => entry)),
    [row.groupedEntries]
  );
  return (
    <div className={row.isExpandedToolGroup ? "ms-7 flex flex-col" : "flex flex-col"}>
      {entries.map((entry) =>
        // A spawn batch is its spawn row in every state — "Kicked off …" while
        // a member works, "Ran …" once all are done, its members one click
        // from their drill-ins — never a plain tool row labelled with its
        // entry's merged detail, the latest member row's (usually the
        // last-finished member's result), as a settled batch was (§7.6).
        // *T3: `SimpleWorkEntryRow`, `MessagesTimeline.tsx:4701-4711`, active
        // unless inside a group.*
        entry.agentSpawn ? (
          <AgentSpawnRow key={entry.id} entry={entry} active={!row.isExpandedToolGroup} />
        ) : (
          <ToolEntryRow
            key={entry.id}
            entry={entry}
            insideExpandedGroup={row.isExpandedToolGroup}
            displayLabel={entries.length === 1 ? row.displayLabel : undefined}
          />
        )
      )}
    </div>
  );
});

/** The single live tool row of a running turn; a spawn entry takes the spawn row. */
export const WorkLiveRow = React.memo(function WorkLiveRow({
  row
}: {
  row: Row<"work-live">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  if (row.entry.agentSpawn) return <AgentSpawnRow entry={row.entry} active={row.active} />;
  const label = liveWorkEntryLabel(row.entry, row.active, ctx.workspaceRoot);
  const failed = workEntryDisplayIndicatesToolFailure(row.entry);
  // The user's Ctrl+B: a running command, on a provider that can move it. The
  // button is a SIBLING of the toggle, never nested in it (a button inside a
  // button is invalid HTML and the click would toggle the group as well).
  const backgroundToolUseId =
    ctx.canBackgroundTasks &&
    row.active &&
    !failed &&
    row.entry.itemType === "command_execution" &&
    row.entry.toolLifecycleStatus === "inProgress" &&
    row.entry.toolCallId
      ? row.entry.toolCallId
      : null;
  return (
    <div className="group/live-row flex min-h-6 w-full max-w-full items-center gap-1">
      <button
        type="button"
        aria-expanded={row.expanded}
        aria-label={failed ? `${label}, tool call failed` : undefined}
        onClick={() => ctx.setExpanded(row.groupId, !row.expanded)}
        className="flex min-h-6 min-w-0 flex-1 cursor-pointer items-center rounded-md text-left focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500 coarse:min-h-8"
      >
        <LiveActivityLine
          label={label}
          iconName={workEntryIconName(row.entry)}
          live={row.active && !failed}
          failed={failed}
        />
      </button>
      {backgroundToolUseId !== null ? (
        <ChatIconButton
          size="micro"
          label="Run in background — the agent continues while it runs"
          // Hover-revealed only where something can hover: on touch it is always there.
          className="transition-opacity can-hover:opacity-0 can-hover:focus-visible:opacity-100 can-hover:group-hover/live-row:opacity-100"
          onClick={(event) => {
            event.stopPropagation();
            ctx.onBackgroundTool(backgroundToolUseId);
          }}
        >
          <ArrowDownToLine size={13} strokeWidth={1.8} aria-hidden />
        </ChatIconButton>
      ) : null}
    </div>
  );
});

/** The "+N more" toggle inside a long expanded group. */
export const WorkToggleRow = React.memo(function WorkToggleRow({
  row
}: {
  row: Row<"work-toggle">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();
  // The row always reads as what the group did ("Read 3 files", "Ran a
  // command"), collapsed or expanded, exactly as T3's
  // `WorkGroupToggleTimelineRow` (`MessagesTimeline.tsx:3320-3348`). A bare
  // "+N more" told the user nothing — a settled Codex turn rendered as three
  // consecutive "+1 more" rows — and the chevron already says it opens.
  const label = row.summary;
  return (
    <button
      type="button"
      aria-expanded={row.expanded}
      aria-label={row.hasFailure ? `${row.summary}, tool call failed` : row.summary}
      onClick={() => ctx.setExpanded(row.groupId, !row.expanded)}
      className="group/timeline-row relative flex min-h-6 w-full cursor-pointer items-center gap-1.5 rounded-md px-0.5 py-0.5 text-left text-sm leading-relaxed transition-colors duration-150 hover:bg-neutral-800/40 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500 coarse:min-h-8"
    >
      <span className="flex h-6 w-6 shrink-0 items-center justify-center text-neutral-500">
        <WorkEntryIcon name={toolGroupSummaryIconName(row.summaryKind)} />
      </span>
      <span className="min-w-0 flex-1 truncate text-neutral-400" title={label}>
        {label}
      </span>
      <TimelineRowTimestamp createdAt={row.createdAt} />
      <DisclosureChevron open={row.expanded} />
    </button>
  );
});

// ---------------------------------------------------------------------------
// The activity group
// ---------------------------------------------------------------------------

/**
 * The compressed representation of everything the agent did between two
 * assistant messages, and the densest thing in the UI.
 *
 * **The whole header row is the toggle and it carries no chevron** —
 * `aria-expanded` only. That is a real departure from generic disclosure UI and
 * it is what keeps a collapsed timeline calm.
 * *T3: `MessagesTimeline.tsx:2661-2678`.*
 */
export const ActivityGroupRow = React.memo(function ActivityGroupRow({
  row
}: {
  row: Row<"activity-group">;
}): React.ReactElement {
  const ctx = useTimelineRowContext();

  // One tool call's rows are joined before anything reads them, so an approval
  // that arrived without a diff shows the change its `item.started` described.
  const joined = React.useMemo(() => joinLifecycleDetails(row.entries), [row.entries]);

  const visible = React.useMemo(
    () =>
      omitSupersededLifecycleMarkers(
        joined.filter((entry) => workEntryIsVisibleInGroup(entry, row.active)),
        (entry) => entry
      ),
    [joined, row.active]
  );

  const reasoningCount = joined.filter((entry) => entry.tone === "thinking").length;
  const tools = visible.filter((entry) => entry.tone !== "thinking");
  // A fresh reasoning block supersedes the tool before it. Only tools after
  // the last thought can describe what the agent is doing right now.
  let lastReasoningIndex = -1;
  for (let index = joined.length - 1; index >= 0; index -= 1) {
    if (joined[index]?.tone === "thinking") {
      lastReasoningIndex = index;
      break;
    }
  }
  const trailingTools = omitSupersededLifecycleMarkers(
    joined.slice(lastReasoningIndex + 1).filter(
      (entry) => entry.tone !== "thinking" && workEntryIsVisibleInGroup(entry, row.active)
    ),
    (entry) => entry
  );
  const liveWork = [...trailingTools].reverse().find(workEntryIsActiveTurnActivity) ?? trailingTools.at(-1);
  const thinking = row.active && liveWork === undefined;
  const iconEntry = row.active ? liveWork : tools.at(-1);
  const failed = iconEntry !== undefined && workEntryDisplayIndicatesToolFailure(iconEntry);

  // A live group's header is a live placeholder like any other: while the
  // provider is rewriting the conversation it must name the phase rather than
  // claim the agent is thinking. Swapped in place, never remounted (§7.3).
  const label = row.active
    ? row.compacting === true
      ? COMPACTING_LABEL
      : liveWork
        ? liveWorkEntryLabel(liveWork, true, ctx.workspaceRoot)
        : "Thinking"
    : tools.length > 0
      ? summarizeToolGroup(tools)
      : `Thought${reasoningCount > 1 ? ` (×${reasoningCount})` : ""}`;

  const details: React.ReactNode[] = [];
  if (row.expanded) {
    for (let index = 0; index < joined.length; index += 1) {
      const entry = joined[index]!;
      if (entry.tone !== "thinking") {
        details.push(<ToolEntryRow key={entry.id} entry={entry} insideExpandedGroup />);
        continue;
      }
      const run = [entry];
      while (joined[index + 1]?.tone === "thinking") {
        run.push(joined[++index]!);
      }
      details.push(
        <ReasoningTraceBlock
          key={entry.id}
          entries={run}
          live={row.active && index === joined.length - 1}
          showHeader={tools.length > 0}
        />
      );
    }
  }

  return (
    <div>
      <button
        type="button"
        aria-expanded={row.expanded}
        aria-label={failed ? `${label}, tool call failed` : undefined}
        onClick={() => ctx.setExpanded(row.groupId, !row.expanded)}
        title={typeof label === "string" ? label : undefined}
        className="flex min-h-6 w-full max-w-full cursor-pointer items-center rounded-md text-left focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
      >
        <LiveActivityLine
          label={label}
          iconName={iconEntry ? workEntryIconName(iconEntry) : "brain"}
          live={row.active && !failed && (thinking || liveWork !== undefined)}
          failed={failed}
        />
      </button>
      {row.expanded ? <div className="ac-unfold mt-2 flex flex-col">{details}</div> : null}
    </div>
  );
});

function ReasoningTraceBlock({
  entries,
  live,
  showHeader
}: {
  entries: readonly WorkLogEntry[];
  live: boolean;
  showHeader: boolean;
}): React.ReactElement | null {
  const ctx = useTimelineRowContext();
  const first = entries[0];
  if (!first) return null;
  const withText = entries.filter((entry) => (entry.detail?.trim().length ?? 0) > 0);
  if (withText.length === 0 && !live) return null;
  const expanded = !showHeader || ctx.isReasoningExpanded(first.id);
  const label = live ? "Thinking" : "Thought";
  const preview = withText[0]?.detail?.split("\n").map((line) => line.trim()).find(Boolean)
    ?.replace(/^#{1,6}\s+/, "").slice(0, 160) || label;

  return (
    <div className="flex flex-col">
      {showHeader ? (
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => ctx.setReasoningExpanded(first.id, !expanded)}
          className="flex min-h-6 w-full cursor-pointer select-none items-center gap-1.5 rounded-md px-0.5 text-left text-sm leading-relaxed transition-colors hover:bg-neutral-800/40 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500 coarse:min-h-8"
        >
          <span className="flex h-6 w-6 shrink-0 items-center justify-center text-neutral-500">
            <WorkEntryIcon name="brain" />
          </span>
          <span className="min-w-0 flex-1 truncate text-neutral-400">{expanded ? label : preview}</span>
          <DisclosureChevron open={expanded} />
        </button>
      ) : null}
      {expanded && withText.length > 0 ? (
        <div className="ac-scroll-thin ms-7 max-h-96 space-y-3 overflow-auto overscroll-contain px-0.5 py-1 select-text max-sm:ms-3">
          {withText.map((entry) => (
            <ChatMarkdown
              key={entry.id}
              text={entry.detail ?? ""}
              streaming={live && entry === entries.at(-1)}
              onOpenFile={ctx.onOpenFile}
              className="text-neutral-300"
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}

// ---------------------------------------------------------------------------
// The spawn row
// ---------------------------------------------------------------------------

const MEMBER_STATUS_LABEL: Record<RuntimeSubagent["status"], string> = {
  pending: "Working",
  running: "Working",
  waiting: "Working",
  idle: "Idle",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Stopped",
  interrupted: "Stopped"
};

/**
 * One row per spawn batch, in every state: the running turn's live row
 * (`WorkLiveRow`) and a settled turn's hoisted row (`WorkRow`) alike — "Kicked
 * off 3 subagents" while a member works, "Ran 3 subagents" once all are done,
 * each member one click from its drill-in (in a child's drill-in too, which
 * switches to it).
 *
 * **The row stores only ids** — the batch's `workflowId` and its member task
 * ids — and resolves its label, live flag and member list from the roster **at
 * render time**. Persisting a count here would go stale the moment a member
 * finished (§7.6).
 */
const AgentSpawnRow = React.memo(function AgentSpawnRow({
  entry,
  active
}: {
  entry: WorkLogEntry;
  active?: boolean | undefined;
}): React.ReactElement | null {
  const ctx = useTimelineRowContext();
  const roster = useTimelineRoster();
  const spawn = entry.agentSpawn;
  const expanded = ctx.isAgentRowExpanded(entry.id);

  const { agents, coordinator, agentCount } = React.useMemo(
    () =>
      spawn
        ? resolveSpawnRowAgents(roster, spawn)
        : { agents: [] as RuntimeSubagent[], coordinator: null, agentCount: 0 },
    [roster, spawn]
  );

  if (!spawn) return null;

  const coordinatorStatus = coordinator?.status;
  const summary = deriveAgentSpawnSummary({ agents, agentCount, coordinatorStatus });
  // The coordinator names the run; a member's copy is a fallback for a
  // coordinator the roster no longer holds.
  const workflowName =
    coordinator?.workflowName ?? agents.find((agent) => agent.workflowName !== null)?.workflowName ?? null;
  const lead = workflowName ? `${summary.lead} · ${workflowName}` : summary.lead;
  // A batch none of whose members the roster still holds — its 100-row cap
  // evicts the oldest settled agents first, so an old fleet batch loses them
  // all: it keeps the text its entry carries (its merged detail, the latest
  // member row's — what the row showed before it was a spawn row) rather than
  // read "Status unavailable" with nothing to name or open.
  const ownText =
    agents.length === 0 && coordinatorStatus === undefined && spawn.agentTaskIds.length > 0
      ? workEntryDisplayLabel(entry, ctx.workspaceRoot)
      : null;

  return (
    <div className="flex flex-col">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => ctx.setAgentRowExpanded(entry.id, !expanded)}
        className="flex min-w-0 max-w-full cursor-pointer select-none rounded-md text-left transition-colors hover:bg-neutral-800/40 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
      >
        <LiveActivityLine
          label={
            <span className="flex min-w-0 gap-1.5" title={`${lead} · ${ownText ?? summary.status}`}>
              {/* The lead keeps its words unless the line is too short for both, then truncates too. */}
              <span className="min-w-0 max-w-full shrink-[0.2] truncate">{lead}</span>
              <span
                className={cn(
                  "min-w-0 truncate",
                  summary.tone === "failed" ? "text-danger-300" : "text-neutral-500"
                )}
              >
                {ownText ?? summary.status}
              </span>
            </span>
          }
          iconName="bot"
          live={summary.live && active !== false}
          failed={summary.tone === "failed"}
        />
      </button>
      {expanded ? (
        <div className="ac-unfold ms-7 mt-0.5 flex flex-col">
          {coordinator !== null ? (
            // The run itself: its drill-in heads with the workflow's script.
            <SpawnMemberLine agentId={coordinator.id} onOpen={ctx.onOpenAgent}>
              <span className="min-w-0 flex-1 truncate text-neutral-400">
                Workflow · {coordinator.workflowName ?? coordinator.title}
              </span>
              <span className="shrink-0 text-neutral-500">{MEMBER_STATUS_LABEL[coordinator.status]}</span>
            </SpawnMemberLine>
          ) : null}
          {agents.map((agent) => (
            <SpawnMemberLine key={agent.id} agentId={agent.id} onOpen={ctx.onOpenAgent}>
              <span className="min-w-0 flex-1 truncate text-neutral-300">{agent.title}</span>
              <span className="shrink-0 text-neutral-500">{MEMBER_STATUS_LABEL[agent.status]}</span>
            </SpawnMemberLine>
          ))}
          {ownText !== null ? (
            <>
              <p className="whitespace-pre-wrap break-words px-1 py-0.5 text-xs text-neutral-400">{ownText}</p>
              <span className="px-1 py-0.5 text-xs italic text-neutral-600">
                Its agents are no longer in the roster.
              </span>
            </>
          ) : agents.length === 0 ? (
            <span className="px-1 py-0.5 text-xs italic text-neutral-600">
              {coordinator !== null && !isTerminalSubagentStatus(coordinator.status)
                ? "No agents reported yet"
                : "No agent rows reported"}
            </span>
          ) : null}
        </div>
      ) : null}
    </div>
  );
});

/** One agent a spawn row lists: opens its drill-in, or — with no drill-in to open (the embed) — a plain line. */
function SpawnMemberLine({
  agentId,
  onOpen,
  children
}: {
  agentId: string;
  onOpen: ((agentId: string) => void) | null;
  children: React.ReactNode;
}): React.ReactElement {
  if (!onOpen) return <div className="flex min-w-0 items-center gap-2 px-1 py-0.5 text-xs">{children}</div>;
  return (
    <button
      type="button"
      onClick={() => onOpen(agentId)}
      className="flex min-w-0 items-center gap-2 rounded-md px-1 py-0.5 text-left text-xs transition-colors hover:bg-neutral-800/40 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500 coarse:min-h-8"
    >
      {children}
    </button>
  );
}
