import React, { useEffect, useRef, useState } from "react";
import { AlertCircle, ArrowLeft, Check, Code2, Copy, Download, Loader2 } from "lucide-react";
import { cn } from "../../lib/cn";
import { copyText } from "../../lib/clipboard";
import { downloadPath } from "../../lib/download";
import { useApi } from "../../context/orquester-context";
import { useElementWidth } from "../../hooks/use-element-width";
import type { FileTextState } from "../../hooks";
import { FileTypeIcon } from "../../icons/files";
import { Button, IconButton, Segmented, Skeleton } from "../ui";
import { PANE_BAR, PANE_BAR_LINE } from "./pane-bar";

const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

/**
 * What the file browser tells the pane beside its tree: whether it shows one
 * pane at a time (tree, then file), and the root its paths are read from.
 * Without a provider the Back button falls back to the viewport (below md).
 * `unsaved` goes the other way: the open file holds edits that are not on
 * disk, so nothing but the user may put another file in its place.
 */
export const FilePaneContext = React.createContext<{
  stacked: boolean | null;
  root: string;
  unsaved?: React.MutableRefObject<boolean>;
}>({ stacked: null, root: "" });

/** Below this the header drops the folder and the button labels, so the file name keeps its room. */
const COMPACT_BELOW_PX = 440;
const isCompact = (width: number) => width < COMPACT_BELOW_PX;

/** The file's folder below the root, "/"-ended; "" at the root or outside it. */
function folderOf(path: string, root: string): string {
  const base = root.replace(/\/$/, "");
  if (!base || !path.startsWith(`${base}/`)) return "";
  const inside = path.slice(base.length + 1);
  return inside.slice(0, inside.lastIndexOf("/") + 1);
}

/**
 * The bar above every file viewer: Back (one pane at a time), the file's
 * folder and name, its state (`status`: unsaved dot, read-only note) and the
 * viewer's actions, then what every file has: copy its path, download it.
 * `status` and `actions` receive whether the bar is narrow (a phone, a
 * squeezed pane) so labels can fold to icons.
 */
export const FileHeader: React.FC<{
  path: string;
  onBack: () => void;
  status?: (compact: boolean) => React.ReactNode;
  actions?: (compact: boolean) => React.ReactNode;
}> = ({ path, onBack, status, actions }) => {
  const api = useApi();
  const [ref, compact] = useElementWidth<HTMLDivElement, boolean>(isCompact);
  const { stacked, root } = React.useContext(FilePaneContext);
  const name = baseName(path);
  const folder = compact ? "" : folderOf(path, root);
  return (
    <div ref={ref} className={cn(PANE_BAR, PANE_BAR_LINE, "gap-1.5 pl-3 pr-1.5 coarse:pr-1", stacked !== false && "coarse:pl-1")}>
      <IconButton
        label="Back to files"
        onClick={onBack}
        className={cn("-ml-1.5 coarse:ml-0", stacked === null ? "md:hidden" : !stacked && "hidden")}
      >
        <ArrowLeft size={16} />
      </IconButton>
      <FileTypeIcon name={name} size={15} className="shrink-0" />
      <span className="flex min-w-0 items-baseline text-ui" title={path}>
        {folder && <span className="min-w-0 shrink truncate text-neutral-500">{folder}</span>}
        <span className="min-w-0 max-w-full shrink-0 truncate font-medium text-neutral-100">{name}</span>
      </span>
      {status?.(compact ?? false)}
      <div className="min-w-0 flex-1" />
      <div className="flex shrink-0 items-center gap-0.5">
        {!compact && <CopyPathButton path={path} />}
        <IconButton label="Download" onClick={() => void downloadPath(api, { path, name, kind: "file" })}>
          <Download size={14} />
        </IconButton>
        {actions && <span className="ml-1 flex items-center gap-1.5">{actions(compact ?? false)}</span>}
      </div>
    </div>
  );
};

const CopyPathButton: React.FC<{ path: string }> = ({ path }) => {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  return (
    <IconButton
      label={copied ? "Path copied" : "Copy path"}
      onClick={() =>
        void copyText(path).then((ok) => {
          if (!ok) return;
          setCopied(true);
          window.clearTimeout(timer.current);
          timer.current = window.setTimeout(() => setCopied(false), 1400);
        })
      }
    >
      {copied ? <Check size={14} className="text-ok" /> : <Copy size={14} />}
    </IconButton>
  );
};

