import React, { useEffect, useMemo, useState } from "react";
import { Code2, Eye, Save } from "lucide-react";
import { Button } from "../../ui";
import { Editor } from "../Editor";
import { DirtyDot, FileHeader, HeaderNote, SaveErrorNote, ViewerMessage } from "../FileHeader";
import { cn } from "../../../lib/cn";
import { useFileText } from "../../../hooks";
import { rewriteSelfAnchors } from "../../../lib/html-preview";

const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

/**
 * HTML viewer with a Preview | Source toggle. Preview renders the file in a
 * fully-sandboxed iframe (empty `sandbox` => no scripts/forms/popups/plugins/
 * same-origin => static markup + CSS only, zero JS execution). Source is the
 * CodeMirror editor (editable + saveable). Content loads as text via
 * /api/fs/read (1 MB cap); a truncated file previews partially and is read-only.
 */
export const HtmlViewer: React.FC<{ path: string; onBack: () => void }> = ({ path, onBack }) => {
  const name = baseName(path);
  const [view, setView] = useState<"preview" | "source">("preview");
  const { content, setContent, original, truncated, state, saving, saveError, save } = useFileText(path);
  const readOnly = truncated;
  const dirty = !readOnly && content !== original;
  // Render the preview from a blob: URL so the document has a real URL: in-page
  // #anchors scroll, and relative links resolve within the blob: scheme rather
  // than the app origin (which frame-ancestors 'none' blocks). Self-referential
  // TOC links (href="<thisfile>#x") are rewritten to bare fragments first.
  const previewHtml = useMemo(() => rewriteSelfAnchors(content, name), [content, name]);
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  useEffect(() => {
    if (state !== "idle") {
      setBlobUrl(null);
      return;
    }
    const url = URL.createObjectURL(new Blob([previewHtml], { type: "text/html" }));
    setBlobUrl(url);
    return () => URL.revokeObjectURL(url);
  }, [previewHtml, state]);

  return (
    <>
      <FileHeader
        path={path}
        onBack={onBack}
        status={(compact) => (
          <>
            {view === "source" && dirty && <DirtyDot />}
            {dirty && saveError && <SaveErrorNote compact={compact} message={saveError} />}
            {truncated && (
              <HeaderNote compact={compact} short="partial">
                truncated · read-only
              </HeaderNote>
            )}
          </>
        )}
        actions={(compact) => (
          <>
            {view === "source" && state === "idle" && !readOnly && (
              <Button
                size="sm"
                variant="outline"
                disabled={!dirty || saving}
                onClick={() => void save()}
                aria-label={saving ? "Saving…" : "Save"}
                title="Save (Ctrl+S / ⌘S)"
                className="shrink-0"
              >
                <Save size={13} aria-hidden />
                {!compact && (saving ? "Saving…" : "Save")}
              </Button>
            )}
            <div role="group" aria-label="View" className="flex shrink-0 items-center overflow-hidden rounded-md border border-neutral-700">
              <ToggleButton active={view === "preview"} label="Preview" compact={compact} onClick={() => setView("preview")}>
                <Eye size={13} aria-hidden />
              </ToggleButton>
              <ToggleButton active={view === "source"} label="Source" compact={compact} onClick={() => setView("source")}>
                <Code2 size={13} aria-hidden />
              </ToggleButton>
            </div>
          </>
        )}
      />
      <div className="min-h-0 flex-1 overflow-hidden">
        {state === "loading" && <ViewerMessage>Loading…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not read this file. It may have been moved or deleted.</ViewerMessage>}
        {state === "idle" && view === "preview" && blobUrl && (
          <iframe
            // Empty sandbox: no scripts, forms, popups, plugins, or same-origin
            // access — static markup/CSS only. src is a blob: URL (frame-src
            // 'self' blob: in the CSP) so links can't navigate to the app origin.
            sandbox=""
            src={blobUrl}
            title={`Preview of ${name}`}
            referrerPolicy="no-referrer"
            className="h-full w-full border-0 bg-white"
          />
        )}
        {state === "idle" && view === "source" && (
          <Editor filename={name} value={content} readOnly={readOnly} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};

const ToggleButton: React.FC<{
  active: boolean;
  label: string;
  /** Icon only, for a narrow header (the label stays the tooltip and accessible name). */
  compact: boolean;
  onClick: () => void;
  children: React.ReactNode;
}> = ({ active, label, compact, onClick, children }) => (
  <button
    type="button"
    aria-label={label}
    aria-pressed={active}
    title={label}
    onClick={onClick}
    className={cn(
      "flex h-7 items-center gap-1 px-2 text-[11px] transition-colors coarse:h-9 coarse:px-3",
      "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
      active ? "bg-neutral-800 text-neutral-100" : "text-neutral-400 hover:bg-neutral-900 hover:text-neutral-200"
    )}
  >
    {children}
    {!compact && label}
  </button>
);
