import React from "react";
import { ArrowDownToLine, ArrowRightLeft, ArrowUpRight, CircleStop, Layers, UserRound } from "lucide-react";
import { stopCascadedSummary } from "@orquester/api/agent-chat";

import type { RuntimeSubagent } from "@orquester/api";

import { cn } from "../../../../lib/cn";
import { shortAccountLabel } from "../../../../lib/account-label";
import { identityChangeSummary } from "../../../../lib/agent-chat/account-switch";
import { profileChangeSummary } from "../../../../lib/session-profiles/logic";
import type { AgentChatTimelineRow, WorkLogEntry } from "../../../../lib/agent-chat/contracts";
import { fullOutputSourceOf } from "../../../../lib/agent-chat/full-output";
import {
  CopyButton,
  ShimmerText
} from "../../primitives";
import { ActivityPulse } from "../../../ui/activity-pulse";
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
import { splitTrailingDiff } from "../unified-diff";
import { ChatMarkdown, REASONING_PROSE } from "../markdown/ChatMarkdown";
import { Unfold } from "../Unfold";
import { FileTypeIcon } from "../../../../icons/files";
import { InlineDiff, looksLikeUnifiedDiff } from "./InlineDiff";
import { WorkEntryIcon } from "./icons";
import { FailedMark, TRAIL_INDENT, TRAIL_LINE, TRAIL_PRESS, TrailChevron, TrailSlot } from "./Trail";
import { ChatIconButton } from "../../primitives/ChatIconButton";
import { useChatHost } from "../../chat-host";

// What a host without the app's stores reads: nothing live, so a row names
// things as their events recorded them.
const useNoAccounts = (): undefined => undefined;
const useNoProfiles = (): null => null;
const useNoName = (): undefined => undefined;

