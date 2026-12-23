import React, { useEffect, useState } from "react";
import { Eye } from "lucide-react";
import { Editor } from "../Editor";
import { FileHeader, SaveButton, TextFileStatus, ViewerMessage, ViewSwitch } from "../FileHeader";
import { useFileText } from "../../../hooks";
import { useAppStore } from "../../../store/app";
import { markdownPage } from "./markdown-page";
import { baseName, isBinaryText, useSourceOnJump, type TextViewerProps } from "./text-viewer";

/**
 * Markdown viewer with a Preview | Source toggle — the HtmlViewer pattern.
 * Preview renders the markdown (GFM) into a themed HTML document shown in a
 * fully-sandboxed iframe (empty `sandbox` => static markup + CSS only, zero JS,
 * so raw HTML embedded in the markdown is inert). Source is the CodeMirror
 * editor (editable + saveable). A search-result jump lands in Source, where
 * lines exist.
 */
export const MarkdownViewer: React.FC<TextViewerProps> = ({ path, onBack, ...jump }) => {
  const name = baseName(path);
  const [view, setView] = useState<"preview" | "source">(jump.jumpToLine != null ? "source" : "preview");
  const file = useFileText(path);
  const { content, setContent, original, truncated, state, save } = file;
  const locked = truncated || isBinaryText(content);
  const dirty = !locked && content !== original;
  useSourceOnJump(jump, () => setView("source"));

  const resolvedMode = useAppStore((s) => s.resolvedMode);
  const colorScheme = useAppStore((s) => s.colorScheme);
  const previewing = view === "preview" && state === "idle";

  // blob: URL (not srcDoc) so the document has a real URL: TOC `#anchor` links
  // scroll in place instead of navigating the app origin (same as HtmlViewer).
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  useEffect(() => {
    if (!previewing) return undefined;
    let url: string | null = null;
    let active = true;
    void markdownPage(content, name, resolvedMode, document.documentElement).then((html) => {
      if (!active) return;
      url = URL.createObjectURL(new Blob([html], { type: "text/html" }));
      setBlobUrl(url);
    });
    return () => {
      active = false;
      setBlobUrl(null);
      if (url) URL.revokeObjectURL(url);
    };
  }, [previewing, content, name, resolvedMode, colorScheme]);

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
            className="h-full w-full border-0 bg-neutral-950 animate-fade-in motion-reduce:animate-none"
          />
        )}
        {state === "idle" && view === "source" && (
          <Editor filename={name} value={content} readOnly={locked} {...jump} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
