/**
 * What a chat's draft becomes when two devices changed it since they last agreed (`base`). Pure.
 *
 * The rule: words either device wrote are never dropped. Changes in different places are both
 * applied; changes to the same place keep the longer text when it holds the other, else both.
 */

import { persistedDraftAfterReturn, persistedDraftsEqual } from "../../components/agent-chat/composer/composer-draft";
import type { ComposerDraft } from "./composer.logic";

/** The one stretch of `from` (`start`..`end`) that `to` replaced by `text`. */
function changeBetween(from: string, to: string): { start: number; end: number; text: string } {
  const shortest = Math.min(from.length, to.length);
  let start = 0;
  while (start < shortest && from[start] === to[start]) start++;
  let tail = 0;
  while (tail < shortest - start && from[from.length - 1 - tail] === to[to.length - 1 - tail]) tail++;
  return { start, end: from.length - tail, text: to.slice(start, to.length - tail) };
}

function mergeText(base: string, local: string, remote: string): string {
  if (local === remote || remote === base) return local;
  if (local === base) return remote;
  const mine = changeBetween(base, local);
  const theirs = changeBetween(base, remote);
  if (mine.start === theirs.start && mine.end === theirs.end) {
    if (mine.text.startsWith(theirs.text)) return local;
    if (theirs.text.startsWith(mine.text)) return remote;
  } else if (mine.end <= theirs.start || theirs.end <= mine.start) {
    const [first, last] = mine.end <= theirs.start ? [mine, theirs] : [theirs, mine];
    return base.slice(0, first.start) + first.text + base.slice(first.end, last.start) + last.text + base.slice(last.end);
  }
  if (local.includes(remote)) return local;
  if (remote.includes(local)) return remote;
  return `${remote}\n\n${local}`;
}

/** `local` with what `remote` added to and removed from `base` since. */
function mergeById<T extends { id: string }>(base: readonly T[], local: readonly T[], remote: readonly T[]): T[] {
  const has = (list: readonly T[], id: string): boolean => list.some((entry) => entry.id === id);
  return [
    ...remote.filter(({ id }) => has(local, id) || !has(base, id)),
    ...local.filter(({ id }) => !has(remote, id) && !has(base, id))
  ];
}

const sameFiles = (a: ComposerDraft, b: ComposerDraft): boolean =>
  persistedDraftsEqual({ text: "", attachments: a.attachments }, { text: "", attachments: b.attachments });

export function mergeDrafts(base: ComposerDraft, local: ComposerDraft, remote: ComposerDraft): ComposerDraft {
  const quotes = mergeById(base.quotes ?? [], local.quotes ?? [], remote.quotes ?? []);
  const rest = quotes.length > 0 ? { quotes } : {};
  if (sameFiles(local, remote) || sameFiles(local, base) || sameFiles(remote, base)) {
    const { attachments } = sameFiles(local, base) ? remote : local;
    return { text: mergeText(base.text, local.text, remote.text), attachments, ...rest };
  }
  // Files changed on both: one draft goes behind the other, so each `[Image #N]` keeps naming its own.
  const { text, attachments } = persistedDraftAfterReturn({
    persisted: { text: remote.text, attachments: remote.attachments },
    message: { text: local.text === remote.text ? "" : local.text, attachments: local.attachments }
  });
  return { text, attachments, ...rest };
}

/** Where a caret at `at` of `from` stands once the text reads `to`. */
export function caretAfterChange(from: string, to: string, at: number): number {
  const change = changeBetween(from, to);
  if (at <= change.start) return at;
  if (at >= change.end) return at + to.length - from.length;
  return change.start + change.text.length;
}
