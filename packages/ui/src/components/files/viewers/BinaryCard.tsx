import React, { useState } from "react";
import { Download } from "lucide-react";
import { Button } from "../../ui";
import { FileTypeIcon } from "../../../icons/files";
import { downloadBlob } from "../../../lib/files";
import { formatBytes } from "../../system/system-format";

export interface BinaryCardProps {
  path: string;
  name: string;
  size: number;
  mime: string;
  title: string;
  /** True when size <= the download ceiling (download button shown). */
  downloadable: boolean;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
}

/** A file with nothing to show inside the app: what it is, how large, and the way to take it out. */
export const BinaryCard: React.FC<BinaryCardProps> = ({ path, name, size, mime, title, downloadable, fetchBytes }) => {
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const onDownload = async () => {
    setBusy(true);
    setFailed(false);
    try {
      const bytes = await fetchBytes(path);
      downloadBlob(name, new Blob([bytes], { type: mime }));
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex h-full min-h-0 flex-col items-center justify-center gap-4 overflow-y-auto p-6 text-center">
      <FileTypeIcon name={name} size={36} />
      <div className="max-w-sm space-y-1">
        <p className="text-sm font-medium text-neutral-100 [overflow-wrap:anywhere]">{name}</p>
        <p className="text-ui text-neutral-400">
          {title} · <span className="tabular-nums">{formatBytes(size)}</span>
        </p>
      </div>
      {downloadable ? (
        <Button size="sm" variant="secondary" disabled={busy} onClick={() => void onDownload()}>
          <Download size={13} aria-hidden />
          {busy ? "Downloading…" : "Download"}
        </Button>
      ) : (
        <p className="max-w-xs text-xs text-neutral-400">Too large to download from here. Copy it from a terminal instead.</p>
      )}
      {failed && (
        <p role="alert" className="text-xs text-danger">
          The download failed. Try again.
        </p>
      )}
    </div>
  );
};
