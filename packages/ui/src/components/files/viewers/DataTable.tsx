import React, { useCallback, useEffect, useRef, useState } from "react";
import { ArrowDown, ArrowUp, Loader2 } from "lucide-react";
import { cn } from "../../../lib/cn";

const ROW_H = 30; // px, fixed row height for virtualization
const HEAD_H = 36;
/** Browsers cut an element's height (Firefox near 17.9 million px, Chrome near 33.5 million). */
const MAX_BODY_H = 16_000_000;
const OVERSCAN = 20; // extra rows rendered above/below the viewport
const GUTTER_W = 56; // px, sticky row-number gutter

export interface TableColumn {
  name: string;
  /** Shown after the name, muted. */
  type?: string;
  /** Right-aligned. */
  numeric?: boolean;
}

export type TableSort = { index: number; desc: boolean } | null;

/**
 * A read-only table of any length: only the rows on screen exist, the header
 * and the row numbers stay in view, a click on a column's name sorts by it
 * (ascending, descending, back to the file's order). `rowAt` answers undefined
 * for a row still being read.
 */
export const DataTable: React.FC<{
  columns: readonly TableColumn[];
  rowCount: number;
  rowAt: (index: number) => readonly unknown[] | undefined;
  /** Rows used to size the columns, once per table. */
  sample: readonly (readonly unknown[])[];
  sort: TableSort;
  sortLoading?: boolean;
  onSort: (sort: TableSort) => void;
  /** The rows on screen (and a margin around them), for a caller that reads them in pieces. */
  onVisible?: (first: number, last: number) => void;
  /** Quiet facts under the table ("24 KB"), after its size. */
  footer?: React.ReactNode;
}> = ({ columns, rowCount, rowAt, sample, sort, sortLoading = false, onSort, onVisible, footer }) => {
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [range, setRange] = useState({ top: 0, height: 0 });
  const [widths] = useState(() => columnWidths(columns, sample));

  const measure = useCallback(() => {
    const el = scrollRef.current;
    if (el) setRange({ top: el.scrollTop, height: el.clientHeight });
  }, []);
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return undefined;
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);

  // A table taller than the cap scrolls faster than its scrollbar: `shift` is how far the rows are
  // ahead of the scroll position, 0 at the top and the height left out at the bottom.
  const bodyH = Math.min(rowCount * ROW_H, MAX_BODY_H);
  const scrollable = Math.max(1, HEAD_H + bodyH - range.height);
  const shift = (rowCount * ROW_H - bodyH) * Math.min(1, range.top / scrollable);
  const top = range.top + shift;
  const first = Math.max(0, Math.floor(top / ROW_H) - OVERSCAN);
  const last = Math.min(rowCount - 1, Math.ceil((top + range.height) / ROW_H) + OVERSCAN);
  useEffect(() => {
    if (rowCount > 0) onVisible?.(first, last);
  }, [first, last, rowCount, onVisible]);

  const totalW = GUTTER_W + widths.reduce((a, b) => a + b, 0);
  const cycle = (index: number) => {
    scrollRef.current?.scrollTo({ top: 0 });
    onSort(sort?.index !== index ? { index, desc: false } : sort.desc ? null : { index, desc: true });
  };

  const visible: React.ReactNode[] = [];
  for (let r = first; r <= last; r++) {
    const row = rowAt(r);
    visible.push(
      <div
        key={r}
        className="group/row absolute left-0 flex min-w-full border-b border-neutral-800/60 can-hover:hover:bg-neutral-900"
        style={{ top: r * ROW_H - shift, height: ROW_H, width: totalW }}
      >
        <div
          className="sticky left-0 z-[1] flex shrink-0 items-center justify-end bg-neutral-950 pr-3 text-micro text-neutral-500 can-hover:group-hover/row:bg-neutral-900"
          style={{ width: GUTTER_W }}
        >
          {(r + 1).toLocaleString()}
        </div>
        {columns.map((column, i) => (
          <div
            key={i}
            className={cn("flex shrink-0 items-center overflow-hidden px-3", column.numeric && "justify-end")}
            style={{ width: widths[i] }}
          >
            {row === undefined ? (
              <span className="h-2.5 w-2/3 animate-pulse rounded bg-neutral-800/60 motion-reduce:animate-none" />
            ) : (
              <Cell value={row[i]} />
            )}
          </div>
        ))}
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div ref={scrollRef} onScroll={measure} className="min-h-0 flex-1 overflow-auto text-xs tabular-nums">
        <div style={{ width: totalW, minWidth: "100%" }}>
          <div className="sticky top-0 z-10 flex border-b border-neutral-800 bg-neutral-950" style={{ height: HEAD_H }}>
            <div className="sticky left-0 z-10 shrink-0 bg-neutral-950" style={{ width: GUTTER_W }} />
            {columns.map((column, i) => {
              const active = sort?.index === i;
              return (
                <button
                  key={i}
                  type="button"
                  title={`Sort by ${column.name}`}
                  onClick={() => cycle(i)}
                  className={cn(
                    "group/head flex shrink-0 items-center gap-1.5 overflow-hidden px-3 text-left transition-colors can-hover:hover:bg-neutral-900",
                    "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
                    column.numeric && "justify-end"
                  )}
                  style={{ width: widths[i] }}
                >
                  <span className={cn("truncate font-medium", active ? "text-neutral-50" : "text-neutral-300")}>{column.name}</span>
                  {column.type && !active && <span className="truncate text-micro text-neutral-500">{column.type.toLowerCase()}</span>}
                  {active &&
                    (sortLoading ? (
                      <Loader2 size={12} className="shrink-0 animate-spin text-neutral-400 motion-reduce:animate-none" aria-label="Sorting" />
                    ) : sort.desc ? (
                      <ArrowDown size={12} className="shrink-0 text-accent" aria-label="Sorted, largest first" />
                    ) : (
                      <ArrowUp size={12} className="shrink-0 text-accent" aria-label="Sorted, smallest first" />
                    ))}
                </button>
              );
            })}
          </div>
          {rowCount === 0 ? (
            <p className="p-4 text-ui text-neutral-400">This table has columns but no rows.</p>
          ) : (
            <div className="relative" style={{ height: bodyH }}>
              {visible}
            </div>
          )}
        </div>
      </div>
      <div className="flex h-8 shrink-0 items-center gap-3 overflow-hidden whitespace-nowrap border-t border-neutral-800/80 px-4 text-micro tabular-nums text-neutral-400">
        <span>
          {rowCount.toLocaleString()} {rowCount === 1 ? "row" : "rows"}
        </span>
        <span>
          {columns.length} {columns.length === 1 ? "column" : "columns"}
        </span>
        {footer}
      </div>
    </div>
  );
};

const Cell: React.FC<{ value: unknown }> = ({ value }) => {
  if (value === null) return <span className="text-neutral-500">null</span>;
  const text = value === undefined ? "" : String(value);
  return (
    <span className="truncate whitespace-pre text-neutral-200" title={text.length > 24 ? text : undefined}>
      {text}
    </span>
  );
};

/** Column widths from the first rows' content: computed once per file. */
function columnWidths(columns: readonly TableColumn[], sample: readonly (readonly unknown[])[]): number[] {
  return columns.map((column, i) => {
    let chars = column.name.length + (column.type ? column.type.length + 1 : 0) + 2;
    for (const row of sample.slice(0, 50)) chars = Math.max(chars, row[i] === null ? 4 : String(row[i] ?? "").length);
    return Math.min(360, Math.max(88, Math.round(chars * 6.8 + 28)));
  });
}
