import React, { useCallback, useEffect, useRef, useState } from "react";
import type { FsParquetResponse } from "@orquester/api";
import { useApi } from "../../../context/orquester-context";
import { DOWNLOAD_MAX_BYTES } from "../../../lib/file-kind";
import { BinaryCard } from "./BinaryCard";
import { DataTable, type TableSort } from "./DataTable";
import { formatBytes } from "../../system/system-format";
import { ViewerMessage } from "../FileHeader";

const CHUNK = 200; // rows per fetch — matches the server's default window

const NUMERIC = /^(U?(TINY|SMALL|BIG|HUGE)?INT|DOUBLE|FLOAT|DECIMAL)/;

type ParquetSort = { column: string; desc: boolean } | null;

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

  // Fetch any missing chunks covering the rows on screen.
  const onVisible = useCallback(
    (first: number, last: number) => {
      for (let c = Math.floor(first / CHUNK); c <= Math.floor(last / CHUNK); c++) {
        if (!chunks.has(c)) loadChunk(c);
      }
    },
    [chunks, loadChunk]
  );

  if (failed) return <ViewerMessage tone="error">Could not read this Parquet file.</ViewerMessage>;
  if (!meta) return <ViewerMessage>Reading Parquet file…</ViewerMessage>;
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
            title="No preview for this Parquet file"
            fetchBytes={fetchBytes}
          />
        </div>
        {meta.reason && <p className="px-4 pb-4 text-center text-xs text-neutral-400">{meta.reason}</p>}
      </div>
    );
  }

  const columns = meta.columns;
  const tableSort: TableSort = sort && { index: columns.findIndex((c) => c.name === sort.column), desc: sort.desc };
  return (
    <DataTable
      key={path}
      columns={columns.map((c) => ({ name: c.name, type: c.type, numeric: NUMERIC.test(c.type) }))}
      rowCount={meta.rowCount}
      rowAt={(index) => chunks.get(Math.floor(index / CHUNK))?.[index % CHUNK]}
      sample={meta.rows}
      sort={tableSort}
      sortLoading={sortLoading}
      onSort={(next) => setSort(next && { column: columns[next.index]!.name, desc: next.desc })}
      onVisible={onVisible}
      footer={<span>{formatBytes(size)}</span>}
    />
  );
};
