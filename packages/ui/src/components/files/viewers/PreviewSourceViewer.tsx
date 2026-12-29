import React, { useState } from "react";
import { Eye } from "lucide-react";
import { Editor } from "../Editor";
import { FileHeader, SaveButton, TextFileStatus, ViewerMessage, ViewSwitch } from "../FileHeader";
import { useFileText } from "../../../hooks";
import { cn } from "../../../lib/cn";
import { baseName, isBinaryText, useSourceOnJump, type TextViewerProps } from "./text-viewer";

/** The file and view of a viewer with a Preview | Source toggle: a search-result jump lands in Source, where lines exist. */
export function usePreviewSource({ path, onBack, ...jump }: TextViewerProps) {
  const [view, setView] = useState<"preview" | "source">(jump.jumpToLine != null ? "source" : "preview");
  const file = useFileText(path);
  useSourceOnJump(jump, () => setView("source"));
  return { path, onBack, jump, name: baseName(path), file, view, setView, previewing: view === "preview" && file.state === "idle" };
}

/**
 * The shell of such a viewer. Preview shows the caller's page in a fully-sandboxed iframe;
 * Source is the CodeMirror editor (editable + saveable). Content loads as text via
 * /api/fs/read (1 MB cap); a truncated file previews partially and is read-only.
 */
export const PreviewSourceViewer: React.FC<{
  source: ReturnType<typeof usePreviewSource>;
  /**
   * The rendered page as a blob: URL (not srcDoc), `null` until it is built. The document then has
   * a real URL: in-page #anchors scroll, and relative links resolve within the blob: scheme rather
   * than the app origin (which frame-ancestors 'none' blocks).
   */
  blobUrl: string | null;
  frameClassName: string;
}> = ({ source: { path, onBack, jump, name, file, view, setView, previewing }, blobUrl, frameClassName }) => {
  const { content, setContent, original, truncated, state, save } = file;
  const locked = truncated || isBinaryText(content);
  const dirty = !locked && content !== original;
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
        {(state === "loading" || (previewing && !blobUrl)) && <ViewerMessage>Loading…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not read this file. It may have been moved or deleted.</ViewerMessage>}
        {previewing && blobUrl && (
          <iframe
            // Empty sandbox: no scripts, forms, popups, plugins, or same-origin
            // access — static markup/CSS only. src is a blob: URL (frame-src
            // 'self' blob: in the CSP) so links can't navigate to the app origin.
            sandbox=""
            src={blobUrl}
            title={`Preview of ${name}`}
            referrerPolicy="no-referrer"
            className={cn("h-full w-full border-0", frameClassName)}
          />
        )}
        {state === "idle" && view === "source" && (
          <Editor filename={name} value={content} readOnly={locked} {...jump} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
