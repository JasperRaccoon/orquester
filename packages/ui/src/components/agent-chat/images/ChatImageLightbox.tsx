import React from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";

import { ActivityPulse } from "../../ui/activity-pulse";
import { Modal, ModalCloseButton } from "../../ui/modal";
import { ChatIconButton } from "../primitives";
import { useChatImageUrl, type ChatImageItem } from "./chat-image";
import { ChatImageActions } from "./ChatImageActions";

const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** How far a finger must travel sideways for a swipe to change the image. */
const SWIPE_MIN_PX = 48;

/**
 * An image of the chat enlarged (design 2026-11-10 §9.1): the app's modal
 * (a portal over a dimmed backdrop; Escape, a click outside and Back close
 * it), the image as large as the window allows, its caption, the same
 * actions as on hover, and ←/→ through the other images of its row. Focus
 * stays inside while it is open and goes back to the image that opened it.
 */
export function ChatImageLightbox(props: {
  items: readonly ChatImageItem[];
  index: number;
  onIndexChange: (index: number) => void;
  onClose: () => void;
}): React.ReactElement | null {
  const { items, onIndexChange, onClose } = props;
  const index = Math.min(Math.max(props.index, 0), items.length - 1);
  const item = items[index];
  const containerRef = React.useRef<HTMLDivElement | null>(null);
  const many = items.length > 1;

  React.useEffect(() => {
    containerRef.current?.querySelector<HTMLElement>("[data-lightbox-close] button")?.focus({ preventScroll: true });
  }, []);

  // The keys and the focus trap listen on the container, so focus never
  // leaves it: a click on the image focuses the container itself (it is
  // focusable, `tabIndex={-1}`), and a focused control that goes away — the
  // actions unmount while the next image loads — hands focus back to it
  // rather than to <body>, where the chat behind would take the next key.
  React.useEffect(() => {
    const container = containerRef.current;
    if (container === null || typeof MutationObserver === "undefined") return undefined;
    const observer = new MutationObserver(() => {
      const active = document.activeElement;
      if (container.isConnected && (active === null || active === document.body)) container.focus({ preventScroll: true });
    });
    observer.observe(container, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, []);

  if (item === undefined) return null;
  const step = (delta: number) => onIndexChange((index + delta + items.length) % items.length);

  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    const container = containerRef.current;
    // A dialog opened from here (Save to project…) is portaled elsewhere, but
    // its keys still bubble through this tree: they are its own.
    if (container === null || !container.contains(event.target as Node)) return;
    // A key handled here is the lightbox's alone: neither the row and chat
    // it was opened from (React bubbles through the portal) nor a modal
    // behind it act on it as well.
    if (many && event.key === "ArrowLeft") {
      event.preventDefault();
      event.stopPropagation();
      step(-1);
    } else if (many && event.key === "ArrowRight") {
      event.preventDefault();
      event.stopPropagation();
      step(1);
    } else if (event.key === "Tab") {
      event.stopPropagation();
      const focusable = [...container.querySelectorAll<HTMLElement>(FOCUSABLE)];
      const first = focusable[0];
      const last = focusable.at(-1);
      if (first === undefined || last === undefined) return;
      const active = document.activeElement;
      if (event.shiftKey && (active === first || active === container)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (active === last || active === container)) {
        event.preventDefault();
        first.focus();
      }
    }
  };

  const label = item.caption ?? (item.alt || "Image");
  return (
    <Modal
      open
      onClose={onClose}
      ariaLabel={many ? `Image ${index + 1} of ${items.length}: ${label}` : label}
      // All the room the modal leaves on a phone, `dvh` so a browser's toolbars
      // never cover the caption. No `max-h` here: the modal's own `max-h-full`
      // keeps the box inside its safe-area padding, so the backdrop never scrolls.
      className="h-[calc(100dvh-24px)] max-w-[min(96vw,1600px)] bg-neutral-950 sm:h-[min(92dvh,calc(100dvh-48px))]"
    >
      <div
        ref={containerRef}
        tabIndex={-1}
        className="flex min-h-0 min-w-0 flex-1 flex-col outline-none"
        onKeyDown={onKeyDown}
      >
        {/* Not keyed by the image: ←/→ keep the focused control (and with it
            the keys and the focus trap) where it is. */}
        <LightboxContent
          item={item}
          position={many ? `${index + 1} / ${items.length}` : null}
          onStep={many ? step : null}
          onClose={onClose}
        />
      </div>
    </Modal>
  );
}

/** One image's view: its own read of the bytes (the row's belongs to the row), revoked when the image changes. */
function LightboxContent(props: {
  item: ChatImageItem;
  position: string | null;
  onStep: ((delta: number) => void) | null;
  onClose: () => void;
}): React.ReactElement {
  const { item, onStep, onClose } = props;
  const { url, loading, error } = useChatImageUrl(item);
  // A horizontal swipe on a touch screen steps through the row's images, as
  // the arrow buttons and ←/→ do; a vertical drag or a pinch is left alone.
  const swipeStart = React.useRef<{ x: number; y: number } | null>(null);
  const onPointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    swipeStart.current = onStep !== null && event.pointerType === "touch" ? { x: event.clientX, y: event.clientY } : null;
  };
  const onPointerUp = (event: React.PointerEvent<HTMLDivElement>) => {
    const start = swipeStart.current;
    swipeStart.current = null;
    if (start === null || onStep === null) return;
    const dx = event.clientX - start.x;
    const dy = event.clientY - start.y;
    if (Math.abs(dx) >= SWIPE_MIN_PX && Math.abs(dx) > Math.abs(dy) * 1.5) onStep(dx < 0 ? 1 : -1);
  };
  return (
    <>
      <div className="flex h-12 shrink-0 items-center gap-2 pl-4 pr-2.5">
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-neutral-100" title={item.title ?? item.caption ?? item.alt}>
          {item.title ?? item.caption ?? item.alt}
        </span>
        {props.position !== null ? (
          <span className="ac-tabular shrink-0 text-xs text-neutral-400">{props.position}</span>
        ) : null}
        <ChatImageActions item={item} url={error ? null : url} onLeave={onClose} />
        <div data-lightbox-close className="coarse:ml-1.5">
          <ModalCloseButton onClose={onClose} />
        </div>
      </div>
      <div
        className="relative flex min-h-0 flex-1 touch-pan-y touch-pinch-zoom items-center justify-center p-2 sm:p-4"
        onPointerDown={onPointerDown}
        onPointerUp={onPointerUp}
        onPointerCancel={() => (swipeStart.current = null)}
      >
        {error ? (
          <p className="text-ui text-neutral-400">Image unavailable</p>
        ) : loading || url === null ? (
          <ActivityPulse size={20} label="Loading image" />
        ) : (
          <img src={url} alt={item.alt} draggable={false} className="max-h-full max-w-full select-none object-contain" />
        )}
        {onStep !== null ? (
          <>
            {/* The press squeeze is a transform, so the centring is the wrapper's. */}
            <div className="pointer-events-none absolute inset-y-0 left-2 flex items-center sm:left-3">
              <ChatIconButton
                label="Previous image"
                size="sm"
                variant="outline"
                className="pointer-events-auto border-neutral-800 bg-neutral-900"
                onClick={() => onStep(-1)}
              >
                <ChevronLeft size={16} aria-hidden />
              </ChatIconButton>
            </div>
            <div className="pointer-events-none absolute inset-y-0 right-2 flex items-center sm:right-3">
              <ChatIconButton
                label="Next image"
                size="sm"
                variant="outline"
                className="pointer-events-auto border-neutral-800 bg-neutral-900"
                onClick={() => onStep(1)}
              >
                <ChevronRight size={16} aria-hidden />
              </ChatIconButton>
            </div>
          </>
        ) : null}
      </div>
      {item.caption !== undefined && item.caption !== item.title ? (
        <p className="ac-scroll-thin max-h-24 shrink-0 overflow-y-auto px-4 pb-3.5 pt-1 text-ui leading-relaxed text-pretty text-neutral-300 [overflow-wrap:anywhere]">
          {item.caption}
        </p>
      ) : null}
    </>
  );
}
