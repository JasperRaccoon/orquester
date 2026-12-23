import React from "react";
import { AlertCircle, ArrowLeft, File, Loader2 } from "lucide-react";
import { cn } from "../../lib/cn";
import { useElementWidth } from "../../hooks/use-element-width";

const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

/**
 * Whether the file browser shows one pane at a time (tree, then file) — set
 * by `FileBrowser` from its own width. Without a provider the Back button
 * falls back to the viewport (shown below md).
 */
export const FilePaneStackedContext = React.createContext<boolean | null>(null);

/** Below this the header drops button labels to icons, so the file name keeps its room. */
const COMPACT_BELOW_PX = 440;
const isCompact = (width: number) => width < COMPACT_BELOW_PX;

/**
 * The bar above every file viewer: Back (phones), the file's name — truncated,
 * full path on hover — its state (`status`: unsaved dot, truncated note) and
 * the viewer's actions. `status` and `actions` receive whether the bar is narrow (a phone,
 * a phone held sideways, a squeezed pane) so labels can fold to icons.
 */
export const FileHeader: React.FC<{
  path: string;
  onBack: () => void;
  status?: (compact: boolean) => React.ReactNode;
  actions?: (compact: boolean) => React.ReactNode;
}> = ({ path, onBack, status, actions }) => {
  const [ref, compact] = useElementWidth<HTMLDivElement, boolean>(isCompact);
  const stacked = React.useContext(FilePaneStackedContext);
  return (
    <div
      ref={ref}
      className="flex h-9 shrink-0 items-center gap-1.5 border-b border-neutral-800 px-2 coarse:h-11 coarse:px-1"
    >
      <button
        type="button"
        aria-label="Back to files"
        title="Back to files"
        onClick={onBack}
        className={cn(
          "flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors",
          stacked === null ? "md:hidden" : !stacked && "hidden",
          "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700 coarse:h-10 coarse:w-10",
          "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
        )}
      >
        <ArrowLeft size={16} />
      </button>
      <File size={13} className="shrink-0 text-neutral-500" aria-hidden />
      <span className="min-w-0 truncate text-xs text-neutral-300 coarse:text-sm" title={path}>
        {baseName(path)}
      </span>
      {status?.(compact ?? false)}
      <div className="min-w-0 flex-1" />
      {actions?.(compact ?? false)}
    </div>
  );
};

/** The unsaved-changes dot, with its meaning spelled out for screen readers. */
export const DirtyDot: React.FC = () => (
  <span className="flex shrink-0 items-center" title="Unsaved changes">
    <span className="h-1.5 w-1.5 rounded-full bg-neutral-300" aria-hidden />
    <span className="sr-only">Unsaved changes</span>
  </span>
);

/**
 * A failed save, beside the name: what went wrong and that Save retries. A
 * narrow bar shows "Not saved", the full reason as its tooltip and accessible text.
 */
export const SaveErrorNote: React.FC<{ compact: boolean; message: string }> = ({ compact, message }) => {
  const full = `Not saved: ${message} Save again to retry.`;
  return (
    <span
      role="alert"
      className="flex min-w-0 shrink items-center gap-1 text-[11px] text-danger"
      title={full}
    >
      <AlertCircle size={12} className="shrink-0" aria-hidden />
      {compact ? (
        <>
          <span aria-hidden className="whitespace-nowrap">Not saved</span>
          <span className="sr-only">{full}</span>
        </>
      ) : (
        <span className="min-w-0 truncate">{full}</span>
      )}
    </span>
  );
};

/**
 * A muted note beside the name ("truncated · read-only"). A narrow bar shows
 * its short form, with the full note as its tooltip and accessible text.
 */
export const HeaderNote: React.FC<{ compact: boolean; short: string; children: string }> = ({
  compact,
  short,
  children
}) => (
  <span className="shrink-0 whitespace-nowrap text-[10px] text-neutral-600" title={children}>
    {compact ? (
      <>
        <span aria-hidden>{short}</span>
        <span className="sr-only">{children}</span>
      </>
    ) : (
      children
    )}
  </span>
);

/** In-place loading / error line for a viewer body. */
export const ViewerMessage: React.FC<{ tone?: "loading" | "error"; children: React.ReactNode }> = ({
  tone = "loading",
  children
}) => (
  <p
    role={tone === "error" ? "alert" : "status"}
    className={cn(
      "flex items-center gap-2 p-3 text-xs",
      tone === "error" ? "text-danger" : "text-neutral-500"
    )}
  >
    {tone === "error" ? (
      <AlertCircle size={13} className="shrink-0" aria-hidden />
    ) : (
      <Loader2 size={13} className="shrink-0 animate-spin motion-reduce:animate-none" aria-hidden />
    )}
    <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
  </p>
);
