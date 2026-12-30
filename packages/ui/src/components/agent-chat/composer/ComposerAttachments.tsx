import React from "react";
import { createPortal } from "react-dom";
import { AudioLines, RotateCcw, X } from "lucide-react";
import type { AttachmentRef } from "@orquester/api/agent-chat";

import { imageOrdinal } from "./composer-images";
import { cn } from "../../../lib/cn";
import { FileTypeIcon } from "../../../icons/files";
import { isAudioFile } from "../../../lib/voice/audio-file";
import { ChatIconButton } from "../primitives";

/** One file staged in the draft, with the state of its own upload. */
export interface StagedAttachment {
  key: string;
  name: string;
  sizeBytes: number;
  mimeType: string;
  status: "uploading" | "ready" | "failed";
  /** 0–1 while uploading; the chip draws it as a fill, never as a number. */
  progress: number;
  ref?: AttachmentRef;
  error?: string;
  /**
   * An object URL of the local `File`, while the composer still holds it —
   * the chip's thumbnail and hover preview. Never persisted: a reloaded
   * chip has none and resolves one lazily through `resolvePreview` on hover.
   */
  previewUrl?: string;
}

export interface ComposerAttachmentsProps {
  attachments: readonly StagedAttachment[];
  onRemove: (key: string) => void;
  onRetry: (key: string) => void;
  /** Turn an uploaded audio file into text; absent when nothing transcribes. */
  onTranscribe?: ((key: string) => void) | undefined;
  disabled?: boolean;
  /**
   * Resolve a preview for an image chip that has no `previewUrl` (a reloaded
   * draft, a delivered ref): an object URL this component then owns and
   * revokes, or null when the bytes cannot be fetched.
   */
  resolvePreview?: (attachment: StagedAttachment) => Promise<string | null>;
}

interface HoverAnchor {
  key: string;
  /** Viewport x of the chip's centre. */
  left: number;
  /** Above the chip, unless the card would not fit between it and the viewport top. */
  placement: "above" | "below";
  /**
   * The card's `bottom` (above: viewport bottom to the chip's top edge) or
   * its `top` (below: the chip's bottom edge), plus the gap.
   */
  offset: number;
}

/** Half of the preview card's max width (`max-w-64` = 256px) plus its padding. */
const PREVIEW_HALF_WIDTH_PX = 136;
/** The card's max height (`max-h-48` = 192px) plus its padding (`p-1`, 2 × 4px) and border (2 × 1px). */
const PREVIEW_HEIGHT_PX = 202;
/** Between the chip's edge and the card. */
const PREVIEW_GAP_PX = 6;

/**
 * The attachments: an image is a small picture, any other file a named chip.
 *
 * **Upload progress is a fill behind the name, not a percentage.** A number
 * that ticks changes width and makes the whole row twitch; the fill says the
 * same thing and stays still. A failed upload keeps its chip and offers a
 * retry, because the alternative — dropping the file silently — leaves the
 * user sending a message that no longer references what they attached. Its name
 * and reason stand under the tray, where a phone (no tooltip) can read them.
 *
 * A file carries the type icon of `icons/files`; an image is its own thumbnail,
 * numbered as the text names it (`[Image #N]`), with a hover preview beside it,
 * portaled because the tile clips its overflow. The preview is gated to hover-capable pointers —
 * mobile browsers synthesise `mouseenter` on tap — and the chip is already
 * the file's name.
 *
 * *T3: `docs/user/composer.md:20-24` — "Uploads begin when you add an
 * attachment. All uploads must finish before the message can send. Retry or
 * remove a failed upload."*
 */
