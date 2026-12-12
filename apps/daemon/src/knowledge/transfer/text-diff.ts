/**
 * Knowledge Graph plugin — a document body's diff for an update preview (update-from-file spec,
 * "The comparison"): paragraphs removed and added between the copy's text and the file's, the
 * unchanged ones collapsed to a count. Paragraphs are separated by blank lines; within a changed
 * stretch, runs of removed and added text are kept in order. Cut at `maxChars` of removed and added
 * text (`truncated`).
 *
 * The diff is Myers' over paragraphs, after the common start and end are set aside. Its work grows
 * with the paragraphs times the edits between them: past {@link MAX_EDITS} or {@link MAX_WORK}, the
 * changed middle is shown as wholly replaced (removed, then added) rather than computed.
 */

import { KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, type KnowledgeTextDiff, type KnowledgeTextDiffPart } from "@orquester/api";

/** The most paragraph edits looked for (the search keeps one row per edit: memory grows with its square). */
const MAX_EDITS = 2_000;
/** About the most steps the search takes (paragraphs of the changed middle × edits). */
const MAX_WORK = 16_000_000;

const SAME = 0;
const REMOVED = 1;
const ADDED = 2;
type Op = typeof SAME | typeof REMOVED | typeof ADDED;

export function paragraphDiff(before: string, after: string, maxChars: number = KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS): KnowledgeTextDiff {
  const a = paragraphsOf(before);
  const b = paragraphsOf(after);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const ops: Op[] = new Array<Op>(start).fill(SAME);
  for (const op of middleOps(a.slice(start, endA), b.slice(start, endB))) ops.push(op);
  for (let i = endA; i < a.length; i++) ops.push(SAME);
  return cut(group(ops, a, b), maxChars >= 0 ? maxChars : 0);
}

/** Paragraphs: split on blank lines (CRLF read as LF), each without trailing whitespace; empty ones dropped. */
function paragraphsOf(text: string): string[] {
  return text
    .replace(/\r\n?/g, "\n")
    .split(/\n(?:[ \t]*\n)+/)
    .map((paragraph) => paragraph.replace(/^(?:[ \t]*\n)+/, "").trimEnd())
    .filter((paragraph) => paragraph.length > 0);
}

/** The edit script from `a` to `b` (neither shares a first or last paragraph with the other). */
function middleOps(a: string[], b: string[]): Op[] {
  if (a.length === 0 || b.length === 0) return [...a.map((): Op => REMOVED), ...b.map((): Op => ADDED)];
  const ids = new Map<string, number>();
  const intern = (paragraph: string): number => {
    let id = ids.get(paragraph);
    if (id === undefined) {
      id = ids.size;
      ids.set(paragraph, id);
    }
    return id;
  };
  const x = Int32Array.from(a, intern);
  const y = Int32Array.from(b, intern);
  const total = x.length + y.length;
  const ops = myers(x, y, Math.min(total, MAX_EDITS, Math.floor(MAX_WORK / total)));
  return ops ?? [...a.map((): Op => REMOVED), ...b.map((): Op => ADDED)];
}

/** Myers' O((N+M)D) shortest edit script, or null when it takes more than `maxEdits` edits. */
function myers(a: Int32Array, b: Int32Array, maxEdits: number): Op[] | null {
  const n = a.length;
  const m = b.length;
  const offset = n + m + 1;
  const v = new Int32Array(2 * (n + m) + 3);
  v[offset + 1] = 0;
  // trace[d]: the furthest x per diagonal k in [-d-1, d+1] before the d-th edit, at index k + d + 1.
  const trace: Int32Array[] = [];
  for (let d = 0; d <= maxEdits; d++) {
    trace.push(v.slice(offset - d - 1, offset + d + 2));
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[offset + k - 1]! < v[offset + k + 1]!) ? v[offset + k + 1]! : v[offset + k - 1]! + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x++;
        y++;
      }
      v[offset + k] = x;
      if (x >= n && y >= m) return backtrack(trace, n, m);
    }
  }
  return null;
}

function backtrack(trace: Int32Array[], n: number, m: number): Op[] {
  const ops: Op[] = [];
  let x = n;
  let y = m;
  for (let d = trace.length - 1; d >= 0; d--) {
    const row = trace[d]!;
    const at = (k: number): number => row[k + d + 1]!;
    const k = x - y;
    const prevK = k === -d || (k !== d && at(k - 1) < at(k + 1)) ? k + 1 : k - 1;
    const prevX = at(prevK);
    const prevY = prevX - prevK;
    while (x > prevX && y > prevY) {
      ops.push(SAME);
      x--;
      y--;
    }
    if (d > 0) ops.push(x === prevX ? ADDED : REMOVED);
    x = prevX;
    y = prevY;
  }
  return ops.reverse();
}

/** Runs of equal paragraphs as counts; each changed stretch as its removed text, then its added text. */
function group(ops: Op[], a: string[], b: string[]): KnowledgeTextDiffPart[] {
  const parts: KnowledgeTextDiffPart[] = [];
  let same = 0;
  let removed: string[] = [];
  let added: string[] = [];
  const flushChanged = (): void => {
    if (removed.length > 0) parts.push({ kind: "removed", text: removed.join("\n\n") });
    if (added.length > 0) parts.push({ kind: "added", text: added.join("\n\n") });
    removed = [];
    added = [];
  };
  let ia = 0;
  let ib = 0;
  for (const op of ops) {
    if (op === SAME) {
      flushChanged();
      same++;
      ia++;
      ib++;
      continue;
    }
    if (same > 0) parts.push({ kind: "same", paragraphs: same });
    same = 0;
    if (op === REMOVED) removed.push(a[ia++]!);
    else added.push(b[ib++]!);
  }
  flushChanged();
  if (same > 0) parts.push({ kind: "same", paragraphs: same });
  return parts;
}

/** The parts in order until `maxChars` of removed and added text; the part that passes it is cut cleanly, and the rest left out. */
function cut(parts: KnowledgeTextDiffPart[], maxChars: number): KnowledgeTextDiff {
  const out: KnowledgeTextDiffPart[] = [];
  let budget = maxChars;
  for (const part of parts) {
    if (part.kind === "same") {
      out.push(part);
      continue;
    }
    if (part.text.length <= budget) {
      out.push(part);
      budget -= part.text.length;
      continue;
    }
    const head = headOf(part.text, budget);
    if (head.length > 0) out.push({ kind: part.kind, text: head });
    return { parts: out, truncated: true };
  }
  return { parts: out, truncated: false };
}

/** At most `max` characters of `text`: whole paragraphs, else whole words, else whole characters. */
function headOf(text: string, max: number): string {
  if (max <= 0) return "";
  const paragraphEnd = text.lastIndexOf("\n\n", max);
  if (paragraphEnd > 0) return text.slice(0, paragraphEnd);
  const head = text.slice(0, max + 1);
  const space = Math.max(head.lastIndexOf(" "), head.lastIndexOf("\n"), head.lastIndexOf("\t"));
  if (space > 0) return head.slice(0, space).trimEnd();
  const code = text.charCodeAt(max - 1);
  return text.slice(0, code >= 0xd800 && code <= 0xdbff ? max - 1 : max);
}
