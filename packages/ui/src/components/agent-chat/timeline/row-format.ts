/**
 * Pure row-formatting rules.
 *
 * Everything a row *decides* rather than *draws* lives here, so it can be
 * unit-tested without a DOM and without dragging the store, `react-markdown`
 * and the CodeMirror grammars into a node test run. The components in `rows/`
 * import from this file; nothing here imports a component.
 */

import type { ThreadMessageOrigin } from "@orquester/api/agent-chat";

import { agentPromptOf } from "../../../lib/agent-chat/agent-prompt.logic";
import type { AgentChatTimelineRow } from "../../../lib/agent-chat/contracts";
import { isCompactCommandMessage } from "../../../lib/agent-chat/rows.logic";
import { formatContextTokens } from "../status/context-meter";
import { formatGoalElapsed } from "../status/goal-chip";

type Row<K extends AgentChatTimelineRow["kind"]> = Extract<AgentChatTimelineRow, { kind: K }>;

/**
 * The two decisions a row's shell takes for its kind.
 *
 * **Rhythm** is padding on the row shell, not a `gap` on the list, so each row
 * kind declares its own relationship to its neighbours: *activity rows cling
 * together, prose stands clear of them, and a turn opens with room above it*.
 * A stream of twenty tool calls should read as one block of work.
 *
 * **The edge** it lines up on (`.ac-column` in `styles/agent-chat.css`): words
 * and the trail's glyphs on the text's, cards on the column's own.
 */
export function rowShellClass(row: AgentChatTimelineRow): string {
  switch (row.kind) {
    case "message":
      // An agent's launch prompt is a bubble whatever it says; a `/compact`
      // submission renders as a marker, not a bubble.
      if (agentPromptOf(row.message) !== null) return "pb-4";
      if (isCompactCommandMessage(row.message)) return "ac-text py-2";
      if (row.message.role === "user") return "pb-3 pt-7";
      if (row.message.role === "reasoning") return "ac-trail pb-0.5";
      return row.showAssistantMeta ? "ac-text pb-1.5 pt-2" : "ac-text pb-3 pt-2";
    case "assistant-meta":
      return "ac-text pb-2";
    case "work":
    case "work-live":
    case "work-toggle":
    case "activity-group":
    case "thinking":
      return "ac-trail pb-0.5";
    case "turn-fold":
    case "working":
      return "ac-text pb-1.5";
    case "context-compaction":
    case "goal-marker":
      return "ac-text py-2";
    case "visual":
    case "mcp-app":
    case "image":
    case "image-pending":
    case "delegate-group":
      return "py-2";
    case "turn-diff":
    case "proposed-plan":
    case "queued-message":
      return "pb-3 pt-2";
  }
}

/**
 * The compaction label.
 *
 * DELIBERATE DIFFERENCE FROM T3: T3 bakes the before/after counts into the
 * label server-side and the row never sees the numbers
 * (`ProviderRuntimeIngestion.ts:863-868`). We carry `beforeTokens`/`afterTokens`
 * on the event and format here, so the same event renders in whatever unit the
 * client prefers and an older row without numbers still reads correctly.
 */
export function compactionLabel(
  row: Pick<Row<"context-compaction">, "label" | "beforeTokens" | "afterTokens" | "failed">
): string {
  const { beforeTokens, afterTokens } = row;
  // A failed compaction left the conversation unchanged, so any counts on it
  // describe a saving that never happened. Never spell them.
  if (row.failed !== true && typeof beforeTokens === "number" && typeof afterTokens === "number") {
    return `${row.label} · ${formatContextTokens(beforeTokens)} → ${formatContextTokens(afterTokens)} tokens`;
  }
  return row.label;
}

/**
 * The muted line under an ended goal's marker:
 * `<rounds> rounds · <elapsed> · <tokens> tokens`, each part only when the
 * provider reported it, and nothing at all when it reported none. Only an
 * `achieved` or `failed` marker has one — a set or a check has cost nothing
 * worth a line yet, and the chip shows the live counters.
 *
 * The same token and duration spellings as the goal chip's popover, so one
 * goal never reads in two units — elapsed left out at zero, `<1s` under a
 * second (`formatGoalElapsed`).
 */
export function goalMarkerStats(
  row: Pick<Row<"goal-marker">, "change" | "rounds" | "elapsedMs" | "tokensUsed">
): string | null {
  if (row.change !== "achieved" && row.change !== "failed") return null;
  const known = (value: number | undefined): value is number =>
    typeof value === "number" && Number.isFinite(value) && value >= 0;
  const parts: string[] = [];
  if (known(row.rounds)) parts.push(`${row.rounds} ${row.rounds === 1 ? "round" : "rounds"}`);
  const elapsed = formatGoalElapsed(row.elapsedMs);
  if (elapsed !== null) parts.push(elapsed);
  if (known(row.tokensUsed)) parts.push(`${formatContextTokens(row.tokensUsed)} tokens`);
  return parts.length > 0 ? parts.join(" · ") : null;
}

