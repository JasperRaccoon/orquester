import React, { useMemo, useState } from "react";
import { CircleSlash } from "lucide-react";
import { cn } from "../../lib/cn";
import { highlightCode, type HighlightedLine } from "../agent-chat/timeline/markdown/highlight-core";
import { useLanguageParser } from "../agent-chat/timeline/markdown/languages";
import { inkOf } from "../files/code-ink";
import { Button, Skeleton } from "../ui";
import { hunkRange, parseUnifiedDiff, type DiffHunk, type DiffRow } from "./git-diff";
import { hunkChangedWords, type WordRange } from "./word-diff";

/** Rows drawn before the rest waits for a click: a huge file must not stall the pane. */
const FIRST_ROWS = 2_000;

/**
 * One file's unified diff: line numbers, the code in the editor's own colours,
 * soft bands on what was added and removed, and the words that changed marked
 * inside them. `path` names the language.
 */
export const DiffView: React.FC<{
  diff: string;
  path?: string;
  binary?: boolean;
  loading?: boolean;
  /** The diff goes on past what was read of it. */
  cut?: boolean;
  /** It could not be read. */
  failed?: boolean;
  emptyLabel?: string;
}> = ({ diff, path, binary, loading, cut, failed, emptyLabel }) => {
  const parsed = useMemo(() => parseUnifiedDiff(diff), [diff]);
  // The diff the reader asked to see whole.
  const [whole, setWhole] = useState<string | null>(null);
  const total = useMemo(() => parsed.hunks.reduce((sum, hunk) => sum + hunk.rows.length, 0), [parsed]);
  const hunks = useMemo(
    () => (total > FIRST_ROWS && whole !== diff ? firstRows(parsed.hunks, FIRST_ROWS) : parsed.hunks),
    [parsed, total, whole, diff]
  );

  if (loading) {
    return <DiffSkeleton />;
  }
  if (failed) {
    return <DiffNote title="Could not read this diff" />;
  }
  if (binary || parsed.binary) {
    return <DiffNote title="Binary file not shown" detail="Its bytes changed, and there are no lines to compare." />;
  }
  if (parsed.hunks.length === 0) {
    return <DiffNote title={cut ? "This diff is too long to show" : (emptyLabel ?? "No changes")} />;
  }

  return (
    // Keyed by file, so another one starts at its top.
    <div key={path} className={cn(DIFF_TEXT, "min-h-0 flex-1 overflow-auto pb-8")}>
      <DiffHunks hunks={hunks} path={path} />
      {hunks !== parsed.hunks && (
        <div className="flex justify-center p-4 font-sans">
          <Button size="sm" variant="secondary" onClick={() => setWhole(diff)}>
            Show all {total.toLocaleString()} lines
          </Button>
        </div>
      )}
      {cut && <p className="p-4 text-center font-sans text-neutral-400">The rest of this diff is too long to show.</p>}
    </div>
  );
};

/** The type a diff is set in, shared with the multi-file view. */
export const DIFF_TEXT = "font-mono text-xs leading-5";

/** The first `limit` rows, cutting inside a hunk if need be. */
function firstRows(hunks: readonly DiffHunk[], limit: number): DiffHunk[] {
  const kept: DiffHunk[] = [];
  let left = limit;
  for (const hunk of hunks) {
    if (left <= 0) break;
    kept.push(hunk.rows.length <= left ? hunk : { ...hunk, rows: hunk.rows.slice(0, left) });
    left -= hunk.rows.length;
  }
  return kept;
}

/** One file's hunks as numbered rows, shared with the multi-file `DiffFilesView`. */
export const DiffHunks: React.FC<{ hunks: readonly DiffHunk[]; path?: string }> = ({ hunks, path }) => {
  const parser = useLanguageParser(path === undefined ? undefined : languageOf(path));
  return (
    <>
      {hunks.map((hunk, index) => (
        <Hunk key={index} hunk={hunk} parser={parser} />
      ))}
    </>
  );
};

/** The extension, or the whole name of a file that has none (Dockerfile). */
function languageOf(path: string): string {
  const name = path.slice(path.lastIndexOf("/") + 1);
  return name.slice(name.lastIndexOf(".") + 1);
}

const Hunk: React.FC<{ hunk: DiffHunk; parser: ReturnType<typeof useLanguageParser> }> = ({ hunk, parser }) => {
  const words = useMemo(() => hunkChangedWords(hunk.rows), [hunk]);
  // Each side is read as the text it was, so a removed line never confuses the colours of an added one.
  const inks = useMemo(() => {
    if (parser === null) return null;
    const lines = new Map<number, HighlightedLine>();
    for (const side of ["del", "add"] as const) {
      const at: number[] = [];
      hunk.rows.forEach((row, index) => {
        if (row.type === side || row.type === "context") at.push(index);
      });
      if (at.length === 0) continue;
      const colored = highlightCode(at.map((index) => hunk.rows[index]!.text).join("\n"), parser);
      at.forEach((index, line) => {
        if (colored[line]) lines.set(index, colored[line]!);
      });
    }
    return lines;
  }, [hunk, parser]);
  // A file all new or all gone has one side: one column of numbers, and the code gets the other's room.
  const oneSided = hunkRange(hunk.header)?.whole ?? false;
  return (
    <>
      {hunk.rows.map((row, index) =>
        row.type === "hunk" ? (
          <HunkHeader key={index} header={hunk.header} />
        ) : (
          <DiffLine key={index} row={row} oneSided={oneSided} ink={inks?.get(index)} words={words.get(index)} />
        )
      )}
    </>
  );
};

