import React, { useState } from "react";
import { cn } from "../../../lib/cn";
import { useObjectUrl } from "../../../hooks";
import { formatBytes } from "../../system/system-format";
import { ViewerMessage } from "../FileHeader";
import { baseName } from "./text-viewer";

/** Transparency shows as a quiet check, in the scheme's own tones. */
const CHECK: React.CSSProperties = {
  backgroundImage: "repeating-conic-gradient(rgb(var(--n-800) / 0.55) 0 25%, transparent 0 50%)",
  backgroundSize: "20px 20px"
};

/** An image, fitted to the pane; a click shows it at its own size and back. */
export const ImageViewer: React.FC<{
  path: string;
  mime: string;
  size: number;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
}> = ({ path, mime, size, fetchBytes }) => {
  const { url, loading, error } = useObjectUrl(fetchBytes, path, mime, true);
  const [natural, setNatural] = useState<{ url: string; width: number; height: number } | null>(null);
  const [full, setFull] = useState(false);
  if (loading) return <ViewerMessage>Loading image…</ViewerMessage>;
  if (error || !url) return <ViewerMessage tone="error">Could not load this image. Download it to open it in another app.</ViewerMessage>;
  const dimensions = natural?.url === url ? natural : null;
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="grid min-h-0 flex-1 place-items-center overflow-auto p-4 sm:p-8 short:p-2">
        <button
          type="button"
          onClick={() => setFull((v) => !v)}
          title={full ? "Fit to the pane" : "Show at full size"}
          className={cn(
            "rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
            full ? "cursor-zoom-out" : "flex h-full max-h-full min-h-0 w-full min-w-0 cursor-zoom-in items-center justify-center"
          )}
        >
          <img
            src={url}
            alt={baseName(path)}
            style={CHECK}
            onLoad={(e) => setNatural({ url, width: e.currentTarget.naturalWidth, height: e.currentTarget.naturalHeight })}
            className={cn("rounded-md animate-fade-in motion-reduce:animate-none", full ? "max-w-none" : "max-h-full max-w-full object-contain")}
          />
        </button>
      </div>
      <p className="flex h-8 shrink-0 items-center gap-3 border-t border-neutral-800/80 px-4 text-micro tabular-nums text-neutral-400">
        {dimensions && dimensions.width > 0 && (
          <span>
            {dimensions.width.toLocaleString()} × {dimensions.height.toLocaleString()} px
          </span>
        )}
        <span>{formatBytes(size)}</span>
      </p>
    </div>
  );
};