/** A text file's state beside its name: unsaved, why the last save failed, or cut at the read limit. */
export const TextFileStatus: React.FC<{ file: FileTextState; dirty: boolean; compact: boolean }> = ({
  file,
  dirty,
  compact
}) => (
  <>
    {dirty && !file.saveError && (
      <span className="flex shrink-0 items-center" title="Unsaved changes">
        <span className="h-1.5 w-1.5 rounded-full bg-neutral-200" aria-hidden />
        <span className="sr-only">Unsaved changes</span>
      </span>
    )}
    {dirty && file.saveError && <SaveErrorNote compact={compact} message={file.saveError} />}
    {file.truncated && (
      <span
        className="shrink-0 whitespace-nowrap rounded bg-neutral-800 px-1.5 text-micro text-neutral-300"
        title="This file is too large to edit here: only its first megabyte is shown."
      >
        {compact ? "Read-only" : "First 1 MB, read-only"}
      </span>
    )}
  </>
);

/**
 * Save, once there is something to save: it arrives with the first edit, and
 * says "Saved" for a moment before it goes.
 */
export const SaveButton: React.FC<{ file: FileTextState; dirty: boolean; compact: boolean }> = ({
  file,
  dirty,
  compact
}) => {
  const { saving, saveError } = file;
  const { unsaved } = React.useContext(FilePaneContext);
  useEffect(() => {
    if (!unsaved) return undefined;
    unsaved.current = dirty;
    return () => {
      unsaved.current = false;
    };
  }, [unsaved, dirty]);
  const [saved, setSaved] = useState(false);
  const wasSaving = useRef(false);
  useEffect(() => {
    const finished = wasSaving.current && !saving && !saveError;
    wasSaving.current = saving;
    if (!finished) return undefined;
    setSaved(true);
    const timer = window.setTimeout(() => setSaved(false), 1600);
    return () => window.clearTimeout(timer);
  }, [saving, saveError]);

  if (!dirty && !saving) {
    return saved ? (
      <span role="status" className="flex h-7 items-center gap-1 px-1.5 text-xs text-neutral-300 animate-fade-in motion-reduce:animate-none">
        <Check size={13} className="text-ok" aria-hidden />
        Saved
      </span>
    ) : null;
  }
  return (
    <Button
      size="sm"
      disabled={saving}
      onClick={() => void file.save()}
      title="Save (Ctrl+S / ⌘S)"
      className="shrink-0 animate-fade-in motion-reduce:animate-none"
    >
      {saving && <Loader2 size={13} className="animate-spin motion-reduce:animate-none" aria-hidden />}
      {saving && !compact ? "Saving…" : "Save"}
    </Button>
  );
};

/** The two ways to read a rendered format: the result, or the text it comes from. */
export function ViewSwitch<T extends string>({
  value,
  preview,
  compact,
  onChange
}: {
  value: T | "source";
  /** The rendered view's value, name and icon. */
  preview: { value: T; label: string; icon: React.ReactNode };
  compact: boolean;
  onChange: (value: T | "source") => void;
}): React.ReactElement {
  return (
    <Segmented
      label="View"
      size="sm"
      value={value}
      onChange={onChange}
      options={[
        { ...preview, iconOnly: compact },
        { value: "source", label: "Source", icon: <Code2 size={13} aria-hidden />, iconOnly: compact }
      ]}
    />
  );
}

/**
 * A failed save, beside the name: what went wrong and that Save retries. A
 * narrow bar shows "Not saved", the full reason as its tooltip and accessible text.
 */
const SaveErrorNote: React.FC<{ compact: boolean; message: string }> = ({ compact, message }) => {
  const full = `Not saved: ${message} Save again to retry.`;
  return (
    <span role="alert" className="flex min-w-0 shrink items-center gap-1 text-xs text-danger" title={full}>
      <AlertCircle size={13} className="shrink-0" aria-hidden />
      {compact ? (
        <>
          <span aria-hidden className="whitespace-nowrap">
            Not saved
          </span>
          <span className="sr-only">{full}</span>
        </>
      ) : (
        <span className="min-w-0 truncate">{full}</span>
      )}
    </span>
  );
};

/** What a viewer shows while it reads (after a beat: most files are there before it), or why it could not. */
export const ViewerMessage: React.FC<{ tone?: "loading" | "error"; children: React.ReactNode }> = ({
  tone = "loading",
  children
}) =>
  tone === "error" ? (
    <div role="alert" className="flex h-full min-h-0 flex-col items-center justify-center gap-2.5 p-6 text-center">
      <AlertCircle size={22} strokeWidth={1.6} className="text-danger" aria-hidden />
      <p className="max-w-sm text-ui text-neutral-300 [overflow-wrap:anywhere]">{children}</p>
    </div>
  ) : (
    <div role="status" className="p-5 animate-fade-in [animation-delay:200ms] motion-reduce:animate-none">
      <span className="sr-only">{children}</span>
      <span aria-hidden className="flex animate-pulse flex-col gap-3 motion-reduce:animate-none">
        {["w-1/4", "w-1/2", "w-2/5", "w-3/5", "w-1/3", "w-1/2"].map((width, index) => (
          <Skeleton key={index} className={width} />
        ))}
      </span>
    </div>
  );
