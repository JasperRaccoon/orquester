import React, { useCallback, useEffect, useRef, useState } from "react";
import { ArrowDown, ArrowUp, Loader2 } from "lucide-react";
import type { FsParquetResponse } from "@orquester/api";
import { useApi } from "../../../context/orquester-context";
import { DOWNLOAD_MAX_BYTES } from "../../../lib/file-kind";
import { BinaryCard } from "./BinaryCard";
import { ViewerMessage } from "../FileHeader";

const CHUNK = 200; // rows per fetch — matches the server's default window
const ROW_H = 28; // px, fixed row height for virtualization
const OVERSCAN = 20; // extra rows rendered above/below the viewport
const GUTTER_W = 56; // px, sticky row-number gutter

const NUMERIC = /^(INT|DOUBLE|FLOAT|DECIMAL)/;

const fmtSize = (n: number) =>
  n < 1024 * 1024 ? `${Math.max(1, Math.round(n / 1024))} KB` : `${(n / (1024 * 1024)).toFixed(1)} MB`;

export type ParquetSort = { column: string; desc: boolean } | null;

export const ParquetViewer: React.FC<{
  path: string;
  name: string;
  size: number;
  mime: string;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
}> = ({ path, name, size, mime, fetchBytes }) => {
  const api = useApi();
  const [meta, setMeta] = useState<FsParquetResponse | null>(null);
  const [failed, setFailed] = useState(false);
  const [sort, setSort] = useState<ParquetSort>(null);
  const [sortLoading, setSortLoading] = useState(false);
  const [chunks, setChunks] = useState<ReadonlyMap<number, unknown[][]>>(new Map());
  const [widths, setWidths] = useState<number[] | null>(null);
  const [range, setRange] = useState({ top: 0, height: 0 });
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const prevPathRef = useRef<string | null>(null);
  // Mirrors `meta` for the async catch handler: null means nothing is shown yet
  // (initial load / just switched files), so a failed fetch is a hard failure
  // rather than a revertable sort request.
  const metaRef = useRef<FsParquetResponse | null>(null);
  // Generation guard: bumped on every path/sort change so stale responses are dropped.
  const genRef = useRef(0);
  const inflightRef = useRef<Set<number>>(new Set());
  // Aborts the current generation's scroll-driven chunk fetches on path/sort change.
  const chunkAbortRef = useRef<AbortController | null>(null);

  // First window (and re-fetch on sort change). On a sort change the previous
  // rows stay mounted until the new first window lands — no layout flash.
  useEffect(() => {
    const gen = ++genRef.current;
    inflightRef.current = new Set();
    const pathChanged = prevPathRef.current !== path;
    prevPathRef.current = path;
    if (pathChanged) {
      setMeta(null);
      metaRef.current = null;
      setFailed(false);
      setChunks(new Map());
      setWidths(null);
      setSortLoading(false);
      if (sort !== null) {
        setSort(null); // effect re-runs with sort cleared
        return;
      }
    } else {
      setSortLoading(true);
    }
    const controller = new AbortController();
    const chunkController = new AbortController();
    chunkAbortRef.current = chunkController;
    api
      .readParquet(path, { offset: 0, limit: CHUNK, orderBy: sort?.column, desc: sort?.desc }, controller.signal)
      .then((data) => {
        if (gen !== genRef.current) return;
        setMeta(data);
        metaRef.current = data;
        setSortLoading(false);
        // Wholesale-replace discards any chunk that raced in ahead of this first
        // window — reset the in-flight set with it so those chunks can refetch.
        inflightRef.current = new Set();
        setChunks(new Map([[0, data.rows]]));
        setWidths((w) => w ?? estimateWidths(data));
        scrollRef.current?.scrollTo({ top: 0 });
      })
      .catch(() => {
        if (gen !== genRef.current || controller.signal.aborted) return;
        // Decide on what is actually on screen, not the stale `pathChanged`
        // closure (which is false on the sort-cleared re-run that fetches a
        // freshly opened file). Nothing shown yet -> hard failure; otherwise a
        // sort request was rejected (e.g. too many rows) -> revert to unsorted.
        if (metaRef.current === null) setFailed(true);
        else {
          setSortLoading(false);
          setSort(null);
        }
      });
    return () => {
      controller.abort();
      chunkController.abort();
    };
  }, [api, path, sort]);

  const loadChunk = useCallback(
    (index: number) => {
      if (inflightRef.current.has(index)) return;
      inflightRef.current.add(index);
      const gen = genRef.current;
      api
        .readParquet(
          path,
          { offset: index * CHUNK, limit: CHUNK, orderBy: sort?.column, desc: sort?.desc },
          chunkAbortRef.current?.signal
        )
        .then((data) => {
          if (gen !== genRef.current) return;
          inflightRef.current.delete(index);
          setChunks((prev) => new Map(prev).set(index, data.rows));
        })
        .catch(() => {
          if (gen === genRef.current) inflightRef.current.delete(index); // allow retry on next scroll
        });
    },
    [api, path, sort]
  );

  // Track viewport scroll + size for virtualization.
  const measure = useCallback(() => {
    const el = scrollRef.current;
    if (el) setRange({ top: el.scrollTop, height: el.clientHeight });
  }, []);
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || !meta?.supported) return;
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [meta?.supported, measure]);

  const rowCount = meta?.supported ? meta.rowCount : 0;
  const first = Math.max(0, Math.floor(range.top / ROW_H) - OVERSCAN);
  const last = Math.min(rowCount - 1, Math.ceil((range.top + range.height) / ROW_H) + OVERSCAN);

  // Fetch any missing chunks covering the visible range.
  useEffect(() => {
    if (!meta?.supported || rowCount === 0) return;
    for (let c = Math.floor(first / CHUNK); c <= Math.floor(last / CHUNK); c++) {
      if (!chunks.has(c)) loadChunk(c);
    }
  }, [meta, rowCount, first, last, chunks, loadChunk]);

  if (failed) return <ViewerMessage tone="error">Could not read this parquet file.</ViewerMessage>;
  if (!meta) return <ViewerMessage>Reading parquet…</ViewerMessage>;
  if (!meta.supported) {
    return (
      <div className="flex h-full min-h-0 flex-col">
        <div className="min-h-0 flex-1">
          <BinaryCard
            path={path}
            name={name}
            size={size}
            mime={mime}
            downloadable={size <= DOWNLOAD_MAX_BYTES}
            title="Parquet (no preview)"
            fetchBytes={fetchBytes}
          />
        </div>
        {meta.reason && <p className="px-3 pb-3 text-center text-[11px] text-neutral-600">{meta.reason}</p>}
      </div>
    );
  }

  const cols = meta.columns;
  const w = widths ?? cols.map(() => 120);
  const totalW = GUTTER_W + w.reduce((a, b) => a + b, 0);

  const visible: React.ReactNode[] = [];
  for (let r = first; r <= last; r++) {
    const row = chunks.get(Math.floor(r / CHUNK))?.[r % CHUNK];
    visible.push(
      <div
        key={r}
        className={`absolute flex ${r % 2 === 1 ? "bg-neutral-900/40" : ""}`}
        style={{ top: r * ROW_H, height: ROW_H, width: totalW }}
      >
        <div
          className="sticky left-0 z-[1] flex shrink-0 items-center justify-end border-r border-neutral-800 bg-neutral-950 px-2 text-[10px] text-neutral-600"
          style={{ width: GUTTER_W }}
        >
          {(r + 1).toLocaleString()}
        </div>
        {cols.map((col, i) => (
          <div
            key={col.name}
            className={`flex shrink-0 items-center overflow-hidden border-r border-neutral-800/40 px-2 ${
              NUMERIC.test(col.type) ? "justify-end" : ""
            }`}
            style={{ width: w[i] }}
          >
            {row === undefined ? (
              <span className="h-3 w-2/3 animate-pulse rounded bg-neutral-800/60" />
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
      <div className="flex h-7 shrink-0 items-center gap-2 overflow-hidden whitespace-nowrap border-b border-neutral-800 px-3 text-[11px] tabular-nums text-neutral-500">
        <span className="truncate">
          {meta.rowCount.toLocaleString()} rows × {cols.length} cols
        </span>
        <span aria-hidden>·</span>
        <span className="shrink-0">{fmtSize(size)}</span>
      </div>
      <div ref={scrollRef} onScroll={measure} className="min-h-0 flex-1 overflow-auto font-mono text-xs">
        <div style={{ width: totalW, minWidth: "100%" }}>
          <div className="sticky top-0 z-10 flex border-b border-neutral-800 bg-neutral-900" style={{ height: ROW_H }}>
            <div
              className="sticky left-0 z-10 shrink-0 border-r border-neutral-800 bg-neutral-900"
              style={{ width: GUTTER_W }}
            />
            {cols.map((col, i) => (
              <HeaderCell
                key={col.name}
                name={col.name}
                type={col.type}
                width={w[i]}
                sort={sort}
                sortLoading={sortLoading}
                onSort={setSort}
              />
            ))}
          </div>
          {rowCount === 0 ? (
            <p className="p-3 text-xs text-neutral-600">No rows.</p>
          ) : (
            <div className="relative" style={{ height: rowCount * ROW_H }}>
              {visible}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

/** Column header: click cycles none -> asc -> desc -> none (server-side sort). */
const HeaderCell: React.FC<{
  name: string;
  type: string;
  width: number;
  sort: ParquetSort;
  sortLoading: boolean;
  onSort: (update: (prev: ParquetSort) => ParquetSort) => void;
}> = ({ name, type, width, sort, sortLoading, onSort }) => {
  const active = sort?.column === name;
  return (
    <button
      type="button"
      title={`Sort by ${name}`}
      onClick={() =>
        onSort((prev) => (prev?.column !== name ? { column: name, desc: false } : prev.desc ? null : { column: name, desc: true }))
      }
      className="flex shrink-0 items-center gap-1 overflow-hidden border-r border-neutral-800/60 px-2 text-left transition-colors hover:bg-neutral-800 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
      style={{ width }}
    >
      <span className="truncate font-semibold text-neutral-300">{name}</span>
      <span className="truncate text-[10px] text-neutral-600">{type}</span>
      {active &&
        (sortLoading ? (
          <Loader2 size={10} className="shrink-0 animate-spin text-neutral-400" />
        ) : sort.desc ? (
          <ArrowDown size={10} className="shrink-0 text-neutral-400" />
        ) : (
          <ArrowUp size={10} className="shrink-0 text-neutral-400" />
        ))}
    </button>
  );
};

const Cell: React.FC<{ value: unknown }> = ({ value }) => {
  if (value === null) return <span className="italic text-neutral-700">null</span>;
  if (typeof value === "boolean") return <span className="text-neutral-400">{String(value)}</span>;
  return <span className="truncate whitespace-pre text-neutral-300">{String(value)}</span>;
};

/** Column widths from the first window's content — computed once per file. */
function estimateWidths(data: FsParquetResponse): number[] {
  return data.columns.map((col, i) => {
    let chars = col.name.length + col.type.length + 3;
    for (const row of data.rows.slice(0, 50)) {
      const v = row[i];
      const len = v === null || v === undefined ? 4 : String(v).length;
      if (len > chars) chars = len;
    }
    return Math.min(340, Math.max(88, Math.round(chars * 7.2 + 18)));
  });
}
