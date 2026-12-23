import React, { useEffect, useMemo, useRef, useState } from "react";
import { Code2, Eye, Save } from "lucide-react";
import { Button } from "../../ui";
import { Editor } from "../Editor";
import { DirtyDot, FileHeader, HeaderNote, SaveErrorNote, ViewerMessage } from "../FileHeader";
import { cn } from "../../../lib/cn";
import { useFileText } from "../../../hooks";
import { useAppStore } from "../../../store/app";
import { renderMarkdownDocument } from "../../../lib/markdown-preview";

const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

/**
 * Markdown viewer with a Preview | Source toggle — the HtmlViewer pattern.
 * Preview renders the markdown (GFM) into a themed HTML document shown in a
 * fully-sandboxed iframe (empty `sandbox` => static markup + CSS only, zero JS,
 * so raw HTML embedded in the markdown is inert). Source is the CodeMirror
 * editor (editable + saveable). A search-result jump lands in Source, where
 * lines exist.
 */
export const MarkdownViewer: React.FC<{
  path: string;
  onBack: () => void;
  jumpToLine?: number;
  jumpToColumn?: number;
  jumpLength?: number;
  jumpNonce?: number;
}> = ({ path, onBack, jumpToLine, jumpToColumn, jumpLength, jumpNonce }) => {
  const name = baseName(path);
  const [view, setView] = useState<"preview" | "source">(jumpToLine != null ? "source" : "preview");
  const { content, setContent, original, truncated, state, saving, saveError, save } = useFileText(path);
  const readOnly = truncated;
  const dirty = !readOnly && content !== original;
  // The preview document carries its own colours, so it follows the resolved
  // mode (like the editor pane), not the scheme.
  const resolvedMode = useAppStore((s) => s.resolvedMode);

  // A fresh search-result click while sitting in Preview must land on the line.
  const lastJump = useRef(jumpNonce);
  useEffect(() => {
    if (jumpNonce !== lastJump.current) {
      lastJump.current = jumpNonce;
      if (jumpToLine != null) setView("source");
    }
  }, [jumpNonce, jumpToLine]);

  // blob: URL (not srcDoc) so the document has a real URL: TOC `#anchor` links
  // scroll in place instead of navigating the app origin (same as HtmlViewer).
  const previewHtml = useMemo(
    () => renderMarkdownDocument(content, name, resolvedMode),
    [content, name, resolvedMode]
  );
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
            className={"h-full w-full border-0 " + (resolvedMode === "light" ? "bg-white" : "bg-neutral-900")}
          />
        )}
        {state === "idle" && view === "source" && (
          <Editor
            filename={name}
            value={content}
            readOnly={readOnly}
            jumpToLine={jumpToLine}
            jumpToColumn={jumpToColumn}
            jumpLength={jumpLength}
            jumpNonce={jumpNonce}
            onChange={setContent}
            onSave={() => void save()}
          />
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