export function ComposerAttachments({
  attachments,
  onRemove,
  onRetry,
  onTranscribe,
  disabled,
  resolvePreview
}: ComposerAttachmentsProps): React.ReactElement | null {
  const [hover, setHover] = React.useState<HoverAnchor | null>(null);
  // Lazily resolved previews by chip key. Owned here — revoked when the chip
  // leaves (the sweep below) and on unmount; `previewUrl`s are the composer's
  // to revoke. The map is a REF, written synchronously the moment a resolve
  // lands, so the sweep and the unmount cleanup see every URL that exists: a
  // `setState` store still queued in the same batch as a removal, or resolved
  // one render before an unmount, was invisible to both and leaked its Blob.
  // `lazyVersion` is only the render trigger — bumped after every store, which
  // is what makes reading the ref during render safe.
  const lazyUrlsRef = React.useRef(new Map<string, string>());
  const [, setLazyVersion] = React.useState(0);
  const attachmentsRef = React.useRef(attachments);
  attachmentsRef.current = attachments;
  // Every key with a resolve in flight or a URL in the map: a chip is
  // requested at most once while it lives, so a hover in the gap between a
  // resolve and its re-render cannot fetch twice. A failed resolve leaves the
  // set — the host drain-restarts on deploys, and the next hover asks again —
  // and a departed chip's key is forgotten together with its URL.
  const requestedRef = React.useRef(new Set<string>());
  const unmountedRef = React.useRef(false);
  const requestPreviewRef = React.useRef<(attachment: StagedAttachment) => void>(() => undefined);

  React.useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
      for (const url of lazyUrlsRef.current.values()) URL.revokeObjectURL(url);
      lazyUrlsRef.current.clear();
    };
  }, []);

  // A resolved URL is revoked when its chip leaves, not only on unmount: this
  // component stays mounted across sends, and a kept URL pins the whole Blob.
  // One that resolves after its chip left is revoked on arrival (below). No
  // re-render is owed: a departed chip draws nothing.
  const keyList = attachments.map((attachment) => attachment.key).join("\u0000");
  React.useEffect(() => {
    const live = new Set(attachments.map((attachment) => attachment.key));
    for (const [key, url] of lazyUrlsRef.current) {
      if (live.has(key)) continue;
      URL.revokeObjectURL(url);
      lazyUrlsRef.current.delete(key);
      requestedRef.current.delete(key);
    }
    // `keyList` stands in for `attachments`: which chips exist, not their upload state.
  }, [keyList]);

  // A tile with no picture of its own (a reloaded draft, a delivered ref) asks
  // for it as it appears; one that cannot be had stays a file icon.
  React.useEffect(() => {
    for (const attachment of attachmentsRef.current) {
      if (attachment.status === "ready" && attachment.mimeType.startsWith("image/")) requestPreviewRef.current(attachment);
    }
  }, [keyList]);

  const previewFor = (attachment: StagedAttachment): string | null =>
    attachment.previewUrl ?? lazyUrlsRef.current.get(attachment.key) ?? null;

  const requestPreview = (attachment: StagedAttachment): void => {
    if (attachment.previewUrl || !resolvePreview) return;
    if (requestedRef.current.has(attachment.key)) return;
    requestedRef.current.add(attachment.key);
    void resolvePreview(attachment)
      .catch(() => null)
      .then((url) => {
        if (url === null) {
          // Nothing stored and the key forgotten: the next hover asks again.
          requestedRef.current.delete(attachment.key);
          return;
        }
        const live = attachmentsRef.current.some((entry) => entry.key === attachment.key);
        if (!live || unmountedRef.current) {
          // The chip left (or the tray unmounted) while the bytes were in
          // flight: nothing owns the URL, so it dies here.
          URL.revokeObjectURL(url);
          requestedRef.current.delete(attachment.key);
          return;
        }
        // Stored BEFORE the re-render is asked for, so a sweep or an unmount
        // that runs first still finds it.
        lazyUrlsRef.current.set(attachment.key, url);
        setLazyVersion((version) => version + 1);
      });
  };

  requestPreviewRef.current = requestPreview;

  if (attachments.length === 0) return null;
  const hovered = hover ? attachments.find((attachment) => attachment.key === hover.key) : undefined;
  const hoveredUrl = hovered ? previewFor(hovered) : null;
  const failures = attachments.filter((attachment) => attachment.status === "failed");

  return (
    <div data-chat-composer-attachments="true" className="min-w-0">
      <div className="ac-scroll-thin flex max-h-40 min-w-0 flex-wrap items-end gap-1.5 overflow-y-auto overscroll-contain pb-1 short:max-h-20"
      >
        {attachments.map((attachment) => {
          const isImage = attachment.mimeType.startsWith("image/");
          const ordinal = isImage ? imageOrdinal(attachments, attachment.key) : null;
          const failed = attachment.status === "failed";
          const thumbnail = isImage ? previewFor(attachment) : null;
          return (
            <span
              key={attachment.key}
              title={attachment.error ?? attachment.name}
              data-attachment-chip={isImage ? "image" : "file"}
              className={cn(
                "ac-unfold group/chip relative inline-flex min-w-0 items-center overflow-hidden rounded-lg text-xs",
                isImage ? "h-14 w-14 shrink-0 justify-center coarse:h-16 coarse:w-16" : "h-8 max-w-60 gap-2 pl-2 pr-1 coarse:h-10",
                failed ? "bg-danger-soft/50 text-danger-300 ring-1 ring-inset ring-danger-500/50" : "bg-neutral-800/70 text-neutral-200"
              )}
              onMouseEnter={
                isImage
                  ? (event) => {
                      // Hover-capable pointers only: a tap on mobile synthesises
                      // `mouseenter`, and a preview nothing can dismiss would stick.
                      if (
                        typeof window.matchMedia === "function" &&
                        !window.matchMedia("(hover: hover)").matches
                      ) {
                        return;
                      }
                      requestPreview(attachment);
                      const rect = event.currentTarget.getBoundingClientRect();
                      // Above the chip, unless that would run the card off the viewport top.
                      const placement =
                        rect.top < PREVIEW_HEIGHT_PX + PREVIEW_GAP_PX ? "below" : "above";
                      setHover({
                        key: attachment.key,
                        left: rect.left + rect.width / 2,
                        placement,
                        offset:
                          placement === "above"
                            ? window.innerHeight - rect.top + PREVIEW_GAP_PX
                            : rect.bottom + PREVIEW_GAP_PX
                      });
                    }
                  : undefined
              }
              onMouseLeave={
                isImage
                  ? () => setHover((state) => (state?.key === attachment.key ? null : state))
                  : undefined
              }
            >
              {isImage ? (
                thumbnail ? (
                  <img
                    src={thumbnail}
                    alt={attachment.name}
                    className={cn("h-full w-full object-cover", attachment.status === "uploading" && "opacity-50")}
                  />
                ) : (
                  <FileTypeIcon name={attachment.name} mimeType={attachment.mimeType} size={20} />
                )
              ) : (
                <span className="relative flex shrink-0 items-center">
                  <FileTypeIcon name={attachment.name} mimeType={attachment.mimeType} size={16} />
                </span>
              )}
              {attachment.status === "uploading" ? (
                <span
                  aria-hidden
                  className={cn(
                    "absolute left-0 bg-accent-solid transition-[width] duration-200",
                    "bottom-0 h-0.5"
                  )}
                  style={{ width: `${Math.round(Math.min(1, Math.max(0, attachment.progress)) * 100)}%` }}
                />
              ) : null}
              {isImage ? (
                ordinal !== null ? (
                  <span className="absolute bottom-1 left-1 rounded bg-black/60 px-1 text-micro font-medium tabular-nums text-white">
                    {ordinal}
                  </span>
                ) : null
              ) : (
                <span className="min-w-0 truncate">{attachment.name}</span>
              )}
              {failed ? (
                <ChatIconButton
                  label={`Retry ${attachment.name}`}
                  size="micro"
                  disabled={disabled}
                  className={isImage ? "bg-black/60 text-white hover:bg-black/80 hover:text-white" : undefined}
                  onClick={() => onRetry(attachment.key)}
                >
                  <RotateCcw size={12} aria-hidden />
                </ChatIconButton>
              ) : null}
              {onTranscribe && attachment.status === "ready" && isAudioFile({ name: attachment.name, type: attachment.mimeType }) ? (
                <ChatIconButton
                  label={`Transcribe ${attachment.name} into the message`}
                  size="micro"
                  disabled={disabled}
                  onClick={() => onTranscribe(attachment.key)}
                >
                  <AudioLines size={12} aria-hidden />
                </ChatIconButton>
              ) : null}
              <ChatIconButton
                label={`Remove ${attachment.name}`}
                size="micro"
                disabled={disabled}
                className={
                  isImage
                    ? "absolute right-0.5 top-0.5 bg-black/60 text-white opacity-0 hover:bg-black/80 hover:text-white focus-visible:opacity-100 group-hover/chip:opacity-100 coarse:opacity-100"
                    : undefined
                }
                onClick={() => onRemove(attachment.key)}
              >
                <X size={12} aria-hidden />
              </ChatIconButton>
            </span>
          );
        })}
      </div>
      {failures.length > 0 ? (
        <ul role="alert" className="ac-scroll-thin flex max-h-16 flex-col gap-0.5 overflow-y-auto px-2 pb-1 text-xs text-danger-300">
          {failures.map((attachment) => (
            <li key={attachment.key} className="[overflow-wrap:anywhere]">
              <span className="font-medium">{attachment.name}</span>: {attachment.error ?? "The upload failed."}
            </li>
          ))}
        </ul>
      ) : null}
      {hover && hoveredUrl
        ? createPortal(
            <div
              role="img"
              aria-label={`Preview of ${hovered?.name ?? "image"}`}
              style={{
                position: "fixed",
                left: Math.min(
                  Math.max(hover.left, PREVIEW_HALF_WIDTH_PX),
                  window.innerWidth - PREVIEW_HALF_WIDTH_PX
                ),
                ...(hover.placement === "above" ? { bottom: hover.offset } : { top: hover.offset }),
                transform: "translateX(-50%)"
              }}
              className="pointer-events-none z-[120] rounded-lg border border-neutral-700/70 bg-neutral-900 p-1 shadow-lg"
            >
              <img src={hoveredUrl} alt="" className="block max-h-48 max-w-64 rounded-md object-contain" />
            </div>,
            document.body
          )
        : null}
    </div>
  );
}
