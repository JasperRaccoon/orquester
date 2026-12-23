import React, { useState } from "react";
import { useObjectUrl } from "../../../hooks";
import { FileTypeIcon } from "../../../icons/files";
import { ViewerMessage } from "../FileHeader";

type MediaKind = "audio" | "video";

/**
 * Plays audio or video either from `src` — a URL the player streams by byte
 * range — or, with `buffered`, from the whole file read into memory (the
 * desktop socket, which has no URL a media element can load).
 */
export const MediaViewer: React.FC<
  | { kind: MediaKind; name: string; src: string; buffered?: undefined }
  | {
      kind: MediaKind;
      name: string;
      src?: undefined;
      buffered: { path: string; mime: string; fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer> };
    }
> = ({ kind, name, src, buffered }) =>
  buffered ? <BufferedMedia kind={kind} name={name} {...buffered} /> : <MediaElement kind={kind} name={name} src={src} />;

const BufferedMedia: React.FC<{
  kind: MediaKind;
  name: string;
  path: string;
  mime: string;
  fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
}> = ({ kind, name, path, mime, fetchBytes }) => {
  const { url, loading, error } = useObjectUrl(fetchBytes, path, mime, true);
  if (loading) return <ViewerMessage>Loading…</ViewerMessage>;
  if (error || !url) return <ViewerMessage tone="error">Could not load this file. Download it to play it in another app.</ViewerMessage>;
  return <MediaElement kind={kind} name={name} src={url} />;
};

const MediaElement: React.FC<{ kind: MediaKind; name: string; src: string }> = ({ kind, name, src }) => {
  // A load the browser can't play (a codec it lacks, a failed request) leaves a dead player.
  const [failedSrc, setFailedSrc] = useState<string | null>(null);
  if (failedSrc === src) {
    return <ViewerMessage tone="error">This file can't be played here. Download it to play it in another app.</ViewerMessage>;
  }
  const onError = () => setFailedSrc(src);
  return (
    <div className="flex h-full min-h-0 items-center justify-center p-3 sm:p-8 short:p-2">
      {kind === "video" ? (
        <video src={src} controls playsInline preload="metadata" onError={onError} className="max-h-full max-w-full rounded-lg bg-black" />
      ) : (
        // The player shows no picture, so the file stands for itself above it, as in BinaryCard.
        <div className="flex w-full max-w-md flex-col items-center gap-4 text-center">
          <FileTypeIcon name={name} size={36} />
          <p className="max-w-full text-sm font-medium text-neutral-100 [overflow-wrap:anywhere]">{name}</p>
          <audio src={src} controls preload="metadata" onError={onError} className="w-full" />
        </div>
      )}
    </div>
  );
};
