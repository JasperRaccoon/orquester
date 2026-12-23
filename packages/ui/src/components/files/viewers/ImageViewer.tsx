import React from "react";
import { useObjectUrl } from "../../../hooks";
import { ViewerMessage } from "../FileHeader";

export interface ViewerProps {
  path: string;
  mime: string;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
}

export const ImageViewer: React.FC<ViewerProps> = ({ path, mime, fetchBytes }) => {
  const { url, loading, error } = useObjectUrl(fetchBytes, path, mime, true);
  if (loading) return <ViewerMessage>Loading image…</ViewerMessage>;
  if (error || !url) return <ViewerMessage tone="error">Could not load this image.</ViewerMessage>;
  return (
    <div className="flex h-full min-h-0 items-center justify-center overflow-auto bg-neutral-900 p-2 sm:p-4">
      <img src={url} alt={path} className="max-h-full max-w-full object-contain" />
    </div>
  );
};
