import React, { useCallback, useState } from "react";
import { FileCode, PenTool } from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID } from "@orquester/api";
import { Button } from "../ui";
import { Editor } from "./Editor";
import { FileHeader, SaveButton, TextFileStatus, ViewerMessage } from "./FileHeader";
import { ImageViewer } from "./viewers/ImageViewer";
import { BinaryCard } from "./viewers/BinaryCard";
import { MediaViewer } from "./viewers/MediaViewer";
import { ArchiveViewer } from "./viewers/ArchiveViewer";
import { ParquetViewer } from "./viewers/ParquetViewer";
import { HtmlViewer } from "./viewers/HtmlViewer";
import { MarkdownViewer } from "./viewers/MarkdownViewer";
import { CsvViewer } from "./viewers/CsvViewer";
import { viewerOf } from "./viewer-of";
import { baseName, isBinaryText, type FileJump, type TextViewerProps } from "./viewers/text-viewer";
import { useApi } from "../../context/orquester-context";
import { useFileText, useOpenFileId } from "../../hooks";
import { PREVIEW_CAP_BY_KIND } from "../../lib/file-kind";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { useAppStore } from "../../store/app";
import { EmptyState } from "../main/EmptyState";
import { LazyBoundary, lazyNamed } from "../ui/lazy";

// pdf.js loads with the first PDF opened.
const PdfViewer = lazyNamed(() => import("./viewers/PdfViewer"), "PdfViewer");

/**
 * File viewer dispatcher: classifies the selected file and mounts the right
 * viewer. Text stays in CodeMirror (editable + saveable); binary kinds render
 * from raw bytes (or a download card when over their size cap).
 */
export const FilePreview: React.FC<
  FileJump & {
    path: string;
    size: number;
    onBack: () => void;
    /** boxes: false when the project's box has no archive-listing tool. */
    archivePreview?: boolean;
  }
> = ({ path, size, onBack, archivePreview = true, ...jump }) => {
  const api = useApi();
  const fetchBytes = useCallback((p: string, signal?: AbortSignal) => api.readFileBytes(p, signal), [api]);
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));

  const name = baseName(path);
  const { kind, mime, viewer } = viewerOf(name, whiteboardsOn);
  const openFileId = useOpenFileId(path);

  // An Excalidraw drawing, while the whiteboard plugin is on: offered in a whiteboard tab.
  if (viewer === "whiteboard") {
    return (
      <WhiteboardFilePreview
        key={openFileId}
        path={path}
        text={<TextPreview path={path} size={size} onBack={onBack} {...jump} />}
        onBack={onBack}
      />
    );
  }

  // Each of these reads the file as text and owns its header: edits save, a
  // search jump lands on its line.
  const text = { path, onBack, ...jump };
  if (viewer === "table") return <CsvViewer key={openFileId} {...text} size={size} />;
  if (kind === "text") return <TextPreview {...text} size={size} />;
  // HTML and Markdown render in a sandboxed iframe, with their source a switch away.
  if (kind === "html") return <HtmlViewer {...text} />;
  if (kind === "markdown") return <MarkdownViewer {...text} />;

  // Parquet is windowed from the daemon (no byte fetch) — size caps don't apply.
  if (kind === "parquet") {
    return (
      <>
        <FileHeader path={path} onBack={onBack} />
        <div className="min-h-0 flex-1 overflow-hidden">
          <ParquetViewer path={path} name={name} size={size} />
        </div>
      </>
    );
  }

  const isMedia = kind === "audio" || kind === "video";
  // Over HTTP, audio and video play straight from the download URL: the player
  // fetches byte ranges as it plays and seeks, so no size cap applies. The
  // desktop socket has no such URL and keeps the in-memory path below.
  const streamUrl = isMedia ? api.buildDownloadUrl(path) : null;
  const overPreview = !streamUrl && size > PREVIEW_CAP_BY_KIND[kind];

  let body: React.ReactNode;
  if (isMedia && streamUrl) {
    body = <MediaViewer kind={kind} name={name} src={streamUrl} />;
  } else if (overPreview) {
    body = <BinaryCard path={path} name={name} size={size} title="Too large to preview" />;
  } else if (kind === "image") {
    body = <ImageViewer path={path} mime={mime} size={size} fetchBytes={fetchBytes} />;
  } else if (isMedia) {
    body = <MediaViewer kind={kind} name={name} buffered={{ path, mime, fetchBytes }} />;
  } else if (kind === "archive") {
    body = <ArchiveViewer path={path} name={name} size={size} previewable={archivePreview} />;
  } else if (kind === "pdf") {
    body = (
      <LazyBoundary>
        <PdfViewer path={path} fetchBytes={fetchBytes} />
      </LazyBoundary>
    );
  } else {
    body = <BinaryCard path={path} name={name} size={size} title="No preview for this kind of file" />;
  }

  return (
    <>
      <FileHeader path={path} onBack={onBack} />
      <div className="min-h-0 flex-1 overflow-hidden">{body}</div>
    </>
  );
};

/** An `.excalidraw` file: open it in a whiteboard tab, or edit its JSON as text (`text`). */
const WhiteboardFilePreview: React.FC<{ path: string; text: React.ReactNode; onBack: () => void }> = ({ path, text, onBack }) => {
  const openWhiteboard = useAppStore((s) => s.openWhiteboard);
  const [asText, setAsText] = useState(false);
  if (asText) return <>{text}</>;
  return (
    <>
      <FileHeader path={path} onBack={onBack} />
      <EmptyState
        icon={<PenTool size={26} strokeWidth={1.6} aria-hidden />}
        title="Excalidraw drawing"
        description="Open it in a whiteboard tab to see and edit it."
        action={
          <>
            <Button size="sm" onClick={() => openWhiteboard(path)}>
              <PenTool size={13} aria-hidden /> Open in Whiteboard
            </Button>
            <Button size="sm" variant="secondary" onClick={() => setAsText(true)}>
              <FileCode size={13} aria-hidden /> Edit as text
            </Button>
          </>
        }
      />
    </>
  );
};

/** Text files: CodeMirror editor with save — plus a null-byte -> binary card
 *  guard so an unknown-extension binary never renders as mojibake. */
const TextPreview: React.FC<TextViewerProps & { size: number }> = ({ path, size, onBack, ...jump }) => {
  const file = useFileText(path);
  const { content, setContent, original, truncated, state, save } = file;

  const name = baseName(path);
  const isBinary = isBinaryText(content);
  const readOnly = truncated || isBinary;
  const dirty = !readOnly && content !== original;

  return (
    <>
      <FileHeader
        path={path}
        onBack={onBack}
        status={(compact) => (isBinary ? null : <TextFileStatus file={file} dirty={dirty} compact={compact} />)}
        actions={(compact) => <SaveButton file={file} dirty={dirty} compact={compact} />}
      />
      <div className="min-h-0 flex-1 overflow-hidden">
        {state === "loading" && <ViewerMessage>Loading…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not read this file. It may have been moved or deleted.</ViewerMessage>}
        {state === "idle" && isBinary && (
          <BinaryCard path={path} name={name} size={size} title="Binary file" />
        )}
        {state === "idle" && !isBinary && (
          <Editor filename={name} value={content} readOnly={readOnly} {...jump} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
