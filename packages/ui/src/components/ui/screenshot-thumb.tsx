import React from "react";
import { ImageOff } from "lucide-react";

import { cn } from "../../lib/cn";
import { Modal, ModalCloseButton } from "./modal";

/** A kept screenshot's thumbnail under a chat's tool row, and its full size in a modal. */
export function ScreenshotThumb({ url, label, maxWidthClass }: {
  url: string;
  label: string;
  /** The modal's largest width. */
  maxWidthClass: string;
}): React.ReactElement {
  const [failed, setFailed] = React.useState(false);
  const [open, setOpen] = React.useState(false);
  React.useEffect(() => setFailed(false), [url]);
  if (failed) {
    return (
      <div className="ms-7 mt-1 inline-flex items-center gap-1 text-micro text-neutral-500">
        <ImageOff size={11} aria-hidden />
        Screenshot unavailable
      </div>
    );
  }
  // The full image opens in the app (a modal), never in a tab: the URL carries the bearer.
  return (
    <>
      <button
        type="button"
        title={`${label} — view full size`}
        onClick={(event) => {
          event.stopPropagation();
          setOpen(true);
        }}
        onKeyDown={(event) => event.stopPropagation()}
        className="ms-7 mt-1 block w-fit rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      >
        <img
          src={url}
          alt={label}
          loading="lazy"
          decoding="async"
          onError={() => setFailed(true)}
          className="max-h-40 max-w-[min(100%,20rem)] rounded-md border border-neutral-800 object-contain"
        />
      </button>
      <Modal open={open} onClose={() => setOpen(false)} className={cn("w-auto flex-col p-3", maxWidthClass)}>
        <div className="mb-2 flex items-center justify-between gap-3">
          <p className="min-w-0 truncate text-sm font-medium text-neutral-100" title={label}>{label}</p>
          <ModalCloseButton onClose={() => setOpen(false)} />
        </div>
        <img src={url} alt={label} className="max-h-[calc(100dvh-8rem)] min-h-0 max-w-full rounded-md object-contain" />
      </Modal>
    </>
  );
}
