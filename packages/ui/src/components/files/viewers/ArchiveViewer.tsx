import React, { useEffect, useState } from "react";
import { File as FileIcon, Folder } from "lucide-react";
import type { FsArchiveResponse } from "@orquester/api";
import { useApi } from "../../../context/orquester-context";
import { DOWNLOAD_MAX_BYTES } from "../../../lib/file-kind";
import { BinaryCard } from "./BinaryCard";
import { ViewerMessage } from "../FileHeader";

export const ArchiveViewer: React.FC<{
  path: string;
  name: string;
  size: number;
  mime: string;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
  /** boxes: false when the archive's box has no listing tool (7z/bsdtar): no listing is asked for. */
  previewable?: boolean;
}> = ({ path, name, size, mime, fetchBytes, previewable = true }) => {
  const api = useApi();
  const [state, setState] = useState<{ data: FsArchiveResponse | null; loading: boolean; error: boolean }>({
    data: null,
    loading: true,
    error: false
  });

  useEffect(() => {
    if (!previewable) return;
    let active = true;
    const controller = new AbortController();
    setState({ data: null, loading: true, error: false });
    api
      .listArchive(path, controller.signal)
      .then((data) => active && setState({ data, loading: false, error: false }))
      .catch(() => active && !controller.signal.aborted && setState({ data: null, loading: false, error: true }));
    return () => {
      active = false;
      controller.abort();
    };
  }, [api, path, previewable]);

  if (!previewable) {
    return (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable={size <= DOWNLOAD_MAX_BYTES} title="Archive (no 7z or bsdtar in this VM)" fetchBytes={fetchBytes} />
    );
  }
  if (state.loading) return <ViewerMessage>Reading archive…</ViewerMessage>;
  if (state.error || !state.data) return <ViewerMessage tone="error">Could not read this archive.</ViewerMessage>;
  if (!state.data.supported) {
    return (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable={size <= DOWNLOAD_MAX_BYTES} title="Archive (no preview tool)" fetchBytes={fetchBytes} />
    );
  }

  return (
    <div className="h-full min-h-0 overflow-auto p-2 text-sm">
      {state.data.truncated && (
        <p className="px-2 py-1 text-[11px] text-warn-muted-500/80">
          Listing truncated to {state.data.entries.length.toLocaleString()} entries.
        </p>
      )}
      {state.data.entries.length === 0 && <p className="px-2 py-1 text-xs text-neutral-600">This archive is empty.</p>}
      <ul>
        {state.data.entries.map((entry) => (
          <li key={entry.name} className="flex min-w-0 items-center gap-2 rounded px-2 py-0.5 text-neutral-300 coarse:py-1.5">
            {entry.dir ? (
              <Folder size={13} className="shrink-0 text-neutral-500" />
            ) : (
              <FileIcon size={13} className="shrink-0 text-neutral-600" />
            )}
            <span className="min-w-0 flex-1 truncate" title={entry.name}>
              {entry.name}
            </span>
            {!entry.dir && (
              <span className="shrink-0 text-[11px] tabular-nums text-neutral-600">{entry.size.toLocaleString()} B</span>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
};
