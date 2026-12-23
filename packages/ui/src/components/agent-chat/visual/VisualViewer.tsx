/**
 * An agent-published page full screen, in the app's modal, with zoom
 * (spec 2026-10-14 §2.4).
 *
 * Ported from T3 Code (MIT): `apps/web/src/components/chat/HtmlRenderDialog.tsx`.
 */

import React from "react";
import { Minus, Plus } from "lucide-react";

import {
  VISUAL_VIEWER_SHORTCUTS,
  VISUAL_VIEWER_MAX_ZOOM,
  VISUAL_VIEWER_MIN_ZOOM,
  stepVisualZoom
} from "../../../lib/agent-chat/visual-frame";
import { Modal, ModalCloseButton } from "../../ui/modal";
import { ChatIconButton } from "../primitives";
import { VisualDocument } from "./VisualDocument";

export function VisualViewer(props: {
  src: string;
  title: string;
  onClose: () => void;
  /** Where the page's theme is read (`VisualDocument.themeAnchor`). */
  themeAnchor?: React.RefObject<Element | null>;
}): React.ReactElement {
  const [zoom, setZoom] = React.useState(1);
  return (
    <Modal
      open
      onClose={props.onClose}
      // All the room the modal leaves on a phone; `dvh`, so a browser's toolbars never hide the
      // page's foot. The modal's own `max-h-full` keeps it inside the safe-area padding.
      className="h-[calc(100dvh-24px)] max-w-[min(96vw,1400px)] sm:h-[min(90dvh,calc(100dvh-48px))]"
    >
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="flex h-12 shrink-0 items-center gap-2 pl-4 pr-2.5">
          <span className="min-w-0 flex-1 truncate text-sm font-medium text-neutral-100" title={props.title}>
            {props.title}
          </span>
          <ChatIconButton
            label="Zoom out"
            size="sm"
            disabled={zoom <= VISUAL_VIEWER_MIN_ZOOM}
            onClick={() => setZoom((value) => stepVisualZoom(value, -1))}
          >
            <Minus size={14} aria-hidden />
          </ChatIconButton>
          <button
            type="button"
            aria-label="Reset zoom"
            title="Reset zoom"
            onClick={() => setZoom(1)}
            className="ac-press ac-tabular h-7 min-w-12 shrink-0 rounded-md px-1.5 text-xs text-neutral-300 hover:bg-neutral-800 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:h-9"
          >
            {Math.round(zoom * 100)}%
          </button>
          <ChatIconButton
            label="Zoom in"
            size="sm"
            disabled={zoom >= VISUAL_VIEWER_MAX_ZOOM}
            onClick={() => setZoom((value) => stepVisualZoom(value, 1))}
          >
            <Plus size={14} aria-hidden />
          </ChatIconButton>
          <div className="coarse:ml-1.5">
            <ModalCloseButton onClose={props.onClose} />
          </div>
        </div>
        {/* The page lays out at the box's own size and is scaled by `zoom`, so
            zooming in scrolls the box rather than reflowing the page. */}
        <div className="min-h-0 flex-1 overflow-auto overscroll-contain bg-neutral-950 [container-type:size]">
          <div className="h-[100cqh] w-[100cqw]" style={{ zoom }}>
            <VisualDocument
              src={props.src}
              title={props.title}
              shortcuts={VISUAL_VIEWER_SHORTCUTS}
              className="block size-full"
              {...(props.themeAnchor !== undefined ? { themeAnchor: props.themeAnchor } : {})}
            />
          </div>
        </div>
      </div>
    </Modal>
  );
}