/** Two of these side by side; narrower on a phone, where every pixel of the code column counts (four digits still fit). */
const LINE_NO = "w-8 text-right tabular-nums sm:w-10";

/** Where the change is, in words; git's own header is the tooltip. A file that is all new or all gone needs none. */
const HunkHeader: React.FC<{ header: string }> = ({ header }) => {
  const range = hunkRange(header);
  if (range && range.whole) return <div aria-hidden className="h-1.5" />;
  return (
    <div
      title={header}
      className="mt-3 flex h-7 min-w-0 items-center gap-2 bg-neutral-900/70 pl-[4.75rem] pr-3 text-micro text-neutral-400 first:mt-0 sm:pl-[6.25rem]"
    >
      {range ? (
        <>
          <span className="shrink-0 font-sans tabular-nums">
            {range.start === range.end ? `Line ${range.start}` : `Lines ${range.start}–${range.end}`}
          </span>
          {range.context && <span className="min-w-0 truncate text-neutral-500">{range.context}</span>}
        </>
      ) : (
        <span className="min-w-0 truncate">{header}</span>
      )}
    </div>
  );
};

const DiffLine: React.FC<{ row: DiffRow; oneSided: boolean; ink?: HighlightedLine; words?: WordRange[] }> = React.memo(({ row, oneSided, ink, words }) => {
  const added = row.type === "add";
  const removed = row.type === "del";
  return (
    <div
      className={cn(
        "flex",
        // Per-mode tints (globals.css).
        added && "bg-[color:var(--diff-add-bg)]",
        removed && "bg-[color:var(--diff-del-bg)]"
      )}
    >
      <span
        className={cn(
          "flex shrink-0 select-none text-micro leading-5",
          added
            ? "text-[color:var(--diff-add-fg)] opacity-70"
            : removed
              ? "text-[color:var(--diff-del-fg)] opacity-70"
              : "text-neutral-500"
        )}
      >
        {!oneSided && <span className={LINE_NO}>{row.oldNo ?? ""}</span>}
        <span className={LINE_NO}>{row.newNo ?? (oneSided ? row.oldNo : "")}</span>
      </span>
      <span
        className={cn(
          "w-5 shrink-0 select-none text-center",
          added && "text-[color:var(--git-added)]",
          removed && "text-[color:var(--git-deleted)]"
        )}
      >
        {added ? "+" : removed ? "−" : ""}
      </span>
      <span className={cn("min-w-0 whitespace-pre-wrap pr-3 [overflow-wrap:anywhere]", added || removed ? "text-neutral-100" : "text-neutral-300")}>
        <LineText tokens={ink ?? [{ text: row.text, cls: null }]} words={words} removed={removed} />
        {row.noNewline ? (
          <span
            role="img"
            aria-label="No newline at end of file"
            title="No newline at end of file"
            className="ml-1 inline-flex select-none align-[-1px] text-neutral-500"
          >
            <CircleSlash size={11} aria-hidden />
          </span>
        ) : null}
      </span>
    </div>
  );
});
DiffLine.displayName = "DiffLine";

/** A line's coloured runs, with the changed words on a stronger tint of the line's own band. */
const LineText: React.FC<{ tokens: HighlightedLine; words?: WordRange[]; removed: boolean }> = ({
  tokens,
  words,
  removed
}) => {
  const plain = (from: number, to: number, key: React.Key) => {
    const parts: React.ReactNode[] = [];
    let at = 0;
    tokens.forEach((token, index) => {
      const text = token.text.slice(Math.max(0, from - at), Math.max(0, to - at));
      at += token.text.length;
      if (!text) return;
      parts.push(
        token.cls ? (
          <span key={index} style={{ color: inkOf(tokens, index) }}>
            {text}
          </span>
        ) : (
          text
        )
      );
    });
    return <React.Fragment key={key}>{parts}</React.Fragment>;
  };
  if (!words) return plain(0, Infinity, "line");
  const tint = `color-mix(in srgb, var(${removed ? "--git-deleted" : "--git-added"}) 30%, transparent)`;
  const parts: React.ReactNode[] = [];
  let at = 0;
  words.forEach(([from, to]) => {
    if (from > at) parts.push(plain(at, from, `p${at}`));
    parts.push(
      <span key={`w${from}`} className="rounded-[3px] py-px" style={{ backgroundColor: tint }}>
        {plain(from, to, "word")}
      </span>
    );
    at = to;
  });
  parts.push(plain(at, Infinity, "rest"));
  return <>{parts}</>;
};

/** What a diff pane says when there are no lines to show. */
export const DiffNote: React.FC<{ title: string; detail?: string }> = ({ title, detail }) => (
  <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-1 px-6 py-6 text-center">
    <p className="text-ui text-neutral-300">{title}</p>
    {detail && <p className="max-w-xs text-pretty text-xs text-neutral-400">{detail}</p>}
  </div>
);

const LINES = ["w-2/5", "w-3/5", "w-1/2", "w-1/3", "w-1/2", "w-2/3", "w-1/4", "w-2/5"];

/** Lines on their way. Held back a moment, so a quick read never flickers grey. */
export const DiffSkeleton: React.FC = () => (
  <div
    role="status"
    aria-label="Loading diff"
    className="flex min-h-0 flex-1 animate-fade-in flex-col gap-2.5 overflow-hidden py-4 pl-[4.75rem] pr-4 opacity-0 [animation-delay:200ms] [animation-fill-mode:forwards] sm:pl-[6.25rem]"
  >
    {LINES.map((width, index) => (
      <Skeleton key={index} className={cn("h-2.5", width)} />
    ))}
  </div>
);
