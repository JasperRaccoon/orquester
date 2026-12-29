import React, { useState } from "react";
import { Download } from "lucide-react";
import { Button } from "../../ui";
import { FileTypeIcon } from "../../../icons/files";
import { useApi } from "../../../context/orquester-context";
import { downloadPath } from "../../../lib/download";
import { formatBytes } from "../../system/system-format";

export interface BinaryCardProps {
  path: string;
  name: string;
  size: number;
  title: string;
}

/** A file with nothing to show inside the app: what it is, how large, and the way to take it out. */
export const BinaryCard: React.FC<BinaryCardProps> = ({ path, name, size, title }) => {
  const api = useApi();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const onDownload = async () => {
    setBusy(true);
    setFailed(false);
    try {
      await downloadPath(api, { path, name, kind: "file" });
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
      <Button size="sm" variant="secondary" disabled={busy} onClick={() => void onDownload()}>
        <Download size={13} aria-hidden />
        {busy ? "Downloading…" : "Download"}
      </Button>
      {failed && (
        <p role="alert" className="text-xs text-danger">
          The download failed. Try again.
        </p>
      )}
    </div>
  );
};
