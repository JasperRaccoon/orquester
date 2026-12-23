/**
 * Which words of a changed line changed (no React). A diff marks a whole line
 * as removed and another as added; inside such a pair, only what differs is
 * worth the eye's attention.
 */

import type { DiffRow } from "./git-diff";

/** A half-open range of characters in a line. */
export type WordRange = readonly [start: number, end: number];

/** Lines longer than this (a minified bundle) are compared by their common ends alone. */
const MAX_WORDS = 160;
/** Below this share of text in common the two lines are different lines, and marking most of both says nothing. */
const MIN_ALIKE = 0.45;

const wordsOf = (line: string): string[] => line.match(/[\p{L}\p{N}_$]+|\s+|[^\p{L}\p{N}_$\s]/gu) ?? [];
const weightOf = (word: string): number => (/\S/.test(word) ? word.length : 0);

/** Which words of `a` and `b` belong to their longest common run of words. */
function commonWords(a: readonly string[], b: readonly string[]): { inA: boolean[]; inB: boolean[] } {
  const inA = new Array<boolean>(a.length).fill(false);
  const inB = new Array<boolean>(b.length).fill(false);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) {
    inA[start] = inB[start] = true;
    start += 1;
  }
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA -= 1;
    endB -= 1;
    inA[endA] = inB[endB] = true;
  }
  const rows = endA - start;
  const cols = endB - start;
  if (rows === 0 || cols === 0 || rows > MAX_WORDS || cols > MAX_WORDS) return { inA, inB };

  // Longest common subsequence of what is left between the common ends.
  const width = cols + 1;
  const best = new Uint16Array((rows + 1) * width);
  for (let i = rows - 1; i >= 0; i -= 1) {
    for (let j = cols - 1; j >= 0; j -= 1) {
      best[i * width + j] =
        a[start + i] === b[start + j]
          ? best[(i + 1) * width + j + 1]! + 1
          : Math.max(best[(i + 1) * width + j]!, best[i * width + j + 1]!);
    }
  }
  for (let i = 0, j = 0; i < rows && j < cols; ) {
    if (a[start + i] === b[start + j]) {
      inA[start + i] = inB[start + j] = true;
      i += 1;
      j += 1;
    } else if (best[(i + 1) * width + j]! >= best[i * width + j + 1]!) {
      i += 1;
    } else {
      j += 1;
    }
  }
  return { inA, inB };
}

/** The words left out of the common ones, as ranges; two parted only by blanks read as one. */
function rangesOf(words: readonly string[], common: readonly boolean[]): WordRange[] {
  const ranges: [number, number][] = [];
  let at = 0;
  let blankSince = -1;
  words.forEach((word, index) => {
    const end = at + word.length;
    if (!common[index]) {
      const last = ranges[ranges.length - 1];
      if (last && (last[1] === at || last[1] === blankSince)) last[1] = end;
      else ranges.push([at, end]);
      blankSince = -1;
    } else if (/\S/.test(word)) {
      blankSince = -1;
    } else if (ranges[ranges.length - 1]?.[1] === at) {
      blankSince = at;
    }
    at = end;
  });
  return ranges;
}

/** What changed between two versions of a line, on each side. Empty when they are the same or not alike. */
export function changedWords(before: string, after: string): { before: WordRange[]; after: WordRange[] } {
  const none = { before: [], after: [] };
  if (before === after) return none;
  const a = wordsOf(before);
  const b = wordsOf(after);
  const { inA, inB } = commonWords(a, b);
  const total = [...a, ...b].reduce((sum, word) => sum + weightOf(word), 0);
  const shared = a.reduce((sum, word, index) => sum + (inA[index] ? weightOf(word) * 2 : 0), 0);
  if (total === 0 || shared / total < MIN_ALIKE) return none;
  return { before: rangesOf(a, inA), after: rangesOf(b, inB) };
}

/**
 * The changed words of a hunk, by row index: every run of removed lines is
 * read against the run of added lines that follows it, line by line.
 */
export function hunkChangedWords(rows: readonly DiffRow[]): Map<number, WordRange[]> {
  const marks = new Map<number, WordRange[]>();
  for (let index = 0; index < rows.length; ) {
    if (rows[index]!.type !== "del") {
      index += 1;
      continue;
    }
    const removed = index;
    while (rows[index]?.type === "del") index += 1;
    const added = index;
    while (rows[index]?.type === "add") index += 1;
    const pairs = Math.min(added - removed, index - added);
    for (let pair = 0; pair < pairs; pair += 1) {
      const words = changedWords(rows[removed + pair]!.text, rows[added + pair]!.text);
      if (words.before.length > 0) marks.set(removed + pair, words.before);
      if (words.after.length > 0) marks.set(added + pair, words.after);
    }
  }
  return marks;
}
