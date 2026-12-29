import { collectWrappedTerminalLine, type TerminalBufferLineLike } from "../../lib/terminal-links";

/** The parts of xterm's IBufferLine the search reads. */
export interface SearchableLine extends TerminalBufferLineLike {
  translateToString(trimRight?: boolean): string;
}

/** One hit in buffer cells: 0-based row and column, and how many cells it covers (rows wrap at `cols`). */
export interface TerminalMatch {
  row: number;
  column: number;
  length: number;
}

/** Past this many hits the count reads "1000+": nobody steps through more. */
export const MAX_MATCHES = 1000;

/** For comparing without case, one unit per unit of `text`: "İ" is the one letter `toLowerCase` lengthens. */
const foldCase = (text: string): string => text.replace(/İ/g, "i").toLowerCase();

/**
 * Every place `query` shows in the buffer, top to bottom, ignoring case. A
 * line that wraps is searched as one, so a long path split over two rows is
 * still found. Pure over xterm's buffer, and quick on a full scrollback: only
 * lines that hold the text are mapped to cells.
 */
export function findInTerminal(
  rows: number,
  cols: number,
  getLine: (index: number) => SearchableLine | undefined,
  query: string,
  limit = MAX_MATCHES
): TerminalMatch[] {
  const needle = foldCase(query);
  const matches: TerminalMatch[] = [];
  if (!needle) return matches;
  for (let row = 0; row < rows && matches.length < limit; ) {
    let text = getLine(row)?.translateToString() ?? "";
    let next = row + 1;
    while (next < rows && getLine(next)?.isWrapped) text += getLine(next++)!.translateToString();
    if (foldCase(text).includes(needle)) {
      const line = collectWrappedTerminalLine(row + 1, getLine);
      const haystack = foldCase(line?.text ?? "");
      const cell = (index: number) => {
        const segment = line!.segments.find((part) => index >= part.startIndex && index < part.endIndex)!;
        const at = index - segment.startIndex;
        return { row: segment.bufferLineNumber - 1, column: segment.columns[at]!, width: segment.widths[at]! };
      };
      for (let at = haystack.indexOf(needle); at !== -1 && matches.length < limit; at = haystack.indexOf(needle, at + needle.length)) {
        const start = cell(at);
        const end = cell(at + needle.length - 1);
        matches.push({ row: start.row, column: start.column, length: (end.row - start.row) * cols + end.column + end.width - start.column });
      }
    }
    row = next;
  }
  return matches;
}

/**
 * The hit to step to from `at` (the selected one's start; null = none yet, so
 * the newest). `-1` goes up to older output, `1` down; both wrap round.
 */
export function stepMatch(matches: readonly TerminalMatch[], at: { row: number; column: number } | null, direction: -1 | 1): number {
  if (matches.length === 0) return -1;
  if (!at) return matches.length - 1;
  const order = (match: TerminalMatch) => match.row - at.row || match.column - at.column;
  if (direction === 1) {
    const next = matches.findIndex((match) => order(match) > 0);
    return next === -1 ? 0 : next;
  }
  for (let index = matches.length - 1; index >= 0; index -= 1) if (order(matches[index]!) < 0) return index;
  return matches.length - 1;
}
