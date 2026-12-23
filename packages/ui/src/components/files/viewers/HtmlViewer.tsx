import React, { useEffect, useMemo, useState } from "react";
import { Eye } from "lucide-react";
import { Editor } from "../Editor";
import { FileHeader, SaveButton, TextFileStatus, ViewerMessage, ViewSwitch } from "../FileHeader";
import { useFileText } from "../../../hooks";
import { rewriteSelfAnchors } from "../../../lib/html-preview";
import { baseName, isBinaryText, useSourceOnJump, type TextViewerProps } from "./text-viewer";

/**
 * HTML viewer with a Preview | Source toggle. Preview renders the file in a
 * fully-sandboxed iframe (empty `sandbox` => no scripts/forms/popups/plugins/
 * same-origin => static markup + CSS only, zero JS execution). Source is the
 * CodeMirror editor (editable + saveable). Content loads as text via
 * /api/fs/read (1 MB cap); a truncated file previews partially and is read-only.
 * A search-result jump lands in Source, where lines exist.
 */
export const HtmlViewer: React.FC<TextViewerProps> = ({ path, onBack, ...jump }) => {
  const name = baseName(path);
  const [view, setView] = useState<"preview" | "source">(jump.jumpToLine != null ? "source" : "preview");
  const file = useFileText(path);
  const { content, setContent, original, truncated, state, save } = file;
  const locked = truncated || isBinaryText(content);
  const dirty = !locked && content !== original;
  useSourceOnJump(jump, () => setView("source"));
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
        status={(compact) => <TextFileStatus file={file} dirty={dirty} compact={compact} />}
        actions={(compact) => (
          <>
            <SaveButton file={file} dirty={dirty} compact={compact} />
            <ViewSwitch
              value={view}
              preview={{ value: "preview", label: "Preview", icon: <Eye size={13} aria-hidden /> }}
              compact={compact}
              onChange={setView}
            />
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
          <Editor filename={name} value={content} readOnly={locked} {...jump} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