type Row<K extends AgentChatTimelineRow["kind"]> = Extract<AgentChatTimelineRow, { kind: K }>;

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
  const running = live && !failed;
  return (
    <>
      <TrailSlot iconName={iconName} live={running} failed={failed} />
      <ShimmerText live={running} className="min-w-0 truncate">
        {label}
      </ShimmerText>
      {failed ? <FailedMark /> : null}
      {trailing}
    </>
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
  // page shape, so returning to a tab restores where you were reading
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
        // A followed pane left at its end has no place to restore: it reopens at the end, following.
        ctx.setToolOutputOffset(id, shell && atEndRef.current ? 0 : node.scrollTop);
      }}
      {...(shell ? { "data-shell-output": "true" } : {})}
      className={cn(
        "ac-scroll-thin cursor-text select-text overflow-auto overscroll-contain whitespace-pre-wrap break-words font-mono text-[length:var(--font-size-code,0.75rem)] leading-[1.6] text-neutral-400",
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
    <div className="space-y-2.5">
      {questionIds.map((questionId) => {
        const value = answer.answers[questionId];
        return (
          <div key={questionId} className="space-y-0.5">
            {answer.questionTextById?.[questionId] ? (
              <p className="whitespace-pre-wrap break-words text-ui text-neutral-400">
                {answer.questionTextById[questionId]}
              </p>
            ) : null}
            <p className="whitespace-pre-wrap break-words text-ui font-medium text-neutral-100">
              {typeof value === "string" ? value : JSON.stringify(value)}
            </p>
          </div>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Notices: facts about this point in the conversation
// ---------------------------------------------------------------------------

/**
 * A fact about this point in the conversation, on the trail's own lines: its
 * glyph in the slot, its words where the labels are. No band and no colour of
 * its own — nothing here failed or waits for the user.
 */
function NoticeLine({
  id,
  icon,
  action,
  children,
  ...data
}: {
  id: string;
  icon: React.ReactNode;
  action?: React.ReactNode;
  children: React.ReactNode;
} & { [key: `data-${string}`]: string }): React.ReactElement {
  return (
    <div data-activity-id={id} {...data} className="flex min-h-7 min-w-0 items-start gap-2.5 px-1.5 py-1 text-ui text-neutral-300">
      <span className="flex h-5 w-4 shrink-0 items-center justify-center text-neutral-400">{icon}</span>
      <span className="min-w-0 break-words">{children}</span>
      {action}
    </div>
  );
}

/**
 * "You asked for X, Y answered".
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
    <NoticeLine id={entry.id} icon={<WorkEntryIcon name="shuffle" size={14} className="text-info" />}>
      {entry.label}
      {detail.length > 0 ? <span className="text-neutral-400"> · {detail}</span> : null}
    </NoticeLine>
  );
}

/**
 * "From here on, another identity".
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
    <NoticeLine id={entry.id} icon={<UserRound size={14} strokeWidth={1.8} aria-hidden />}>
      {label}
    </NoticeLine>
  );
}

/**
 * "From here on, another Agent Profile", named from the LIVE profile list
 * (the chat host's; in the app, the one the composer's chip loads) like the identity row: the log
 * keeps ids only, and a profile renamed later reads under its current name.
 */
function ProfileNoticeRow({ entry }: { entry: WorkLogEntry }): React.ReactElement {
  const useProfiles = useChatHost().useSessionProfiles ?? useNoProfiles;
  const profiles = useProfiles();
  const label = entry.profileSwitch ? profileChangeSummary(entry.profileSwitch, profiles) : entry.label;
  return (
    <NoticeLine id={entry.id} data-profile-change="" icon={<Layers size={14} strokeWidth={1.8} aria-hidden />}>
      {label}
    </NoticeLine>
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
    <NoticeLine
      id={entry.id}
      data-stop-cascade={cause.parentSessionId}
      icon={<CircleStop size={14} strokeWidth={1.8} aria-hidden />}
      action={
        chatTabs && liveTitle !== undefined ? (
          <button
            type="button"
            onClick={() => chatTabs.open(cause.parentSessionId)}
            title={`Open “${liveTitle}”`}
            className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded px-1 text-xs text-accent underline-offset-2 can-hover:hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:-my-2 coarse:h-9 coarse:px-2"
          >
            Open
            <ArrowUpRight size={12} strokeWidth={1.8} aria-hidden />
          </button>
        ) : undefined
      }
    >
      {label}
    </NoticeLine>
  );
}

/**
 * "Continued from “<source>” (Claude Opus 4.1)": the first row of a chat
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
    <NoticeLine
      id={entry.id}
      data-continued-from={continuation.parentThreadId}
      icon={<ArrowRightLeft size={14} strokeWidth={1.8} aria-hidden />}
    >
      Continued from{" "}
      {!chatTabs ? (
        <span>“{continuation.sourceTitle}”</span>
      ) : liveTitle !== undefined ? (
        <button
          type="button"
          data-thread-link={continuation.parentThreadId}
          onClick={() => chatTabs.open(continuation.parentThreadId)}
          title={`Open “${liveTitle}”`}
          className="inline rounded text-accent underline-offset-2 can-hover:hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-accent"
        >
          “{liveTitle}”
          <ArrowUpRight size={12} strokeWidth={1.8} aria-hidden className="ml-0.5 inline align-[-1px]" />
        </button>
      ) : (
        <span title="That chat's tab was closed">“{continuation.sourceTitle}” (closed)</span>
      )}{" "}
      <span className="text-neutral-400">({continuation.sourceLabel})</span>
      {detail.length > 0 ? <span className="block text-xs text-neutral-400">{detail}</span> : null}
    </NoticeLine>
  );
}

// ---------------------------------------------------------------------------
// The tool row
// ---------------------------------------------------------------------------

/**
 * The thread a thread or delegation session tool created or acted on:
 * a link that opens its tab, named by the tab's live title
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
      <span className="shrink-0 text-xs text-neutral-500" data-thread-link="closed" title="That chat's tab was closed">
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
      className="inline-flex h-5 min-w-0 max-w-[45%] shrink items-center gap-0.5 rounded px-1 text-xs text-accent underline-offset-2 can-hover:hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:min-h-8 coarse:px-2"
    >
      <span className="min-w-0 truncate">{title}</span>
      <ArrowUpRight size={12} strokeWidth={1.8} aria-hidden className="shrink-0" />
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

function patchedFileLabel({ detail: _patch, ...entry }: WorkLogEntry, workspaceRoot: string | undefined): string {
  return workEntryDisplayLabel(entry, workspaceRoot);
}

/** The same rule for the line that says what the agent does right now. */
function liveLabel(entry: WorkLogEntry, active: boolean, workspaceRoot: string | undefined): string {
  const { detail, ...named } = entry;
  return liveWorkEntryLabel(detail !== undefined && looksLikeUnifiedDiff(detail) ? named : entry, active, workspaceRoot);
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
  // A device tool's row names its device as the host's store knows it.
  const deviceLink = entry.sessionTool !== undefined ? entry.deviceLink : undefined;
  const useDeviceName = deviceRows?.useName ?? useNoName;
  const storeDeviceName = useDeviceName(deviceLink);
  // Desktops: a desktop tool's row names its desktop as the host's store knows it.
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
  // The account switch is the same kind of statement.
  if (workEntryIsIdentityChange(entry)) return <IdentityNoticeRow entry={entry} />;
  if (workEntryIsProfileChange(entry)) return <ProfileNoticeRow entry={entry} />;
  if (workEntryIsStopCascade(entry)) return <StopCascadeNoticeRow entry={entry} />;
  if (workEntryIsContinuation(entry)) return <ContinuationNoticeRow entry={entry} />;

  const iconName: RowGlyphName = warning || destructive ? "circle-alert" : workEntryIconName(entry);
  const namedLabel =
    deviceLink !== undefined
      ? workEntryDisplayLabel(entry, ctx.workspaceRoot, () => storeDeviceName)
      : desktopLink !== undefined
        ? workEntryDisplayLabel(entry, ctx.workspaceRoot, undefined, () => desktopTitle)
        : (displayLabel ?? workEntryDisplayLabel(entry, ctx.workspaceRoot));
  // An edit whose detail is its patch is named by its file, not by `diff --git`.
  const label = looksLikeUnifiedDiff(namedLabel) ? patchedFileLabel(entry, ctx.workspaceRoot) : namedLabel;
  // Blank lines around it go; the first line's own indentation is part of a command's output.
  const detail = entry.detail?.replace(/^(?:[ \t]*\r?\n)+/, "").trimEnd() ?? "";
  const command = entry.command?.trim() ?? "";
  const changedFiles = entry.changedFiles ?? [];
  // A file change's detail is its patch. Any other text may hold more than a diff, and all of it is shown.
  const patch = !looksLikeUnifiedDiff(detail)
    ? null
    : entry.itemType === "file_change"
      ? { lead: "", diff: detail }
      : splitTrailingDiff(detail);
  const diff = patch?.diff ?? null;
  const output = patch === null ? detail : patch.lead.trimEnd();
  const fullOutput = fullOutputSourceOf(entry);

  const canExpand =
    entry.questionAnswer !== undefined ||
    command.length > 0 ||
    detail.length > 0 ||
    changedFiles.length > 0;

  // The shell's own command row, inside its drill-in: its output pane is the
  // content of that view, not a detail folded under a label.
  const shellRow = ctx.backgroundShell && entry.itemType === "command_execution";

  // The row-tone table, and nothing beyond it: a warning gets the warn
  // colour, a SEVERE failure the destructive one, and every other row —
  // including a tool that exited non-zero, which only says "failed" — stays muted.
  const headingClass = warning ? "text-warn" : destructive ? "text-danger" : "text-neutral-400";
  // A command (and a path, which is all a file change's label is) is set in
  // mono; the words of any other tool in the interface's own type.
  const mono = command.length > 0 ? label.trim() === command : changedFiles.length > 0 && (detail.length === 0 || diff !== null);
  // Likewise a detail that is the row's own label, when it fits in one.
  const detailInLabel = label.trim() === detail.trim() && detail.length <= 160 && !detail.includes("\n");
  const hasOutput = output.length > 0 && !detailInLabel;
  // A short command is whole in its own label; one too long for a line, or a
  // label in words, repeats it in the body — as does a command that printed
  // nothing, so that opening its row always shows something to copy.
  const commandInBody =
    command.length > 0 &&
    (label.trim() !== command ||
      command.length > 72 ||
      command.includes("\n") ||
      (!hasOutput && diff === null && changedFiles.length === 0));
  const wrapLabel = expanded && !commandInBody && (detailInLabel || label.trim() !== detail.trim());

  // Every path in a project starts with the same folders: closed, the row names
  // the file from the project down; open, it says the whole path. Never in a
  // command, which reads as it ran.
  const shownLabel =
    !expanded && command.length === 0 && ctx.workspaceRoot ? label.replace(`${ctx.workspaceRoot}/`, "") : label;

  const toggle = (): void => ctx.setExpanded(entry.id, !expanded);

  return (
    <div {...(shellRow ? { "data-background-shell": "true" } : {})} className={cn("min-w-0", expanded && canExpand && "mb-1.5")}>
      <div
        data-activity-id={entry.id}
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
        // Expanded, a long label wraps: the glyph and the chevron stay on its first line.
        className={cn(TRAIL_LINE, canExpand && TRAIL_PRESS, wrapLabel && "items-start")}
      >
        <TrailSlot
          iconName={iconName}
          failed={failed}
          className={warning ? "text-warn" : destructive ? "text-danger" : undefined}
        />
        <span
          className={cn(
            "min-w-0",
            mono && "font-mono text-xs leading-5",
            // Collapsed truncates; expanded wraps AND becomes selectable —
            // without `select-text` a drag to select it toggles the row.
            wrapLabel ? "select-text whitespace-pre-wrap [overflow-wrap:anywhere]" : "truncate",
            expanded && !warning && !destructive ? "text-neutral-200" : headingClass
          )}
          onClick={wrapLabel ? stopRowToggleWhileSelectingText : undefined}
          onPointerDown={wrapLabel ? stopRowToggle : undefined}
          title={wrapLabel ? undefined : label}
        >
          {shownLabel}
        </span>
        {failed && !destructive ? <FailedMark /> : null}
        {entry.threadLink && chatTabs ? <ThreadLinkButton link={entry.threadLink} chatTabs={chatTabs} /> : null}
        {deviceLink && deviceRows ? <deviceRows.ShowButton link={deviceLink} sessionId={ctx.sessionId} /> : null}
        {desktopLink && desktopRows ? <desktopRows.ShowButton link={desktopLink} /> : null}
        {canExpand ? <TrailChevron open={expanded} /> : null}
        <span className="ms-auto flex shrink-0">
          <TimelineRowTimestamp createdAt={entry.createdAt} />
        </span>
      </div>
      {deviceLink?.screenshotId && deviceRows ? (
        <deviceRows.ScreenshotThumb link={deviceLink} name={deviceLink.name ?? storeDeviceName} />
      ) : null}
      {desktopLink?.screenshotId && desktopRows ? <desktopRows.ScreenshotThumb link={desktopLink} title={desktopTitle} /> : null}
      <Unfold open={expanded && canExpand} className={cn(TRAIL_INDENT, "min-w-0 pb-1 pt-0.5 max-sm:ms-1.5")}>
        {entry.questionAnswer ? (
          <QuestionAnswerHistory answer={entry.questionAnswer} />
        ) : (
          <>
            {commandInBody || hasOutput ? (
              <div className="min-w-0 overflow-hidden rounded-lg bg-neutral-900">
                {commandInBody ? <CommandPane command={command} /> : null}
                {hasOutput ? (
                  <div className={cn("group/output relative px-3.5 py-2.5", commandInBody && "border-t border-neutral-800")}>
                    <ToolOutput id={entry.id} text={output} ctx={ctx} shell={shellRow} />
                    <CopyButton
                      value={detail}
                      label="Copy output"
                      size="xs"
                      className="absolute right-2 top-2 bg-neutral-900 can-hover:opacity-0 can-hover:focus-visible:opacity-100 can-hover:group-hover/output:opacity-100"
                    />
                  </div>
                ) : null}
              </div>
            ) : null}
            {diff !== null ? (
              <div className={cn("min-w-0", (commandInBody || hasOutput) && "mt-2")}>
                <InlineDiff diff={diff} workspaceRoot={ctx.workspaceRoot} onOpenFile={ctx.onOpenFile} />
              </div>
            ) : null}
            {diff === null && changedFiles.length > 0 ? (
              <div className={cn("-mx-1.5 flex flex-col", (commandInBody || hasOutput) && "mt-1.5")}>
                {changedFiles.map((path) => (
                  <ChangedPath key={path} path={path} onOpenFile={ctx.onOpenFile} />
                ))}
              </div>
            ) : null}
            {/* A promise that the read really has more: where the slimmer
                stamped `truncated`, the item; where a command's output
                streamed, the host's join of it, of which this row may hold only
                the latest (`fullOutputSourceOf`). */}
            {fullOutput !== null && ctx.onLoadFullOutput ? (
              <button
                type="button"
                onClick={() => ctx.onLoadFullOutput?.(entry.id, fullOutput)}
                className="-mx-1.5 mt-1 rounded-md px-1.5 py-1 text-xs font-medium text-neutral-400 transition-colors can-hover:hover:bg-neutral-900 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:py-2.5"
              >
                Load full output
              </button>
            ) : null}
          </>
        )}
      </Unfold>
    </div>
  );
});

/** The whole command, with the prompt sign it was typed after and its copy button. */
function CommandPane({ command }: { command: string }): React.ReactElement {
  return (
    <div className="flex min-w-0 items-start gap-2 py-2.5 pe-2 ps-3.5">
      <span aria-hidden className="select-none font-mono text-xs leading-[1.6] text-neutral-500">
        $
      </span>
      <pre className="ac-scroll-thin max-h-40 min-w-0 flex-1 select-text overflow-auto overscroll-contain whitespace-pre-wrap break-words font-mono text-xs leading-[1.6] text-neutral-100 short:max-h-24">
        {command}
      </pre>
      <CopyButton value={command} label="Copy command" size="xs" className="-my-0.5" />
    </div>
  );
}

/** A file a tool touched: its icon and its path, opening it where something can. */
function ChangedPath({ path, onOpenFile }: { path: string; onOpenFile: ((path: string) => void) | null }): React.ReactElement {
  const line = (
    <>
      <FileTypeIcon name={path} size={14} className="shrink-0" />
      <span className="min-w-0 truncate">{path}</span>
    </>
  );
  const shape = "flex min-h-7 w-full min-w-0 items-center gap-2 rounded-md px-1.5 text-left font-mono text-xs text-neutral-300";
  return onOpenFile ? (
    <button
      type="button"
      title={path}
      onClick={() => onOpenFile(path)}
      className={cn(
        shape,
        "transition-colors can-hover:hover:bg-neutral-900 can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent coarse:min-h-10"
      )}
    >
      {line}
    </button>
  ) : (
    <span title={path} className={shape}>
      {line}
    </span>
  );
}

// ---------------------------------------------------------------------------
// work / work-live / work-toggle
// ---------------------------------------------------------------------------

export const WorkRow = React.memo(function WorkRow({ row }: { row: Row<"work"> }): React.ReactElement {
  const entries = React.useMemo(
    () => joinLifecycleDetails(omitSupersededLifecycleMarkers(row.groupedEntries, (entry) => entry)),
    [row.groupedEntries]
  );
  return (
    <div className={cn("flex min-w-0 flex-col", row.isExpandedToolGroup && "ms-[1.625rem] max-sm:ms-3")}>
      {entries.map((entry) =>
        // A spawn batch is its spawn row in every state — "Kicked off …" while
        // a member works, "Ran …" once all are done, its members one click
        // from their drill-ins — never a plain tool row labelled with its
        // entry's merged detail, the latest member row's (usually the
        // last-finished member's result), as a settled batch was.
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
  const label = liveLabel(row.entry, row.active, ctx.workspaceRoot);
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
    <div className="group/live-row flex w-full min-w-0 items-center gap-1">
      <button
        type="button"
        aria-expanded={row.expanded}
        aria-label={failed ? `${label}, tool call failed` : undefined}
        onClick={() => ctx.setExpanded(row.groupId, !row.expanded)}
        className={cn(TRAIL_LINE, TRAIL_PRESS)}
      >
        <LiveActivityLine
          label={label}
          iconName={workEntryIconName(row.entry)}
          live={row.active && !failed}
          failed={failed}
          trailing={<TrailChevron open={row.expanded} />}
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
      className={cn(TRAIL_LINE, TRAIL_PRESS)}
    >
      <TrailSlot iconName={toolGroupSummaryIconName(row.summaryKind)} />
      <span className={cn("min-w-0 truncate", row.expanded ? "text-neutral-200" : "text-neutral-400")} title={label}>
        {label}
      </span>
      <TrailChevron open={row.expanded} />
      <span className="ms-auto flex shrink-0">
        <TimelineRowTimestamp createdAt={row.createdAt} />
      </span>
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
 * The whole header row is the toggle; its chevron shows only under the pointer
 * (`TrailChevron`), which is what keeps a collapsed timeline calm.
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
  // claim the agent is thinking. Swapped in place, never remounted.
  const label = row.active
    ? row.compacting === true
      ? COMPACTING_LABEL
      : liveWork
        ? liveLabel(liveWork, true, ctx.workspaceRoot)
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
        className={cn(TRAIL_LINE, TRAIL_PRESS)}
      >
        <LiveActivityLine
          label={label}
          iconName={iconEntry ? workEntryIconName(iconEntry) : "brain"}
          live={row.active && !failed && (thinking || liveWork !== undefined)}
          failed={failed}
          trailing={<TrailChevron open={row.expanded} />}
        />
      </button>
      <Unfold open={row.expanded} className="ms-[1.625rem] flex min-w-0 flex-col pt-0.5 max-sm:ms-3">
        {details}
      </Unfold>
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
          className={cn(TRAIL_LINE, TRAIL_PRESS)}
        >
          <TrailSlot iconName="brain" live={live} />
          <span className={cn("min-w-0 truncate", expanded ? "text-neutral-200" : "text-neutral-400")}>
            {expanded ? label : preview}
          </span>
          <TrailChevron open={expanded} />
        </button>
      ) : null}
      <Unfold open={expanded && withText.length > 0} className={cn(showHeader ? TRAIL_INDENT : "ms-1.5", "max-sm:ms-1.5")}>
        <div className="ac-scroll-thin max-h-96 select-text space-y-3 overflow-auto overscroll-contain pb-2 pe-2 pt-0.5">
          {withText.map((entry) => (
            <ChatMarkdown
              key={entry.id}
              text={entry.detail ?? ""}
              streaming={live && entry === entries.at(-1)}
              onOpenFile={ctx.onOpenFile}
              className={REASONING_PROSE}
            />
          ))}
        </div>
      </Unfold>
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
 * finished.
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
        className={cn(TRAIL_LINE, TRAIL_PRESS)}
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
          trailing={<TrailChevron open={expanded} />}
        />
      </button>
      <Unfold open={expanded} className="ms-[1.625rem] flex min-w-0 flex-col max-sm:ms-3">
          {coordinator !== null ? (
            // The run itself: its drill-in heads with the workflow's script.
            <SpawnMemberLine agentId={coordinator.id} onOpen={ctx.onOpenAgent}>
              <span className="min-w-0 flex-1 truncate text-neutral-400">
                Workflow · {coordinator.workflowName ?? coordinator.title}
              </span>
              <MemberStatus status={coordinator.status} />
            </SpawnMemberLine>
          ) : null}
          {agents.map((agent) => (
            <SpawnMemberLine key={agent.id} agentId={agent.id} onOpen={ctx.onOpenAgent}>
              <span className="min-w-0 flex-1 truncate text-neutral-300">{agent.title}</span>
              <MemberStatus status={agent.status} />
            </SpawnMemberLine>
          ))}
          {ownText !== null ? (
            <>
              <p className="whitespace-pre-wrap break-words px-1.5 py-1 text-xs text-neutral-400">{ownText}</p>
              <span className="px-1.5 py-1 text-xs text-neutral-500">
                Its agents are no longer in the roster.
              </span>
            </>
          ) : agents.length === 0 ? (
            <span className="px-1.5 py-1 text-xs text-neutral-500">
              {coordinator !== null && !isTerminalSubagentStatus(coordinator.status)
                ? "No agents reported yet"
                : "No agent rows reported"}
            </span>
          ) : null}
      </Unfold>
    </div>
  );
});

/** A member's state word; the pulse beside it while it works. */
function MemberStatus({ status }: { status: RuntimeSubagent["status"] }): React.ReactElement {
  const label = MEMBER_STATUS_LABEL[status];
  return (
    <span className={cn("flex shrink-0 items-center gap-1.5 text-xs", status === "failed" ? "text-danger" : "text-neutral-500")}>
      {label === "Working" ? <ActivityPulse size={9} /> : null}
      {label}
    </span>
  );
}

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
  if (!onOpen) return <div className="flex min-h-7 min-w-0 items-center gap-2 px-1.5 text-ui">{children}</div>;
  return (
    <button
      type="button"
      onClick={() => onOpen(agentId)}
      className="flex min-h-7 min-w-0 items-center gap-2 rounded-md px-1.5 text-left text-ui transition-colors can-hover:hover:bg-neutral-900 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent coarse:min-h-10"
    >
      {children}
    </button>
  );
}
