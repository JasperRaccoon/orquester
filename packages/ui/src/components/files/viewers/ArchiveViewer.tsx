import React, { useEffect, useState } from "react";
import { Folder } from "lucide-react";
import type { FsArchiveResponse } from "@orquester/api";
import { useApi } from "../../../context/orquester-context";
import { DOWNLOAD_MAX_BYTES } from "../../../lib/file-kind";
import { BinaryCard } from "./BinaryCard";
import { ViewerMessage } from "../FileHeader";
import { FileTypeIcon } from "../../../icons/files";
import { formatBytes } from "../../system/system-format";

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
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable={size <= DOWNLOAD_MAX_BYTES} title="Archive, not listed: this VM has no 7z or bsdtar" fetchBytes={fetchBytes} />
    );
  }
  if (state.loading) return <ViewerMessage>Reading archive…</ViewerMessage>;
  if (state.error || !state.data) return <ViewerMessage tone="error">Could not read this archive. It may be damaged or protected by a password.</ViewerMessage>;
  if (!state.data.supported) {
    return (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable={size <= DOWNLOAD_MAX_BYTES} title="Archive, not listed: the server has no tool for it" fetchBytes={fetchBytes} />
    );
  }

  const { entries, truncated } = state.data;
  const files = entries.filter((entry) => !entry.dir);
  const bytes = files.reduce((sum, entry) => sum + entry.size, 0);
  return (
    <div className="flex h-full min-h-0 flex-col">
      {entries.length === 0 ? (
        <p className="flex-1 p-5 text-ui text-neutral-400">This archive is empty.</p>
      ) : (
        <ul className="min-h-0 flex-1 overflow-auto p-2 text-ui">
          {entries.map((entry) => {
            const path = entry.name.replace(/\/$/, "");
            const cut = path.lastIndexOf("/") + 1;
            return (
              <li key={entry.name} title={entry.name} className="flex h-7 min-w-0 items-center gap-2 rounded-md px-2 can-hover:hover:bg-neutral-900 coarse:h-10">
                {entry.dir ? (
                  <Folder size={15} strokeWidth={1.75} className="shrink-0 text-neutral-500" aria-hidden />
                ) : (
                  <FileTypeIcon name={path} size={15} className="shrink-0" />
                )}
                <span className="flex min-w-0 flex-1 items-baseline">
                  <span className="min-w-0 shrink truncate text-neutral-500">{path.slice(0, cut)}</span>
                  <span className="min-w-0 max-w-full shrink-0 truncate text-neutral-200">{path.slice(cut)}</span>
                </span>
                {!entry.dir && <span className="shrink-0 text-xs tabular-nums text-neutral-500">{formatBytes(entry.size)}</span>}
              </li>
            );
          })}
        </ul>
      )}
      <p className="flex h-8 shrink-0 items-center gap-3 border-t border-neutral-800/80 px-4 text-micro tabular-nums text-neutral-400">
        <span>
          {files.length.toLocaleString()} {files.length === 1 ? "file" : "files"}
        </span>
        <span>{formatBytes(bytes)} unpacked</span>
        {truncated && <span className="truncate">Only the first {entries.length.toLocaleString()} entries are listed</span>}
      </p>
    </div>
  );
};
