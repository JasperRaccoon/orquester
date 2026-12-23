import React, { useMemo } from "react";
import { CircleSlash } from "lucide-react";
import { cn } from "../../lib/cn";
import { parseUnifiedDiff, type DiffHunk, type DiffRow } from "./git-diff";

/**
 * Renders a unified diff in the GitHub-Desktop style: a scrollable monospace
 * area with two right-aligned line-number gutters (old, new) and +/- coloring.
 * The PTY-free counterpart to the file Editor — purely presentational.
 */
export const DiffView: React.FC<{
  diff: string;
  binary?: boolean;
  loading?: boolean;
  emptyLabel?: string;
}> = ({ diff, binary, loading, emptyLabel }) => {
  const parsed = useMemo(() => parseUnifiedDiff(diff), [diff]);
  const isBinary = binary || parsed.binary;

  if (loading) {
    return <Centered>Loading diff…</Centered>;
  }
  if (isBinary) {
    return <Centered>Binary file not shown</Centered>;
  }
  if (parsed.hunks.length === 0) {
    return <Centered>{emptyLabel ?? "No changes"}</Centered>;
  }

  return (
    <div className="min-h-0 flex-1 overflow-auto bg-neutral-950 font-mono text-xs leading-5">
      <DiffHunks hunks={parsed.hunks} />
    </div>
  );
};

/** One file's hunks as gutter-numbered rows — shared with the multi-file `DiffFilesView`. */
export const DiffHunks: React.FC<{ hunks: readonly DiffHunk[] }> = ({ hunks }) => (
  <>
    {hunks.map((hunk, hunkIndex) =>
      hunk.rows.map((row, rowIndex) => <DiffLine key={`${hunkIndex}:${rowIndex}`} row={row} />)
    )}
  </>
);

/**
 * Line-number gutters: two of {@link LINE_NO} side by side, and the hunk
 * header's spacer of the same total width. Narrower on a phone, where every
 * pixel of the code column counts (four digits still fit).
 */
const LINE_NO = "w-9 px-0.5 text-right tabular-nums sm:w-10 sm:px-1";
const GUTTER_W = "w-[4.5rem] sm:w-20";

const DiffLine: React.FC<{ row: DiffRow }> = ({ row }) => {
  if (row.type === "hunk") {
    return (
      <div className="flex bg-neutral-900 text-neutral-500">
        <span className={cn(GUTTER_W, "shrink-0 select-none border-r border-neutral-800")} />
        <span className="min-w-0 whitespace-pre-wrap px-2 [overflow-wrap:anywhere]">{row.text}</span>
      </div>
    );
  }

  return (
    <div
      className={cn(
        "flex",
        // Per-mode tints (globals.css): the dark values are the exact colours
        // this view had before it was themed; the light ones keep the bands
        // legible on a near-white surface.
        row.type === "add" && "bg-[color:var(--diff-add-bg)] text-[color:var(--diff-add-fg)]",
        row.type === "del" && "bg-[color:var(--diff-del-bg)] text-[color:var(--diff-del-fg)]",
        row.type === "context" && "text-neutral-300"
      )}
    >
      <span className="flex shrink-0 select-none border-r border-neutral-800 text-neutral-600">
        <span className={LINE_NO}>{row.oldNo ?? ""}</span>
        <span className={LINE_NO}>{row.newNo ?? ""}</span>
      </span>
      <span className="w-4 shrink-0 select-none text-center">
        {row.type === "add" ? "+" : row.type === "del" ? "-" : ""}
      </span>
      <span className="min-w-0 whitespace-pre-wrap pr-2 [overflow-wrap:anywhere]">
        {row.text}
        {row.noNewline ? (
          <span
            role="img"
            aria-label="No newline at end of file"
            title="No newline at end of file"
            className="ml-1 inline-flex select-none align-[-1px] text-neutral-600"
          >
            <CircleSlash size={11} aria-hidden />
          </span>
        ) : null}
      </span>
    </div>
  );
};

const Centered: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <div className="flex flex-1 items-center justify-center px-4 py-6 text-center text-sm text-neutral-600">{children}</div>
);