/**
 * What the live placeholders say while the provider rewrites the conversation.
 *
 * One constant because three surfaces show it — the working row, the thinking
 * placeholder and a live activity group's header — and a compaction that
 * spells itself differently in two places reads as two different things
 * happening.
 *
 * *T3: `MessagesTimeline.tsx:2875-2882` (`CompactingLabel`), which says
 * "Compacting…"; ours names the noun because our status line already carries
 * the short form and the timeline row has the width for it.*
 */
export const COMPACTING_LABEL = "Compacting context…";


export function proposedPlanTitle(markdown: string): string {
  const heading = /^#{1,6}\s+(.+)$/m.exec(markdown)?.[1]?.trim();
  if (heading !== undefined && heading.length > 0) return heading;
  const firstLine = markdown
    .split("\n")
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  return firstLine !== undefined && firstLine.length > 0 ? firstLine.slice(0, 80) : "Proposed plan";
}

/** The plan without the heading its card already shows as its title. */
export function planBodyMarkdown(markdown: string): string {
  const [, body] = /^\s*#{1,6}[ \t]+[^\n]+\n+([\s\S]*\S[\s\S]*)$/.exec(markdown) ?? [];
  return body ?? markdown;
}

export function planFileName(markdown: string): string {
  const slug = proposedPlanTitle(markdown)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60);
  return `${slug.length > 0 ? slug : "plan"}.md`;
}


/** Over this the body clamps with a mask fade and a "Show full message" toggle. */
const USER_MESSAGE_CLAMP_CHARS = 600;
const USER_MESSAGE_CLAMP_LINES = 8;

export function shouldClampUserMessage(text: string): boolean {
  return text.length > USER_MESSAGE_CLAMP_CHARS || text.split("\n").length > USER_MESSAGE_CLAMP_LINES;
}

// Adapted from T3 Code (MIT): apps/web/src/components/chat/TimelineUserMessageRow.tsx
// (`folded = userMessage.attribution === "agent"`, `foldSummary`).

/**
 * The ways another chat's message arrives that fold to one line, so the user's own messages
 * stay easy to find. "Needs input in" (`attention`) stays open: it asks the user to act. A
 * merged-back result is not a thread message at all and stays open too.
 */
const FOLDED_THREAD_ORIGINS: ReadonlySet<ThreadMessageOrigin> = new Set<ThreadMessageOrigin>([
  "sent",
  "reply",
  "opened",
  "delegated"
]);

export function foldsThreadMessage(origin: ThreadMessageOrigin): boolean {
  return FOLDED_THREAD_ORIGINS.has(origin);
}

/** A folded message's one line: its first line with text, whitespace collapsed; "" for none. */
export function foldedMessageSummary(body: string): string {
  for (const line of body.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed.length > 0) return trimmed.replace(/\s+/g, " ");
  }
  return "";
}


export function queuedStatusLabel(holdUntilUserAction: boolean, isNext: boolean): string {
  if (holdUntilUserAction) return "Waits for Send now";
  return isNext ? "Sends after the next tool call or when the turn ends" : "Sends after the messages above it";
}


/** Cheap enough to run on every expanded tool row; no parse involved. */
export function looksLikeUnifiedDiff(text: string): boolean {
  return /^diff --git /m.test(text) || (/^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@/m.test(text) && /^[+-]/m.test(text));
}

const HUNK = /^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/;
const FILE_META =
  /^(?:index |old mode |new mode |new file mode |deleted file mode |similarity index |dissimilarity index |rename (?:from|to) |copy (?:from|to) |--- |\+\+\+ |Binary files .* differ$)/;

/**
 * A text that ends in a diff, as what stands before the diff (`git show`'s
 * commit, a `git status`) and the diff itself. Null when it holds none, or when
 * anything that is not diff follows its first line: the diff view shows only
 * files and hunks, so that text is shown as it is.
 */
export function splitTrailingDiff(text: string): { lead: string; diff: string } | null {
  const lines = text.split(/\r?\n/);
  const start = lines.findIndex(
    (line, index) =>
      line.startsWith("diff --git ") || HUNK.test(line) || (line.startsWith("--- ") && (lines[index + 1] ?? "").startsWith("+++ "))
  );
  if (start < 0) return null;
  let oldLeft = 0;
  let newLeft = 0;
  // `--- x` / `+++ y` and git's extended headers belong before a file's first hunk only.
  let inHeader = true;
  for (const line of lines.slice(start)) {
    if (oldLeft > 0 || newLeft > 0) {
      if (line.startsWith("+")) newLeft -= 1;
      else if (line.startsWith("-")) oldLeft -= 1;
      else if (line === "" || line.startsWith(" ")) {
        oldLeft -= 1;
        newLeft -= 1;
      } else if (!line.startsWith("\\")) return null;
      continue;
    }
    const hunk = HUNK.exec(line);
    if (hunk) {
      oldLeft = Number(hunk[1] ?? 1);
      newLeft = Number(hunk[2] ?? 1);
      inHeader = false;
    } else if (line.startsWith("diff --git ")) inHeader = true;
    else if (line !== "" && !line.startsWith("\\") && !(inHeader && FILE_META.test(line))) return null;
  }
  const raw = text.split("\n");
  return { lead: raw.slice(0, start).join("\n"), diff: raw.slice(start).join("\n") };
}
