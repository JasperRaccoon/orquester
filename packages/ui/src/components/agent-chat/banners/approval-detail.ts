/**
 * What a file-change approval card shows.
 *
 * **Approving a write you cannot see is the failure this prevents.** Two
 * sources, in order:
 *
 *  1. `approval.detail`, from the adapter's `request.opened`. Preferred: the
 *     adapter knows what it is about to write.
 *  2. The **joined `item.started` activity**, matched by `toolUseId`. An
 *     approval and the tool call it gates share that id by construction
 *     ("stable across the in-progress and completed updates of ONE
 *     call"), and `toolUseId`, `changedFiles`, `command` and `detail` all
 *     survive the slimming, so the join works on the wire payload.
 *
 * When neither yields anything the card says so in words, rather than echoing
 * its own title — "no detail" is information; a repeated label is not.
 */

import type { PendingApproval, ThreadItem } from "@orquester/api/agent-chat";

/** The allow-listed payload fields this module reads. */
interface JoinablePayload {
  itemType?: unknown;
  toolUseId?: unknown;
  title?: unknown;
  detail?: unknown;
  command?: unknown;
  changedFiles?: unknown;
}

function payloadOf(item: ThreadItem): JoinablePayload {
  if (item.kind !== "activity") return {};
  const payload = item.payload;
  return typeof payload === "object" && payload !== null ? (payload as JoinablePayload) : {};
}

function asString(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value : null;
}

function asStringArray(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((entry): entry is string => typeof entry === "string") : [];
}

/**
 * The tool-call activity an approval is gating, or `null`.
 *
 * Matched on `toolUseId` only. There is deliberately **no positional
 * heuristic** ("the most recent file write"): with two writes in flight a
 * guess shows the user one path and writes another, which is worse than
 * showing nothing — this card exists so the user can see what they approve.
 */
function findApprovalItem(
  approval: Pick<PendingApproval, "toolUseId">,
  entries: readonly ThreadItem[]
): ThreadItem | null {
  const toolUseId = approval.toolUseId;
  if (!toolUseId) return null;
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    const entry = entries[index];
    if (!entry || entry.kind !== "activity") continue;
    if (asString(payloadOf(entry).toolUseId) === toolUseId) return entry;
  }
  return null;
}

/** A path list plus whatever body the item carries, as one mono block. */
function detailFromItem(item: ThreadItem): string | null {
  const payload = payloadOf(item);
  const changed = asStringArray(payload.changedFiles);
  const body = asString(payload.detail) ?? asString(payload.command);
  const title = asString(payload.title);

  const parts: string[] = [];
  if (changed.length > 0) parts.push(changed.join("\n"));
  else if (title) parts.push(title);
  if (body) parts.push(body);
  return parts.length > 0 ? parts.join("\n\n") : null;
}

export interface ResolvedApprovalDetail {
  /** The block to render, or `null` when genuinely nothing is known. */
  text: string | null;
  /** Render with diff colouring: the body has unified-diff lines. */
  isDiff: boolean;
}

/** `+`/`-` at line starts, but not a `+++`/`---` file header alone. */
function looksLikeDiff(text: string): boolean {
  let added = false;
  let removed = false;
  for (const line of text.split("\n")) {
    if (line.startsWith("+++") || line.startsWith("---")) continue;
    if (line.startsWith("@@")) return true;
    if (line.startsWith("+")) added = true;
    else if (line.startsWith("-")) removed = true;
    if (added && removed) return true;
  }
  return added || removed;
}

export function resolveApprovalDetail(
  approval: Pick<PendingApproval, "detail" | "toolUseId">,
  entries: readonly ThreadItem[] = []
): ResolvedApprovalDetail {
  const fromRequest = asString(approval.detail);
  if (fromRequest) {
    return { text: fromRequest, isDiff: looksLikeDiff(fromRequest) };
  }
  const item = findApprovalItem(approval, entries);
  const fromItem = item ? detailFromItem(item) : null;
  if (fromItem) {
    return { text: fromItem, isDiff: looksLikeDiff(fromItem) };
  }
  return { text: null, isDiff: false };
}

/**
 * What the body says when nothing is known. Never the card's own title: the
 * user must be able to tell "this writes something I cannot see" from "this
 * writes the file named in the heading".
 */
export const APPROVAL_DETAIL_UNAVAILABLE =
  "This request arrived without any detail. Decline it unless you know what it does.";

/** A unified-diff line's tone, for the card's per-line colouring. */
export type DiffLineTone = "added" | "removed" | "meta" | "context";

const HUNK_HEADER = /^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/;

/**
 * The tone of every line of `text`, in order. A removed `-- x` reads `--- x`,
 * so a `---`/`+++` line is a file header only as that pair outside a hunk's
 * counted lines; anywhere else it is a change.
 */
export function diffLineTones(text: string): DiffLineTone[] {
  const lines = text.split("\n");
  const tones: DiffLineTone[] = [];
  let oldLeft = 0;
  let newLeft = 0;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index]!;
    if (line.startsWith("@@")) {
      const counts = HUNK_HEADER.exec(line);
      oldLeft = counts ? Number(counts[1] ?? 1) : 0;
      newLeft = counts ? Number(counts[2] ?? 1) : 0;
      tones.push("meta");
    } else if (oldLeft <= 0 && newLeft <= 0 && line.startsWith("--- ") && lines[index + 1]?.startsWith("+++ ")) {
      tones.push("meta", "meta");
      index += 1;
    } else if (line.startsWith("+")) {
      newLeft -= 1;
      tones.push("added");
    } else if (line.startsWith("-")) {
      oldLeft -= 1;
      tones.push("removed");
    } else {
      if (line === "" || line.startsWith(" ")) {
        oldLeft -= 1;
        newLeft -= 1;
      } else if (!line.startsWith("\\")) {
        // No hunk line starts like this: the hunk was cut short.
        oldLeft = 0;
        newLeft = 0;
      }
      tones.push("context");
    }
  }
  return tones;
}
